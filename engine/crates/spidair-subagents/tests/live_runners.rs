//! What the engine does to the runs of all its runners when it exits or restarts. Both functions reach every runner of the
//! process, so these tests have a test binary of their own and run one at a time.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers fail the test loudly")]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use nix::sys::signal::kill;
use nix::unistd::Pid;
use spidair_subagents::model::RunStatus;
use spidair_subagents::runner::{LaunchRequest, Runner, kill_children_for_restart, stop_live};
use spidair_subagents::settings::{Settings, mark_restarted};

const LONG: Duration = Duration::from_secs(20);

/// Held by each test: the functions under test would end the other test's runs.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A runner with one run, whose child reads its commands and never answers. Returns the run's id and its child's pid.
async fn working_run(dir: &Path, name: &str) -> (Arc<Runner>, String, Pid) {
    let settings = Settings {
        child_command: vec!["sh".into(), "-c".into(), "while read -r line; do :; done".into()],
        ..Settings::default()
    };
    let runner = Runner::new(settings, vec![], dir.join(name), dir.to_path_buf(), 0, None);
    let id = runner
        .launch(LaunchRequest {
            agent: None,
            task: "work".into(),
            cwd: dir.to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        })
        .unwrap();
    let registry = Arc::clone(runner.registry());
    let mut changes = registry.subscribe();
    let running = changes.wait_for(|_| registry.get(&id).is_some_and(|n| n.status == RunStatus::Running));
    tokio::time::timeout(LONG, running).await.unwrap().unwrap();
    let pid = registry.get(&id).unwrap().pid.unwrap();
    (runner, id, Pid::from_raw(i32::try_from(pid).unwrap()))
}

/// Waits until the child `pid` is gone (signal 0 only asks whether it exists).
async fn until_gone(pid: Pid) {
    let gone = async {
        while kill(pid, None).is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let ended = tokio::time::timeout(LONG, gone).await;
    assert!(ended.is_ok(), "the child still runs");
}

#[tokio::test]
async fn an_exit_interrupts_the_runs_of_every_runner_and_ends_their_children() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let first = working_run(dir.path(), "first").await;
    let second = working_run(dir.path(), "second").await;
    tokio::time::timeout(LONG, stop_live()).await.unwrap();
    for (runner, id, pid) in [first, second] {
        assert_eq!(runner.registry().get(&id).unwrap().status, RunStatus::Interrupted);
        assert_eq!(
            runner.wait(&id).await.unwrap().text,
            "interrupted (engine exit): reply resumes it from its session"
        );
        until_gone(pid).await;
    }
}

/// The new engine reports the runs, so the old one writes nothing about them.
#[tokio::test]
async fn a_restart_kills_the_children_of_every_runner_and_leaves_their_records() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let first = working_run(dir.path(), "first").await;
    let second = working_run(dir.path(), "second").await;
    assert_eq!(kill_children_for_restart(), 2);
    for (runner, id, pid) in [first, second] {
        until_gone(pid).await;
        let node = runner.registry().get(&id).unwrap();
        assert_eq!(node.status, RunStatus::Running);
        assert!(!node.output.exists(), "no section is written for the killed run");
    }
    assert_eq!(kill_children_for_restart(), 0, "nothing is left to kill");
}

/// An `exec` keeps the pid, so the runs of the engine before look as if their owner lived: only a restarted engine may take
/// them over.
#[tokio::test]
async fn only_an_engine_marked_as_restarted_takes_over_the_runs_of_its_own_pid() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        let runs = dir.path().join("runs");
        let runner = Runner::new(Settings::default(), vec![], runs, dir.path().to_path_buf(), 0, None);
        runner.set_session(Some("session"));
        runner
    };
    let before = start();
    let run = before
        .registry()
        .add(None, "delegate", "work", 1, dir.path().to_path_buf(), None, None, false);
    let id = run.unwrap().id;
    assert!(start().registry().get(&id).is_none(), "its owner is alive");
    mark_restarted();
    let adopted = start().registry().get(&id).unwrap();
    assert_eq!(adopted.status, RunStatus::Interrupted);
    assert!(
        adopted.activity.contains("the engine restarted"),
        "{}",
        adopted.activity
    );
}
