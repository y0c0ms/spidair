#![cfg(unix)]

use serde_json::json;
use spidair_subagents::model::RunStatus;
use spidair_testkit::mock_anthropic::Reply;

use crate::rpc_subagent_e2e::Env;

/// A first request the API refuses with a 400 (`invalid_request_error`, a content refusal) has no earlier turn to repair and no
/// summary to make: the self-heal ladder (`docs/engine/design/critical-suite.md`, section 10) has nothing to change, and the run
/// ends failed, with the provider's reason and the options.
#[tokio::test]
async fn a_first_request_the_api_refuses_with_nothing_to_repair_ends_the_run_failed_with_the_options() {
    let body =
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "request refused by policy"}});
    let refused = Reply::Error {
        status: 400,
        body: body.to_string(),
    };
    let env = Env::new(vec![refused]).await;
    let runner = env.runner(0);
    let (_id, segment) = env.run_hi(&runner).await;

    assert_eq!(segment.status, RunStatus::Failed, "segment: {segment:?}");
    assert!(
        segment.text.contains("request refused by policy"),
        "report: {:?}",
        segment.text
    );
    assert!(segment.text.contains("/compact"), "the options: {:?}", segment.text);
}
