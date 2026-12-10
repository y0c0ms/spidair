//! The default-on extensions in print mode, through the real binary and the Anthropic mock. The model reads the
//! same file six times, one call per response, so loop-guard (steer at 3 repeats, refuse at 5) intervenes on
//! the fifth or sixth call (`REFUSABLE_CALLS`). With `nativeExtensions.disabled = ["loop-guard"]` in `settings.json` nothing intervenes.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock;

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use mock::{Mock, Reply, tool_results};
use serde_json::{Value, json};
use tokio::process::{Child, Command};

/// How long the child may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// Reads of the same file: the model asks again until this many results have come back.
const CALLS: usize = 6;
/// The calls loop-guard may refuse: the fifth or the sixth (0-based indices 4 and 5). The turn start and each result
/// reach loop-guard synchronously in the agent's turn (`ToolHook::turn_start`, `after_call`), so the count does not
/// depend on the event relay's load. The window is kept as a margin for the steering timing. With loop-guard disabled
/// there is no refusal at all.
const REFUSABLE_CALLS: std::ops::RangeInclusive<usize> = 4..=5;
/// The requests that may first carry the refusal (request k holds the results of calls 1..=k): the window of
/// [`REFUSABLE_CALLS`] shifted by one.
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
        let root = tempfile::Builder::new().prefix("ext-print").tempdir().unwrap();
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

    /// Runs the binary with `args` in the working dir, with the test's agent dir and home, and waits for it.
    async fn run(&self, args: &[&str]) -> (ExitStatus, String, String) {
        let mut cmd = Command::new(bin());
        // The extension set of the interactive profile (headless keeps only its own list of extensions).
        cmd.args(args)
            .env("SPIDAIR_PROFILE", "interactive")
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env_remove("SPIDAIR_CONFIG")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for var in HERDR_VARS {
            cmd.env_remove(var);
        }
        let child: Child = cmd.spawn().unwrap();
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status, text(&out.stdout), text(&out.stderr))
    }
}

/// The (tool call id, result text) of every `tool_execution_end` event in the JSON-lines output.
fn tool_ends(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "tool_execution_end")
        .map(|event| {
            let id = event["toolCallId"].as_str().unwrap_or_default().to_owned();
            let text = event["result"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (id, text)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn default_on_loop_guard_refuses_the_repeated_call_in_json_output() {
    let env = Env::new(None).await;
    let (status, stdout, stderr) = env.run(&["--mode", "json", "--no-session", "read the note"]).await;
    assert!(status.success(), "stderr: {stderr}");
    let ends = tool_ends(&stdout);
    assert_eq!(ends.len(), CALLS, "every call ends once: {ends:?}");
    // The refusal is call 5 or 6 (see REFUSABLE_CALLS).
    let refused_at = ends
        .iter()
        .position(|(_, text)| text.starts_with(REFUSAL))
        .filter(|i| REFUSABLE_CALLS.contains(i))
        .unwrap_or_else(|| panic!("the refusal appears within calls 5 and 6: {ends:?}"));
    assert!(
        ends[refused_at].1.starts_with(REFUSAL),
        "the refused call's result carries the reason: {ends:?}"
    );
    // The reason reached the model: the next request holds it as the tool result.
    let sent = env.mock.requests();
    assert_eq!(
        sent.len(),
        CALLS + 1,
        "one request per response, the last one answers with text"
    );
    let last = serde_json::to_string(&sent[CALLS]).unwrap();
    assert!(last.contains(REFUSAL), "the model is sent the refusal");
    // Limit: request k holds the results of calls 1..=k, so the refusal first arrives in request 5 or 6.
    let first = sent
        .iter()
        .position(|body| serde_json::to_string(body).unwrap().contains(REFUSAL));
    assert!(
        first.is_some_and(|f| REFUSABLE_REQUESTS.contains(&f)),
        "the refusal first reaches the model in request 5 or 6: {first:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn default_on_loop_guard_notes_the_refusal_on_stderr_in_text_mode() {
    let env = Env::new(None).await;
    let (status, stdout, stderr) = env.run(&["-p", "--no-session", "read the note"]).await;
    assert!(status.success(), "stderr: {stderr}");
    assert!(stdout.contains("done"), "the run ends with the model's text: {stdout}");
    // Limit: the refused call is call 5 or 6 (see REFUSABLE_CALLS), so only the prefix of the note is fixed.
    assert!(
        stderr.contains("[ext loop-guard] blocked tool call toolu_") && stderr.contains(&format!(": {REFUSAL}")),
        "stderr names the extension and the refused call: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn loop_guard_disabled_in_settings_does_not_intervene() {
    let env = Env::new(Some(json!({"disabled": ["loop-guard"]}))).await;
    let (status, stdout, stderr) = env.run(&["--mode", "json", "--no-session", "read the note"]).await;
    assert!(status.success(), "stderr: {stderr}");
    assert!(
        !stdout.contains(REFUSAL),
        "no refusal with loop-guard disabled: {stdout}"
    );
    assert!(
        !stderr.contains("[ext loop-guard]"),
        "no loop-guard note with loop-guard disabled: {stderr}"
    );
    let sent = env.mock.requests();
    assert!(
        sent.iter()
            .all(|body| !serde_json::to_string(body).unwrap().contains("Loop guard")),
        "the model is never steered or refused by loop-guard"
    );
    // Every read ran: the last result is the file, not a refusal.
    let results = tool_results(&sent[CALLS]);
    assert_eq!(results.len(), CALLS);
    assert!(
        results.iter().all(|r| r.contains("the same note every time")),
        "{results:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_name_in_disabled_warns_once_and_loop_guard_still_runs() {
    let env = Env::new(Some(json!({"disabled": ["no-such-extension"]}))).await;
    let (status, stdout, stderr) = env.run(&["--mode", "json", "--no-session", "read the note"]).await;
    assert!(
        status.success(),
        "a typo in nativeExtensions.disabled is not fatal: {stderr}"
    );
    assert_eq!(
        stderr.matches("unknown extension in nativeExtensions.disabled").count(),
        1,
        "one warning: {stderr}"
    );
    assert!(
        stderr.contains("no-such-extension"),
        "the warning names the entry: {stderr}"
    );
    assert!(stdout.contains(REFUSAL), "loop-guard still refuses the repeated call");
}
