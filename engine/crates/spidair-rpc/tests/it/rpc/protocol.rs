//! The line protocol: parse errors, unknown commands, ignored lines, and the echoed `id`.

use serde_json::{Value, json};

use super::harness::{hang_rig, mock_rig};

#[tokio::test]
async fn a_line_that_is_not_json_gets_a_parse_failure_without_an_id() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    rig.client.send("{not json").await;
    let reply = rig.client.next().await;
    assert_eq!(reply["type"], "response");
    assert_eq!(reply["command"], "parse");
    assert_eq!(reply["success"], false);
    assert!(
        reply["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("Failed to parse command: ")),
        "{reply}"
    );
    assert!(reply.get("id").is_none());
}

#[tokio::test]
async fn an_unknown_command_is_refused_with_its_id() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client.call(r#"{"id":"u1","type":"bash","command":"ls"}"#).await,
        json!({"id": "u1", "type": "response", "command": "bash", "success": false,
               "error": "Unknown command: bash"})
    );
}

#[tokio::test]
async fn a_line_without_a_type_is_an_unknown_undefined_command() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client.call(r#"{"id":"n"}"#).await,
        json!({"id": "n", "type": "response", "command": "undefined", "success": false,
               "error": "Unknown command: undefined"})
    );
    assert_eq!(rig.client.call("42").await["error"], "Unknown command: undefined");
}

#[tokio::test]
async fn a_known_command_with_bad_fields_names_the_command_and_echoes_the_id() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let reply = rig.client.call(r#"{"id":"b1","type":"prompt"}"#).await;
    assert_eq!(reply["id"], "b1");
    assert_eq!(reply["command"], "prompt");
    assert_eq!(reply["success"], false);
    assert!(
        reply["error"].as_str().is_some_and(|e| e.contains("message")),
        "{reply}"
    );
}

#[tokio::test]
async fn blank_lines_and_extension_ui_responses_produce_no_output() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    rig.client.send("").await;
    rig.client.send("   ").await;
    rig.client
        .send(r#"{"type":"extension_ui_response","id":"x","value":"y"}"#)
        .await;
    let reply = rig.client.call(r#"{"id":"g","type":"get_state"}"#).await;
    assert_eq!(reply["id"], "g", "the first line out answers the first command");
}

#[tokio::test]
async fn every_command_answer_echoes_its_id_and_carries_no_id_without_one() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let commands = [
        r#""type":"prompt","message":"hi""#,
        r#""type":"steer","message":"hi""#,
        r#""type":"follow_up","message":"hi""#,
        r#""type":"abort""#,
        r#""type":"get_state""#,
        r#""type":"get_messages""#,
        r#""type":"set_model","provider":"p","modelId":"m""#,
        r#""type":"get_available_models""#,
        r#""type":"set_thinking_level","level":"high""#,
        r#""type":"cycle_thinking_level""#,
        r#""type":"get_available_thinking_levels""#,
        r#""type":"get_session_stats""#,
        r#""type":"get_last_assistant_text""#,
        r#""type":"abort_retry""#,
        r#""type":"set_auto_retry","enabled":true"#,
        r#""type":"set_auto_compaction","enabled":false"#,
        r#""type":"compact""#,
        r#""type":"clear_queue""#,
        r#""type":"set_steering_mode","mode":"all""#,
        r#""type":"set_follow_up_mode","mode":"all""#,
        r#""type":"new_session""#,
        r#""type":"set_session_name","name":"n""#,
        r#""type":"get_commands""#,
        r#""type":"usage""#,
        r#""type":"notice","message":"hi""#,
        r#""type":"budget","maxTokens":500"#,
    ];
    for fields in commands {
        let name = fields.split('"').nth(3).expect("the type");
        let answers = |v: &Value| v["type"] == "response" && v["command"] == name;
        rig.client.send(&format!(r#"{{"id":"42",{fields}}}"#)).await;
        let with = rig.client.read_until(answers).await.pop().expect("answer");
        assert_eq!(with["id"], "42", "{name}: {with}");
        rig.client.send(&format!("{{{fields}}}")).await;
        let without = rig.client.read_until(answers).await.pop().expect("answer");
        assert!(without.get("id").is_none(), "{name}: {without}");
    }
}

#[tokio::test]
async fn the_output_of_a_run_is_one_json_object_per_line() {
    let mut rig = hang_rig();
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"x"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;
    rig.client.send(r#"{"type":"abort"}"#).await;
    let lines = rig.client.until_settled().await;
    assert!(
        lines.iter().all(|v| v.is_object() && v["type"].is_string()),
        "{lines:#?}"
    );
}

/// One byte that is not UTF-8 is one bad line: the server answers it and goes on.
#[tokio::test]
async fn a_line_that_is_not_utf8_does_not_end_the_server() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    rig.client.send_bytes(b"\xff{\n").await;
    let failed = rig.client.next().await;
    assert_eq!(
        (&failed["command"], &failed["success"]),
        (&"parse".into(), &false.into()),
        "{failed}"
    );
    let state = rig.client.call(r#"{"id":"s","type":"get_state"}"#).await;
    assert_eq!(state["success"], true, "{state}");
}
