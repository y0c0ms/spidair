//! The side column as the operator drives it: a real `spidair` in a pty, clicks and drags sent as the SGR (1006)
//! mouse reports a terminal sends, and the screen read back through a terminal parser.
//!
//! The app-level tests handed `MouseEvent`s straight to `App`, and they passed while the binary was broken: a click
//! that landed but did not take the keys, a tab whose column vanished when it had no content, a rail button that
//! expanded a column which then was not drawn. These tests send the bytes and assert the screen.
//!
//! No provider is available in a test, so the session is made to exist with the Anthropic mock (one finished turn) and
//! everything after that is raw bytes: `/edit`, clicks, drags and keys, as the operator does them.
#![cfg(any(unix, windows))]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failure should fail the test loudly"
)]

use std::fmt::Write as _;

use spidair_testkit::mock_anthropic::Reply;
use spidair_tui::panel::side::ViewIcon;
use spidair_tui::panel::side::icons;
use spidair_tui::prompt_frame::icons::IconMode;

use crate::interactive_pty::{ENTER, Harness, MODEL, Term};

/// An SGR (1006) mouse report: `final_` is `M` for a press or a drag, `m` for a release; a left press is button 0, and
/// a drag with the button held adds the motion bit 32. `column` and `row` are zero-based screen cells.
fn mouse(final_: char, button: u8, column: u16, row: u16) -> Vec<u8> {
    format!("\x1b[<{button};{};{}{final_}", column + 1, row + 1).into_bytes()
}

/// A left click (press and release) on `(column, row)`.
pub(crate) fn click(term: &mut Term, column: u16, row: u16) {
    term.send(&mouse('M', 0, column, row));
    term.send(&mouse('m', 0, column, row));
}

/// The screen with a ruler over the columns, for a failing assertion's message.
pub(crate) fn ruler(screen: &str) -> String {
    let mut out = String::new();
    out.push_str(
        "    000000000111111111122222222223333333333444444444455555555556666666666777777777788888888889999999999\n",
    );
    out.push_str(
        "    123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789\n",
    );
    for (row, line) in screen.lines().enumerate() {
        let _ = writeln!(out, "{row:>3} {line}");
    }
    out
}

/// The screen's `row` as the cells it shows (one char per cell: every glyph the app draws is one column wide).
fn row_cells(screen: &str, row: u16) -> Vec<char> {
    screen
        .lines()
        .nth(usize::from(row))
        .unwrap_or_else(|| panic!("row {row} on the screen:\n{}", ruler(screen)))
        .chars()
        .collect()
}

/// The divider's glyph: the double line of the rounded tier or the heavy line of the unicode tiers (see the glyph tiers).
fn is_divider(c: char) -> bool {
    matches!(c, '║' | '┃')
}

/// `(row, column)` of the side column's divider: the header row it draws is the first row with exactly one `║`.
pub(crate) fn divider(screen: &str) -> (u16, u16) {
    // The divider is a vertical line: the column holding `║` on the most rows. Counting per line breaks once the main
    // area draws its own glyphs (the main-view tab strip on row 0 separates its tabs with `│`).
    let lines: Vec<Vec<char>> = screen.lines().map(|line| line.chars().collect()).collect();
    let mut per_column: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for line in &lines {
        for (column, c) in line.iter().enumerate() {
            if is_divider(*c) {
                *per_column.entry(column).or_default() += 1;
            }
        }
    }
    // The divider is two columns wide: the double line sits in the left one, the right one is blank. Take the first of
    // the most counted columns (`max_by_key` would answer the last).
    let most = per_column.values().copied().max().unwrap_or(0);
    let column = per_column
        .iter()
        .find(|(_, rows)| **rows == most && most > 0)
        .map_or_else(
            || panic!("the side column's divider is on the screen:\n{}", ruler(screen)),
            |(column, _)| *column,
        );
    let row = lines
        .iter()
        .position(|line| line.get(column).is_some_and(|c| is_divider(*c)))
        .expect("the divider's first row");
    (
        u16::try_from(row).expect("a row"),
        u16::try_from(column).expect("a column"),
    )
}

/// `(column, row)` of the first screen cell holding `glyph`.
pub(crate) fn glyph_cell(screen: &str, glyph: &str) -> Option<(u16, u16)> {
    for (row, line) in screen.lines().enumerate() {
        if let Some(byte) = line.find(glyph) {
            let column = line[..byte].chars().count();
            return Some((u16::try_from(column).unwrap(), u16::try_from(row).unwrap()));
        }
    }
    None
}

/// `(column, row)` of the strip slot of `view` in the expanded header. The current view's icon is also drawn at the
/// left of the header (its name's icon), so the slot is the *last* cell on the header row with that glyph: the strip is
/// right of the left part. The icon mode is read from the screen.
pub(crate) fn tab_cell(screen: &str, view: ViewIcon) -> (u16, u16) {
    let mode = [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii]
        .into_iter()
        .find(|&mode| glyph_cell(screen, icons::glyph(view, mode)).is_some())
        .unwrap_or_else(|| panic!("the {view:?} icon is on the screen:\n{}", ruler(screen)));
    let glyph = icons::glyph(view, mode);
    let (row, _) = divider(screen);
    let line = screen.lines().nth(usize::from(row)).expect("the panel's first row");
    match line.rfind(glyph) {
        // The expanded header: the last glyph of `view` on that row is its strip slot (the left part shows the
        // current view's icon too).
        Some(byte) => (u16::try_from(line[..byte].chars().count()).expect("a column"), row),
        // The rail: its first row is the expand button; the icons stack one per row under it, with no left part.
        None => glyph_cell(screen, glyph)
            .unwrap_or_else(|| panic!("the {view:?} icon is on the screen:\n{}", ruler(screen))),
    }
}

/// The prompt's input line, without the frame: what the operator typed and has not sent.
fn prompt_line(screen: &str) -> String {
    let top = screen
        .lines()
        .position(|line| line.contains(MODEL))
        .unwrap_or_else(|| panic!("the prompt frame is on the screen:\n{}", ruler(screen)));
    let line = screen
        .lines()
        .nth(top + 1)
        .unwrap_or_else(|| panic!("the prompt's input row:\n{}", ruler(screen)));
    // The editor's text ends at its right border; the round button (the mic) is drawn after the border.
    let inner: String = line.chars().skip_while(|c| *c != '│').skip(1).collect();
    inner.split('│').next().unwrap_or_default().trim().to_owned()
}

/// The text of the screen left of `column` (the main view: the transcript or the edit pane, and the prompt).
fn left_of(screen: &str, column: u16) -> String {
    screen
        .lines()
        .map(|line| line.chars().take(usize::from(column)).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the screen right of `column` (the side column).
fn right_of(screen: &str, column: u16) -> String {
    screen
        .lines()
        .map(|line| line.chars().skip(usize::from(column)).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=spidair test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// How the Browser tab's words start in a pty, which shows no pictures: without a hidden display it says first that there is
/// no live browser.
const FIRST_WORDS: &str = if cfg!(any(target_os = "linux", windows)) {
    "This terminal cannot show"
} else {
    "The live browser does"
};
/// The part of [`FIRST_WORDS`] that a narrow column keeps whole.
const FIRST: usize = if cfg!(any(target_os = "linux", windows)) {
    "This terminal".len()
} else {
    "The live".len()
};

/// The Browser tab is opt-in (`panel.browserTab`, off by default): these tests click it, so the agent dir turns it on.
pub(crate) fn browser_tab_on(h: &Harness) {
    let settings =
        serde_json::json!({"defaultProvider": "anthropic", "defaultModel": MODEL, "panel": {"browserTab": true}});
    std::fs::write(h.agent.join("settings.json"), settings.to_string()).unwrap();
}

/// A session against the mock: `notes.txt` committed, one finished agent turn, and `notes.txt` open in the edit pane
/// (`/edit`). `changed.txt` is written after spawn, so the session has one change and the side column is wanted
/// whatever tab is current — the operator's session has content.
pub(crate) fn session() -> (Harness, Term) {
    session_at(None)
}

/// [`session`] on a terminal of `cols` columns: the Browser tab is the strip's last icon, and the strip only shows it
/// when the columns fit all nine.
pub(crate) fn session_at(cols: Option<u16>) -> (Harness, Term) {
    let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
    std::fs::write(h.cwd.join("notes.txt"), "first line\nsecond line\n").unwrap();
    git(&h.cwd, &["add", "notes.txt"]);
    git(&h.cwd, &["commit", "-q", "-m", "notes"]);
    browser_tab_on(&h);
    let mut term = match cols {
        Some(cols) => h.spawn_sized(&[], &[], cols, 36),
        None => h.spawn(&[]),
    };
    term.wait_for(MODEL);
    term.send(b"hello");
    term.send(ENTER);
    term.wait_for("ready");
    std::fs::write(h.cwd.join("changed.txt"), "changed\n").unwrap();
    term.send(b"/edit notes.txt");
    term.send(ENTER);
    term.wait_for("first line");
    term.wait_settled(std::time::Duration::from_millis(300));
    (h, term)
}

#[cfg(unix)]
#[test]
fn a_click_on_the_files_tab_takes_the_keys_and_the_search_row_gets_them() {
    let (_h, mut term) = session();
    let screen = term.screen();
    let (row, _) = divider(&screen);
    // The Files tab is the current one: the click on its own glyph must hand it the keys, not put the column away.
    let (files, files_row) = tab_cell(&screen, ViewIcon::Files);
    assert_eq!(
        files_row,
        row,
        "the Files glyph is on the header row:\n{}",
        ruler(&screen)
    );
    click(&mut term, files, files_row);
    term.send(b"/README");
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (_, column) = divider(&screen);
    let side = right_of(&screen, column);
    let main = left_of(&screen, column);
    assert!(
        side.contains("README"),
        "the Files search row holds the typed text:\n{}",
        ruler(&screen)
    );
    assert!(
        !main.contains("README"),
        "the prompt and the main view are still empty:\n{}",
        ruler(&screen)
    );
    assert!(
        screen.contains("first line"),
        "the file is still open in the main view:\n{}",
        ruler(&screen)
    );
    assert_eq!(prompt_line(&screen), "", "the prompt is empty:\n{}", ruler(&screen));
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_click_on_the_browser_tab_takes_the_keys_with_a_file_open() {
    let (_h, mut term) = session_at(Some(200));
    let screen = term.screen();
    let (row, _) = divider(&screen);
    let (browser, browser_row) = tab_cell(&screen, ViewIcon::Browser);
    assert_eq!(
        browser_row,
        row,
        "the Browser glyph is on the header row:\n{}",
        ruler(&screen)
    );
    click(&mut term, browser, browser_row);
    term.wait_settled(std::time::Duration::from_millis(300));
    term.send(b"u.zzz");
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (_, column) = divider(&screen);
    assert!(
        right_of(&screen, column).contains(FIRST_WORDS),
        "the Browser tab is open with a file open in the main view:\n{}",
        ruler(&screen)
    );
    assert!(
        !left_of(&screen, column).contains("u.zzz"),
        "nothing reached the file or the prompt:\n{}",
        ruler(&screen)
    );
    assert_eq!(prompt_line(&screen), "", "the prompt is empty:\n{}", ruler(&screen));
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_click_on_the_browser_tab_takes_the_keys_with_no_file_open() {
    let (_h, mut term) = session_at(Some(200));
    // F7 closes the pane: the main view shows the agent's work again, the operator's working case.
    term.send(b"\x1b[18~");
    term.wait_for("ready");
    term.wait_settled(std::time::Duration::from_millis(300));
    let screen = term.screen();
    // The column is on screen before the click (the session has a change): the divider has a row to read.
    assert_eq!(
        divider(&screen).0,
        0,
        "the column is on screen at the header row:\n{}",
        ruler(&screen)
    );
    let (browser, browser_row) = tab_cell(&screen, ViewIcon::Browser);
    click(&mut term, browser, browser_row);
    term.wait_settled(std::time::Duration::from_millis(300));
    term.send(b"u.zzz");
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (_, column) = divider(&screen);
    assert!(
        right_of(&screen, column).contains(FIRST_WORDS),
        "the Browser tab is open:\n{}",
        ruler(&screen)
    );
    assert!(
        !left_of(&screen, column).contains("u.zzz"),
        "nothing reached the prompt:\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn the_rail_expand_button_opens_the_column_on_the_current_tab() {
    // A first start with nothing to show: the saved layout puts the panel on its icon rail (see `rail_prefs`), so the
    // expand button is what the operator clicks to get the column back. It must land on the row the glyph is drawn in
    // and bring the column back on the tab it was on, even though the Agents view has no run to show yet.
    let h = Harness::new(vec![]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (row, column) = divider(&screen);
    let (expand, expand_row) = glyph_cell(&screen, icons::expand_glyph(IconMode::Nerd))
        .or_else(|| glyph_cell(&screen, icons::expand_glyph(IconMode::Unicode)))
        .or_else(|| glyph_cell(&screen, icons::expand_glyph(IconMode::Ascii)))
        .unwrap_or_else(|| panic!("the expand button is drawn on the rail:\n{}", ruler(&screen)));
    assert_eq!(
        expand_row,
        row,
        "the button is the rail's first row:\n{}",
        ruler(&screen)
    );
    assert_eq!(
        expand,
        column + 1,
        "the button is where the glyph is drawn:\n{}",
        ruler(&screen)
    );
    click(&mut term, expand, expand_row);
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (_, after) = divider(&screen);
    assert!(
        after < expand,
        "the column is back on screen instead of the rail:\n{}",
        ruler(&screen)
    );
    assert!(
        right_of(&screen, after).contains("Agents"),
        "it expanded on the tab it was on:\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_divider_drag_leaves_the_edit_pane_left_of_the_new_divider_at_two_widths() {
    let (_h, mut term) = session();
    let (_, before) = divider(&term.screen());
    for target in [70u16, 78] {
        let (row, column) = divider(&term.screen());
        assert_eq!(row, 0, "the header row");
        term.send(&mouse('M', 0, column, 10));
        term.send(&mouse('M', 32, target, 10));
        term.send(&mouse('m', 0, target, 10));
        term.wait_settled(std::time::Duration::from_millis(500));
        let screen = term.screen();
        let (_, after) = divider(&screen);
        assert!(
            after < before,
            "the column grew (divider {before} -> {after}):\n{}",
            ruler(&screen)
        );
        // The pane's rule row: the first row that is all `─` up to the divider. The main-view tab strip, when shown,
        // sits above the pane's title, so the rows are found, not assumed.
        let rule_row = (0..8u16)
            .find(|row| {
                let cells = row_cells(&screen, *row);
                cells.len() > usize::from(after) && cells[..usize::from(after)].iter().all(|c| *c == '─')
            })
            .unwrap_or_else(|| panic!("the pane's rule stops at the new divider {after}:\n{}", ruler(&screen)));
        let cells = row_cells(&screen, rule_row);
        assert!(
            is_divider(cells[usize::from(after)]),
            "the divider is at {after}:\n{}",
            ruler(&screen)
        );
        // The pane's rule runs from the left edge to the divider: its right edge followed the side column.
        let rule = &cells[..usize::from(after)];
        assert!(
            rule.iter().all(|c| *c == '─'),
            "every row of the pane stops at the new divider (the rule ends at {after}):\n{}",
            ruler(&screen)
        );
        // The title row's right-aligned status ends exactly one cell before the divider.
        let title = row_cells(&screen, rule_row - 1);
        let status_end = title
            .iter()
            .position(|c| is_divider(*c))
            .expect("the divider on the title row");
        let text: String = title[..status_end].iter().collect();
        assert!(
            text.contains("reloaded"),
            "the pane's status is on its title row:\n{}",
            ruler(&screen)
        );
        assert_eq!(
            text.trim_end().chars().count(),
            status_end,
            "the status ends on the pane's right edge:\n{}",
            ruler(&screen)
        );
        // The foot row stops before the divider.
        let foot = screen
            .lines()
            .find(|line| line.contains("lines · ") && line.contains("t file"))
            .unwrap_or_else(|| panic!("the pane's foot:\n{}", ruler(&screen)));
        let foot = foot.chars().take(usize::from(after)).collect::<String>();
        assert!(
            foot.trim_end().chars().count() + 1 < usize::from(after),
            "the pane's foot ends left of the divider:\n{}",
            ruler(&screen)
        );
    }
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_divider_drag_resizes_the_files_view() {
    let (_h, mut term) = session();
    let (row, before) = divider(&term.screen());
    assert_eq!(row, 0, "the header row");
    let target = 70u16;
    term.send(&mouse('M', 0, before, 10));
    term.send(&mouse('M', 32, target, 10));
    term.send(&mouse('m', 0, target, 10));
    term.wait_settled(std::time::Duration::from_millis(500));
    let screen = term.screen();
    let (_, after) = divider(&screen);
    assert!(
        after < before,
        "the column grew (divider {before} -> {after}):\n{}",
        ruler(&screen)
    );
    // The Files view's rule under its search row runs across the column's whole new width.
    let search_row = screen
        .lines()
        .position(|line| line.contains("sort:"))
        .unwrap_or_else(|| panic!("the Files search row is on the screen:\n{}", ruler(&screen)));
    let rule_row = u16::try_from(search_row + 1).expect("a row");
    let cells = row_cells(&screen, rule_row);
    // Past both divider columns.
    let side = &cells[usize::from(after) + 2..];
    assert!(
        side.len() > 10 && side[..side.len() - 1].iter().all(|c| *c == '─'),
        "the Files rule spans the column's new width:\n{}",
        ruler(&screen)
    );
    // The folder path bar, two rows above the sort row, starts at the column's new left edge and names the folder.
    let path_row = u16::try_from(search_row.saturating_sub(2)).expect("a row");
    let cells = row_cells(&screen, path_row);
    let path: String = cells[usize::from(after) + 2..].iter().collect();
    assert!(
        !path.starts_with(' ') && path.contains("cwd"),
        "the folder path follows the new width:\n{}",
        ruler(&screen)
    );
    // And the search field above the sort row was laid out again: it starts in the newly won columns, and its buttons end the row.
    let field_row = u16::try_from(search_row.saturating_sub(1)).expect("a row");
    let field: String = row_cells(&screen, field_row).iter().collect();
    let start = field.find("search in").map(|at| field[..at].chars().count());
    assert!(
        start.is_some_and(|start| start < usize::from(before)) && field.trim_end().ends_with("Contents"),
        "the search field follows the new width:\n{}",
        ruler(&screen)
    );
    term.quit();
}

#[cfg(unix)]
#[test]
fn a_rail_icon_opens_the_column_and_the_divider_then_resizes_that_view() {
    // A first start with nothing to show: the panel is on its icon rail. Clicking the Browser icon opens the column on
    // that tab, and only then is there a divider to drag — the operator's "resize does not work on the other views"
    // was the column not being drawn at all on a tab with no content.
    let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
    browser_tab_on(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (row, column) = divider(&screen);
    let (browser, browser_row) = tab_cell(&screen, ViewIcon::Browser);
    assert!(
        browser_row > row,
        "the icon is under the rail's button, one per row:\n{}",
        ruler(&screen)
    );
    assert_eq!(
        browser,
        column + 1,
        "the icon's cell is the rail's glyph column:\n{}",
        ruler(&screen)
    );
    click(&mut term, browser, browser_row);
    term.wait_settled(std::time::Duration::from_millis(400));
    let screen = term.screen();
    let (_, before) = divider(&screen);
    assert!(
        right_of(&screen, before).contains("Browser"),
        "the click opened the column on the Browser tab:\n{}",
        ruler(&screen)
    );
    // The words of the tab's first line: as many as the column has room for.
    let hint = |screen: &str, column: u16| {
        let column = right_of(screen, column);
        column
            .lines()
            .find_map(|line| line.find(&FIRST_WORDS[..FIRST]).and_then(|at| line.get(at..)))
            .map_or_else(
                || panic!("the Browser tab says why it shows no page:\n{}", ruler(screen)),
                |line| line.trim_end().chars().count(),
            )
    };
    let narrow = hint(&screen, before);
    term.send(&mouse('M', 0, before, 10));
    term.send(&mouse('M', 32, 70, 10));
    term.send(&mouse('m', 0, 70, 10));
    term.wait_settled(std::time::Duration::from_millis(500));
    let screen = term.screen();
    let (_, after) = divider(&screen);
    assert!(
        after < before,
        "the column grew (divider {before} -> {after}):\n{}",
        ruler(&screen)
    );
    assert!(
        right_of(&screen, after).contains("Browser"),
        "the Browser header is still the column's:\n{}",
        ruler(&screen)
    );
    let wide = hint(&screen, after);
    assert!(
        wide > narrow,
        "the Browser view re-derived its width (hint {narrow} -> {wide} cells):\n{}",
        ruler(&screen)
    );
    term.quit();
}
