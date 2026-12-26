//! The RPC loop: reads commands from stdin, runs them against the agent, and writes responses and events to stdout.
//!
//! Three tasks share the work. The command loop (this task) reads one JSON line at a time and dispatches it (see
//! `commands`). A writer task is the only one that writes to `output`; every line goes through its queue, so
//! responses and events never interleave mid-line. A pump task turns each `AgentEvent` into Pi's event lines (see
//! [`events::map_event`]). `agent_settled` is an event of its own, decided by the agent under the same lock as
//! `agent_end`, so the pump only maps it: a follow-up that starts after the settle cannot change its line.
//!
//! The `ask_user_question` dialogs (`dialogs`, `questionnaire`) run on tasks of their own: a question waiting for its
//! answer does not hold the command loop, so `get_state` or `abort` are still served. Their answers come back as
//! `extension_ui_response` lines, which the command loop hands to the waiting dialog.
//!
//! Stdout carries the protocol only: nothing else in this crate may print.

mod commands;
mod compact;
mod dialogs;
mod models;
mod questionnaire;
mod runs;
mod sessions;
mod state;
mod usage;

pub use models::{
    checked_thinking, fixed_effort_refusal, off_refusal, sent_level, set_thinking, set_thinking_unless_fixed,
    supported_thinking_levels, switch_model,
};

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::Value;
use spidair_agent::{Agent, AgentEvents};
use spidair_ask::AskRequest;
use spidair_budget::Limits;
use spidair_types::{AgentEvent, BoxFuture, Message, Model, Provider, ThinkingLevel};
use spidair_usage::UsageService;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::events;
use crate::protocol;
use dialogs::Dialogs;

/// What one [`Host::refresh_models`] read produced, and which read it was: `generation` grows with every refresh of
/// that host, so a caller can tell two answers apart and drop the one an older read produced. Two refreshes (the
/// start's own fill and a Ctrl+R) may answer in either order, and the newest read's list is the one to show.
#[derive(Debug, Clone, Default)]
pub struct Refresh {
    /// Monotonic per host: a read that started later has a higher one (0 when the host cannot refresh).
    pub generation: u64,
    /// The models with credentials.
    pub models: Vec<Model>,
    /// One error per source that failed (`openai: 401`, `omniroute: offline`).
    pub errors: Vec<String>,
}

/// What the RPC host (the `spidair` binary) provides: the model catalogue and the way to reach a model's provider.
pub trait Host: Send + Sync {
    /// The models the user can select (Pi's `get_available_models`).
    fn available_models(&self) -> Vec<Model>;

    /// Sets the prompt-cache lifetime (`true` is 1 h) of the providers this host builds from now on, and returns whether
    /// it changed. A host that builds no providers with a cache lifetime keeps the default: nothing changed.
    fn set_long_retention(&self, _long: bool) -> bool {
        false
    }

    /// Re-runs the sources of the model catalogue (`models.json` and the stored catalog, and every discovery
    /// provider's `/models`): the models with credentials and one error per source that failed, as `source: reason`
    /// (`openai: 401`, `omniroute: offline`), under the [`Refresh::generation`] of this read. A host whose catalogue
    /// cannot change answers the models it has, no errors and generation 0.
    fn refresh_models(&self) -> BoxFuture<'_, Refresh> {
        Box::pin(async {
            Refresh {
                models: self.available_models(),
                ..Refresh::default()
            }
        })
    }

    /// Re-reads the model files after something in this process wrote one (`models.json`'s `modelOverrides.subagent`
    /// from the `/model` panel's Ctrl+D) and serves the result: the next list the panel shows is the file's. No
    /// network: this is the read a write needs, not a refresh. A host whose catalogue cannot change answers the
    /// models it has; a source that cannot be read is a reason (`models.json: ...`).
    fn reread_models(&self) -> Result<Vec<Model>, String> {
        Ok(self.available_models())
    }

    /// The sources the catalogue came from, one line each (`models.dev: fetched now (opencode 146, opencode-go 45)`):
    /// what the `/model` panel shows under its list, so "nothing is new" reads differently from "the fetch failed".
    /// A host with no such source answers nothing.
    fn model_sources(&self) -> Vec<String> {
        Vec::new()
    }

    /// The provider that serves `model`, or the reason it cannot be built (no credentials, unknown API).
    fn provider_for(&self, model: &Model) -> Result<Arc<dyn Provider>, String>;

    /// Re-reads the stored credentials (a `/login` changed them). The default host has none to re-read.
    fn reload_credentials(&self) -> Result<(), String> {
        Ok(())
    }

    /// The usage service behind the `usage` command. `None` (the default): the command answers with an empty list.
    fn usage(&self) -> Option<Arc<UsageService>> {
        None
    }

    /// Sets the run's limits (the `budget` command). The default refuses: a host that keeps no run budget has none to set.
    fn set_run_limits(&self, _limits: Limits) -> Result<(), String> {
        Err("budget is not supported by this host".to_owned())
    }

    /// Called once for each `prompt` the agent accepts, before its run starts: the host may change the text the run
    /// gets (the workspace brief) and queue a message ahead of it (skill text). `history` is the agent's messages so
    /// far. The default leaves the prompt as it is. The wire protocol is not affected.
    fn prepare_prompt(&self, text: &str, _history: &[Message]) -> Prepared {
        Prepared {
            text: text.to_owned(),
            steer: None,
        }
    }

    /// Waits until the session has written the events the agent emitted so far. The pump writes an `agent_end` line only
    /// after this returns, so a client that reads the session file on that line finds the run in it. The default keeps
    /// no session and returns at once.
    fn session_saved(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// Starts a new session in the host's store and returns its identity (Pi's `newSession`). The default keeps no
    /// sessions, so it fails.
    fn new_session(&self) -> BoxFuture<'_, Result<ServeInfo, String>> {
        Box::pin(async { Err("this host keeps no sessions".to_owned()) })
    }

    /// Records a model switch in the session, with the thinking level when it changed (Pi's `setModel`). The default
    /// keeps nothing.
    fn record_model(
        &self,
        _provider: &str,
        _model_id: &str,
        _thinking: Option<ThinkingLevel>,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Records a thinking level change in the session (Pi's `setThinkingLevel` appends it when the level changes).
    /// The default keeps nothing.
    fn record_thinking(&self, _level: ThinkingLevel) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Records the session's name in the session (Pi's `setSessionName`) and returns the name as stored. The default
    /// keeps nothing and returns the name trimmed (the store does the line-break cleanup).
    fn record_session_name(&self, name: &str) -> BoxFuture<'_, Result<String, String>> {
        let name = name.trim().to_owned();
        Box::pin(async move { Ok(name) })
    }
}

/// A prompt as the run gets it (see [`Host::prepare_prompt`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prepared {
    /// The user message text.
    pub text: String,
    /// A message queued as steering before the user message, so the run starts with it.
    pub steer: Option<Message>,
}

/// Session identity reported by `get_state`.
#[derive(Debug, Clone)]
pub struct ServeInfo {
    /// Session id.
    pub session_id: String,
    /// Session file, when the session is persisted (`None` for `--no-session`).
    pub session_file: Option<PathBuf>,
    /// The session's name, when it has one (Pi's `sessionName`).
    pub session_name: Option<String>,
}

/// What the command handlers share: the agent, the session identity, the host, and the output queue. The identity
/// changes with `new_session` and `set_session_name`.
pub(crate) struct Context {
    agent: Agent,
    info: Mutex<ServeInfo>,
    host: Arc<dyn Host>,
    usage: Option<Arc<UsageService>>,
    out: mpsc::UnboundedSender<Value>,
    dialogs: Arc<Dialogs>,
    compacting: Arc<compact::Compacting>,
}

impl Context {
    /// A copy of the session identity.
    pub(crate) fn info(&self) -> ServeInfo {
        self.info.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Changes the session identity.
    pub(crate) fn update_info(&self, change: impl FnOnce(&mut ServeInfo)) {
        change(&mut self.info.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// A success response (`data` omitted when `None`).
    pub(crate) fn ok(&self, id: Option<&str>, command: &str, data: Option<Value>) {
        self.send(protocol::success(id, command, data));
    }

    /// A failure response with Pi's `error` text.
    pub(crate) fn fail(&self, id: Option<&str>, command: &str, message: &str) {
        self.send(protocol::failure(id, command, message));
    }

    /// Queues one output line. A closed writer is handled by the command loop, which then stops.
    pub(crate) fn send(&self, line: Value) {
        let _ = self.out.send(line);
    }

    /// True once the writer task has stopped (its output failed).
    fn is_closed(&self) -> bool {
        self.out.is_closed()
    }
}

/// Serves RPC commands from `input` until EOF, writing one JSON line per reply or event to `output`.
///
/// `asks` carries the `ask_user_question` calls of the session's tool; each one is shown as an `extension_ui_request`
/// dialog and answered by an `extension_ui_response` line. A closed `asks` channel means no questions.
///
/// On EOF the agent is shut down: a running run is aborted, and `serve` returns once its last events (`agent_end`,
/// `agent_settled`) are written and flushed. Errors are read or write failures on the two streams.
pub async fn serve<R, W>(
    agent: Agent,
    info: ServeInfo,
    host: Arc<dyn Host>,
    asks: mpsc::UnboundedReceiver<AskRequest>,
    input: R,
    output: W,
) -> Result<(), io::Error>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let writer = tokio::spawn(write_lines(out_rx, output));
    // Subscribed before any command runs, so every event of every run reaches the pump.
    let events = agent.subscribe();
    let (stop_tx, stop_rx) = oneshot::channel();
    let pump = tokio::spawn(pump(events, out_tx.clone(), Arc::clone(&host), stop_rx));
    let usage = host.usage();
    let dialogs = Arc::new(Dialogs::new(out_tx.clone()));
    let (asks_stop_tx, asks_stop_rx) = oneshot::channel();
    let asks_task = tokio::spawn(dialogs::serve_asks(asks, Arc::clone(&dialogs), asks_stop_rx));
    let cx = Context {
        agent: agent.clone(),
        info: Mutex::new(info),
        host,
        usage,
        out: out_tx,
        dialogs,
        compacting: Arc::new(compact::Compacting::default()),
    };

    let read_result = read_commands(&cx, input).await;
    // Finishes the run (its events are emitted before shutdown returns), then drains the pump. The run's end drops
    // the open questions' replies, so their walks end before the dialogs task is stopped. A compaction is
    // cancelled by the shutdown when it runs; one that has not started yet runs to its end (its entry is kept).
    agent.shutdown().await;
    cx.compacting.finish().await;
    let _ = stop_tx.send(());
    let pump_result = join(pump).await;
    let _ = asks_stop_tx.send(());
    join(asks_task).await?;
    drop(cx);
    let write_result = join(writer).await?;
    pump_result?;
    read_result?;
    write_result
}

/// Reads and dispatches command lines until EOF or until the writer has stopped. A dialog answer is handed to its
/// dialog and gets no reply; a blank line is skipped.
async fn read_commands<R>(cx: &Context, input: R) -> io::Result<()>
where
    R: AsyncBufRead + Unpin,
{
    let mut lines = input.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = extension_ui_response(&line) {
            cx.dialogs.answer(&response);
            continue;
        }
        match protocol::parse_line(&line) {
            Ok(command) => commands::dispatch(cx, command).await,
            Err(error) => cx.fail(error.id(), error.command(), &error.message()),
        }
        if cx.is_closed() {
            break;
        }
    }
    Ok(())
}

/// The line as an `extension_ui_response`, or `None` for any other line.
fn extension_ui_response(line: &str) -> Option<Value> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("extension_ui_response"))
}

/// The only writer of `output`: each line is written and flushed in order.
async fn write_lines<W>(mut rx: mpsc::UnboundedReceiver<Value>, mut output: W) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    while let Some(value) = rx.recv().await {
        output.write_all(protocol::to_line(&value).as_bytes()).await?;
        output.flush().await?;
    }
    Ok(())
}

/// Forwards every agent event, in order, as Pi event lines. On `stop` it forwards what is already queued and ends.
async fn pump(
    mut events: AgentEvents,
    out: mpsc::UnboundedSender<Value>,
    host: Arc<dyn Host>,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => {
                while let Ok(event) = events.try_recv() {
                    forward_when_saved(host.as_ref(), &out, &event).await;
                }
                break;
            }
            event = events.recv() => match event {
                Some(event) => forward_when_saved(host.as_ref(), &out, &event).await,
                None => break,
            },
        }
    }
}

/// [`forward`], and an `agent_end` first waits until the host's session has the run written (see
/// [`Host::session_saved`]): the session is written by its own task, which may still be behind the agent.
async fn forward_when_saved(host: &dyn Host, out: &mpsc::UnboundedSender<Value>, event: &AgentEvent) {
    if matches!(event, AgentEvent::AgentEnd { .. }) {
        host.session_saved().await;
    }
    forward(out, event);
}

/// Queues the Pi lines of one event. `agent_settled` is an event of its own (the agent decides it with `agent_end`),
/// so the pump only maps it, in order.
fn forward(out: &mpsc::UnboundedSender<Value>, event: &AgentEvent) {
    for line in events::map_event(event) {
        let _ = out.send(line);
    }
}

/// Serialises a value of the crate's wire types. These types have string keys and no custom serialisers, so this
/// cannot fail; `null` is the defensive fallback.
pub(crate) fn to_json<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Waits for a spawned task, mapping a panic to an I/O error.
async fn join<T>(handle: JoinHandle<T>) -> io::Result<T> {
    handle.await.map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::Notify;

    use super::*;

    #[test]
    fn extension_ui_responses_are_recognised() {
        assert!(extension_ui_response(r#"{"type":"extension_ui_response","id":"x"}"#).is_some());
        assert!(extension_ui_response(r#"{"type":"get_state"}"#).is_none());
        assert!(extension_ui_response("{not json").is_none());
        assert!(extension_ui_response(r#"{"type":5}"#).is_none());
    }

    /// A host whose session saves the run when the test notifies it.
    struct Saving {
        saved: Notify,
    }

    impl Host for Saving {
        fn available_models(&self) -> Vec<Model> {
            Vec::new()
        }

        fn provider_for(&self, _model: &Model) -> Result<Arc<dyn Provider>, String> {
            Err("no provider in this test".to_owned())
        }

        fn session_saved(&self) -> BoxFuture<'_, ()> {
            Box::pin(self.saved.notified())
        }
    }

    #[tokio::test]
    async fn an_agent_end_is_written_after_the_session_has_saved_the_run() {
        let host = Arc::new(Saving { saved: Notify::new() });
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        let event = AgentEvent::AgentEnd { messages: Vec::new() };
        let waiting_host = Arc::clone(&host);
        let forwarding = tokio::spawn(async move { forward_when_saved(waiting_host.as_ref(), &out_tx, &event).await });
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert!(!forwarding.is_finished(), "the agent_end waits for the save");
        assert!(out_rx.try_recv().is_err(), "no line before the save");
        host.saved.notify_one();
        forwarding.await.unwrap();
        let line = out_rx.try_recv().expect("the agent_end line after the save");
        assert_eq!(line["type"], "agent_end");
    }

    #[test]
    fn each_run_settles_once_in_order_even_when_a_follow_up_starts_after_it() {
        let (out_tx, mut out_rx) = mpsc::unbounded_channel();
        // Run one ends and settles; its settle handler starts run two, which ends aborted. The pump maps the events as
        // they come: the first settle is not lost to the second run's start.
        let events = [
            AgentEvent::AgentEnd { messages: Vec::new() },
            AgentEvent::AgentSettled { aborted: false },
            AgentEvent::AgentStart,
            AgentEvent::AgentEnd { messages: Vec::new() },
            AgentEvent::AgentSettled { aborted: true },
        ];
        for event in &events {
            forward(&out_tx, event);
        }
        let lines: Vec<Value> = std::iter::from_fn(|| out_rx.try_recv().ok()).collect();
        let types: Vec<&str> = lines.iter().filter_map(|v| v["type"].as_str()).collect();
        assert_eq!(
            types,
            [
                "agent_end",
                "agent_settled",
                "agent_start",
                "agent_end",
                "agent_settled"
            ]
        );
        assert_eq!(lines[1], json!({"type": "agent_settled", "aborted": false}));
        assert_eq!(lines[4], json!({"type": "agent_settled", "aborted": true}));
    }

    /// A host with one model that implements only what it must.
    struct Plain;

    impl Host for Plain {
        fn available_models(&self) -> Vec<Model> {
            vec![Model {
                provider: "p".into(),
                id: "only".into(),
                ..Model::default()
            }]
        }

        fn provider_for(&self, _model: &Model) -> Result<Arc<dyn Provider>, String> {
            Err("no provider in this test".to_owned())
        }
    }

    /// What the panels show for such a host: the models it has whatever is refreshed, and no source, no changed cache
    /// lifetime and no limit it did not take.
    #[tokio::test]
    async fn a_host_that_only_has_models_keeps_them_and_claims_nothing_else() {
        let ids = |models: Vec<Model>| -> Vec<String> { models.into_iter().map(|m| m.id).collect() };
        let refreshed = Plain.refresh_models().await;
        assert_eq!((refreshed.generation, refreshed.errors.len()), (0, 0));
        assert_eq!(ids(refreshed.models), ["only"]);
        assert_eq!(ids(Plain.reread_models().unwrap()), ["only"]);
        assert_eq!(Plain.model_sources(), Vec::<String>::new());
        assert!(!Plain.set_long_retention(true), "nothing changed");
        assert_eq!(
            Plain.set_run_limits(Limits::NONE).unwrap_err(),
            "budget is not supported by this host"
        );
    }
}
