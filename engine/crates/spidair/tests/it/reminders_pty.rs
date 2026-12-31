//! The reminders on the real binary: the operator adds one in the Todo tab, then the model reads and checks it off with
//! the `reminders` tool. The tool comes in as a tool change of the conversation: the fixed tool list and every message
//! sent before stay as they were, so nothing of the cached prompt is read again.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::conversation_switch_pty::{assert_continues, native_tool_changes};
use crate::interactive_pty::{Harness, MODEL, Term, wait_for_requests};

fn call(id: &str, name: &str, input: Value, then: &str) -> Reply {
    Reply::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        then_text: then.into(),
    }
}

fn turn(term: &mut Term, prompt: &str, answer: &str) {
    term.type_line(prompt);
    term.wait_for(answer);
    term.wait_settled(Duration::from_millis(400));
}

fn saved(h: &Harness) -> Vec<(String, bool)> {
    let text = fs::read_to_string(h.agent.join("reminders.json")).unwrap();
    let list: Value = serde_json::from_str(&text).unwrap();
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["text"].as_str().unwrap().to_owned(),
                r["done"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

#[test]
fn the_model_reads_and_checks_off_the_operators_reminder_without_rewriting_the_prompt() {
    let h = Harness::new(vec![
        call(
            "toolu_plan",
            "todo",
            json!({"action": "set", "items": [{"text": "Read the reminders", "status": "in_progress"}, {"text": "Do what they ask"}]}),
            "planned",
        ),
        call("toolu_list", "reminders", json!({"action": "list"}), "you have one"),
        call(
            "toolu_done",
            "reminders",
            json!({"action": "done", "id": 1}),
            "ticked it",
        ),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 150, 40);
    term.wait_for(MODEL);

    // The operator's own: ctrl+n from the prompt, the text, enter, and esc back to the prompt.
    term.send(b"\x0e");
    term.wait_for("no reminders yet");
    term.send(b"buy milk\r");
    term.wait_for("1 open");
    term.send(b"\r");
    term.wait_for("+ add a reminder");
    term.send(b"\x1b");
    term.wait_settled(Duration::from_millis(400));
    assert_eq!(saved(&h), [("buy milk".to_owned(), false)]);

    turn(&mut term, "plan the morning", "planned");
    turn(&mut term, "what is on my reminders?", "you have one");
    turn(&mut term, "tick it off", "ticked it");
    term.wait_for("1 done");
    assert_eq!(saved(&h), [("buy milk".to_owned(), true)]);
    if let Some(dump) = std::env::var_os("REMINDERS_PTY_DUMP") {
        fs::write(dump, term.raw()).unwrap();
    }

    let requests = wait_for_requests(&h.mock, 6);
    let (before, loaded, result) = (&requests[1], &requests[2], &requests[3]);
    assert!(
        !before.to_string().contains("\"reminders\""),
        "nothing declares the tool before it is asked for"
    );
    assert!(
        loaded.to_string().contains("tool_addition"),
        "the tool comes as a tool change: {loaded}"
    );
    assert_continues(before, loaded);
    assert_continues(loaded, result);
    assert_continues(result, &requests[5]);
    assert!(
        result.to_string().contains("[ ] #1 buy milk"),
        "the model reads the list: {result}"
    );
    assert!(requests[5].to_string().contains("Checked off: [x] #1 buy milk"));
    term.quit();
}
