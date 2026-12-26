//! The process-level harness of the resume tests: the real `spidair` binary run as a child process on one session file,
//! against the Anthropic mock (which checks every request). An [`Env`] is one test's agent dir, home and mock.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

use crate::support::IsolateState;

/// How long the child may take for a run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";

pub(crate) fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The mock and the agent dir of one test. Removed on drop.
pub(crate) struct Env {
    root: tempfile::TempDir,
    pub(crate) mock: MockAnthropic,
}

/// The built-in model that declares tools mid-conversation (native), as in the lazy tools tests.
pub(crate) const MODEL: &str = "claude-haiku-5-5";

impl Env {
    pub(crate) async fn new(script: Vec<Reply>) -> Self {
        Self::with_model(script, MODEL).await
    }

    /// An environment whose default model is `model` (the copy-of-a-session test resumes on the model the file ends with).
    pub(crate) async fn with_model(script: Vec<Reply>, model: &str) -> Self {
        let root = tempfile::Builder::new().prefix("resume-cache-e2e").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": model});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        std::fs::write(
            root.path().join("agent/spidair-local.json"),
            r#"{"browser":"/nonexistent/chromium-for-tests"}"#,
        )
        .unwrap();
        Self { root, mock }
    }

    /// An environment whose default provider is `anthropic` on the primary mock, plus a second provider
    /// (`anthropic-alt`) of the same API on its own mock, for a provider switch mid-session.
    pub(crate) async fn with_alt_provider(
        script: Vec<Reply>,
        alt_script: Vec<Reply>,
        alt_model: &str,
    ) -> (Self, MockAnthropic) {
        let env = Self::with_model(script, MODEL).await;
        let alt = MockAnthropic::start(alt_script).await;
        let path = env.path("agent/models.json");
        let mut models: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        models["providers"]["anthropic-alt"] = json!({
            "baseUrl": alt.base_url(),
            "api": "anthropic-messages",
            "apiKey": "test-key",
            "models": [{"id": alt_model, "name": "Alt mock model"}]
        });
        std::fs::write(&path, models.to_string()).unwrap();
        (env, alt)
    }

    pub(crate) fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// The command of the binary with the test's agent dir, home and profile, on `session`.
    pub(crate) fn command(&self, session: &Path) -> Command {
        let mut cmd = Command::new(bin());
        cmd.arg("--session")
            .arg(session)
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            .env("SPIDAIR_PROFILE", "interactive")
            .env("SPIDAIR_SEARXNG_URL", "http://127.0.0.1:9")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        cmd
    }

    /// One print run (a new process) on `session`: the prompt is answered, then the process exits.
    pub(crate) async fn print_run(&self, session: &Path, prompt: &str) {
        let out = self
            .command(session)
            .args(["-p", prompt])
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// One rpc process on `session`: `steps` are sent in order (a prompt waits for `agent_settled`, a compaction for its
    /// response), and `between` runs after each step, so the test can declare a bust before the next one.
    pub(crate) async fn rpc(&self, session: &Path, steps: Vec<RpcStep>, mut between: impl FnMut(usize)) {
        let mut child = self
            .command(session)
            .args(["--mode", "rpc"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for (index, step) in steps.into_iter().enumerate() {
            match step {
                RpcStep::Prompt(text) => send_prompt(&mut stdin, &mut lines, &text).await,
                RpcStep::Compact => send_compact(&mut stdin, &mut lines).await,
                RpcStep::SetModel { provider, model } => {
                    send_set_model(&mut stdin, &mut lines, &format!("m{index}"), &provider, &model).await;
                }
            }
            between(index);
        }
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
    }
}

/// One step of an rpc process.
pub(crate) enum RpcStep {
    Prompt(String),
    Compact,
    SetModel { provider: String, model: String },
}

/// Reads protocol lines until `agent_settled`. A failed response on the way fails the test.
async fn wait_settled<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) {
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(
            v["type"] != "response" || v["success"] != false,
            "prompt failed: {line}"
        );
        if v["type"] == "agent_settled" {
            return;
        }
    }
    panic!("stdout ended before agent_settled");
}

/// Sends one prompt and waits until its run settles (and any run an extension starts when this one settles).
async fn send_prompt<R: AsyncBufRead + Unpin>(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut Lines<R>,
    text: &str,
) {
    let line = format!("{}\n", json!({"type": "prompt", "message": text}));
    stdin.write_all(line.as_bytes()).await.unwrap();
    tokio::time::timeout(TIMEOUT, wait_settled(lines)).await.unwrap();
    while let Ok(Ok(Some(_))) = tokio::time::timeout(Duration::from_millis(1500), lines.next_line()).await {}
}

/// Sends the compaction and checks its response.
async fn send_compact<R: AsyncBufRead + Unpin>(stdin: &mut tokio::process::ChildStdin, lines: &mut Lines<R>) {
    let line = format!("{}\n", json!({"id": "c1", "type": "compact"}));
    stdin.write_all(line.as_bytes()).await.unwrap();
    let response = tokio::time::timeout(TIMEOUT, wait_response(lines, "c1")).await.unwrap();
    assert_eq!(response["success"], true, "compact: {response}");
}

/// Sends `set_model` and checks its response: the host records the switch before answering.
async fn send_set_model<R: AsyncBufRead + Unpin>(
    stdin: &mut tokio::process::ChildStdin,
    lines: &mut Lines<R>,
    id: &str,
    provider: &str,
    model: &str,
) {
    let line = format!(
        "{}\n",
        json!({"id": id, "type": "set_model", "provider": provider, "modelId": model})
    );
    stdin.write_all(line.as_bytes()).await.unwrap();
    let response = tokio::time::timeout(TIMEOUT, wait_response(lines, id)).await.unwrap();
    assert_eq!(response["success"], true, "set_model: {response}");
}

/// Reads protocol lines until the response to `id`.
async fn wait_response<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>, id: &str) -> Value {
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["type"] == "response" && v["id"] == id {
            return v;
        }
    }
    panic!("stdout ended before the response to {id}");
}

/// The script's first reply: `enable_tools` loads the web bundle, then the model answers.
pub(crate) fn load_web(then: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_enable".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "web"}),
        then_text: then.into(),
    }
}
