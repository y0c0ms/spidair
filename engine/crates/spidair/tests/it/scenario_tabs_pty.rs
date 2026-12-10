//! Scenario group 6: the side panel's tabs, cycled 200 times: alt+1..9 and clicks on the strip, with resizes in between
//! (from 20x6 to 213x48). The app must stay up with no panic, and once the terminal is back at its normal size the
//! footer and prompt are drawn again.
//!
//! Unix only (pseudo-terminals). Slow: 200 cycles with redraws at several sizes (run with the pty group).
#![cfg(unix)]

use std::thread;
use std::time::Duration;

use spidair_tui::panel::side::ViewIcon;

use crate::interactive_pty::{MODEL, Term};
use crate::side_focus_pty::{click, session, tab_cell};

/// Tab cycles.
const CYCLES: usize = 200;
/// Sizes the terminal is resized through, smallest to largest.
const SIZES: [(u16, u16); 4] = [(20, 6), (40, 12), (80, 24), (213, 48)];
/// Every this many cycles the terminal is resized to the next size.
const RESIZE_EVERY: usize = 25;

/// A click on the `view` glyph of the side panel's strip, when the terminal is wide enough to draw one (a narrow
/// terminal has no strip: no click).
fn click_tab(term: &mut Term, view: ViewIcon, cols: u16) {
    if cols < 80 {
        return;
    }
    let screen = term.screen();
    if let Ok(cell) = std::panic::catch_unwind(|| tab_cell(&screen, view)) {
        click(term, cell.0, cell.1);
    }
}

#[test]
fn two_hundred_tab_cycles_with_resizes_keep_the_app_up() {
    let (h, mut term) = session();
    let mut size = 2;
    for cycle in 0..CYCLES {
        if cycle % RESIZE_EVERY == RESIZE_EVERY - 1 {
            size = (size + 1) % SIZES.len();
            let (cols, rows) = SIZES[size];
            term.resize(cols, rows);
            thread::sleep(Duration::from_millis(30));
        }
        match cycle % 4 {
            // alt+1..9, wrapping: the digits are the panel's own keys whatever tab is current.
            0 | 1 => {
                let digit = b'1' + u8::try_from(cycle % 9).unwrap();
                term.send(&[0x1b, digit]);
            }
            2 => click_tab(&mut term, ViewIcon::Files, SIZES[size].0),
            _ => click_tab(&mut term, ViewIcon::Agents, SIZES[size].0),
        }
        thread::sleep(Duration::from_millis(15));
        assert!(
            term.is_running(),
            "the app exited at cycle {cycle} at {:?}:\n{}",
            SIZES[size],
            term.screen()
        );
    }
    assert!(
        !term.raw().contains("panicked"),
        "a panic on the terminal during the cycles"
    );
    let log = std::fs::read_to_string(h.agent.join("spidair.log")).unwrap_or_default();
    assert!(!log.contains("panicked"), "a panic in spidair.log:\n{log}");

    term.resize(120, 36);
    term.wait_settled(Duration::from_millis(400));
    assert!(
        term.screen().contains(MODEL),
        "the footer is drawn again at 120x36:\n{}",
        term.screen()
    );
    term.quit();
}
