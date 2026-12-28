//! The subagent runner drives a real `spidair --mode rpc` child end to end: spawn, prompt, segment end at
//! `agent_settled`, report text from `agent_end`.
//!
//! The runner is the public [`spidair_subagents::runner::Runner`] (the path the `subagent` tool uses). Its
//! `child_command` is a small `sh` wrapper around this crate's `spidair` binary: `sh` sets `HOME` and
//! `SPIDAIR_AGENT_DIR` for the child and clears the Anthropic key variables, then `exec`s the binary, so the child is
//! the runner's direct process. The wrapper exists because the runner has no environment setting and this crate forbids
//! `unsafe`, which `std::env::set_var` needs in edition 2024. The test process environment is left alone.
//!
//! The provider is the Anthropic mock (`spidair-testkit`), reached through `models.json`. Unix only (the
//! wrapper is `/bin/sh`).

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_subagents::model::{RunStatus, Segment};
use spidair_subagents::runner::{LaunchRequest, Runner};
use spidair_subagents::settings::Settings;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

/// How long any single step of a run may take before the test fails.
pub(super) const TIMEOUT: Duration = Duration::from_mins(1);
/// The mock's answer to the prompt.
const MOCK_TEXT: &str = "hello back";
/// The prompt the runner sends.
const TASK: &str = "hi";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The built-in Anthropic model.
pub(super) const MODEL: &str = "claude-sonnet-4-5";
/// Wrapper run as `sh -c SCRIPT <root> <spidair> <child args...>`: `$0` is the root dir, `$1` the binary.
/// The child runs the interactive profile: these tests check the child's first request as the interactive run sends
/// it (no workspace brief on the task, which a headless child would add). It notes the spawn depth it was given in
/// `child-depth` under the root.
pub(super) const WRAPPER: &str = r#"export HOME="$0/home" SPIDAIR_AGENT_DIR="$0/agent" SPIDAIR_PROFILE=interactive; unset ANTHROPIC_API_KEY ANTHROPIC_OAUTH_TOKEN; echo "${SPIDAIR_SUBAGENT_DEPTH-unset}" > "$0/child-depth"; bin="$1"; shift; exec "$bin" "$@""#;

/// Temporary directories and the runner for one test. Removed on drop.
pub(super) struct Env {
    pub(super) root: tempfile::TempDir,
    pub(super) cwd: PathBuf,
    pub(super) mock: MockAnthropic,
}

impl Env {
    /// Starts the mock with `script` and writes the agent dir (models.json pointing at the mock, settings.json).
    pub(super) async fn new(script: Vec<Reply>) -> Self {
        let root = tempfile::Builder::new().prefix("rpc-subagent-e2e").tempdir().unwrap();
        let (agent, cwd, home) = (
            root.path().join("agent"),
            root.path().join("cwd"),
            root.path().join("home"),
        );
        for dir in [&agent, &cwd, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mock = MockAnthropic::start(script).await;
        let models = json!({"providers": {"anthropic": {"baseUrl": mock.base_url(), "apiKey": DUMMY_KEY}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings = json!({"defaultProvider": "anthropic", "defaultModel": MODEL});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        Self { root, cwd, mock }
    }

    /// A runner at spawn depth `depth` whose children are this crate's `spidair` binary, run through the wrapper.
    pub(super) fn runner(&self, depth: u32) -> Arc<Runner> {
        self.runner_with_slots(depth, 0)
    }

    /// A runner at spawn depth `depth` with at most `max_active_runs` runs working at once (0: no cap).
    pub(super) fn runner_with_slots(&self, depth: u32, max_active_runs: usize) -> Arc<Runner> {
        let bin = std::env::var_os("NEXTEST_BIN_EXE_spidair")
            .map_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_spidair")), PathBuf::from);
        let child_command = ["/bin/sh", "-c", WRAPPER, path_str(self.root.path()), path_str(&bin)]
            .map(str::to_owned)
            .to_vec();
        let settings = Settings {
            child_command,
            max_active_runs,
            ..Settings::default()
        };
        Runner::new(
            settings,
            vec![],
            self.root.path().join("runs"),
            self.root.path().to_path_buf(),
            depth,
            None,
        )
    }

    /// Launches the task "hi" as a delegate run and waits for its first segment.
    pub(super) async fn run_hi(&self, runner: &Arc<Runner>) -> (String, Segment) {
        let req = LaunchRequest {
            agent: None,
            task: TASK.into(),
            cwd: self.cwd.clone(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let id = runner.launch(req).unwrap();
        let segment = tokio::time::timeout(TIMEOUT, runner.wait(&id)).await.unwrap().unwrap();
        (id, segment)
    }
}

fn path_str(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The text of every user message in a request body (plain string or text blocks).
pub(super) fn user_texts(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    messages
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        })
        .collect()
}

/// The event types of a run's `events.jsonl`, in order.
fn event_types(path: &Path) -> Vec<String> {
    let raw = std::fs::read_to_string(path).unwrap();
    raw.lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .map(|v| v["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Children of this process that belong to this test: the run's own child (`run_pids`, from the run's registry record)
/// and any process still carrying this test's root dir in its environment. A zombie has no environment, so its pid must
/// come from `run_pids`. Other tests' children are not counted: the tests of this binary share one process.
/// Linux only: other unixes return nothing (the check is not run there).
#[cfg(target_os = "linux")]
fn leftover_children(root: &Path, run_pids: &[u32]) -> Vec<u32> {
    let me = std::process::id();
    let marker = root.as_os_str().as_encoded_bytes();
    let mut left = vec![];
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(process) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // The command name is in parentheses and may hold spaces: the fields follow the last ')'.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        // Fields after the command name: state, then the parent pid.
        let parent = rest.split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok());
        if parent != Some(me) {
            continue;
        }
        let environ = std::fs::read(entry.path().join("environ")).unwrap_or_default();
        let ours = run_pids.contains(&process) || environ.windows(marker.len()).any(|w| w == marker);
        if ours {
            left.push(process);
        }
    }
    left
}

#[tokio::test]
async fn subagent_run_is_done_with_the_child_report() {
    let env = Env::new(vec![Reply::Text(MOCK_TEXT.into())]).await;
    let runner = env.runner(0);
    let (_id, segment) = env.run_hi(&runner).await;

    assert_eq!(segment.status, RunStatus::Done, "segment: {segment:?}");
    assert!(segment.text.contains(MOCK_TEXT), "report: {:?}", segment.text);
    let requests = env.mock.requests();
    assert_eq!(requests.len(), 1, "one model request for one prompt");
    assert_eq!(user_texts(&requests[0]), [TASK], "the request carries the prompt");
    assert_eq!(env.mock.exhausted(), 0);
}

#[tokio::test]
async fn subagent_child_events_end_at_settled_and_the_child_is_reaped() {
    let env = Env::new(vec![Reply::Text(MOCK_TEXT.into())]).await;
    let runner = env.runner(0);
    let (id, segment) = env.run_hi(&runner).await;
    assert_eq!(segment.status, RunStatus::Done);

    // The raw stdout of the child, as the runner keeps it.
    let types = event_types(&runner.registry().events_path(&id));
    println!("child events: {}", types.join(" "));
    let settled = types.iter().position(|t| t == "agent_settled");
    let end = types.iter().position(|t| t == "agent_end");
    assert!(settled.is_some(), "agent_settled in {types:?}");
    assert!(
        end.is_some_and(|e| e < settled.unwrap()),
        "agent_end before agent_settled in {types:?}"
    );
    // The reply to the prompt (`response`) is the only event that may follow the segment end.
    let after: Vec<&str> = types[settled.unwrap() + 1..].iter().map(String::as_str).collect();
    assert!(
        after.iter().all(|t| *t == "response"),
        "events after the segment end: {after:?}"
    );
    assert!(
        !types.iter().any(|t| t == "extension_ui_request"),
        "no dialog from a child: {types:?}"
    );

    // The runner stops the child before it publishes the final segment, so it has exited and been reaped.
    #[cfg(target_os = "linux")]
    {
        let run_pids: Vec<u32> = runner.registry().get(&id).and_then(|n| n.pid).into_iter().collect();
        assert!(!run_pids.is_empty(), "the run recorded its child pid");
        assert_eq!(
            leftover_children(env.root.path(), &run_pids),
            Vec::<u32>::new(),
            "child left running or a zombie"
        );
    }
}

#[tokio::test]
async fn subagent_child_starts_with_the_depth_env() {
    let env = Env::new(vec![Reply::Text(MOCK_TEXT.into())]).await;
    // A runner at depth 1 gives its children SPIDAIR_SUBAGENT_DEPTH=2.
    let runner = env.runner(1);
    let (_id, segment) = env.run_hi(&runner).await;
    assert_eq!(segment.status, RunStatus::Done, "segment: {segment:?}");
    assert!(segment.text.contains(MOCK_TEXT));
    let depth = std::fs::read_to_string(env.root.path().join("child-depth")).unwrap();
    assert_eq!(depth, "2\n", "the child's spawn depth");
}
