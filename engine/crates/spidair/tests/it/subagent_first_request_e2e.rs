//! A child whose model refuses or errors on its first request: the parent gets a run that says so. The child is the
//! engine's `spidair --mode rpc`, the provider is the Anthropic mock (see `rpc_subagent_e2e`). Unix only.

#![cfg(unix)]

use serde_json::json;
use spidair_subagents::model::RunStatus;
use spidair_testkit::mock_anthropic::Reply;

use crate::rpc_subagent_e2e::Env;

#[tokio::test]
async fn a_first_request_the_api_refuses_ends_the_run_failed_with_the_error() {
    let body =
        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "request refused by policy"}});
    let env = Env::new(vec![Reply::Error {
        status: 400,
        body: body.to_string(),
    }])
    .await;
    let runner = env.runner(0);
    let (_id, segment) = env.run_hi(&runner).await;

    assert_eq!(segment.status, RunStatus::Failed, "segment: {segment:?}");
    assert!(
        segment.text.contains("request refused by policy"),
        "report: {:?}",
        segment.text
    );
}
