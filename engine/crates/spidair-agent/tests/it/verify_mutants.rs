//! Behaviour that cargo-mutants found untested: request fields, jobs that end without a result, parallel waits.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use common::{Mock, agent, call, calls, kind, roles, text, until};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, JOB_TOOL_NAME, JobStatus};
use spidair_types::{
    AgentEvent, BoxFuture, Job, Message, Result, StreamRequest, Tool, ToolContext, ToolDef, ToolLoad, ToolLoads,
    ToolOutcome, ToolOutput, UserMessage, blocks_text,
};

/// `drop`: starts a background job and drops its completer at once (a tool that crashed).
struct DropJob;

impl Tool for DropJob {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "drop".into(),
            description: "mock drop".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async {
            let (job, completer) = Job::new("doomed");
            drop(completer);
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// The id of the job whose receipt is the last tool result of `req`.
fn job_id_in(req: &StreamRequest) -> String {
    req.messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::ToolResult(r) => r.details.as_ref()?.get("jobId")?.as_str().map(str::to_owned),
            _ => None,
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn request_carries_max_tokens_session_id_and_the_longest_wait() {
    let mock = Mock::new(vec![text("hi")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.max_tokens = Some(77);
    cfg.session_id = Some("sess-1".into());
    cfg.longest_wait = Some(Duration::from_hours(2));
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    let req = mock.request(0);
    assert_eq!(req.max_tokens, Some(77));
    assert_eq!(req.session_id.as_deref(), Some("sess-1"));
    assert_eq!(
        req.longest_wait,
        Some(Duration::from_hours(2)),
        "or the provider does not wait for a used-up window"
    );
}

/// The first request of a resumed session places its earlier tool changes where they were, or the cached prompt is read again.
#[tokio::test]
async fn the_tool_changes_of_a_resumed_session_go_with_its_next_request() {
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent(&mock);
    let loads = ToolLoads {
        session: "sess-1".into(),
        first: vec!["echo".into()],
        loads: vec![ToolLoad {
            anchor: None,
            names: vec!["web_search".into()],
        }],
        ..ToolLoads::default()
    };
    agent.set_tool_loads(Some(loads.clone()));
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(mock.request(0).tool_loads, Some(loads));
}

/// `where`: answers the folder it runs in.
struct Where;

impl Tool for Where {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "where".into(),
            description: "mock where".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(ctx.cwd.display().to_string()))) })
    }
}

/// Resuming a session of another folder: its commands and edits must not land in the folder the engine started in.
#[tokio::test]
async fn tools_run_in_the_folder_the_agent_was_moved_to() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "where", json!({}))]),
        text("ok"),
        calls(vec![call("c2", "where", json!({}))]),
        text("ok"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Where)];
    cfg.cwd = "/work/first".into();
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    agent.set_cwd("/work/second");
    agent.prompt(UserMessage::new("again")).await;
    let folder = |id: &str| common::result_text(&common::result_of(&agent, id));
    assert_eq!(
        (folder("c1").as_str(), folder("c2").as_str()),
        ("/work/first", "/work/second")
    );
}

#[tokio::test]
async fn job_whose_completer_is_dropped_fails_instead_of_cancelling() {
    let mock = Mock::new(vec![calls(vec![call("c1", "drop", json!({}))]), text("waiting")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(DropJob)];
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    let AgentEvent::JobFinished { result, .. } = until(&mut rx, |e| kind(e) == "job_finished").await else {
        panic!("not job_finished")
    };
    assert!(result.is_error);
    assert_eq!(blocks_text(&result.content), "job ended without a result");
    assert_eq!(agent.jobs()[0].status, JobStatus::Failed);
}

#[tokio::test]
async fn timed_out_parallel_waits_do_not_swallow_the_delivery() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 300}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![
            call(
                "w1",
                JOB_TOOL_NAME,
                json!({"action": "wait", "id": id, "timeout": 0.05}),
            ),
            call(
                "w2",
                JOB_TOOL_NAME,
                json!({"action": "wait", "id": id, "timeout": 0.05}),
            ),
        ])
    });
    mock.push(text("later"));
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Running);
    until(&mut rx, |e| kind(e) == "job_finished").await;
    agent.wait_idle().await;
    assert!(
        roles(&agent.messages()).contains(&"custom".to_owned()),
        "the job result is delivered once both waits gave up"
    );
}

/// `exit`: a background job that ends with `details.exitCode` set to its `code` argument (no details without one).
struct Exits;

impl Tool for Exits {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "exit".into(),
            description: "mock exit".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let (job, done) = Job::new("exiting");
            let mut out = ToolOutput::text("exited");
            out.details = args.get("code").map(|code| json!({"exitCode": code}));
            tokio::spawn(async move {
                done.complete(out);
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// The `exit_code` of the job that `exit` with `args` started.
async fn exit_code_of(args: Value) -> Option<i32> {
    let mock = Mock::new(vec![calls(vec![call("c1", "exit", args)]), text("waiting")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Exits)];
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    let AgentEvent::JobFinished { exit_code, .. } = until(&mut rx, |e| kind(e) == "job_finished").await else {
        panic!("not job_finished")
    };
    exit_code
}

#[tokio::test]
async fn a_finished_job_reports_the_exit_code_in_its_details() {
    assert_eq!(exit_code_of(json!({"code": 3})).await, Some(3));
    assert_eq!(exit_code_of(json!({})).await, None, "no details, no exit code");
}
