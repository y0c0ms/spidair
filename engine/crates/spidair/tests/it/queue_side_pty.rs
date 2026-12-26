//! Issue y0c0ms/spidair-private#61 on the real binary: with the side panel open, the queued `Follow-up:` lines and the hint above
//! the prompt are wrapped at the main view's width and drawn in the main column only. No queue text is drawn in the panel's
//! columns.
//!
//! The manager's first request spawns a child that holds (the side panel shows the running run), and its second request
//! holds, so the turn stays active while three long messages are queued with Alt+Enter. Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::interactive_pty::{COLS, Dirs, MODEL, ROWS, Term, init_repo, spawn_term};
use crate::support::mock::{Mock, Reply, role, turns};

/// The model a spawn names; the models.json of the test marks it for subagents.
const CHILD_MODEL: &str = "anthropic/claude-sonnet-4-5";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The operator's prompt: it names the dormant `subagent` bundle (`spidair-lazy`'s trigger).
const MANAGER_PROMPT: &str = "manager delegate this to a subagent";
/// Alt+Enter: the prompt's text is queued as a follow-up while the agent runs.
const ALT_ENTER: &[u8] = b"\x1b\r";
/// How long the test waits for a thing that should happen at once before it gives up.
const DELIVERY: Duration = Duration::from_secs(30);

/// The manager's script: it starts the child, then holds its turn so the queue stays on screen.
fn route(body: &Value) -> Reply {
    match role(body).as_str() {
        "manager" if turns(body) == 0 => Reply::ToolUse {
            name: "use_tool".into(),
            input: json!({"name": "subagent", "arguments": {
                "model": CHILD_MODEL, "thinking": "off", "task": "child hold the panel"}}),
        },
        "manager" | "child" => Reply::Hold,
        other => Reply::Error {
            status: 400,
            body: format!("unrouted request for role {other:?}"),
        },
    }
}

/// A started `spidair` in a pty over its own home, agent dir and repository, answered by the role mock.
struct Setup {
    _root: tempfile::TempDir,
    cwd: PathBuf,
    agent: PathBuf,
    home: PathBuf,
    mock: Mock,
    _runtime: tokio::runtime::Runtime,
}

impl Setup {
    fn new() -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(Mock::start(route));
        let root = tempfile::Builder::new().prefix("queue-side-pty").tempdir().unwrap();
        let (home, agent, cwd) = (
            root.path().join("home"),
            root.path().join("agent"),
            root.path().join("cwd"),
        );
        for dir in [&home, &agent, &cwd] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let cwd = cwd.canonicalize().unwrap();
        let models = json!({"providers": {"anthropic": {
            "baseUrl": mock.base_url(), "apiKey": DUMMY_KEY,
            "modelOverrides": {MODEL: {"subagent": true}}}}});
        std::fs::write(agent.join("models.json"), models.to_string()).unwrap();
        let settings =
            json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "workspaceBrief": {"enabled": false}});
        std::fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        init_repo(&cwd);
        Self {
            _root: root,
            cwd,
            agent,
            home,
            mock,
            _runtime: runtime,
        }
    }

    fn spawn(&self) -> Term {
        let dirs = Dirs {
            home: &self.home,
            agent: &self.agent,
            cwd: &self.cwd,
        };
        spawn_term(&dirs, &[], &[], COLS, ROWS)
    }
}

/// Waits until the mock has seen a request from the child, so the side panel has its run.
fn wait_for_child(setup: &Setup) {
    let deadline = Instant::now() + DELIVERY;
    while !setup.mock.requests().iter().any(|b| role(b) == "child") {
        assert!(Instant::now() < deadline, "the child never started");
        thread::sleep(Duration::from_millis(50));
    }
}

/// The screen's column of the side panel's divider, from its top row.
fn divider_column(screen: &str) -> usize {
    screen
        .lines()
        .find_map(|line| line.chars().position(|c| matches!(c, '║' | '┃')))
        .unwrap()
}

/// With the side panel open and three long follow-ups queued, the queue lines and their hint stay left of the divider.
#[test]
fn queued_follow_ups_stay_left_of_the_side_panel() {
    let setup = Setup::new();
    let mut term = setup.spawn();
    term.wait_for(MODEL);
    term.type_line(MANAGER_PROMPT);
    wait_for_child(&setup);
    thread::sleep(Duration::from_millis(500));
    for n in 1..=3 {
        term.send(format!("follow-up number {n} {}", "word ".repeat(30)).as_bytes());
        term.send(ALT_ENTER);
        thread::sleep(Duration::from_millis(200));
    }
    term.wait_for("Follow-up: follow-up number 1");
    let screen = term.screen();
    let divider = divider_column(&screen);
    for (y, line) in screen.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let beside: String = chars.iter().skip(divider).collect();
        assert!(
            !beside.contains("Follow-up")
                && !beside.contains("to edit all queued")
                && !beside.contains("follow-up number"),
            "row {y} draws the queue beside the side panel (divider at {divider}):\n{screen}"
        );
    }
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}
