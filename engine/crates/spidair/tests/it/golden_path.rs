//! The golden path of a release, on the real binary: one RPC process runs three turns (the middle one a `read` tool call),
//! a second process resumes the same session file in print mode for one more turn, and the session file is read back:
//! every user and assistant entry must be on disk, in order, with the tool result between them.
//!
//! `SPIDAIR_SMOKE_BINARY` names the binary to run instead of the one cargo built: the release workflow runs this test
//! against the unpacked archive of each OS (`.github/workflows/release.yml`). `/clone` is not in this path: it is a
//! command of the terminal UI only, and neither print nor RPC mode takes slash commands.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

use crate::support::IsolateState;

/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model (the mock does not check the name).
const MODEL: &str = "claude-sonnet-4-5";
/// How long one `spidair` process may take before the test fails.
const TIMEOUT: Duration = Duration::from_secs(50);

/// The binary under test: `SPIDAIR_SMOKE_BINARY`, else the one nextest or cargo built for this test.
fn binary() -> PathBuf {
    std::env::var_os("SPIDAIR_SMOKE_BINARY")
        .or_else(|| std::env::var_os("NEXTEST_BIN_EXE_spidair"))
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// The directories of one run and the mock. Removed on drop.
struct Golden {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Golden {
    /// Starts the mock with the script of the whole path, and writes an agent dir whose provider points at it, a home,
    /// and a working dir holding the file the tool call reads.
    async fn new() -> Self {
        let root = tempfile::Builder::new().prefix("golden-path").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        std::fs::write(root.path().join("cwd/notes.txt"), "pineapple\n").unwrap();
        let mock = MockAnthropic::start(vec![
            Reply::Text("answer one".into()),
            Reply::ToolUse {
                id: "toolu_golden_read".into(),
                name: "read".into(),
                input: json!({"path": "notes.txt"}),
                then_text: "answer two".into(),
            },
            Reply::Text("answer three".into()),
            Reply::Text("answer four".into()),
        ])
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

    /// The `spidair` command of this run: its agent dir, home and working dir, with no config file and no inherited
    /// key, depth or profile. The caller sets the arguments and the standard streams.
    fn command(&self, args: &[&str]) -> Command {
        let mut std_cmd = std::process::Command::new(binary());
        std_cmd
            .args(args)
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            .current_dir(self.path("cwd"))
            .env_remove("SPIDAIR_PROFILE")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        Command::from(std_cmd)
    }

    /// One RPC process on `session`: each prompt is sent once the previous run has settled. Its stdin is closed at the
    /// end, and the process must exit cleanly.
    async fn rpc_prompts(&self, session: &Path, prompts: &[&str]) {
        let mut cmd = self.command(&["--mode", "rpc", "--session", session.to_str().unwrap()]);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        for prompt in prompts {
            let line = format!("{}\n", json!({"type": "prompt", "message": prompt}));
            stdin.write_all(line.as_bytes()).await.unwrap();
            tokio::time::timeout(TIMEOUT, wait_settled(&mut lines)).await.unwrap();
        }
        drop(stdin);
        let status = tokio::time::timeout(TIMEOUT, child.wait()).await.unwrap().unwrap();
        assert!(status.success(), "rpc exit {status:?}");
    }

    /// One print-mode run on `session` (resumed when the file exists): returns the answer it printed.
    async fn print_turn(&self, session: &Path, prompt: &str) -> String {
        let mut cmd = self.command(&["-p", "--session", session.to_str().unwrap(), prompt]);
        cmd.stdin(Stdio::null());
        let out = tokio::time::timeout(TIMEOUT, cmd.output()).await.unwrap().unwrap();
        assert!(
            out.status.success(),
            "print exit {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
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

/// The `message` objects of a session file, in file order. Every line must be JSON.
fn messages_on_disk(session: &Path) -> Vec<Value> {
    std::fs::read_to_string(session)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["type"] == "message")
        .map(|entry| entry["message"].clone())
        .collect()
}

/// The text of a message: its content string, or its text blocks joined.
fn text_of(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect(),
        other => panic!("unexpected content {other}"),
    }
}

#[tokio::test]
async fn golden_path_three_turns_resume_and_read_back() {
    let golden = Golden::new().await;
    let session = golden.path("session.jsonl");
    golden
        .rpc_prompts(&session, &["turn one", "turn two: read notes.txt", "turn three"])
        .await;
    // The resumed print turn keeps the tool list of the RPC run (the tool changes are rebuilt from the session, and the
    // enable_tools menu is the same in every mode; see docs/engine/changes/2026-12-11-resume-keeps-cache.md).
    let answer = golden.print_turn(&session, "turn four").await;
    assert_eq!(answer, "answer four\n");

    // Three turns of RPC (the tool call takes two requests) and the resumed print turn.
    let requests = golden.mock.requests();
    assert_eq!(requests.len(), 5, "requests: {requests:?}");
    assert!(
        requests[4].to_string().contains("answer three"),
        "the resumed run must send the saved history"
    );

    let messages = messages_on_disk(&session);
    let on_disk: Vec<(String, String)> = messages
        .iter()
        .map(|m| (m["role"].as_str().unwrap().to_owned(), text_of(m)))
        .collect();
    let expected = [
        ("user", "turn one"),
        ("assistant", "answer one"),
        ("user", "turn two: read notes.txt"),
        ("assistant", ""),
        ("toolResult", "pineapple\n"),
        ("assistant", "answer two"),
        ("user", "turn three"),
        ("assistant", "answer three"),
        ("user", "turn four"),
        ("assistant", "answer four"),
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(r, t)| ((*r).to_owned(), (*t).to_owned()))
        .collect();
    // The first user message also carries the workspace listing the engine puts in front of the prompt, so a user
    // entry is checked by its prompt prefix; every other entry must match exactly.
    assert_eq!(on_disk.len(), expected.len(), "entries on disk: {on_disk:?}");
    for ((role, text), (want_role, want_text)) in on_disk.iter().zip(&expected) {
        assert_eq!(role, want_role, "entries on disk: {on_disk:?}");
        if role == "user" {
            assert!(
                text.starts_with(want_text.as_str()),
                "user entry {text:?} does not start with {want_text:?}"
            );
        } else {
            assert_eq!(text, want_text, "entries on disk: {on_disk:?}");
        }
    }
    assert!(
        messages[3]["content"].to_string().contains(r#""name":"read""#),
        "the tool call is saved with its name: {}",
        messages[3]
    );
}
