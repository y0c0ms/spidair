//! `spidair --session <id>` in a pseudo-terminal: the session with that id opens and its conversation is on the screen,
//! not the welcome; an id that names no session is an error that leaves no session file behind.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::thread;
use std::time::{Duration, Instant};

use spidair_session::Session;
use spidair_types::{AssistantMessage, ContentBlock, Message, TextContent, UserMessage};

use crate::interactive_pty::Harness;

/// The last answer of the session the test opens: on the screen once it is resumed.
const ANSWER: &str = "the last answer of the session opened by id";

/// Writes a session of the harness's working dir with a prompt and [`ANSWER`], and returns its id.
fn write_session(h: &Harness) -> String {
    let folder = h.cwd.to_string_lossy().trim_start_matches('/').replace('/', "-");
    let dir = h.agent.join("sessions").join(format!("--{folder}--"));
    let mut session = Session::create(&dir, &h.cwd).unwrap();
    session
        .append_message(Message::User(UserMessage::new(
            "the prompt of the session opened by id",
        )))
        .unwrap();
    session
        .append_message(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::Text(TextContent {
                text: ANSWER.into(),
                ..TextContent::default()
            })],
            provider: "anthropic".into(),
            model: crate::interactive_pty::MODEL.into(),
            ..AssistantMessage::default()
        }))
        .unwrap();
    session.id().to_owned()
}

#[test]
fn session_id_opens_that_session_not_the_welcome() {
    let h = Harness::new(Vec::new());
    let id = write_session(&h);
    let term = h.spawn(&["--session", &id]);
    term.wait_for(ANSWER);
    assert!(
        !term.screen().contains("Resume"),
        "the welcome is on the screen:\n{}",
        term.screen()
    );
}

#[test]
fn an_unknown_session_id_exits_with_an_error_and_creates_no_session() {
    let h = Harness::new(Vec::new());
    write_session(&h);
    let unknown = "00000000-0000-4000-8000-000000000000";
    let mut term = h.spawn(&["--session", unknown]);
    let deadline = Instant::now() + Duration::from_secs(15);
    while term.is_running() {
        assert!(Instant::now() < deadline, "still running:\n{}", term.screen());
        thread::sleep(Duration::from_millis(20));
    }
    assert_ne!(term.exit_code(), Some(0), "an unknown id exits non-zero");
    assert!(
        term.raw().contains(&format!("no session with id {unknown}")),
        "{}",
        term.raw()
    );
    let folder = h.cwd.to_string_lossy().trim_start_matches('/').replace('/', "-");
    let dir = h.agent.join("sessions").join(format!("--{folder}--"));
    // Session files only: the open session also keeps its `.lock` sidecar in the folder.
    let files = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        })
        .count();
    assert_eq!(files, 1, "only the session written by the test exists");
}
