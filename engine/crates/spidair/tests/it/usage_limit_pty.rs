//! A model request that is refused because a usage window is used up (429 with a reset), or refused outright (403), on
//! the real binary: the turn waits, says why and until when, and goes on by itself. In a pty (the interactive session),
//! in print mode, and in a subagent.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::interactive_pty::{ESC, Harness, MODEL, binary};
use crate::support::IsolateState;
use crate::support::mock::{Reply, role, tool_results, turns, user_text};

/// The model a spawn names (`provider/id`); the harness marks it for subagents.
const CHILD_MODEL: &str = "anthropic/claude-sonnet-4-5";
const LIMIT_BODY: &str = r#"{"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit."}}"#;
const REVOKED_BODY: &str =
    r#"{"type":"error","error":{"type":"permission_error","message":"This API key was revoked by its owner."}}"#;

fn now_secs() -> u64 {
    spidair_types::ids::now_ms() / 1000
}

/// Anthropic's refusal of a request whose 5-hour window is used up until `reset` (epoch seconds).
fn used_up(reset: u64) -> Reply {
    let headers = [
        ("anthropic-ratelimit-unified-status", "rejected".to_owned()),
        (
            "anthropic-ratelimit-unified-representative-claim",
            "five_hour".to_owned(),
        ),
        ("anthropic-ratelimit-unified-reset", reset.to_string()),
        ("anthropic-ratelimit-unified-5h-reset", reset.to_string()),
        ("anthropic-ratelimit-unified-7d-reset", (reset + 300_000).to_string()),
        ("retry-after", reset.saturating_sub(now_secs()).to_string()),
    ];
    Reply::Refusal {
        status: 429,
        headers: headers.map(|(name, value)| (name.to_owned(), value)).to_vec(),
        body: LIMIT_BODY.to_owned(),
    }
}

fn revoked() -> Reply {
    Reply::Refusal {
        status: 403,
        headers: Vec::new(),
        body: REVOKED_BODY.to_owned(),
    }
}

/// Answers the first `n` calls with `refusal`, and the later ones with `then`.
fn refuse_first(
    n: usize,
    refusal: impl Fn() -> Reply + Send + Sync + 'static,
    then: impl Fn(&Value) -> Reply + Send + Sync + 'static,
) -> impl Fn(&Value) -> Reply + Send + Sync + 'static {
    let calls = Arc::new(AtomicUsize::new(0));
    move |body| {
        if calls.fetch_add(1, Ordering::SeqCst) < n {
            refusal()
        } else {
            then(body)
        }
    }
}

/// A provider that refuses until the test opens it: what is on the screen meanwhile does not depend on the machine's speed.
#[derive(Clone, Default)]
struct Gate(Arc<AtomicBool>);

impl Gate {
    fn open(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_open(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The limit comes in the middle of a tool loop: the notice says until when, the message typed meanwhile is queued and
/// not lost, and after the reset the same request is sent and the turn goes on without a key.
#[test]
fn a_tool_loop_that_hits_the_usage_limit_waits_and_goes_on_by_itself() {
    let harness = Harness::new(Vec::new());
    let gate = Gate::default();
    let provider = gate.clone();
    let mock = harness.route(move |body| {
        if user_text(body).contains("typed while waiting") {
            return Reply::Text("GOT THE NOTE".to_owned());
        }
        if turns(body) == 0 {
            return Reply::ToolUse {
                name: "bash".into(),
                input: json!({"command": "echo loop-step"}),
            };
        }
        if !provider.is_open() {
            return used_up(now_secs() + 4);
        }
        Reply::Text("THE TURN WENT ON".to_owned())
    });
    let mut term = harness.spawn(&["--approve", "yolo"]);
    term.wait_for(MODEL);
    term.type_line("run the loop");
    term.wait_for("5-hour usage limit reached. Waiting until ");
    term.wait_for("Esc stops waiting;");
    term.wait_for("5-hour usage limit · resumes ");
    term.type_line("typed while waiting");
    term.wait_for("Steering: typed while waiting");
    term.wait_for("sent when the wait ends");
    // No key from here on.
    gate.open();
    term.wait_for("THE TURN WENT ON");
    term.wait_for("The turn continued.");
    term.wait_for("GOT THE NOTE");
    let requests = mock.requests();
    let (noted, waited) = requests[1..].split_last().unwrap();
    assert!(waited.len() >= 2, "a refusal and the try that passed");
    assert!(
        waited.iter().all(|request| *request == waited[0]),
        "the request after the wait is the refused one"
    );
    assert_eq!(tool_results(&waited[0]).len(), 1, "the tool loop kept its result");
    assert!(user_text(noted).contains("typed while waiting"));
    let screen = term.screen();
    assert!(!screen.contains("Error"), "the limit is no error:\n{screen}");
    term.quit();
}

/// One Esc ends the wait, also with text in the editor; the message queued meanwhile comes back to the editor.
#[test]
fn one_esc_ends_the_wait_and_gives_the_typed_message_back() {
    let harness = Harness::new(Vec::new());
    let mock = harness.route(|_| used_up(now_secs() + 7200));
    let mut term = harness.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("5-hour usage limit reached.");
    term.type_line("queued words");
    term.wait_for("Steering: queued words");
    term.send(b"draft words");
    term.wait_for("draft words");
    term.send(ESC);
    term.wait_for("of waiting for the 5-hour usage limit.");
    term.wait_until_gone("Steering: queued words");
    term.wait_until_gone("resumes ");
    let screen = term.screen();
    assert!(
        screen.contains("queued words") && screen.contains("draft words"),
        "both texts are in the editor:\n{screen}"
    );
    thread::sleep(Duration::from_secs(1));
    assert_eq!(mock.requests().len(), 1, "nothing was sent after the Esc");
    assert!(term.is_running());
}

/// A 403 shows the provider's own message, with the next try, and the turn goes on when the provider takes it back.
#[test]
fn a_403_shows_the_providers_message_and_is_tried_again() {
    let harness = Harness::new(Vec::new());
    let gate = Gate::default();
    let provider = gate.clone();
    let mock = harness.route(move |_| {
        if provider.is_open() {
            Reply::Text("LET IN AGAIN".to_owned())
        } else {
            revoked()
        }
    });
    let mut term = harness.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("hello");
    term.wait_for("The provider refused the request (403): This API key was revoked by its owner.");
    term.wait_for("Trying again at ");
    term.wait_for("refused (403) · next try ");
    gate.open();
    term.wait_within("LET IN AGAIN", Duration::from_secs(60));
    let requests = mock.requests();
    assert!(requests.len() >= 2);
    assert!(requests.iter().all(|request| *request == requests[0]));
    term.quit();
}

/// `spidair -p` on `prompt` against the mock of `harness`.
fn print_run(harness: &Harness, prompt: &str) -> Output {
    let home = harness.cwd.parent().unwrap().join("home");
    Command::new(binary())
        .args(["-p", prompt])
        .current_dir(&harness.cwd)
        .isolate_state(&home)
        .env("SPIDAIR_AGENT_DIR", &harness.agent)
        .env("HOME", &home)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .output()
        .unwrap()
}

#[test]
fn a_print_run_waits_for_the_reset_and_says_so_on_stderr() {
    let harness = Harness::new(Vec::new());
    let reset = now_secs() + 4;
    let mock = harness.route(refuse_first(
        1,
        move || used_up(reset),
        |_| Reply::Text("printed".to_owned()),
    ));
    let out = print_run(&harness, "hello");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "printed");
    assert!(err.contains("5-hour usage limit reached. Waiting until "), "{err}");
    assert!(err.contains("Ctrl+C stops waiting;"), "{err}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
}

/// With the wait switched off, a used-up window fails the run at once, as before.
#[test]
fn a_print_run_with_the_wait_off_fails_at_once() {
    let harness = Harness::new(Vec::new());
    let settings =
        json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "retry": {"waitForUsageReset": false}});
    std::fs::write(harness.agent.join("settings.json"), settings.to_string()).unwrap();
    let mock = harness.route(|_| used_up(now_secs() + 7200));
    let out = print_run(&harness, "hello");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("Server requested"), "{err}");
    assert!(!err.contains("Waiting until"), "{err}");
    assert_eq!(mock.requests().len(), 1);
}

/// A subagent whose request hits the limit waits in its own process; its owner's screen says so, and the result comes
/// when the child goes on.
#[test]
fn a_subagent_waits_for_the_reset_and_its_owner_sees_it() {
    let harness = Harness::new(Vec::new());
    let gate = Gate::default();
    let provider = gate.clone();
    harness.route(move |body| match (role(body).as_str(), turns(body)) {
        ("manager", 0) => Reply::ToolUse {
            name: "use_tool".into(),
            input: json!({"name": "subagent", "arguments": {
                "model": CHILD_MODEL, "thinking": "off", "task": "child say one word"}}),
        },
        // The call returns at once; the child's word comes back as a job result.
        ("manager", _) if !user_text(body).contains("CHILD-WORD") => Reply::Text("MANAGER-WAITING".to_owned()),
        ("manager", _) => Reply::Text("MANAGER-DONE true".to_owned()),
        _ if !provider.is_open() => used_up(now_secs() + 4),
        _ => Reply::Text("CHILD-WORD".to_owned()),
    });
    let mut term = harness.spawn(&["--approve", "yolo"]);
    term.wait_for(MODEL);
    term.type_line("manager delegate this to a subagent");
    term.wait_for("waiting: 5-hour usage limit");
    gate.open();
    term.wait_for("MANAGER-DONE true");
    term.quit();
}
