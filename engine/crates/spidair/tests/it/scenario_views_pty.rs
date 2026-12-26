//! Scenario group 8: the file view and the diff view open while the terminal is resized between 20x6 and 213x48, forty
//! times. The app must stay up with no panic, and the file it shows must still be there once the size is back.
//!
//! Unix only (pseudo-terminals). Slow: 40 resizes, each with a redraw (run with the pty group).
#![cfg(unix)]

use std::thread;
use std::time::Duration;

use crate::interactive_pty::ESC;
use crate::side_focus_pty::session;

/// Resizes in the storm.
const RESIZES: usize = 40;
/// The two sizes the terminal alternates between: the smallest the layout must survive and a large one.
const SMALL: (u16, u16) = (20, 6);
const LARGE: (u16, u16) = (213, 48);

#[test]
fn file_and_diff_views_survive_forty_resizes_between_20x6_and_213x48() {
    let (h, mut term) = session();
    // A change to the open file, so the diff view has something to show.
    std::fs::write(h.cwd.join("notes.txt"), "first line\nsecond line\nthird line\n").unwrap();
    thread::sleep(Duration::from_millis(300));
    // The pane lists the changed files when a file is opened, so the open file is opened again: with its diff.
    term.send(ESC);
    term.wait_settled(Duration::from_millis(300));
    term.type_line("/edit notes.txt");
    term.wait_for("DIFF notes.txt");
    term.wait_for("third line");
    // `t` is the pane's switch between the file and its diff.
    term.send(b"t");
    term.wait_for("VIEW notes.txt");
    term.send(b"t");
    term.wait_for("DIFF notes.txt");
    term.wait_settled(Duration::from_millis(300));
    assert!(term.is_running(), "the app exited on the diff key:\n{}", term.screen());

    for step in 0..RESIZES {
        let (cols, rows) = if step % 2 == 0 { SMALL } else { LARGE };
        term.resize(cols, rows);
        thread::sleep(Duration::from_millis(40));
        assert!(
            term.is_running(),
            "the app exited at resize {step} to {cols}x{rows}:\n{}",
            term.screen()
        );
    }
    term.resize(LARGE.0, LARGE.1);
    term.wait_settled(Duration::from_millis(400));
    assert!(term.is_running(), "the app exited after the last resize");
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal during the resizes"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");
    let screen = term.screen();
    // Only the pane shows these: the Files tree names `notes.txt` but not its diff.
    assert!(
        screen.contains("DIFF notes.txt") && screen.contains("third line"),
        "the diff of the open file is still on the screen at {LARGE:?}:\n{screen}"
    );
    term.quit();
}
