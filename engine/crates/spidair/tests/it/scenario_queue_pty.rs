//! Scenario group 4: five messages queued while a reply streams, then Esc twice (the abort). Afterwards every queued
//! message is either still shown as queued or was sent to the model, exactly once. None is lost, none is duplicated,
//! and the app is alive with no panic.
//!
//! Unix only (pseudo-terminals). Slow: the streamed reply runs for seconds (run with the pty group).
#![cfg(unix)]

use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, user_texts};

/// Alt+Enter: the prompt's text is queued as a follow-up for after the run.
const ALT_ENTER: &[u8] = b"\x1b\r";
/// How many messages the operator queues.
const QUEUED: usize = 5;

/// A long streamed reply: many small deltas with a pause each, so the run is still going when the keys arrive.
fn long_reply() -> Reply {
    Reply::Slow {
        text: "streamed words ".repeat(60),
        chunk_delay: Duration::from_millis(30),
    }
}

/// Every user message the mock received, flattened.
fn sent_user_texts(h: &Harness) -> Vec<String> {
    h.mock.requests().iter().flat_map(user_texts).collect()
}

/// Waits until the screen shows `text`, or fails with the screen.
fn wait_screen(term: &crate::interactive_pty::Term, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !term.screen().contains(text) {
        assert!(
            Instant::now() < deadline,
            "{text:?} not on the screen:\n{}",
            term.screen()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn five_queued_messages_survive_an_esc_abort_exactly_once() {
    let mut script = vec![long_reply()];
    script.extend((0..QUEUED).map(|i| Reply::Text(format!("answer to queued {i}"))));
    let h = Harness::new(script);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("start the long answer");
    wait_screen(&term, "streamed words");

    for i in 0..QUEUED {
        term.send(format!("queued {i}").as_bytes());
        term.send(ALT_ENTER);
        thread::sleep(Duration::from_millis(80));
    }
    for i in 0..QUEUED {
        wait_screen(&term, &format!("queued {i}"));
    }
    assert!(term.is_running(), "the app exited while queuing:\n{}", term.screen());

    // Two Esc presses close together: the first arms the stop, the second aborts the run.
    term.send(b"\x1b");
    thread::sleep(Duration::from_millis(150));
    term.send(b"\x1b");
    term.wait_settled(Duration::from_millis(800));
    assert!(term.is_running(), "the abort exited the app:\n{}", term.screen());
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal after the abort"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");

    // Let any follow-up the agent sends after the abort go out.
    thread::sleep(Duration::from_millis(1500));
    term.wait_settled(Duration::from_millis(500));
    let screen = term.screen();
    let sent = sent_user_texts(&h);
    for i in 0..QUEUED {
        let needle = format!("queued {i}");
        let shown = screen.contains(&needle);
        let delivered = sent.iter().filter(|text| text.contains(&needle)).count();
        assert!(
            delivered <= 1,
            "queued message {i} went to the model {delivered} times: {sent:?}"
        );
        assert!(
            shown || delivered == 1,
            "queued message {i} is lost: not shown and not sent.\nscreen:\n{screen}\nsent: {sent:?}"
        );
    }
    term.quit();
}
