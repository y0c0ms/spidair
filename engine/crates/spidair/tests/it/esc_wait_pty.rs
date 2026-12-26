//! Issue y0c0ms/spidair-private#60 on the real binary: a subagent call, a tool wait and a tool call that the operator stops
//! or interrupts. The turn must not block on a subagent or a job: each call returns at once, and an Esc or a queued
//! operator message ends a wait at once while its job keeps running.
//!
//! The mock routes by role (the first word of each conversation's first user message). A child asked to hold never
//! answers, so its run stays open. Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::interactive_pty::{COLS, Dirs, MODEL, ROWS, Term, init_repo, spawn_term};
use crate::support::mock::{Mock, Reply, role, tool_results, turns, user_text};

/// The model a spawn names (`provider/id`); the models.json of the test marks it for subagents.
const CHILD_MODEL: &str = "anthropic/claude-sonnet-4-5";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The operator's prompt for the subagent test: it names the dormant `subagent` bundle (`spidair-lazy`'s trigger).
const SUBAGENT_PROMPT: &str = "manager delegate this to a subagent";
/// The manager's prompts for the other tests (their first word routes them to the manager).
const JOB_PROMPT: &str = "manager wait for the slow job";
const BASH_PROMPT: &str = "manager run the slow command";
const FIFO_PROMPT: &str = "manager read the stuck file";
/// What the operator types while a call waits.
const QUEUED: &str = "queued note for the manager";
/// The longest an Esc or a message may take to reach the model (the operator's bar: within a second).
const WITHIN: Duration = Duration::from_secs(1);
/// How long the test waits for a thing that should happen at once before it gives up.
const DELIVERY: Duration = Duration::from_secs(30);
/// How often the test looks at what the mock has seen.
const POLL: Duration = Duration::from_millis(10);

/// The script a test runs the manager on.
#[derive(Clone, Copy)]
enum Scenario {
    /// Three children that hold are spawned as one call; the call returns its job at once.
    Subagent,
    /// A background command runs; the manager waits for its job.
    JobWait,
    /// A foreground command that would run for a long time.
    BashForeground,
    /// A read of a named pipe nobody writes to: a tool that does not look at its cancel token.
    StuckRead,
}

/// The manager's tool call `name` with `input`.
fn tool(name: &str, input: &Value) -> Reply {
    Reply::ToolUse {
        name: name.into(),
        input: input.clone(),
    }
}

/// The subagent tool, called through `use_tool` (the parent runs in dispatcher mode).
fn dispatch(arguments: &Value) -> Reply {
    tool("use_tool", &json!({"name": "subagent", "arguments": arguments}))
}

/// The first `job-…` id in the tool results the manager has seen.
fn job_id(body: &Value) -> String {
    tool_results(body)
        .iter()
        .flat_map(|r| r.split_whitespace())
        .find_map(|word| {
            word.strip_prefix("job-")
                .map(|rest| format!("job-{}", rest.trim_end_matches([';', '.', ','])))
        })
        .unwrap_or_default()
}

/// The manager's script for `scenario`: its first call, then (once the call has returned) its answer.
fn manager(body: &Value, scenario: Scenario, fifo: &Path) -> Reply {
    if user_text(body).contains(QUEUED) {
        return Reply::Text("GOT-QUEUED: the note arrived".to_owned());
    }
    match (scenario, turns(body)) {
        (Scenario::Subagent, 0) => dispatch(&json!({
            "tasks": [
                {"model": CHILD_MODEL, "thinking": "off", "task": "child hold a"},
                {"model": CHILD_MODEL, "thinking": "off", "task": "child hold b"},
                {"model": CHILD_MODEL, "thinking": "off", "task": "child hold c"}
            ]
        })),
        (Scenario::JobWait, 0) => tool("bash", &json!({"command": "sleep 60", "background": true})),
        (Scenario::JobWait, 1) => tool(
            "use_tool",
            &json!({"name": "job", "arguments": {"action": "wait", "id": job_id(body), "timeout": 60}}),
        ),
        (Scenario::BashForeground, 0) => tool("bash", &json!({"command": "sleep 60"})),
        (Scenario::StuckRead, 0) => tool("read", &json!({"path": fifo.display().to_string()})),
        _ => Reply::Text("MANAGER-DONE".to_owned()),
    }
}

/// The child routes: a child asked to hold never answers; any other child answers at once.
fn child(body: &Value) -> Reply {
    if user_text(body).contains("child hold") {
        Reply::Hold
    } else {
        Reply::Text("child idle".to_owned())
    }
}

/// A started `spidair` in a pty over its own home, agent dir and repository, answered by the role mock.
struct Setup {
    _root: tempfile::TempDir,
    cwd: PathBuf,
    agent: PathBuf,
    home: PathBuf,
    mock: Mock,
    _runtime: tokio::runtime::Runtime,
}

impl Setup {
    fn new(scenario: Scenario) -> Self {
        let root = tempfile::Builder::new().prefix("esc-wait-pty").tempdir().unwrap();
        let (home, agent, cwd) = (
            root.path().join("home"),
            root.path().join("agent"),
            root.path().join("cwd"),
        );
        for dir in [&home, &agent, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let cwd = cwd.canonicalize().unwrap();
        // A named pipe nobody writes to: the stuck read blocks on it.
        let fifo = cwd.join("stuck.fifo");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let script = fifo;
        let mock = runtime.block_on(Mock::start(move |body| match role(body).as_str() {
            "manager" => manager(body, scenario, &script),
            "child" => child(body),
            other => Reply::Error {
                status: 400,
                body: format!("unrouted request for role {other:?}"),
            },
        }));
        let models = json!({"providers": {"anthropic": {
            "baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {MODEL: {"subagent": true}}}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings =
            json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "workspaceBrief": {"enabled": false}});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        init_repo(&cwd);
        Self {
            _root: root,
            cwd,
            agent,
            home,
            mock,
            _runtime: runtime,
        }
    }

    fn spawn(&self) -> Term {
        let dirs = Dirs {
            home: &self.home,
            agent: &self.agent,
            cwd: &self.cwd,
        };
        spawn_term(&dirs, &[], &[], COLS, ROWS)
    }
}

/// Waits until the mock has seen a request `wanted` selects, and returns how long that took from `start`. A panic shows
/// the screen when it does not happen within [`DELIVERY`].
fn seen_after(setup: &Setup, term: &Term, start: Instant, what: &str, wanted: impl Fn(&Value) -> bool) -> Duration {
    loop {
        if setup.mock.requests().iter().any(&wanted) {
            return start.elapsed();
        }
        assert!(
            start.elapsed() < DELIVERY,
            "{what} did not reach the model within {DELIVERY:?}.\nscreen:\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
}

/// Waits until the screen shows `text`, and returns how long that took from `start`. An aborted turn does not send its tool
/// result to the model, so the operator's view is what shows the result of an Esc.
fn screen_after(term: &Term, start: Instant, what: &str, text: &str) -> Duration {
    loop {
        if term.screen().contains(text) {
            return start.elapsed();
        }
        assert!(
            start.elapsed() < DELIVERY,
            "{what} is not on the screen within {DELIVERY:?}:\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
}

/// Whether a manager request carries a tool result with `text`.
fn tool_result_seen(text: &'static str) -> impl Fn(&Value) -> bool {
    move |b| role(b) == "manager" && tool_results(b).iter().any(|r| r.contains(text))
}

/// Waits until the screen shows a run in progress (its footer offers the Esc that stops it), so an Esc finds a run to stop.
fn wait_working(term: &Term) {
    let deadline = Instant::now() + DELIVERY;
    while !term.screen().contains("to interrupt") {
        assert!(
            Instant::now() < deadline,
            "the agent never started working:\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
}

/// The operator's Esc that stops the run: the first press arms it, the second within the stop window stops it.
fn esc_esc(term: &mut Term) {
    term.send(b"\x1b");
    thread::sleep(Duration::from_millis(150));
    term.send(b"\x1b");
}

/// The subagent call returns its job while its children are still working: the receipt reaches the model as soon as the
/// children are asked, so the turn did not wait for them.
#[test]
fn a_subagent_call_returns_at_once_while_its_children_work() {
    let setup = Setup::new(Scenario::Subagent);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    let asked = Instant::now();
    term.type_line(SUBAGENT_PROMPT);
    let child_at = seen_after(&setup, &term, asked, "the children", |b| {
        user_text(b).contains("child hold a")
    });
    let receipt_at = seen_after(&setup, &term, asked, "the call's receipt", tool_result_seen("Started"));
    assert!(
        receipt_at < child_at + WITHIN,
        "the call returned {receipt_at:?} after it started, {child_at:?} before its children were asked"
    );
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// A queued operator message ends a `job wait` at once: the wait returns "Wait interrupted by the operator", its job keeps
/// running, and the message is delivered.
#[test]
fn a_queued_message_ends_a_job_wait_at_once_and_the_job_keeps_running() {
    let setup = Setup::new(Scenario::JobWait);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(JOB_PROMPT);
    seen_after(
        &setup,
        &term,
        Instant::now(),
        "the background job's receipt",
        tool_result_seen("Moved to background"),
    );
    wait_working(&term);
    thread::sleep(Duration::from_millis(300));
    let sent = Instant::now();
    term.type_line(QUEUED);
    let took = seen_after(
        &setup,
        &term,
        sent,
        "the interrupted wait",
        tool_result_seen("Wait interrupted by the operator"),
    );
    assert!(took < WITHIN, "the wait returned after {took:?}");
    seen_after(&setup, &term, sent, "the queued message", |b| {
        user_text(b).contains(QUEUED)
    });
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// Esc ends a `job wait` at once: the wait returns "Wait interrupted by the operator" and the job keeps running.
#[test]
fn esc_ends_a_job_wait_at_once_and_the_job_keeps_running() {
    let setup = Setup::new(Scenario::JobWait);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(JOB_PROMPT);
    seen_after(
        &setup,
        &term,
        Instant::now(),
        "the background job's receipt",
        tool_result_seen("Moved to background"),
    );
    wait_working(&term);
    thread::sleep(Duration::from_millis(300));
    let sent = Instant::now();
    esc_esc(&mut term);
    let took = screen_after(&term, sent, "the interrupted wait", "Wait interrupted by the operator");
    assert!(took < WITHIN, "the wait returned after {took:?}");
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// Esc moves a foreground command to the background at once: the call names it as interrupted by the operator, and the
/// command keeps running as a job.
#[test]
fn esc_moves_a_foreground_command_to_the_background_at_once() {
    let setup = Setup::new(Scenario::BashForeground);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(BASH_PROMPT);
    wait_working(&term);
    thread::sleep(Duration::from_millis(500));
    let sent = Instant::now();
    esc_esc(&mut term);
    let took = screen_after(&term, sent, "the interrupted command", "Interrupted by the operator");
    assert!(took < WITHIN, "the command returned after {took:?}");
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// Esc interrupts a tool call that ignores its cancel token: a read of a pipe nobody writes is cut loose within a second,
/// and the turn goes on with "Operation aborted".
#[test]
fn esc_interrupts_a_tool_call_that_ignores_its_cancel() {
    let setup = Setup::new(Scenario::StuckRead);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(FIFO_PROMPT);
    wait_working(&term);
    thread::sleep(Duration::from_millis(500));
    let sent = Instant::now();
    esc_esc(&mut term);
    let took = screen_after(&term, sent, "the aborted read", "Operation aborted");
    assert!(took < WITHIN, "the read was cut loose after {took:?}");
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// One Esc is enough to interrupt a waiting tool call: a `job wait` returns "Wait interrupted by the operator" within a
/// second, and its job keeps running. The second Esc (not sent here) is the one that stops the run.
#[test]
fn a_single_esc_interrupts_a_job_wait_and_the_job_keeps_running() {
    let setup = Setup::new(Scenario::JobWait);
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(JOB_PROMPT);
    seen_after(
        &setup,
        &term,
        Instant::now(),
        "the background job's receipt",
        tool_result_seen("Moved to background"),
    );
    wait_working(&term);
    thread::sleep(Duration::from_millis(300));
    let sent = Instant::now();
    term.send(b"\x1b");
    let took = screen_after(&term, sent, "the interrupted wait", "Wait interrupted by the operator");
    assert!(took < WITHIN, "the wait returned after {took:?}");
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}
