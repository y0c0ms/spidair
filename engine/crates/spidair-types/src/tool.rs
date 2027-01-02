//! The tool contract: schema, the object safe [`Tool`] trait, its context and outcomes (including background
//! jobs, LEAN-CORE.md "Background tool calls").

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

use crate::content::ContentBlock;
use crate::error::Result;
use crate::message::{Extra, ToolResultMessage};
use crate::provider::CancelToken;

/// A boxed `Send` future (what object safe async trait methods return).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A tool as the model sees it (Pi's `Tool`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    /// Name the model calls.
    pub name: String,
    /// What the tool does, for the model.
    pub description: String,
    /// JSON Schema of the arguments.
    pub parameters: Value,
    /// Constrained sampling of the arguments (Pi's `constrainedSampling`); `None` leaves the tool non-strict.
    #[serde(default, rename = "constrainedSampling", skip_serializing_if = "Option::is_none")]
    pub constrained_sampling: Option<ConstrainedSampling>,
}

/// How a tool's arguments are constrained while the model samples them (Pi's `constrainedSampling`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ConstrainedSampling {
    /// Sample the arguments against the tool's JSON Schema (`"type": "json_schema"`).
    JsonSchema {
        /// Whether the schema is enforced.
        strict: StrictMode,
    },
}

/// The strictness of a [`ConstrainedSampling`] request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StrictMode {
    /// Send the tool strict when its schema converts and the provider supports it, else non-strict.
    Prefer,
    /// Send the tool strict; fail when the schema cannot be converted or the provider cannot do it.
    Require,
}

/// What a tool produced (Pi's `AgentToolResult`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutput {
    /// Text and image blocks for the model.
    pub content: Vec<ContentBlock>,
    /// Tool specific data for the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// True when the tool failed.
    #[serde(default)]
    pub is_error: bool,
}

impl ToolOutput {
    /// A successful text result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::text(text)],
            details: None,
            is_error: false,
        }
    }

    /// A failed text result.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::text(text)
        }
    }

    /// Adds UI details.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// The tool result message for call `tool_call_id` of `tool_name`, stamped now.
    pub fn into_message(self, tool_call_id: impl Into<String>, tool_name: impl Into<String>) -> ToolResultMessage {
        ToolResultMessage {
            tool_call_id: tool_call_id.into(),
            tool_name: tool_name.into(),
            content: self.content,
            details: self.details,
            is_error: self.is_error,
            timestamp: crate::ids::now_ms(),
            duration_ms: None,
            extra: Extra::new(),
        }
    }
}

/// Where a running tool sends partial output (`tool_execution_update`); silently drops when nobody listens.
///
/// Also carries the agent's steering-waiting flag (see [`Preempt`]), for a tool that waits in the foreground and hands
/// control back when the operator writes.
#[derive(Debug, Clone, Default)]
pub struct ToolUpdates {
    tx: Option<mpsc::UnboundedSender<ToolOutput>>,
    steering: Option<watch::Receiver<bool>>,
    input: Option<watch::Receiver<bool>>,
    run: Option<CancelToken>,
}

impl ToolUpdates {
    /// A sender and the receiver the agent reads.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<ToolOutput>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx: Some(tx),
                steering: None,
                input: None,
                run: None,
            },
            rx,
        )
    }

    /// These updates, with the steering-waiting flag `rx` (the agent's queue sets it while a steer is queued).
    #[must_use]
    pub fn with_preempt(mut self, rx: watch::Receiver<bool>) -> Self {
        self.steering = Some(rx);
        self
    }

    /// These updates, with the input-waiting flag `rx` (set while any operator message is queued: a steer, a follow-up
    /// or a new prompt during a run).
    #[must_use]
    pub fn with_input(mut self, rx: watch::Receiver<bool>) -> Self {
        self.input = Some(rx);
        self
    }

    /// The preemption of this call: resolves while the operator's steer waits (see [`Preempt`]).
    pub fn preempt(&self) -> Preempt {
        Preempt(self.steering.clone())
    }

    /// Resolves while any operator message waits in the queues (see [`Preempt`]); never when the agent does not report
    /// them.
    pub fn input_pending(&self) -> Preempt {
        Preempt(self.input.clone())
    }

    /// Resolves when an operator message is queued after this call started (a steer, a follow-up or a prompt). A message
    /// already queued when the call starts does not resolve it: a follow-up waits for the turn's end, so a call that
    /// started while one waited would hand back at once, again and again. Never when the agent does not report them.
    pub fn input_arrives(&self) -> Arrival {
        let rx = self.input.clone().map(|mut rx| {
            rx.mark_unchanged();
            rx
        });
        Arrival(rx)
    }

    /// These updates, with `run`, the cancel token of the whole run (see [`ToolUpdates::interrupted`]).
    #[must_use]
    pub fn with_run(mut self, run: CancelToken) -> Self {
        self.run = Some(run);
        self
    }

    /// Whether a cancel of this call is the operator's interrupt of the waiting calls (Esc) and not the end of the run:
    /// the run goes on with the call's result. False when the agent does not report its run.
    pub fn interrupted(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.is_cancelled())
    }

    /// Sends a partial result; false when nobody listens.
    pub fn send(&self, partial: ToolOutput) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(partial).is_ok())
    }
}

/// The operator's request that a waiting tool call hand control back, so the agent can answer. It is not a cancel: the
/// call's work goes on (a command moves to the background, a wait returns), and the queued
/// message is delivered at the next batch boundary as before.
///
/// The steering queue is drained at every batch boundary, so the flag stays set for exactly the calls of the batch that
/// a queued steer reaches: a call that starts while a steer waits hands back at once.
#[derive(Debug)]
pub struct Preempt(Option<watch::Receiver<bool>>);

impl Preempt {
    /// Resolves while a steer of the operator is queued; never when the agent does not report them.
    pub async fn requested(&mut self) {
        let Some(rx) = self.0.as_mut() else {
            return std::future::pending().await;
        };
        let waiting = rx.wait_for(|steering| *steering).await.map(|_| ());
        if waiting.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The operator's message that arrives during a call (see [`ToolUpdates::input_arrives`]).
#[derive(Debug)]
pub struct Arrival(Option<watch::Receiver<bool>>);

impl Arrival {
    /// Resolves when the input flag turns on after the call started; never when the agent does not report them.
    pub async fn requested(&mut self) {
        let Some(rx) = self.0.as_mut() else {
            return std::future::pending().await;
        };
        loop {
            if rx.changed().await.is_err() {
                return std::future::pending().await;
            }
            if *rx.borrow_and_update() {
                return;
            }
        }
    }
}

/// What a tool gets besides its arguments.
#[derive(Debug, Clone, Default)]
pub struct ToolContext {
    /// Working directory of the session.
    pub cwd: PathBuf,
    /// Cancelled when the user aborts; tools stop promptly and return [`crate::Error::Aborted`] or a result.
    pub cancel: CancelToken,
    /// Partial output channel.
    pub updates: ToolUpdates,
}

/// A tool call running in the background (LEAN-CORE.md "Background tool calls").
///
/// The call ends at once with `receipt`; the agent delivers `result` as a follow-up message tied to the call.
#[derive(Debug)]
pub struct Job {
    /// Job id (`job-xxxxxxxx`), used by `job wait|status|cancel`.
    pub id: String,
    /// Short text the model gets at once (what is running, the job id).
    pub receipt: String,
    /// The eventual result; closes without a value when the job is dropped.
    pub result: oneshot::Receiver<ToolOutput>,
    /// Cancels the job.
    pub cancel: CancelToken,
    /// Files that grow while the job runs (a command's output log, a subagent run's session file). The watchdog
    /// reads their sizes: a job whose files grow is making progress. Empty when the job writes none.
    pub logs: Vec<PathBuf>,
    /// What the job reports as it runs (see [`JobProgress`]); `None` when it reports nothing. The agent forwards each
    /// report as an event until the sender ends with the job.
    pub progress: Option<mpsc::UnboundedReceiver<JobProgress>>,
    /// Work handed to subagent runs. Its result is always a job message (a result that ends within the agent's grace is
    /// otherwise answered in the call, as a command's or a search's is), and print mode's wait limit starts again at each
    /// sign of it.
    pub delegated: bool,
}

/// What a running [`Job`] reports to the agent (and so to the UI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobProgress {
    /// The process the job runs was started with this id.
    Pid(u32),
    /// The last non-blank line of the job's output so far (cut to a fixed length).
    LastLine(String),
}

/// The tool side of a [`Job`]: completes it and watches for cancellation.
#[derive(Debug)]
pub struct JobCompleter {
    /// The job id.
    pub id: String,
    /// Cancelled when the agent cancels the job.
    pub cancel: CancelToken,
    tx: oneshot::Sender<ToolOutput>,
}

impl Job {
    /// A new job with `receipt`, and its completer for the tool's background task.
    pub fn new(receipt: impl Into<String>) -> (Self, JobCompleter) {
        let id = crate::ids::new_job_id();
        let (tx, rx) = oneshot::channel();
        let cancel = CancelToken::new();
        let completer = JobCompleter {
            id: id.clone(),
            cancel: cancel.clone(),
            tx,
        };
        (
            Self {
                id,
                receipt: receipt.into(),
                result: rx,
                cancel,
                logs: Vec::new(),
                progress: None,
                delegated: false,
            },
            completer,
        )
    }
}

impl JobCompleter {
    /// Delivers the result; false when the job was dropped.
    pub fn complete(self, output: ToolOutput) -> bool {
        self.tx.send(output).is_ok()
    }

    /// True when the agent cancelled the job.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// How a tool call ended.
#[derive(Debug)]
pub enum ToolOutcome {
    /// Finished with a result.
    Done(ToolOutput),
    /// Keeps running in the background.
    Pending(Job),
}

/// A tool the agent can call. Object safe: the agent holds `Arc<dyn Tool>`.
pub trait Tool: Send + Sync {
    /// Name, description and JSON Schema for the model.
    fn definition(&self) -> ToolDef;

    /// `Some(reason)` when the tool cannot run on this machine: no login for its backend, no browser, no server.
    ///
    /// A dormant bundle leaves such a tool out when the tool set is built, so it is never declared, announced, searched
    /// or listed. A tool absent from the start stays absent for the session: the declared tool list is part of the
    /// prompt cache prefix, so it may grow but must not change under it. A tool that reports itself unavailable only
    /// when its bundle loads is skipped at that load, and `reason` is what the result says it was skipped for. The
    /// check must be cheap (a file read, a lookup on `PATH`).
    fn unavailable(&self) -> Option<String> {
        None
    }

    /// True when a tool that reports itself unavailable is still named in its bundle's `enable_tools` menu. Only a mode's
    /// stand-in for a tool the mode does not offer says so, so the menu is the same in every mode; any other unavailable
    /// tool stays out of the menu.
    fn listed_when_unavailable(&self) -> bool {
        false
    }

    /// The queue a call with `args` waits in: calls of one message that name the same queue run one after another, in the
    /// message's order (they drive one screen, say). `None`: beside the others, as every call by default.
    fn queue(&self, _args: &Value) -> Option<&'static str> {
        None
    }

    /// Runs call `call_id` with `args` (a JSON object, not yet validated against the schema).
    ///
    /// Bad arguments and ordinary failures are `Ok(ToolOutcome::Done(ToolOutput::error(..)))` so the model sees
    /// them; `Err` is for failures of the engine itself.
    fn execute(&self, call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Echo;

    impl Tool for Echo {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: "echo".into(),
                description: "Echoes".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            }
        }

        fn execute(&self, call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(std::future::ready(echo(&call_id, &args, &ctx)))
        }
    }

    fn echo(call_id: &str, args: &Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        if ctx.cancel.is_cancelled() {
            return Err(crate::Error::Aborted);
        }
        ctx.updates.send(ToolOutput::text("working"));
        if args.get("background").is_some() {
            let (job, done) = Job::new(format!("started {call_id}"));
            assert!(!done.is_cancelled());
            assert!(done.complete(ToolOutput::text("later")));
            return Ok(ToolOutcome::Pending(job));
        }
        Ok(ToolOutcome::Done(
            ToolOutput::text(args.to_string()).with_details(json!({"n": 1})),
        ))
    }

    #[tokio::test]
    async fn tool_runs_through_the_trait_object() {
        let tool: std::sync::Arc<dyn Tool> = std::sync::Arc::new(Echo);
        assert_eq!(
            serde_json::to_value(tool.definition()).unwrap()["parameters"],
            json!({"type": "object"})
        );
        let (updates, mut rx) = ToolUpdates::channel();
        let ctx = ToolContext {
            updates,
            ..ToolContext::default()
        };
        let out = tool.execute("c1".into(), json!({"a": 1}), ctx.clone()).await.unwrap();
        let ToolOutcome::Done(out) = out else {
            panic!("expected Done")
        };
        assert_eq!(out.content, [ContentBlock::text(r#"{"a":1}"#)]);
        assert_eq!(rx.recv().await.unwrap(), ToolOutput::text("working"));
        let msg = out.into_message("c1", "echo");
        assert_eq!(
            (msg.tool_call_id.as_str(), msg.tool_name.as_str(), msg.is_error),
            ("c1", "echo", false)
        );
        assert_eq!(msg.details, Some(json!({"n": 1})));

        let ToolOutcome::Pending(job) = tool
            .execute("c2".into(), json!({"background": true}), ctx.clone())
            .await
            .unwrap()
        else {
            panic!("expected Pending")
        };
        assert_eq!(job.receipt, "started c2");
        assert!(job.id.starts_with("job-"));
        assert_eq!(job.result.await.unwrap(), ToolOutput::text("later"));

        ctx.cancel.cancel();
        assert!(matches!(
            tool.execute("c3".into(), json!({}), ctx).await,
            Err(crate::Error::Aborted)
        ));
    }

    #[test]
    fn a_cancel_is_an_interrupt_only_while_the_run_goes_on() {
        assert!(!ToolUpdates::default().interrupted(), "no run is known");
        let run = CancelToken::new();
        let (updates, mut rx) = ToolUpdates::channel();
        let updates = updates.with_run(run.clone());
        assert!(updates.interrupted());
        assert!(updates.send(ToolOutput::text("kept")), "the channel is still there");
        assert_eq!(rx.try_recv().ok(), Some(ToolOutput::text("kept")));
        run.cancel();
        assert!(!updates.interrupted(), "the run itself ended");
    }

    #[tokio::test]
    async fn an_arrival_is_a_message_queued_after_the_call_started() {
        let short = std::time::Duration::from_millis(50);
        let (queued, input) = watch::channel(false);
        queued.send_replace(true);
        let mut arrival = ToolUpdates::default().with_input(input).input_arrives();
        let early = tokio::time::timeout(short, arrival.requested()).await;
        assert!(early.is_err(), "a message that was already queued");
        queued.send_replace(false);
        let taken = tokio::time::timeout(short, arrival.requested()).await;
        assert!(taken.is_err(), "the queue emptied");
        queued.send_replace(true);
        assert!(tokio::time::timeout(short, arrival.requested()).await.is_ok());
    }

    #[test]
    fn a_tool_is_available_unless_it_gives_a_reason() {
        assert_eq!(Echo.unavailable(), None);
        assert!(
            !Echo.listed_when_unavailable(),
            "a tool that is away is not in the menu either"
        );
    }

    #[test]
    fn constrained_sampling_wire_format() {
        let def = ToolDef {
            name: "read".into(),
            description: "Reads".into(),
            parameters: json!({"type": "object"}),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        };
        let wire = serde_json::to_value(&def).unwrap();
        assert_eq!(
            wire,
            json!({
                "name": "read",
                "description": "Reads",
                "parameters": {"type": "object"},
                "constrainedSampling": {"type": "json_schema", "strict": "prefer"}
            })
        );
        assert_eq!(serde_json::from_value::<ToolDef>(wire).unwrap(), def);

        let plain = ToolDef {
            constrained_sampling: None,
            ..def
        };
        let wire = serde_json::to_value(&plain).unwrap();
        assert!(wire.get("constrainedSampling").is_none());
        assert_eq!(serde_json::from_value::<ToolDef>(wire).unwrap(), plain);
        assert_eq!(
            serde_json::from_value::<ConstrainedSampling>(json!({"type": "json_schema", "strict": "require"})).unwrap(),
            ConstrainedSampling::JsonSchema {
                strict: StrictMode::Require
            }
        );
    }

    /// A queued steer resolves the preemption at once, for a call that starts while it waits too; with no agent to report
    /// steers the preemption never resolves.
    #[tokio::test]
    async fn a_queued_steer_resolves_the_preemption() {
        let (steering, rx) = watch::channel(false);
        let mut preempt = ToolUpdates::default().with_preempt(rx).preempt();
        let short = std::time::Duration::from_millis(20);
        assert!(tokio::time::timeout(short, preempt.requested()).await.is_err());
        steering.send_replace(true);
        tokio::time::timeout(short, preempt.requested()).await.unwrap();
        assert!(
            tokio::time::timeout(short, ToolUpdates::default().preempt().requested())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_queued_message_resolves_the_input_pending() {
        let (queued, rx) = watch::channel(false);
        let mut pending = ToolUpdates::default().with_input(rx).input_pending();
        let short = std::time::Duration::from_millis(20);
        assert!(tokio::time::timeout(short, pending.requested()).await.is_err());
        queued.send_replace(true);
        tokio::time::timeout(short, pending.requested()).await.unwrap();
        assert!(
            tokio::time::timeout(short, ToolUpdates::default().input_pending().requested())
                .await
                .is_err()
        );
    }

    #[test]
    fn job_cancel_and_drop() {
        let (job, done) = Job::new("r");
        job.cancel.cancel();
        assert!(done.is_cancelled());
        drop(job);
        assert!(!done.complete(ToolOutput::text("lost")));
        assert!(!ToolUpdates::default().send(ToolOutput::text("x")));
        let err = ToolOutput::error("bad");
        assert!(err.is_error);
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({"content": [{"type": "text", "text": "bad"}], "isError": true})
        );
    }

    #[test]
    fn a_tool_that_names_no_queue_runs_beside_the_others() {
        assert_eq!(Echo.queue(&json!({})), None);
    }
}
