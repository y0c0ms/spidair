//! A child whose token or turn budget runs out in the middle of its run: the parent gets a result that says which budget
//! ended the run, and the child can be resumed by a reply. The child is the engine's `spidair --mode rpc`, the provider
//! the Anthropic mock (see `rpc_subagent_e2e`). Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use serde_json::json;
use spidair_budget::Limits;
use spidair_subagents::model::RunStatus;
use spidair_subagents::runner::LaunchRequest;
use spidair_testkit::mock_anthropic::Reply;

use crate::rpc_subagent_e2e::{Env, TIMEOUT, user_texts};

/// A model turn that calls the `read` tool, so the run needs a second model turn after it.
fn read_then(then_text: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_budget_1".into(),
        name: "read".into(),
        input: json!({"path": "notes.txt"}),
        then_text: then_text.into(),
    }
}

fn launch_with_parent_limit(
    env: &Env,
    runner: &std::sync::Arc<spidair_subagents::runner::Runner>,
    limit: Limits,
) -> String {
    let req = LaunchRequest {
        agent: None,
        task: "hi".into(),
        cwd: env.cwd.clone(),
        worktree: false,
        model: None,
        thinking: None,
        budget: None,
    };
    runner.launch_with(req, limit).unwrap()
}

#[tokio::test]
async fn a_token_budget_spent_mid_run_ends_the_run_with_the_budget_named_and_a_reply_resumes_it() {
    // The model's answer after the tool call is the resumed answer: the budget stops the turn before it is asked for.
    let env = Env::new(vec![read_then("resumed answer")]).await;
    std::fs::write(env.cwd.join("notes.txt"), "notes").unwrap();
    let runner = env.runner(0);
    let limit = Limits {
        max_tokens: Some(1),
        ..Limits::NONE
    };
    let id = launch_with_parent_limit(&env, &runner, limit);
    let segment = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
    assert_eq!(segment.status, RunStatus::Failed, "{segment:?}");
    assert!(
        segment.text.contains("tokens"),
        "the budget is named: {:?}",
        segment.text
    );
    assert_eq!(env.mock.requests().len(), 1, "the refused turn is never sent");

    // A reply is refused while the allocation is spent: the run needs a top-up first (action=budget). Once it is raised,
    // the reply starts a new prompt and the child answers.
    let refused = runner.reply(&id, "go on").await.unwrap_err().to_string();
    assert!(refused.contains("top it up"), "{refused}");
    let topped_up = Limits {
        max_tokens: Some(1_000_000),
        ..Limits::NONE
    };
    runner.set_allocation(&id, topped_up).await.unwrap();
    runner.reply(&id, "go on").await.unwrap();
    let again = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
    assert_eq!(again.status, RunStatus::Done, "{again:?}");
    assert!(again.text.contains("resumed answer"), "{again:?}");
    let asked: Vec<String> = env.mock.requests().iter().flat_map(user_texts).collect();
    assert!(
        asked.iter().any(|t| t == "go on"),
        "the reply reached the model: {asked:?}"
    );
}
