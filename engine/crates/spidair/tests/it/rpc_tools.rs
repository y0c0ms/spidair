//! Which tools `spidair --mode rpc` offers to the model: the core set and the lazy entry points of the top-level run
//! (`job` is dormant there: it rides a bundle), `--tools` (the eager list, `job` included: that path has no registry),
//! and the subagent tools by spawn depth (`SPIDAIR_SUBAGENT_DEPTH`) and the `subagents` settings (`SPIDAIR_CONFIG`).
//! The tools are read from the request body the Anthropic mock records after one prompt.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::Command;

/// How long the child may take to answer the prompt.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model.
const MODEL: &str = "claude-sonnet-4-5";

/// Temporary dirs and the mock for one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    mock: MockAnthropic,
}

impl Env {
    /// Starts the mock (one text reply) and writes an agent dir whose provider points at it.
    async fn new() -> Self {
        let root = tempfile::Builder::new().prefix("rpc-tools").tempdir().unwrap();
        for dir in ["agent", "cwd", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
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

    /// The environment every child gets: its own agent dir, home and cwd, and no inherited depth or key. The config
    /// file is pinned to a path that does not exist, so the flat defaults apply whatever the binary's own location
    /// (the search would otherwise find a repo's `config/spidair.config.json`). `env` may name another file.
    fn apply_std(&self, cmd: &mut StdCommand, env: &[(&str, &str)]) {
        // The interactive tool set (the four core tools, the bundles' dormant tools and the three entry points):
        // headless is the lean set, four tools.
        cmd.env("SPIDAIR_PROFILE", "interactive")
            .env("SPIDAIR_AGENT_DIR", self.path("agent"))
            .env("HOME", self.path("home"))
            .isolate_state(&self.path("home"))
            .current_dir(self.path("cwd"))
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env("SPIDAIR_CONFIG", self.path("no-config.json"))
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN");
        for (k, v) in env {
            cmd.env(k, v);
        }
    }

    /// Starts the binary in rpc mode with `args` and `env`, sends one prompt, waits for the run to settle, closes
    /// stdin and returns the tool names of the one request the mock got.
    async fn request_tools(&self, args: &[&str], env: &[(&str, &str)]) -> Vec<String> {
        let mut std_cmd = StdCommand::new(bin());
        self.apply_std(&mut std_cmd, env);
        let mut cmd = Command::from(std_cmd);
        cmd.args(["--mode", "rpc", "--no-session"])
            .args(args)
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

fn bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

/// Writes `value` as the spidair config file of `dir` and returns its path as a string.
fn config_file(dir: &Path, value: &Value) -> String {
    let file = dir.join("spidair.config.json");
    std::fs::write(&file, value.to_string()).unwrap();
    file.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn job_is_dormant_at_the_top_level_and_eager_with_tools() {
    // `job` is a dormant single-tool bundle in a top-level run: the run has a lazy registry, so a prompt that names
    // the bundle ("job status") or `enable_tools` declares it on the next request (tests/it/lazy_tools_e2e.rs). A
    // `--tools` run has no registry: the listed tools are offered at once, `job` included.
    let top = Env::new().await;
    let tools = top.request_tools(&[], &[]).await;
    assert!(
        !tools.contains(&"job".to_owned()),
        "job is dormant at the top level: {tools:?}"
    );
    assert!(tools.contains(&"read".to_owned()), "{tools:?}");
    let listed = Env::new().await;
    let tools = listed.request_tools(&["--tools", "read,job"], &[]).await;
    assert_eq!(tools, ["read", "job"], "--tools offers the listed tools, job included");
}

#[tokio::test]
async fn job_is_not_offered_when_tools_leaves_it_out() {
    let env = Env::new().await;
    let tools = env.request_tools(&["--tools", "read"], &[]).await;
    assert_eq!(tools, ["read"], "only the listed tool, no job");
}

#[tokio::test]
async fn top_level_keeps_subagent_and_contact_supervisor_dormant_until_loaded() {
    // The subagent bundle (subagent, contact_supervisor) is dormant at the top level: a prompt that names it, or
    // `enable_tools`, declares it (tests/it/lazy_tools_e2e.rs). `job` is dormant too (see the job test above).
    let env = Env::new().await;
    let tools = env.request_tools(&[], &[]).await;
    assert!(!tools.contains(&"subagent".to_owned()), "{tools:?}");
    assert!(!tools.contains(&"contact_supervisor".to_owned()), "{tools:?}");
    assert!(!tools.contains(&"job".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn top_level_keeps_ask_user_question_dormant_until_loaded() {
    // `ask_user_question` rides the `ask_user` bundle: dormant at the top level until a prompt names the bundle, or
    // `enable_tools`/`tool_search` loads it (tests/it/lazy_tools_e2e.rs). It is installed all the same: `--tools`
    // keeps it, and the two child tests below show depth does not change that.
    let env = Env::new().await;
    let tools = env.request_tools(&[], &[]).await;
    assert!(!tools.contains(&"ask_user_question".to_owned()), "{tools:?}");
    // The entry points that load it are eager; the dispatcher for a non-native model is offered too.
    assert!(tools.contains(&"enable_tools".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn ask_user_question_in_tools_is_offered_at_the_top_level() {
    let env = Env::new().await;
    let top = env.request_tools(&["--tools", "read,ask_user_question"], &[]).await;
    assert_eq!(top, ["read", "ask_user_question"]);
}

#[tokio::test]
async fn a_child_is_not_offered_ask_user_question() {
    let env = Env::new().await;
    // Named in `--tools`, which keeps it at the top level: only the depth takes it away here.
    let tools = env
        .request_tools(
            &["--tools", "read,ask_user_question"],
            &[("SPIDAIR_SUBAGENT_DEPTH", "1")],
        )
        .await;
    assert_eq!(tools, ["read"]);
}

#[tokio::test]
async fn a_lead_mode_child_is_not_offered_ask_user_question_either() {
    let env = Env::new().await;
    let cfg = config_file(&env.path("home"), &json!({"subagents": {"mode": "lead"}}));
    let tools = env
        .request_tools(
            &["--tools", "read,ask_user_question"],
            &[("SPIDAIR_SUBAGENT_DEPTH", "2"), ("SPIDAIR_CONFIG", cfg.as_str())],
        )
        .await;
    assert_eq!(tools, ["read"]);
}

#[tokio::test]
async fn child_at_the_simple_limit_offers_contact_supervisor_and_not_subagent() {
    let env = Env::new().await;
    // Simple mode: depth 1 may spawn (a manager); depth 2 is the limit (a worker).
    let tools = env.request_tools(&[], &[("SPIDAIR_SUBAGENT_DEPTH", "2")]).await;
    assert!(tools.contains(&"contact_supervisor".to_owned()), "{tools:?}");
    assert!(!tools.contains(&"subagent".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn lead_mode_child_may_spawn_at_depth_one() {
    let env = Env::new().await;
    let cfg = config_file(&env.path("home"), &json!({"subagents": {"mode": "lead"}}));
    let tools = env
        .request_tools(
            &[],
            &[("SPIDAIR_SUBAGENT_DEPTH", "1"), ("SPIDAIR_CONFIG", cfg.as_str())],
        )
        .await;
    assert!(tools.contains(&"subagent".to_owned()), "{tools:?}");
    assert!(tools.contains(&"contact_supervisor".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn subagent_in_tools_is_accepted_and_offers_nothing_at_the_limit() {
    let env = Env::new().await;
    let tools = env
        .request_tools(&["--tools", "read,subagent"], &[("SPIDAIR_SUBAGENT_DEPTH", "2")])
        .await;
    assert_eq!(
        tools,
        ["read"],
        "subagent is at the limit, contact_supervisor is not listed"
    );
}

#[tokio::test]
async fn subagent_in_tools_is_offered_to_a_process_that_may_spawn() {
    let env = Env::new().await;
    let tools = env.request_tools(&["--tools", "read,subagent"], &[]).await;
    assert_eq!(tools, ["read", "subagent"]);
}

#[test]
fn unknown_name_next_to_engine_names_still_exits_1() {
    let root = tempfile::tempdir().unwrap();
    let agent = root.path().join("agent");
    std::fs::create_dir_all(&agent).unwrap();
    // A provider with a key, so the model resolves; nothing is sent to it (the run never starts).
    let models = json!({"providers": {"mock": {"baseUrl": "http://127.0.0.1:9/v1", "api": "openai-completions",
        "apiKey": DUMMY_KEY, "models": [{"id": "m", "name": "Mock"}]}}});
    std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
    std::fs::write(
        agent.join("settings.json"),
        json!({"defaultProvider": "mock", "defaultModel": "m"}).to_string(),
    )
    .unwrap();
    let mut cmd = StdCommand::new(bin());
    cmd.args(["--mode", "rpc", "--no-session", "--tools", "read,subagent,teleport,job"])
        .env("SPIDAIR_AGENT_DIR", &agent)
        .env("HOME", root.path())
        .isolate_state(root.path())
        .env_remove("SPIDAIR_SUBAGENT_DEPTH")
        .env_remove("SPIDAIR_CONFIG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, Vec::<u8>::new());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unknown tool in --tools: teleport"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
