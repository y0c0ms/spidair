//! The operator's approval, through the real binary and the Anthropic mock, in print mode: nobody can answer there, so a
//! subagent on a model the operator did not mark is refused with the model's name, and a change to the agent's own
//! `models.json` is refused with the rule (`config.models-write`) and leaves the file as it was.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock::{Mock, Reply, tool_results};

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

/// How long the child may take.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model, which the catalogue lists without the `[sub]` mark.
const MODEL: &str = "claude-sonnet-4-5";
/// The herdr variables are cleared: a test run inside a herdr pane would otherwise turn the herdr extension on.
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

/// The temp dirs of one test: the agent dir, the working dir, the home, and the mock.
struct Env {
    root: tempfile::TempDir,
    #[expect(dead_code, reason = "kept alive: the mock serves the child while the test runs")]
    mock: Mock,
}

impl Env {
    /// Starts the mock with the tool call `call(root)` as its first reply (a text once a result came back), and writes the
    /// agent dir: models.json pointing at the mock, and settings.json naming the model.
    async fn new(call: impl FnOnce(&Path) -> (&'static str, Value)) -> Self {
        let root = tempfile::Builder::new().prefix("subagent-approval").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let (name, input) = call(root.path());
        let mock = Mock::start(move |body| {
            if tool_results(body).is_empty() {
                Reply::ToolUse {
                    name: name.to_owned(),
                    input: input.clone(),
                }
            } else {
                Reply::Text("done".to_owned())
            }
        })
        .await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Runs the binary in print mode (JSON lines) on `prompt`, in the working dir, and waits for it.
    async fn run(&self, prompt: &str) -> (ExitStatus, String, String) {
        let mut cmd = Command::new(bin());
        cmd.args(["--mode", "json", "--no-session", prompt])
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
        let child = cmd.spawn().unwrap();
        let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status, text(&out.stdout), text(&out.stderr))
    }
}

/// The result text of the tool call `tool` in the JSON-lines output (the `tool_execution_end` of that name).
fn tool_result(stdout: &str, tool: &str) -> String {
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "tool_execution_end" && event["toolName"] == tool)
        .flat_map(|event| event["result"]["content"].as_array().cloned().unwrap_or_default())
        .filter_map(|block| block["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A subagent on the built-in model, which the operator has not marked for subagents, in print mode (nobody can answer):
/// the spawn is refused, and the refusal names the model and says how to allow it. No child process is started. The model
/// reaches the tool as the lazy tools do (`use_tool`), which validates the arguments against the declared schema.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_on_an_unmarked_model_is_refused_in_print_mode_with_the_model_named() {
    let env = Env::new(|_| {
        (
            "use_tool",
            json!({"name": "subagent", "arguments": {"task": "check", "unlisted_model": format!("anthropic/{MODEL}"), "thinking": "off"}}),
        )
    })
    .await;
    let (status, stdout, stderr) = env.run("start a subagent").await;
    assert!(status.success(), "stderr: {stderr}");
    let refusal = tool_result(&stdout, "use_tool");
    assert_eq!(
        refusal,
        format!(
            "model anthropic/{MODEL} is not marked [sub], so it cannot run a subagent, and no operator can be asked here: the operator must mark it (Ctrl+D in /model) or run spidair interactively"
        ),
        "stdout: {stdout}"
    );
}

/// A write of the agent's own `models.json` in print mode (nobody can answer): refused with the rule, and the file keeps its
/// contents.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_of_the_agent_models_file_is_refused_in_print_mode_and_leaves_it_as_it_was() {
    let env = Env::new(|root| {
        let models = root.join("agent/models.json");
        (
            "write",
            json!({"path": models.display().to_string(), "content": "{\"subagent\": true}"}),
        )
    })
    .await;
    let before = std::fs::read_to_string(env.path("agent/models.json")).unwrap();
    let (status, stdout, stderr) = env.run("mark the model").await;
    assert!(status.success(), "stderr: {stderr}");
    let refusal = tool_result(&stdout, "write");
    assert!(refusal.starts_with("Blocked: write `"), "{refusal}");
    assert!(refusal.contains("config.models-write"), "{refusal}");
    assert!(
        refusal.ends_with("Nobody can answer here: ask the operator to make this change."),
        "{refusal}"
    );
    assert_eq!(std::fs::read_to_string(env.path("agent/models.json")).unwrap(), before);
}
