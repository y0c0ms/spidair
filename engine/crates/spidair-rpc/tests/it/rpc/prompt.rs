//! Runs: `prompt`, `steer`, `follow_up`, `abort`, and the end of input while a run is open.

use std::time::Duration;

use serde_json::{Value, json};
use spidair_agent::AgentEvents;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{AgentEvent, UserMessage};

use super::harness::{hang_rig, kinds, mock_rig, response};

/// The text of a user message as the mock received it (`content` is a string or text blocks).
fn user_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        other => panic!("unexpected user content {other}"),
    }
}

/// The user messages of one request to the model, in order.
fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| m["role"] == "user")
        .map(user_text)
        .collect()
}

/// Asserts that no output line but `queue_update` arrives for `wait`: the agent is holding the command, not starting a
/// run (Pi announces the queue change, nothing else).
async fn assert_no_output_for(rig: &mut super::harness::Rig, wait: Duration) {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match tokio::time::timeout_at(deadline, rig.client.next()).await {
            Err(_) => return,
            Ok(line) if line["type"] == "queue_update" => {}
            Ok(line) => panic!("unexpected output: {line}"),
        }
    }
}

#[tokio::test]
async fn prompt_replies_started_then_streams_the_run_then_settles() {
    let (mut rig, mock) = mock_rig(vec![Reply::Text("hello world".into())]).await;
    rig.client
        .send(r#"{"id":"p1","type":"prompt","message":"say hi"}"#)
        .await;
    let lines = rig.client.until_settled().await;

    assert_eq!(
        lines[0],
        json!({"id": "p1", "type": "response", "command": "prompt", "success": true,
               "data": {"disposition": "started"}})
    );
    assert_eq!(
        kinds(&lines),
        [
            "response",
            "agent_start",
            "turn_start",
            "message_start",
            "message_end",
            "message_start",
            "message_end",
            "turn_end",
            "agent_end",
            "agent_settled",
        ]
    );
    assert_eq!(lines.last(), Some(&json!({"type": "agent_settled", "aborted": false})));
    let streamed: String = lines
        .iter()
        .filter_map(|v| v["assistantMessageEvent"]["delta"].as_str())
        .collect();
    assert_eq!(streamed, "hello world");

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["messages"][0]["role"], "user");
    assert!(
        requests[0]["messages"][0].to_string().contains("say hi"),
        "{}",
        requests[0]
    );
}

#[tokio::test]
async fn prompt_while_running_without_streaming_behavior_fails_with_pis_message() {
    let mut rig = hang_rig();
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;

    rig.client
        .send(r#"{"id":"p2","type":"prompt","message":"again"}"#)
        .await;
    let lines = rig.client.read_until(|v| v["id"] == "p2").await;
    assert_eq!(
        response(&lines, "p2"),
        &json!({"id": "p2", "type": "response", "command": "prompt", "success": false,
               "error": "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message."})
    );
    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    let mut after = rig.client.read_until(|v| v["id"] == "a1").await;
    if !after.iter().any(|v| v["type"] == "agent_settled") {
        after.extend(rig.client.until_settled().await);
    }
    assert!(
        after.contains(&json!({"type": "agent_settled", "aborted": true})),
        "{after:#?}"
    );
}

#[tokio::test]
async fn prompt_with_streaming_behavior_is_queued_while_running() {
    for (behavior, id, queued) in [
        ("steer", "p2", json!({"steering": ["next"], "followUp": []})),
        ("followUp", "p3", json!({"steering": [], "followUp": ["next"]})),
    ] {
        let mut rig = hang_rig();
        rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
        rig.client.read_until(|v| v["id"] == "p1").await;

        rig.client
            .send(&format!(
                r#"{{"id":"{id}","type":"prompt","message":"next","streamingBehavior":"{behavior}"}}"#
            ))
            .await;
        let lines = rig.client.read_until(|v| v["id"] == id).await;
        assert_eq!(
            response(&lines, id),
            &json!({"id": id, "type": "response", "command": "prompt", "success": true,
                   "data": {"disposition": "queued"}}),
            "{behavior}"
        );
        let cleared = rig.client.call(r#"{"type":"clear_queue"}"#).await;
        assert_eq!(cleared["data"], queued, "{behavior}");
        rig.client.send(r#"{"type":"abort"}"#).await;
        rig.client.until_settled().await;
    }
}

#[tokio::test]
async fn steer_and_follow_up_are_queued_while_running() {
    let mut rig = hang_rig();
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;

    rig.client
        .send(r#"{"id":"s1","type":"steer","message":"change course"}"#)
        .await;
    let lines = rig.client.read_until(|v| v["id"] == "s1").await;
    assert_eq!(
        response(&lines, "s1"),
        &json!({"id": "s1", "type": "response", "command": "steer", "success": true,
               "data": {"disposition": "queued"}})
    );
    rig.client
        .send(r#"{"id":"f1","type":"follow_up","message":"then this"}"#)
        .await;
    let lines = rig.client.read_until(|v| v["id"] == "f1").await;
    assert_eq!(
        response(&lines, "f1"),
        &json!({"id": "f1", "type": "response", "command": "follow_up", "success": true,
               "data": {"disposition": "queued"}})
    );
    let cleared = rig.client.call(r#"{"type":"clear_queue"}"#).await;
    assert_eq!(
        cleared["data"],
        json!({"steering": ["change course"], "followUp": ["then this"]})
    );
    rig.client.send(r#"{"type":"abort"}"#).await;
    rig.client.until_settled().await;
}

#[tokio::test]
async fn steer_to_an_idle_agent_is_held_until_the_next_prompt() {
    let (mut rig, mock) = mock_rig(vec![Reply::Text("ok".into())]).await;
    let reply = rig.client.call(r#"{"id":"s1","type":"steer","message":"hi"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "s1", "type": "response", "command": "steer", "success": true,
               "data": {"disposition": "queued"}})
    );
    assert_no_output_for(&mut rig, Duration::from_millis(200)).await;
    assert!(rig.agent.is_idle());
    assert_eq!(mock.requests().len(), 0);

    let lines = rig
        .client
        .call_until_settled(r#"{"id":"p1","type":"prompt","message":"go"}"#)
        .await;
    assert!(kinds(&lines).contains(&"agent_end"));
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    // The steering message joins the run that the prompt starts, after the prompt message.
    assert_eq!(user_texts(&requests[0]), ["go", "hi"]);
}

#[tokio::test]
async fn follow_up_to_an_idle_agent_is_delivered_after_the_first_turn_of_the_next_run() {
    let (mut rig, mock) = mock_rig(vec![Reply::Text("one".into()), Reply::Text("two".into())]).await;
    let reply = rig
        .client
        .call(r#"{"id":"f1","type":"follow_up","message":"later"}"#)
        .await;
    assert_eq!(
        reply,
        json!({"id": "f1", "type": "response", "command": "follow_up", "success": true,
               "data": {"disposition": "queued"}})
    );
    assert_no_output_for(&mut rig, Duration::from_millis(200)).await;
    assert_eq!(mock.requests().len(), 0);

    let lines = rig
        .client
        .call_until_settled(r#"{"id":"p1","type":"prompt","message":"first"}"#)
        .await;
    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "one request per assistant turn");
    assert_eq!(
        user_texts(&requests[0]),
        ["first"],
        "the follow-up is not in the first turn"
    );
    assert_eq!(user_texts(&requests[1]), ["first", "later"]);

    // The follow-up's user message is emitted after the first turn ends.
    let first_turn_end = lines.iter().position(|v| v["type"] == "turn_end").expect("turn_end");
    let follow_up_start = lines
        .iter()
        .position(|v| {
            v["type"] == "message_start" && v["message"]["role"] == "user" && user_text(&v["message"]) == "later"
        })
        .expect("follow-up message_start");
    assert!(first_turn_end < follow_up_start, "{}", kinds(&lines).join(" "));
}

#[tokio::test]
async fn agent_settled_follows_agent_end_without_a_delay() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("hello".into())]).await;
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"hi"}"#).await;
    // Read up to agent_end; the very next line must be agent_settled, with nothing in between.
    let mut lines = rig.client.read_until(|v| v["type"] == "agent_end").await;
    let settled = tokio::time::timeout(Duration::from_millis(100), rig.client.next())
        .await
        .expect("agent_settled within 100 ms of agent_end");
    lines.push(settled);
    assert_eq!(lines.last(), Some(&json!({"type": "agent_settled", "aborted": false})));
}

#[tokio::test]
async fn abort_stops_the_run_and_the_run_settles_aborted() {
    let mut rig = hang_rig();
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;

    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    let mut lines = rig.client.read_until(|v| v["id"] == "a1").await;
    assert_eq!(
        response(&lines, "a1"),
        &json!({"id": "a1", "type": "response", "command": "abort", "success": true})
    );
    if !lines.iter().any(|v| v["type"] == "agent_settled") {
        lines.extend(rig.client.until_settled().await);
    }
    assert!(kinds(&lines).contains(&"agent_end"));
    assert!(
        lines.contains(&json!({"type": "agent_settled", "aborted": true})),
        "{lines:#?}"
    );
}

#[tokio::test]
async fn end_of_input_aborts_the_open_run_and_serve_returns_ok() {
    let mut rig = hang_rig();
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;

    let rest = rig.client.close().await;
    assert!(kinds(&rest).ends_with(&["agent_end", "agent_settled"]), "{rest:#?}");
    assert_eq!(rest.last(), Some(&json!({"type": "agent_settled", "aborted": true})));
    rig.serve
        .await
        .expect("serve task joins")
        .expect("serve returns Ok at end of input");
    assert!(rig.agent.is_idle());
}

#[tokio::test]
async fn end_of_input_on_an_idle_agent_writes_nothing_more() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client.call(r#"{"id":"s","type":"get_state"}"#).await["success"],
        true
    );
    let rest = rig.client.close().await;
    assert_eq!(rest, Vec::<Value>::new());
    rig.serve
        .await
        .expect("serve task joins")
        .expect("serve returns Ok at end of input");
}

#[tokio::test]
async fn a_failed_request_ends_the_run_as_an_error_and_settles_not_aborted() {
    let (mut rig, mock) = mock_rig(vec![Reply::Error {
        status: 400,
        body: r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad request"}}"#.into(),
    }])
    .await;
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"hi"}"#).await;
    let lines = rig.client.until_settled().await;
    assert!(lines.contains(&json!({"type": "agent_settled", "aborted": false})));
    let end = lines.iter().find(|v| v["type"] == "agent_end").expect("agent_end");
    let last = end["messages"].as_array().and_then(|m| m.last()).expect("messages");
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["stopReason"], "error");
    assert_eq!(mock.exhausted(), 0);
    let headers = &mock.headers()[0];
    assert!(
        headers.contains(&("x-api-key".to_owned(), "test-key".to_owned())),
        "{headers:?}"
    );
}

#[tokio::test]
async fn a_tool_call_streams_its_execution_events_with_is_error_at_top_level() {
    let (mut rig, mock) = mock_rig(vec![Reply::ToolUse {
        id: "toolu_1".into(),
        name: "read".into(),
        input: json!({"path": "a.rs"}),
        then_text: "done".into(),
    }])
    .await;
    rig.client
        .send(r#"{"id":"p1","type":"prompt","message":"read it"}"#)
        .await;
    let lines = rig.client.until_settled().await;
    let k = kinds(&lines);
    let start = k.iter().position(|t| *t == "tool_execution_start").expect("tool start");
    let end = k.iter().position(|t| *t == "tool_execution_end").expect("tool end");
    assert!(start < end, "{k:?}");
    let end_event = lines
        .iter()
        .find(|v| v["type"] == "tool_execution_end")
        .expect("tool end event");
    assert_eq!(end_event["toolName"], "read");
    assert_eq!(end_event["toolCallId"], "toolu_1");
    assert_eq!(end_event["isError"], true, "no tool named read is registered");
    assert!(
        !end_event["result"]
            .as_object()
            .is_some_and(|r| r.contains_key("isError"))
    );
    assert_eq!(lines.last(), Some(&json!({"type": "agent_settled", "aborted": false})));
    assert_eq!(
        mock.requests().len(),
        2,
        "one request for the tool call, one for the reply after it"
    );
    assert_eq!(mock.exhausted(), 0);
}

#[tokio::test]
async fn a_queued_follow_up_announces_the_queue_like_pi() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("one".into())]).await;
    rig.client
        .send(r#"{"id":"f1","type":"follow_up","message":"later"}"#)
        .await;
    // The response and Pi's `queue_update` (in either order), and nothing that starts a run.
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    while let Ok(line) = tokio::time::timeout_at(deadline, rig.client.next()).await {
        seen.push(line);
    }
    let update = seen
        .iter()
        .find(|l| l["type"] == "queue_update")
        .unwrap_or_else(|| panic!("a queue_update: {seen:?}"));
    assert_eq!(update["followUp"], json!(["later"]), "{update}");
    assert_eq!(update["steering"], json!([]), "{update}");
    assert!(seen.iter().any(|l| l["type"] == "response"), "{seen:?}");
    assert!(
        !seen.iter().any(|l| l["type"] == "agent_start"),
        "no run starts: {seen:?}"
    );
}

/// Refuses every prompt, as a `UserPromptSubmit` command of the user may.
struct Refuses;

impl spidair_agent::LifecycleHook for Refuses {
    fn prompt_submit(&self, _prompt: &str) -> Result<(), String> {
        Err("no secrets please".to_owned())
    }
}

/// It was answered `started`, and no event followed: a client (a subagent's parent) waited for ever.
#[tokio::test]
async fn a_prompt_a_hook_refuses_is_a_failed_prompt() {
    let model = super::harness::start_model("http://unused.invalid");
    let mut cfg = spidair_agent::AgentConfig::new(std::sync::Arc::new(super::harness::Hang), model);
    cfg.lifecycle_hooks = vec![std::sync::Arc::new(Refuses)];
    let mut rig = super::harness::start(spidair_agent::Agent::new(cfg), "http://unused.invalid", None);
    let reply = rig
        .client
        .call(r#"{"id":"p1","type":"prompt","message":"hello"}"#)
        .await;
    assert_eq!(reply["success"], false, "{reply}");
    assert_eq!(reply["error"], "prompt refused by a hook: no secrets please");
    assert!(rig.agent.is_idle());
    assert_eq!(
        rig.agent.clear_queues(),
        (vec![], vec![]),
        "nothing is left for the next prompt"
    );
}

/// Reads `events` up to the next settle.
async fn settled(events: &mut AgentEvents) {
    while let Some(event) = events.recv().await {
        if matches!(event, AgentEvent::AgentSettled { .. }) {
            return;
        }
    }
}

/// The second run starts the moment the first has settled, before the pump need have written that line: both settles are
/// written, each once, after its own run's end.
#[tokio::test]
async fn each_run_settles_once_in_order_even_when_a_follow_up_starts_after_it() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("one".into()), Reply::Text("two".into())]).await;
    let mut events = rig.agent.subscribe();
    let agent = rig.agent.clone();
    let follow_up = tokio::spawn(async move {
        settled(&mut events).await;
        agent.start(UserMessage::new("and then"));
        // Keeps pulling until the second run settles: the agent waits for its subscribers.
        settled(&mut events).await;
    });
    rig.client.send(r#"{"type":"prompt","message":"first"}"#).await;
    let mut lines = rig.client.until_settled().await;
    lines.extend(rig.client.until_settled().await);
    follow_up.await.expect("follow-up task");
    let ends: Vec<&str> = kinds(&lines)
        .into_iter()
        .filter(|kind| matches!(*kind, "agent_start" | "agent_end" | "agent_settled"))
        .collect();
    assert_eq!(
        ends,
        [
            "agent_start",
            "agent_end",
            "agent_settled",
            "agent_start",
            "agent_end",
            "agent_settled"
        ]
    );
}
