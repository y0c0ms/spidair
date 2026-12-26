//! A run whose child ended its reply while its background job runs takes a reply, a steer and an interrupt. The fake
//! child answers them as an idle engine does: a `steer` only queues, an `abort` does nothing, a prompt starts a run.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{LaunchRequest, Runner};
use crate::child::tests::{WAIT_FOR_JOB, fake_program};
use crate::model::{AgentDef, RunStatus, Segment};
use crate::settings::Settings;

const LONG: Duration = Duration::from_secs(20);

/// A runner and a run of it whose child waits for its job.
async fn held_run(dir: &Path) -> (Arc<Runner>, String) {
    let worker = AgentDef {
        name: "worker".into(),
        ..AgentDef::default()
    };
    let settings = Settings {
        child_command: fake_program("rpc"),
        ..Settings::default()
    };
    let runner = Runner::new(settings, vec![worker], dir.join("runs"), dir.to_path_buf(), 0, None);
    let id = runner
        .launch(LaunchRequest {
            agent: None,
            task: WAIT_FOR_JOB.into(),
            cwd: dir.to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        })
        .expect("launch");
    let mut changes = runner.registry().subscribe();
    let waits = changes.wait_for(|_| {
        runner
            .registry()
            .get(&id)
            .is_some_and(|node| node.activity == "waiting for background job job-1")
    });
    tokio::time::timeout(LONG, waits)
        .await
        .expect("the child waits")
        .expect("open");
    (runner, id)
}

async fn end_of(runner: &Runner, id: &str) -> Segment {
    tokio::time::timeout(LONG, runner.wait(id))
        .await
        .expect("the segment ends")
        .expect("a segment")
}

#[tokio::test]
async fn a_reply_to_a_run_that_waits_for_its_job_reaches_it_at_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = held_run(dir.path()).await;
    runner.reply(&id, "use the cache").await.expect("reply");
    let end = end_of(&runner, &id).await;
    assert_eq!(end.status, RunStatus::Done);
    assert!(end.text.starts_with("steered: use the cache"), "{}", end.text);
}

#[tokio::test]
async fn an_interrupt_ends_the_segment_of_a_run_that_waits_for_its_job() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = held_run(dir.path()).await;
    runner.interrupt(&id).await.expect("interrupt");
    let end = end_of(&runner, &id).await;
    assert_eq!(end.status, RunStatus::Interrupted);
    assert!(
        end.text.starts_with("interrupted\nI will report when it ends."),
        "{}",
        end.text
    );
    // The child is alive and the interrupt is used up: the next reply's report is a report.
    runner.reply(&id, "go on").await.expect("reply");
    let mut segments = runner.registry().subscribe();
    let done = segments.wait_for(|_| {
        runner
            .registry()
            .get(&id)
            .is_some_and(|node| node.status == RunStatus::Done)
    });
    tokio::time::timeout(LONG, done).await.expect("done").expect("open");
    assert!(end_of(&runner, &id).await.text.starts_with("done: go on"));
    runner.stop_all().await;
}
