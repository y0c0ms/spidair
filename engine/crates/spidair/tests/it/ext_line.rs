//! The default-on extensions in line mode (the interactive mode of the bin, no `-p`), through the real binary and
//! the Anthropic mock. The prompt is a stdin line, as in the other line-mode tests. The model reads the same file
//! six times, one call per response, so loop-guard (steer at 3 repeats, refuse at 5) intervenes on the fifth or
//! sixth call (see `ext_print`).
//! With `nativeExtensions.disabled = ["loop-guard"]` in `settings.json` nothing intervenes.
//!
//! The panic notice (a quarantined extension) cannot be reached from the bin: the default-on extensions do not
//! panic. Its queue and its once-only delivery are covered by the unit test `a_quarantine_notice_is_queued_once`
//! in `ext_host.rs`; the panic isolation itself is covered by the spidair-ext tests (`panic.rs`).

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock;

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use mock::{Mock, Reply, tool_results};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

/// How long the child may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// Reads of the same file: the model asks again until this many results have come back.
const CALLS: usize = 6;
/// The calls loop-guard may refuse are the fifth or the sixth (see `ext_print`). The count is synchronous: `turn_start`
/// and each result reach loop-guard in the agent's turn, in order. The window stays as a margin.
const REFUSABLE_REQUESTS: std::ops::RangeInclusive<usize> = 5..=6;
/// The herdr variables are cleared: a test run inside a herdr pane would otherwise turn the herdr extension on.
const HERDR_VARS: [&str; 6] = [
    "HERDR_ENV",
    "HERDR_BIN_PATH",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_SOCKET_PATH",
    "HERDR_WORKSPACE_ID",
];
/// The start of loop-guard's refusal text (the tool error the model gets).
const REFUSAL: &str = "Loop guard: blocked";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The temp dirs and the mock of one test.
struct Env {
    root: tempfile::TempDir,
    mock: Mock,
}

impl Env {
    /// Writes the agent dir (models pointing at the mock, settings with `nativeExtensions` when given), a home, and a
    /// working dir holding the file the model reads.
    async fn new(extensions: Option<Value>) -> Self {
        let root = tempfile::Builder::new().prefix("ext-line").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        std::fs::write(root.path().join("cwd/notes.txt"), "the same note every time\n").unwrap();
        let mock = Mock::start(|body| {
            if tool_results(body).len() < CALLS {
                Reply::ToolUse {
                    name: "read".to_owned(),
                    input: json!({"path": "notes.txt"}),
                }
            } else {
                Reply::Text("done".to_owned())
            }
        })
        .await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let mut settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        if let Some(extensions) = extensions {
            settings["nativeExtensions"] = extensions;
        }
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Runs the binary in line mode (no `-p`): `stdin` is the input lines (the prompt, then `/quit`). Returns the
    /// exit status and the output streams.
    async fn line_mode(&self, stdin: &str) -> (ExitStatus, String, String) {
        let mut cmd = Command::new(bin());
        cmd.args(["--no-session"])
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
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
        let mut child: Child = cmd.spawn().unwrap();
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
}

#[tokio::test(flavor = "multi_thread")]
async fn line_mode_loop_guard_refuses_the_repeated_call_and_notes_it() {
    let env = Env::new(None).await;
    let (status, stdout, stderr) = env.line_mode("read the note\n/quit\n").await;
    assert!(status.success(), "stderr: {stderr}");
    assert!(stdout.contains("done"), "the run ends with the model's text: {stdout}");
    // Limit: the refusal is call 5 or 6 (see `ext_print`). A sixth read after a refusal at 5 is refused too (its
    // streak is six), so one or two notes are shown.
    let notes = stderr.matches("[ext loop-guard] blocked tool call").count();
    assert!(
        (1..=2).contains(&notes),
        "the refusal appears at call 5 or 6, and a later read may be refused too: {stderr}"
    );
    assert!(
        stderr.contains("[ext loop-guard] blocked tool call toolu_") && stderr.contains(&format!(": {REFUSAL}")),
        "stderr names the extension and the refused call: {stderr}"
    );
    // The reason reached the model: the request that carries it is 5 or 6 (see REFUSABLE_REQUESTS).
    let sent = env.mock.requests();
    assert_eq!(
        sent.len(),
        CALLS + 1,
        "one request per response, the last one answers with text"
    );
    let last = serde_json::to_string(&sent[CALLS]).unwrap();
    assert!(last.contains(REFUSAL), "the model is sent the refusal");
    let first = sent
        .iter()
        .position(|body| serde_json::to_string(body).unwrap().contains(REFUSAL));
    assert!(
        first.is_some_and(|f| REFUSABLE_REQUESTS.contains(&f)),
        "the refusal first reaches the model in request 5 or 6: {first:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn line_mode_loop_guard_disabled_in_settings_does_not_intervene() {
    let env = Env::new(Some(json!({"disabled": ["loop-guard"]}))).await;
    let (status, stdout, stderr) = env.line_mode("read the note\n/quit\n").await;
    assert!(status.success(), "stderr: {stderr}");
    assert!(stdout.contains("done"), "the run ends with the model's text: {stdout}");
    assert!(!stderr.contains("[ext loop-guard]"), "no loop-guard note: {stderr}");
    assert!(
        !stdout.contains(REFUSAL) && !stderr.contains(REFUSAL),
        "no refusal shown"
    );
    let sent = env.mock.requests();
    assert!(
        sent.iter()
            .all(|body| !serde_json::to_string(body).unwrap().contains("Loop guard")),
        "the model is never steered or refused by loop-guard"
    );
    // Every read ran: the results the model is sent are the file, not a refusal.
    let results = tool_results(&sent[CALLS]);
    assert_eq!(results.len(), CALLS);
    assert!(
        results.iter().all(|r| r.contains("the same note every time")),
        "{results:?}"
    );
}
