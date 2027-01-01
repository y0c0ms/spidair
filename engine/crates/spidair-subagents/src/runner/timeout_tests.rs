//! The run timeout counts the time the child works, not the time it waits for an answer.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{LaunchRequest, Runner};
use crate::child::tests::fake_program;
use crate::model::{AgentDef, RunStatus};
use crate::settings::Settings;

const LONG: Duration = Duration::from_secs(20);

fn runner(dir: &Path, timeout: Duration) -> Arc<Runner> {
    let worker = AgentDef {
        name: "worker".into(),
        ..AgentDef::default()
    };
    let settings = Settings {
        child_command: fake_program("rpc"),
        ..Settings::default()
    };
    Runner::with_timeout(
        settings,
        vec![worker],
        dir.join("runs"),
        dir.to_path_buf(),
        0,
        Some(timeout),
        None,
        None,
    )
}

/// A run that asks a question and waits longer than its whole timeout for the answer is still waiting; once answered it
/// finishes, though the time spent waiting was already longer than the limit.
#[tokio::test]
async fn waiting_for_an_answer_does_not_count_toward_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let r = runner(dir.path(), Duration::from_millis(400));
    let id = r
        .launch(LaunchRequest {
            agent: None,
            task: "ask".into(),
            cwd: dir.path().to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        })
        .unwrap();
    let seg = tokio::time::timeout(LONG, r.wait(&id)).await.unwrap().unwrap();
    assert_eq!(seg.status, RunStatus::Waiting, "{}", seg.text);
    // Longer than the timeout: while the run waits for its answer, the clock does not run.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        r.registry().get(&id).unwrap().status,
        RunStatus::Waiting,
        "a waiting run is not timed out"
    );
    r.reply(&id, "ok").await.unwrap();
    let seg = tokio::time::timeout(LONG, r.wait(&id)).await.unwrap().unwrap();
    assert_eq!(seg.status, RunStatus::Done, "{}", seg.text);
    assert!(seg.text.contains("done: ok"), "{}", seg.text);
}

/// The timeout spends only time that was not paused, and the minutes message is whole minutes (121 s is 2).
#[test]
fn running_timeout_counts_active_time_and_whole_minutes() {
    let now = tokio::time::Instant::now();
    let mut t = super::RunningTimeout::new(Some(Duration::from_secs(10)));
    t.since = now - Duration::from_secs(5);
    let before = tokio::time::Instant::now();
    let deadline = t.next_deadline(false).expect("a deadline while running");
    let left = deadline.saturating_duration_since(before);
    assert!(left < Duration::from_secs(7), "five active seconds used: {left:?}");
    assert!(left > Duration::from_secs(3), "{left:?}");
    let mut paused = super::RunningTimeout::new(Some(Duration::from_secs(10)));
    paused.paused = true;
    paused.since = now - Duration::from_secs(5);
    assert!(paused.next_deadline(true).is_none(), "no deadline while paused");
    let unpaused = paused.next_deadline(false).expect("deadline when running again");
    assert!(
        unpaused.saturating_duration_since(tokio::time::Instant::now()) > Duration::from_secs(9),
        "paused seconds are not spent"
    );
    let minutes = super::RunningTimeout::new(Some(Duration::from_secs(121))).minutes();
    assert_eq!(minutes, 2);
}
