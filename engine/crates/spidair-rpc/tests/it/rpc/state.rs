//! State reports: `get_state`, `get_messages`, `get_last_assistant_text`, `get_session_stats`, and the no-op commands.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

use super::harness::{Hang, mock_rig, real_provider, start, start_model};

#[tokio::test]
async fn get_state_on_a_fresh_session_has_pis_fields() {
    let (mut rig, mock) = mock_rig(Vec::new()).await;
    let model = start_model(&mock.base_url());
    let reply = rig.client.call(r#"{"id":"s1","type":"get_state"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "s1", "type": "response", "command": "get_state", "success": true,
        "data": {
            "model": serde_json::to_value(&model).expect("model json"),
            "thinkingLevel": "off",
            "isStreaming": false,
            "isCompacting": false,
            "steeringMode": "all",
            "followUpMode": "one-at-a-time",
            "sessionId": "test-session",
            "autoCompactionEnabled": false,
            "messageCount": 0,
            "pendingMessageCount": 0,
        }})
    );
}

#[tokio::test]
async fn get_state_reports_the_session_file_when_there_is_one() {
    let model = start_model("http://unused.invalid");
    let agent = Agent::new(AgentConfig::new(Arc::new(Hang), model));
    let mut rig = start(
        agent,
        "http://unused.invalid",
        Some(PathBuf::from("/tmp/session.jsonl")),
    );
    let reply = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(reply["data"]["sessionFile"], "/tmp/session.jsonl");
    assert!(reply.get("id").is_none());
}

#[tokio::test]
async fn get_state_and_messages_reflect_a_finished_run() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("hello world".into())]).await;
    rig.client.send(r#"{"type":"prompt","message":"say hi"}"#).await;
    rig.client.until_settled().await;

    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["isStreaming"], false);
    assert_eq!(state["data"]["messageCount"], 2);

    let reply = rig.client.call(r#"{"id":"m1","type":"get_messages"}"#).await;
    assert_eq!(reply["command"], "get_messages");
    let messages = reply["data"]["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(
        messages[1]["content"][0],
        json!({"type": "text", "text": "hello world"})
    );
    assert_eq!(messages[1]["stopReason"], "stop");
}

#[tokio::test]
async fn get_last_assistant_text_is_null_before_any_reply() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let reply = rig.client.call(r#"{"type":"get_last_assistant_text"}"#).await;
    assert_eq!(reply["data"], json!({"text": null}));
}

#[tokio::test]
async fn get_last_assistant_text_returns_the_reply() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("hello world".into())]).await;
    rig.client.send(r#"{"type":"prompt","message":"hi"}"#).await;
    rig.client.until_settled().await;
    let reply = rig.client.call(r#"{"id":"t","type":"get_last_assistant_text"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "t", "type": "response", "command": "get_last_assistant_text", "success": true,
               "data": {"text": "hello world"}})
    );
}

#[tokio::test]
async fn get_session_stats_counts_messages_and_sums_usage() {
    let mock = MockAnthropic::start(vec![Reply::Text("hello world".into()), Reply::Text("again".into())]).await;
    // $1 per output token and nothing else, so the cost is the number of output tokens.
    let mut model = start_model(&mock.base_url());
    model.cost.output = 1_000_000.0;
    let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
    let mut rig = start(agent, &mock.base_url(), None);
    for prompt in [
        r#"{"type":"prompt","message":"hi"}"#,
        r#"{"type":"prompt","message":"more"}"#,
    ] {
        rig.client.call_until_settled(prompt).await;
    }

    let messages = rig.client.call(r#"{"type":"get_messages"}"#).await;
    let stats = rig.client.call(r#"{"id":"st","type":"get_session_stats"}"#).await;
    assert_eq!(stats["command"], "get_session_stats");
    let data = &stats["data"];
    assert_eq!(data["sessionId"], "test-session");
    assert_eq!(data["userMessages"], 2);
    assert_eq!(data["assistantMessages"], 2);
    assert_eq!(data["toolCalls"], 0);
    assert_eq!(data["toolResults"], 0);
    assert_eq!(data["totalMessages"], 4);
    // The mock reports no uncached input and 5 output tokens per reply; the cache split is read off each message.
    assert_eq!(data["tokens"]["input"], 0);
    assert_eq!(data["tokens"]["output"], 10);
    let sum = |key: &str| {
        [1, 3]
            .iter()
            .map(|i| messages["data"]["messages"][*i]["usage"][key].as_u64().expect("usage"))
            .sum::<u64>()
    };
    assert_eq!(data["tokens"]["cacheRead"], sum("cacheRead"));
    assert_eq!(data["tokens"]["cacheWrite"], sum("cacheWrite"));
    assert_eq!(data["tokens"]["total"], 10 + sum("cacheRead") + sum("cacheWrite"));
    assert_eq!(data["cost"], 10.0);
    assert!(data.get("contextUsage").is_none());
}

#[tokio::test]
async fn abort_retry_and_get_commands_answer_without_state() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client.call(r#"{"id":"r","type":"abort_retry"}"#).await,
        json!({"id": "r", "type": "response", "command": "abort_retry", "success": true})
    );
    assert_eq!(
        rig.client.call(r#"{"id":"c","type":"get_commands"}"#).await,
        json!({"id": "c", "type": "response", "command": "get_commands", "success": true,
               "data": {"commands": []}})
    );
}

/// The client closed its reading end and keeps the other one open: the server must end, not serve nobody for ever.
#[tokio::test]
async fn a_server_whose_output_is_gone_ends_although_its_input_is_open() {
    use tokio::io::AsyncWriteExt as _;
    let model = start_model("http://unused.invalid");
    let agent = Agent::new(AgentConfig::new(Arc::new(Hang), model));
    let host = super::harness::Recording::new("http://unused.invalid");
    let info = spidair_rpc::ServeInfo {
        session_id: "s".into(),
        session_file: None,
        session_name: None,
    };
    let (mut input, server_input) = tokio::io::duplex(1 << 16);
    let (output, server_output) = tokio::io::duplex(1 << 16);
    drop(output);
    let asks = tokio::sync::mpsc::unbounded_channel().1;
    let reader = tokio::io::BufReader::new(server_input);
    let serving = tokio::spawn(spidair_rpc::serve(
        agent,
        info,
        Arc::new(host),
        asks,
        reader,
        server_output,
    ));
    // The failed write is seen after the command that comes next.
    let ended = async {
        while !serving.is_finished() {
            let _ = input.write_all(b"{\"type\":\"get_state\"}\n").await;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), ended)
        .await
        .expect("the server ends");
    assert!(
        serving.await.expect("no panic").is_err(),
        "the failed write is reported"
    );
}
