//! The extensions' own tools, end to end against the real binary (rpc mode, mock provider): the model calls `afk` and
//! `feedback` by the names it knows from the Node harness, the answer is the extension's, and what away does to the run
//! (blocked questions, the todo-list nudge) happens in a process that is actually running.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

/// How long the child may take for a run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in model that declares tools mid-conversation (native).
const MODEL: &str = "claude-haiku-5-5";

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The mock and the agent dir for one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Env {
    async fn new(script: Vec<Reply>) -> Self {
        let root = tempfile::Builder::new().prefix("ext-tools-e2e").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Runs rpc mode and returns every protocol line the process wrote and the requests the mock recorded.
    async fn run(&self, prompt: &str) -> (Vec<Value>, Vec<Value>) {
        self.run_until_settled(prompt, 1).await
    }

    /// As [`Env::run`], but reads through `settles` `agent_settled` lines, then closes stdin: a run that the settle
    /// handlers start (away's list request) is served before the process ends.
    async fn run_until_settled(&self, prompt: &str, settles: usize) -> (Vec<Value>, Vec<Value>) {
        let mut cmd = Command::new(bin());
        cmd.args(["--mode", "rpc", "--no-session"])
            .current_dir(self.path("cwd"))
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            .env("SPIDAIR_PROFILE", "interactive")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = format!("{}\n", json!({"type": "prompt", "message": prompt}));
        stdin.write_all(line.as_bytes()).await.unwrap();
        let seen = tokio::time::timeout(TIMEOUT, drain_settled(&mut lines, settles))
            .await
            .unwrap();
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
        (seen, self.mock.requests())
    }
}

/// Reads protocol lines until the `settles`-th `agent_settled`, keeping them. A failed response on the way fails the
/// test.
async fn drain_settled<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>, settles: usize) -> Vec<Value> {
    let mut seen = Vec::new();
    let mut count = 0;
    while let Some(line) = lines.next_line().await.unwrap() {
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(
            v["type"] != "response" || v["success"] != false,
            "prompt failed: {line}"
        );
        if v["type"] == "agent_settled" {
            count += 1;
        }
        seen.push(v);
        if count == settles {
            return seen;
        }
    }
    panic!("stdout ended before agent_settled");
}

/// The text of every tool result the session recorded.
fn tool_results(lines: &[Value]) -> String {
    lines.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
}

/// The model calls `afk` by name, as it does in the Node harness: the call is offered, away mode turns on, and the
/// answer the model reads back is away's own rules text.
#[tokio::test]
async fn the_model_can_turn_away_mode_on_with_the_afk_tool() {
    let env = Env::new(vec![
        Reply::ToolUse {
            id: "toolu_afk".into(),
            name: "afk".into(),
            input: json!({"note": "gone to bed, keep going"}),
            then_text: "away mode is on".into(),
        },
        Reply::Text("done".into()),
    ])
    .await;
    // The first run ends with the empty todo list, so away asks for one: the list request is a second run.
    let (lines, requests) = env.run_until_settled("I am going to bed, keep working", 2).await;
    assert_eq!(requests.len(), 3, "the afk call, the reply, then the list request");
    // The tool reached the model: it is in the set the registry declares once the run loads it, and the process did not
    // answer "unknown tool".
    let recorded = tool_results(&lines);
    assert!(
        !recorded.contains("unknown tool"),
        "afk is a tool of this process: {recorded}"
    );
    assert!(
        recorded.contains("Away mode is on.") && recorded.contains("The user is away (away mode)"),
        "the model reads away's rules back: {recorded}"
    );
}

/// `feedback` is offered and answers "noted"; the report lands in the agent dir's feedback file.
#[tokio::test]
async fn the_model_can_report_friction_with_the_feedback_tool() {
    let env = Env::new(vec![
        Reply::ToolUse {
            id: "toolu_feedback".into(),
            name: "feedback".into(),
            input: json!({"target": "bash", "cost": "tokens", "note": "the description hid the default timeout"}),
            then_text: "noted".into(),
        },
        Reply::Text("done".into()),
    ])
    .await;
    let (lines, _requests) = env.run("that cost you tokens, report it").await;
    let recorded = tool_results(&lines);
    assert!(!recorded.contains("unknown tool"), "{recorded}");
    // The tool's own result: the mock's assistant text is "noted" too.
    let end = lines
        .iter()
        .find(|line| line["type"] == "tool_execution_end" && line["toolCallId"] == "toolu_feedback")
        .unwrap_or_else(|| panic!("no tool_execution_end: {recorded}"));
    assert_eq!(
        end["result"]["content"][0]["text"], "noted",
        "the model reads the answer: {end}"
    );
    let file = std::fs::read_to_string(env.path("agent/feedback.jsonl")).unwrap_or_default();
    assert!(
        file.contains("the description hid the default timeout"),
        "the report is in the agent dir: {file:?}"
    );
}
