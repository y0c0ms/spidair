//! The default-on extensions in rpc mode, through the real binary and the Anthropic mock. The model reads the same
//! file six times, one call per response, so loop-guard (steer at 3 repeats, refuse at 5) intervenes on the fifth or
//! sixth call (`REFUSABLE_CALLS`). The refusal is the tool result the rpc event stream carries. With `nativeExtensions.disabled = ["loop-guard"]` in
//! `settings.json` nothing intervenes. The protocol itself is the same as without extensions.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use crate::support::mock;

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use mock::{Mock, Reply, tool_results};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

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

/// One rpc run: the exit status, every protocol line in order, and stderr.
struct Run {
    status: ExitStatus,
    events: Vec<Value>,
    stderr: String,
}

impl Env {
    /// Writes the agent dir (models pointing at the mock, settings with `nativeExtensions` when given), a home, and a
    /// working dir holding the file the model reads.
    async fn new(extensions: Option<Value>) -> Self {
        let root = tempfile::Builder::new().prefix("ext-rpc").tempdir().unwrap();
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

    /// Starts `--mode rpc`, sends one prompt, reads the protocol until `agent_settled`, then ends stdin and waits.
    async fn run_prompt(&self, prompt: &str) -> Run {
        let mut cmd = Command::new(bin());
        cmd.args(["--mode", "rpc", "--no-session"])
            .env("SPIDAIR_PROFILE", "interactive")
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
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let stderr_task = tokio::spawn(async move {
            let mut text = String::new();
            stderr.read_to_string(&mut text).await.unwrap();
            text
        });
        let line = format!("{}\n", json!({"type": "prompt", "message": prompt}));
        stdin.write_all(line.as_bytes()).await.unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut events = Vec::new();
        let mut settled = false;
        while !settled {
            let next = tokio::time::timeout(TIMEOUT, lines.next_line()).await.unwrap().unwrap();
            let Some(text) = next else { break };
            let event: Value = serde_json::from_str(&text).unwrap();
            settled = event["type"] == "agent_settled";
            events.push(event);
        }
        assert!(settled, "agent_settled before the stream ends: {events:?}");
        drop(stdin);
        while let Some(text) = lines.next_line().await.unwrap() {
            events.push(serde_json::from_str(&text).unwrap());
        }
        let status = tokio::time::timeout(TIMEOUT, child.wait()).await.unwrap().unwrap();
        let stderr = stderr_task.await.unwrap();
        Run { status, events, stderr }
    }
}

/// The (tool call id, result text) of every `tool_execution_end` event of the run.
fn tool_ends(events: &[Value]) -> Vec<(String, String)> {
    events
        .iter()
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
async fn default_on_loop_guard_refuses_the_repeated_call_in_the_rpc_stream() {
    let env = Env::new(None).await;
    let run = env.run_prompt("read the note").await;
    assert!(run.status.success(), "stderr: {}", run.stderr);
    assert!(
        run.events.iter().all(|e| e["type"].is_string()),
        "every stdout line is a protocol event: {:?}",
        run.events
    );
    let ends = tool_ends(&run.events);
    // The refusal is call 5 or 6 (see REFUSABLE_CALLS). The calls before it ran.
    let refused_at = ends
        .iter()
        .position(|(_, text)| text.starts_with(REFUSAL))
        .filter(|i| REFUSABLE_CALLS.contains(i))
        .unwrap_or_else(|| panic!("loop-guard refuses call 5 or 6 in the rpc stream: {ends:?}"));
    assert!(
        ends[..refused_at]
            .iter()
            .all(|(_, text)| text.contains("the same note every time")),
        "the calls before the refusal ran: {ends:?}"
    );
    // The reason reached the model: a request after the refusal holds it as the tool result.
    let sent = env.mock.requests();
    assert_eq!(
        sent.len(),
        CALLS + 1,
        "one request per response, the last one answers with text"
    );
    let refusal_in_request = sent
        .iter()
        .skip(refused_at + 1)
        .any(|body| serde_json::to_string(body).is_ok_and(|text| text.contains(REFUSAL)));
    assert!(refusal_in_request, "the model is sent the refusal");
    // Notices are not protocol: in rpc mode the block is not written to stderr (the protocol has no UI event for it).
    assert!(
        !run.stderr.contains("blocked tool call"),
        "a notify effect is dropped in rpc mode: {}",
        run.stderr
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn loop_guard_disabled_in_settings_does_not_intervene_in_rpc() {
    let env = Env::new(Some(json!({"disabled": ["loop-guard"]}))).await;
    let run = env.run_prompt("read the note").await;
    assert!(run.status.success(), "stderr: {}", run.stderr);
    let text: String = run.events.iter().map(Value::to_string).collect();
    assert!(!text.contains(REFUSAL), "no refusal with loop-guard disabled: {text}");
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
