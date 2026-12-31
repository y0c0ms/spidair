//! The request driver shared by the wire APIs: send with retries (Pi's `provider-retry.js`), decode SSE, hand the
//! events to the API's handler, and end the stream with exactly one `Done` or `Error`.

use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, AssistantMessage, CancelToken, Model, Refusal, StopReason, Usage,
    WAIT_TOO_LONG_KEY, ids,
};
use tokio::sync::mpsc;

use crate::BearerToken;
use crate::convert::{calculate_cost, compat_secs};
use crate::sse::{SseDecoder, SseEvent};
use crate::stats::{CacheTicket, CacheUsage};
use crate::wait::{self, Failed, Hold, Next, SHORT_DELAY, Waits};

/// Retries of a failed request before any content arrived (429, 5xx, overload, network).
pub const MAX_RETRIES: u32 = 3;
/// Longest error body kept in the error message.
const MAX_ERROR_BODY: usize = 4000;
/// Most bytes of a failed response's body that are read: the API's errors are a few hundred bytes.
const MAX_ERROR_READ: usize = 1 << 20;
/// Longest wait for the body of a failed response. Its status is known by then, so what has arrived is enough.
const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest silence within a model response's body (no event for this long) before the request fails as stalled, for every
/// provider; a retryable failure, as a dropped connection. `idleTimeoutSecs` in the provider's `compat` sets it.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_mins(5);
/// Longest wait for a cloud endpoint's response head. `responseTimeoutSecs` in the provider's `compat` sets it.
const CLOUD_RESPONSE_TIMEOUT: Duration = Duration::from_mins(5);
/// Longest wait for a local OpenAI-compatible endpoint's response head (llama-swap on the LAN): a cold model load and a
/// long prefill come before the first byte.
const LOCAL_RESPONSE_TIMEOUT: Duration = Duration::from_mins(15);

/// The silence one model request may have: the wait for its response head, the wait for the body's first event (the
/// prefill), and the gap allowed between the body's events (see [`StreamLimits::for_request`]). `local` marks a local
/// endpoint, whose head timeout is final (no retry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamLimits {
    pub(crate) head: Duration,
    pub(crate) idle: Duration,
    pub(crate) local: bool,
}

impl StreamLimits {
    /// The limits of a request to `url` for `model`. A local endpoint of the OpenAI-compatible API (loopback, private LAN
    /// address or `localhost`) waits [`LOCAL_RESPONSE_TIMEOUT`] for its head; any other waits [`CLOUD_RESPONSE_TIMEOUT`].
    /// The provider's `compat` keys `responseTimeoutSecs` and `idleTimeoutSecs` replace the defaults.
    pub(crate) fn for_request(model: &Model, url: &str) -> Self {
        let local = model.api == "openai-completions" && is_local_endpoint(url);
        let head_default = if local {
            LOCAL_RESPONSE_TIMEOUT
        } else {
            CLOUD_RESPONSE_TIMEOUT
        };
        Self {
            head: compat_secs(model, "responseTimeoutSecs").unwrap_or(head_default),
            idle: compat_secs(model, "idleTimeoutSecs").unwrap_or(STREAM_IDLE_TIMEOUT),
            local,
        }
    }
}

/// True when `url` names `localhost`, or a loopback or private (LAN) IP address. A host name that resolves to a LAN address
/// is not local: its provider sets `responseTimeoutSecs` instead.
fn is_local_endpoint(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => false,
    }
}

/// One HTTP request of a model API.
#[derive(Debug)]
pub(crate) struct HttpRequest {
    /// Full URL.
    pub(crate) url: String,
    /// Headers (auth marked sensitive).
    pub(crate) headers: HeaderMap,
    /// JSON body.
    pub(crate) body: Vec<u8>,
    /// Where the usage of the response is recorded for the prompt-cache report.
    pub(crate) cache: Option<CacheTicket>,
    /// Replaces the request when the server rejects it (none for most requests).
    pub(crate) on_reject: Option<OnReject>,
    /// The bearer token the `authorization` header carries: a 401 renews it, and the request is sent once more.
    pub(crate) bearer: Option<BearerToken>,
    /// The longest time the request may wait for a usage window or a refusal (see [`crate::wait`]); `None`: it does not.
    pub(crate) longest_wait: Option<Duration>,
    /// Where each body message's elements came from, when the provider can say (see `refusal::locate`); empty otherwise.
    pub(crate) origins: crate::refusal::Origins,
}

impl HttpRequest {
    /// A request to `url` with JSON `body` and `headers` (later pairs win; empty names skipped).
    pub(crate) fn new<'a>(
        url: String,
        headers: impl IntoIterator<Item = (&'a str, &'a str)>,
        auth: Option<(&str, &str)>,
        body: &serde_json::Value,
    ) -> spidair_types::Result<Self> {
        let bad = |e: String| spidair_types::Error::Config(format!("bad header: {e}"));
        let mut map = HeaderMap::new();
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some((name, value)) = auth {
            let mut v = HeaderValue::from_str(value).map_err(|_| bad(format!("{name} value")))?;
            v.set_sensitive(true);
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).map_err(|e| bad(e.to_string()))?,
                v,
            );
        }
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| bad(format!("{name}: {e}")))?;
            let value = HeaderValue::from_str(value).map_err(|e| bad(format!("{name}: {e}")))?;
            map.insert(name, value);
        }
        Ok(Self {
            url,
            headers: map,
            body: serde_json::to_vec(body)?,
            cache: None,
            on_reject: None,
            bearer: None,
            longest_wait: None,
            origins: Vec::new(),
        })
    }
}

/// The hook of a request that may be rejected and replaced: called with the status and the trimmed body text of every
/// failed response (it checks them itself). A `Some` request is sent in place of the rejected one, whose cache ticket
/// is withdrawn; the replacement carries no hook, so the replacement is sent at most once.
pub(crate) struct OnReject(pub(crate) Hook);

/// The replacement decision of an [`OnReject`] hook: status and body text in, the request to send instead out.
pub(crate) type Hook = Box<dyn FnMut(u16, &str) -> Option<HttpRequest> + Send>;

impl fmt::Debug for OnReject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OnReject")
    }
}

/// Turns one API's SSE events into [`AssistantEvent`]s.
pub(crate) trait Handler: Send {
    /// Handles one SSE event; `Err` ends the stream with that error message.
    fn on_event(&mut self, ev: SseEvent, cx: &mut Cx) -> Result<(), String>;
    /// The body ended: close open blocks and make sure a stop reason is set.
    fn finish(&mut self, cx: &mut Cx) -> Result<(), String>;
}

/// The text of an error object inside a stream chunk: its message, with the object's code (or status) before it, so a
/// transient failure is recognised and retried as one. A 400 keeps the message alone, as the refusal path reads it.
pub(crate) fn stream_error_text(err: &serde_json::Value) -> String {
    let message = err["message"].as_str().map_or_else(|| err.to_string(), str::to_owned);
    let code = ["code", "status"]
        .iter()
        .find_map(|k| err.get(k).filter(|v| !v.is_null()))
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
    match code {
        Some(c) if c != "400" && !message.starts_with(&c) => format!("{c} {message}"),
        _ => message,
    }
}

/// The message being built and the events not yet sent.
pub(crate) struct Cx {
    acc: AssistantAccumulator,
    model: Model,
    out: Vec<AssistantEvent>,
}

impl Cx {
    pub(crate) fn new(model: &Model) -> Self {
        Self {
            acc: AssistantAccumulator::new(model),
            model: model.clone(),
            out: Vec::new(),
        }
    }

    /// Applies `ev` to the message and queues it.
    pub(crate) fn emit(&mut self, ev: AssistantEvent) {
        self.acc.apply(&ev);
        self.out.push(ev);
    }

    /// The message so far.
    pub(crate) fn msg(&mut self) -> &mut AssistantMessage {
        self.acc.message_mut()
    }

    /// The model of the request.
    pub(crate) fn model(&self) -> &Model {
        &self.model
    }

    /// Whether the message has a content block, which only a handler's block events add (Start and usage alone do not).
    fn has_content(&self) -> bool {
        !self.acc.message().content.is_empty()
    }

    /// Starts the message again, for a request sent once more: the queued events of the failed attempt are dropped.
    fn reset(&mut self) {
        self.acc = AssistantAccumulator::new(&self.model);
        self.out.clear();
    }

    /// Prices `usage` with the model's cost and emits it.
    pub(crate) fn usage(&mut self, mut usage: Usage) {
        calculate_cost(&self.model, &mut usage);
        self.emit(AssistantEvent::Usage { usage });
    }

    /// Sets the stop reason, and the error text for error stops.
    pub(crate) fn stop(&mut self, raw: &str, reason: StopReason, error: Option<String>) {
        let m = self.msg();
        m.raw_stop_reason = Some(raw.to_owned());
        m.stop_reason = reason;
        if error.is_some() {
            m.error_message = error;
        }
    }
}

/// Why a request failed.
#[derive(Debug)]
struct Fail {
    message: String,
    retryable: bool,
    retry_after: Option<Duration>,
    /// The HTTP status, when there was a response.
    status: Option<u16>,
    /// When the response says the request may pass, for a request that may wait that long.
    hold: Option<Hold>,
    /// The reset is past the longest wait: the request did not wait, and nothing waits after it.
    too_long: bool,
    aborted: bool,
    /// Where the provider refused the request, when the API's error names an element of its body.
    refusal: Option<Refusal>,
}

impl Fail {
    fn new(message: String, retryable: bool) -> Self {
        Self {
            message,
            retryable,
            retry_after: None,
            status: None,
            hold: None,
            too_long: false,
            aborted: false,
            refusal: None,
        }
    }

    fn stream(message: String) -> Self {
        let retryable = is_retryable_message(&message);
        Self::new(message, retryable)
    }

    /// No progress for `idle`: a dropped connection, so the request may be sent again.
    fn stalled(idle: Duration) -> Self {
        Self::new(
            format!(
                "Connection stalled: no progress from the server for {} s",
                idle.as_secs_f64()
            ),
            true,
        )
    }

    fn network(e: &reqwest::Error) -> Self {
        let mut message = format!("Connection error: {e}");
        let mut source = std::error::Error::source(e);
        while let Some(s) = source {
            let text = s.to_string();
            if !message.contains(&text) {
                message = format!("{message}: {text}");
            }
            source = s.source();
        }
        Self::new(message, true)
    }

    fn aborted() -> Self {
        Self {
            aborted: true,
            ..Self::new("Request was aborted".to_owned(), false)
        }
    }
}

/// Starts `built` on the tokio runtime; a request that could not be built ends at once with an `Error` event.
pub(crate) fn start<H: Handler + Clone + 'static>(
    client: &Client,
    built: spidair_types::Result<(HttpRequest, H)>,
    model: Model,
    longest_wait: Option<Duration>,
    cancel: CancelToken,
) -> mpsc::Receiver<AssistantEvent> {
    let (tx, rx) = mpsc::channel(64);
    match built {
        Ok((mut req, handler)) => {
            req.longest_wait = longest_wait;
            let limits = StreamLimits::for_request(&model, &req.url);
            tokio::spawn(run(client.clone(), req, handler, model, cancel, tx, limits));
        }
        Err(e) => {
            let mut message = AssistantAccumulator::new(&model).into_message();
            message.stop_reason = StopReason::Error;
            message.error_message = Some(e.to_string());
            let _ = tx.try_send(AssistantEvent::Error {
                reason: StopReason::Error,
                message: Box::new(message),
                retryable: false,
            });
        }
    }
    rx
}

/// Runs `req`, streaming its events into `tx`; ends with one `Done` or `Error`. `limits` are the longest silences allowed
/// (see [`StreamLimits`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the request driver's inputs; limits is the one tests vary"
)]
pub(crate) async fn run<H: Handler + Clone>(
    client: Client,
    mut req: HttpRequest,
    handler: H,
    model: Model,
    cancel: CancelToken,
    tx: mpsc::Sender<AssistantEvent>,
    limits: StreamLimits,
) {
    let mut cx = Cx::new(&model);
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Some(Fail::aborted())),
        // The reader is gone: the request ends here, whether it has an event, waits for the response head (a long
        // prefill) or the provider is silent. Nothing is reported, and the ticket is finished below as for any stream.
        () = tx.closed() => Err(None),
        r = stream(&client, &mut req, handler, &mut cx, &tx, limits) => r,
    };
    // The ticket of the request that was finally sent (a replaced one has already withdrawn its own).
    if let Some(ticket) = req.cache.take() {
        let u = &cx.acc.message().usage;
        ticket.finish(CacheUsage {
            input: u.input,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
        });
    }
    let last = match result {
        Ok(()) => {
            let message = Box::new(cx.acc.message().clone());
            AssistantEvent::Done {
                reason: message.stop_reason,
                message,
            }
        }
        Err(None) => return,
        Err(Some(fail)) => {
            let reason = if fail.aborted || cancel.is_cancelled() {
                StopReason::Aborted
            } else {
                StopReason::Error
            };
            let mut message = cx.acc.message().clone();
            message.stop_reason = reason;
            if let Some(refusal) = &fail.refusal {
                message.set_refusal(refusal);
            }
            if fail.too_long {
                message.extra.insert(WAIT_TOO_LONG_KEY.to_owned(), true.into());
            }
            message.error_message = Some(fail.message);
            AssistantEvent::Error {
                reason,
                message: Box::new(message),
                retryable: fail.retryable && reason == StopReason::Error,
            }
        }
    };
    let _ = tx.send(last).await;
}

/// Sends `req` and reads its body into `cx`. A failure before any content reached the consumer is sent again from the
/// start, with a fresh message and handler, so the consumer sees one stream. The Start and usage events of the failed
/// attempt may already have reached it; a repeated Start is ignored and a usage event replaces the last.
async fn stream<H: Handler + Clone>(
    client: &Client,
    req: &mut HttpRequest,
    handler: H,
    cx: &mut Cx,
    tx: &mpsc::Sender<AssistantEvent>,
    limits: StreamLimits,
) -> Result<(), Option<Fail>> {
    let mut tries = Tries {
        attempt: 0,
        waits: Waits::new(req.longest_wait),
        waited: false,
    };
    loop {
        let mut resp = send(client, req, limits, &mut tries, tx).await?;
        // The answer's time is the time it was asked for: one that waited for hours was asked for after them, and its age
        // (how long the prompt cache has been idle) counts from there.
        if tries.waited {
            cx.msg().timestamp = ids::now_ms();
        }
        cx.emit(AssistantEvent::Start);
        flush(cx, tx).await?;
        match read_body(&mut resp, handler.clone(), cx, tx, limits).await {
            Err(Some(fail)) if !cx.has_content() => {
                if tries.pause(fail, tx).await? {
                    current_bearer(req);
                }
                cx.reset();
            }
            done => return done,
        }
    }
}

/// Decodes the body of `resp` through `handler` into `cx` and sends its events on; `Err(None)`: the receiver is gone.
async fn read_body<H: Handler>(
    resp: &mut Response,
    mut handler: H,
    cx: &mut Cx,
    tx: &mpsc::Sender<AssistantEvent>,
    limits: StreamLimits,
) -> Result<(), Option<Fail>> {
    let mut sse = SseDecoder::default();
    // What the body held until its first event: a JSON error without the JSON content type is still read as one.
    let mut before_events = Vec::new();
    let mut events = 0usize;
    // The deadline moves only when the handler emits an event: keep-alive comments and pings are bytes, not progress.
    // Until the body's first event, the allowance is the head's (a long prefill is silent).
    let mut progress = tokio::time::Instant::now();
    let mut emitted = false;
    loop {
        let allowance = if emitted { limits.idle } else { limits.head };
        let chunk = match tokio::time::timeout_at(progress + allowance, resp.chunk()).await {
            Ok(read) => read.map_err(|e| Fail::network(&e))?,
            Err(_) => return Err(Some(Fail::stalled(allowance))),
        };
        let Some(chunk) = chunk else { break };
        if events == 0 && before_events.len() < 8 * 1024 {
            before_events.extend_from_slice(&chunk[..chunk.len().min(8 * 1024 - before_events.len())]);
        }
        for ev in sse.push(&chunk) {
            events += 1;
            handler.on_event(ev, cx).map_err(Fail::stream)?;
            if !cx.out.is_empty() {
                progress = tokio::time::Instant::now();
                emitted = true;
            }
            flush(cx, tx).await?;
        }
    }
    if let Some(ev) = sse.finish() {
        events += 1;
        handler.on_event(ev, cx).map_err(Fail::stream)?;
    }
    if events == 0 {
        // No event at all and a JSON object or array instead of an event stream: its text is the error. Decided by the
        // body, whatever the content type says (a stream labelled `application/json` is read as before); a byte order
        // mark or white space before it changes nothing.
        let text = String::from_utf8_lossy(&before_events);
        let body = text.trim_start_matches('\u{feff}').trim_start();
        if body.starts_with('{') || body.starts_with('[') {
            return Err(Some(Fail::stream(status_text(200, body))));
        }
    }
    handler.finish(cx).map_err(Fail::stream)?;
    flush(cx, tx).await
}

/// `status` and the head of a failed response's body, as the error message reads.
fn status_text(status: u16, body: &str) -> String {
    let cut = body.char_indices().nth(MAX_ERROR_BODY).map_or(body.len(), |(i, _)| i);
    format!("{status} {}", body[..cut].trim_end())
}

async fn flush(cx: &mut Cx, tx: &mpsc::Sender<AssistantEvent>) -> Result<(), Option<Fail>> {
    for ev in cx.out.drain(..) {
        tx.send(ev).await.map_err(|_| None)?;
    }
    Ok(())
}

/// The attempts of one request, the body's included (see [`stream`]).
struct Tries {
    /// The short retries since the start, or since the last wait.
    attempt: u32,
    waits: Waits,
    /// Whether the request has waited (see [`crate::wait`]).
    waited: bool,
}

impl Tries {
    /// The pause between the failed attempt and the next one: a wait for a usage window or a refusal, which the consumer
    /// is told of (true), or the short backoff (false). Returns the failure when it is final; `Err(None)`: the receiver is
    /// gone.
    async fn pause(&mut self, fail: Fail, tx: &mpsc::Sender<AssistantEvent>) -> Result<bool, Option<Fail>> {
        let spent = self.attempt >= MAX_RETRIES;
        let failed = Failed {
            hold: fail.hold.as_ref(),
            status: fail.status,
            message: &fail.message,
            retryable: fail.retryable,
            spent,
        };
        match self.waits.next(failed, ids::now_ms()) {
            Next::Backoff => {
                wait_to_retry(fail, self.attempt).await.map_err(Some)?;
                self.attempt += 1;
                Ok(false)
            }
            Next::TooLong(why) => Err(Some(Fail {
                message: format!("{why} {}", fail.message),
                too_long: true,
                ..fail
            })),
            Next::Wait(wait) => {
                let at = wait.next_try;
                tx.send(AssistantEvent::Waiting { wait }).await.map_err(|_| None)?;
                tokio::select! {
                    () = tx.closed() => return Err(None),
                    () = wait::sleep_until(at, ids::now_ms) => {}
                }
                self.waited = true;
                // The short retries start again after a wait for a window or a refusal, not between the slow tries of a
                // provider that is not back yet.
                if fail.hold.is_some() {
                    self.attempt = 0;
                }
                Ok(true)
            }
        }
    }
}

/// Sends `req`, retrying retryable failures while `tries` has short retries left, with backoff (or the server's
/// `retry-after`), and waiting for a usage window or a refusal when the request may (see [`crate::wait`]). A failed
/// response first goes to the request's [`OnReject`] hook, which may replace `req`; that is not a retry. A 401 on a bearer
/// request renews its token once and sends it again. `limits.head` is the longest wait for the response head of each
/// attempt.
async fn send(
    client: &Client,
    req: &mut HttpRequest,
    limits: StreamLimits,
    tries: &mut Tries,
    tx: &mpsc::Sender<AssistantEvent>,
) -> Result<Response, Option<Fail>> {
    let mut renewed = false;
    loop {
        let sent = tokio::time::timeout(
            limits.head,
            client
                .post(&req.url)
                .headers(req.headers.clone())
                .body(req.body.clone())
                .send(),
        )
        .await;
        let fail = match sent {
            // A local endpoint's head wait is already long (a cold model load); another wait would not change its answer.
            Err(_) => Fail {
                retryable: !limits.local,
                ..Fail::stalled(limits.head)
            },
            Ok(Ok(resp)) if resp.status().is_success() => return Ok(resp),
            Ok(Ok(resp)) => {
                let (status, body, mut fail) = http_failure(resp, limits.idle.min(ERROR_BODY_TIMEOUT)).await;
                if status == 401 && renew_after_401(req, &mut renewed).await {
                    continue;
                }
                if status == 400 {
                    crate::refusal::log_refused(&req.body, status, &body);
                    fail.refusal = crate::refusal::locate(&req.origins, &body);
                }
                if replace_rejected(req, status, &body) {
                    continue;
                }
                fail
            }
            Ok(Err(e)) => Fail::network(&e),
        };
        if tries.pause(fail, tx).await? {
            // A long wait outlives an access token: the next 401 may renew it again.
            renewed = false;
            current_bearer(req);
        }
    }
}

/// Waits before the retry that follows the failed attempt number `attempt`. Returns `fail` when it is final, or when the
/// retries are spent; a server's `retry-after` longer than [`SHORT_DELAY`] is refused at once (a request that may wait
/// that long has done so: see [`Tries::pause`]).
async fn wait_to_retry(fail: Fail, attempt: u32) -> Result<(), Fail> {
    if attempt >= MAX_RETRIES || !fail.retryable {
        return Err(fail);
    }
    let delay = match fail.retry_after {
        Some(d) if d > SHORT_DELAY => {
            let message = format!(
                "Server requested {}s retry delay (max: {}s). {}",
                d.as_secs_f64().ceil(),
                SHORT_DELAY.as_secs(),
                fail.message
            );
            return Err(Fail::new(message, true));
        }
        Some(d) => d,
        None => backoff(attempt),
    };
    tokio::time::sleep(delay).await;
    Ok(())
}

/// Renews the bearer token of `req` after a 401, once per request (`renewed` records it): true when `req` now carries a
/// fresh token and is sent again.
async fn renew_after_401(req: &mut HttpRequest, renewed: &mut bool) -> bool {
    if *renewed {
        return false;
    }
    let Some(bearer) = req.bearer.clone() else {
        return false;
    };
    *renewed = true;
    let Some(fresh) = bearer.renew(&sent_bearer(req)).await else {
        return false;
    };
    set_bearer(req, &fresh)
}

/// Puts the bearer token held now in `req`: the host may have refreshed it while the request waited.
fn current_bearer(req: &mut HttpRequest) {
    if let Some(bearer) = &req.bearer {
        let token = bearer.get();
        if token.0 != sent_bearer(req) {
            set_bearer(req, &token);
        }
    }
}

/// The token the `authorization` header of `req` carries (empty when it has none).
fn sent_bearer(req: &HttpRequest) -> String {
    req.headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_owned()
}

/// Puts `token` in the `authorization` header of `req`; false when the token cannot be a header value.
fn set_bearer(req: &mut HttpRequest, token: &spidair_types::Secret) -> bool {
    let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {}", token.0)) else {
        return false;
    };
    value.set_sensitive(true);
    req.headers.insert(AUTHORIZATION, value);
    true
}

/// Replaces `req` with the request its [`OnReject`] hook gives for a failed response (true when it did). The rejected
/// request's cache ticket is withdrawn: the replacement records its own.
fn replace_rejected(req: &mut HttpRequest, status: u16, body: &str) -> bool {
    let Some(OnReject(hook)) = req.on_reject.as_mut() else {
        return false;
    };
    // The refused request was never cached: the replacement is compared with the last request sent, and reports no
    // bust against the one the API refused (the strict-tool fallback).
    if let Some(ticket) = &req.cache {
        ticket.restore_previous();
    }
    let Some(mut next) = hook(status, body) else {
        return false;
    };
    next.longest_wait = req.longest_wait;
    let rejected = std::mem::replace(req, next);
    if let Some(ticket) = rejected.cache {
        ticket.withdraw();
    }
    true
}

/// The SDKs' backoff: 0.5 s doubling up to 8 s, minus up to 25 % jitter.
fn backoff(attempt: u32) -> Duration {
    let base = (0.5 * 2f64.powi(i32::try_from(attempt.min(8)).unwrap_or(8))).min(8.0);
    #[expect(clippy::cast_precision_loss, reason = "jitter only needs a rough fraction")]
    let jitter = (RandomState::new().hash_one(attempt) % 1000) as f64 / 1000.0;
    Duration::from_secs_f64(base * (1.0 - jitter * 0.25))
}

/// The body text of a failed response: what arrives within `limit`, at most [`MAX_ERROR_READ`] bytes. A server that sends
/// the head and then stalls, breaks off or never stops sending still leaves the status and the text so far.
async fn error_body(mut resp: Response, limit: Duration) -> String {
    let deadline = tokio::time::Instant::now() + limit;
    let mut raw = Vec::new();
    while raw.len() < MAX_ERROR_READ
        && let Ok(Ok(Some(chunk))) = tokio::time::timeout_at(deadline, resp.chunk()).await
    {
        raw.extend_from_slice(&chunk);
    }
    raw.truncate(MAX_ERROR_READ);
    String::from_utf8_lossy(&raw).into_owned()
}

/// A failed response: its status, its trimmed body text (read for at most `limit`, see [`error_body`]), and the failure
/// it makes.
async fn http_failure(resp: Response, limit: Duration) -> (u16, String, Fail) {
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let raw = error_body(resp, limit).await;
    let body = raw.trim();
    let message = if body.is_empty() {
        format!("{status} status code (no body)")
    } else {
        let cut = body.char_indices().nth(MAX_ERROR_BODY).map_or(body.len(), |(i, _)| i);
        format!("{status} {}", &body[..cut])
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let google_delay = google_retry_delay(body);
    // Gemini words a per-minute limit like a used-up quota ("exceeded your current quota, please check your plan and billing
    // details"), so a short delay is waited for whatever the text says. The delay alone does not tell them apart: a used-up
    // day names a short one too.
    let clears_soon = google_delay.is_some_and(|d| d <= SHORT_DELAY) && !google_quota_spent(body);
    let retryable = match header("x-should-retry") {
        Some("true") => true,
        Some("false") => false,
        _ => matches!(status, 408 | 409 | 429) || status >= 500,
    } && (clears_soon || !is_limit_message(&message));
    let delay = retry_after(header("retry-after-ms"), header("retry-after")).or(google_delay);
    let fail = Fail {
        retry_after: delay,
        status: Some(status),
        hold: wait::hold(status, header, delay, retryable, ids::now_ms()),
        ..Fail::new(message, retryable)
    };
    (status, body.to_owned(), fail)
}

/// The server's requested delay: `retry-after-ms`, or `retry-after` in seconds. A number past what a duration holds is the
/// longest one, which is refused as too long like any other.
fn retry_after(ms: Option<&str>, secs: Option<&str>) -> Option<Duration> {
    let parse = |v: Option<&str>, scale: f64| {
        v.and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| Duration::try_from_secs_f64(v * scale).unwrap_or(Duration::MAX))
    };
    parse(ms, 0.001).or_else(|| parse(secs, 1.0))
}

/// Google's `error.details[].retryDelay` (`"37s"`, `"0.5s"`) of an error body, when it has one.
fn google_retry_delay(body: &str) -> Option<Duration> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let delay = v["error"]["details"]
        .as_array()?
        .iter()
        .find_map(|d| d["retryDelay"].as_str())?;
    retry_after(None, delay.trim().strip_suffix('s'))
}

/// Whether a Google error body names a quota that a short wait does not refill: one counted per day (the `quotaId` of a
/// violation, `GenerateRequestsPerDayPerProjectPerModel-FreeTier`), or one the project does not have at all (`limit: 0`).
fn google_quota_spent(body: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let error = &v["error"];
    let list = |v: &serde_json::Value| v.as_array().cloned().unwrap_or_default();
    let per_day = list(&error["details"])
        .iter()
        .flat_map(|d| list(&d["violations"]))
        .filter_map(|v| v["quotaId"].as_str().map(str::to_owned))
        .any(|id| id.contains("PerDay") || id.contains("Daily"));
    let none_at_all = error["message"]
        .as_str()
        .unwrap_or_default()
        .split("limit: 0")
        .skip(1)
        .any(|rest| !rest.starts_with(|c: char| c.is_ascii_digit() || c == '.'));
    per_day || none_at_all
}

/// Account limits that do not clear in seconds (Pi's `NON_RETRYABLE_PROVIDER_LIMIT_ERROR_PATTERN`, shortened).
fn is_limit_message(message: &str) -> bool {
    let m = message.to_lowercase();
    [
        "insufficient_quota",
        "quota exceeded",
        "out of budget",
        "billing",
        "usage limit",
    ]
    .iter()
    .any(|p| m.contains(p))
}

/// Feeds SSE chunks through a handler the way [`run`] does and returns the number of events it accepted.
pub(crate) fn decode_chunks(handler: &mut impl Handler, model: &Model, chunks: &[&[u8]]) -> Result<usize, String> {
    let mut cx = Cx::new(model);
    let mut sse = SseDecoder::default();
    let mut events = 0;
    for chunk in chunks {
        for ev in sse.push(chunk) {
            handler.on_event(ev, &mut cx)?;
            events += 1;
        }
    }
    if let Some(ev) = sse.finish() {
        handler.on_event(ev, &mut cx)?;
        events += 1;
    }
    handler.finish(&mut cx)?;
    Ok(events)
}

/// True when an error text looks transient (Pi's `isRetryableAssistantError`, the common patterns).
pub(crate) fn is_retryable_message(message: &str) -> bool {
    const PATTERNS: [&str; 23] = [
        "overloaded",
        "rate limit",
        "rate_limit",
        "too many requests",
        "server_busy",
        "server_error",
        "\"api_error\"",
        "internal error",
        "internal_error",
        "server error",
        "service unavailable",
        "temporarily unavailable",
        "connection error",
        "connection reset",
        "connection closed",
        "timed out",
        "timeout",
        "socket hang up",
        "ended without",
        "stream ended before",
        "provider finish_reason: error",
        "try again",
        "retry your request",
    ];
    if is_limit_message(message) {
        return false;
    }
    let m = message.to_lowercase();
    PATTERNS.iter().any(|p| m.contains(p)) || names_a_retryable_status(&m)
}

/// Whether the lower-case text `m` holds the number of a status worth a retry. A number that counts something ("at least 500",
/// "line 503", "500 tokens") is no status: such a refusal comes back the same on every try.
fn names_a_retryable_status(m: &str) -> bool {
    const COUNTS_BEFORE: [&str; 17] = [
        "least", "most", "than", "line", "column", "row", "index", "maximum", "minimum", "max", "min", "limit",
        "exceed", "exceeds", "be", "between", "to",
    ];
    const COUNTS_AFTER: [&str; 14] = [
        "token",
        "tokens",
        "character",
        "characters",
        "chars",
        "bytes",
        "items",
        "lines",
        "elements",
        "messages",
        "images",
        "tools",
        "of",
        "px",
    ];
    let words: Vec<&str> = m
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().enumerate().any(|(i, word)| {
        matches!(
            *word,
            "429" | "500" | "502" | "503" | "504" | "520" | "524" | "525" | "529"
        ) && !(i > 0 && COUNTS_BEFORE.contains(&words[i - 1]))
            && !words.get(i + 1).is_some_and(|next| COUNTS_AFTER.contains(next))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use spidair_types::{BoxFuture, Secret};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::stall_tests::Quiet;
    use super::*;
    use crate::Renew;

    #[test]
    fn a_number_that_counts_something_is_no_status() {
        for status in [
            "500",
            "HTTP/1.1 502 from upstream",
            "{\"code\":504}",
            "status code: 529",
            "error 429",
        ] {
            assert!(is_retryable_message(status), "{status}");
        }
        for count in [
            "max_tokens must be at least 500",
            "invalid schema at line 503 of the schema",
            "the prompt has 500 tokens, the model takes fewer",
            "max_tokens: 500 characters at most",
        ] {
            assert!(!is_retryable_message(count), "{count}");
        }
    }

    #[test]
    fn retry_classification() {
        assert!(is_retryable_message("Overloaded"));
        assert!(is_retryable_message(
            "{\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\"}}"
        ));
        assert!(is_retryable_message("upstream said 503."));
        assert!(is_retryable_message(
            "{\"code\":\"server_error\",\"message\":\"An error occurred\"}"
        ));
        assert!(!is_retryable_message("request id 15030"));
        assert!(!is_retryable_message("429 insufficient_quota"));
        assert!(!is_retryable_message("invalid_request_error: bad schema"));
        assert_eq!(retry_after(Some("1500"), Some("9")), Some(Duration::from_millis(1500)));
        assert_eq!(retry_after(None, Some(" 2 ")), Some(Duration::from_secs(2)));
        let google = r#"{"error":{"code":429,"details":[{"@type":"x"},{"retryDelay":"0.5s"}]}}"#;
        assert_eq!(google_retry_delay(google), Some(Duration::from_millis(500)));
        assert_eq!(google_retry_delay("not json"), None);
        assert_eq!(retry_after(Some("x"), Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        for a in 0..6 {
            let d = backoff(a);
            assert!(d <= Duration::from_secs(8) && d >= Duration::from_millis(375), "{d:?}");
        }
    }

    #[test]
    fn bad_headers_are_config_errors() {
        let body = serde_json::json!({});
        assert!(HttpRequest::new("u".into(), [("bad name", "v")], None, &body).is_err());
        assert!(HttpRequest::new("u".into(), [("x", "v\n")], None, &body).is_err());
        assert!(HttpRequest::new("u".into(), [], Some(("x-api-key", "a\nb")), &body).is_err());
        let ok = HttpRequest::new("u".into(), [("x", "1")], Some(("x-api-key", "k")), &body).unwrap();
        assert!(ok.headers["x-api-key"].is_sensitive());
        assert_eq!(ok.body, b"{}");
    }

    /// Records the data of every event and whether the body ended.
    #[derive(Default)]
    struct Recorder {
        seen: Vec<String>,
        finished: bool,
    }

    impl Handler for Recorder {
        fn on_event(&mut self, ev: SseEvent, _cx: &mut Cx) -> Result<(), String> {
            self.seen.push(ev.data);
            Ok(())
        }

        fn finish(&mut self, _cx: &mut Cx) -> Result<(), String> {
            self.finished = true;
            Ok(())
        }
    }

    #[test]
    fn an_event_split_across_chunks_is_decoded_once_and_a_trailing_event_is_kept() {
        let mut rec = Recorder::default();
        let chunks: [&[u8]; 3] = [b"data: he", b"llo\n\ndata: wor", b"ld\n\ndata: tail"];
        let events = decode_chunks(&mut rec, &Model::default(), &chunks).unwrap();
        assert_eq!(events, 3);
        assert_eq!(rec.seen, ["hello", "world", "tail"]);
        assert!(rec.finished, "the body end reaches the handler");
    }

    #[test]
    fn a_handler_error_ends_the_stream_with_that_message() {
        struct Refuse;
        impl Handler for Refuse {
            fn on_event(&mut self, _ev: SseEvent, _cx: &mut Cx) -> Result<(), String> {
                Err("bad event".to_owned())
            }
            fn finish(&mut self, _cx: &mut Cx) -> Result<(), String> {
                Ok(())
            }
        }
        let chunks: [&[u8]; 1] = [b"data: one\n\ndata: two\n\n"];
        assert_eq!(
            decode_chunks(&mut Refuse, &Model::default(), &chunks),
            Err("bad event".to_owned())
        );
    }

    #[test]
    fn retry_after_prefers_milliseconds_and_refuses_negative_or_non_finite_values() {
        assert_eq!(retry_after(Some("1500"), Some("9")), Some(Duration::from_millis(1500)));
        assert_eq!(
            retry_after(Some("-5"), Some("2")),
            Some(Duration::from_secs(2)),
            "a negative millisecond value falls back to the seconds header"
        );
        assert_eq!(retry_after(None, Some("0.5")), Some(Duration::from_millis(500)));
        assert_eq!(retry_after(Some("NaN"), None), None);
        assert_eq!(retry_after(Some("inf"), None), None);
        assert_eq!(retry_after(None, Some("soon")), None);
    }

    #[test]
    fn a_retry_after_too_large_for_a_duration_is_the_longest_wait_not_a_panic() {
        for huge in ["1e30", "18446744073709551616", "1.7e308"] {
            assert_eq!(retry_after(None, Some(huge)), Some(Duration::MAX), "{huge} s");
        }
        assert_eq!(retry_after(Some("1e300"), None), Some(Duration::MAX));
        let google = r#"{"error":{"code":429,"details":[{"retryDelay":"1e30s"}]}}"#;
        assert_eq!(google_retry_delay(google), Some(Duration::MAX));
    }

    #[tokio::test]
    async fn a_huge_retry_after_ends_the_request_with_its_error() {
        let (url, count) = answering(
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 1e30\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbusy",
        )
        .await;
        let req = HttpRequest::new(url, [], None, &json!({})).expect("request");
        let events = run_request(req, Quiet, CancelToken::new()).await;
        match events.last() {
            Some(AssistantEvent::Error { message, .. }) => {
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.contains("429 busy"), "the server's error is kept: {text}");
            }
            other => panic!("the stream must end with one Error, got {other:?}"),
        }
        assert_eq!(count.load(Ordering::SeqCst), 1, "a delay that long is not waited for");
    }

    #[test]
    fn backoff_doubles_from_half_a_second_to_eight_seconds_with_at_most_a_quarter_jitter() {
        for (attempt, base) in [(0u32, 0.5f64), (1, 1.0), (2, 2.0), (3, 4.0), (4, 8.0), (20, 8.0)] {
            let wait = backoff(attempt).as_secs_f64();
            assert!(
                wait <= base && wait >= base * 0.75,
                "attempt {attempt}: {wait} s, expected between {} and {base} s",
                base * 0.75
            );
        }
    }

    #[test]
    fn a_unique_local_ipv6_address_is_local_and_a_global_one_is_not() {
        assert!(is_local_endpoint("http://[fc00::1]:8080/v1"));
        assert!(is_local_endpoint("http://[fd12:3456::1]:8080/v1"));
        assert!(!is_local_endpoint("http://[2001:db8::1]:8080/v1"));
    }

    #[test]
    fn an_on_reject_hook_is_shown_by_name_only() {
        let hook = OnReject(Box::new(|_: u16, _: &str| -> Option<HttpRequest> { None }));
        assert_eq!(format!("{hook:?}"), "OnReject");
    }

    #[tokio::test]
    async fn a_network_failure_names_every_cause_of_the_error() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("address")
            .port();
        let err = Client::new()
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .expect_err("nothing listens on the port");
        let fail = Fail::network(&err);
        assert!(fail.retryable, "a connection error may be sent again");
        assert!(fail.message.starts_with("Connection error: "), "{}", fail.message);
        let mut source = std::error::Error::source(&err);
        while let Some(cause) = source {
            assert!(
                fail.message.contains(&cause.to_string()),
                "{cause} is missing from {}",
                fail.message
            );
            source = cause.source();
        }
    }

    /// A local server that answers every request with `response` and counts the requests. Returns its URL and the count.
    async fn answering(response: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        let count = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&count);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                served.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 8192];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(response.as_bytes()).await;
            }
        });
        (url, count)
    }

    /// Runs `req` to its end with `handler` (short limits); returns every event sent.
    async fn run_request(req: HttpRequest, handler: impl Handler + Clone, cancel: CancelToken) -> Vec<AssistantEvent> {
        let (tx, mut rx) = mpsc::channel(64);
        let limits = StreamLimits {
            head: Duration::from_secs(5),
            idle: Duration::from_secs(5),
            local: false,
        };
        run(Client::new(), req, handler, Model::default(), cancel, tx, limits).await;
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    #[tokio::test]
    async fn a_failure_the_server_marks_retryable_or_not_is_retried_or_not_as_it_says() {
        let (url, _) = answering(
            "HTTP/1.1 400 Bad Request\r\nx-should-retry: true\r\ncontent-length: 3\r\nconnection: close\r\n\r\nbad",
        )
        .await;
        let resp = Client::new().post(url).send().await.expect("response");
        let (status, body, fail) = http_failure(resp, Duration::from_secs(5)).await;
        assert_eq!((status, body.as_str()), (400, "bad"));
        assert!(fail.retryable, "x-should-retry: true makes a 400 retryable");
        let (url, _) = answering("HTTP/1.1 500 Internal Server Error\r\nx-should-retry: false\r\ncontent-length: 3\r\nconnection: close\r\n\r\nbad").await;
        let resp = Client::new().post(url).send().await.expect("response");
        let (_, _, fail) = http_failure(resp, Duration::from_secs(5)).await;
        assert!(!fail.retryable, "x-should-retry: false makes a 500 final");
    }

    #[tokio::test]
    async fn a_retry_after_of_exactly_the_maximum_is_waited_for_not_refused() {
        let (url, count) = answering(
            "HTTP/1.1 429 Too Many Requests\r\nretry-after: 60\r\ncontent-length: 2\r\nconnection: close\r\n\r\nno",
        )
        .await;
        let req = HttpRequest::new(url, [], None, &json!({})).expect("request");
        let (tx, _rx) = mpsc::channel(64);
        let limits = StreamLimits {
            head: Duration::from_secs(5),
            idle: Duration::from_secs(5),
            local: false,
        };
        let run_once = run(
            Client::new(),
            req,
            Quiet,
            Model::default(),
            CancelToken::new(),
            tx,
            limits,
        );
        // The server asks for the longest delay the client takes: the request waits it out. The bound outlasts the first
        // backoff (0.5 s at most), so a request that did not wait for the server's delay is sent again inside it.
        assert!(
            tokio::time::timeout(Duration::from_secs(2), run_once).await.is_err(),
            "a request is not ended at once by a delay of exactly the maximum"
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "nothing is sent again inside the delay"
        );
    }

    #[tokio::test]
    async fn only_a_400_is_logged_as_a_refused_request() {
        crate::refusal::set_refusal_log_hook(crate::refusal::record);
        let logged = |status: u16| {
            crate::refusal::RECORDED
                .lock()
                .expect("recorded lines")
                .iter()
                .any(|l| l.starts_with(&format!("request refused ({status})")))
        };
        let (url, _) = answering("HTTP/1.1 500 Internal Server Error\r\nx-should-retry: false\r\ncontent-length: 3\r\nconnection: close\r\n\r\nsad").await;
        let req = HttpRequest::new(url, [], None, &json!({"messages": []})).expect("request");
        run_request(req, Quiet, CancelToken::new()).await;
        assert!(!logged(500), "a 500 is not a refused request");
        let (url, _) = answering(
            "HTTP/1.1 400 Bad Request\r\nx-should-retry: false\r\ncontent-length: 3\r\nconnection: close\r\n\r\nbad",
        )
        .await;
        let req = HttpRequest::new(url, [], None, &json!({"messages": []})).expect("request");
        run_request(req, Quiet, CancelToken::new()).await;
        assert!(logged(400), "a 400 is logged as a refused request");
    }

    /// Sends one request to a local server that answers with the head of a 500 of `length` body bytes, then writes `body`
    /// once the returned sender fires, and keeps the connection open. Returns the response, its body not read.
    async fn failing_with(length: usize, body: Vec<u8>) -> (Response, tokio::sync::oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        let (go, gone) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf).await;
            let head = format!("HTTP/1.1 500 Internal Server Error\r\ncontent-length: {length}\r\n\r\n");
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = gone.await;
            let _ = sock.write_all(&body).await;
            std::future::pending::<()>().await;
        });
        let resp = Client::new().post(url).send().await.expect("the head");
        (resp, go)
    }

    #[tokio::test]
    async fn an_error_text_that_arrives_after_its_head_is_waited_for() {
        let (resp, go) = failing_with(4, b"busy".to_vec()).await;
        // The body is written only after the reading of it has begun.
        let (text, sent) = tokio::join!(error_body(resp, Duration::from_secs(30)), async { go.send(()) });
        assert_eq!(sent, Ok(()));
        assert_eq!(text, "busy");
    }

    #[tokio::test]
    async fn an_error_body_is_read_up_to_a_mebibyte_and_no_more_is_waited_for() {
        let (resp, go) = failing_with(4_000_000, vec![b'x'; 1_048_576]).await;
        assert_eq!(go.send(()), Ok(()));
        let text = tokio::time::timeout(Duration::from_secs(10), error_body(resp, Duration::from_mins(10)))
            .await
            .expect("the read ends at its size, though the server never ends the body");
        assert_eq!(text.len(), 1_048_576);
    }

    struct Renews {
        fresh: &'static str,
        calls: AtomicUsize,
    }

    impl Renew for Renews {
        fn renew<'a>(&'a self, _rejected: &'a str) -> BoxFuture<'a, Option<Secret>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Some(Secret(self.fresh.to_owned()))
            })
        }
    }

    #[tokio::test]
    async fn a_refusal_that_is_not_a_401_does_not_renew_the_token() {
        let (url, count) =
            answering("HTTP/1.1 400 Bad Request\r\ncontent-length: 3\r\nconnection: close\r\n\r\nbad").await;
        let renewer = Arc::new(Renews {
            fresh: "fresh",
            calls: AtomicUsize::new(0),
        });
        let mut req = HttpRequest::new(url, [], Some(("authorization", "Bearer stale")), &json!({})).expect("request");
        req.bearer = Some(BearerToken::with_renewer(Secret("stale".to_owned()), renewer.clone()));
        let events = run_request(req, Quiet, CancelToken::new()).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { .. })),
            "a 400 ends the request: {:?}",
            events.last()
        );
        assert_eq!(renewer.calls.load(Ordering::SeqCst), 0, "no renewal for a 400");
        assert_eq!(count.load(Ordering::SeqCst), 1, "the 400 is not sent again");
    }

    /// Fails the stream after cancelling its token, as a host that stops a run while the body is being read does.
    #[derive(Clone)]
    struct CancelThenFail(CancelToken);

    impl Handler for CancelThenFail {
        fn on_event(&mut self, _ev: SseEvent, _cx: &mut Cx) -> Result<(), String> {
            self.0.cancel();
            Err("boom".to_owned())
        }

        fn finish(&mut self, _cx: &mut Cx) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_stream_that_fails_after_its_run_was_cancelled_ends_as_aborted() {
        let (url, _) =
            answering("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: one\n\n")
                .await;
        let cancel = CancelToken::new();
        let req = HttpRequest::new(url, [], None, &json!({})).expect("request");
        let events = run_request(req, CancelThenFail(cancel.clone()), cancel).await;
        match events.last() {
            Some(AssistantEvent::Error { reason, .. }) => {
                assert_eq!(*reason, StopReason::Aborted, "the run was cancelled, so it is an abort");
            }
            other => panic!("expected the failure to end the stream, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod stall_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use spidair_types::{AssistantEvent, CancelToken, Model};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    use super::{Cx, Handler, HttpRequest, StreamLimits, run};
    use crate::sse::SseEvent;

    /// Accepts every event and the end of the body.
    #[derive(Clone, Default)]
    pub(super) struct Quiet;

    impl Handler for Quiet {
        fn on_event(&mut self, _ev: SseEvent, _cx: &mut Cx) -> Result<(), String> {
            Ok(())
        }

        fn finish(&mut self, _cx: &mut Cx) -> Result<(), String> {
            Ok(())
        }
    }

    /// A local server that answers each request with an SSE head, then `events` `gap` apart, then keeps the socket open
    /// for `hold` (a stall) before it closes. Returns the request URL.
    pub(super) async fn sse_server(events: Vec<&'static str>, gap: Duration, hold: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(answer_sse(sock, events.clone(), gap, hold));
            }
        });
        url
    }

    async fn answer_sse(mut sock: TcpStream, events: Vec<&'static str>, gap: Duration, hold: Duration) {
        let mut buf = [0u8; 8192];
        let _ = sock.read(&mut buf).await;
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        let _ = sock.write_all(head.as_bytes()).await;
        for ev in events {
            tokio::time::sleep(gap).await;
            let _ = sock.write_all(ev.as_bytes()).await;
        }
        tokio::time::sleep(hold).await;
    }

    /// A local server that reads each request and never answers it, and counts the requests.
    async fn silent_server() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        let count = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&count);
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                served.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(hold_silently(sock));
            }
        });
        (url, count)
    }

    async fn hold_silently(mut sock: TcpStream) {
        let mut buf = [0u8; 8192];
        let _ = sock.read(&mut buf).await;
        tokio::time::sleep(Duration::from_mins(10)).await;
    }

    /// Runs one request to its end against `url` with the given limits; returns every event sent.
    async fn run_to_end(url: String, limits: StreamLimits) -> Vec<AssistantEvent> {
        let req = HttpRequest::new(url, [], None, &json!({})).expect("request");
        let (tx, mut rx) = mpsc::channel(64);
        run(
            reqwest::Client::new(),
            req,
            Quiet,
            Model::default(),
            CancelToken::new(),
            tx,
            limits,
        )
        .await;
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    #[tokio::test]
    async fn a_stream_silent_past_the_idle_limit_ends_as_a_retryable_stall() {
        let url = sse_server(
            vec!["data: one\n\n"],
            Duration::from_millis(10),
            Duration::from_mins(10),
        )
        .await;
        let events = run_to_end(url, both(Duration::from_millis(400))).await;
        assert!(
            events.iter().any(|ev| matches!(ev, AssistantEvent::Start)),
            "the head arrived, so the stream started"
        );
        match events.last() {
            Some(AssistantEvent::Error { message, retryable, .. }) => {
                assert!(retryable, "a stall may be sent again");
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.contains("stalled"), "the stall is named: {text}");
            }
            other => panic!("expected the stall to end the stream, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_slow_stream_that_keeps_sending_is_not_stalled() {
        let url = sse_server(
            vec!["data: a\n\n", "data: b\n\n", "data: c\n\n"],
            Duration::from_millis(150),
            Duration::ZERO,
        )
        .await;
        let events = run_to_end(url, both(Duration::from_millis(600))).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Done { .. })),
            "each gap is shorter than the idle limit, so the stream ends normally: {:?}",
            events.last()
        );
    }

    #[tokio::test]
    async fn a_stream_of_only_keep_alives_past_the_idle_limit_ends_as_a_retryable_stall() {
        // The keep-alives go on for 50 s per connection. The stall is the only thing that can end this stream before
        // they run out (an end of body is only reached after the 50 s), so the outcome is the check. There is no
        // wall-clock bound here: each of the four attempts waits the 400 ms idle limit and then the retry backoff, real
        // sleeps of 0.5, 1 and 2 s with up to a quarter's jitter, so the request takes 4 to 5 s by design. A 5 s bound
        // raced that schedule and failed on loaded runners.
        let url = sse_server(
            vec![": keep-alive\n\n"; 1000],
            Duration::from_millis(50),
            Duration::ZERO,
        )
        .await;
        let events = run_to_end(url, both(Duration::from_millis(400))).await;
        match events.last() {
            Some(AssistantEvent::Error { message, retryable, .. }) => {
                assert!(retryable, "a stall may be sent again");
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.contains("stalled"), "the stall is named: {text}");
            }
            other => panic!("keep-alive comments are no progress; expected a stall, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_request_with_no_response_is_retried_then_ends_as_a_stall() {
        let (url, count) = silent_server().await;
        let events = run_to_end(url, both(Duration::from_millis(100))).await;
        match events.last() {
            Some(AssistantEvent::Error { message, retryable, .. }) => {
                assert!(retryable);
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.contains("stalled"), "{text}");
            }
            other => panic!("expected an error after the retries, got {other:?}"),
        }
        assert_eq!(count.load(Ordering::SeqCst), 4, "the first request and three retries");
    }

    /// A model of `api` with the `compat` switches given (provider-level `compat` is what a models.json entry sets).
    fn model(api: &str, compat: Option<serde_json::Value>) -> Model {
        Model {
            api: api.to_owned(),
            compat,
            ..Model::default()
        }
    }

    fn both(idle: Duration) -> StreamLimits {
        StreamLimits {
            head: idle,
            idle,
            local: false,
        }
    }

    #[test]
    fn a_local_openai_compatible_endpoint_waits_fifteen_minutes_for_its_head() {
        let local = model("openai-completions", None);
        for url in [
            "http://10.0.0.5:8080/v1/chat/completions",
            "http://127.0.0.1:8080/v1/chat/completions",
            "http://localhost:8080/v1/chat/completions",
            "http://[::1]:8080/v1/chat/completions",
        ] {
            assert_eq!(
                StreamLimits::for_request(&local, url),
                StreamLimits {
                    head: Duration::from_mins(15),
                    idle: Duration::from_mins(5),
                    local: true,
                },
                "{url}"
            );
        }
        assert_eq!(
            StreamLimits::for_request(&local, "https://api.openai.com/v1/chat/completions"),
            both(Duration::from_mins(5)),
            "a cloud endpoint keeps the five-minute head limit"
        );
        assert_eq!(
            StreamLimits::for_request(&model("anthropic-messages", None), "http://10.0.0.5:8080/v1/messages"),
            both(Duration::from_mins(5)),
            "the local default is for OpenAI-compatible APIs"
        );
    }

    #[test]
    fn compat_sets_a_providers_limits_and_a_bad_value_keeps_the_default() {
        let set = model(
            "openai-completions",
            Some(json!({"responseTimeoutSecs": 600, "idleTimeoutSecs": 42})),
        );
        assert_eq!(
            StreamLimits::for_request(&set, "http://10.0.0.5:8080/v1/chat/completions"),
            StreamLimits {
                head: Duration::from_mins(10),
                idle: Duration::from_secs(42),
                local: true,
            }
        );
        let bad = model(
            "openai-completions",
            Some(json!({"responseTimeoutSecs": 0, "idleTimeoutSecs": "soon"})),
        );
        assert_eq!(
            StreamLimits::for_request(&bad, "https://api.example.com/v1/chat/completions"),
            both(Duration::from_mins(5)),
            "zero and non-numbers are not limits"
        );
    }

    /// A local server that answers each request with `head` and then sends `chunk` again and again, or holds the socket
    /// open without another byte when `chunk` is empty.
    async fn failing_server(head: &'static str, chunk: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(fail_with(sock, head, chunk));
            }
        });
        url
    }

    async fn fail_with(mut sock: TcpStream, head: &'static str, chunk: &'static [u8]) {
        let mut buf = [0u8; 8192];
        let _ = sock.read(&mut buf).await;
        let _ = sock.write_all(head.as_bytes()).await;
        if chunk.is_empty() {
            tokio::time::sleep(Duration::from_mins(10)).await;
        }
        while sock.write_all(chunk).await.is_ok() {}
    }

    #[tokio::test]
    async fn an_error_reply_whose_body_stalls_ends_with_its_status_and_the_text_so_far() {
        let url = failing_server(
            "HTTP/1.1 400 Bad Request\r\ncontent-length: 500\r\n\r\nmax_tokens is wrong",
            b"",
        )
        .await;
        let events = tokio::time::timeout(
            Duration::from_secs(5),
            run_to_end(url, both(Duration::from_millis(300))),
        )
        .await
        .expect("a stalled error body must not hold the request");
        match events.last() {
            Some(AssistantEvent::Error { message, .. }) => {
                assert_eq!(message.error_message.as_deref(), Some("400 max_tokens is wrong"));
            }
            other => panic!("expected the 400, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_error_reply_that_never_stops_sending_is_cut() {
        let url = failing_server("HTTP/1.1 400 Bad Request\r\nconnection: close\r\n\r\n", &[b'x'; 8192]).await;
        let events = tokio::time::timeout(Duration::from_secs(8), run_to_end(url, both(Duration::from_mins(5))))
            .await
            .expect("an endless error body must not hold the request");
        match events.last() {
            Some(AssistantEvent::Error { message, .. }) => {
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.starts_with("400 xxx"), "{}", &text[..20.min(text.len())]);
            }
            other => panic!("expected the 400, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_response_head_wait_has_its_own_limit_apart_from_the_body_idle_limit() {
        let (url, _) = silent_server().await;
        let limits = StreamLimits {
            head: Duration::from_millis(100),
            idle: Duration::from_mins(10),
            local: false,
        };
        // The head limit ends the wait at once; a wait on the body limit would run past this bound.
        let events = tokio::time::timeout(Duration::from_secs(5), run_to_end(url, limits))
            .await
            .expect("the head limit, not the body limit, ends the silent request");
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { message, .. })
                if message.error_message.as_deref().unwrap_or_default().contains("stalled")),
            "{events:?}"
        );
    }
}

#[cfg(test)]
mod renewal_tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use spidair_types::{AssistantEvent, BoxFuture, CancelToken, Model, Secret};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::stall_tests::Quiet;
    use super::{HttpRequest, StreamLimits, run};
    use crate::{BearerToken, Renew};

    /// Renews a rejected `stale` token with `fresh` (none: declines), counting the calls.
    struct Renewer {
        fresh: Option<&'static str>,
        calls: AtomicUsize,
    }

    impl Renew for Renewer {
        fn renew<'a>(&'a self, rejected: &'a str) -> BoxFuture<'a, Option<Secret>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                (rejected == "stale")
                    .then(|| self.fresh.map(|s| Secret(s.to_owned())))
                    .flatten()
            })
        }
    }

    /// The `authorization` header of a raw HTTP request (empty when it has none).
    fn authorization_of(request: &str) -> String {
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.trim().to_owned())
            .unwrap_or_default()
    }

    /// The answer to a request whose `authorization` is `auth`: the stream when it is `accepted`'s bearer, else a 401.
    fn gate_response(auth: &str, accepted: &str) -> String {
        if auth == format!("Bearer {accepted}") {
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: one\n\n".to_owned()
        } else {
            let body = r#"{"error":"token expired"}"#;
            format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
        }
    }

    /// A local endpoint that accepts only the bearer token `accepted` and answers any other with a 401. Returns its URL
    /// and the `authorization` header of each request, in order.
    async fn gate(accepted: &'static str) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let auth = authorization_of(&String::from_utf8_lossy(&buf[..n]));
                let response = gate_response(&auth, accepted);
                log.lock().expect("log").push(auth);
                let _ = sock.write_all(response.as_bytes()).await;
            }
        });
        (url, seen)
    }

    /// One request to `url` sent with `token` (its `authorization` header is the stored token, as the providers build it).
    async fn run_with(url: String, token: BearerToken) -> Vec<AssistantEvent> {
        let sent = format!("Bearer {}", token.get().0);
        let mut req = HttpRequest::new(url, [], Some(("authorization", sent.as_str())), &json!({})).expect("request");
        req.bearer = Some(token);
        let (tx, mut rx) = mpsc::channel(64);
        let limits = StreamLimits {
            head: Duration::from_secs(5),
            idle: Duration::from_secs(5),
            local: false,
        };
        run(
            reqwest::Client::new(),
            req,
            Quiet,
            Model::default(),
            CancelToken::new(),
            tx,
            limits,
        )
        .await;
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    #[tokio::test]
    async fn a_401_renews_the_token_and_retries_once_with_the_fresh_one() {
        let (url, seen) = gate("fresh").await;
        let renewer = std::sync::Arc::new(Renewer {
            fresh: Some("fresh"),
            calls: AtomicUsize::new(0),
        });
        let token = BearerToken::with_renewer(Secret("stale".into()), renewer.clone());
        let events = run_with(url, token.clone()).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Done { .. })),
            "the retry with the fresh token succeeds: {:?}",
            events.last()
        );
        assert_eq!(*seen.lock().expect("log"), ["Bearer stale", "Bearer fresh"]);
        assert_eq!(renewer.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            token.get().0,
            "fresh",
            "the renewed token is stored for the next request"
        );
    }

    #[tokio::test]
    async fn a_second_401_after_the_renewal_ends_the_request_with_the_error() {
        let (url, seen) = gate("other").await;
        let renewer = std::sync::Arc::new(Renewer {
            fresh: Some("fresh"),
            calls: AtomicUsize::new(0),
        });
        let token = BearerToken::with_renewer(Secret("stale".into()), renewer.clone());
        let events = run_with(url, token).await;
        match events.last() {
            Some(AssistantEvent::Error { message, .. }) => {
                let text = message.error_message.as_deref().unwrap_or_default();
                assert!(text.starts_with("401"), "the 401 is the error: {text}");
            }
            other => panic!("expected the second 401 to end the request, got {other:?}"),
        }
        assert_eq!(*seen.lock().expect("log"), ["Bearer stale", "Bearer fresh"]);
        assert_eq!(renewer.calls.load(Ordering::SeqCst), 1, "one renewal per request");
    }

    #[tokio::test]
    async fn a_401_with_a_renewer_that_declines_ends_the_request_at_once() {
        let (url, seen) = gate("fresh").await;
        let renewer = std::sync::Arc::new(Renewer {
            fresh: None,
            calls: AtomicUsize::new(0),
        });
        let token = BearerToken::with_renewer(Secret("stale".into()), renewer.clone());
        let events = run_with(url, token).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { .. })),
            "no token, no retry: {:?}",
            events.last()
        );
        assert_eq!(*seen.lock().expect("log"), ["Bearer stale"]);
        assert_eq!(renewer.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_401_without_a_renewer_ends_the_request_at_once() {
        let (url, seen) = gate("fresh").await;
        let events = run_with(url, BearerToken::new(Secret("stale".into()))).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { .. })),
            "{:?}",
            events.last()
        );
        assert_eq!(*seen.lock().expect("log"), ["Bearer stale"]);
    }
}

#[cfg(test)]
mod retry_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use spidair_types::{AssistantEvent, CancelToken, Model};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::mpsc;

    use super::stall_tests::sse_server;
    use super::{HttpRequest, StreamLimits, run};
    use crate::anthropic::Stream as AnthropicStream;

    const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n";
    const OVERLOADED: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    const TEXT_START: &str = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
    const HALF_TEXT: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"half\"}}\n\n";
    const WHOLE_ANSWER: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Four.\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

    /// A local server whose n-th connection gets `responses[n]` (the last one repeats), and counts the connections. An
    /// empty response is never answered: the socket is held open.
    async fn answering_in_turn(responses: Vec<String>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/messages", listener.local_addr().expect("address"));
        let count = Arc::new(AtomicUsize::new(0));
        let served = Arc::clone(&count);
        let responses = Arc::new(responses);
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let n = served.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(answer_once(sock, responses[n.min(responses.len() - 1)].clone()));
            }
        });
        (url, count)
    }

    /// Reads one request from `sock` and answers it with `response`, or never answers when it is empty.
    async fn answer_once(mut sock: TcpStream, response: String) {
        let mut buf = [0u8; 8192];
        let _ = sock.read(&mut buf).await;
        if response.is_empty() {
            tokio::time::sleep(Duration::from_mins(10)).await;
        } else {
            let _ = sock.write_all(response.as_bytes()).await;
        }
    }

    /// Runs one Anthropic request to `url` with `limits`; returns every event sent.
    async fn run_anthropic(url: String, limits: StreamLimits) -> Vec<AssistantEvent> {
        let req = HttpRequest::new(url, [], None, &json!({})).expect("request");
        let (tx, mut rx) = mpsc::channel(64);
        run(
            reqwest::Client::new(),
            req,
            AnthropicStream::new(false, Vec::new()),
            Model::default(),
            CancelToken::new(),
            tx,
            limits,
        )
        .await;
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        events
    }

    fn limits(head: Duration, local: bool) -> StreamLimits {
        StreamLimits {
            head,
            idle: Duration::from_secs(5),
            local,
        }
    }

    #[tokio::test]
    async fn an_overloaded_error_before_any_content_is_sent_again_and_the_second_answer_is_the_stream() {
        let first = format!("{SSE_HEAD}{MESSAGE_START}{OVERLOADED}");
        let second = format!("{SSE_HEAD}{MESSAGE_START}{TEXT_START}{WHOLE_ANSWER}");
        let (url, count) = answering_in_turn(vec![first, second]).await;
        let events = run_anthropic(url, limits(Duration::from_secs(5), false)).await;
        match events.last() {
            Some(AssistantEvent::Done { message, .. }) => {
                assert_eq!(message.text(), "Four.", "the second answer is the whole stream");
            }
            other => panic!("expected Done after the retry, got {other:?}"),
        }
        assert!(
            !events.iter().any(|ev| matches!(ev, AssistantEvent::Error { .. })),
            "the failed attempt ends in no Error event: {events:?}"
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            2,
            "the overloaded request is sent exactly twice"
        );
    }

    #[tokio::test]
    async fn an_answer_longer_than_the_idle_limit_goes_on_while_its_text_arrives() {
        // Two seconds of text, 100 ms apart, under limits of one second.
        let mut events = vec![MESSAGE_START, TEXT_START];
        events.extend([HALF_TEXT; 20]);
        events.push(WHOLE_ANSWER);
        let url = sse_server(events, Duration::from_millis(100), Duration::ZERO).await;
        let one_second = StreamLimits {
            idle: Duration::from_secs(1),
            ..limits(Duration::from_secs(1), false)
        };
        let events = run_anthropic(url, one_second).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Done { message, .. }) if message.text().ends_with("halfFour.")),
            "{:?}",
            events.last()
        );
    }

    /// Gemini's 429 with the `delay` its `RetryInfo` names, for a quota `id` of `limit` requests (the text and the shape are
    /// the API's own).
    fn gemini_limit(delay: &str, id: &str, limit: &str) -> String {
        let body = json!({"error": {
            "code": 429,
            "message": format!("You exceeded your current quota, please check your plan and billing details. Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_requests, limit: {limit}, model: gemini-3-pro\nPlease retry in 30.5s."),
            "status": "RESOURCE_EXHAUSTED",
            "details": [
                {"@type": "type.googleapis.com/google.rpc.Help", "links": []},
                {"@type": "type.googleapis.com/google.rpc.QuotaFailure", "violations": [{"quotaId": id}]},
                {"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay},
            ],
        }})
        .to_string();
        format!(
            "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    const PER_MINUTE: &str = "GenerateRequestsPerMinutePerProjectPerModel-FreeTier";
    const PER_DAY: &str = "GenerateRequestsPerDayPerProjectPerModel-FreeTier";

    #[tokio::test]
    async fn a_gemini_per_minute_limit_waits_the_delay_it_names_and_is_sent_again() {
        let answer = format!("{SSE_HEAD}{MESSAGE_START}{TEXT_START}{WHOLE_ANSWER}");
        let (url, count) = answering_in_turn(vec![gemini_limit("0.2s", PER_MINUTE, "10"), answer]).await;
        let events = run_anthropic(url, limits(Duration::from_secs(5), false)).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Done { message, .. }) if message.text() == "Four."),
            "the limit clears after the delay: {:?}",
            events.last()
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_gemini_quota_that_does_not_clear_in_a_minute_is_not_sent_again() {
        ends_after_one_request(&gemini_limit("3600s", PER_MINUTE, "10")).await;
    }

    #[tokio::test]
    async fn a_used_up_gemini_day_is_not_sent_again_though_it_names_a_short_delay() {
        ends_after_one_request(&gemini_limit("0.2s", PER_DAY, "250")).await;
        ends_after_one_request(&gemini_limit("0.2s", "DailyRequestsPerProject", "250")).await;
    }

    #[tokio::test]
    async fn a_gemini_model_without_a_quota_is_not_sent_again() {
        ends_after_one_request(&gemini_limit("0.2s", PER_MINUTE, "0")).await;
    }

    #[tokio::test]
    async fn a_gemini_quota_of_a_fraction_is_a_quota_and_its_delay_is_waited_for() {
        let answer = format!("{SSE_HEAD}{MESSAGE_START}{TEXT_START}{WHOLE_ANSWER}");
        let (url, count) = answering_in_turn(vec![gemini_limit("0.01s", PER_MINUTE, "0.5"), answer]).await;
        let events = run_anthropic(url, limits(Duration::from_secs(5), false)).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Done { message, .. }) if message.text() == "Four."),
            "{:?}",
            events.last()
        );
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    /// The first answer is final: the consumer gets it as an error that is not retryable. A second request would be
    /// answered with text.
    async fn ends_after_one_request(first: &str) {
        let answer = format!("{SSE_HEAD}{MESSAGE_START}{TEXT_START}{WHOLE_ANSWER}");
        let (url, count) = answering_in_turn(vec![first.to_owned(), answer]).await;
        let events = run_anthropic(url, limits(Duration::from_secs(5), false)).await;
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { retryable: false, .. })),
            "{first}: {:?}",
            events.last()
        );
        assert_eq!(count.load(Ordering::SeqCst), 1, "{first}");
    }

    #[tokio::test]
    async fn a_stream_that_failed_after_text_reached_the_consumer_is_not_sent_again() {
        let first = format!("{SSE_HEAD}{MESSAGE_START}{TEXT_START}{HALF_TEXT}{OVERLOADED}");
        let (url, count) = answering_in_turn(vec![first]).await;
        let events = run_anthropic(url, limits(Duration::from_secs(5), false)).await;
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AssistantEvent::TextDelta { delta, .. } if delta == "half")),
            "the text reached the consumer: {events:?}"
        );
        assert!(
            matches!(events.last(), Some(AssistantEvent::Error { .. })),
            "the stream ends with its error: {events:?}"
        );
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "a request with content is not sent again"
        );
    }

    #[tokio::test]
    async fn a_local_endpoint_head_timeout_is_not_retried() {
        let (url, count) = answering_in_turn(vec![String::new()]).await;
        let events = tokio::time::timeout(
            Duration::from_secs(5),
            run_anthropic(url, limits(Duration::from_millis(200), true)),
        )
        .await
        .expect("the head limit ends the silent request");
        match events.last() {
            Some(AssistantEvent::Error { retryable, message, .. }) => {
                assert!(!retryable, "a local head timeout is final");
                assert!(
                    message.error_message.as_deref().unwrap_or_default().contains("stalled"),
                    "{message:?}"
                );
            }
            other => panic!("expected the timeout to end the stream, got {other:?}"),
        }
        assert_eq!(count.load(Ordering::SeqCst), 1, "a local head timeout is sent once");
    }
}
