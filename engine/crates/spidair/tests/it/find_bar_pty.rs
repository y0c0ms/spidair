//! The find bar in a real terminal: Ctrl+F draws it over the transcript, a typed query counts its matches, and Esc
//! closes it — the typed keys never reach the prompt.
//!
//! The pty tests run the built `spidair` binary (see [`crate::interactive_pty`] for the harness): the screen is read
//! through a terminal parser, so these assert what an operator sees.

#![cfg(unix)]

use std::time::Duration;

use crate::interactive_pty::{ESC, Harness, MODEL};

/// Ctrl+F: open the find bar.
const CTRL_F: &[u8] = b"\x06";

#[test]
fn ctrl_f_opens_the_bar_and_esc_closes_it_without_typing_into_the_prompt() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);

    term.send(CTRL_F);
    term.wait_for("Done");
    let opened = term.screen();
    assert!(opened.contains("0/0"), "the counter starts empty:\n{opened}");

    // The empty session has nothing to find, and the typed keys are the bar's.
    term.send(b"needle");
    term.wait_for("no matches");

    term.send(ESC);
    term.wait_settled(Duration::from_millis(300));
    let closed = term.screen();
    assert!(!closed.contains("Done"), "the bar is gone:\n{closed}");
    assert!(
        !closed.contains("needle"),
        "the query never reached the prompt:\n{closed}"
    );

    // The prompt has its keys back: Enter sends its (empty) text, which the app ignores.
    term.send(b"after the bar");
    term.wait_for("after the bar");
    term.quit();
}
