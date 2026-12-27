//! A provider switch mid-session keeps the session: the real binary switches to a model of another provider over RPC,
//! the new provider receives the earlier exchange, the session records the switch, and a new process resuming the same
//! session continues on that provider with the whole history. Not a pty test: it runs on Linux and Windows.

use serde_json::Value;

use spidair_testkit::mock_anthropic::Reply;

use crate::support::resume::{Env, MODEL, RpcStep};

/// The second provider of the test and its one model.
const ALT_PROVIDER: &str = "anthropic-alt";
const ALT_MODEL: &str = "mock-alt-model";

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one provider-switch scenario, in order")]
async fn provider_switch_keeps_the_session_and_its_history() {
    let (env, alt) = Env::with_alt_provider(
        vec![Reply::Text("answer from the first provider".into())],
        vec![
            Reply::Text("answer from the second provider".into()),
            Reply::Text("answer after resume".into()),
        ],
        ALT_MODEL,
    )
    .await;
    let session = env.path("session.jsonl");
    env.rpc(
        &session,
        vec![
            RpcStep::Prompt("hello from the first provider".into()),
            RpcStep::SetModel {
                provider: ALT_PROVIDER.into(),
                model: ALT_MODEL.into(),
            },
            RpcStep::Prompt("follow up on the second provider".into()),
        ],
        |_| {},
    )
    .await;

    let first = env.mock.requests();
    assert_eq!(first.len(), 1, "the first provider serves only the first prompt");
    assert_eq!(first[0]["model"], MODEL, "the first request uses the default model");

    let second = alt.requests();
    assert_eq!(
        second.len(),
        1,
        "the second provider serves the prompt after the switch"
    );
    assert_eq!(second[0]["model"], ALT_MODEL, "the switched request uses the new model");
    let switched = second[0].to_string();
    assert!(
        switched.contains("hello from the first provider"),
        "the new provider receives the earlier prompt: {switched}"
    );
    assert!(
        switched.contains("answer from the first provider"),
        "the new provider receives the earlier answer: {switched}"
    );
    assert!(
        switched.contains("follow up on the second provider"),
        "the new provider receives the new prompt: {switched}"
    );

    let text = std::fs::read_to_string(&session).unwrap();
    let entries: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let change = entries
        .iter()
        .find(|entry| entry["type"] == "model_change" && entry["provider"] == ALT_PROVIDER)
        .expect("a model_change entry for the second provider");
    assert_eq!(change["modelId"], ALT_MODEL, "the entry names the new model: {change}");

    // A new process on the same session continues on the session's provider and keeps the whole conversation.
    env.print_run(&session, "after resume").await;
    let second = alt.requests();
    assert_eq!(
        second.len(),
        2,
        "the resumed process sends its prompt to the session's provider"
    );
    assert_eq!(
        second[1]["model"], ALT_MODEL,
        "the resumed request keeps the switched model"
    );
    let resumed = second[1].to_string();
    for kept in [
        "hello from the first provider",
        "answer from the first provider",
        "follow up on the second provider",
        "answer from the second provider",
        "after resume",
    ] {
        assert!(
            resumed.contains(kept),
            "the resumed request kept the conversation but lost {kept:?}: {resumed}"
        );
    }
    assert_eq!(
        env.mock.requests().len(),
        1,
        "the resumed process did not go back to the first provider"
    );
}
