//! The Board's tests: the scan (when it reads, what it shows, what it marks), the keys and the mouse, and the drawing of a
//! card and of the details. The pty test of the tab is `spidair/tests/it/board_pty.rs`.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{BoardView, CHANGES_DIR, Cursor, Row, SCAN_EVERY};
use crate::panel::side::{RenderCtx, SideView};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn shift(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::SHIFT)
}

fn card(status: &str, summary: &str) -> String {
    format!("# A card\n\nstatus: {status}\nsummary: {summary}\n")
}

/// A repository whose change records are `files` (name, text), with no commit.
fn repo(files: &[(&str, String)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temp dir");
    git(dir.path(), &["init", "-q"]);
    let changes = dir.path().join(CHANGES_DIR);
    fs::create_dir_all(&changes).expect("the changes folder");
    for (name, text) in files {
        fs::write(changes.join(name), text).expect("a card");
    }
    dir
}

/// Runs `git` in `root`, with the identity a commit needs.
fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A shown Board on `root`, scanned.
fn shown(root: &Path, now: Instant) -> BoardView {
    let mut board = BoardView::new();
    board.set_cwd(root.to_path_buf());
    board.tick_shown(now, true);
    board
}

fn titles(board: &BoardView, row: Row) -> Vec<String> {
    board
        .row_items(row)
        .into_iter()
        .map(|i| board.cards()[i].id.clone())
        .collect()
}

#[test]
fn a_shown_board_reads_the_cards_into_their_rows_and_skips_the_rest() {
    let dir = repo(&[
        ("2026-12-20-dep.md", card("backlog", "failed at budget")),
        ("2026-12-19-review.md", card("review", "ready")),
        ("2026-12-18-old.md", "# No status here\n".to_owned()),
        ("2026-12-17-merged.md", card("done", "merged")),
    ]);
    let board = shown(dir.path(), Instant::now());
    assert_eq!(titles(&board, Row::Backlog), ["2026-12-20-dep"]);
    assert_eq!(titles(&board, Row::Review), ["2026-12-19-review"]);
    assert_eq!(titles(&board, Row::Done), ["2026-12-17-merged"]);
    assert_eq!(board.cards().len(), 3, "the file without a status line is not a card");
}

#[test]
fn a_hidden_board_reads_nothing_and_has_no_timer() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let now = Instant::now();
    let mut board = BoardView::new();
    board.set_cwd(dir.path().to_path_buf());
    assert!(!board.tick_shown(now, false), "a hidden tab reads nothing");
    assert_eq!(board.cards().len(), 0);
    assert_eq!(
        board.deadline_shown(now, false),
        None,
        "a hidden tab schedules no wake-up"
    );
    assert!(!board.tick_shown(now + SCAN_EVERY * 3, false));
    assert_eq!(board.cards().len(), 0);
}

#[test]
fn a_shown_board_rescans_every_five_seconds_and_reports_only_a_change() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let now = Instant::now();
    let mut board = shown(dir.path(), now);
    assert_eq!(board.deadline_shown(now, true), Some(now + SCAN_EVERY));
    fs::write(
        dir.path().join(CHANGES_DIR).join("2026-12-20-a.md"),
        card("review", "a"),
    )
    .expect("write");
    assert!(
        !board.tick_shown(now + Duration::from_secs(1), true),
        "no scan before the interval"
    );
    assert!(
        board.tick_shown(now + SCAN_EVERY, true),
        "the change is seen at the interval"
    );
    assert_eq!(titles(&board, Row::Review), ["2026-12-20-a"]);
    assert!(!board.tick_shown(now + SCAN_EVERY * 2, true), "no change, no redraw");
}

#[test]
fn a_card_is_marked_unsaved_while_git_sees_a_change_to_it() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "a card"]);
    let now = Instant::now();
    let mut board = shown(dir.path(), now);
    assert!(!board.cards()[0].unsaved, "a committed card is saved");
    fs::write(
        dir.path().join(CHANGES_DIR).join("2026-12-20-a.md"),
        card("review", "moved"),
    )
    .expect("write");
    board.tick_shown(now + SCAN_EVERY, true);
    assert!(board.cards()[0].unsaved, "an uncommitted move is unsaved");
}

#[test]
fn left_and_right_select_in_the_row_and_scroll_it() {
    let files: Vec<(String, String)> = (0..30)
        .map(|i| (format!("2026-12-{:02}-done-{i:02}.md", 1 + i % 28), card("done", "d")))
        .collect();
    let refs: Vec<(&str, String)> = files.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    let dir = repo(&refs);
    let mut board = shown(dir.path(), Instant::now());
    assert_eq!(titles(&board, Row::Done).len(), 30, "the Done row has no limit");
    board.on_key(key(KeyCode::Down));
    for _ in 0..25 {
        assert!(board.on_key(key(KeyCode::Right)));
    }
    assert_eq!(board.cursor(), Cursor { row: 6, index: 25 });
    board.on_key(key(KeyCode::Left));
    assert_eq!(board.cursor().index, 24);
    board.on_key(key(KeyCode::Left));
    board.on_key(key(KeyCode::Left));
    assert_eq!(board.cursor().index, 22);
}

#[test]
fn up_and_down_move_to_the_nearest_card_of_the_next_row() {
    let dir = repo(&[
        ("2026-12-20-n.md", card("needs-you", "n")),
        ("2026-12-19-b1.md", card("backlog", "b")),
        ("2026-12-18-b2.md", card("backlog", "b")),
        ("2026-12-17-r.md", card("review", "r")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Right));
    board.on_key(key(KeyCode::Down));
    assert_eq!(board.cursor(), Cursor { row: 1, index: 0 }, "Backlog's first card");
    board.on_key(key(KeyCode::Right));
    board.on_key(key(KeyCode::Down));
    assert_eq!(
        board.cursor(),
        Cursor { row: 5, index: 0 },
        "the empty rows are passed: Review has the card"
    );
    board.on_key(key(KeyCode::Up));
    assert_eq!(board.cursor().row, 1);
}

#[test]
fn enter_opens_a_card_and_esc_closes_it_and_the_panel_keeps_the_esc_otherwise() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    assert!(!board.takes_esc(), "a list has no inner focus: esc leaves the panel");
    board.on_key(key(KeyCode::Down));
    board.on_key(key(KeyCode::Enter));
    assert!(board.open_card().is_some());
    assert!(board.takes_esc());
    board.on_key(key(KeyCode::Esc));
    assert!(board.open_card().is_none() && !board.takes_esc());
}

#[test]
fn shifted_arrows_do_nothing_in_p1_and_are_not_typed_into_the_prompt() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-b.md", card("review", "b")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    let before = board.cursor();
    assert!(board.on_key(shift(KeyCode::Down)));
    assert!(board.on_key(shift(KeyCode::Right)));
    assert_eq!(board.cursor(), before, "the moves and the reorder are P2's");
    assert_eq!(titles(&board, Row::Backlog), ["2026-12-20-a"]);
}

#[test]
fn needs_you_is_the_needs_you_cards_only_and_the_full_width_asks_for_the_whole_panel() {
    let dir = repo(&[
        ("2026-12-20-n.md", card("needs-you", "n")),
        ("2026-12-19-b.md", card("backlog", "b")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    assert_eq!(titles(&board, Row::NeedsYou), ["2026-12-20-n"]);
    assert_eq!(board.badge(), crate::panel::side::Badge::Count(1));
    assert_eq!(board.wanted_width(120), None);
    board.set_full(true);
    assert_eq!(board.wanted_width(120), Some(120));
}

#[test]
fn a_click_selects_a_card_and_a_second_click_opens_it() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-b.md", card("backlog", "b")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    let mut buf = Buffer::empty(Rect::new(0, 0, 100, 12));
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    board.render(Rect::new(0, 0, 100, 12), &mut buf, &cx);
    // The second card of Backlog: row 1 (Backlog) is the second band; its second card starts after the label column.
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 13 + 25 + 2,
        row: 4 + 1,
        modifiers: KeyModifiers::NONE,
    };
    assert!(board.on_mouse(click, Rect::new(0, 0, 100, 12), Wheel::default()));
    assert_eq!(board.cursor(), Cursor { row: 1, index: 1 });
    assert!(board.open_card().is_none());
    assert!(board.on_mouse(click, Rect::new(0, 0, 100, 12), Wheel::default()));
    assert_eq!(board.open_card().map(|c| c.id.as_str()), Some("2026-12-19-b"));
}

#[test]
fn the_selected_card_is_a_fill_with_half_blocks_and_the_ascii_tier_uses_reverse_video() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 8);
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    board.render(area, &mut buf, &cx);
    let top: String = (0..30).map(|x| buf[(13 + x, 4)].symbol().to_owned()).collect();
    assert!(
        top.starts_with('▗') && top.contains('▄'),
        "a half-block top edge: {top:?}"
    );
    let mut ascii = Buffer::empty(area);
    board.render(
        area,
        &mut ascii,
        &RenderCtx {
            icons: IconMode::Ascii,
            ..cx
        },
    );
    assert!(
        ascii[(14, 5)].modifier.contains(ratatui::style::Modifier::REVERSED),
        "the ascii tier fills the selected card with reverse video"
    );
}

#[test]
fn a_card_shows_its_title_and_the_board_marks_an_empty_board_quietly() {
    let dir = repo(&[("2026-12-20-dep-shlex.md", card("backlog", "shlex failed at budget"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let area = Rect::new(0, 0, 80, 8);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    board.render(
        area,
        &mut buf,
        &RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Unicode,
        },
    );
    let line: String = (0..80).map(|x| buf[(x, 5)].symbol().to_owned()).collect();
    assert!(line.contains("A card"), "the card's title is drawn: {line:?}");
    let empty = repo(&[]);
    let quiet = shown(empty.path(), Instant::now());
    assert_eq!(quiet.meta(), "");
    assert_eq!(quiet.badge(), crate::panel::side::Badge::None);
}

#[test]
fn a_board_outside_a_repository_has_no_cards_and_no_error() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let board = shown(dir.path(), Instant::now());
    assert_eq!(board.cards().len(), 0);
}

#[test]
fn p1_writes_no_card_file_and_no_key_approves_a_card() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let file = dir.path().join(CHANGES_DIR).join("2026-12-20-a.md");
    let before = fs::read_to_string(&file).expect("the card");
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    board.on_key(key(KeyCode::Enter));
    board.on_key(key(KeyCode::Enter));
    board.on_key(key(KeyCode::Esc));
    board.on_key(shift(KeyCode::Down));
    board.on_key(shift(KeyCode::Right));
    assert_eq!(
        fs::read_to_string(&file).expect("the card"),
        before,
        "the Board's keys write no card"
    );
}

/// Draws the Board at 100x13 (three cards a row, the last line for the scrollbar) and returns its lines.
fn lines(board: &mut BoardView) -> Vec<String> {
    let area = Rect::new(0, 0, 100, 13);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    board.render(area, &mut buf, &cx);
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn mouse(board: &mut BoardView, kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers,
    };
    assert!(board.on_mouse(event, Rect::new(0, 0, 100, 13), Wheel::default()));
}

/// Ten backlog cards under one card that needs the operator, where the cursor starts.
fn wide_rows() -> tempfile::TempDir {
    let mut files: Vec<(String, String)> = (0..10)
        .map(|i| (format!("2026-12-01-b{i}.md"), card("backlog", &format!("item {i}"))))
        .collect();
    files.push(("2026-12-01-q.md".to_owned(), card("needs-you", "question")));
    let refs: Vec<(&str, String)> = files.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    repo(&refs)
}

#[test]
fn a_horizontal_wheel_or_shift_wheel_scrolls_the_row_under_the_pointer_and_it_stays() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    let first = lines(&mut board);
    // The pointer is on Backlog (the second band); the cursor is on Needs you.
    mouse(&mut board, MouseEventKind::ScrollRight, 20, 5, KeyModifiers::NONE);
    mouse(&mut board, MouseEventKind::ScrollDown, 20, 5, KeyModifiers::SHIFT);
    let after = lines(&mut board);
    assert_ne!(first[6], after[6], "the Backlog row moved");
    assert_eq!(first[2], after[2], "the cursor's row did not");
    assert_eq!(after[6], lines(&mut board)[6], "a redraw keeps what the wheel scrolled");
    assert_eq!(board.cursor(), Cursor { row: 0, index: 0 });
    mouse(&mut board, MouseEventKind::ScrollLeft, 20, 5, KeyModifiers::NONE);
    mouse(&mut board, MouseEventKind::ScrollUp, 20, 5, KeyModifiers::SHIFT);
    assert_eq!(first[6], lines(&mut board)[6]);
}

#[test]
fn the_wheel_scrolls_the_cursors_row_past_the_selected_card_and_a_key_brings_it_back() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let first = lines(&mut board);
    mouse(&mut board, MouseEventKind::ScrollRight, 20, 5, KeyModifiers::NONE);
    assert_ne!(first[6], lines(&mut board)[6], "the selected card may leave the screen");
    board.on_key(key(KeyCode::Left));
    assert_eq!(first[6], lines(&mut board)[6]);
}

#[test]
fn a_row_that_does_not_fit_has_a_scrollbar_at_the_bottom_and_a_click_on_it_jumps() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let first = lines(&mut board);
    assert!(first[12].starts_with("Backlog"), "{}", first[12]);
    assert!(first[12].contains('━'), "{}", first[12]);
    mouse(
        &mut board,
        MouseEventKind::Down(MouseButton::Left),
        99,
        12,
        KeyModifiers::NONE,
    );
    let end = lines(&mut board);
    assert!(end[12].ends_with('━'), "{}", end[12]);
    assert_ne!(first[6], end[6]);
}
