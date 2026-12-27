//! A run whose child ended its reply while its background job runs takes a reply, a steer and an interrupt. The fake
//! child answers them as an idle engine does: a `steer` only queues, an `abort` does nothing, a prompt starts a run.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{LaunchRequest, Runner};
use crate::child::tests::{LATE_STEER, LEAVE_A_JOB, WAIT_FOR_JOB, fake_program};
use crate::model::{AgentDef, RunStatus, Segment};
use crate::settings::Settings;

const LONG: Duration = Duration::from_secs(20);

/// A runner and a run of it on the prompt `task`, once its activity is `activity`.
async fn run_at(dir: &Path, task: &str, activity: &str) -> (Arc<Runner>, String) {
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
            task: task.into(),
            cwd: dir.to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        })
        .expect("launch");
    let mut changes = runner.registry().subscribe();
    let there = changes.wait_for(|_| runner.registry().get(&id).is_some_and(|node| node.activity == activity));
    tokio::time::timeout(LONG, there)
        .await
        .expect("the child gets there")
        .expect("open");
    (runner, id)
}

/// A runner and a run of it whose child waits for its job.
async fn held_run(dir: &Path) -> (Arc<Runner>, String) {
    run_at(dir, WAIT_FOR_JOB, "waiting for background job job-1").await
}

const HELD_REPLY: &str = "\n\nIts last reply was:\nI will report when it ends.";

/// The report of a child that waits for its job is in no segment yet: a stop and an engine exit threw it away.
#[tokio::test]
async fn an_end_of_a_run_that_waits_for_its_job_keeps_its_report() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = held_run(dir.path()).await;
    assert_eq!(runner.held_reply(&id).as_deref(), Some("I will report when it ends."));
    runner.stop(&id).await.expect("stop");
    let end = end_of(&runner, &id).await;
    assert_eq!(end.status, RunStatus::Stopped);
    assert!(end.text.ends_with(HELD_REPLY), "{}", end.text);
    assert_eq!(runner.held_reply(&id), None);

    let (runner, id) = held_run(dir.path()).await;
    runner.stop_all().await;
    let end = end_of(&runner, &id).await;
    assert!(end.text.ends_with(HELD_REPLY), "{}", end.text);
}

#[tokio::test]
async fn a_child_that_dies_while_it_waits_for_its_job_keeps_its_report() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = run_at(
        dir.path(),
        "die while waiting for a job",
        "waiting for background job job-1",
    )
    .await;
    let end = end_of(&runner, &id).await;
    assert_eq!(end.status, RunStatus::Failed);
    assert!(
        end.text.starts_with("child exited with code 3") && end.text.ends_with("The report before the crash."),
        "{}",
        end.text
    );
}

/// The operator answers a run at the moment it ends: the answer was written to a child that was stopped before it read it.
#[tokio::test]
async fn a_reply_that_comes_as_the_run_ends_is_worked_on() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = run_at(dir.path(), LATE_STEER, "thinking").await;
    assert!(
        !runner.reply_or_steer(&id, "left").await.expect("a reply"),
        "the run still worked"
    );
    let end = end_of(&runner, &id).await;
    assert_eq!((end.status, end.text.as_str()), (RunStatus::Done, "steered: left"));
}

/// A steer and an interrupt of one response: the wait ended with the last reply, no abort was sent, and the child worked
/// on the steer after it was stopped.
#[tokio::test]
async fn an_interrupt_right_after_a_steer_aborts_what_the_steer_starts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = held_run(dir.path()).await;
    runner.steer(&id, "slow to start").await.expect("steer");
    runner.interrupt(&id).await.expect("interrupt");
    let end = end_of(&runner, &id).await;
    assert_eq!((end.status, end.text.as_str()), (RunStatus::Interrupted, "interrupted"));
    runner.stop_all().await;
}

#[tokio::test]
async fn an_interrupted_run_does_not_go_on_when_its_job_ends() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = run_at(dir.path(), LEAVE_A_JOB, "working beside a job").await;
    runner.interrupt(&id).await.expect("interrupt");
    assert_eq!(end_of(&runner, &id).await.status, RunStatus::Interrupted);
    let mut changes = runner.registry().subscribe();
    let over = changes.wait_for(|_| {
        runner
            .registry()
            .get(&id)
            .is_some_and(|node| node.activity == "aborted again" || node.status == RunStatus::Done)
    });
    tokio::time::timeout(LONG, over)
        .await
        .expect("the child's own run is over")
        .expect("open");
    let node = runner.registry().get(&id).expect("the run");
    assert_eq!(node.status, RunStatus::Interrupted);
    let output = std::fs::read_to_string(&node.output).expect("output");
    assert!(!output.contains("worked on by itself"), "{output}");
    // And it takes a reply as before.
    runner.reply(&id, "go on").await.expect("reply");
    let end = end_of(&runner, &id).await;
    assert_eq!(end.status, RunStatus::Done, "{}", end.text);
    assert!(end.text.starts_with("done: go on"), "{}", end.text);
}

/// A paused child that settles by itself ends nothing: the segment there is was waited for.
#[tokio::test]
async fn a_paused_run_keeps_its_end_when_its_child_settles_again() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = run_at(dir.path(), "ask and settle again", "read it all").await;
    let node = runner.registry().get(&id).expect("the run");
    assert_eq!(node.status, RunStatus::Waiting);
    let output = std::fs::read_to_string(&node.output).expect("output");
    assert_eq!(output.matches("## waiting").count(), 1, "{output}");
    runner.stop_all().await;
}

/// A child that asked and whose job then ended works on by itself: a plain prompt was refused, and the refusal ended the
/// run as failed, the answer lost.
#[tokio::test]
async fn a_reply_reaches_a_child_that_works_on_by_itself() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (runner, id) = run_at(
        dir.path(),
        "ask beside a job",
        "contact_supervisor {\"message\":\"which one?\",\"reason\":\"need_decision\"}",
    )
    .await;
    assert_eq!(end_of(&runner, &id).await.status, RunStatus::Waiting);
    runner.reply(&id, "left").await.expect("reply");
    let end = end_of(&runner, &id).await;
    assert_eq!((end.status, end.text.as_str()), (RunStatus::Done, "answered: left"));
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
