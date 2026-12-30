//! Behaviour that cargo-mutants found untested: request fields, jobs that end without a result, parallel waits.

use crate::common;

use std::sync::Arc;

use common::{Mock, agent, call, calls, kind, roles, text, until};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, JOB_TOOL_NAME, JobStatus};
use spidair_types::{
    AgentEvent, BoxFuture, Job, Message, Result, StreamRequest, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
    UserMessage, blocks_text,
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
async fn request_carries_max_tokens_and_session_id() {
    let mock = Mock::new(vec![text("hi")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.max_tokens = Some(77);
    cfg.session_id = Some("sess-1".into());
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("go")).await;
    let req = mock.request(0);
    assert_eq!(req.max_tokens, Some(77));
    assert_eq!(req.session_id.as_deref(), Some("sess-1"));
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
