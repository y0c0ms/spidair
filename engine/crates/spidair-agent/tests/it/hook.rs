//! The tool hook: blocking tool calls before they run, rewriting tool results and job results.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Mock, call, calls, drain, kind, result_of, result_text, text, until};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, JOB_RESULT_TYPE, ToolHook};
use spidair_types::{
    AgentEvent, BoxFuture, Job, Message, Result, StreamRequest, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
    ToolResultMessage, UserMessage,
};

const SECRET: &str = "sk-secret-9";

/// Blocks `danger` and redacts `SECRET` from every output.
struct Guard;

impl ToolHook for Guard {
    fn before(&self, tool: &str, _args: &Value) -> Result<(), String> {
        if tool == "danger" {
            Err("blocked by guard: danger".to_owned())
        } else {
            Ok(())
        }
    }

    fn after(&self, _tool: &str, mut out: ToolOutput) -> ToolOutput {
        for block in &mut out.content {
            if let Some(text) = block.as_text() {
                let redacted = text.replace(SECRET, "[redacted]");
                *block = spidair_types::ContentBlock::text(redacted);
            }
        }
        out
    }
}

fn def(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("mock {name}"),
        parameters: json!({"type": "object"}),
        ..Default::default()
    }
}

/// `danger`: counts its executions.
struct Danger(Arc<AtomicUsize>);

impl Tool for Danger {
    fn definition(&self) -> ToolDef {
        def("danger")
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text("ran"))) })
    }
}

/// `leak`: returns a secret in its result.
struct Leak;

impl Tool for Leak {
    fn definition(&self) -> ToolDef {
        def("leak")
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text(format!("token {SECRET} end")))) })
    }
}

/// `leakjob`: a background job whose result holds a secret.
struct LeakJob;

impl Tool for LeakJob {
    fn definition(&self) -> ToolDef {
        def("leakjob")
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async {
            let (job, done) = Job::new("fetching");
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                done.complete(ToolOutput::text(format!("job token {SECRET} end")));
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// `progress`: streams a partial result holding a secret, then returns a result with it.
struct Progress;

impl Tool for Progress {
    fn definition(&self) -> ToolDef {
        def("progress")
    }

    fn execute(&self, _id: String, _args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        ctx.updates.send(ToolOutput::text(format!("partial {SECRET} end")));
        Box::pin(async { Ok(ToolOutcome::Done(ToolOutput::text(format!("done {SECRET} end")))) })
    }
}

/// Gates `danger`: refuses it with `refusal`, or (no refusal) waits until the run is aborted.
struct Ask {
    refusal: Option<String>,
    asked: Arc<AtomicUsize>,
}

impl ToolHook for Ask {
    fn gate(&self, _id: &str, _tool: &str, _args: &Value) -> BoxFuture<'_, Result<(), String>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let refusal = self.refusal.clone();
        Box::pin(async move {
            match refusal {
                Some(text) => Err(text),
                None => std::future::pending().await,
            }
        })
    }

    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

/// An agent with the mock tools and `hook` (or none).
fn hooked(mock: &Arc<Mock>, executed: &Arc<AtomicUsize>, hook: bool) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![
        Arc::new(Danger(executed.clone())),
        Arc::new(Leak),
        Arc::new(LeakJob),
        Arc::new(Progress),
    ];
    if hook {
        cfg.tool_hook = Some(Arc::new(Guard));
    }
    Agent::new(cfg)
}

/// An agent whose only hook is `gate` (see [`Ask`]).
fn gated(mock: &Arc<Mock>, executed: &Arc<AtomicUsize>, gate: Ask) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Danger(executed.clone()))];
    cfg.tool_hook = Some(Arc::new(gate));
    Agent::new(cfg)
}

/// Text of a tool output.
fn result_text_of(out: &ToolOutput) -> String {
    spidair_types::blocks_text(&out.content)
}

/// The tool result for `id` in what the model received.
fn request_result(req: &StreamRequest, id: &str) -> ToolResultMessage {
    req.messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_call_id == id => Some(r.clone()),
            _ => None,
        })
        .expect("no tool result in the request")
}

#[tokio::test]
async fn before_error_blocks_the_call() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![calls(vec![call("c1", "danger", json!({}))]), text("ok")]);
    let agent = hooked(&mock, &executed, true);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(executed.load(Ordering::SeqCst), 0, "the blocked tool must not run");
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&r), "blocked by guard: danger");
    let sent = request_result(&mock.request(1), "c1");
    assert!(sent.is_error);
    assert_eq!(result_text(&sent), "blocked by guard: danger");
    let ends: Vec<_> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd {
                tool_call_id, result, ..
            } => Some((tool_call_id, result)),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].0, "c1");
    assert!(ends[0].1.is_error);
    assert_eq!(ends[0].1.content[0].as_text(), Some("blocked by guard: danger"));
}

/// Records the call ids its `before_call` receives, and blocks `danger` through `before_call` only.
#[derive(Default)]
struct SeesId(std::sync::Mutex<Vec<String>>);

impl ToolHook for SeesId {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Err("before must not be used when before_call is overridden".to_owned())
    }

    fn before_call(&self, tool_call_id: &str, tool: &str, _args: &Value) -> Result<(), String> {
        self.0.lock().expect("lock").push(tool_call_id.to_owned());
        if tool == "danger" {
            Err(format!("blocked {tool_call_id}"))
        } else {
            Ok(())
        }
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

#[tokio::test]
async fn before_call_sees_the_tool_call_id() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c7", "danger", json!({})), call("c8", "leak", json!({}))]),
        text("ok"),
    ]);
    let seen = Arc::new(SeesId::default());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Danger(executed.clone())), Arc::new(Leak)];
    cfg.tool_hook = Some(seen.clone());
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "the call blocked through before_call must not run"
    );
    assert_eq!(
        *seen.0.lock().expect("lock"),
        vec!["c7".to_owned(), "c8".to_owned()],
        "before_call gets each call's id, in call order"
    );
    assert_eq!(result_text(&result_of(&agent, "c7")), "blocked c7");
    assert_eq!(
        result_text(&result_of(&agent, "c8")),
        format!("token {SECRET} end"),
        "the other call still runs"
    );
}

#[tokio::test]
async fn after_rewrites_the_result_sent_and_emitted() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![calls(vec![call("c1", "leak", json!({}))]), text("ok")]);
    let agent = hooked(&mock, &executed, true);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(result_text(&result_of(&agent, "c1")), "token [redacted] end");
    let sent = request_result(&mock.request(1), "c1");
    assert_eq!(result_text(&sent), "token [redacted] end");
    let end = drain(&mut rx)
        .into_iter()
        .find_map(|e| match e {
            AgentEvent::ToolExecutionEnd {
                tool_call_id, result, ..
            } if tool_call_id == "c1" => Some(result),
            _ => None,
        })
        .expect("no tool_execution_end");
    assert_eq!(end.content[0].as_text(), Some("token [redacted] end"));
    assert!(!format!("{:?}", mock.request(1).messages).contains(SECRET));
}

#[tokio::test]
async fn after_rewrites_background_job_results() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "leakjob", json!({}))]),
        text("started"),
        text("got it"),
    ]);
    let agent = hooked(&mock, &executed, true);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    until(&mut rx, |e| kind(e) == "job_finished").await;
    until(&mut rx, |e| kind(e) == "agent_end").await;
    let delivered = agent
        .messages()
        .into_iter()
        .find_map(|m| match m {
            Message::Custom(c) if c.custom_type == JOB_RESULT_TYPE => Some(c.content.text()),
            _ => None,
        })
        .expect("no job_result message");
    assert!(delivered.ends_with("job token [redacted] end"), "{delivered}");
    assert!(!delivered.contains(SECRET));
    assert!(!format!("{:?}", mock.request(2).messages).contains(SECRET));
}

#[tokio::test]
async fn after_rewrites_partial_updates_and_the_result() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![calls(vec![call("c1", "progress", json!({}))]), text("ok")]);
    let agent = hooked(&mock, &executed, true);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    let events = drain(&mut rx);
    let partials: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                partial_result,
                ..
            } if tool_call_id == "c1" => Some(result_text_of(partial_result)),
            _ => None,
        })
        .collect();
    assert_eq!(partials, vec!["partial [redacted] end".to_owned()]);
    assert!(
        !format!("{events:?}").contains(SECRET),
        "the event stream leaks the secret"
    );
    assert_eq!(result_text(&result_of(&agent, "c1")), "done [redacted] end");
}

#[tokio::test]
async fn without_a_hook_outputs_are_unchanged() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "danger", json!({})), call("c2", "leak", json!({}))]),
        text("ok"),
    ]);
    let agent = hooked(&mock, &executed, false);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(executed.load(Ordering::SeqCst), 1, "no hook: the tool runs");
    assert_eq!(result_text(&result_of(&agent, "c1")), "ran");
    assert_eq!(result_text(&result_of(&agent, "c2")), format!("token {SECRET} end"));
}

#[tokio::test]
async fn gate_refusal_blocks_the_call_and_the_model_sees_it() {
    let executed = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![calls(vec![call("c1", "danger", json!({}))]), text("ok")]);
    let gate = Ask {
        refusal: Some("needs approval".to_owned()),
        asked: asked.clone(),
    };
    let agent = gated(&mock, &executed, gate);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the gate runs once for the call");
    assert_eq!(executed.load(Ordering::SeqCst), 0, "a refused call does not run");
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&request_result(&mock.request(1), "c1")), "needs approval");
}

#[tokio::test]
async fn abort_while_gated_cancels_the_call_without_running_it() {
    let executed = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![calls(vec![call("c1", "danger", json!({}))]), text("ok")]);
    let gate = Ask {
        refusal: None,
        asked: asked.clone(),
    };
    let agent = gated(&mock, &executed, gate);
    let mut rx = agent.subscribe();
    let runner = agent.clone();
    let run = tokio::spawn(async move { runner.prompt(UserMessage::new("go")).await });
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.abort();
    run.await.expect("the run ends");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "an aborted gate does not run the tool"
    );
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&r), "Operation aborted");
}

/// `until_cancel`: runs until it is cancelled, then says so.
struct UntilCancel;

impl Tool for UntilCancel {
    fn definition(&self) -> ToolDef {
        def("until_cancel")
    }

    fn execute(&self, _id: String, _args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            ctx.cancel.cancelled().await;
            Ok(ToolOutcome::Done(ToolOutput::text("stopped by the operator")))
        })
    }
}

/// Takes longer over each result than a tool has to answer an Esc, as hiding the secrets does on a busy machine.
struct SlowAfter;

impl ToolHook for SlowAfter {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        std::thread::sleep(Duration::from_millis(900));
        out
    }
}

/// The time a tool gets to answer an Esc is its own: a result it gave in that time is kept, however long the hook works on it, and
/// the call ends once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_hook_does_not_lose_the_answer_to_an_esc() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "until_cancel", json!({}))]),
        text("went on"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(UntilCancel)];
    cfg.tool_hook = Some(Arc::new(SlowAfter));
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.start(UserMessage::new("go"));
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.interrupt_tools();
    let mut ends = 0;
    until(&mut rx, |e| {
        ends += usize::from(kind(e) == "tool_execution_end");
        kind(e) == "agent_end"
    })
    .await;
    assert_eq!(result_text(&result_of(&agent, "c1")), "stopped by the operator");
    assert_eq!(ends, 1, "the call ended once");
    assert_eq!(mock.count(), 2, "and the run went on");
}

/// Logs `before_call` and `after_call` in the order the agent calls them. Blocks `danger` in `before_call`.
#[derive(Default)]
struct Log(std::sync::Mutex<Vec<String>>);

impl ToolHook for Log {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn before_call(&self, tool_call_id: &str, tool: &str, _args: &Value) -> Result<(), String> {
        self.0.lock().expect("lock").push(format!("before {tool_call_id}"));
        if tool == "danger" {
            Err("blocked".to_owned())
        } else {
            Ok(())
        }
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }

    fn after_call(&self, tool_call_id: &str, _tool: &str, output: &ToolOutput) {
        self.0
            .lock()
            .expect("lock")
            .push(format!("after {tool_call_id} error={}", output.is_error));
    }
}

#[tokio::test]
async fn after_call_reports_each_result_in_call_order_before_the_next_before_call() {
    let executed = Arc::new(AtomicUsize::new(0));
    let mock = Mock::new(vec![
        calls(vec![call("c1", "danger", json!({})), call("c2", "leak", json!({}))]),
        calls(vec![call("c3", "leak", json!({}))]),
        text("ok"),
    ]);
    let log = Arc::new(Log::default());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Danger(executed.clone())), Arc::new(Leak)];
    cfg.tool_hook = Some(log.clone());
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(executed.load(Ordering::SeqCst), 0, "the blocked call must not run");
    assert_eq!(
        *log.0.lock().expect("lock"),
        vec![
            "before c1",
            "before c2",
            "after c1 error=true",
            "after c2 error=false",
            "before c3",
            "after c3 error=false",
        ],
        "after_call reports every result, refused ones too, before the next batch's before_call"
    );
}

/// Logs the turn starts and the calls in the order the agent makes them.
#[derive(Default)]
struct TurnLog(std::sync::Mutex<Vec<String>>);

impl ToolHook for TurnLog {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn turn_start(&self) {
        self.0.lock().expect("lock").push("turn".to_owned());
    }

    fn before_call(&self, tool_call_id: &str, _tool: &str, _args: &Value) -> Result<(), String> {
        self.0.lock().expect("lock").push(format!("before {tool_call_id}"));
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}

#[tokio::test]
async fn turn_start_runs_before_the_first_call_of_each_turn() {
    // Each response of a turn is one turn: the two call responses start turns 1 and 2, the text one turn 3.
    let mock = Mock::new(vec![
        calls(vec![call("c1", "leak", json!({}))]),
        calls(vec![call("c2", "leak", json!({}))]),
        text("ok"),
    ]);
    let log = Arc::new(TurnLog::default());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Leak)];
    cfg.tool_hook = Some(log.clone());
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(
        *log.0.lock().expect("lock"),
        vec!["turn", "before c1", "turn", "before c2", "turn"],
        "a turn starts before its first before_call, so per-turn state is reset in time"
    );
}

/// Writes the tool it was told into each result.
struct NamesTool;

impl ToolHook for NamesTool {
    fn before(&self, _tool: &str, _args: &Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, tool: &str, mut out: ToolOutput) -> ToolOutput {
        out.content
            .push(spidair_types::ContentBlock::text(format!("[after {tool}]")));
        out
    }
}

/// A hook goes by the tool's name (what to redact, which command to run), so it must not hear another job's.
#[tokio::test]
async fn the_hook_hears_the_tool_of_the_job_that_ended_not_of_an_older_one_still_running() {
    let mock = Mock::new(vec![
        calls(vec![
            call("c1", "bg", json!({"ms": 600_000})),
            call("c2", "leakjob", json!({})),
        ]),
        text("started"),
        text("got it"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg), Arc::new(LeakJob)];
    cfg.tool_hook = Some(Arc::new(NamesTool));
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.start(UserMessage::new("go"));
    let finished = until(&mut rx, |e| kind(e) == "job_finished").await;
    let AgentEvent::JobFinished { result, .. } = finished else {
        panic!("not job_finished")
    };
    let ended = result.content.last().and_then(|block| block.as_text());
    assert_eq!(ended, Some("[after leakjob]"));
}
