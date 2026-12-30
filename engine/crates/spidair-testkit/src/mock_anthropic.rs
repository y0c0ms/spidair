//! A mock Anthropic Messages API over plain HTTP/1.1.
//!
//! Every request gets the next scripted [`Reply`]; requests and headers are recorded in arrival order. The SSE event
//! shapes are copied from `spidair-provider`'s test helpers (`tests/stream.rs`), so the real provider parses them.
//! The mock answers any path, so [`MockAnthropic::base_url`] has no `/v1` suffix: the provider appends `/v1/messages`
//! itself.
//!
//! It also accounts for its prompt cache the way the real API does: the `usage` it reports counts the units (the tools, the
//! system prompt, each block of each message) of the unchanged prefix of the previous request of the session as
//! `cache_read_input_tokens` and every unit after that as `cache_creation_input_tokens` (see `State::cache_usage`). A
//! prompt-cache gate reads those numbers back.
//!
//! It checks every body's shape with [`request_shape::check`] and the prompt-cache invariant ([`cache_invariant::check_pair`])
//! against the previous request of its session. A body the API would refuse, or a request that moves the cached prefix the
//! engine did not declare ([`MockAnthropic::expect_bust`]), is answered with a 400 and consumes no scripted reply. Every such
//! refusal is recorded ([`MockAnthropic::cache_violations`]), and dropping the mock with one fails the test.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::cache_invariant;
use crate::request_shape;

/// What the mock answers to one request.
pub enum Reply {
    /// A text block, streamed in two deltas.
    Text(String),
    /// A `tool_use` block with its input streamed as `input_json_delta`s (`stop_reason` `tool_use`). The next
    /// request, whatever the script holds, gets `then_text` as a text reply.
    ToolUse {
        /// The tool call id (`toolu_...`).
        id: String,
        /// The tool name the model asks for.
        name: String,
        /// The tool input; streamed as JSON text in two `input_json_delta`s.
        input: Value,
        /// The text answered to the request after this tool call.
        then_text: String,
    },
    /// A non-2xx JSON error with this body.
    Error {
        /// The HTTP status code.
        status: u16,
        /// The response body, sent as is.
        body: String,
    },
    /// A text block streamed in small deltas of a few characters each, with `chunk_delay` before each one, so a client
    /// can abort mid-stream. The message ends normally after the last delta.
    Slow {
        /// The complete text; the deltas concatenate to it.
        text: String,
        /// The pause before each text delta.
        chunk_delay: Duration,
    },
    /// A thinking block (its text, then its signature) followed by a text block: a reasoning model's answer.
    Thinking {
        /// The thinking text, streamed in two `thinking_delta`s.
        thinking: String,
        /// The signature the API returns with the thinking block; the engine must send it back unchanged.
        signature: String,
        /// The text block after the thinking block.
        text: String,
    },
}

/// The last request of one session: its number (1-based, in arrival order) and its body.
struct Earlier {
    number: usize,
    body: Value,
}

#[derive(Default)]
struct State {
    script: VecDeque<Reply>,
    pending_text: Option<String>,
    exhausted: usize,
    requests: Vec<Value>,
    headers: Vec<Vec<(String, String)>>,
    /// The last request of each session (see [`session_key`]): the base of the invariant and of the cache accounting.
    sessions: HashMap<String, Earlier>,
    /// The busts the test declared, in order; each is consumed by the next request that has an earlier one in its session.
    declared: VecDeque<String>,
    /// The engine's log, when the test takes the busts the engine announces in it (see [`MockAnthropic::accept_announced_busts`]).
    announced_in: Option<PathBuf>,
    /// The announcements accepted so far.
    announcements_used: usize,
    /// The invariant violations refused so far, as the 400 message names them.
    violations: Vec<String>,
    /// What the mock reported as reused and as freshly written tokens, per request.
    cache: Vec<(u64, u64)>,
}

/// The session a request belongs to: the session affinity header the engine sends when its provider asks for one, else the
/// mock as a whole (one session, as the engine sends no session id in the body).
fn session_key(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .find(|(name, _)| name == "x-session-affinity" || name == "x-session-id")
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

/// The text the engine prints for each prompt-cache bust it reports (`spidair-provider`'s cache warning).
const BUST_WARNING: &str = "Prompt cache will be busted";

/// Whether `log` has a bust announcement after the `used` ones already accepted.
fn has_unused_announcement(log: &str, used: usize) -> bool {
    log.matches(BUST_WARNING).count() > used
}

/// Accepts the next announced bust of the engine's log at `log`, if there is one; false otherwise.
fn announced_bust(log: Option<&Path>, used: &mut usize) -> bool {
    let Some(log) = log else {
        return false;
    };
    let text = std::fs::read_to_string(log).unwrap_or_default();
    if has_unused_announcement(&text, *used) {
        *used += 1;
        true
    } else {
        false
    }
}

/// About four characters per token, as the engine estimates.
fn tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// The `(cache_read, cache_creation)` tokens of `body` after `earlier`: every unit of the earlier request that is unchanged is
/// read from the cache, and the units from the first change on are written. A first request of a session shares nothing,
/// so all of it is a write.
fn cache_usage(earlier: Option<&Value>, body: &Value) -> (u64, u64) {
    let units = cache_invariant::cache_units(body);
    let read: u64 = earlier.map_or(0, |prev| {
        cache_invariant::cache_units(prev)
            .iter()
            .zip(&units)
            .take_while(|(old, new)| old == new)
            .map(|(old, _)| tokens(old))
            .sum()
    });
    let written = units.iter().map(|unit| tokens(unit)).sum::<u64>().saturating_sub(read);
    (read, written)
}

impl State {
    /// Admits one request: its shape, then the invariant against the previous request of its session. A request the API would
    /// refuse, or one that moves the prefix without a declared bust, is recorded and answered with its 400 message; a refused
    /// shape is recorded but leaves the session as it was.
    fn admit(&mut self, headers: &[(String, String)], body: Value) -> Result<(Reply, (u64, u64)), String> {
        if let Err(message) = request_shape::check(&body) {
            self.requests.push(body);
            self.headers.push(headers.to_vec());
            return Err(message);
        }
        let number = self.requests.len() + 1;
        let key = session_key(headers);
        let earlier = self.sessions.get(&key);
        let usage = cache_usage(earlier.map(|e| &e.body), &body);
        let verdict = match earlier {
            // A declared bust is consumed by the request it is declared for, whether or not the prefix moved.
            Some(earlier) => {
                let declared = self.declared.pop_front().is_some();
                match cache_invariant::check_pair(earlier.number, &earlier.body, number, &body) {
                    Err(why)
                        if !declared && !announced_bust(self.announced_in.as_deref(), &mut self.announcements_used) =>
                    {
                        Err(why)
                    }
                    _ => Ok(()),
                }
            }
            None => Ok(()),
        };
        self.cache.push(usage);
        self.sessions.insert(
            key,
            Earlier {
                number,
                body: body.clone(),
            },
        );
        self.requests.push(body);
        self.headers.push(headers.to_vec());
        match verdict {
            Ok(()) => Ok((self.next_reply(), usage)),
            Err(why) => {
                self.violations.push(why.clone());
                Err(why)
            }
        }
    }
}

impl State {
    fn next_reply(&mut self) -> Reply {
        if let Some(text) = self.pending_text.take() {
            return Reply::Text(text);
        }
        match self.script.pop_front() {
            Some(Reply::ToolUse {
                id,
                name,
                input,
                then_text,
            }) => {
                self.pending_text = Some(then_text.clone());
                Reply::ToolUse {
                    id,
                    name,
                    input,
                    then_text,
                }
            }
            Some(reply) => reply,
            None => {
                self.exhausted += 1;
                Reply::Text("mock: script exhausted".into())
            }
        }
    }
}

/// A running mock server. Dropping it does not stop the spawned accept loop until the runtime shuts down.
pub struct MockAnthropic {
    base_url: String,
    state: Arc<Mutex<State>>,
}

impl MockAnthropic {
    /// Binds `127.0.0.1` on a free port and serves `script` in order.
    #[expect(
        clippy::expect_used,
        reason = "a test server that cannot bind must fail the test loudly"
    )]
    pub async fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local address");
        let state = Arc::new(Mutex::new(State {
            script: script.into(),
            ..State::default()
        }));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(serve(sock, Arc::clone(&shared)));
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
        }
    }

    /// `http://127.0.0.1:PORT`, no trailing slash, no `/v1`.
    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    /// Appends `replies` to the script (`Reply::Text` when empty).
    pub fn push_replies(&self, replies: Vec<Reply>) {
        self.lock().script.extend(replies);
    }

    /// The parsed JSON bodies of the requests served so far, in order. An unparsable or chunked request gets a 400 and is
    /// not recorded.
    pub fn requests(&self) -> Vec<Value> {
        self.lock().requests.clone()
    }

    /// The number of requests served so far (answered or refused).
    pub fn request_count(&self) -> usize {
        self.lock().requests.len()
    }

    /// The headers of each request, in order; names are lowercased, values trimmed.
    pub fn headers(&self) -> Vec<Vec<(String, String)>> {
        self.lock().headers.clone()
    }

    /// How many requests were answered after the script ran out.
    pub fn exhausted(&self) -> usize {
        self.lock().exhausted
    }

    /// The `(cache_read, cache_creation)` tokens the mock reported for each request, in order.
    pub fn cache_usage(&self) -> Vec<(u64, u64)> {
        self.lock().cache.clone()
    }

    /// Declares that the next request of a session may move its cached prefix (a compaction rewrites the history, a model
    /// switch or a settings change busts it). The declaration covers that one request, and only that one: a declaration no
    /// request consumes is a violation too.
    pub fn expect_bust(&self, reason: &str) {
        self.lock().declared.push_back(reason.to_owned());
    }

    /// Declares that the next request of a session starts a new conversation (a `/new`, a print run with `--no-session`, a
    /// subagent child, a second process with its own session). It is not compared with the request before it. Call it
    /// after the last request of the previous conversation and before the first one of the new conversation.
    pub fn new_session(&self) {
        self.lock().declared.push_back("a new conversation".to_owned());
    }

    /// Takes each bust the engine announces in its log (`spidair.log`: the "Prompt cache will be busted" warning it prints
    /// before the busted request) as declared, as [`MockAnthropic::expect_bust`] does. A bust the log does not announce still
    /// fails: the test checks that the engine reports every bust it causes.
    pub fn accept_announced_busts(&self, log: PathBuf) {
        self.lock().announced_in = Some(log);
    }

    /// The prompt-cache violations refused so far, in order: each names the request, the message, the block and the first
    /// differing bytes. Dropping the mock with one (or with a declaration no request consumed) fails the test.
    pub fn cache_violations(&self) -> Vec<String> {
        let st = self.lock();
        let mut all = st.violations.clone();
        all.extend(
            st.declared
                .iter()
                .map(|reason| format!("declared {reason:?} was never reached by a request")),
        );
        all
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for MockAnthropic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let violations = self.cache_violations();
        assert!(
            violations.is_empty(),
            "the prompt cache invariant broke ({} violation(s)); see docs/engine/CACHE-INVARIANT.md:\n{}",
            violations.len(),
            violations.join("\n")
        );
    }
}

async fn serve(mut sock: TcpStream, state: Arc<Mutex<State>>) {
    let (headers, body) = match read_request(&mut sock).await {
        Ok(parts) => parts,
        Err(why) => {
            let msg = format!("mock: {why}");
            let raw = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{msg}",
                msg.len()
            );
            let _ = sock.write_all(raw.as_bytes()).await;
            let _ = sock.shutdown().await;
            return;
        }
    };
    let answer = {
        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
        // A body the API would refuse consumes no scripted reply: the request was not answered.
        st.admit(&headers, body)
    };
    let _ = match answer {
        Ok((reply, usage)) => respond(&mut sock, &reply, usage).await,
        Err(message) => sock.write_all(bad_request(&message).as_bytes()).await,
    };
    let _ = sock.shutdown().await;
}

/// The API's answer to a body that breaks the request shape.
fn bad_request(message: &str) -> String {
    let body = json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}}).to_string();
    format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Reads one request: the head, then `Content-Length` bytes of JSON body. Chunked request bodies are refused.
async fn read_request(sock: &mut TcpStream) -> Result<(Vec<(String, String)>, Value), String> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        fill(sock, &mut buf).await?;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let headers: Vec<(String, String)> = head
        .split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    if headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"))
    {
        return Err("chunked request bodies are not supported".into());
    }
    let len: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        fill(sock, &mut buf).await?;
    }
    let body = serde_json::from_slice(&buf[head_end..head_end + len]).map_err(|e| format!("body is not JSON: {e}"))?;
    Ok((headers, body))
}

async fn fill(sock: &mut TcpStream, buf: &mut Vec<u8>) -> Result<(), String> {
    let mut chunk = [0u8; 4096];
    let n = sock.read(&mut chunk).await.map_err(|e| format!("read: {e}"))?;
    if n == 0 {
        return Err("connection closed before the request was complete".into());
    }
    buf.extend_from_slice(&chunk[..n]);
    Ok(())
}

/// Writes the whole response for `reply` (`Connection: close`, so the body ends with the connection); `usage` is the
/// `(cache_read, cache_creation)` pair the request costs.
async fn respond(sock: &mut TcpStream, reply: &Reply, usage: (u64, u64)) -> std::io::Result<()> {
    match reply {
        Reply::Text(text) => sock.write_all(&sse(&text_events(text, usage))).await,
        Reply::ToolUse {
            id, name, input, ..
        } => sock.write_all(&sse(&tool_events(id, name, input, usage))).await,
        Reply::Error { status, body } => {
            sock.write_all(
                format!(
                    "HTTP/1.1 {status} Mock Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
        }
        Reply::Slow { text, chunk_delay } => stream_slow(sock, text, *chunk_delay, usage).await,
        Reply::Thinking {
            thinking,
            signature,
            text,
        } => sock.write_all(&sse(&thinking_events(thinking, signature, text, usage))).await,
    }
}

/// Writes the SSE head and the events of a text block, one text delta per `chunk_delay`.
async fn stream_slow(
    sock: &mut TcpStream,
    text: &str,
    chunk_delay: Duration,
    usage: (u64, u64),
) -> std::io::Result<()> {
    sock.write_all(SSE_HEAD.as_bytes()).await?;
    sock.write_all(message_start(usage).as_bytes()).await?;
    sock.write_all(block_start(0, &json!({"type": "text", "text": ""})).as_bytes())
        .await?;
    for piece in small_pieces(text) {
        tokio::time::sleep(chunk_delay).await;
        sock.write_all(block_delta(0, &json!({"type": "text_delta", "text": piece})).as_bytes())
            .await?;
    }
    sock.write_all(block_stop(0).as_bytes()).await?;
    for ev in message_end("end_turn") {
        sock.write_all(ev.as_bytes()).await?;
    }
    Ok(())
}

const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";

fn sse(events: &[String]) -> Vec<u8> {
    let mut out = SSE_HEAD.as_bytes().to_vec();
    for ev in events {
        out.extend_from_slice(ev.as_bytes());
    }
    out
}

fn text_events(text: &str, usage: (u64, u64)) -> Vec<String> {
    let mut events = vec![
        message_start(usage),
        block_start(0, &json!({"type": "text", "text": ""})),
    ];
    for piece in halves(text) {
        events.push(block_delta(0, &json!({"type": "text_delta", "text": piece})));
    }
    events.push(block_stop(0));
    events.extend(message_end("end_turn"));
    events
}

fn thinking_events(thinking: &str, signature: &str, text: &str, usage: (u64, u64)) -> Vec<String> {
    let mut events = vec![
        message_start(usage),
        block_start(0, &json!({"type": "thinking", "thinking": "", "signature": ""})),
    ];
    for piece in halves(thinking) {
        events.push(block_delta(0, &json!({"type": "thinking_delta", "thinking": piece})));
    }
    events.push(block_delta(
        0,
        &json!({"type": "signature_delta", "signature": signature}),
    ));
    events.push(block_stop(0));
    events.push(block_start(1, &json!({"type": "text", "text": ""})));
    for piece in halves(text) {
        events.push(block_delta(1, &json!({"type": "text_delta", "text": piece})));
    }
    events.push(block_stop(1));
    events.extend(message_end("end_turn"));
    events
}

fn tool_events(id: &str, name: &str, input: &Value, usage: (u64, u64)) -> Vec<String> {
    let mut events = vec![
        message_start(usage),
        block_start(0, &json!({"type": "tool_use", "id": id, "name": name, "input": {}})),
    ];
    let json = input.to_string();
    for piece in halves(&json) {
        events.push(block_delta(
            0,
            &json!({"type": "input_json_delta", "partial_json": piece}),
        ));
    }
    events.push(block_stop(0));
    events.extend(message_end("tool_use"));
    events
}

/// Splits `s` in two at a character boundary (the second half may be empty for one-character strings).
fn halves(s: &str) -> Vec<&str> {
    let mid = s.char_indices().nth(s.chars().count() / 2).map_or(s.len(), |(i, _)| i);
    [&s[..mid], &s[mid..]].into_iter().filter(|p| !p.is_empty()).collect()
}

/// Splits `s` into pieces of four characters (the last one may be shorter); empty for an empty string.
fn small_pieces(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    chars.chunks(4).map(|c| c.iter().collect()).collect()
}

fn event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// `usage` is `(cache_read_input_tokens, cache_creation_input_tokens)`; the whole input is accounted as either.
fn message_start(usage: (u64, u64)) -> String {
    let (read, created) = usage;
    event(
        "message_start",
        &json!({"type": "message_start", "message": {"id": "msg_mock", "model": "mock",
            "usage": {"input_tokens": 0, "output_tokens": 1,
                "cache_read_input_tokens": read, "cache_creation_input_tokens": created}}}),
    )
}

fn block_start(index: u64, block: &Value) -> String {
    event(
        "content_block_start",
        &json!({"type": "content_block_start", "index": index, "content_block": block}),
    )
}

fn block_delta(index: u64, delta: &Value) -> String {
    event(
        "content_block_delta",
        &json!({"type": "content_block_delta", "index": index, "delta": delta}),
    )
}

fn block_stop(index: u64) -> String {
    event(
        "content_block_stop",
        &json!({"type": "content_block_stop", "index": index}),
    )
}

fn message_end(stop_reason: &str) -> Vec<String> {
    vec![
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": 5}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announced_busts_are_used_one_each() {
        let log = "spidair: cache bust: Prompt cache will be busted: message 8 of 15 changed\nspidair: request refused (400)\n";
        assert!(has_unused_announcement(log, 0));
        assert!(!has_unused_announcement(log, 1));
        assert!(!has_unused_announcement("spidair: start 0.2.5\n", 0));
    }
}
