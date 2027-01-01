//! What a chain owes its session, and how a chain that could not go on reports it.

use serde_json::{Value, json};
use spidair_budget::Limits;
use spidair_types::{ToolOutcome, blocks_text};

use super::tests::{LONG, call, catalogue, ctx, fixed, runner};
use super::*;

/// Whether the record of run `id` says its result reached the session.
fn delivered(dir: &std::path::Path, id: &str) -> bool {
    let record = std::fs::read_to_string(dir.join("runs").join(id).join("run.json")).unwrap();
    serde_json::from_str::<Value>(&record).unwrap()["delivered"]
        .as_bool()
        .unwrap()
}

fn chain(second: &Value) -> Value {
    let mut step = json!({"model": "a/m", "thinking": "off", "task": "second {previous}"});
    step.as_object_mut()
        .unwrap()
        .extend(second.as_object().unwrap().clone());
    json!({"chain": [{"model": "a/m", "thinking": "off", "task": "first"}, step]})
}

/// Every step of a background chain is owed until the job's result is in the conversation, not the first alone: a
/// start after this process ends delivers the later steps too.
#[tokio::test]
async fn a_background_chain_owes_every_step_until_its_result_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let r = runner(dir.path(), 0);
    let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
    let ToolOutcome::Pending(job) = call(&tool, chain(&json!({})), ctx(dir.path())).await else {
        panic!("expected Pending")
    };
    let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
    assert!(!out.is_error, "{}", blocks_text(&out.content));
    let ids: Vec<String> = out.details.unwrap()["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        assert!(!delivered(dir.path(), id), "{id} is owed");
    }
    r.registry().mark_delivered(&job.id);
    for id in &ids {
        assert!(delivered(dir.path(), id), "{id} arrived");
    }
}

/// A later step that cannot be launched makes the call an error, though the steps before it ended well.
#[tokio::test]
async fn a_chain_step_that_does_not_launch_makes_the_call_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let remaining: Remaining = Arc::new(|| Limits {
        max_tokens: Some(1000),
        ..Limits::NONE
    });
    let tool = SubagentTool::with_budget(runner(dir.path(), 0), remaining).with_model_reader(fixed(catalogue()));
    for (second, failed) in [(json!({"budget": {"tokens": 5000}}), true), (json!({}), false)] {
        let ToolOutcome::Pending(job) = call(&tool, chain(&second), ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        let text = blocks_text(&out.content);
        assert_eq!(out.is_error, failed, "{text}");
        assert_eq!(text.contains("Chain step 2 of 2 failed to launch"), failed, "{text}");
    }
}
