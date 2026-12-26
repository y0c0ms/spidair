//! `/afk` typed while the agent works (#24), in a pty against the Anthropic mock. The operator's note reaches the model at
//! the next tool boundary of the working turn, not when the turn ends; and an away prompt still queued when the operator
//! is back is taken back, so it never reads as "the user is away" after they returned.
//!
//! The open todo item is what makes away send its instructions as a message that starts a turn (the only path that used to
//! queue them behind the turn). The first prompt has the model write that item; the second runs a long bash call while the
//! operator types. Unix only (pseudo-terminals).

#![cfg(unix)]

use std::thread;
use std::time::Duration;

use serde_json::json;
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, wait_for_requests};

/// The text the note is typed with: it is what the model must read.
const NOTE: &str = "keep going on the thesis";
/// The text of the model's answer after the bash call: the turn's last request.
const AFTER_SLEEP: &str = "the sleep is over";

/// The script: write the open item in the first turn; in the second, run a bash call that outlasts the operator's typing,
/// then answer.
fn script() -> Vec<Reply> {
    vec![
        Reply::ToolUse {
            id: "toolu_plan".into(),
            name: "todo".into(),
            input: json!({"action": "set", "items": [{"text": "ship the parser fix", "status": "in_progress"}]}),
            then_text: "the plan is in the list".into(),
        },
        Reply::ToolUse {
            id: "toolu_sleep".into(),
            name: "bash".into(),
            input: json!({"command": "sleep 4"}),
            then_text: AFTER_SLEEP.into(),
        },
    ]
}

/// Starts the harness, gets the open item in the list and the second turn's bash call running.
fn start_long_turn(h: &Harness) -> crate::interactive_pty::Term {
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("make the plan");
    term.wait_for("the plan is in the list");
    term.wait_settled(Duration::from_millis(300));
    term.type_line("run the slow check");
    // Requests so far: the plan's two, then the bash call's. The bash call runs while the operator types.
    wait_for_requests(&h.mock, 3);
    term
}

#[test]
fn an_afk_note_typed_during_a_tool_call_reaches_the_next_request() {
    let h = Harness::new(script());
    let mut term = start_long_turn(&h);
    term.type_line(&format!("/afk {NOTE}"));
    // The note is listed in the queue above the editor while the bash call runs.
    term.wait_for(NOTE);

    // The request after the bash call (the fourth) carries the note: at the tool boundary, before the turn ends.
    let requests = wait_for_requests(&h.mock, 4);
    let carried = requests[3].to_string();
    assert!(
        carried.contains(NOTE),
        "the note is in the request after the tool call: {carried}"
    );
}

#[test]
fn an_away_prompt_still_queued_when_the_operator_is_back_is_taken_back() {
    let h = Harness::new(script());
    let mut term = start_long_turn(&h);
    term.type_line(&format!("/afk {NOTE}"));
    // The operator is back before the bash call ends: away is off, and the note has not reached the model yet.
    term.type_line("/afk off");
    // Taken back from the queue as well: the screen no longer lists it.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while term.screen().contains(NOTE) {
        assert!(
            std::time::Instant::now() < deadline,
            "the note is still listed:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(50));
    }

    // The turn goes on with the bash call's answer, and nothing about the user being away is sent after it.
    wait_for_requests(&h.mock, 4);
    thread::sleep(Duration::from_secs(2));
    let requests = h.mock.requests();
    assert_eq!(
        requests.len(),
        4,
        "the turn ends after the bash call's answer: {requests:#?}"
    );
    for body in &requests {
        assert!(
            !body.to_string().contains(NOTE),
            "the withdrawn note was never sent: {body}"
        );
        assert!(
            !body.to_string().contains("The user is away (away mode)"),
            "no away prompt after the operator is back: {body}"
        );
    }
    assert!(
        !term.screen().contains("afk since"),
        "away stays off:\n{}",
        term.screen()
    );
}
