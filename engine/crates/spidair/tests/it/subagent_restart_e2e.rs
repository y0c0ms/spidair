//! The engine's parent process ends while its subagent run works: by a restart (the same pid execs the new engine) or by a
//! crash (kill -9). The run is then reported interrupted, "reply resumes it", and a reply resumes it from its session, or
//! the next engine revives it by itself.
//! The parent is this test binary re-run as a helper (`parent_process`): a restart keeps the pid and a crash ends the
//! process, neither of which the test process can do to itself. Unix only.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fmt::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use spidair_subagents::model::RunStatus;
use spidair_subagents::runner::{LaunchRequest, Runner};
use spidair_subagents::settings::Settings;
use spidair_subagents::tool::SubagentTool;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::ToolOutput;

use crate::rpc_subagent_e2e::{Env, TIMEOUT, WRAPPER};

/// Which part of the parent the helper process plays: `start`, `exec` (after the restart) or `crash`.
const ROLE: &str = "SPIDAIR_HUNT_PARENT_ROLE";
/// The restart variable a restart's engine is started with: the engine takes it at start and tells the subagents (see
/// `spidair_subagents::settings::mark_restarted`); this helper does the same when it is set.
const RESTARTED_ENV: &str = "SPIDAIR_RESTARTED";
/// The test's root dir (its `agent`, `cwd` and `runs` dirs).
const ROOT: &str = "SPIDAIR_HUNT_ROOT";
/// Set when the next engine revives the run by itself instead of with a reply.
const AUTO_ENV: &str = "SPIDAIR_HUNT_PARENT_AUTO";
/// The session the parent's runs belong to: only a session's own runs are revived by themselves.
const SESSION: &str = "hunt-session";
/// The helper's name, as libtest filters it.
const HELPER: &str = "subagent_restart_e2e::parent_process";
/// The run's id, written by the first helper for the test and the next engine.
const ID_FILE: &str = "run-id.txt";
/// Written by the test once the mock has the run's first request: the first helper restarts only after it.
const REQUESTED_FILE: &str = "first-request.txt";

/// A model reply that is still streaming when the parent ends.
fn long_reply() -> Reply {
    Reply::Slow {
        text: "a long answer that is still streaming when the parent process ends".into(),
        chunk_delay: Duration::from_millis(150),
    }
}

/// An engine at depth 0 over `root`'s runs dir, whose children run through the rpc wrapper (see `rpc_subagent_e2e`).
fn engine_at(root: &Path) -> Arc<Runner> {
    let bin = std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
    let child_command = ["/bin/sh", "-c", WRAPPER, root.to_str().unwrap(), bin.to_str().unwrap()]
        .map(str::to_owned)
        .to_vec();
    let settings = Settings {
        child_command,
        ..Settings::default()
    };
    let runner = Runner::new(settings, vec![], root.join("runs"), root.join("cwd"), 0, None);
    runner.set_session(Some(SESSION));
    runner
}

fn request(root: &Path) -> LaunchRequest {
    LaunchRequest {
        agent: None,
        task: "hi".into(),
        cwd: root.join("cwd"),
        worktree: false,
        model: None,
        thinking: None,
        budget: None,
    }
}

/// Waits (up to 10 s) until `done` holds.
async fn wait_until(done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never held");
}

/// Waits until the run's child process is recorded, then returns the run's id.
async fn launch_working(runner: &Arc<Runner>, root: &Path) -> String {
    let id = runner.launch(request(root)).unwrap();
    for _ in 0..500 {
        if runner.registry().get(&id).and_then(|n| n.pid).is_some() {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("run {id} never started its child");
}

/// The helper process: plays the parent of the test's run (see the module doc). Does nothing unless `ROLE` is set.
#[tokio::test(flavor = "multi_thread")]
async fn parent_process() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    if std::env::var_os(RESTARTED_ENV).is_some() {
        spidair_subagents::settings::mark_restarted();
    }
    let root = PathBuf::from(std::env::var_os(ROOT).unwrap());
    let runner = engine_at(&root);
    match role.as_str() {
        "start" => {
            let id = launch_working(&runner, &root).await;
            // The run's prompt is in its session file before the restart: a child restarted before its first message is
            // saved has nothing to resume.
            let session = runner.registry().session_path(&id);
            wait_until(|| session.exists()).await;
            // A restart before the child's first request leaves the mock's scripted slow reply for the resumed child.
            wait_until(|| root.join(REQUESTED_FILE).exists()).await;
            std::fs::write(root.join(ID_FILE), &id).unwrap();
            // The restart: the children go first (as the restart does), then the same process becomes the next engine.
            spidair_subagents::runner::hold_live_for_resume();
            spidair_subagents::runner::kill_children_for_restart();
            let err = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", HELPER, "--nocapture", "--test-threads=1"])
                .env(ROLE, "exec")
                .env(RESTARTED_ENV, "restart-test")
                .exec();
            panic!("exec failed: {err}");
        }
        "crash" => {
            let id = launch_working(&runner, &root).await;
            std::fs::write(root.join(ID_FILE), &id).unwrap();
            // Waits to be killed.
            std::future::pending::<()>().await;
        }
        "exec" => {
            let id = std::fs::read_to_string(root.join(ID_FILE)).unwrap();
            if std::env::var_os(AUTO_ENV).is_some() {
                resume_by_itself(&runner, &root).await;
            } else {
                report_and_resume(&runner, &root, &id).await;
            }
        }
        other => panic!("unknown role {other}"),
    }
}

/// Writes what the next engine sees of run `id` (`after.txt`), then resumes it with a reply (`resumed.txt`).
async fn report_and_resume(runner: &Arc<Runner>, root: &Path, id: &str) {
    let seen = match runner.registry().get(id) {
        Some(node) => format!("{:?}\n{}", node.status, node.activity),
        None => "absent".to_owned(),
    };
    std::fs::write(root.join("after.txt"), seen).unwrap();
    let resumed = match runner.reply(id, "continue").await {
        Ok(()) => {
            let segment = tokio::time::timeout(TIMEOUT, runner.wait(id)).await.unwrap().unwrap();
            format!("{:?}\n{}", segment.status, segment.text)
        }
        Err(e) => format!("error\n{e}"),
    };
    std::fs::write(root.join("resumed.txt"), resumed).unwrap();
}

/// Revives what the engine finds working and writes what came of it (`resumed.txt`).
async fn resume_by_itself(runner: &Arc<Runner>, root: &Path) {
    let mut report = String::new();
    for run in SubagentTool::new(Arc::clone(runner)).resume_interrupted().await {
        let end = match run.outcome {
            Ok(end) => tokio::time::timeout(TIMEOUT, end).await.unwrap().unwrap(),
            Err(why) => ToolOutput::error(why),
        };
        let _ = writeln!(
            report,
            "{} {}",
            run.id,
            end.content.iter().filter_map(|c| c.as_text()).collect::<String>()
        );
    }
    std::fs::write(root.join("resumed.txt"), report).unwrap();
}

/// A test root with the mock as its model provider.
async fn env_with_working_child() -> Env {
    Env::new(vec![long_reply(), Reply::Text("continued".into())]).await
}

/// Runs the helper through a restart of its engine, `auto` saying whether the next engine revives the run by itself.
/// Returns what that engine saw of the run (when it did not) and what came of resuming it.
async fn restart(auto: bool) -> (String, String) {
    let env = env_with_working_child().await;
    let root = env.root.path();
    let exe = std::env::current_exe().unwrap();
    let mut command = tokio::process::Command::new(exe);
    if auto {
        command.env(AUTO_ENV, "1");
    }
    let helper = command
        .args(["--exact", HELPER, "--nocapture", "--test-threads=1"])
        .env(ROLE, "start")
        .env(ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until(|| !env.mock.requests().is_empty()).await;
    std::fs::write(root.join(REQUESTED_FILE), "").unwrap();
    let out = helper.wait_with_output().await.unwrap();
    assert!(out.status.success(), "helper: {}", String::from_utf8_lossy(&out.stdout));

    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap_or_default();
    (read("after.txt"), read("resumed.txt"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_engine_reports_the_working_run_interrupted_and_a_reply_resumes_it() {
    let (after, resumed) = restart(false).await;
    println!("after the restart: {after}");
    assert!(after.starts_with("Interrupted"), "the run after the restart: {after}");
    assert!(after.contains("reply resumes it"), "the run says how to go on: {after}");
    assert!(
        resumed.starts_with("Done") && resumed.contains("continued"),
        "resumed: {resumed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_engine_revives_the_working_run_by_itself() {
    let (_, resumed) = restart(true).await;
    assert!(
        resumed.contains("done") && resumed.contains("continued"),
        "resumed: {resumed}"
    );
}

/// Kills the helper while its run works and returns the test's root and the run's id.
async fn killed_while_working() -> (Env, String) {
    let env = env_with_working_child().await;
    let root = env.root.path();
    let exe = std::env::current_exe().unwrap();
    let mut helper = tokio::process::Command::new(exe)
        .args(["--exact", HELPER, "--nocapture", "--test-threads=1"])
        .env(ROLE, "crash")
        .env(ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // Wait until the run's id is written and its session file has the prompt, then kill -9 the parent.
    let session = loop {
        let id = std::fs::read_to_string(root.join(ID_FILE)).unwrap_or_default();
        if !id.is_empty() && root.join("runs").join(&id).join("session.jsonl").exists() {
            break root.join("runs").join(&id).join("session.jsonl");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    println!(
        "session before the kill: {}",
        std::fs::read_to_string(&session).unwrap_or_default().lines().count()
    );
    // Killed only once the mock has the first request, as the restart test does.
    wait_until(|| !env.mock.requests().is_empty()).await;
    let pid = helper.id().unwrap();
    let killed = tokio::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .await
        .unwrap();
    assert!(killed.success());
    helper.wait().await.unwrap();

    let id = std::fs::read_to_string(root.join(ID_FILE)).unwrap();
    (env, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_engine_leaves_the_working_run_interrupted_and_a_reply_resumes_it() {
    let (env, id) = killed_while_working().await;
    let root = env.root.path();
    let next = engine_at(root);
    let node = next.registry().get(&id).unwrap();
    assert_eq!(node.status, RunStatus::Interrupted, "{node:?}");
    assert!(node.activity.contains("reply resumes it"), "{}", node.activity);
    report_and_resume(&next, root, &id).await;
    let resumed = std::fs::read_to_string(root.join("resumed.txt")).unwrap();
    assert!(
        resumed.starts_with("Done") && resumed.contains("continued"),
        "resumed: {resumed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_engine_s_working_run_is_revived_by_itself() {
    let (env, id) = killed_while_working().await;
    let root = env.root.path();
    let next = engine_at(root);
    resume_by_itself(&next, root).await;
    let resumed = std::fs::read_to_string(root.join("resumed.txt")).unwrap();
    assert!(
        resumed.starts_with(&id) && resumed.contains("done") && resumed.contains("continued"),
        "resumed: {resumed}"
    );
}
