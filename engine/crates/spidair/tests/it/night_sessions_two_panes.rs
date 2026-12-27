//! Night 2026-12-13 (track C): two processes on one session file (two panes resuming the same session).
//!
//! Pane A starts a session and a turn. Pane B resumes the same file and takes a turn: it must show A's turn, and the
//! file must hold both turns, each entry once, every line a JSON object, with every id unique. Pane A then takes a
//! second turn, and its file still holds every entry it wrote. Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::collections::HashSet;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, user_texts};
use crate::night_sessions_kill::{complete_lines, request_with, the_session_file, wait_for_file};

/// The ids of the entries of the session file (not its header), one per entry line; panics on a duplicate.
fn entry_ids(lines: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for line in lines {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        if value["type"] == "session" {
            continue;
        }
        let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        assert!(seen.insert(id.to_owned()), "entry {id} is in the file twice");
        ids.push(id.to_owned());
    }
    ids
}

#[test]
fn two_panes_on_one_session_file_keep_every_entry() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("reply from a".into()),
        Reply::Text("reply from b".into()),
        Reply::Text("second from a".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    let file_arg = file.to_str().unwrap();

    let mut a = h.spawn(&["--session", file_arg]);
    a.wait_for("seeded answer");
    a.type_line("prompt from a");
    a.wait_for("reply from a");
    request_with(&h, "prompt from a");

    let mut b = h.spawn(&["--session", file_arg]);
    b.wait_for("reply from a");
    b.type_line("prompt from b");
    b.wait_for("reply from b");
    let body = request_with(&h, "prompt from b");
    assert!(
        user_texts(&body).iter().any(|t| t.contains("prompt from a")),
        "pane B's request lacks pane A's prompt"
    );

    let lines = complete_lines(&file);
    let ids = entry_ids(&lines);
    assert!(ids.len() >= 4, "the file holds {} entries", ids.len());
    for text in ["prompt from a", "reply from a", "prompt from b", "reply from b"] {
        let count = lines.iter().filter(|l| l.contains(text)).count();
        assert_eq!(count, 1, "{text:?} is in the file {count} times");
    }
    // Pane A's own context does not hold pane B's turn: its next request is a different conversation from B's (a
    // bust the panes make, declared to the mock). It must still be a valid request, and the file keeps A's entry.
    h.mock.expect_bust("another pane's turn");
    a.type_line("prompt from a again");
    a.wait_for("second from a");
    let body = request_with(&h, "prompt from a again");
    spidair_testkit::request_shape::check(&body).unwrap();
    let lines = complete_lines(&file);
    let ids = entry_ids(&lines);
    assert!(
        ids.len() >= 6,
        "the file holds {} entries after pane A's second turn",
        ids.len()
    );
    for text in ["prompt from a again", "second from a"] {
        assert_eq!(
            lines.iter().filter(|l| l.contains(text)).count(),
            1,
            "{text:?} is not once in the file"
        );
    }
    a.quit();
    b.quit();
}

/// Two panes on one session send their prompts within a few milliseconds of each other (both runs write the file at the
/// same time). Both answers reach their pane, the file holds each prompt and answer once, and reopening the file reads
/// every entry.
#[test]
fn two_panes_prompting_at_once_both_land_in_the_file() {
    let h = Harness::new(vec![
        Reply::Text("seeded answer".into()),
        Reply::Text("simultaneous answer a".into()),
        Reply::Text("simultaneous answer b".into()),
    ]);
    let mut seed = h.spawn(&[]);
    seed.wait_for(MODEL);
    seed.type_line("seed the session");
    seed.wait_for("seeded answer");
    seed.quit();
    let file = the_session_file(&h.agent);
    let file_arg = file.to_str().unwrap();

    let mut a = h.spawn(&["--session", file_arg]);
    a.wait_for("seeded answer");
    let mut b = h.spawn(&["--session", file_arg]);
    b.wait_for("seeded answer");
    // Each pane's request comes from its own context, which does not hold the other pane's turn: a cache bust each pane
    // makes (declared to the mock). The file is the same for both.
    h.mock.expect_bust("pane a's turn");
    h.mock.expect_bust("pane b's turn");
    a.type_line("simultaneous prompt a");
    b.type_line("simultaneous prompt b");
    a.wait_for("simultaneous answer");
    b.wait_for("simultaneous answer");
    // Which pane got which answer is the mock's arrival order; the saver writes each after its pane shows it.
    wait_for_file(&file, "simultaneous answer a");
    wait_for_file(&file, "simultaneous answer b");

    let lines = complete_lines(&file);
    let ids = entry_ids(&lines);
    assert!(ids.len() >= 5, "the file holds {} entries", ids.len());
    for text in [
        "simultaneous prompt a",
        "simultaneous prompt b",
        "simultaneous answer a",
        "simultaneous answer b",
    ] {
        assert_eq!(
            lines.iter().filter(|l| l.contains(text)).count(),
            1,
            "{text:?} is not once in the file"
        );
    }
    let reopened = spidair_session::Session::open(&file).unwrap();
    assert_eq!(reopened.len(), ids.len(), "reopening reads every entry");
    assert!(reopened.build_context().is_ok());
    a.quit();
    b.quit();
}
