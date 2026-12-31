//! The Todo tab's old questions on the real binary: opening a session closes the question of a run that is gone, `D`
//! and `y` dismiss what still waits, the agent's own waits after its run until the operator answers it in the chat, and
//! the session file holds why each one closed.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_compact::ASK_RECEIPT;
use spidair_session::{CLOSED_CHAT, CLOSED_DISMISSED, CLOSED_RUN_ENDED, InboxItem, ItemKind, RunRef, Session};

use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::interactive_pty::{Harness, MODEL};
use crate::support::mock::{Reply as Turn, tool_results, user_text};

/// Why each question of the session at `path` is closed, by its text.
fn closings(path: &Path) -> Vec<(String, Option<String>)> {
    Session::open(path)
        .unwrap()
        .inbox_items(Some(ItemKind::Question))
        .unwrap()
        .into_iter()
        .filter_map(|item| match item {
            InboxItem::Question(q) => Some((q.text, q.closed)),
            _ => None,
        })
        .collect()
}

#[test]
fn old_questions_close_on_opening_and_capital_d_dismisses_the_rest() {
    let h = Harness::new(Vec::new());
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::create(dir.path(), &h.cwd).unwrap();
    // A session file is written from its first message on.
    session
        .append_message(Message::User(UserMessage::new("go".to_owned())))
        .unwrap();
    let run = RunRef {
        id: "run-00000000".to_owned(),
        agent: "worker".to_owned(),
    };
    session
        .record_run_question(run, "Keep the old cache?".to_owned(), Vec::new(), None, None)
        .unwrap();
    session.record_question("Blocked: first".to_owned()).unwrap();
    session.record_question("Blocked: second".to_owned()).unwrap();
    let path = session.path().to_owned();
    drop(session);

    let mut term = h.spawn_sized(
        &["--session", path.to_str().unwrap()],
        &[("SPIDAIR_GLYPHS", "unicode")],
        150,
        40,
    );
    term.wait_for(MODEL);
    term.send(b"\x1b5");
    term.wait_for("Needs you");
    term.wait_settled(Duration::from_millis(400));
    term.send(b"D");
    term.wait_for("Dismiss all 2?");
    term.send(b"y");
    term.wait_for("Dismissed 2 questions; they are under \"seen\".");
    term.wait_for("seen · 3");

    let closed = |text: &str, why: &str| (text.to_owned(), Some(why.to_owned()));
    assert_eq!(
        closings(&path),
        [
            closed("Keep the old cache?", CLOSED_RUN_ENDED),
            closed("Blocked: first", CLOSED_DISMISSED),
            closed("Blocked: second", CLOSED_DISMISSED),
        ]
    );
}

#[test]
fn an_ask_waits_after_its_run_until_the_operator_answers_in_the_chat() {
    let call = |id: &str, name: &str, input, then: &str| Reply::ToolUse {
        id: id.to_owned(),
        name: name.to_owned(),
        input,
        then_text: then.to_owned(),
    };
    let h = Harness::new(vec![
        call("toolu_ask_1", "ask", json!({"question": "Tabs or spaces?"}), "I asked."),
        call(
            "toolu_answer_1",
            "answer",
            json!({"text": "spaces", "thread_or_message_id": "q-1"}),
            "Noted.",
        ),
    ]);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 150, 40);
    term.wait_for(MODEL);
    term.type_line("set the editor up");
    term.wait_for("I asked.");
    term.send(b"\x1b5");
    // The run is over; the question still waits.
    term.wait_for("Needs you");
    term.send(b"\x1b");
    term.wait_settled(Duration::from_millis(400));
    term.type_line("spaces, please");
    term.wait_for("Noted.");
    term.wait_for("seen · 1");
    assert!(!term.screen().contains("Needs you"), "{}", term.screen());
    term.quit();
    let sessions = h.agent.join("sessions");
    let path = walk(&sessions).expect("the session file");
    assert_eq!(
        closings(&path),
        [("Tabs or spaces?".to_owned(), Some(CLOSED_CHAT.to_owned()))]
    );
}

/// A subagent asks which branch, the agent repeats the question with `ask`, the operator answers in the chat and the
/// agent records that with `answer`. The run reports once it has the answer.
fn asked_twice(body: &Value) -> Turn {
    let sent = user_text(body);
    let results = tool_results(body);
    let child = body["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["name"] == "contact_supervisor"));
    let call = |name: &str, input| Turn::ToolUse {
        name: name.to_owned(),
        input,
    };
    let text = |words: &str| Turn::Text(words.to_owned());
    if child {
        return match () {
            () if sent.contains("take the left one") => text("CHILD-REPORT: went left"),
            () if results.is_empty() => call(
                "contact_supervisor",
                json!({"reason": "need_decision", "message": "CHILD-QUESTION: which branch?"}),
            ),
            () => text("asked"),
        };
    }
    let word = results
        .iter()
        .filter(|r| r.starts_with(ASK_RECEIPT))
        .find_map(|r| r.split('"').find(|part| part.starts_with("q-")));
    match () {
        () if sent.contains("CHILD-REPORT") => text("PARENT-HEARD the report"),
        () if results.iter().any(|r| r.starts_with("Recorded")) => text("PARENT-NOTED"),
        () if sent.contains("the left one please") => call(
            "answer",
            json!({"text": "take the left one", "thread_or_message_id": word}),
        ),
        () if word.is_some() => text("PARENT-ASKED"),
        () if sent.contains("CHILD-QUESTION") => call("ask", json!({"question": "CHILD-QUESTION: which branch?"})),
        () if results.is_empty() => call(
            "use_tool",
            json!({"name": "subagent", "arguments": {
                "task": "pick a branch", "thinking": "off", "model": format!("anthropic/{MODEL}"), "async": true}}),
        ),
        () => text("PARENT-WAITS"),
    }
}

#[test]
fn an_answer_in_the_chat_reaches_the_run_that_asked() {
    let h = Harness::new(Vec::new());
    let _mock = h.route(asked_twice);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 150, 40);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("PARENT-ASKED");
    term.type_line("the left one please");
    term.wait_for("PARENT-HEARD the report");
    term.quit();
    let path = walk(&h.agent.join("sessions")).expect("the session file");
    assert_eq!(
        closings(&path),
        [("CHILD-QUESTION: which branch?".to_owned(), Some(CLOSED_CHAT.to_owned()))]
    );
}

/// The one session file under `dir`.
fn walk(dir: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            walk(&path)
        } else {
            path.extension().is_some_and(|e| e == "jsonl").then_some(path)
        }
    })
}
