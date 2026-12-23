//! Sessions whose file was damaged, end to end in a pty against the Anthropic mock: the built binary resumes them, shows
//! their conversation and saves what follows. Unix only (pseudo-terminals).

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use spidair_session::Session;
use spidair_testkit::mock_anthropic::Reply;
use spidair_types::{Message, UserMessage};

use crate::interactive_pty::{Harness, MODEL};
use crate::night_sessions_kill::{complete_lines, the_session_file};

/// A harness whose folder has one session, made by a first run of the binary: `first prompt` and its answer.
fn harness_with_session(then: &[&str]) -> (Harness, PathBuf) {
    let replies = std::iter::once("first answer").chain(then.iter().copied());
    let h = Harness::new(replies.map(|text| Reply::Text(text.into())).collect());
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("first prompt");
    term.wait_for("first answer");
    term.quit();
    let file = the_session_file(&h.agent);
    (h, file)
}

/// How many entry lines of the session file hold `text`.
fn lines_with(file: &Path, text: &str) -> usize {
    complete_lines(file).iter().filter(|line| line.contains(text)).count()
}

#[test]
fn a_large_session_with_a_cut_last_newline_is_resumed_twice_and_keeps_every_entry() {
    let (h, file) = harness_with_session(&["answer after the cut"]);
    let mut session = Session::open(&file).unwrap();
    // Over the size from which a session gets an index, in an entry the model never sees.
    session
        .append_custom("filler", Some("x".repeat(1_200_000).into()))
        .unwrap();
    session
        .append_message(Message::User(UserMessage::new("last before the cut")))
        .unwrap();
    drop(session);
    let len = fs::metadata(&file).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(len - 1)
        .unwrap();

    let mut first = h.spawn(&["-c"]);
    first.wait_for("last before the cut");
    first.quit();
    let mut second = h.spawn(&["-c"]);
    second.wait_for("last before the cut");
    second.type_line("prompt after the cut");
    second.wait_for("answer after the cut");
    second.quit();
    assert_eq!(lines_with(&file, "last before the cut"), 1);
    assert_eq!(lines_with(&file, "prompt after the cut"), 1);
}
