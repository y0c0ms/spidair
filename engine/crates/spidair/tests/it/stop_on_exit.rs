//! The top-level `spidair` process stops its subagent runs when it ends, whatever ends it: a stop signal (SIGTERM,
//! SIGHUP), the print wait limit (`SPIDAIR_PRINT_WAIT_MINUTES`), or a normal end (which must not wait at all).
//!
//! The top-level runs in print mode with a manager (the mock) that starts a background subagent. Print mode waits for
//! that job, so the process is alive while the child is. The child is a shell that traps TERM and HUP and never reads
//! its stdin (`childCommand` in the config): it ends only when its process group is killed, so when no one stops it
//! it outlives the top-level. Children are found by the test root dir in their environment (as the swarm tests do).
//! A stop signal ends the run `interrupted (engine exit)`, not `stopped`: its output says so, and a later start lists it as
//! interrupted (resumable by a reply). Linux only: that is where the check runs.

#![cfg(target_os = "linux")]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support;
use crate::support::IsolateState;
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_subagents::RunStatus;
use spidair_subagents::runner::runs_dir;
use spidair_subagents::tree::{Registry, Scope};
use support::Env;
use support::mock::{Reply, role, turns};

/// The child the runner starts: a shell that ignores TERM and HUP and never reads stdin, running a long sleep. The
/// runner's arguments follow the script (`$0`), so they are ignored.
const STUBBORN_CHILD: [&str; 4] = ["/bin/sh", "-c", r#"trap "" TERM HUP; sleep 1000"#, "stubborn"];

/// How long the top-level may take to exit once it is stopped (its children stop first, within a few seconds).
const EXIT_WITHIN: Duration = Duration::from_secs(20);
/// Exit code of a SIGTERM stop (128 + 15) and of a SIGHUP stop (128 + 1), as Pi's print mode exits.
const SIGTERM_CODE: i32 = 143;
const SIGHUP_CODE: i32 = 129;
/// Exit code of the print wait limit (as `timeout(1)`).
const TIMED_OUT_CODE: i32 = 124;
const MANAGER_PROMPT: &str = "You are the swarm manager. Start the background worker, then report.";

/// `manager-hang` starts a background subagent and ends its turn; `manager-done` answers at once and starts nothing.
fn route(body: &Value) -> Reply {
    match role(body).as_str() {
        "manager-hang" => match turns(body) {
            0 => Reply::ToolUse {
                name: "subagent".into(),
                input: json!({"async": true, "tasks": [{"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": "worker-hang never finishes"}]}),
            },
            _ => Reply::Text("MANAGER-WAITING: the worker runs in the background".into()),
        },
        "manager-done" => Reply::Text("DONE: nothing to do".into()),
        _ => Reply::Error {
            status: 400,
            body: "unrouted request".into(),
        },
    }
}

/// The test environment whose children are [`STUBBORN_CHILD`].
async fn hang_env() -> Env {
    Env::new(route, &json!({"childCommand": STUBBORN_CHILD})).await
}

/// Starts the top-level `spidair` (print mode, the subagent tool only) on `prompt`, with the print wait limit set to
/// `wait_minutes` when given.
fn spawn(env: &Env, prompt: &str, wait_minutes: Option<&str>) -> Child {
    let mut cmd = Command::new(
        &*std::env::var("NEXTEST_BIN_EXE_spidair").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair").to_owned()),
    );
    // The interactive profile: the subagent tool is not in the headless tool set.
    cmd.env("SPIDAIR_PROFILE", "interactive");
    cmd.args([
        "-p",
        "--tools",
        "subagent",
        "--no-session",
        "--no-context-files",
        "--no-skills",
        "--system-prompt",
        MANAGER_PROMPT,
        prompt,
    ])
    .current_dir(&env.repo)
    .env("HOME", &env.home)
    .isolate_state(&env.home)
    .env("SPIDAIR_AGENT_DIR", &env.agent_dir)
    .env("SPIDAIR_CONFIG", &env.config)
    .env_remove("ANTHROPIC_API_KEY")
    .env_remove("ANTHROPIC_OAUTH_TOKEN")
    .env_remove("SPIDAIR_PRINT_WAIT_MINUTES")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    if let Some(minutes) = wait_minutes {
        cmd.env("SPIDAIR_PRINT_WAIT_MINUTES", minutes);
    }
    cmd.spawn().unwrap()
}

/// Waits until a process other than `top` carries the test's root dir in its environment; returns those pids.
fn wait_for_children(env: &Env, top: u32) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let children: Vec<u32> = env.leftover_processes().into_iter().filter(|p| *p != top).collect();
        if !children.is_empty() {
            return children;
        }
        assert!(Instant::now() < deadline, "no child process started");
    }
}

/// Waits for `child` to exit (at most `limit`); kills it and fails when it does not.
fn wait_exit(child: &mut Child, limit: Duration) -> ExitStatus {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("spidair did not exit within {limit:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Sends `signal` (a name for `kill`, e.g. `TERM`) to `pid`.
fn send(pid: u32, signal: &str) {
    let status = Command::new("kill")
        .args([&format!("-{signal}"), &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -{signal} {pid} failed");
}

fn stderr_of(child: &mut Child) -> String {
    let mut text = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut text);
    }
    text
}

/// A stop signal ends the top-level with its conventional code, and the child it started is gone by then.
async fn stop_signal_stops_children(signal: &str, code: i32) {
    let env = hang_env().await;
    let mut top = spawn(&env, "manager-hang run the worker", Some("0"));
    let pid = top.id();
    let children = wait_for_children(&env, pid);
    send(pid, signal);
    let status = wait_exit(&mut top, EXIT_WITHIN);
    assert_eq!(status.code(), Some(code), "exit of the top-level after SIG{signal}");
    let left = env.leftover_processes();
    assert!(
        left.is_empty(),
        "children {children:?} still alive after SIG{signal}: {left:?}"
    );
    assert_left_interrupted(&env, signal);
}

/// The run the exit left under the agent dir ends `interrupted (engine exit)`, and a later start lists it as interrupted.
fn assert_left_interrupted(env: &Env, signal: &str) {
    let runs = runs_dir(&env.agent_dir);
    let ids: Vec<String> = std::fs::read_dir(&runs)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(ids.len(), 1, "one run after SIG{signal}: {ids:?}");
    let output = std::fs::read_to_string(runs.join(&ids[0]).join("output.md")).unwrap();
    assert!(
        output.contains("## interrupted ")
            && output.contains("interrupted (engine exit)")
            && !output.contains("## stopped "),
        "output after SIG{signal}: {output}"
    );
    let later = Registry::new(runs);
    later.adopt_orphans(Scope {
        session: None,
        top_level: true,
        cwd: &env.repo,
    });
    let node = later.get(&ids[0]).unwrap();
    assert_eq!(node.status, RunStatus::Interrupted, "after SIG{signal}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_stops_the_children_of_the_top_level() {
    stop_signal_stops_children("TERM", SIGTERM_CODE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sighup_stops_the_children_of_the_top_level() {
    stop_signal_stops_children("HUP", SIGHUP_CODE).await;
}

/// How long each of the two slow workers takes, and the print wait limit (in minutes: 6 s) that one of them fits in and
/// both together do not.
const SLOW_WORKER: Duration = Duration::from_secs(4);
const ONE_WORKER_LIMIT: &str = "0.1";

/// `manager-two` starts a slow worker, and when its report arrives a second one; each worker takes [`SLOW_WORKER`].
fn route_two_workers(body: &Value) -> Reply {
    let worker = |task: &str| Reply::ToolUse {
        name: "subagent".into(),
        input: json!({"agent": "spidair-worker", "model": "anthropic/claude-sonnet-4-5", "thinking": "off", "task": task}),
    };
    match role(body).as_str() {
        "manager-two" => {
            let seen = body.to_string();
            let started = support::mock::tool_results(body).len();
            if started == 0 {
                worker("worker-a report")
            } else if started == 1 && seen.contains("ALPHA-REPORT") {
                worker("worker-b report")
            } else {
                Reply::Text("MANAGER-TWO: waiting or done".into())
            }
        }
        name @ ("worker-a" | "worker-b") => {
            thread::sleep(SLOW_WORKER);
            let report = if name == "worker-a" {
                "ALPHA-REPORT"
            } else {
                "BETA-REPORT"
            };
            Reply::Text(report.into())
        }
        _ => Reply::Error {
            status: 400,
            body: "unrouted request".into(),
        },
    }
}

/// A `subagent` call returns at once, so print mode's job wait is where it waits for the runs: the limit starts again at
/// each sign of a subagent's job, and runs that work one after the other are not cut off by their total time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subagent_job_starts_the_print_wait_limit_again() {
    let env = Env::new(route_two_workers, &json!({})).await;
    let started = Instant::now();
    let mut top = spawn(&env, "manager-two run both workers", Some(ONE_WORKER_LIMIT));
    let status = wait_exit(&mut top, Duration::from_secs(60));
    let stderr = stderr_of(&mut top);
    assert_eq!(status.code(), Some(0), "stderr: {stderr}");
    assert!(started.elapsed() > SLOW_WORKER * 2, "{:?}", started.elapsed());
    let asked: Vec<String> = env.mock.requests().iter().map(Value::to_string).collect();
    assert!(
        asked.iter().any(|b| b.contains("BETA-REPORT")),
        "the second worker's report never reached the manager: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn print_wait_limit_ends_the_wait_and_stops_the_children() {
    let env = hang_env().await;
    // Three seconds, as a decimal number of minutes.
    let mut top = spawn(&env, "manager-hang run the worker", Some("0.05"));
    let pid = top.id();
    let started = Instant::now();
    let children = wait_for_children(&env, pid);
    let status = wait_exit(&mut top, Duration::from_mins(1));
    let elapsed = started.elapsed();
    assert_eq!(status.code(), Some(TIMED_OUT_CODE));
    assert!(
        elapsed >= Duration::from_secs(3),
        "exited before the limit: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3 + 30),
        "waited far past the limit: {elapsed:?}"
    );
    let stderr = stderr_of(&mut top);
    assert!(
        stderr.contains("still open after 0.05 min; cancelled them"),
        "stderr: {stderr}"
    );
    let left = env.leftover_processes();
    assert!(
        left.is_empty(),
        "children {children:?} still alive after the limit: {left:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_run_does_not_wait() {
    let env = Env::new(route, &json!({})).await;
    let mut top = spawn(&env, "manager-done answer now", None);
    let started = Instant::now();
    let status = wait_exit(&mut top, EXIT_WITHIN);
    assert_eq!(status.code(), Some(0), "stderr: {}", stderr_of(&mut top));
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "print mode waited: {:?}",
        started.elapsed()
    );
    assert_eq!(env.leftover_processes(), Vec::<u32>::new());
}
