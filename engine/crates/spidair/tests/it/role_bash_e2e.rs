//! role-bash end to end: a lead child's `sed -i` is refused by the role gate and its `git status` is allowed. The rpc child
//! is started by the runner, so its tag is the one `command_for` writes; the print child gets the same tag by hand. A
//! worker child keeps bash (its `sed -i` runs). Unix only: the runner's wrapper is `/bin/sh`.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::support::IsolateState;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_subagents::model::{AgentDef, RunStatus, Segment};
use spidair_subagents::runner::{LaunchRequest, Runner};
use spidair_subagents::settings::Settings;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::process::Command;

/// How long any single step may take before the test fails.
const TIMEOUT: Duration = Duration::from_mins(1);
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model.
const MODEL: &str = "claude-sonnet-4-5";
/// Wrapper run as `sh -c WRAPPER <root> <spidair> <child args...>`, as in `rpc_subagent_e2e.rs`.
const WRAPPER: &str = r#"export HOME="$0/home" SPIDAIR_AGENT_DIR="$0/agent"; unset ANTHROPIC_API_KEY ANTHROPIC_OAUTH_TOKEN GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE; bin="$1"; shift; exec "$bin" "$@""#;
/// The tool call ids of the two bash calls in the script.
const SED_TOOL: &str = "toolu_sed";
const GIT_TOOL: &str = "toolu_git";
/// The refusal a lead gets for `sed -i` (the gate's text: rule `program`, then the delegate sentence).
const SED_REFUSED: &str = "bash is restricted for role spidair-lead: program: sed is not an allowed command. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.";
/// The tag the runner puts at the start of a lead's prompt (child.rs `command_for`), and the same for a worker.
const LEAD_TAG: &str = "<active_agent name=\"spidair-lead\"/>\n\nYou lead one area.";
const WORKER_TAG: &str = "<active_agent name=\"spidair-worker\"/>\n\nYou edit files.";

/// Two bash calls, `sed -i` then `git status`. A `ToolUse` reply is followed by its `then_text` and the run ends, so the
/// two calls are two runs: requests 0-1 belong to the first, 2-3 to the second.
fn two_calls() -> Vec<Reply> {
    vec![
        Reply::ToolUse {
            id: SED_TOOL.into(),
            name: "bash".into(),
            input: json!({"command": "sed -i s/a/b/ f"}),
            then_text: "I could not edit it.".into(),
        },
        Reply::ToolUse {
            id: GIT_TOOL.into(),
            name: "bash".into(),
            input: json!({"command": "git status"}),
            then_text: "Status read.".into(),
        },
        Reply::Text("unused".into()),
    ]
}

/// An agent definition with the given name and prompt; everything else is the default.
fn agent(name: &str, prompt: &str) -> AgentDef {
    AgentDef {
        name: name.into(),
        description: "test agent".into(),
        prompt: prompt.into(),
        ..AgentDef::default()
    }
}

/// Temporary directories and the model mock for one test. Removed on drop.
struct Env {
    root: tempfile::TempDir,
    cwd: PathBuf,
    mock: MockAnthropic,
}

impl Env {
    /// Starts the mock with `script`, writes the agent dir (models.json and settings.json pointing at the mock), and a
    /// working dir that is a git repository holding the file `f` with the text `a`.
    async fn new(script: Vec<Reply>) -> Self {
        // Created first: a nextest archive replayed on another machine has no build-host target dir (see tools_e2e).
        let base = std::env::var("CARGO_TARGET_TMPDIR").unwrap_or_else(|_| env!("CARGO_TARGET_TMPDIR").to_owned());
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::Builder::new()
            .prefix("role-bash-e2e")
            .tempdir_in(&base)
            .unwrap();
        let (agent_dir, cwd, home) = (
            root.path().join("agent"),
            root.path().join("cwd"),
            root.path().join("home"),
        );
        for dir in [&agent_dir, &cwd, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(cwd.join("f"), "a").unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        assert!(init.success(), "git init in the test cwd");
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(agent_dir.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent_dir.join("settings.json"), settings.to_string()).unwrap();
        Self { root, cwd, mock }
    }

    /// The text of the file `f` in the working dir.
    fn file(&self) -> String {
        std::fs::read_to_string(self.cwd.join("f")).unwrap()
    }

    /// A runner whose children are this crate's `spidair` binary, run through the wrapper, with `defs` as the agents.
    fn runner(&self, defs: Vec<AgentDef>) -> Arc<Runner> {
        let bin = spidair_bin();
        let child_command = ["/bin/sh", "-c", WRAPPER, path_str(self.root.path()), path_str(&bin)]
            .map(str::to_owned)
            .to_vec();
        let settings = Settings {
            child_command,
            ..Settings::default()
        };
        Runner::new(
            settings,
            defs,
            self.root.path().join("runs"),
            self.root.path().to_path_buf(),
            0,
            None,
        )
    }

    /// Launches `task` as a run of the agent `name` in the working dir and waits for its first segment.
    async fn run_agent(&self, runner: &Arc<Runner>, name: &str, task: &str) -> Segment {
        let req = LaunchRequest {
            agent: Some(name.into()),
            task: task.into(),
            cwd: self.cwd.clone(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let id = runner.launch(req).unwrap();
        tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap()
    }

    /// Runs print mode once with `system_prompt` appended (the tag a child carries) and `prompt`, and asserts it exits
    /// successfully.
    async fn print(&self, system_prompt: &str, prompt: &str) {
        let mut cmd = Command::new(spidair_bin());
        cmd.args(["-p", "--no-session", "--append-system-prompt", system_prompt, prompt])
            .current_dir(&self.cwd)
            .env("SPIDAIR_AGENT_DIR", self.root.path().join("agent"))
            .env("HOME", self.root.path().join("home"))
            .isolate_state(&self.root.path().join("home"))
            .env_remove("SPIDAIR_CONFIG")
            .env_remove("SPIDAIR_SUBAGENT_DEPTH")
            .env_remove("SPIDAIR_SUBAGENT_RUN")
            .env_remove("SPIDAIR_SUBAGENT_BUDGET")
            .env_remove("SPIDAIR_APPROVAL_MODE")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_OAUTH_TOKEN")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let out = tokio::time::timeout(TIMEOUT, cmd.output()).await.unwrap().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "print mode failed: {stderr}");
    }
}

fn spidair_bin() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_spidair")
        .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from)
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The text and `is_error` of the tool result for `tool_use_id` in one request.
fn tool_result(request: &Value, tool_use_id: &str) -> (String, bool) {
    let block = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find(|b| b["type"] == "tool_result" && b["tool_use_id"] == tool_use_id)
        .unwrap_or_else(|| panic!("no tool_result {tool_use_id} in {request}"));
    let text = match &block["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
        other => other.to_string(),
    };
    (text, block["is_error"].as_bool().unwrap_or(false))
}

/// The lead's two calls: `sed -i` refused (the file unchanged), `git status` allowed. `requests` are the mock's
/// requests of the two runs, in order.
fn assert_lead_policy(env: &Env, requests: &[Value]) {
    assert_eq!(requests.len(), 4, "two runs of two requests each");
    let (text, is_error) = tool_result(&requests[1], SED_TOOL);
    assert!(is_error, "sed -i must be refused: {text}");
    assert_eq!(text, SED_REFUSED);
    assert_eq!(env.file(), "a", "the refused sed did not touch the file");
    let (status, is_error) = tool_result(&requests[3], GIT_TOOL);
    assert!(!is_error, "git status must be allowed: {status}");
    assert!(status.contains("On branch"), "git status output: {status}");
    assert_eq!(env.mock.exhausted(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn rpc_lead_child_sed_is_refused_and_git_status_is_allowed() {
    let env = Env::new(two_calls()).await;
    let runner = env.runner(vec![agent("spidair-lead", "You lead one area.")]);
    let first = env.run_agent(&runner, "spidair-lead", "edit f").await;
    assert_eq!(first.status, RunStatus::Done, "{first:?}");
    // The second run of the lead is a conversation of its own: the runner does not carry the first one's messages.
    env.mock.new_session();
    let second = env.run_agent(&runner, "spidair-lead", "check the status").await;
    assert_eq!(second.status, RunStatus::Done, "{second:?}");
    assert_lead_policy(&env, &env.mock.requests());
}

#[tokio::test(flavor = "multi_thread")]
async fn print_mode_lead_tag_sed_is_refused_and_git_status_is_allowed() {
    let env = Env::new(two_calls()).await;
    env.print(LEAD_TAG, "edit f").await;
    // Each print run is its own conversation (--no-session), so the second one starts with a new session.
    env.mock.new_session();
    env.print(LEAD_TAG, "check the status").await;
    assert_lead_policy(&env, &env.mock.requests());
}

#[tokio::test(flavor = "multi_thread")]
async fn print_mode_worker_tag_keeps_sed() {
    let env = Env::new(vec![
        Reply::ToolUse {
            id: SED_TOOL.into(),
            name: "bash".into(),
            input: json!({"command": "sed -i s/a/b/ f"}),
            then_text: "I edited it.".into(),
        },
        Reply::Text("unused".into()),
    ])
    .await;
    env.print(WORKER_TAG, "edit f").await;
    let requests = env.mock.requests();
    let (text, is_error) = tool_result(&requests[1], SED_TOOL);
    assert!(!is_error, "a worker's sed -i runs: {text}");
    assert_eq!(env.file(), "b", "the worker's sed changed the file");
}
