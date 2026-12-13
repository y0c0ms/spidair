//! Where the binary finds the `subagents` settings without `SPIDAIR_CONFIG`: `config/spidair.config.json` in the repo
//! the executable lives in (`spidair_subagents::discovery::locate`). Each test copies the binary into a temp repo, so the search finds
//! only what the test wrote. The depth decision shows in the tools the one request to the mock offers.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
const MODEL: &str = "claude-sonnet-4-5";

/// A temp repo `root/` holding `bin/spidair` (a copy of the binary) and, optionally, `config/spidair.config.json`,
/// plus the agent dir, home and cwd of the child. Removed on drop.
struct Repo {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Repo {
    async fn new(repo_config: Option<&Value>) -> Self {
        let root = scratch();
        for dir in ["bin", "agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        std::fs::copy(bin(), root.path().join("bin/spidair")).unwrap();
        if let Some(value) = repo_config {
            std::fs::create_dir_all(root.path().join("config")).unwrap();
            std::fs::write(root.path().join("config/spidair.config.json"), value.to_string()).unwrap();
        }
        let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(root.path().join("agent/models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(root.path().join("agent/settings.json"), settings.to_string()).unwrap();
        Self { root, mock }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    /// Runs the copied binary in rpc mode at spawn depth `depth` with `env` on top of the clean child environment,
    /// sends one prompt and returns the tool names of the request the mock got.
    async fn tools_at_depth(&self, depth: &str, env: &[(&str, &str)]) -> Vec<String> {
        let mut std_cmd = StdCommand::new(self.path("bin/spidair"));
        // The subagent and contact_supervisor tools are the interactive tool set (headless offers four tools).
        std_cmd
            .env("SPIDAIR_PROFILE", "interactive")
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .current_dir(self.path("cwd"))
            .env_remove("SPIDAIR_CONFIG")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .env("SPIDAIR_SUBAGENT_DEPTH", depth);
        for (k, v) in env {
            std_cmd.env(k, v);
        }
        let mut cmd = Command::from(std_cmd);
        cmd.args(["--mode", "rpc", "--no-session"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"{\"type\":\"prompt\",\"message\":\"hi\"}\n")
            .await
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        tokio::time::timeout(TIMEOUT, wait_settled(&mut lines)).await.unwrap();
        drop(stdin);
        let status = child.wait().await.unwrap();
        assert!(status.success(), "exit {status:?}");
        let requests = self.mock.requests();
        assert_eq!(requests.len(), 1, "one request for one prompt");
        requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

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

/// A temp dir under `/tmp`, not TMPDIR: the binary searches every ancestor of its own path, so a temp dir inside a
/// checkout (TMPDIR may point into one) would find that checkout's `config/spidair.config.json`. The no-config test
/// depends on this, so it refuses to run from a place that has such a file above it.
fn scratch() -> tempfile::TempDir {
    let base = if Path::new("/tmp").is_dir() {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let dir = tempfile::Builder::new()
        .prefix("config-discovery")
        .tempdir_in(base)
        .unwrap();
    assert!(
        !dir.path()
            .ancestors()
            .any(|d| d.join("config/spidair.config.json").is_file()),
        "{} has a config file above it: the no-config case cannot run from here",
        dir.path().display()
    );
    dir
}

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

fn lead() -> Value {
    json!({"subagents": {"mode": "lead"}})
}

#[tokio::test]
async fn lead_mode_in_the_repo_config_applies_without_env() {
    // Depth 1 is inside the lead limit (3) but at the flat limit (1): `subagent` is offered only in lead mode.
    let repo = Repo::new(Some(&lead())).await;
    let tools = repo.tools_at_depth("1", &[]).await;
    assert!(tools.contains(&"subagent".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn spidair_config_wins_over_the_repo_config() {
    let repo = Repo::new(Some(&lead())).await;
    let flat = repo.path("flat.json");
    std::fs::write(&flat, json!({"subagents": {"mode": "flat"}}).to_string()).unwrap();
    // Depth 2: a Simple worker is at the limit, a lead-mode worker is not.
    let tools = repo
        .tools_at_depth("2", &[("SPIDAIR_CONFIG", flat.to_str().unwrap())])
        .await;
    assert!(!tools.contains(&"subagent".to_owned()), "flat named by env: {tools:?}");
    assert!(tools.contains(&"contact_supervisor".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn no_config_anywhere_gives_the_flat_defaults() {
    let repo = Repo::new(None).await;
    // Simple mode (no config): a depth-1 manager may start workers; a depth-2 worker may not.
    let tools = repo.tools_at_depth("2", &[]).await;
    assert!(!tools.contains(&"subagent".to_owned()), "{tools:?}");
    assert!(tools.contains(&"contact_supervisor".to_owned()), "{tools:?}");
}
