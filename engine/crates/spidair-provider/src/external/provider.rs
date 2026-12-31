//! [`ExternalProvider`]: lazy start, handshake, model list, login and streaming over one program.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, CancelToken, Error, Provider, Result, StopReason, StreamRequest,
};
use tokio::sync::mpsc;

use super::conn::{self, Crashes, Failure, Shared};
use super::wire::{Step, error_text, step, terminal};
use super::{Capabilities, ExternalSpec, Hello, LoginOutcome, LoginUi, PROTOCOL};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// Crashes allowed within [`CRASH_WINDOW`] before the program is not restarted any more.
const MAX_RESTARTS: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_mins(1);
/// Tries to find a usable program for one request (a program stopping at that moment is replaced).
const ATTEMPTS: usize = 3;

#[derive(Clone)]
struct Live {
    shared: Arc<Shared>,
    hello: Hello,
}

struct Inner {
    spec: ExternalSpec,
    live: Mutex<Option<Live>>,
    spawn_lock: tokio::sync::Mutex<()>,
    caps: Mutex<Option<Capabilities>>,
    crashes: Crashes,
}

/// A provider served by an external program (see the module docs). Cheap to clone; clones share the program.
#[derive(Clone)]
pub struct ExternalProvider {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ExternalProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ExternalProvider({})", self.inner.spec.name)
    }
}

impl ExternalProvider {
    /// A provider for `spec`. Nothing is started until the first request.
    pub fn new(spec: ExternalSpec) -> Self {
        Self {
            inner: Arc::new(Inner {
                spec,
                live: Mutex::new(None),
                spawn_lock: tokio::sync::Mutex::new(()),
                caps: Mutex::new(None),
                crashes: Arc::new(Mutex::new(VecDeque::new())),
            }),
        }
    }

    /// The provider name.
    pub fn name(&self) -> &str {
        &self.inner.spec.name
    }

    /// What the program said it supports in its last `hello`; `None` before the first one. Needs no start.
    pub fn known_capabilities(&self) -> Option<Capabilities> {
        *self.inner.caps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The program's `hello` answer (starts the program when needed).
    pub async fn hello(&self) -> Result<Hello> {
        Ok(self.live().await?.hello)
    }

    /// The program's models as raw JSON entries (`id`, `name`, `contextWindow`, `maxTokens`, `reasoning`,
    /// `thinkingLevels`, `input`); the config layer parses them.
    pub async fn list_models(&self) -> Result<Vec<Value>> {
        let data = self.call("list_models", json!({}), Some(LIST_TIMEOUT)).await?;
        match data {
            Value::Array(models) => Ok(models),
            _ => Err(self.fail("list_models answered with something that is not a list")),
        }
    }

    /// Runs the program's sign-in, asking `ui` whatever it asks. Needs the `login` capability.
    pub async fn login(&self, ui: Arc<dyn LoginUi>) -> Result<LoginOutcome> {
        let live = self.live().await?;
        if !live.hello.capabilities.login {
            return Err(Error::Config(format!("{} has no login", self.name())));
        }
        let _claim = live.shared.begin_login(ui)?;
        let answer = match live.shared.request("login", json!({}), None).await {
            Ok(a) => a,
            Err(Failure::Gone) => return Err(live.shared.exited_error(false)),
            Err(Failure::Failed(e)) => return Err(e),
        };
        if answer.get("type").and_then(Value::as_str) == Some("login_done") {
            return Ok(LoginOutcome {
                ok: answer.get("ok").and_then(Value::as_bool).unwrap_or(false),
                message: answer
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
        self.response_data(&answer, "login").map(|_| LoginOutcome {
            ok: false,
            message: String::new(),
        })
    }

    /// True while the program runs.
    pub fn is_running(&self) -> bool {
        self.current().is_some()
    }

    /// Stops the program (stdin closes, then its process tree is killed after 2 s). It starts again on the next
    /// request.
    pub async fn shutdown(&self) {
        let live = self.inner.live.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(live) = live {
            live.shared.request_stop();
            live.shared.wait_closed(Duration::from_secs(5)).await;
        }
    }

    fn fail(&self, what: &str) -> Error {
        Error::provider(None, format!("external provider {}: {what}", self.name()), false)
    }

    fn current(&self) -> Option<Live> {
        let mut slot = self.inner.live.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|l| !l.shared.usable()) {
            *slot = None;
        }
        slot.clone()
    }

    /// The running program, started and greeted first when needed.
    async fn live(&self) -> Result<Live> {
        if let Some(live) = self.current() {
            return Ok(live);
        }
        let _one_at_a_time = self.inner.spawn_lock.lock().await;
        if let Some(live) = self.current() {
            return Ok(live);
        }
        {
            let mut crashes = self.inner.crashes.lock().unwrap_or_else(PoisonError::into_inner);
            crashes.retain(|t| t.elapsed() < CRASH_WINDOW);
            if crashes.len() > MAX_RESTARTS {
                let n = crashes.len();
                return Err(self.fail(&format!("crashed {n} times in 60 s, not starting it again for now")));
            }
        }
        let shared = conn::spawn(&self.inner.spec, self.inner.crashes.clone())?;
        match self.greet(&shared).await {
            Ok(hello) => {
                *self.inner.caps.lock().unwrap_or_else(PoisonError::into_inner) = Some(hello.capabilities);
                let live = Live { shared, hello };
                *self.inner.live.lock().unwrap_or_else(PoisonError::into_inner) = Some(live.clone());
                Ok(live)
            }
            Err(e) => {
                shared.request_stop();
                Err(e)
            }
        }
    }

    async fn greet(&self, shared: &Arc<Shared>) -> Result<Hello> {
        let msg = json!({"protocol": PROTOCOL, "engine": env!("CARGO_PKG_VERSION")});
        let answer = match shared.request("hello", msg, Some(HELLO_TIMEOUT)).await {
            Ok(a) => a,
            Err(Failure::Gone) => return Err(shared.exited_error(false)),
            Err(Failure::Failed(e)) => return Err(e),
        };
        let data = self.response_data(&answer, "hello")?;
        let hello: Hello = serde_json::from_value(data).map_err(|e| self.fail(&format!("bad hello: {e}")))?;
        if hello.protocol != PROTOCOL {
            return Err(self.fail(&format!(
                "speaks protocol {}, this engine speaks protocol {PROTOCOL}",
                hello.protocol
            )));
        }
        Ok(hello)
    }

    /// The `data` of a successful response, or the failure it reports.
    fn response_data(&self, answer: &Value, command: &str) -> Result<Value> {
        if answer.get("success").and_then(Value::as_bool) == Some(true) {
            return Ok(answer.get("data").cloned().unwrap_or(Value::Null));
        }
        let why = answer.get("error").and_then(Value::as_str).unwrap_or("failed");
        Err(self.fail(&format!("{command}: {why}")))
    }

    /// One request/response round trip on the running program, started again if it was stopping.
    async fn call(&self, kind: &str, extra: Value, timeout: Option<Duration>) -> Result<Value> {
        for _ in 0..ATTEMPTS {
            let live = self.live().await?;
            match live.shared.request(kind, extra.clone(), timeout).await {
                Ok(answer) => return self.response_data(&answer, kind),
                Err(Failure::Gone) => {}
                Err(Failure::Failed(e)) => return Err(e),
            }
        }
        Err(self.fail("program keeps stopping"))
    }

    /// A program with the stream registered, or the error to report.
    async fn attach(&self) -> Result<(Live, String, mpsc::UnboundedReceiver<Value>, conn::Forget)> {
        for _ in 0..ATTEMPTS {
            let live = self.live().await?;
            let rid = live.shared.next_id("s");
            match live.shared.add_stream(&rid) {
                Ok((rx, forget)) => return Ok((live, rid, rx, forget)),
                Err(Failure::Gone) => {}
                Err(Failure::Failed(e)) => return Err(e),
            }
        }
        Err(self.fail("program keeps stopping"))
    }

    async fn run(self, req: StreamRequest, cancel: CancelToken, tx: mpsc::Sender<AssistantEvent>) {
        let mut acc = AssistantAccumulator::new(&req.model);
        if cancel.is_cancelled() {
            let _ = tx.send(aborted(&acc)).await;
            return;
        }
        let (prog, rid, rx, _forget) = match self.attach().await {
            Ok(a) => a,
            Err(e) => {
                let _ = tx
                    .send(terminal(&acc, StopReason::Error, Some(error_text(&e)), false))
                    .await;
                return;
            }
        };
        let body = stream_request(&req, &rid);
        if !prog.shared.send(&body) {
            let text = error_text(&prog.shared.exited_error(true));
            let _ = tx.send(terminal(&acc, StopReason::Error, Some(text), true)).await;
            return;
        }
        if tx.send(AssistantEvent::Start).await.is_err() {
            prog.shared.send(&json!({"type": "cancel", "requestId": rid}));
            return;
        }
        forward(
            &prog.shared,
            &rid,
            rx,
            &mut acc,
            &cancel,
            &tx,
            self.inner.spec.stream_silence,
        )
        .await;
    }
}

fn aborted(acc: &AssistantAccumulator) -> AssistantEvent {
    terminal(acc, StopReason::Aborted, Some("Request was aborted".into()), false)
}

/// Passes the events of stream `rid` on until the terminal one; cancellation, a lost program, and a program that
/// sends nothing for `silence` end it too (the last one as a retryable stall, after a `cancel` to the program).
#[expect(
    clippy::too_many_arguments,
    reason = "the stream's inputs; silence is the one the timeout needs"
)]
async fn forward(
    shared: &Shared,
    rid: &str,
    mut rx: mpsc::UnboundedReceiver<Value>,
    acc: &mut AssistantAccumulator,
    cancel: &CancelToken,
    tx: &mpsc::Sender<AssistantEvent>,
    silence: Duration,
) {
    let cancel_line = json!({"type": "cancel", "requestId": rid});
    loop {
        let raw = tokio::select! {
            () = cancel.cancelled() => {
                shared.send(&cancel_line);
                let _ = tx.send(aborted(acc)).await;
                return;
            }
            // The reader is gone while the program is silent: the program is told to cancel, so it stops generating the
            // answer nobody reads.
            () = tx.closed() => {
                shared.send(&cancel_line);
                return;
            }
            raw = tokio::time::timeout(silence, rx.recv()) => raw,
        };
        let Ok(raw) = raw else {
            shared.send(&cancel_line);
            let text = format!(
                "Connection stalled: the program sent nothing for {} s",
                silence.as_secs_f64()
            );
            let _ = tx.send(terminal(acc, StopReason::Error, Some(text), true)).await;
            return;
        };
        let Some(raw) = raw else {
            let text = error_text(&shared.exited_error(true));
            let _ = tx.send(terminal(acc, StopReason::Error, Some(text), true)).await;
            return;
        };
        let event = match step(raw) {
            Step::Skip => continue,
            Step::Bad(text) => {
                shared.log.output(&format!("stream line not understood: {text}"));
                continue;
            }
            Step::Event(ev) => {
                acc.apply(&ev);
                ev
            }
            Step::Done(reason) => terminal(acc, reason, None, false),
            Step::Fail {
                message,
                reason,
                retryable,
            } => terminal(acc, reason, Some(message), retryable),
        };
        let last = matches!(event, AssistantEvent::Done { .. } | AssistantEvent::Error { .. });
        if tx.send(event).await.is_err() {
            shared.send(&cancel_line);
            return;
        }
        if last {
            return;
        }
    }
}

impl Provider for ExternalProvider {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(self.clone().run(req, cancel, tx));
        rx
    }
}

/// The `stream` message of one request: the model, the context and the options. `options.reasoning` is the request's
/// effort, which the session fixes (see `spidair-agent`).
fn stream_request(req: &StreamRequest, request_id: &str) -> Value {
    json!({
        "type": "stream",
        "requestId": request_id,
        "model": req.model,
        "context": {"systemPrompt": req.system_prompt, "messages": req.messages, "tools": req.tools},
        "options": {
            "reasoning": req.thinking,
            "temperature": req.temperature,
            "maxTokens": req.effective_max_tokens(),
            "sessionId": req.session_id,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::recorded;

    #[test]
    fn a_level_change_moves_only_options_reasoning() {
        // No cache-safe switch here: the program is sent the request's level as `options.reasoning`, and nothing else moves.
        let model = spidair_types::Model {
            id: "agent".into(),
            api: super::super::EXTERNAL_API.into(),
            provider: "ext".into(),
            reasoning: true,
            ..spidair_types::Model::default()
        };
        let mut req = StreamRequest::new(model.clone());
        req.system_prompt = "be brief".into();
        req.thinking = spidair_types::ThinkingLevel::High;
        req.messages = recorded::thinking_history(&model);
        // The external wire nests the conversation under `context`: its fields are compared as the request's own.
        let flat = |body: Value| {
            let mut body = body;
            let context = body
                .as_object_mut()
                .expect("a request")
                .remove("context")
                .expect("a context");
            for (key, value) in context.as_object().expect("a context object") {
                body[key] = value.clone();
            }
            body
        };
        let mut previous = flat(stream_request(&req, "stream-1"));
        req.messages.push(recorded::answer(&model, "six"));
        req.messages.push(recorded::changed_turn("then 4 + 4?"));
        req.thinking = spidair_types::ThinkingLevel::Low;
        let next = flat(stream_request(&req, "stream-1"));
        assert_eq!(previous["options"]["reasoning"], "high");
        assert_eq!(next["options"]["reasoning"], "low");
        previous["options"]["reasoning"] = "low".into();
        recorded::assert_bytes_before_new_message_identical(&previous, &next, "messages");
    }

    #[test]
    fn a_provider_is_shown_by_its_name() {
        let provider = ExternalProvider::new(ExternalSpec::new("named", "no-such-program"));
        assert_eq!(format!("{provider:?}"), "ExternalProvider(named)");
    }

    #[tokio::test]
    async fn a_program_is_restarted_up_to_the_restart_limit_and_not_past_it() {
        let provider = ExternalProvider::new(ExternalSpec::new("crashy", "no-such-program-for-spidair-tests"));
        let crashes_at = |n: usize| {
            let mut crashes = provider.inner.crashes.lock().expect("crashes");
            crashes.clear();
            crashes.extend((0..n).map(|_| Instant::now()));
        };
        crashes_at(MAX_RESTARTS);
        let message = provider.live().await.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            !message.contains("crashed"),
            "{MAX_RESTARTS} crashes allow a restart: {message}"
        );
        crashes_at(MAX_RESTARTS + 1);
        let message = provider.live().await.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            message.contains(&format!("crashed {} times in 60 s", MAX_RESTARTS + 1)),
            "{message}"
        );
    }
}
