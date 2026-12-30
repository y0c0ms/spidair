//! Issue y0c0ms/spidair-private#12 on the real binary: a message the operator queues while the parent's `subagent` reply is
//! waiting, and the Esc that sends it.
//!
//! The mock routes by role (the first word of each conversation's first user message). The manager delegates a question
//! to a child, then replies to it, and the child's answer to that reply never comes (`Reply::Hold`: open until the child
//! is stopped). With `one_slot`, a second run holds the only active-run slot, so the reply waits for a slot first.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::interactive_pty::{COLS, Dirs, MODEL, ROWS, Term, init_repo, spawn_term};
use crate::support::mock::{Mock, Reply, role, run_ids, tool_results, turns, user_text};

/// The reply the child is asked to answer slowly.
const SLOW_ANSWER: &str = "slow answer";
/// What the operator types while the reply waits.
const QUEUED: &str = "queued note for the manager";
/// The model a spawn names (`provider/id`); the models.json of the test marks it for subagents.
const CHILD_MODEL: &str = "anthropic/claude-sonnet-4-5";
/// The key of the models.json provider. Not a secret: the mock does not check it.
const DUMMY_KEY: &str = "mock-key-not-a-secret";
/// The operator's prompt: it names the dormant `subagent` bundle (`spidair-lazy`'s trigger), so the parent can call it.
const MANAGER_PROMPT: &str = "manager delegate this to a subagent";
/// How long the test waits for a message to reach the model.
const DELIVERY: Duration = Duration::from_secs(30);

/// The run id of the waiting child in a foreground result (`### run-x delegate waiting`).
fn waiting_id(result: &str) -> String {
    result
        .lines()
        .find(|l| l.starts_with("### ") && l.contains(" waiting"))
        .and_then(|l| run_ids(l).into_iter().next())
        .unwrap_or_default()
}

/// The manager's call of the `subagent` tool, through `use_tool` (the parent runs in dispatcher mode, where the dormant
/// bundle is called that way).
fn dispatch(arguments: &Value) -> Reply {
    Reply::ToolUse {
        name: "use_tool".into(),
        input: json!({"name": "subagent", "arguments": arguments}),
    }
}

/// The manager's script. With `one_slot`, a second run takes the only active-run slot after the question, so the reply
/// has to wait for a slot before the child gets its answer.
fn route(body: &Value, one_slot: bool) -> Reply {
    if user_text(body).contains(QUEUED) {
        return Reply::Text("GOT-QUEUED: the note arrived".to_owned());
    }
    match role(body).as_str() {
        "manager" => {
            // The question comes back as a job result (the child's first call is async); the manager's calls are told
            // apart by the receipts it has seen: ask (1), then with one slot the hold (2), then the reply.
            let seen = user_text(body);
            let receipts = tool_results(body).iter().filter(|r| r.starts_with("Started")).count();
            let question = waiting_id(&seen);
            let before_reply = if one_slot { 2 } else { 1 };
            match receipts {
                0 => dispatch(
                    &json!({"model": CHILD_MODEL, "thinking": "off", "task": "child ask the manager one question"}),
                ),
                1 if one_slot && !question.is_empty() => {
                    dispatch(&json!({"model": CHILD_MODEL, "thinking": "off", "task": "child hold the slot"}))
                }
                n if n == before_reply && !question.is_empty() => {
                    dispatch(&json!({"action": "reply", "id": question, "message": SLOW_ANSWER}))
                }
                _ => Reply::Text("MANAGER-WAITING: the child is still working".to_owned()),
            }
        }
        "child" => {
            if user_text(body).contains(SLOW_ANSWER) || user_text(body).contains("child hold") {
                Reply::Hold
            } else if turns(body) == 0 {
                Reply::ToolUse {
                    name: "contact_supervisor".into(),
                    input: json!({"reason": "need_decision", "message": "child question: which branch?"}),
                }
            } else {
                Reply::Text("child idle".to_owned())
            }
        }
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
    config: PathBuf,
    mock: Mock,
    _runtime: tokio::runtime::Runtime,
}

impl Setup {
    fn new(one_slot: bool) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mock = runtime.block_on(Mock::start(move |body| route(body, one_slot)));
        let root = tempfile::Builder::new().prefix("steer-queue-pty").tempdir().unwrap();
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
        // One active-run slot when `one_slot`; the default (four) otherwise.
        let subagents = if one_slot {
            json!({"maxActiveRuns": 1})
        } else {
            json!({})
        };
        let config = root.path().join("spidair.config.json");
        std::fs::write(&config, json!({"subagents": subagents}).to_string()).unwrap();
        init_repo(&cwd);
        Self {
            _root: root,
            cwd,
            agent,
            home,
            config,
            mock,
            _runtime: runtime,
        }
    }

    fn spawn(&self) -> Term {
        let config = self.config.to_str().unwrap();
        let dirs = Dirs {
            home: &self.home,
            agent: &self.agent,
            cwd: &self.cwd,
        };
        spawn_term(&dirs, &[], &[("SPIDAIR_CONFIG", config)], COLS, ROWS)
    }
}

/// Waits until the mock has seen a request `wanted` selects, or fails with the screen.
fn wait_until(setup: &Setup, term: &Term, what: &str, wanted: impl Fn(&Value) -> bool) {
    let deadline = Instant::now() + DELIVERY;
    while !setup.mock.requests().iter().any(&wanted) {
        assert!(
            Instant::now() < deadline,
            "{what} did not reach the model within {DELIVERY:?}.\nscreen:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// [`wait_until`] for a message the conversation holds.
fn wait_for_request(setup: &Setup, term: &Term, what: &str, wanted: &str) {
    wait_until(setup, term, &format!("{what} ({wanted:?})"), |b| {
        user_text(b).contains(wanted)
    });
}

/// Starts the manager and waits until its reply is in flight: with one slot, the reply is on screen and waits for the
/// slot the held run has; otherwise the child is answering slowly.
fn start_reply(setup: &Setup, term: &mut Term, one_slot: bool) {
    term.wait_for(MODEL);
    term.type_line(MANAGER_PROMPT);
    if one_slot {
        wait_for_request(setup, term, "the run that holds the slot", "child hold the slot");
        // The reply's receipt is the parent's third: the reply is sent in its job, and it waits for a slot.
        wait_until(setup, term, "the parent's reply", |b| {
            role(b) == "manager" && tool_results(b).iter().filter(|r| r.starts_with("Started")).count() == 3
        });
        thread::sleep(Duration::from_millis(500));
    } else {
        wait_for_request(setup, term, "the slow reply", SLOW_ANSWER);
    }
}

/// A message queued while the reply waits reaches the model without an Esc: the steer is delivered at the next batch
/// boundary, and a reply that is still waiting does not hold it back.
#[test]
fn a_message_queued_while_a_reply_waits_for_a_slot_is_delivered_without_an_esc() {
    let setup = Setup::new(true);
    let mut term = setup.spawn();
    start_reply(&setup, &mut term, true);
    term.type_line(QUEUED);
    wait_for_request(&setup, &term, "the queued message", QUEUED);
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}

/// A reply that waits for a slot does not hold the manager's turn: the reply's receipt ends it, so nothing is queued, and a
/// message the operator sends goes out at once as a run of its own. An Esc with nothing to stop does no harm.
#[test]
fn a_message_sent_while_a_reply_waits_for_a_slot_is_delivered_at_once() {
    let setup = Setup::new(true);
    let mut term = setup.spawn();
    start_reply(&setup, &mut term, true);
    let sent = Instant::now();
    term.type_line(QUEUED);
    let deadline = sent + Duration::from_secs(5);
    while !setup.mock.requests().iter().any(|b| user_text(b).contains(QUEUED)) {
        assert!(
            Instant::now() < deadline,
            "the message did not reach the model at once:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(20));
    }
    term.send(b"\x1b");
    thread::sleep(Duration::from_millis(150));
    term.send(b"\x1b");
    thread::sleep(Duration::from_millis(300));
    assert!(
        !term.raw().contains("panicked"),
        "a panic after the Esc:\n{}",
        term.screen()
    );
}

/// Regression guard: with the default slots, a message queued during a slow reply is delivered without an Esc.
#[test]
fn a_message_queued_during_a_slow_reply_is_delivered_without_an_esc() {
    let setup = Setup::new(false);
    let mut term = setup.spawn();
    start_reply(&setup, &mut term, false);
    term.type_line(QUEUED);
    wait_for_request(&setup, &term, "the queued message", QUEUED);
    assert!(term.is_running(), "the app exited:\n{}", term.screen());
}
