//! The herdr port in the binary, in print and line mode: the session is handed to the port before the session start, so
//! the session id reaches herdr (`pane report-agent-session`) and the pane file the sesync bridge reads. Through the real
//! binary, the Anthropic mock and a fake `herdr` that logs the argv of each call.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mock::{Mock, Reply};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

/// How long the child may take.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// The pane the binary believes it runs in (`HERDR_PANE_ID`).
const PANE: &str = "w9:p1";
/// The fake herdr of a failing pane: it logs its argv, then refuses the command on stderr with exit 3.
const FAILING_HERDR_BODY: &str = "echo \"$*\" >> \"$HERDR_CALLS\"\necho \"pane not found\" >&2\nexit 3";
/// The herdr variables are cleared before the test sets the ones it needs.
const HERDR_VARS: [&str; 6] = [
    "HERDR_ENV",
    "HERDR_BIN_PATH",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_SOCKET_PATH",
    "HERDR_WORKSPACE_ID",
];

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The temp dirs, the mock and the fake herdr of one test.
struct Env {
    root: tempfile::TempDir,
    _mock: Mock,
}

impl Env {
    async fn new() -> Self {
        Self::with_herdr_body("echo \"$*\" >> \"$HERDR_CALLS\"").await
    }

    /// An environment whose fake herdr runs `body` (a shell script body; `HERDR_CALLS` is the argv log).
    async fn with_herdr_body(body: &str) -> Self {
        let root = tempfile::Builder::new().prefix("ext-herdr").tempdir().unwrap();
        Self::build(root, body, || Reply::Text("done".to_owned())).await
    }

    /// An environment whose mock model answers what `script` says, with the logging fake herdr.
    async fn scripted(root: tempfile::TempDir, script: impl Fn() -> Reply + Send + Sync + 'static) -> Self {
        Self::build(root, "echo \"$*\" >> \"$HERDR_CALLS\"", script).await
    }

    async fn build(root: tempfile::TempDir, body: &str, script: impl Fn() -> Reply + Send + Sync + 'static) -> Self {
        for dir in ["agent", "cwd", "home", "state"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mock = Mock::start(move |_| script()).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY, "api": "anthropic-messages", "models": [{"id": MODEL}]}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        // The fake herdr: one line of argv per call.
        let fake = root.path().join("herdr");
        std::fs::write(&fake, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root, _mock: mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// The binary with the herdr environment of a pane, the test's agent dir, home and state dir.
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env_remove("SPIDAIR_CONFIG")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in HERDR_VARS {
            cmd.env_remove(var);
        }
        cmd.env("HERDR_ENV", "1")
            .env("HERDR_BIN_PATH", self.path("herdr"))
            .env("HERDR_PANE_ID", PANE)
            .env("HERDR_CALLS", self.path("herdr.log"));
        cmd
    }

    /// Runs the binary; `stdin` is written and closed. Returns the exit status and the output streams.
    async fn run(&self, args: &[&str], stdin: &str) -> (ExitStatus, String, String) {
        let mut child: Child = self.command(args).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.as_bytes()).await.unwrap();
        drop(input);
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status, text(&out.stdout), text(&out.stderr))
    }

    /// The argv lines the fake herdr received.
    fn herdr_calls(&self) -> String {
        std::fs::read_to_string(self.path("herdr.log")).unwrap_or_default()
    }

    /// The pane file of [`PANE`] (`w9_p1.json`), as the sesync bridge reads it.
    fn pane_record(&self) -> Value {
        let text = std::fs::read_to_string(self.path("state/spidair/herdr-panes/w9_p1.json")).unwrap_or_else(|e| {
            panic!(
                "the pane file is written at start: {e}; herdr calls: {}",
                self.herdr_calls()
            )
        });
        serde_json::from_str(&text).unwrap()
    }
}

/// The session the binary started with is reported to herdr at start: the resume command with its id, and the pane
/// file names the same session.
fn assert_session_reported_at_start(env: &Env) {
    let record = env.pane_record();
    let session_id = record["sessionId"].as_str().unwrap();
    assert!(!session_id.is_empty(), "the pane file names a session: {record}");
    assert!(
        record["sessionFile"].as_str().is_some(),
        "the pane file names the session file: {record}"
    );
    let calls = env.herdr_calls();
    let report = calls
        .lines()
        .find(|line| line.starts_with(&format!("pane report-agent-session {PANE} ")))
        .unwrap_or_else(|| panic!("herdr gets the session at start: {calls}"));
    assert!(
        report.contains(&format!("--agent-session-id {session_id}")),
        "the report names the pane file's session: {report}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn print_mode_reports_the_session_to_herdr_at_start() {
    let env = Env::new().await;
    let (status, _stdout, stderr) = env.run(&["hello"], "").await;
    assert!(status.success(), "stderr: {stderr}");
    assert_session_reported_at_start(&env);
}

#[tokio::test(flavor = "multi_thread")]
async fn line_mode_reports_the_session_to_herdr_at_start() {
    let env = Env::new().await;
    let (status, _stdout, stderr) = env.run(&[], "hello\n/quit\n").await;
    assert!(status.success(), "stderr: {stderr}");
    assert_session_reported_at_start(&env);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_herdr_command_at_start_is_logged_with_its_exit_and_stderr_and_not_shown() {
    // The log sink is set before the extensions run, so the first command of the session (its failure included) reaches
    // spidair.log in print mode too; nothing from herdr is shown on the screen.
    let env = Env::with_herdr_body(FAILING_HERDR_BODY).await;
    let (status, stdout, stderr) = env.run(&["hello"], "").await;
    assert!(status.success(), "stderr: {stderr}");
    let log = std::fs::read_to_string(env.path("agent/spidair.log")).unwrap_or_default();
    let line = log
        .lines()
        .find(|line| line.contains("run_process failed"))
        .unwrap_or_else(|| panic!("the failure is logged: {log}"));
    assert!(line.contains("[ext herdr]"), "{line}");
    assert!(
        line.contains(&format!("pane report-agent-session {PANE} ")),
        "the command: {line}"
    );
    assert!(
        line.contains("exit status 3: pane not found"),
        "the exit and stderr: {line}"
    );
    assert!(
        !stdout.contains("[ext herdr]") && !stderr.contains("[ext herdr]"),
        "shown: stdout {stdout} stderr {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_herdr_command_in_line_mode_is_logged_and_not_shown() {
    let env = Env::with_herdr_body(FAILING_HERDR_BODY).await;
    let (status, stdout, stderr) = env.run(&[], "hello\n/quit\n").await;
    assert!(status.success(), "stderr: {stderr}");
    let log = std::fs::read_to_string(env.path("agent/spidair.log")).unwrap_or_default();
    assert!(log.contains("[ext herdr] run_process failed"), "{log}");
    assert!(
        !stdout.contains("[ext herdr]") && !stderr.contains("[ext herdr]"),
        "shown: {stdout} {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_pane_file_is_replaced_at_start_without_a_notice() {
    // A record of a pid that has exited (the pane's previous session) is stale: the start writes its own record and
    // prints nothing about it.
    let env = Env::new().await;
    let pane_dir = env.path("state/spidair/herdr-panes");
    std::fs::create_dir_all(&pane_dir).unwrap();
    let stale = format!("{{\"pane\":\"{PANE}\",\"pid\":2000000000,\"sessionId\":\"old-session\"}}\n");
    std::fs::write(pane_dir.join("w9_p1.json"), stale).unwrap();
    let (status, stdout, stderr) = env.run(&["hello"], "").await;
    assert!(status.success(), "stderr: {stderr}");
    assert_ne!(
        env.pane_record()["sessionId"],
        json!("old-session"),
        "the pane file is replaced"
    );
    assert!(
        !stdout.contains("pane file") && !stderr.contains("pane file"),
        "shown: {stdout} {stderr}"
    );
}

/// The `--state` of each report, and the job's own `JOB-ENDED` line, in the order the fake herdr's log has them.
fn states(calls: &str) -> Vec<String> {
    calls.lines().filter_map(state_or_job_end).collect()
}

fn state_or_job_end(line: &str) -> Option<String> {
    if line == "JOB-ENDED" {
        return Some(line.to_owned());
    }
    let (_, rest) = line.split_once("--state ")?;
    rest.split_whitespace().next().map(str::to_owned)
}

/// Waits until the job has ended and the pane went back to `idle`.
async fn idle_after_the_job(env: &Env) -> Vec<String> {
    loop {
        let seen = states(&env.herdr_calls());
        let ended = seen.iter().any(|s| s == "JOB-ENDED");
        if ended && seen.last().is_some_and(|s| s == "idle") {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_leaves_a_background_job_is_not_idle_until_the_job_has_been_answered() {
    // herdr's working -> idle is what notifies the operator: one per wait for them, not one per turn.
    let root = tempfile::Builder::new().prefix("ext-herdr-job").tempdir().unwrap();
    let log = root.path().join("herdr.log");
    let command = format!("sleep 4; echo JOB-ENDED >> '{}'", log.display());
    let calls = AtomicUsize::new(0);
    let env = Env::scripted(root, move || match calls.fetch_add(1, Ordering::SeqCst) {
        0 => Reply::ToolUse {
            name: "bash".to_owned(),
            input: json!({"command": command, "background": true}),
        },
        _ => Reply::Text("done".to_owned()),
    })
    .await;
    let mut child: Child = env.command(&[]).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"go\n").await.unwrap();
    let seen = tokio::time::timeout(TIMEOUT, idle_after_the_job(&env))
        .await
        .unwrap_or_else(|_| panic!("herdr calls: {}", env.herdr_calls()));
    input.write_all(b"/quit\n").await.unwrap();
    drop(input);
    tokio::time::timeout(TIMEOUT, child.wait()).await.unwrap().unwrap();
    // The first calm may have reported `idle` before the prompt was read; from the run on there is one.
    let from_run = seen
        .iter()
        .position(|s| s == "working")
        .expect("the run reports working");
    let run = &seen[from_run..];
    let idle: Vec<usize> = (0..run.len()).filter(|i| run[*i] == "idle").collect();
    assert_eq!(idle, [run.len() - 1], "idle once, after everything: {seen:?}");
    assert!(run.iter().any(|s| s == "JOB-ENDED"), "{seen:?}");
}
