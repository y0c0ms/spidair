//! A thinking-level change in the middle of a session on an `OpenAI` Responses model that takes configuration updates: the
//! real binary, two print runs on one session, against a scripted Responses server. The change needs no question (operator
//! rule 3, y0c0ms/spidair-private#53), so print mode takes it, and nothing the first request sent changes.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::support::resume::Env;

/// One answered response, as the API streams it.
fn answer() -> String {
    let events = [
        json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "message", "id": "msg_1"}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "delta": "ok"}),
        json!({"type": "response.output_item.done", "output_index": 0,
            "item": {"type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": "ok"}]}}),
        json!({"type": "response.completed", "response": {"id": "resp_1", "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 1, "total_tokens": 11}}}),
    ];
    let lines: Vec<String> = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    lines.concat()
}

/// One print run on `session` at `level`; its success and its error text.
async fn run(env: &Env, session: &Path, level: &str, prompt: &str) -> (bool, String) {
    let out = env
        .command(session)
        .args(["--model", "updates/gpt-6-mock", "--thinking", level, "-p", prompt])
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[tokio::test]
async fn a_level_change_on_a_responses_model_is_an_update_item_and_moves_nothing_before_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(answer(), "text/event-stream"))
        .mount(&server)
        .await;
    let env = Env::new(Vec::new()).await;
    let file = env.path("agent/models.json");
    let mut models: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    models["providers"]["updates"] = json!({
        "baseUrl": format!("{}/v1", server.uri()),
        "api": "openai-responses",
        "apiKey": "not-a-secret",
        "models": [{"id": "gpt-6-mock", "reasoning": true, "compat": {"supportsMidConvoEffort": true}}]
    });
    std::fs::write(&file, models.to_string()).unwrap();
    let session = env.path("session.jsonl");

    let (ok, err) = run(&env, &session, "high", "first").await;
    assert!(ok, "{err}");
    let (ok, err) = run(&env, &session, "low", "second").await;
    assert!(ok, "the change is taken in print mode: {err}");

    let bodies: Vec<Value> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.body_json().unwrap())
        .collect();
    assert_eq!(bodies.len(), 2);
    let update = |effort: &str| json!({"type": "configuration_update", "reasoning": {"effort": effort}});
    let input = |i: usize| bodies[i]["input"].as_array().unwrap().clone();
    let (first, second) = (input(0), input(1));
    assert_eq!(first.last(), Some(&update("high")));
    assert_eq!(second.last(), Some(&update("low")));
    assert_eq!(
        second[..first.len()],
        first[..],
        "the first request is a prefix of the second"
    );
    for key in ["reasoning", "tools", "model"] {
        assert_eq!(bodies[0][key], bodies[1][key], "{key} does not change with the level");
    }
}
