//! A top-level `budget` with `tasks` or `chain` is refused, not dropped; each step names its own allocation.

use spidair_types::{ToolOutcome, blocks_text};

use super::tests::{catalogue, ctx, fixed, runner};
use super::*;

/// The call's finished output (an error, refused before any run starts).
async fn refused(args: Value) -> String {
    let dir = tempfile::tempdir().unwrap();
    let r = runner(dir.path(), 0);
    let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        tool.execute("c1".into(), args, ctx(dir.path())),
    )
    .await
    .expect("call answers")
    .expect("engine ok");
    let ToolOutcome::Done(out) = out else {
        panic!("expected a finished refusal, got {out:?}");
    };
    assert!(out.is_error, "{}", blocks_text(&out.content));
    assert!(r.registry().snapshot().is_empty(), "no run started");
    blocks_text(&out.content)
}

#[tokio::test]
async fn a_top_level_budget_with_tasks_or_chain_is_refused() {
    let tasks = json!({
        "tasks": [
            {"model": "a/m", "thinking": "off", "task": "a"},
            {"model": "a/m", "thinking": "off", "task": "b"}
        ],
        "budget": {"tokens": 50000}
    });
    assert_eq!(
        refused(tasks).await,
        "budget is per step with tasks or chain: give each step its own budget, not one at the top level"
    );
    let chain = json!({
        "chain": [
            {"model": "a/m", "thinking": "off", "task": "a"},
            {"model": "a/m", "thinking": "off", "task": "b {previous}"}
        ],
        "budget": {"tokens": 50000}
    });
    assert_eq!(
        refused(chain).await,
        "budget is per step with tasks or chain: give each step its own budget, not one at the top level"
    );
}

/// The schema lets a chain step name its own budget, as a task step can.
#[test]
fn a_chain_step_names_its_budget_like_a_task_step() {
    let params = SubagentTool::new(runner(std::path::Path::new("/tmp"), 0))
        .definition()
        .parameters;
    assert_eq!(
        params["properties"]["chain"]["items"]["properties"]["budget"],
        params["properties"]["tasks"]["items"]["properties"]["budget"]
    );
    assert!(params["properties"]["chain"]["items"]["properties"]["budget"].is_object());
}
