//! A drag over the prompt selects its text, end to end: the pty gets the SGR (1006) mouse reports a terminal sends,
//! and the copy that follows is read back from the app's output as the OSC 52 sequence it queues for the terminal
//! (the terminal's clipboard cannot be read here). The screen shows the notification and the untouched prompt.
#![cfg(unix)]
#![expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::interactive_pty::{Harness, MODEL};

#[test]
fn a_drag_over_the_prompt_copies_the_dragged_text() {
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.send(b"drag me");
    term.wait_for("drag me");
    let (row, column) = locate(&term.screen(), "drag me");
    let (first, last) = (column, column + u16::try_from("drag me".chars().count()).unwrap() - 1);
    // A press on the first cell, a drag with the button held to the last one, and the release that copies.
    term.send(&mouse('M', 0, first, row));
    term.send(&mouse('M', 32, last, row));
    term.send(&mouse('m', 0, last, row));
    term.wait_for("Copied selection");
    // The copy is queued after the notification is drawn, so the sequence can arrive a moment later under load.
    let expected = format!("\x1b]52;c;{}\x07", STANDARD.encode("drag me"));
    term.wait_for_raw(&expected);
    // The prompt was not edited: the text it held is still on screen after the copy.
    term.wait_for("drag me");
    assert!(h.mock.requests().is_empty(), "a selection submits nothing");
    term.quit();
}

/// The zero-based screen cell of `needle` on the screen `contents`.
fn locate(screen: &str, needle: &str) -> (u16, u16) {
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(needle))
        .expect("the text is on the screen");
    let column = line.find(needle).expect("the text on that row");
    (
        u16::try_from(row).expect("a row"),
        u16::try_from(line[..column].chars().count()).expect("a column"),
    )
}

/// The SGR (1006) report of `button` at a zero-based screen cell: `final_` is `M` for a press or a drag and `m` for a
/// release. A left press is button 0; a drag with the left button held adds the motion bit 32.
fn mouse(final_: char, button: u8, column: u16, row: u16) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{final_}", column + 1, row + 1).into_bytes()
}
