//! The Board tab as the operator drives it in a real `spidair` in a pty: `alt+8` shows it with the repository's cards in
//! their rows; a click on a card and then `enter` opens its details, and `esc` closes them; `alt+shift+b` shows the tab at
//! the full width of the screen. `shift+↓` and a drag of a card to another row move it, and the scrollbar's thumb is
//! dragged, past the panel's edge too. The session's repository holds the change records the Board reads
//! (`docs/engine/changes`).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::path::Path;
use std::time::Duration;

use spidair_tui::panel::side::ViewIcon;

use crate::interactive_pty::{ENTER, Term};
use crate::side_focus_pty::{click, divider, ruler, session_at, tab_cell};

/// Writes a change record with a status line, a summary and a title, as the dep-update tool and the records do.
fn write_card(cwd: &Path, id: &str, status: &str, title: &str, summary: &str) {
    let dir = cwd.join("docs/engine/changes");
    fs::create_dir_all(&dir).unwrap();
    let text = format!("# {title}\n\nstatus: {status}\nsummary: {summary}\n\n## History\n- 2026-12-20 test: created\n");
    fs::write(dir.join(format!("{id}.md")), text).unwrap();
}

/// The SGR mouse report of the left button at a screen cell (0-based): `0` with `M` is a press, `32` a move with the
/// button held, and `0` with `m` the release.
fn mouse(button: u8, last: char, column: u16, row: u16) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{last}", column + 1, row + 1).into_bytes()
}

/// Drags the left button from one cell to another: a press, a move and a release.
fn drag(term: &mut Term, from: (u16, u16), to: (u16, u16)) {
    term.send(&mouse(0, 'M', from.0, from.1));
    term.send(&mouse(32, 'M', to.0, to.1));
    term.send(&mouse(0, 'm', to.0, to.1));
}

/// The text of a card file of the session's repository.
fn card_text(cwd: &Path, id: &str) -> String {
    fs::read_to_string(cwd.join("docs/engine/changes").join(format!("{id}.md"))).unwrap()
}

/// The column and row of the first cell of `text` on the screen.
fn at(screen: &str, text: &str) -> (u16, u16) {
    for (row, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find(text) {
            let column = line[..byte].chars().count();
            return (u16::try_from(column).unwrap(), u16::try_from(row).unwrap());
        }
    }
    panic!("`{text}` is on the screen:\n{}", ruler(screen));
}

/// Waits until the Board stands still: it reads its cards beside the screen, so they can show while the tab slides in.
fn settled(term: &Term) {
    term.wait_settled(Duration::from_millis(300));
}

#[test]
fn alt_eight_shows_the_board_with_the_repository_cards_in_their_rows() {
    let (h, mut term) = session_at(Some(200));
    write_card(
        &h.cwd,
        "2026-12-20-dep-shlex",
        "backlog",
        "Update shlex to 2.0.1",
        "shlex failed at budget",
    );
    write_card(
        &h.cwd,
        "2026-12-19-alpha",
        "review",
        "Alpha review",
        "ready, with proof",
    );
    term.send(&[0x1b, b'8']);
    term.wait_for("Update shlex");
    settled(&term);
    let screen = term.screen();
    assert!(
        screen.contains("Alpha review"),
        "the review card is on the Board:\n{}",
        ruler(&screen)
    );
    assert!(
        screen.contains("Backlog"),
        "the row names are drawn:\n{}",
        ruler(&screen)
    );
    assert!(
        screen.contains("shlex failed"),
        "a card's summary is drawn (the panel is narrow):\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[test]
fn a_click_selects_a_card_and_enter_opens_its_details_until_esc() {
    let (h, mut term) = session_at(Some(200));
    write_card(
        &h.cwd,
        "2026-12-19-alpha",
        "review",
        "Alpha review",
        "ready, with proof",
    );
    term.send(&[0x1b, b'8']);
    term.wait_for("Alpha review");
    settled(&term);
    let screen = term.screen();
    let (column, row) = at(&screen, "Alpha review");
    click(&mut term, column, row);
    term.wait_settled(Duration::from_millis(300));
    term.send(ENTER);
    term.wait_for("History");
    let details = term.screen();
    assert!(
        details.contains("created"),
        "the card's history is in its details:\n{}",
        ruler(&details)
    );
    term.send(&[0x1b]);
    term.wait_settled(Duration::from_millis(400));
    let back = term.screen();
    assert!(!back.contains("History"), "esc closes the details:\n{}", ruler(&back));
    assert!(back.contains("Alpha review"), "the rows show again:\n{}", ruler(&back));
    term.quit();
}

#[test]
fn alt_b_shows_the_board_at_full_width() {
    let (h, mut term) = session_at(Some(200));
    write_card(
        &h.cwd,
        "2026-12-20-dep-shlex",
        "backlog",
        "Update shlex to 2.0.1",
        "shlex failed at budget",
    );
    term.send(&[0x1b, b'8']);
    term.wait_for("Update shlex");
    settled(&term);
    let before = divider(&term.screen()).1;
    term.send(&[0x1b, b'B']); // Alt+Shift+B: ESC and an uppercase B
    term.wait_settled(Duration::from_millis(400));
    let screen = term.screen();
    let after = divider(&screen).1;
    assert!(
        after + 20 < before,
        "alt+shift+b widens the Board to the panel's cap (divider {before} -> {after}):\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[test]
fn the_board_icon_is_a_tab_and_one_click_shows_it() {
    let (_h, mut term) = session_at(Some(200));
    let screen = term.screen();
    let (column, row) = tab_cell(&screen, ViewIcon::Board);
    click(&mut term, column, row);
    term.wait_settled(Duration::from_millis(400));
    let screen = term.screen();
    assert!(
        screen.contains("Board"),
        "the Board is the tab's name:\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[test]
fn shift_down_moves_the_selected_card_one_row_and_writes_its_status() {
    let (h, mut term) = session_at(Some(200));
    write_card(&h.cwd, "2026-12-20-alpha", "backlog", "Alpha card", "moves");
    term.send(&[0x1b, b'8']);
    term.wait_for("Alpha card");
    // The Board's only card is selected as it shows: a click would open it.
    term.wait_settled(Duration::from_millis(300));
    term.send(b"\x1b[1;2B");
    term.wait_for("Moved to Proposed");
    let text = card_text(&h.cwd, "2026-12-20-alpha");
    assert!(text.contains("status: proposed\n"), "{text}");
    assert!(text.contains("operator (board): Backlog -> Proposed"), "{text}");
    term.quit();
}

#[test]
fn a_card_dragged_to_another_row_moves_there() {
    let (h, mut term) = session_at(Some(200));
    write_card(&h.cwd, "2026-12-20-alpha", "backlog", "Alpha card", "moves");
    term.send(&[0x1b, b'8']);
    term.wait_for("Alpha card");
    settled(&term);
    let screen = term.screen();
    let (column, row) = at(&screen, "Alpha card");
    let (_, review_row) = at(&screen, "Review");
    term.send(&mouse(0, 'M', column, row));
    term.send(&mouse(32, 'M', column, review_row));
    term.wait_for("Release to move to Review");
    term.send(&mouse(0, 'm', column, review_row));
    term.wait_for("Moved to Review");
    let text = card_text(&h.cwd, "2026-12-20-alpha");
    assert!(text.contains("status: review\n"), "{text}");
    term.quit();
}

#[test]
fn the_scrollbar_thumb_is_dragged_and_followed_past_the_panel() {
    let (h, mut term) = session_at(Some(200));
    for i in 0..12 {
        let id = format!("2026-12-01-b{i:02}");
        write_card(&h.cwd, &id, "backlog", &format!("Card {i:02}"), "item");
    }
    term.send(&[0x1b, b'8']);
    term.wait_for("Card 11");
    term.wait_settled(Duration::from_millis(300));
    let screen = term.screen();
    let (column, row) = at(&screen, "█");
    assert!(
        !screen.contains("Card 00"),
        "the oldest card is off screen:\n{}",
        ruler(&screen)
    );
    // To the right edge and a line below the bar: the drag leaves the track and still ends at the row's end.
    drag(&mut term, (column, row), (199, row + 1));
    term.wait_for("Card 00");
    term.wait_settled(Duration::from_millis(300));
    let end = term.screen();
    let (thumb, bar) = at(&end, "█");
    // Back past the panel's left edge, into the transcript: the row is at its start again.
    drag(&mut term, (thumb, bar), (2, bar - 3));
    term.wait_for("Card 11");
    term.quit();
}
