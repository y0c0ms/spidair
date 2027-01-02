//! The agent loop against a scripted provider and mock tools.

use crate::common;

use std::sync::Arc;

use common::{
    Mock, Reply, agent, call, calls, drain, kind, last_assistant, result_of, result_text, roles, text, until,
};
use serde_json::json;
use spidair_agent::{
    Agent, AgentConfig, ContextHook, JOB_RESULT_TYPE, JOB_TOOL_NAME, JobStatus, job_tool, recovered_result,
};
use spidair_types::{
    AgentEvent, BoxFuture, CancelToken, CustomMessage, Error, Job, JobProgress, Message, Result, StopReason,
    StreamRequest, ThinkingLevel, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserMessage,
};
use tokio::sync::{Notify, watch};

fn user(t: &str) -> UserMessage {
    UserMessage::new(t)
}

#[tokio::test]
async fn text_reply_and_event_order() {
    let mock = Mock::new(vec![text("hello there")]);
    let agent = agent(&mock);
    let mut a = agent.subscribe();
    let mut b = agent.subscribe();
    assert!(agent.is_idle());
    agent.prompt(user("hi")).await;
    assert!(agent.is_idle());
    let events = drain(&mut a);
    let kinds: Vec<String> = events.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_update",
            "message_update",
            "message_update",
            "message_end",
            "turn_end",
            "agent_end",
            "agent_settled"
        ]
    );
    assert_eq!(drain(&mut b), events, "every subscriber gets every event");
    let AgentEvent::AgentEnd { messages } = &events[10] else {
        panic!()
    };
    assert_eq!(roles(messages), ["user", "assistant"]);
    assert_eq!(roles(&agent.messages()), ["user", "assistant"]);
    let reply = last_assistant(&agent);
    assert_eq!(reply.text(), "hello there");
    assert_eq!(reply.stop_reason, StopReason::Stop);
    assert_eq!(reply.thinking_level.as_deref(), Some("off"));
    let req = mock.request(0);
    assert_eq!(req.system_prompt, "You are a test.");
    assert_eq!(roles(&req.messages), ["user"]);
    let names: Vec<_> = req.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["echo", "slow", "fail", "bg", JOB_TOOL_NAME]);
}

/// Calls of one queue run in the message's order, the slow one first; a call of no queue does not wait for them.
#[tokio::test]
async fn calls_of_one_queue_run_one_after_another() {
    let mock = Mock::new(vec![
        calls(vec![
            call("c1", "slow", json!({"ms": 200, "queued": true})),
            call("c2", "slow", json!({"ms": 1, "queued": true})),
            call("c3", "slow", json!({"ms": 100, "queued": true})),
            call("c4", "slow", json!({"ms": 1})),
        ]),
        text("done"),
    ]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let ends: Vec<String> = drain(&mut rx)
        .into_iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => Some(tool_call_id),
            _ => None,
        })
        .collect();
    assert_eq!(ends, ["c4", "c1", "c2", "c3"]);
}

#[tokio::test]
async fn parallel_tool_calls_keep_call_order() {
    let mock = Mock::new(vec![
        calls(vec![
            call("c1", "slow", json!({"ms": 150})),
            call("c2", "echo", json!({"x": 1})),
        ]),
        text("both done"),
    ]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    assert_eq!(
        roles(&agent.messages()),
        ["user", "assistant", "toolResult", "toolResult", "assistant"]
    );
    let events = drain(&mut rx);
    let ends: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ends, ["c2", "c1"], "the fast call ends first: calls run in parallel");
    assert!(events.iter().any(|e| matches!(e,
        AgentEvent::ToolExecutionUpdate { tool_call_id, partial_result, .. }
            if tool_call_id == "c2" && partial_result.content[0].as_text() == Some("echoing"))));
    let AgentEvent::TurnEnd { tool_results, .. } = events.iter().find(|e| kind(e) == "turn_end").unwrap() else {
        panic!()
    };
    let ids: Vec<_> = tool_results.iter().map(|r| r.tool_call_id.as_str()).collect();
    assert_eq!(ids, ["c1", "c2"]);
    assert_eq!(result_text(&result_of(&agent, "c2")), r#"{"x":1}"#);
    assert!(result_of(&agent, "c1").duration_ms.unwrap() >= 150);
    assert_eq!(
        roles(&mock.request(1).messages),
        ["user", "assistant", "toolResult", "toolResult"]
    );
}

/// `echo` with an argument schema of its own.
struct EchoWith(serde_json::Value);

impl Tool for EchoWith {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "echo".into(),
            description: "mock echo".into(),
            parameters: self.0.clone(),
            ..ToolDef::default()
        }
    }

    fn execute(&self, id: String, args: serde_json::Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        common::Echo.execute(id, args, ctx)
    }
}

#[tokio::test]
async fn a_null_for_an_optional_argument_reaches_the_tool_as_absent_and_a_meant_one_stays() {
    // A strict schema requires every property and allows null for the optional ones, so a model fills them with
    // null. The tool sees the schema's own meaning of absence: the property is not there. A null that means something
    // (a nullable property, an object the schema does not describe) arrives as sent.
    let mock = Mock::new(vec![
        calls(vec![call(
            "c1",
            "echo",
            json!({"x": null, "keep": 1, "nested": {"gone": null, "kept": "y"}, "list": [{"gone": null}],
                "assignee": null, "patch": {"due": null}}),
        )]),
        text("done"),
    ]);
    let agent = agent(&mock);
    let gone = json!({"type": "object", "properties": {"gone": {"type": "string"}, "kept": {"type": "string"}}});
    agent.set_tools(vec![Arc::new(EchoWith(json!({"type": "object", "properties": {
        "x": {"type": "string"}, "keep": {"type": "integer"}, "nested": gone,
        "list": {"type": "array", "items": gone},
        "assignee": {"type": ["string", "null"]}, "patch": {"type": "object"},
    }})))]);
    agent.prompt(user("go")).await;
    let result = result_of(&agent, "c1");
    assert!(!result.is_error, "{}", result_text(&result));
    let seen: serde_json::Value = serde_json::from_str(&result_text(&result)).unwrap();
    assert_eq!(
        seen,
        json!({"keep": 1, "nested": {"kept": "y"}, "list": [{}], "assignee": null, "patch": {"due": null}})
    );
}

#[tokio::test]
async fn unknown_tool_bad_args_and_failing_tool_are_error_results() {
    let mut bad = call("c3", "echo", json!({}));
    bad.arguments_error = Some("unexpected end".into());
    let mock = Mock::new(vec![calls(vec![
        call("c1", "nope", json!({})),
        call("c2", "echo", json!([1])),
        bad,
        call("c4", "fail", json!({})),
    ])]);
    let agent = agent(&mock);
    agent.prompt(user("go")).await;
    let expect = [
        ("c1", "Tool nope not found"),
        ("c2", "Invalid arguments for tool echo: expected a JSON object"),
        ("c3", "Invalid arguments for tool echo: unexpected end"),
        ("c4", "tool: boom"),
    ];
    for (id, msg) in expect {
        let r = result_of(&agent, id);
        assert!(r.is_error, "{id}");
        assert_eq!(result_text(&r), msg);
    }
    assert_eq!(last_assistant(&agent).text(), "done");
}

#[tokio::test]
async fn length_stop_fails_its_tool_calls() {
    let mock = Mock::new(vec![Reply::Length(vec![call("c1", "echo", json!({}))])]);
    let agent = agent(&mock);
    agent.prompt(user("go")).await;
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert!(result_text(&r).contains("output token limit"));
}

#[tokio::test]
async fn abort_mid_stream_keeps_the_partial_message() {
    let mock = Mock::new(vec![Reply::Hang]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    let run = tokio::spawn({
        let agent = agent.clone();
        async move { agent.prompt(user("go")).await }
    });
    until(&mut rx, |e| {
        matches!(
            e,
            AgentEvent::MessageUpdate {
                assistant_message_event: spidair_types::AssistantEvent::TextDelta { .. }
            }
        )
    })
    .await;
    assert!(!agent.is_idle());
    agent.abort();
    run.await.unwrap();
    let reply = last_assistant(&agent);
    assert_eq!(reply.stop_reason, StopReason::Aborted);
    assert_eq!(reply.text(), "partial");
    assert_eq!(reply.error_message.as_deref(), Some("aborted"));
    let kinds: Vec<String> = drain(&mut rx).iter().map(kind).collect();
    assert_eq!(kinds, ["message_end", "turn_end", "agent_end", "agent_settled"]);
}

#[tokio::test]
async fn abort_mid_tool_cancels_the_tool_and_ends_the_run() {
    let mock = Mock::new(vec![calls(vec![call("c1", "slow", json!({"ms": 10_000}))])]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.abort();
    agent.wait_idle().await;
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&r), "Operation aborted");
    assert_eq!(last_assistant(&agent).stop_reason, StopReason::Aborted);
    assert_eq!(mock.count(), 1, "no request after the abort");
    // the agent works again afterwards
    agent.prompt(user("again")).await;
    assert_eq!(last_assistant(&agent).text(), "done");
}

#[tokio::test]
async fn steering_arrives_after_the_tool_batch() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "slow", json!({"ms": 100}))]),
        text("steered"),
    ]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.steer(user("change of plan"));
    agent.wait_idle().await;
    assert_eq!(
        roles(&mock.request(1).messages),
        ["user", "assistant", "toolResult", "user"]
    );
    let Message::User(u) = &mock.request(1).messages[3] else {
        panic!()
    };
    assert_eq!(u.content.text(), "change of plan");
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn follow_up_runs_when_the_agent_would_stop() {
    let gate = Arc::new(Notify::new());
    let mock = Mock::new(vec![Reply::Gate(gate.clone(), Box::new(text("first"))), text("second")]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    let run = tokio::spawn({
        let agent = agent.clone();
        async move { agent.prompt(user("one")).await }
    });
    until(&mut rx, |e| kind(e) == "turn_start").await;
    agent.follow_up(user("two"));
    gate.notify_one();
    run.await.unwrap();
    assert_eq!(roles(&agent.messages()), ["user", "assistant", "user", "assistant"]);
    assert_eq!(last_assistant(&agent).text(), "second");
    let starts = drain(&mut rx).iter().filter(|e| kind(e) == "agent_start").count();
    assert_eq!(starts, 0, "one run: the follow-up continued it");
}

#[tokio::test]
async fn job_result_is_delivered_at_the_batch_boundary_while_busy() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 50}))]),
        calls(vec![call("c2", "slow", json!({"ms": 400}))]),
        text("ok"),
    ]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let receipt = result_text(&result_of(&agent, "c1"));
    assert!(receipt.starts_with("sleeping 50ms\n[background job job-"), "{receipt}");
    let job_id = result_of(&agent, "c1").details.unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_owned();
    // The system prompt is the cached prefix: a running job must not move it (docs/CACHE-BUSTS.md C8).
    assert_eq!(
        mock.request(1).system_prompt,
        mock.request(0).system_prompt,
        "a running job does not touch the system prompt"
    );
    assert_eq!(
        roles(&agent.messages()),
        [
            "user",
            "assistant",
            "toolResult",
            "assistant",
            "toolResult",
            "custom",
            "assistant"
        ],
        "delivered after the slow batch, not inside it"
    );
    let Message::Custom(c) = &agent.messages()[5] else {
        panic!()
    };
    assert_eq!(c.custom_type, JOB_RESULT_TYPE);
    assert!(c.display);
    assert_eq!(c.details.as_ref().unwrap()["toolCallId"], "c1");
    assert_eq!(c.details.as_ref().unwrap()["jobId"], job_id.as_str());
    assert_eq!(
        c.content.text(),
        format!("Background job {job_id} (bg) done:\n\nbg done"),
        "the job id and the tool name, then the result on its own line: no raw tool-call id"
    );
    assert!(
        !c.content.text().contains("call c1") && !c.content.text().contains("(bg, c1"),
        "the call id stays in details, where the UI links it to the call (the random job id may contain \"c1\")"
    );
    let req = mock.request(2);
    assert_eq!(
        req.messages.last().unwrap().role(),
        "user",
        "to_llm makes it a user message"
    );
    assert_eq!(
        req.system_prompt,
        mock.request(1).system_prompt,
        "the system prompt never moves"
    );
    let kinds: Vec<String> = drain(&mut rx).iter().map(kind).collect();
    let pos = |k: &str| kinds.iter().position(|x| x == k).unwrap();
    assert!(pos("job_started") < pos("job_finished"));
    assert_eq!(agent.jobs()[0].status, JobStatus::Done);
}

#[tokio::test]
async fn job_result_starts_a_new_run_when_idle() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 100}))]), text("waiting")]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Running);
    until(&mut rx, |e| kind(e) == "job_finished").await;
    until(&mut rx, |e| kind(e) == "agent_end").await;
    assert_eq!(mock.count(), 3);
    assert_eq!(
        roles(&agent.messages()),
        ["user", "assistant", "toolResult", "assistant", "custom", "assistant"]
    );
}

#[tokio::test]
async fn a_recovered_job_result_is_sent_once_and_its_job_is_told() {
    // A result an earlier process never delivered starts a run. The job hears of it when the message enters the
    // conversation, and the first request carries the result once.
    let mock = Mock::new(vec![text("noted")]);
    let agent = agent(&mock);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    agent.set_job_delivered(Some(Arc::new(move |id: &str| sink.lock().unwrap().push(id.to_owned()))));
    agent.deliver(recovered_result("run-old", "subagent", &ToolOutput::text("the report")));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1);
    let sent: String = mock.request(0).messages.iter().map(said).collect();
    assert_eq!(sent.matches("the report").count(), 1, "{sent}");
    assert_eq!(*told.lock().unwrap(), ["run-old"]);
    assert_eq!(roles(&agent.messages()), ["custom", "assistant"]);
}

#[tokio::test]
async fn job_tool_is_constructible_for_the_dormant_registry() {
    let mock = Mock::new(Vec::new());
    let agent = agent(&mock);
    assert_eq!(job_tool(&agent).definition().name, JOB_TOOL_NAME);
}

#[tokio::test]
async fn job_tool_waits_and_takes_the_result() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 100}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![call("c2", JOB_TOOL_NAME, json!({"action": "wait", "id": id}))])
    });
    let agent = agent(&mock);
    agent.prompt(user("go")).await;
    let r = result_of(&agent, "c2");
    assert!(result_text(&r).ends_with("done\nbg done"), "{}", result_text(&r));
    assert!(
        !roles(&agent.messages()).contains(&"custom".to_owned()),
        "no second delivery"
    );
    assert_eq!(mock.count(), 3);
}

/// The operator's steer ends a `job wait` early: the wait answers that the job still runs, the steer reaches the model
/// at the batch boundary (once), and the job's result arrives once, as a message, when the job ends.
#[tokio::test]
async fn a_steer_ends_a_job_wait_and_the_result_arrives_later() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 800}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![call(
            "w",
            JOB_TOOL_NAME,
            json!({"action": "wait", "id": id, "timeout": 60}),
        )])
    });
    mock.push(text("answered"));
    mock.push(text("job seen"));
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.steer(user("hurry"));
    agent.wait_idle().await;
    let id = agent.jobs()[0].id.clone();
    assert_eq!(
        result_text(&result_of(&agent, "w")),
        format!(
            "Wait interrupted by the operator. Job {id} is still running; its result arrives as a \
             message when it ends."
        )
    );
    let hurry = |m: &Message| matches!(m, Message::User(u) if u.content.text() == "hurry");
    assert_eq!(mock.request(2).messages.iter().filter(|m| hurry(m)).count(), 1);
    until(&mut rx, |e| kind(e) == "job_finished").await;
    agent.wait_idle().await;
    let results = agent
        .messages()
        .iter()
        .filter(|m| matches!(m, Message::Custom(c) if c.custom_type == JOB_RESULT_TYPE))
        .count();
    assert_eq!(results, 1, "the result is delivered once");
    assert_eq!(mock.count(), 4);
}

#[tokio::test]
async fn job_tool_status_timeout_and_cancel() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 10_000}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![
            call("s", JOB_TOOL_NAME, json!({"action": "status", "id": id})),
            call("w", JOB_TOOL_NAME, json!({"action": "wait", "id": id, "timeout": 0.05})),
            call("u", JOB_TOOL_NAME, json!({"action": "status", "id": "job-nope"})),
            call("x", JOB_TOOL_NAME, json!({"action": "explode", "id": id})),
        ])
    });
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![call("k", JOB_TOOL_NAME, json!({"action": "cancel", "id": id}))])
    });
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![
            call("k2", JOB_TOOL_NAME, json!({"action": "cancel", "id": id})),
            call("w2", JOB_TOOL_NAME, json!({"action": "wait", "id": id})),
        ])
    });
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let id = agent.jobs()[0].id.clone();
    assert_eq!(result_text(&result_of(&agent, "s")), format!("Job {id} running"));
    assert_eq!(result_text(&result_of(&agent, "w")), format!("Job {id} running"));
    assert!(result_of(&agent, "u").is_error);
    assert_eq!(
        result_text(&result_of(&agent, "x")),
        "action must be wait, status or cancel"
    );
    assert_eq!(result_text(&result_of(&agent, "k")), format!("Job {id} cancelled"));
    assert_eq!(
        result_text(&result_of(&agent, "k2")),
        format!("Job {id} cancelled\njob cancelled")
    );
    assert!(result_of(&agent, "w2").is_error);
    assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled);
    assert!(!roles(&agent.messages()).contains(&"custom".to_owned()));
    let finished = drain(&mut rx).into_iter().filter(|e| kind(e) == "job_finished").count();
    assert_eq!(finished, 1);
}

/// The id of the job whose receipt is the last tool result of `req`.
#[expect(clippy::unwrap_used, reason = "test helper")]
fn job_id_in(req: &StreamRequest) -> String {
    req.messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::ToolResult(r) => r.details.as_ref()?.get("jobId")?.as_str().map(str::to_owned),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn cancel_job_delivers_a_cancelled_result() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 10_000}))]), text("idle")]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let id = agent.jobs()[0].id.clone();
    drain(&mut rx);
    assert!(!agent.cancel_job("job-nope"));
    assert!(agent.cancel_job(&id));
    until(&mut rx, |e| kind(e) == "agent_end").await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled);
    let Some(Message::Custom(c)) = agent.messages().into_iter().find(|m| m.role() == "custom") else {
        panic!()
    };
    assert_eq!(c.details.unwrap()["isError"], true);
    assert!(c.content.text().contains("cancelled"));
}

#[tokio::test]
async fn shutdown_cancels_and_records_jobs() {
    let mock = Mock::new(vec![
        calls(vec![
            call("c1", "bg", json!({"ms": 10_000})),
            call("c2", "bg", json!({"ms": 10_000})),
        ]),
        Reply::Hang,
    ]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "message_update" && agent.jobs().len() == 2).await;
    agent.follow_up(user("queued, dropped"));
    agent.shutdown().await;
    assert!(agent.is_idle());
    assert!(agent.jobs().iter().all(|j| j.status == JobStatus::Cancelled));
    let messages = agent.messages();
    assert_eq!(
        roles(&messages[messages.len() - 2..]),
        ["custom", "custom"],
        "each cancelled job is recorded"
    );
    assert!(messages.last().is_some_and(|m| match m {
        Message::Custom(c) => c.content.text().contains("shut down"),
        _ => false,
    }));
    let count = mock.count();
    agent.start(user("after shutdown"));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(mock.count(), count, "no run after shutdown");
}

/// The hand-over's stop (`Agent::halt`): a job whose tool takes time to stop (its process ends after the cancel) has
/// stopped when `halt` returns, and nothing starts after it: not a prompt typed meanwhile, not a queued message, not the
/// job's own result.
#[tokio::test]
async fn halt_waits_for_the_cancelled_job_to_stop_and_no_turn_starts_after_it() {
    let mock = Mock::new(vec![calls(vec![call("c1", "slow_bg", json!({}))]), text("never")]);
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(SlowStop(Arc::clone(&stopped)))];
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.prompt(user("go")).await;
    let id = agent.jobs()[0].id.clone();
    drain(&mut rx);
    let count = mock.count();
    let messages = agent.messages().len();

    agent.halt(std::time::Duration::from_secs(5)).await;

    assert!(
        stopped.load(std::sync::atomic::Ordering::SeqCst),
        "the job's tool stopped before halt returned"
    );
    assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled, "job {id}");
    assert!(agent.is_idle());
    agent.start(user("typed after the halt"));
    agent.follow_up(user("queued after the halt"));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(mock.count(), count, "no request after the halt");
    assert!(agent.is_idle(), "no run after the halt");
    assert_eq!(
        agent.messages().len(),
        messages + 1,
        "only the cancelled job's result was recorded after the halt"
    );
}

/// A tool that asks its run to end after this batch (what the restart tool does) and queues a follow-up while it runs.
struct EndsTheRun(Arc<std::sync::OnceLock<Agent>>);

impl Tool for EndsTheRun {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "ends_the_run".into(),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let agent = self.0.get().cloned();
        Box::pin(async move {
            let agent = agent.ok_or_else(|| Error::Config("the agent is set before its first run".into()))?;
            agent.stop_after_turn();
            agent.follow_up(user("queued while the restart turn runs"));
            Ok(ToolOutcome::Done(ToolOutput::text("ending")))
        })
    }
}

/// The follow-up queued while a restart's turn runs is not sent to the model: the run ends after its batch, and the
/// follow-up stays queued for the hand-over to carry (`take_for_hand_over`), so the new engine sends it.
#[tokio::test]
async fn a_follow_up_queued_during_the_restart_turn_stays_queued_for_the_hand_over() {
    let mock = Mock::new(vec![
        calls(vec![call("r1", "ends_the_run", json!({}))]),
        text("never sent"),
    ]);
    let slot = Arc::new(std::sync::OnceLock::new());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(EndsTheRun(Arc::clone(&slot)))];
    let agent = Agent::new(cfg);
    slot.set(agent.clone()).ok();
    agent.prompt(user("go")).await;
    assert_eq!(mock.count(), 1, "the run ends after its batch: no second request");
    assert!(agent.is_idle());
    let (steering, follow_up) = agent.take_for_hand_over();
    assert_eq!(steering, [] as [Message; 0]);
    assert_eq!(follow_up.len(), 1, "the follow-up waits for the hand-over");
}

/// A tool whose job, once cancelled, takes 200 ms to stop (its process ends) before it drops its completer.
struct SlowStop(Arc<std::sync::atomic::AtomicBool>);

impl Tool for SlowStop {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "slow_bg".into(),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let stopped = Arc::clone(&self.0);
        Box::pin(async move {
            let (job, done) = Job::new("slow to stop".to_owned());
            tokio::spawn(async move {
                done.cancel.cancelled().await;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                stopped.store(true, std::sync::atomic::Ordering::SeqCst);
                drop(done);
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

struct KeepLast;

impl ContextHook for KeepLast {
    fn transform(&self, mut messages: Vec<Message>, _cancel: CancelToken) -> BoxFuture<'_, Result<Vec<Message>>> {
        let last = messages.pop().into_iter().collect();
        Box::pin(async move { Ok(last) })
    }
}

struct Broken;

impl ContextHook for Broken {
    fn transform(&self, _messages: Vec<Message>, _cancel: CancelToken) -> BoxFuture<'_, Result<Vec<Message>>> {
        Box::pin(async { Err(Error::Config("no context".into())) })
    }
}

#[tokio::test]
async fn context_hook_rewrites_the_request_only() {
    let mock = Mock::new(vec![text("a"), text("b")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.context_hook = Some(Arc::new(KeepLast));
    let agent = Agent::new(cfg);
    agent.prompt(user("one")).await;
    agent.prompt(user("two")).await;
    assert_eq!(roles(&mock.request(1).messages), ["user"]);
    assert_eq!(agent.messages().len(), 4);

    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.context_hook = Some(Arc::new(Broken));
    let agent = Agent::new(cfg);
    agent.prompt(user("x")).await;
    let reply = last_assistant(&agent);
    assert_eq!(reply.stop_reason, StopReason::Error);
    assert_eq!(reply.error_message.as_deref(), Some("config: no context"));
}

#[tokio::test]
async fn provider_failures_end_the_run_with_an_error_message() {
    let mock = Mock::new(vec![Reply::Fail("overloaded".into()), Reply::Truncated]);
    let agent = agent(&mock);
    agent.prompt(user("one")).await;
    let reply = last_assistant(&agent);
    assert_eq!(reply.stop_reason, StopReason::Error);
    assert_eq!(reply.error_message.as_deref(), Some("overloaded"));
    assert_eq!(mock.count(), 1, "nothing is sent after the failed run");
    agent.prompt(user("three")).await;
    let reply = last_assistant(&agent);
    assert_eq!(
        reply.error_message.as_deref(),
        Some("provider stream ended without a result")
    );
}

#[tokio::test]
async fn set_session_id_applies_to_the_next_request() {
    let mock = Mock::new(vec![text("one"), text("two")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.session_id = Some("old".into());
    let agent = Agent::new(cfg);
    agent.prompt(user("first")).await;
    agent.set_session_id(Some("new".into()));
    agent.prompt(user("second")).await;
    assert_eq!(
        mock.request(0).session_id.as_deref(),
        Some("old"),
        "the run before is not changed"
    );
    assert_eq!(mock.request(1).session_id.as_deref(), Some("new"));
    assert_eq!(agent.config().session_id.as_deref(), Some("new"));
    agent.set_session_id(None);
    agent.prompt(user("third")).await;
    assert_eq!(mock.request(2).session_id, None);
}

#[tokio::test]
async fn setters_apply_to_the_next_request() {
    let mock = Mock::new(vec![]);
    let agent = agent(&mock);
    let mut model = common::model();
    model.id = "other".into();
    agent.set_model(model);
    agent.set_thinking(ThinkingLevel::High);
    agent.set_system_prompt("new prompt");
    agent.set_tools(vec![Arc::new(common::Echo)]);
    agent.prompt(user("x")).await;
    let req = mock.request(0);
    assert_eq!(req.model.id, "other");
    assert_eq!(req.thinking, ThinkingLevel::High);
    assert_eq!(req.system_prompt, "new prompt");
    assert_eq!(req.tools.len(), 2);
    assert_eq!(agent.config().system_prompt, "new prompt");
    agent.replace_messages(Vec::new());
    assert_eq!(agent.messages().len(), 0);
}

/// The text of a user message.
fn said(m: &Message) -> String {
    let Message::User(u) = m else {
        panic!("not a user message")
    };
    u.content.text()
}

#[test]
fn agent_end_arrives_with_the_agent_idle() {
    let mock = Mock::new(vec![text("bye")]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    // the run lives on its own runtime thread, so this thread's check races with the run's last steps
    let runner = agent.clone();
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(runner.prompt(user("hi")));
    });
    let mut seen = false;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        while let Some(ev) = rx.recv().await {
            if kind(&ev) == "agent_end" {
                assert!(agent.is_idle(), "idle is set before agent_end is emitted");
                seen = true;
                break;
            }
        }
    });
    assert!(seen);
    worker.join().unwrap();
}

#[tokio::test]
async fn steer_and_follow_up_only_queue_when_idle() {
    let mock = Mock::new(vec![text("p reply"), text("later reply")]);
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.steer(user("steered"));
    agent.follow_up(user("later"));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(agent.is_idle());
    assert!(
        drain(&mut rx).iter().all(|e| kind(e) != "agent_start"),
        "no run started"
    );
    assert_eq!(agent.messages().len(), 0);
    assert_eq!(mock.count(), 0);

    agent.prompt(user("p")).await;
    let first = mock.request(0).messages;
    assert_eq!(roles(&first), ["user", "user"]);
    assert_eq!(said(&first[0]), "p");
    assert_eq!(said(&first[1]), "steered");
    let second = mock.request(1).messages;
    assert_eq!(roles(&second), ["user", "user", "assistant", "user"]);
    assert_eq!(said(&second[3]), "later", "the follow-up is a later turn");
    assert_eq!(mock.count(), 2);
}

#[tokio::test]
async fn set_provider_switches_the_next_request() {
    let old = Mock::new(vec![text("old")]);
    let agent = agent(&old);
    agent.prompt(user("one")).await;
    let new = Mock::new(vec![text("new")]);
    agent.set_provider(new.clone());
    agent.prompt(user("two")).await;
    assert_eq!(old.count(), 1, "no request to the old provider after the switch");
    assert_eq!(new.count(), 1);
    assert_eq!(last_assistant(&agent).text(), "new");
}

#[tokio::test]
async fn job_tool_off_hides_and_refuses_the_job_tool() {
    let mock = Mock::new(vec![
        calls(vec![call(
            "c1",
            JOB_TOOL_NAME,
            json!({"action": "status", "id": "job-x"}),
        )]),
        text("ok"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Echo)];
    cfg.job_tool = false;
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    let names: Vec<_> = mock.request(0).tools.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, ["echo"]);
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&r), "Tool job not found");
}

#[tokio::test]
async fn a_job_that_ended_before_job_wait_is_reported_once() {
    // The job ends while the second batch runs `slow` first, so its delivery is queued before `job wait` returns the
    // same result; the queued copy reached the model a second time after the wait (Opus 5.5 feedback, 2026-12-03).
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 20}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![
            call("s", "slow", json!({"ms": 300})),
            call("w", JOB_TOOL_NAME, json!({"action": "wait", "id": id})),
        ])
    });
    let agent = agent(&mock);
    agent.prompt(user("go")).await;
    let r = result_of(&agent, "w");
    assert!(result_text(&r).ends_with("done\nbg done"), "{}", result_text(&r));
    assert!(
        !roles(&agent.messages()).contains(&"custom".to_owned()),
        "the wait returned it: no delivery as well, {:?}",
        roles(&agent.messages())
    );
}

/// An agent with only the `bg` tool and a job grace of `grace_ms`.
fn graced(mock: &Arc<Mock>, grace_ms: u64) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.job_grace = std::time::Duration::from_millis(grace_ms);
    Agent::new(cfg)
}

#[tokio::test]
async fn a_job_that_ends_within_the_grace_is_a_plain_tool_result() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 10}))]), text("ok")]);
    let agent = graced(&mock, 1000);
    agent.prompt(user("go")).await;
    assert_eq!(result_text(&result_of(&agent, "c1")), "bg done");
    assert!(agent.jobs().is_empty(), "no job was registered");
    assert_eq!(
        roles(&agent.messages()),
        ["user", "assistant", "toolResult", "assistant"]
    );
}

#[tokio::test]
async fn a_job_that_outlives_the_grace_returns_its_receipt() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 10_000}))]), text("ok")]);
    let agent = graced(&mock, 30);
    agent.prompt(user("go")).await;
    let receipt = result_text(&result_of(&agent, "c1"));
    assert!(
        receipt.starts_with("sleeping 10000ms\n[background job job-"),
        "{receipt}"
    );
    assert_eq!(agent.jobs()[0].status, JobStatus::Running);
}

/// A foreground tool that waits for the operator's message, as bash does, and answers with what came first.
struct Listen(Arc<Notify>);

impl Tool for Listen {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "listen".into(),
            description: "Waits for the operator.".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(
        &self,
        _call_id: String,
        _args: serde_json::Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, Result<ToolOutcome>> {
        let started = self.0.clone();
        Box::pin(async move {
            let mut preempt = ctx.updates.preempt();
            started.notify_one();
            let answer = tokio::select! {
                () = preempt.requested() => "operator",
                () = tokio::time::sleep(std::time::Duration::from_secs(10)) => "timeout",
            };
            Ok(ToolOutcome::Done(ToolOutput::text(answer)))
        })
    }
}

#[tokio::test]
async fn an_operator_message_reaches_a_running_tool_call() {
    let mock = Mock::new(vec![calls(vec![call("c1", "listen", json!({}))]), text("ok")]);
    let started = Arc::new(Notify::new());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Listen(started.clone()))];
    let agent = Agent::new(cfg);
    let run = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.prompt(user("go")).await })
    };
    started.notified().await;
    agent.steer(user("operator"));
    run.await.unwrap();
    assert_eq!(result_text(&result_of(&agent, "c1")), "operator");
}

/// `until_cancel`: waits for its cancel, then says whether the agent calls it an interrupt or an abort.
struct UntilCancel(Arc<Notify>);

impl Tool for UntilCancel {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "until_cancel".into(),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let started = self.0.clone();
        Box::pin(async move {
            started.notify_one();
            ctx.cancel.cancelled().await;
            Ok(ToolOutcome::Done(ToolOutput::text(cancel_kind(&ctx))))
        })
    }
}

/// What a cancelled call was cancelled by.
fn cancel_kind(ctx: &ToolContext) -> &'static str {
    if ctx.updates.interrupted() {
        "interrupted"
    } else {
        "aborted"
    }
}

/// Runs a call that waits for its cancel, then interrupts its batch or aborts the run: what the call said, and how many
/// requests the run made.
async fn cancel_a_running_call(abort: bool) -> (String, usize) {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "until_cancel", json!({}))]),
        text("went on"),
    ]);
    let started = Arc::new(Notify::new());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(UntilCancel(started.clone()))];
    let agent = Agent::new(cfg);
    let prompted = agent.clone();
    let run = tokio::spawn(async move { prompted.prompt(user("go")).await });
    started.notified().await;
    if abort {
        agent.abort();
    } else {
        agent.interrupt_tools();
    }
    assert!(run.await.is_ok(), "the prompt panicked");
    (result_text(&result_of(&agent, "c1")), mock.count())
}

/// The operator's Esc (`interrupt_tools`) ends the running calls and the turn goes on with their results; an abort ends
/// the run. A tool tells the two apart.
#[tokio::test]
async fn an_interrupt_ends_the_tool_batch_and_the_run_goes_on() {
    assert_eq!(cancel_a_running_call(false).await, ("interrupted".to_owned(), 2));
    assert_eq!(cancel_a_running_call(true).await, ("aborted".to_owned(), 1));
}

/// A tool whose job ends with "done" once `release` holds `true`; `delegated` makes it work handed to subagents. It says
/// "late" through the call's updates at the same moment, before it ends.
struct Start {
    name: &'static str,
    delegated: bool,
    release: watch::Receiver<bool>,
}

impl Tool for Start {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.name.into(),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let (mut release, delegated) = (self.release.clone(), self.delegated);
        Box::pin(async move {
            let (mut job, done) = Job::new("started");
            job.delegated = delegated;
            tokio::spawn(async move {
                let _ = release.wait_for(|go| *go).await;
                ctx.updates.send(ToolOutput::text("late"));
                done.complete(ToolOutput::text("done"));
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// An agent with a `delegate` and a `plain` [`Start`] tool, which calls `names` and then answers.
fn starting(names: &[&str], release: &watch::Receiver<bool>, grace: std::time::Duration) -> Agent {
    let asked = names.iter().map(|name| call(name, name, json!({}))).collect();
    let mock = Mock::new(vec![calls(asked), text("waiting"), text("seen"), text("seen again")]);
    let mut cfg = AgentConfig::new(mock, common::model());
    cfg.job_grace = grace;
    cfg.tools = [("delegate", true), ("plain", false)]
        .map(|(name, delegated)| {
            Arc::new(Start {
                name,
                delegated,
                release: release.clone(),
            }) as Arc<dyn Tool>
        })
        .to_vec();
    Agent::new(cfg)
}

#[tokio::test]
async fn only_a_subagents_job_counts_as_delegated() {
    let (_go, release) = watch::channel(false);
    let agent = starting(&["delegate", "plain"], &release, std::time::Duration::ZERO);
    agent.prompt(user("go")).await;
    let id = |tool: &str| {
        let jobs = agent.jobs();
        jobs.iter()
            .find(|job| job.tool_name == tool)
            .map(|job| job.id.clone())
            .unwrap_or_default()
    };
    assert!(agent.is_delegated_job(&id("delegate")));
    assert!(!agent.is_delegated_job(&id("plain")));
    assert!(!agent.is_delegated_job("job-unknown"));
}

/// A job that ends within the grace is answered in the call, a subagent's never: its result is always a job message.
#[tokio::test]
async fn a_delegated_job_is_not_answered_within_the_grace() {
    let (_go, release) = watch::channel(true);
    let agent = starting(&["delegate", "plain"], &release, std::time::Duration::from_secs(10));
    agent.prompt(user("go")).await;
    assert!(result_text(&result_of(&agent, "delegate")).contains("[background job"));
    assert_eq!(result_text(&result_of(&agent, "plain")), "done");
}

/// The updates a job sends after its call ended reach the subscribers: also when a compaction took the call out of the
/// conversation, but not when another conversation is in place.
#[tokio::test]
async fn a_jobs_later_updates_follow_its_conversation() {
    for (session, forwarded) in [(None, true), (Some("another"), false)] {
        let (go, release) = watch::channel(false);
        let agent = starting(&["delegate"], &release, std::time::Duration::ZERO);
        agent.prompt(user("go")).await;
        agent.replace_messages(Vec::new());
        agent.set_session_id(session.map(str::to_owned));
        let mut events = agent.subscribe();
        go.send_replace(true);
        let late = tokio::time::timeout(
            std::time::Duration::from_millis(500),
            until(&mut events, |e| kind(e) == "tool_execution_update"),
        )
        .await;
        assert_eq!(late.is_ok(), forwarded, "session {session:?}");
    }
}

/// `held`: a background job that ends with "held done" once `release` holds `true`.
struct Held(watch::Receiver<bool>);

impl Tool for Held {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "held".into(),
            description: "mock held".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let mut release = self.0.clone();
        Box::pin(async move {
            let (job, done) = Job::new("held");
            tokio::spawn(async move {
                let _ = release.wait_for(|go| *go).await;
                done.complete(ToolOutput::text("held done"));
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// The job id in the receipt of the call `call_id` in `req`.
fn receipt_id_of(req: &StreamRequest, call_id: &str) -> String {
    req.messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_call_id == call_id => {
                r.details.as_ref()?.get("jobId")?.as_str().map(str::to_owned)
            }
            _ => None,
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_status_check_takes_back_only_the_queued_delivery_of_its_own_job() {
    // Both jobs end while the model's next response streams, so both results are queued for delivery. The status check
    // of the first job takes back its own result; the second one still reaches the model.
    let (release, go) = watch::channel(false);
    let stream_gate = Arc::new(Notify::new());
    let mock = Mock::new(vec![calls(vec![
        call("c1", "held", json!({})),
        call("c2", "held", json!({})),
    ])]);
    let gate = stream_gate.clone();
    mock.push_fn(move |req| {
        let first = receipt_id_of(req, "c1");
        Reply::Gate(
            gate,
            Box::new(calls(vec![call(
                "s",
                JOB_TOOL_NAME,
                json!({"action": "status", "id": first}),
            )])),
        )
    });
    mock.push(text("done"));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Held(go))];
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    cfg.job_delivered = Some(Arc::new(move |id: &str| sink.lock().unwrap().push(id.to_owned())));
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "job_started").await;
    until(&mut rx, |e| kind(e) == "job_started").await;
    for _ in 0..1000 {
        if mock.count() == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(mock.count(), 2, "the response that checks the first job is streaming");

    release.send_replace(true);
    until(&mut rx, |e| kind(e) == "job_finished").await;
    until(&mut rx, |e| kind(e) == "job_finished").await;
    stream_gate.notify_one();
    agent.wait_idle().await;

    let first = receipt_id_of(&mock.request(1), "c1");
    let second = receipt_id_of(&mock.request(1), "c2");
    assert!(
        result_text(&result_of(&agent, "s")).starts_with(&format!("Job {first} done")),
        "the status check reports the first job done"
    );
    let delivered: Vec<serde_json::Value> = agent
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            Message::Custom(c) => c.details,
            _ => None,
        })
        .collect();
    assert_eq!(
        delivered.len(),
        1,
        "only the second job's result is delivered: {delivered:?}"
    );
    assert_eq!(delivered[0]["jobId"].as_str(), Some(second.as_str()));
    assert_eq!(
        *told.lock().unwrap(),
        [first, second],
        "each job hears once that its result reached the conversation: by the status, then by the delivery"
    );
}

#[tokio::test]
async fn the_job_tool_is_declared_with_its_description_and_parameters() {
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent(&mock);
    agent.prompt(user("go")).await;
    let job = mock
        .request(0)
        .tools
        .into_iter()
        .find(|t| t.name == JOB_TOOL_NAME)
        .expect("the job tool is declared");
    assert!(
        job.description
            .starts_with("Wait for, check or cancel a background job"),
        "{}",
        job.description
    );
    assert_eq!(job.parameters["required"], json!(["action", "id"]));
}

/// `stuck`: a tool that waits on a socket that accepts and never answers, and ignores its cancel token, as a login's
/// HTTP call did.
struct Stuck(std::net::SocketAddr);

impl Tool for Stuck {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "stuck".into(),
            description: "Waits on a socket that never answers.".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let addr = self.0;
        Box::pin(async move {
            let Ok(mut stream) = tokio::net::TcpStream::connect(addr).await else {
                return Ok(ToolOutcome::Done(ToolOutput::error("connect failed")));
            };
            let mut buf = [0u8; 16];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buf).await;
            Ok(ToolOutcome::Done(ToolOutput::text("answered")))
        })
    }
}

/// Esc (the run's abort) ends a turn whose tool ignores its cancel token: the call ends "Operation aborted" within a second,
/// and no request follows.
#[tokio::test]
async fn esc_ends_a_tool_that_ignores_its_cancel_token() {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let mock = Mock::new(vec![calls(vec![call("c1", "stuck", json!({}))]), text("ok")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Stuck(addr))];
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(&mut rx, |e| kind(e) == "tool_execution_start").await;
    agent.abort();
    tokio::time::timeout(std::time::Duration::from_secs(1), agent.wait_idle())
        .await
        .expect("the turn ends within 1 s of Esc");
    let r = result_of(&agent, "c1");
    assert!(r.is_error);
    assert_eq!(result_text(&r), "Operation aborted");
    assert_eq!(mock.count(), 1, "no request after the abort");
}

/// `input`: a foreground tool that waits for any queued operator message (see `ToolUpdates::input_pending`).
struct ListenInput(Arc<Notify>);

impl Tool for ListenInput {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "input".into(),
            description: "Waits for any operator message.".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let started = self.0.clone();
        Box::pin(async move {
            let mut pending = ctx.updates.input_pending();
            started.notify_one();
            pending.requested().await;
            Ok(ToolOutcome::Done(ToolOutput::text("input queued")))
        })
    }
}

/// A new prompt sent during a run (queued as a follow-up) ends a tool's input wait; the message is then delivered.
#[tokio::test]
async fn a_queued_prompt_ends_an_input_wait() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "input", json!({}))]),
        text("ok"),
        text("second"),
    ]);
    let started = Arc::new(Notify::new());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(ListenInput(started.clone()))];
    let agent = Agent::new(cfg);
    let run = {
        let agent = agent.clone();
        tokio::spawn(async move { agent.prompt(user("go")).await })
    };
    started.notified().await;
    agent.start(user("try again"));
    run.await.expect("run");
    assert_eq!(result_text(&result_of(&agent, "c1")), "input queued");
    let again = |m: &Message| matches!(m, Message::User(u) if u.content.text() == "try again");
    // The follow-up joins the run when the model stops (after its reply to the tool result).
    assert_eq!(mock.request(2).messages.iter().filter(|m| again(m)).count(), 1);
    assert_eq!(mock.count(), 3);
}

/// Esc within the grace drops the call's task. The job was not registered yet: its command ran on, in no list, and nothing
/// could stop it.
#[tokio::test]
async fn a_job_aborted_within_the_grace_is_still_listed() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 60_000}))]), text("ok")]);
    let agent = graced(&mock, 30_000);
    let run = agent.clone();
    let run = tokio::spawn(async move { run.prompt(user("go")).await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    agent.abort();
    tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("the run ends")
        .unwrap();
    assert_eq!(agent.jobs().len(), 1, "the command still runs, so it is a job");
    assert_eq!(agent.jobs()[0].status, JobStatus::Running);
}

/// A tool hook that takes its time after a result, as a `PostToolUse` command does.
struct SlowAfter;

impl spidair_agent::ToolHook for SlowAfter {
    fn before(&self, _tool: &str, _args: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        if !out.content.iter().any(|block| block.as_text() == Some("bg done")) {
            return out;
        }
        std::thread::sleep(std::time::Duration::from_millis(800));
        ToolOutput::text("bg done (hooked)")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_hook_on_a_job_result_does_not_hold_the_agent() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 300}))]),
        text("ok"),
        text("seen"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.tool_hook = Some(Arc::new(SlowAfter));
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    // The job ends at 300 ms and its hook runs until 1100 ms.
    let mut slowest = std::time::Duration::ZERO;
    for _ in 0..100 {
        let asked = std::time::Instant::now();
        let _ = agent.is_stopped();
        slowest = slowest.max(asked.elapsed());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(slowest < std::time::Duration::from_millis(300), "held for {slowest:?}");
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    agent.wait_idle().await;
    let delivered = agent
        .messages()
        .iter()
        .any(|m| format!("{m:?}").contains("bg done (hooked)"));
    assert!(delivered, "the result still went through the hook");
}

/// `/new` while a job runs: its result was handed to the new conversation, which knows nothing of it, and a turn ran there.
#[tokio::test]
async fn a_result_of_another_session_waits_for_that_session() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 200}))]),
        text("ok"),
        text("seen"),
    ]);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.session_id = Some("a".into());
    let sink = Arc::clone(&told);
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    let of_a = agent.messages();

    agent.set_session_id(Some("b".into()));
    agent.replace_messages(Vec::new());
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Done);
    assert!(agent.messages().is_empty() && agent.is_idle(), "no turn in session b");
    assert_eq!(mock.count(), 2);
    assert!(
        told.lock().unwrap()[0].contains("Another session's job ended"),
        "{told:?}"
    );
    agent.deliver_owed();
    assert!(agent.is_idle(), "nothing is owed to session b");

    agent.set_session_id(Some("a".into()));
    agent.replace_messages(of_a);
    agent.deliver_owed();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3);
    let results = agent
        .messages()
        .iter()
        .filter(|m| format!("{m:?}").contains("bg done"))
        .count();
    assert_eq!(results, 1);
}

/// The report of a run the operator answered went to whichever session was open when the run ended.
#[tokio::test]
async fn a_result_delivered_to_a_session_waits_until_that_session_is_open() {
    let mock = Mock::new(vec![text("heard"), text("heard too")]);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.session_id = Some("b".into());
    let sink = Arc::clone(&told);
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    let report = |text: &str| recovered_result("run-1", "subagent", &ToolOutput::text(text));

    agent.deliver_to(Some("a".into()), report("the report of a"));
    assert!(agent.is_idle() && agent.messages().is_empty(), "session b gets no run");
    assert!(told.lock().unwrap()[0].contains("run-1"), "{told:?}");
    assert!(agent.take_owed().is_empty(), "nothing is owed to session b");

    agent.deliver_to(Some("b".into()), report("the report of b"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1, "the session in place gets its own at once");
    assert_eq!(told.lock().unwrap().len(), 1, "nothing to say about that one");

    agent.set_session_id(Some("a".into()));
    agent.replace_messages(Vec::new());
    let owed = agent.take_owed();
    assert!(agent.is_idle(), "taken, not delivered: the host asks first");
    assert_eq!(owed.len(), 1);
    assert!(format!("{:?}", owed[0]).contains("the report of a"));
    agent.deliver_owed();
    assert!(agent.is_idle(), "taken once");
}

/// `flush_subscribers_within` says true when every live subscriber pulled, and false when one never does.
#[tokio::test]
async fn flush_subscribers_within_reports_whether_they_pulled() {
    let mock = Mock::new(Vec::new());
    let agent = Agent::new(AgentConfig::new(mock, common::model()));
    assert!(
        agent
            .flush_subscribers_within(std::time::Duration::from_millis(50))
            .await,
        "no subscriber: nothing waits"
    );
    let _never_pulls = agent.subscribe();
    assert!(
        !agent
            .flush_subscribers_within(std::time::Duration::from_millis(50))
            .await,
        "a subscriber that never pulls is not waited for past the limit"
    );
}

/// A run without a session file has nothing to `/resume`: the notice must not send the user there, and the switch
/// records that the new conversation has no file.
#[tokio::test(start_paused = true)]
async fn a_job_of_an_unsaved_conversation_is_not_offered_to_resume() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 100}))]), text("ok")]);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.session_id = Some("a".into());
    let sink = Arc::clone(&told);
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    agent.switch_conversation(Some("b".into()), Vec::new(), false);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let told = told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("no model gets it") && !told[0].contains("/resume"),
        "{told:?}"
    );
}

/// A job that ends while the host opens another session (a question may be open for minutes): no turn starts, the result waits
/// for its session, and the user is told.
#[tokio::test]
async fn a_job_that_ends_during_a_switch_waits_for_its_session() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 100}))]),
        text("ok"),
        text("seen"),
    ]);
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.session_id = Some("a".into());
    let sink = Arc::clone(&told);
    cfg.notify = Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_owned())));
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;

    let held = agent.take_over().await;
    let of_a = agent.messages();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Done);
    assert_eq!(mock.count(), 2, "no turn while the agent is held");
    agent.set_session_id(Some("b".into()));
    agent.replace_messages(Vec::new());
    drop(held);
    assert!(agent.is_idle() && agent.messages().is_empty(), "no turn in session b");
    let notices = told.lock().unwrap().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Another session's job ended"), "{notices:?}");

    let held = agent.take_over().await;
    agent.set_session_id(Some("a".into()));
    agent.replace_messages(of_a);
    drop(held);
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3, "the result is read in its own session");
    assert_eq!(told.lock().unwrap().len(), 1, "said once");
}

/// A clone goes on with the conversation that started the job, under another session id.
#[tokio::test]
async fn a_result_follows_the_conversation_into_a_clone() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "bg", json!({"ms": 100}))]),
        text("ok"),
        text("seen"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Bg)];
    cfg.session_id = Some("a".into());
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    agent.set_session_id(Some("clone".into()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3, "the result started a run in the clone");
}

/// A job that hears that its result was delivered may drop it (a subagent run marks its report as read): a `job` call that
/// only says "running" must not tell it.
#[tokio::test]
async fn a_job_hears_of_its_delivery_only_when_a_job_call_returns_its_result() {
    let (release, go) = watch::channel(false);
    let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let told_while_running = Arc::new(std::sync::Mutex::new(None));
    let mock = Mock::new(vec![calls(vec![call("c1", "held", json!({}))])]);
    mock.push_fn(|req| {
        let id = receipt_id_of(req, "c1");
        calls(vec![
            call("s", JOB_TOOL_NAME, json!({"action": "status", "id": id})),
            call("w", JOB_TOOL_NAME, json!({"action": "wait", "id": id, "timeout": 0.05})),
        ])
    });
    let (seen, snapshot) = (Arc::clone(&told), Arc::clone(&told_while_running));
    mock.push_fn(move |req| {
        *snapshot.lock().unwrap() = Some(seen.lock().unwrap().clone());
        release.send_replace(true);
        let id = receipt_id_of(req, "c1");
        calls(vec![call("w2", JOB_TOOL_NAME, json!({"action": "wait", "id": id}))])
    });
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Held(go))];
    let sink = Arc::clone(&told);
    cfg.job_delivered = Some(Arc::new(move |id: &str| sink.lock().unwrap().push(id.to_owned())));
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;

    let id = agent.jobs()[0].id.clone();
    assert_eq!(result_text(&result_of(&agent, "w")), format!("Job {id} running"));
    assert_eq!(*told_while_running.lock().unwrap(), Some(Vec::new()), "still running");
    assert_eq!(
        result_text(&result_of(&agent, "w2")),
        format!("Job {id} done\nheld done")
    );
    assert_eq!(*told.lock().unwrap(), [id]);
}

/// An extension's message may name a job in its details: it is not the job's result.
#[tokio::test]
async fn a_message_about_a_job_is_not_its_delivery() {
    let mock = Mock::new(vec![text("noted")]);
    let agent = agent(&mock);
    let told = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&told);
    agent.set_job_delivered(Some(Arc::new(move |id: &str| sink.lock().unwrap().push(id.to_owned()))));
    let note = CustomMessage {
        custom_type: "watchdog".into(),
        content: "job-1 prints nothing".into(),
        display: true,
        details: Some(json!({"jobId": "job-1"})),
        timestamp: 1,
        extra: spidair_types::Extra::new(),
    };
    agent.prompt(Message::Custom(note)).await;
    assert_eq!(mock.count(), 1, "the message reached the model");
    assert_eq!(*told.lock().unwrap(), [] as [String; 0]);
}

/// A restart while the model waits on a job: the wait returns the cancelled job, so no `job_result` message is recorded
/// beside it, which would stand between the call and its result.
#[tokio::test]
async fn a_restart_during_a_job_wait_records_no_second_result() {
    let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": 60_000}))])]);
    mock.push_fn(|req| {
        let id = job_id_in(req);
        calls(vec![call("w", JOB_TOOL_NAME, json!({"action": "wait", "id": id}))])
    });
    let agent = agent(&mock);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    until(
        &mut rx,
        |e| matches!(e, AgentEvent::ToolExecutionStart { tool_call_id, .. } if tool_call_id == "w"),
    )
    .await;
    // The start is told just before the tool runs: let the call reach its wait.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    agent.halt(std::time::Duration::from_secs(5)).await;
    assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled);
    let recorded = roles(&agent.messages());
    assert_eq!(
        recorded[..5],
        ["user", "assistant", "toolResult", "assistant", "toolResult"]
    );
    assert!(!recorded.contains(&"custom".to_owned()), "{recorded:?}");
}

/// Starts a job and hands its completer to the test.
struct HeldJob(Arc<std::sync::Mutex<Option<spidair_types::JobCompleter>>>);

impl Tool for HeldJob {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "held".into(),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let (job, done) = Job::new("held");
            *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(done);
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// A cancelled job whose tool stops before the job's watcher runs ends quietly. The app restores the terminal on a panic of
/// any task, so a panic here takes the screen away from a session that goes on.
#[tokio::test]
async fn a_cancelled_job_whose_tool_stops_at_once_ends_without_a_panic() {
    static PANICS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // The job's receiver panics inside tokio; other tests of this binary panic on purpose elsewhere.
        if info.to_string().contains("oneshot") {
            PANICS.lock().unwrap().push(info.to_string());
        }
        before(info);
    }));
    let mock = Mock::new(vec![calls(vec![call("c1", "held", json!({}))]), text("started")]);
    let completer = Arc::new(std::sync::Mutex::new(None));
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(HeldJob(completer.clone()))];
    let agent = Agent::new(cfg);
    agent.start(user("go"));
    agent.wait_idle().await;
    // Both in one poll of this task: the job is cancelled, then its tool stops, and only then can the watcher run.
    tokio::join!(agent.halt(std::time::Duration::from_secs(5)), async {
        assert_eq!(agent.jobs()[0].status, JobStatus::Cancelled);
        drop(completer.lock().unwrap().take());
    });
    assert_eq!(*PANICS.lock().unwrap(), Vec::<String>::new());
}

/// A steer ends an input wait as a queued prompt does.
#[tokio::test]
async fn a_steer_ends_an_input_wait() {
    let mock = Mock::new(vec![calls(vec![call("c1", "input", json!({}))]), text("ok")]);
    let started = Arc::new(Notify::new());
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(ListenInput(started.clone()))];
    let agent = Agent::new(cfg);
    agent.start(user("go"));
    started.notified().await;
    agent.steer(user("never mind"));
    tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
        .await
        .expect("the wait ends");
    assert_eq!(result_text(&result_of(&agent, "c1")), "input queued");
}

/// The first request of session `a` starts a `held` job, and the job ends while session `b` is open: its result is owed to `a`.
/// Returns the agent, still in `b`, and the conversation of `a`.
async fn with_a_result_owed_to_session_a(mock: &Arc<Mock>) -> (Agent, Vec<Message>) {
    let (release, go) = watch::channel(false);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Held(go))];
    cfg.session_id = Some("a".into());
    let agent = Agent::new(cfg);
    agent.prompt(user("go")).await;
    let of_a = agent.messages();
    let mut rx = agent.subscribe();
    agent.set_session_id(Some("b".into()));
    agent.replace_messages(Vec::new());
    release.send_replace(true);
    until(&mut rx, |e| kind(e) == "job_finished").await;
    assert!(agent.is_idle(), "session b gets no run");
    (agent, of_a)
}

/// Whether the last request carries the result of the `held` job.
fn last_request_has_the_result(mock: &Mock) -> bool {
    let messages = mock.request(mock.count() - 1).messages;
    messages.iter().any(|m| format!("{m:?}").contains("held done"))
}

/// The conversation that started the job goes on in a copy: the result follows it there, though the session is another one.
#[tokio::test]
async fn an_owed_result_is_delivered_to_a_clone_of_its_conversation() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "held", json!({}))]),
        text("ok"),
        text("seen"),
    ]);
    let (agent, of_a) = with_a_result_owed_to_session_a(&mock).await;
    agent.set_session_id(Some("clone of a".into()));
    agent.replace_messages(of_a);
    agent.deliver_owed();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3, "the result starts a run");
    assert!(last_request_has_the_result(&mock));
}

/// The session was compacted since the job started, so its conversation no longer holds the call: the result is still its own.
#[tokio::test]
async fn an_owed_result_is_delivered_to_its_session_after_a_compaction() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "held", json!({}))]),
        text("ok"),
        text("seen"),
    ]);
    let (agent, _) = with_a_result_owed_to_session_a(&mock).await;
    agent.set_session_id(Some("a".into()));
    agent.replace_messages(vec![user("a summary of what came before").into()]);
    agent.deliver_owed();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 3, "the result starts a run");
    assert!(last_request_has_the_result(&mock));
}

/// `build`: a background job that tells its process and its last output line, then ends.
struct Tells;

impl Tool for Tells {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "build".into(),
            description: "mock build".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async {
            let (mut job, done) = Job::new("building");
            let (tell, lines) = tokio::sync::mpsc::unbounded_channel();
            job.progress = Some(lines);
            tokio::spawn(async move {
                let _keep = done;
                tell.send(JobProgress::Pid(4321)).ok();
                tell.send(JobProgress::LastLine("compiling 3 of 9".into())).ok();
                std::future::pending::<()>().await;
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

/// The jobs panel shows a job's last output line, and its process for a kill by hand, while the job runs.
#[tokio::test]
async fn what_a_running_job_reports_reaches_the_subscribers() {
    let mock = Mock::new(vec![calls(vec![call("c1", "build", json!({}))]), text("ok")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(Tells)];
    let agent = Agent::new(cfg);
    let mut rx = agent.subscribe();
    agent.start(user("go"));
    let told = until(&mut rx, |e| kind(e) == "job_pid").await;
    let id = agent.jobs()[0].id.clone();
    assert!(matches!(told, AgentEvent::JobPid { job_id, pid: 4321 } if job_id == id));
    let told = until(&mut rx, |e| kind(e) == "job_progress").await;
    assert!(
        matches!(told, AgentEvent::JobProgress { job_id, last_line } if job_id == id && last_line == "compiling 3 of 9")
    );
    assert_eq!(agent.jobs()[0].status, JobStatus::Running);
}

/// The rows of the table for one job state: the session open and whether the conversation holds the job's call.
fn assert_work_pending_rows(agent: &Agent, one: &[Message], done: bool) {
    let sources = [Vec::new(), one.to_vec()];
    for (session, held, want) in [
        ("one", true, !done),
        ("one", false, !done),
        ("two", true, !done),
        ("two", false, false),
    ] {
        agent.switch_conversation(Some(session.into()), sources[usize::from(held)].clone(), true);
        assert_eq!(
            agent.work_pending(),
            want,
            "a {} job: session {session}, its call held {held}",
            if done { "finished" } else { "running" }
        );
    }
}

/// `work_pending` is what herdr reads to leave `working`: a background job counts only while it runs and its result
/// would join (or start) a run of the conversation now open — it was started in this session, or the conversation
/// holds its call. Every row: whether it runs, the session open, whether the conversation holds the job's call, and
/// whether it counts.
#[tokio::test]
async fn work_pending_is_a_running_job_only_where_its_result_would_go() {
    for (ms, done) in [(60_000, false), (100, true)] {
        let mock = Mock::new(vec![calls(vec![call("c1", "bg", json!({"ms": ms}))]), text("started")]);
        let agent = agent(&mock);
        agent.set_session_id(Some("one".into()));
        agent.prompt(user("go")).await;
        let one = agent.messages();
        if done {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            assert_eq!(agent.jobs()[0].status, JobStatus::Done);
        }
        assert_work_pending_rows(&agent, &one, done);
    }
}
