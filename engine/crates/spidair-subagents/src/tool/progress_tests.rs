//! The job of a background call says that its runs are at work, so a subagent that waits for it is not given up.

use serde_json::json;
use spidair_types::{JobProgress, ToolContext, ToolOutcome, ToolUpdates};

use super::tests::{LONG, call, catalogue, ctx, fixed, runner};
use super::*;
use crate::model::ChildEvent;

/// The job's line after run `id` is heard from.
async fn line_after_heard(tool: &SubagentTool, outcome: ToolOutcome) -> (String, String) {
    let ToolOutcome::Pending(mut job) = outcome else {
        panic!("expected a job");
    };
    let mut progress = job.progress.take().expect("the job reports its progress");
    let registry = tool.runner.registry();
    let id = registry.snapshot().first().expect("a run").id.clone();
    let mut changes = registry.subscribe();
    let works = changes.wait_for(|_| registry.get(&id).is_some_and(|node| node.activity == "thinking"));
    tokio::time::timeout(LONG, works)
        .await
        .expect("the child works")
        .expect("open");
    assert!(progress.try_recv().is_err(), "a child not heard from says nothing");
    registry.apply(&id, &ChildEvent::Heard).expect("apply");
    let line = tokio::time::timeout(LONG, progress.recv()).await.expect("a line");
    let Some(JobProgress::LastLine(line)) = line else {
        panic!("expected a line, got {line:?}");
    };
    job.cancel.cancel();
    (id, line)
}

#[tokio::test]
async fn an_async_calls_job_reports_that_its_run_is_at_work() {
    let dir = tempfile::tempdir().expect("temp dir");
    let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
    let slow = json!({"model": "a/m", "thinking": "off", "task": "slow", "async": true});
    let outcome = call(&tool, slow, ctx(dir.path())).await;
    let (id, line) = line_after_heard(&tool, outcome).await;
    assert_eq!(line, format!("{id}: thinking"));
    tool.runner.stop_all().await;
}

#[tokio::test]
async fn a_detached_calls_job_reports_that_its_run_is_at_work() {
    let dir = tempfile::tempdir().expect("temp dir");
    let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
    let (_steering, flag) = tokio::sync::watch::channel(true);
    let (updates, _partials) = ToolUpdates::channel();
    let detached = ToolContext {
        updates: updates.with_preempt(flag),
        ..ctx(dir.path())
    };
    let slow = json!({"model": "a/m", "thinking": "off", "task": "slow"});
    let outcome = call(&tool, slow, detached).await;
    let (id, line) = line_after_heard(&tool, outcome).await;
    assert_eq!(line, format!("{id}: thinking"));
    tool.runner.stop_all().await;
}
