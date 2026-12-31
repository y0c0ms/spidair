//! Clicks on the Settings tab through the real binary in a pty: every kind (a button, a choice row, an on/off row, a
//! number) is clicked at 40 and 100 columns, in a list scrolled with the wheel and with a search active, and the
//! result is read back from the screen or from settings.json. The same test code runs on Unix and Windows.
#![cfg(any(unix, windows))]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::interactive_pty::{ENTER, Harness, POLL, Term, WAIT};
use crate::side_focus_pty::click;

/// The terminal widths every kind is tested at: the narrow takeover and the normal side column.
const WIDTHS: [u16; 2] = [40, 100];
/// The terminal height of the tests.
const ROWS: u16 = 36;
/// Unicode glyphs, so the search mark and `×` are the characters the assertions name.
const GLYPHS: &str = "unicode";

/// The Settings tab open in a fresh session at `cols` columns.
fn session(cols: u16) -> (Harness, Term) {
    let h = Harness::new(Vec::new());
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", GLYPHS)], cols, ROWS);
    term.wait_for("claud");
    term.type_line("/settings");
    term.wait_for("Search settings");
    (h, term)
}

/// Types `query` into the search field; `keep` presses Enter so the field keeps the text and gives the keys back to
/// the list, else the field still has the keys.
fn search(term: &mut Term, query: &str, keep: bool) {
    term.send(b"/");
    term.type_text(query);
    if keep {
        term.send(ENTER);
        term.wait_for(&format!("⌕ {query}"));
    } else {
        term.wait_for(&format!("⌕ [{query}"));
    }
}

/// The cell where `needle` starts on the screen.
fn cell_of(screen: &str, needle: &str) -> Option<(u16, u16)> {
    for (row, line) in screen.lines().enumerate() {
        if let Some((before, _)) = line.split_once(needle) {
            let column = before.chars().count();
            return Some((u16::try_from(column).ok()?, u16::try_from(row).ok()?));
        }
    }
    None
}

/// A cell inside the Settings list's body, below the search field, for a wheel event.
fn body_cell(term: &Term) -> (u16, u16) {
    let screen = term.screen();
    for (row, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find('⌕') {
            let column = line[..byte].chars().count();
            let x = u16::try_from(column + 2).unwrap();
            let y = u16::try_from((row + 5).min(usize::from(ROWS - 1))).unwrap();
            return (x, y);
        }
    }
    panic!("the Settings search field is on the screen:\n{screen}");
}

/// One wheel-down event over the Settings body; waits until the screen changes because the list scrolled.
fn wheel_down(term: &mut Term) {
    let (x, y) = body_cell(term);
    let before = term.screen();
    term.send(format!("\x1b[<65;{};{}M", x + 1, y + 1).as_bytes());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if term.screen() != before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "one wheel event over ({x},{y}) scrolled the list:\n{screen}",
            screen = term.screen()
        );
        thread::sleep(POLL);
    }
    term.wait_settled(Duration::from_millis(80));
}

/// Scrolls the list at least one line and on until `needle` is on the screen, and returns its cell.
fn reveal(term: &mut Term, needle: &str) -> (u16, u16) {
    wheel_down(term);
    let deadline = Instant::now() + WAIT;
    loop {
        let screen = term.screen();
        if let Some(cell) = cell_of(&screen, needle) {
            return cell;
        }
        assert!(
            Instant::now() < deadline,
            "{needle:?} is on the screen after scrolling:\n{screen}"
        );
        wheel_down(term);
    }
}

/// Waits until `settings.json` satisfies `ok`.
fn wait_settings(h: &Harness, term: &Term, what: &str, ok: impl Fn(&Value) -> bool) {
    let path = h.agent.join("settings.json");
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if let Ok(value) = serde_json::from_str::<Value>(&text)
            && ok(&value)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what} within {WAIT:?}; settings.json: {text}\n{}",
            term.screen()
        );
        thread::sleep(POLL);
    }
}

/// A click on an on/off row turns it over, saved to settings.json; the click also leaves the search field while its
/// query stays active.
#[test]
fn a_click_on_a_toggle_row_turns_it_over_at_40_and_100_columns_scrolled_with_a_search() {
    for cols in WIDTHS {
        let (h, mut term) = session(cols);
        search(&mut term, "e", false);
        let (x, y) = reveal(&mut term, "Boot animation");
        click(&mut term, x, y);
        wait_settings(&h, &term, "tui.bootAnimation is saved as false", |v| {
            v["tui"]["bootAnimation"] == json!(false)
        });
        // The field keeps the query and gives up the typing: `[e ]` becomes `e` on the next frame.
        term.wait_for("⌕ e");
        let screen = term.screen();
        assert!(
            !screen.contains("⌕ [e"),
            "{cols}: the click left the search field and kept its query:\n{screen}"
        );
        term.quit();
    }
}

/// A click on a choice row steps it forward as Enter does.
#[test]
fn a_click_on_a_choice_row_steps_it_at_40_and_100_columns_scrolled_with_a_search() {
    for cols in WIDTHS {
        let (h, mut term) = session(cols);
        search(&mut term, "e", true);
        let (x, y) = reveal(&mut term, "Images");
        click(&mut term, x, y);
        wait_settings(&h, &term, "panel.images is saved as on", |v| {
            v["panel"]["images"] == json!("on")
        });
        term.quit();
    }
}

/// A click on a number row opens its edit; the number typed and entered is saved.
#[test]
fn a_click_on_a_number_row_opens_the_edit_at_40_and_100_columns_scrolled_with_a_search() {
    for cols in WIDTHS {
        let (h, mut term) = session(cols);
        search(&mut term, "e", true);
        let (x, y) = reveal(&mut term, "Diagram width");
        click(&mut term, x, y);
        term.type_text("65");
        term.send(ENTER);
        wait_settings(&h, &term, "panel.maxWidthPct is saved as 65", |v| {
            v["panel"]["maxWidthPct"] == json!(65)
        });
        term.quit();
    }
}

/// A click on a button presses that button: Manage skills opens the skills popup.
#[test]
fn a_click_on_a_button_runs_it_at_40_and_100_columns_scrolled_with_a_search() {
    for cols in WIDTHS {
        let (_h, mut term) = session(cols);
        search(&mut term, "e", true);
        let (x, y) = reveal(&mut term, "Manage skills");
        click(&mut term, x, y);
        term.wait_for("○ shop");
        assert!(
            term.screen().contains("manage"),
            "{cols}: the skills popup opened:\n{}",
            term.screen()
        );
        term.quit();
    }
}

/// The `×` at the end of the search field clears the search, also while the list is scrolled under the field.
#[test]
fn a_click_on_the_search_x_clears_it_at_40_and_100_columns_scrolled() {
    for cols in WIDTHS {
        let (_h, mut term) = session(cols);
        search(&mut term, "e", true);
        wheel_down(&mut term);
        term.wait_for("×");
        let (x, y) = cell_of(&term.screen(), "×").expect("the clear mark of the search field");
        click(&mut term, x, y);
        term.wait_for("Search settings");
        let screen = term.screen();
        assert!(
            !screen.contains('×'),
            "{cols}: the clear mark is gone after clearing:\n{screen}"
        );
        term.quit();
    }
}
