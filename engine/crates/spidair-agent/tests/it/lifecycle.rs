//! Lifecycle hooks: prompt refusal, the order of the calls, and stopping a run before a request.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on misuse")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::common::{Mock, call, calls, text};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, LifecycleHook, ToolHook};
use spidair_types::{
    AssistantEvent, BoxFuture, CancelToken, Message, Provider, Result, StopReason, StreamRequest, Tool, ToolContext,
    ToolDef, ToolOutcome, ToolOutput, Usage, UserMessage,
};
use tokio::sync::mpsc;

type Log = Arc<Mutex<Vec<String>>>;

/// Records every call in `log` as `"<name> <event>"`; refuses the prompt when `refuse`, ends the run before turn
/// `stop_at` with `stop_reason`.
struct Recorder {
    name: &'static str,
    log: Log,
    refuse: bool,
    stop_at: Option<u32>,
}

impl Recorder {
    fn note(&self, event: &str) {
        self.log.lock().unwrap().push(format!("{} {event}", self.name));
    }
}

impl LifecycleHook for Recorder {
    fn session_start(&self) {
        self.note("session_start");
    }

    fn prompt_submit(&self, prompt: &str) -> std::result::Result<(), String> {
        self.note(&format!("prompt {prompt}"));
        if self.refuse {
            Err("no prompts today".to_owned())
        } else {
            Ok(())
        }
    }

    fn run_start(&self) {
        self.note("run_start");
    }

    fn before_turn(&self, turn: u32) -> std::result::Result<(), String> {
        self.note(&format!("before {turn}"));
        match self.stop_at {
            Some(at) if at == turn => Err("stopped by the hook".to_owned()),
            _ => Ok(()),
        }
    }

    fn after_response(&self, turn: u32, usage: &Usage) {
        self.note(&format!("after {turn} {}", usage.input));
    }

    fn turn_end(&self, turn: u32, usage: &Usage) {
        self.note(&format!("turn_end {turn} {}", usage.input));
    }

    fn session_end(&self) {
        self.note("session_end");
    }
}

/// `ping`: a harmless tool so that the first turn calls a tool.
struct Ping;

impl Tool for Ping {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "ping".into(),
            description: "mock ping".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text("pong"))) })
    }
}

fn recorder(name: &'static str, log: &Log, refuse: bool, stop_at: Option<u32>) -> Arc<dyn LifecycleHook> {
    Arc::new(Recorder {
        name,
        log: Arc::clone(log),
        refuse,
        stop_at,
    })
}

/// An agent with `hooks`, one tool, and `mock` as the provider.
fn agent_with(mock: &Arc<Mock>, hooks: Vec<Arc<dyn LifecycleHook>>) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), crate::common::model());
    cfg.tools = vec![Arc::new(Ping)];
    cfg.lifecycle_hooks = hooks;
    Agent::new(cfg)
}

#[tokio::test]
async fn hooks_run_in_order_around_each_turn() {
    let log: Log = Arc::default();
    let mock = Mock::new(vec![calls(vec![call("c1", "ping", json!({}))]), text("done")]);
    let agent = agent_with(
        &mock,
        vec![recorder("a", &log, false, None), recorder("b", &log, false, None)],
    );
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(
        *log.lock().unwrap(),
        [
            "a prompt go",
            "b prompt go",
            "a run_start",
            "b run_start",
            "a before 1",
            "b before 1",
            "a after 1 0",
            "b after 1 0",
            "a before 2",
            "b before 2",
            "a after 2 0",
            "b after 2 0",
            // only the response without tool calls ends the run
            "a turn_end 2 0",
            "b turn_end 2 0",
        ]
    );
    assert_eq!(mock.count(), 2);
}

/// Forwards the events of `inner`, setting the input usage of each response from `inputs` (one per request).
struct WithUsage {
    inner: Arc<Mock>,
    inputs: Mutex<VecDeque<u64>>,
}

impl Provider for WithUsage {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let input = self.inputs.lock().unwrap().pop_front().unwrap_or(0);
        let mut inner = self.inner.stream(req, cancel);
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            while let Some(event) = inner.recv().await {
                let _ = tx.send(with_input(event, input)).await;
            }
        });
        rx
    }
}

/// `event`, with the usage of its final message set to `input` prompt tokens.
fn with_input(mut event: AssistantEvent, input: u64) -> AssistantEvent {
    if let AssistantEvent::Done { message, .. } = &mut event {
        message.usage.input = input;
    }
    event
}

/// Logs `"tool <name>"` when a call is checked, so the tests can see the calls run between the responses.
struct LogTool(Log);

impl ToolHook for LogTool {
    fn before(&self, tool: &str, _args: &Value) -> std::result::Result<(), String> {
        self.0.lock().unwrap().push(format!("tool {tool}"));
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

#[tokio::test]
async fn after_response_fires_per_response_before_its_tool_calls() {
    let log: Log = Arc::default();
    let mock = Mock::new(vec![
        calls(vec![call("c1", "ping", json!({}))]),
        calls(vec![call("c2", "ping", json!({}))]),
        text("done"),
    ]);
    let provider = WithUsage {
        inner: Arc::clone(&mock),
        inputs: Mutex::new(VecDeque::from([10, 20, 30])),
    };
    let mut cfg = AgentConfig::new(Arc::new(provider), crate::common::model());
    cfg.tools = vec![Arc::new(Ping)];
    cfg.tool_hook = Some(Arc::new(LogTool(Arc::clone(&log))));
    cfg.lifecycle_hooks = vec![recorder("a", &log, false, None)];
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(
        *log.lock().unwrap(),
        [
            "a prompt go",
            "a run_start",
            "a before 1",
            "a after 1 10",
            "tool ping",
            "a before 2",
            "a after 2 20",
            "tool ping",
            "a before 3",
            "a after 3 30",
            "a turn_end 3 30",
        ],
        "one after_response per response, each before its calls; turn_end only for the final response"
    );
}

#[tokio::test]
async fn refused_prompt_starts_no_run() {
    let log: Log = Arc::default();
    let mock = Mock::new(vec![text("never")]);
    let agent = agent_with(&mock, vec![recorder("a", &log, true, None)]);
    agent.prompt(UserMessage::new("forbidden")).await;
    assert!(agent.is_idle());
    assert_eq!(mock.count(), 0, "no provider request for a refused prompt");
    assert!(agent.messages().is_empty(), "a refused prompt is not recorded");
    assert_eq!(*log.lock().unwrap(), ["a prompt forbidden"]);
}

/// The editor is empty after a prompt was sent: the user has to be told why nothing happens.
#[tokio::test]
async fn a_refused_prompt_is_shown_to_the_user_with_the_hooks_reason() {
    let mock = Mock::new(Vec::new());
    let shown: Log = Arc::default();
    let sink = Arc::clone(&shown);
    let mut cfg = AgentConfig::new(mock.clone(), crate::common::model());
    cfg.lifecycle_hooks = vec![recorder("a", &Log::default(), true, None)];
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("forbidden")).await;
    assert_eq!(*shown.lock().unwrap(), ["prompt refused by a hook: no prompts today"]);
}

#[tokio::test]
async fn before_turn_error_ends_the_run_as_an_error_response() {
    let log: Log = Arc::default();
    let mock = Mock::new(vec![calls(vec![call("c1", "ping", json!({}))]), text("never")]);
    let agent = agent_with(&mock, vec![recorder("a", &log, false, Some(2))]);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(mock.count(), 1, "the second request is never sent");
    assert!(agent.is_idle());
    let last = agent.messages().pop().expect("a message");
    let Message::Assistant(last) = last else {
        panic!("the run must end with an assistant message");
    };
    assert_eq!(last.stop_reason, StopReason::Error);
    assert_eq!(last.error_message.as_deref(), Some("stopped by the hook"));
    assert_eq!(
        log.lock().unwrap().iter().filter(|e| e.starts_with("a after ")).count(),
        1,
        "only the first response was final"
    );
    assert!(!log.lock().unwrap().iter().any(|e| e.starts_with("a turn_end")));
}

#[tokio::test]
async fn session_events_are_not_fired_by_the_agent() {
    let log: Log = Arc::default();
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent_with(&mock, vec![recorder("a", &log, false, None)]);
    agent.prompt(UserMessage::new("go")).await;
    assert!(log.lock().unwrap().iter().all(|e| !e.contains("session_")));
}

#[tokio::test]
async fn the_first_request_of_a_run_waits_for_the_request_barrier() {
    let mock = Mock::new(vec![]);
    let agent = agent_with(&mock, vec![]);
    let written = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let barrier_flag = Arc::clone(&written);
    agent.set_request_barrier(Arc::new(move || {
        let flag = Arc::clone(&barrier_flag);
        Box::pin(async move {
            tokio::task::yield_now().await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        })
    }));
    // The provider reads the flag when the request arrives: the barrier must have finished before it.
    let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (request_flag, seen_flag) = (Arc::clone(&written), Arc::clone(&seen));
    mock.push_fn(move |_| {
        seen_flag.store(
            request_flag.load(std::sync::atomic::Ordering::SeqCst),
            std::sync::atomic::Ordering::SeqCst,
        );
        text("ok")
    });
    agent.prompt(UserMessage::new("go")).await;
    assert!(
        seen.load(std::sync::atomic::Ordering::SeqCst),
        "the request went out before the barrier"
    );
}

/// `ping` that asks the hooks' text into the running turn: the steer and the follow-up arrive while a run is active.
struct Types(Arc<std::sync::OnceLock<Agent>>);

impl Tool for Types {
    fn definition(&self) -> ToolDef {
        Ping.definition()
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let agent = self.0.get().unwrap();
        agent.steer_or_start(UserMessage::new("forbidden steer"));
        agent.steer(UserMessage::new("forbidden too"));
        agent.follow_up(UserMessage::new("forbidden later"));
        agent.start(UserMessage::new("forbidden start"));
        agent.steer(UserMessage::new("fine"));
        agent.follow_up(UserMessage::new("after"));
        Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text("pong"))) })
    }
}

/// Refuses every text that says `forbidden`, and notes where work on a prompt begins.
struct Gate(Log);

impl LifecycleHook for Gate {
    fn prompt_submit(&self, prompt: &str) -> std::result::Result<(), String> {
        if prompt.contains("forbidden") {
            return Err("no".to_owned());
        }
        Ok(())
    }

    fn run_start(&self) {
        self.0.lock().unwrap().push("run_start".to_owned());
    }

    fn before_turn(&self, turn: u32) -> std::result::Result<(), String> {
        self.0.lock().unwrap().push(format!("before {turn}"));
        Ok(())
    }
}

/// A hook that refuses a prompt sees what is typed during a run too, and a queued follow-up begins its own work (a
/// fresh run budget) when its turn starts, not when it is typed.
#[tokio::test]
async fn what_is_typed_during_a_run_is_asked_about_and_a_follow_up_begins_its_work_when_it_runs() {
    let log: Log = Arc::default();
    let held = Arc::new(std::sync::OnceLock::new());
    let mock = Mock::new(vec![
        calls(vec![call("c1", "ping", json!({}))]),
        text("first"),
        text("second"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), crate::common::model());
    cfg.tools = vec![Arc::new(Types(Arc::clone(&held)))];
    cfg.lifecycle_hooks = vec![Arc::new(Gate(Arc::clone(&log)))];
    let agent = Agent::new(cfg);
    held.set(agent.clone()).ok();
    agent.prompt(UserMessage::new("go")).await;
    let sent = format!("{:?}", mock.request(2).messages);
    assert!(sent.contains("fine") && sent.contains("after"), "{sent}");
    assert!(!sent.contains("forbidden"), "{sent}");
    assert_eq!(
        *log.lock().unwrap(),
        ["run_start", "before 1", "before 2", "run_start", "before 3"]
    );
}
