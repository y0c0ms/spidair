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
use crate::theme::{Theme, Token};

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
    board.settle();
    board
}

/// The scan that is due at `now`, to its end; whether the cards changed.
fn rescan(board: &mut BoardView, now: Instant) -> bool {
    board.tick_shown(now, true) | board.settle()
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
    let mut board = shown(dir.path(), Instant::now());
    // These cards have fixed dates: the old done ones show too.
    board.old.shown = true;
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
    assert!(board.scanning.is_none(), "nor one under way");
    assert!(
        rescan(&mut board, now + SCAN_EVERY),
        "the change is seen at the interval"
    );
    assert_eq!(titles(&board, Row::Review), ["2026-12-20-a"]);
    assert!(!rescan(&mut board, now + SCAN_EVERY * 2), "no change, no redraw");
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
    rescan(&mut board, now + SCAN_EVERY);
    assert!(board.cards()[0].unsaved, "an uncommitted move is unsaved");
}

#[test]
fn left_and_right_select_in_the_row_and_scroll_it() {
    let files: Vec<(String, String)> = (0..30)
        .map(|i| {
            let name = format!("2026-12-{:02}-done-{i:02}.md", 1 + i % 28);
            (name, card("done", &format!("item-{i:02}")))
        })
        .collect();
    let refs: Vec<(&str, String)> = files.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    let dir = repo(&refs);
    let mut board = shown(dir.path(), Instant::now());
    // These cards have fixed dates: the old done ones show too.
    board.old.shown = true;
    assert_eq!(titles(&board, Row::Done).len(), 30, "the Done row has no limit");
    board.on_key(key(KeyCode::Down));
    for _ in 0..25 {
        assert!(board.on_key(key(KeyCode::Right)));
    }
    assert_eq!(board.cursor(), Cursor { row: 6, index: 25 });
    // Newest id first: days 28 down to 3 hold one card each, so the 26th card is day 3's, number 2.
    let drawn = lines(&mut board).join("\n");
    assert!(
        drawn.contains("item-02"),
        "the row scrolled to the selected card:\n{drawn}"
    );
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
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..click
    };
    for event in [click, up] {
        assert!(board.on_mouse(event, Rect::new(0, 0, 100, 12), Wheel::default()));
    }
    assert_eq!(board.cursor(), Cursor { row: 1, index: 1 });
    assert!(board.open_card().is_none());
    for event in [click, up] {
        assert!(board.on_mouse(event, Rect::new(0, 0, 100, 12), Wheel::default()));
    }
    assert_eq!(board.open_card().map(|c| c.id.as_str()), Some("2026-12-19-b"));
}

#[test]
fn the_selected_card_is_a_fill_with_half_blocks_and_the_ascii_tier_uses_reverse_video() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 9);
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
    let area = Rect::new(0, 0, 80, 9);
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
    // A card is there to be read, but the folder is no repository.
    let changes = dir.path().join(CHANGES_DIR);
    fs::create_dir_all(&changes).expect("the changes folder");
    fs::write(changes.join("2026-12-20-a.md"), card("backlog", "a")).expect("a card");
    let board = shown(dir.path(), Instant::now());
    assert_eq!(board.cards().len(), 0);
}

#[test]
fn selecting_and_opening_cards_writes_no_card_file() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let file = dir.path().join(CHANGES_DIR).join("2026-12-20-a.md");
    let before = fs::read_to_string(&file).expect("the card");
    let mut board = shown(dir.path(), Instant::now());
    for code in [
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Enter,
        KeyCode::Right,
        KeyCode::Left,
    ] {
        board.on_key(key(code));
    }
    assert_eq!(fs::read_to_string(&file).expect("the card"), before);
}

/// Draws the Board at 100x13 (three cards a row, the scrollbar above the status line) and returns its lines.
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
    assert!(first[11].starts_with("Backlog"), "{}", first[11]);
    assert!(first[11].contains('█'), "{}", first[11]);
    mouse(
        &mut board,
        MouseEventKind::Down(MouseButton::Left),
        99,
        11,
        KeyModifiers::NONE,
    );
    let end = lines(&mut board);
    assert!(end[11].ends_with('█'), "{}", end[11]);
    assert_ne!(first[6], end[6]);
}

/// Draws the Board at `width` x `height` and returns its lines.
fn draw_at(board: &mut BoardView, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    board.render(area, &mut buf, &cx);
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// A left button event at a cell; a press, a move or the release.
fn button(board: &mut BoardView, kind: fn(MouseButton) -> MouseEventKind, column: u16, row: u16) {
    mouse(board, kind(MouseButton::Left), column, row, KeyModifiers::NONE);
}

fn text(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(CHANGES_DIR).join(name)).expect("the card")
}

#[test]
fn shift_down_and_up_move_the_card_to_the_next_row_with_a_history_line() {
    let dir = repo(&[(
        "2026-12-20-a.md",
        format!("{}rank: 4\n\n## History\n- created\n", card("backlog", "a")),
    )]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    assert!(board.on_key(shift(KeyCode::Down)));
    let moved = text(dir.path(), "2026-12-20-a.md");
    assert!(moved.contains("status: proposed\n"), "{moved}");
    assert!(
        !moved.contains("rank:"),
        "a rank is a place in the row it left: {moved}"
    );
    assert!(moved.contains("- created\n- 20"), "{moved}");
    assert!(moved.contains("UTC operator (board): Backlog -> Proposed\n"), "{moved}");
    assert_eq!(
        board.cursor(),
        Cursor { row: 2, index: 0 },
        "the cursor follows the card"
    );
    assert_eq!(board.notice(), Some("Moved to Proposed: A card"));
    assert!(board.on_key(shift(KeyCode::Up)));
    assert_eq!(titles(&board, Row::Backlog), ["2026-12-20-a"]);
    // Past the first and the last row there is nowhere to go.
    board.on_key(shift(KeyCode::Up));
    board.on_key(shift(KeyCode::Up));
    assert_eq!(titles(&board, Row::NeedsYou), ["2026-12-20-a"]);
    for _ in 0..9 {
        board.on_key(shift(KeyCode::Down));
    }
    assert_eq!(titles(&board, Row::Done), ["2026-12-20-a"]);
}

#[test]
fn shift_left_and_right_reorder_the_card_by_rewriting_rank_lines() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-b.md", card("backlog", "b")),
        ("2026-12-18-c.md", card("backlog", "c")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    board.on_key(shift(KeyCode::Right));
    assert_eq!(
        titles(&board, Row::Backlog),
        ["2026-12-19-b", "2026-12-20-a", "2026-12-18-c"]
    );
    assert_eq!(board.cursor(), Cursor { row: 1, index: 1 });
    assert!(text(dir.path(), "2026-12-19-b.md").contains("rank: 10\n"));
    assert!(text(dir.path(), "2026-12-20-a.md").contains("rank: 20\n"));
    assert_eq!(
        text(dir.path(), "2026-12-18-c.md"),
        card("backlog", "c"),
        "a card after the swap is not written"
    );
    board.on_key(shift(KeyCode::Left));
    assert_eq!(
        titles(&board, Row::Backlog),
        ["2026-12-20-a", "2026-12-19-b", "2026-12-18-c"]
    );
    board.on_key(shift(KeyCode::Left));
    assert_eq!(board.cursor().index, 0, "the first card goes no further back");
}

#[test]
fn a_move_over_a_card_changed_on_disk_is_refused_and_says_so() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let changed = card("backlog", "edited elsewhere");
    fs::write(dir.path().join(CHANGES_DIR).join("2026-12-20-a.md"), &changed).expect("write");
    board.on_key(shift(KeyCode::Down));
    assert_eq!(text(dir.path(), "2026-12-20-a.md"), changed, "not written");
    assert_eq!(board.notice(), Some("Not written, the file changed on disk: A card"));
    assert_eq!(board.cards()[0].summary, "edited elsewhere", "read again");
    board.on_key(shift(KeyCode::Down));
    assert!(text(dir.path(), "2026-12-20-a.md").contains("status: proposed"));
}

#[test]
fn a_card_dragged_to_another_row_moves_on_the_release_and_the_row_is_lit_until_then() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    draw_at(&mut board, 100, 30);
    // The card is on Backlog, the second band (lines 4 to 7); Approved is the fourth (12 to 15).
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 30, 13);
    let lines = draw_at(&mut board, 100, 30);
    assert!(lines[13].contains("Move here"), "{}", lines[13]);
    assert_eq!(lines[29].trim_end(), "Release to move to Approved · esc cancels");
    assert_eq!(text(dir.path(), "2026-12-20-a.md"), card("backlog", "a"), "not yet");
    button(&mut board, MouseEventKind::Up, 30, 13);
    assert!(text(dir.path(), "2026-12-20-a.md").contains("status: approved\n"));
    assert!(board.open_card().is_none(), "a drag opens nothing");
    let lines = draw_at(&mut board, 100, 30);
    assert_eq!(lines[29].trim_end(), "Moved to Approved: A card");
}

#[test]
fn a_release_outside_every_row_an_esc_or_a_lost_release_moves_nothing() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    draw_at(&mut board, 100, 30);
    // Released on the status line, below the rows.
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 20, 29);
    assert_eq!(draw_at(&mut board, 100, 30)[29].trim_end(), "Release here to cancel");
    button(&mut board, MouseEventKind::Up, 20, 29);
    // Esc during the drag is the Board's: it ends the drag, and the release after it does nothing.
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 20, 13);
    assert!(board.takes_esc());
    assert!(board.on_key(key(KeyCode::Esc)));
    assert!(!board.takes_esc());
    // A lost release (F30): a key ends the drag, and a later release drops nothing.
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 20, 13);
    board.on_key(key(KeyCode::Right));
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 20,
        row: 13,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!board.on_mouse(up, Rect::new(0, 0, 100, 30), Wheel::default()));
    // Losing the panel's focus ends it too.
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 20, 13);
    board.lost_focus();
    assert!(!board.on_mouse(up, Rect::new(0, 0, 100, 30), Wheel::default()));
    assert_eq!(text(dir.path(), "2026-12-20-a.md"), card("backlog", "a"));
}

#[test]
fn the_scrollbar_thumb_drags_the_row_and_follows_the_pointer() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let first = draw_at(&mut board, 100, 13);
    let cells = |line: &str| {
        (
            line.chars().position(|c| c == '█').expect("a thumb"),
            line.chars().filter(|c| *c == '█').count(),
        )
    };
    // 87 cells of track after the names, three of ten cards on screen: a thumb of 26 cells.
    assert_eq!(cells(&first[11]), (13, 26));
    // Pressed on its sixth cell: it does not jump.
    button(&mut board, MouseEventKind::Down, 18, 11);
    assert_eq!(cells(&draw_at(&mut board, 100, 13)[11]), (13, 26));
    // Moved by a little: the thumb follows the pointer cell by cell, the cards by whole cards.
    button(&mut board, MouseEventKind::Drag, 21, 11);
    let nudged = draw_at(&mut board, 100, 13);
    assert_eq!(cells(&nudged[11]), (16, 26));
    assert_eq!(nudged[6], first[6], "less than half a card: the row stays");
    // Far past the track and off the bar's line: the end.
    button(&mut board, MouseEventKind::Drag, 99, 2);
    let end = draw_at(&mut board, 100, 13);
    assert_eq!(cells(&end[11]), (74, 26));
    assert!(end[6].starts_with("‹ 10 "), "the last cards: {}", end[6]);
    button(&mut board, MouseEventKind::Drag, 0, 11);
    assert_eq!(draw_at(&mut board, 100, 13)[6], first[6]);
    button(&mut board, MouseEventKind::Up, 0, 11);
    let after = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: 99,
        row: 11,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!board.on_mouse(after, Rect::new(0, 0, 100, 13), Wheel::default()));
    assert_eq!(
        draw_at(&mut board, 100, 13)[6],
        first[6],
        "released: the thumb is let go"
    );
}

#[test]
fn the_wheel_over_the_scrollbar_scrolls_its_row_sideways() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    let first = draw_at(&mut board, 100, 13);
    // On the row's name beside the track, with a plain vertical wheel (a Konsole sends no other).
    mouse(&mut board, MouseEventKind::ScrollDown, 2, 11, KeyModifiers::NONE);
    let after = draw_at(&mut board, 100, 13);
    assert_ne!(after[6], first[6]);
    assert_eq!(after[2], first[2], "the rows did not scroll up or down");
    mouse(&mut board, MouseEventKind::ScrollUp, 50, 11, KeyModifiers::NONE);
    assert_eq!(draw_at(&mut board, 100, 13)[6], first[6]);
}

#[test]
fn a_row_with_cards_off_screen_has_a_scrollbar_though_another_row_is_active() {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    // The cursor is on Needs you, which fits: the bar is Backlog's, the row that does not.
    let lines = draw_at(&mut board, 100, 13);
    assert!(lines[11].starts_with("Backlog"), "{}", lines[11]);
}

/// Draws the Board and returns the buffer, for its styles.
fn buffer(board: &mut BoardView, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    board.render(area, &mut buf, &cx);
    buf
}

/// The cells `from..to` of a line.
fn span(line: &str, from: usize, to: usize) -> String {
    line.chars().skip(from).take(to - from).collect()
}

/// The first cell and the length of the thumb on a line.
fn thumb_on(line: &str) -> (usize, usize) {
    (
        line.chars().position(|c| c == '█').expect("a thumb"),
        line.chars().filter(|c| *c == '█').count(),
    )
}

fn event(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// Ten backlog cards, the cursor on the first: the bar is Backlog's (lines: status 12, bar 11, track 13..100).
fn on_backlog() -> (tempfile::TempDir, BoardView) {
    let dir = wide_rows();
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    draw_at(&mut board, 100, 13);
    (dir, board)
}

#[test]
fn a_press_on_the_track_brings_the_thumbs_middle_there_and_one_on_the_thumb_does_not_move_it() {
    let (_dir, mut board) = on_backlog();
    // The thumb is cells 13..39: the cell after it is track, and the thumb's middle (13 cells in) comes to it.
    button(&mut board, MouseEventKind::Down, 39, 11);
    assert_eq!(thumb_on(&draw_at(&mut board, 100, 13)[11]), (26, 26));
    button(&mut board, MouseEventKind::Up, 39, 11);
    let (_dir, mut board) = on_backlog();
    button(&mut board, MouseEventKind::Down, 63, 11);
    assert_eq!(thumb_on(&draw_at(&mut board, 100, 13)[11]), (50, 26));
    button(&mut board, MouseEventKind::Up, 63, 11);
    // Released, the thumb is where its cards are: the fourth of seven places.
    assert_eq!(thumb_on(&draw_at(&mut board, 100, 13)[11]), (47, 26));
    // Pressed on its third cell, away from the track's start, it stays where it is.
    button(&mut board, MouseEventKind::Down, 49, 11);
    assert_eq!(thumb_on(&draw_at(&mut board, 100, 13)[11]), (47, 26));
}

#[test]
fn a_thumb_snaps_to_the_nearest_card_and_reaches_the_end_of_the_track() {
    let (_dir, mut board) = on_backlog();
    let first = draw_at(&mut board, 100, 13)[6].clone();
    // Seven places over 61 cells: five cells are past the middle of the first step, four are not.
    button(&mut board, MouseEventKind::Down, 18, 11);
    button(&mut board, MouseEventKind::Drag, 22, 11);
    assert_eq!(draw_at(&mut board, 100, 13)[6], first);
    button(&mut board, MouseEventKind::Drag, 23, 11);
    let one = draw_at(&mut board, 100, 13)[6].clone();
    assert!(one.starts_with("‹ 10 ›"), "{one}");
    assert!(one.contains("item 8"), "the second card is first: {one}");
    button(&mut board, MouseEventKind::Up, 23, 11);
    assert_eq!(
        thumb_on(&draw_at(&mut board, 100, 13)[11]),
        (21, 26),
        "one place of seven"
    );
    button(&mut board, MouseEventKind::Down, 22, 11);
    button(&mut board, MouseEventKind::Drag, 99, 11);
    button(&mut board, MouseEventKind::Up, 99, 11);
    assert_eq!(thumb_on(&draw_at(&mut board, 100, 13)[11]), (74, 26), "against the end");
}

#[test]
fn the_wheel_scrolls_the_rows_down_and_on() {
    let (_dir, mut board) = on_backlog();
    let top = |board: &mut BoardView| draw_at(board, 100, 13)[1].clone();
    mouse(&mut board, MouseEventKind::ScrollDown, 20, 2, KeyModifiers::NONE);
    assert!(top(&mut board).starts_with("Backlog"), "one row down");
    mouse(&mut board, MouseEventKind::ScrollDown, 20, 2, KeyModifiers::NONE);
    assert!(top(&mut board).starts_with("Proposed"), "and one more");
}

#[test]
fn the_status_line_is_no_part_of_the_scrollbar() {
    let (_dir, mut board) = on_backlog();
    let press = event(MouseEventKind::Down(MouseButton::Left), 30, 12);
    assert!(!board.grabs_press(press, Rect::new(0, 0, 100, 13)));
    // A wheel there scrolls the rows, not the bar's row.
    mouse(&mut board, MouseEventKind::ScrollDown, 30, 12, KeyModifiers::NONE);
    assert!(draw_at(&mut board, 100, 13)[1].starts_with("Backlog"));
}

#[test]
fn a_press_is_held_only_on_a_card_or_the_scrollbar() {
    let (_dir, board) = on_backlog();
    let body = Rect::new(0, 0, 100, 13);
    let left = MouseEventKind::Down(MouseButton::Left);
    assert!(board.grabs_press(event(left, 20, 5), body), "a card");
    assert!(board.grabs_press(event(left, 30, 11), body), "the track");
    assert!(!board.grabs_press(event(left, 3, 5), body), "a row's name");
    assert!(!board.grabs_press(event(left, 95, 5), body), "no card there");
    assert!(!board.grabs_press(event(MouseEventKind::Down(MouseButton::Right), 20, 5), body));
    assert!(!board.grabs_press(event(MouseEventKind::ScrollDown, 20, 5), body));
}

#[test]
fn a_card_only_pressed_is_not_a_drag_yet() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-b.md", card("backlog", "b")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    draw_at(&mut board, 100, 30);
    button(&mut board, MouseEventKind::Down, 20, 5);
    let lines = draw_at(&mut board, 100, 30);
    assert!(lines[29].starts_with("Drag a card"), "{}", lines[29]);
    // The pressed card keeps its fill, and the other one has its outline.
    assert_eq!(span(&lines[4], 13, 14), "▗", "{}", lines[4]);
    assert_eq!(span(&lines[4], 38, 39), "┌", "{}", lines[4]);
    assert!(!board.takes_esc());
    // Off the card but on its own row: a drag, with nowhere to go yet.
    button(&mut board, MouseEventKind::Drag, 70, 5);
    let lines = draw_at(&mut board, 100, 30);
    assert_eq!(lines[29].trim_end(), "Drop on another row · esc cancels");
    assert!(!lines.iter().any(|l| l.contains("Move here")));
    assert_eq!(
        span(&lines[4], 13, 14),
        "┌",
        "the card held away is drawn faint: {}",
        lines[4]
    );
}

#[test]
fn a_selected_card_dragged_away_and_back_is_not_opened() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    draw_at(&mut board, 100, 30);
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Drag, 20, 13);
    button(&mut board, MouseEventKind::Drag, 20, 5);
    button(&mut board, MouseEventKind::Up, 20, 5);
    assert!(board.open_card().is_none());
}

#[test]
fn a_release_elsewhere_moves_the_card_even_with_no_move_reported() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    draw_at(&mut board, 100, 30);
    button(&mut board, MouseEventKind::Down, 20, 5);
    button(&mut board, MouseEventKind::Up, 20, 13);
    assert!(text(dir.path(), "2026-12-20-a.md").contains("status: approved\n"));
}

#[test]
fn rows_that_scroll_under_a_held_card_carry_it() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    board.on_key(key(KeyCode::Down));
    draw_at(&mut board, 100, 13);
    button(&mut board, MouseEventKind::Down, 20, 5);
    mouse(&mut board, MouseEventKind::ScrollDown, 20, 5, KeyModifiers::NONE);
    let lines = draw_at(&mut board, 100, 13);
    assert!(lines[5].starts_with("Proposed"), "{}", lines[5]);
    assert_eq!(lines[12].trim_end(), "Release to move to Proposed · esc cancels");
    button(&mut board, MouseEventKind::Up, 20, 5);
    assert!(text(dir.path(), "2026-12-20-a.md").contains("status: proposed\n"));
}

#[test]
fn the_box_where_a_card_lands_follows_the_rows_cards_and_only_where_there_is_room() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-p.md", card("proposed", "p")),
        ("2026-12-18-r1.md", card("review", "r")),
        ("2026-12-17-r2.md", card("review", "r")),
        ("2026-12-16-r3.md", card("review", "r")),
    ]);
    let mut board = shown(dir.path(), Instant::now());
    draw_at(&mut board, 100, 30);
    button(&mut board, MouseEventKind::Down, 20, 5);
    // Proposed has one card: the box is after it. Lines 8 to 11.
    button(&mut board, MouseEventKind::Drag, 3, 9);
    let lines = draw_at(&mut board, 100, 30);
    let rule = "╌".repeat(22);
    assert_eq!(span(&lines[8], 38, 62), format!("┌{rule}┐"), "{}", lines[8]);
    assert_eq!(span(&lines[9], 38, 62), "╎      Move here       ╎", "{}", lines[9]);
    assert_eq!(span(&lines[11], 38, 62), format!("└{rule}┘"), "{}", lines[11]);
    assert_eq!(lines.iter().filter(|l| l.contains("Move here")).count(), 1);
    // Approved has none: the box is at the first place.
    button(&mut board, MouseEventKind::Drag, 3, 13);
    let lines = draw_at(&mut board, 100, 30);
    assert_eq!(span(&lines[13], 13, 37), "╎      Move here       ╎", "{}", lines[13]);
    // Review is full: its name is lit, and no box.
    button(&mut board, MouseEventKind::Drag, 3, 21);
    let lines = draw_at(&mut board, 100, 30);
    assert!(!lines.iter().any(|l| l.contains("Move here")), "{}", lines[21]);
    let buf = buffer(&mut board, 100, 30);
    let lit = |y: u16| buf[(0, y)].modifier.contains(ratatui::style::Modifier::REVERSED);
    assert!(lit(21), "Review's name");
    assert!(!lit(17) && !lit(25), "no other row's");
}

#[test]
fn the_rows_names_and_counts_say_where_cards_are_off_screen_and_where_the_cursor_is() {
    let (_dir, mut board) = on_backlog();
    let lines = draw_at(&mut board, 100, 13);
    assert!(lines[1].starts_with("Needs you"), "{}", lines[1]);
    assert_eq!(span(&lines[2], 0, 12).trim_end(), "1");
    assert!(lines[5].starts_with("Backlog"), "{}", lines[5]);
    assert_eq!(span(&lines[6], 0, 12).trim_end(), "10 ›");
    for _ in 0..9 {
        board.on_key(key(KeyCode::Right));
    }
    assert_eq!(span(&draw_at(&mut board, 100, 13)[6], 0, 12).trim_end(), "‹ 10");
    let buf = buffer(&mut board, 100, 13);
    let colour = |token| Theme::default().fg(token).fg.expect("a colour");
    assert_eq!(
        buf[(0, 5)].fg,
        colour(Token::Accent),
        "the cursor's row has its own colour"
    );
    assert_eq!(buf[(0, 1)].fg, colour(Token::Text));
}

#[test]
fn the_last_line_is_for_the_hint_only_when_there_are_cards_and_room() {
    let dir = repo(&[("2026-12-20-a.md", card("needs-you", "a"))]);
    let mut board = shown(dir.path(), Instant::now());
    let hint = |lines: &[String]| lines.iter().any(|l| l.contains("Drag a card"));
    assert!(!hint(&draw_at(&mut board, 100, 5)), "a card and no line to spare");
    let six = draw_at(&mut board, 100, 6);
    assert!(six[5].starts_with("Drag a card"), "{}", six[5]);
    // Eight lines: one band and the hint, not two bands.
    let eight = draw_at(&mut board, 100, 8);
    assert!(eight[7].starts_with("Drag a card"), "{}", eight[7]);
    assert!(!eight.iter().any(|l| l.starts_with("Backlog")), "{eight:?}");
}

#[test]
fn an_empty_board_says_why_under_its_rows_when_there_is_a_line_for_it() {
    let dir = repo(&[]);
    let mut board = shown(dir.path(), Instant::now());
    let ten = draw_at(&mut board, 100, 10);
    assert!(ten[9].starts_with("no cards yet"), "{ten:?}");
    assert!(!ten.iter().any(|l| l.contains("Drag a card")));
    let nine = draw_at(&mut board, 100, 9);
    assert!(!nine.iter().any(|l| l.contains("no cards yet")), "{nine:?}");
    // Higher than its seven rows of four lines: under them, wherever the panel ends.
    for height in 30..60 {
        let tall = draw_at(&mut board, 100, height);
        assert!(tall[29].starts_with("no cards yet"), "{height}: {tall:?}");
    }
}

#[test]
fn a_row_that_just_fits_has_no_scrollbar_of_its_own() {
    let mut files: Vec<(String, String)> = (0..4)
        .map(|i| (format!("2026-12-01-b{i}.md"), card("backlog", "b")))
        .collect();
    files.extend((0..3).map(|i| (format!("2026-12-01-n{i}.md"), card("needs-you", "n"))));
    let refs: Vec<(&str, String)> = files.iter().map(|(n, t)| (n.as_str(), t.clone())).collect();
    let dir = repo(&refs);
    let mut board = shown(dir.path(), Instant::now());
    // The cursor's row holds the three that fit: the bar is Backlog's.
    let lines = draw_at(&mut board, 100, 13);
    assert!(lines[11].starts_with("Backlog"), "{}", lines[11]);
    // No room for a track beside the names: no bar at all.
    let narrow = draw_at(&mut board, 13, 13);
    assert_eq!(narrow[11].trim(), "", "{narrow:?}");
}

#[test]
fn shifted_arrows_on_an_empty_row_are_still_the_boards() {
    let dir = repo(&[]);
    let mut board = shown(dir.path(), Instant::now());
    assert_eq!(board.cursor(), Cursor { row: 0, index: 0 }, "Needs you, empty");
    for code in [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right] {
        assert!(board.on_key(shift(code)), "{code:?} is not typed into the prompt");
    }
    assert!(
        !board.on_key(shift(KeyCode::Char('A'))),
        "a capital letter is the prompt's"
    );
}

#[test]
fn the_key_list_names_the_moves() {
    let keys: Vec<&str> = BoardView::new().key_help().iter().map(|k| k.key).collect();
    assert!(keys.contains(&"shift+↑↓") && keys.contains(&"shift+←→"), "{keys:?}");
}

#[test]
fn a_shown_board_has_a_card_selected_and_a_rescan_keeps_that_one() {
    let dir = repo(&[
        ("2026-12-19-b.md", card("backlog", "b")),
        ("2026-12-18-c.md", card("backlog", "c")),
        ("2026-12-17-d.md", card("review", "d")),
    ]);
    let now = Instant::now();
    let mut board = shown(dir.path(), now);
    let selected = |board: &BoardView| board.selected().map(|i| board.cards()[i].id.clone());
    assert_eq!(
        board.selected().map(|i| board.cards()[i].row),
        Row::ALL.iter().copied().find(|r| !board.row_items(*r).is_empty())
    );
    board.select(board.position_of("2026-12-18-c").unwrap());
    // A new card goes in front of it, and later its row changes on disk.
    let changes = dir.path().join(CHANGES_DIR);
    fs::write(changes.join("2026-12-20-a.md"), card("backlog", "a")).unwrap();
    assert!(rescan(&mut board, now + SCAN_EVERY));
    assert_eq!(selected(&board).as_deref(), Some("2026-12-18-c"));
    fs::write(changes.join("2026-12-18-c.md"), card("review", "c moved")).unwrap();
    rescan(&mut board, now + SCAN_EVERY * 2);
    assert_eq!(selected(&board).as_deref(), Some("2026-12-18-c"));
    // Its file goes: a card near it, and with the row empty one of another row.
    fs::remove_file(changes.join("2026-12-18-c.md")).unwrap();
    rescan(&mut board, now + SCAN_EVERY * 3);
    assert_eq!(selected(&board).as_deref(), Some("2026-12-17-d"));
    fs::remove_file(changes.join("2026-12-17-d.md")).unwrap();
    rescan(&mut board, now + SCAN_EVERY * 4);
    assert_eq!(selected(&board).as_deref(), Some("2026-12-20-a"));
    for name in ["2026-12-19-b.md", "2026-12-20-a.md"] {
        fs::remove_file(changes.join(name)).unwrap();
    }
    rescan(&mut board, now + SCAN_EVERY * 5);
    assert_eq!((selected(&board), board.cursor().index), (None, 0));
}

/// Git ran on the thread that draws and reads the keys: on a slow disk every key waited for it.
#[test]
fn a_scan_runs_beside_the_screen_and_the_board_says_that_it_reads() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    let now = Instant::now();
    let mut board = BoardView::new();
    board.set_cwd(dir.path().to_path_buf());
    assert!(!board.tick_shown(now, true), "the first tick only starts the scan");
    assert!(board.cards().is_empty() && board.scanning.is_some());
    assert!(draw_at(&mut board, 100, 10).join("\n").contains("Reading the cards"));
    assert_eq!(board.deadline_shown(now, true), Some(now + super::scan::POLL));
    assert!(board.settle());
    assert_eq!(board.cards().len(), 1);
    assert_eq!(board.deadline_shown(now, true), Some(now + SCAN_EVERY));
    // A folder without cards is told from one that is still being read.
    let empty = tempfile::tempdir().expect("a temp dir");
    board.set_cwd(empty.path().to_path_buf());
    assert!(draw_at(&mut board, 100, 10).join("\n").contains("Reading the cards"));
    assert!(rescan(&mut board, now), "the note changes");
    assert!(draw_at(&mut board, 100, 10).join("\n").contains("no cards yet"));
}

#[test]
fn open_details_stay_through_a_rescan_and_close_when_their_card_is_gone() {
    let dir = repo(&[
        ("2026-12-20-a.md", card("backlog", "a")),
        ("2026-12-19-b.md", card("backlog", "b")),
    ]);
    let now = Instant::now();
    let mut board = shown(dir.path(), now);
    board.on_key(key(KeyCode::Enter));
    assert_eq!(board.open_card().map(|c| c.id.as_str()), Some("2026-12-20-a"));
    let changes = dir.path().join(CHANGES_DIR);
    fs::write(changes.join("2026-12-19-b.md"), card("review", "b moved")).unwrap();
    rescan(&mut board, now + SCAN_EVERY);
    assert!(board.details_open(), "another card's change leaves them open");
    fs::remove_file(changes.join("2026-12-20-a.md")).unwrap();
    rescan(&mut board, now + SCAN_EVERY * 2);
    assert!(!board.details_open(), "there is no card to show");
}

#[test]
fn a_scan_that_began_before_a_move_does_not_bring_the_old_cards_back() {
    let dir = repo(&[("2026-12-20-a.md", card("backlog", "a"))]);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "a card"]);
    let now = Instant::now();
    let mut board = shown(dir.path(), now);
    board.tick_shown(now + SCAN_EVERY, true);
    assert!(board.scanning.is_some());
    board.move_to("2026-12-20-a", Row::Review.index());
    assert!(board.scanning.is_none(), "its answer is not taken");
    assert_eq!(titles(&board, Row::Review), ["2026-12-20-a"]);
    assert!(
        board.cards()[0].unsaved,
        "the move is not committed, without asking git"
    );
    rescan(&mut board, now + SCAN_EVERY);
    assert_eq!(titles(&board, Row::Review), ["2026-12-20-a"]);
}

/// A done card whose History ends on `day`.
fn done_on(day: &str) -> String {
    format!("# Done on {day}\n\nstatus: done\n\n## History\n- {day} 10:00 UTC merge-lead: landed\n")
}

#[test]
fn a_done_card_older_than_a_week_is_hidden_until_a_shows_it() {
    let days_ago = |days: i64| {
        let day = (time::OffsetDateTime::now_utc() - time::Duration::days(days)).date();
        format!("{:04}-{:02}-{:02}", day.year(), u8::from(day.month()), day.day())
    };
    let (week, older) = (days_ago(7), days_ago(8));
    let dir = repo(&[
        ("week.md", done_on(&week)),
        ("older.md", done_on(&older)),
        ("2026-01-02-by-name.md", "# Named\n\nstatus: done\n".to_owned()),
        (
            "merged.md",
            "# Merged\n\nMerged: 2026-01-03 as abc\nstatus: done\n".to_owned(),
        ),
        ("undated.md", "# Undated\n\nstatus: done\n".to_owned()),
        ("2026-01-04-todo.md", "# Waiting\n\nstatus: backlog\n".to_owned()),
    ]);
    let before = fs::read_dir(dir.path().join(CHANGES_DIR)).expect("folder").count();
    let mut board = shown(dir.path(), Instant::now());
    let ids = |board: &BoardView, row: Row| -> Vec<String> {
        let items = board.row_items(row);
        items.iter().map(|&at| board.cards()[at].id.clone()).collect()
    };
    assert_eq!(ids(&board, Row::Done), ["week", "undated"]);
    assert_eq!(
        ids(&board, Row::Backlog),
        ["2026-01-04-todo"],
        "only done cards age out"
    );
    assert_eq!(board.older(), (3, false));
    let lines = draw_at(&mut board, 120, 30);
    // Once, two rows under the name of the Done row.
    let at = |word: &str| lines.iter().position(|line| line.starts_with(word)).expect(word);
    assert_eq!(at("a: 3 older"), at("Done") + 2, "{lines:?}");
    assert_eq!(
        lines.iter().filter(|line| line.contains("older")).count(),
        1,
        "{lines:?}"
    );
    assert!(board.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)));
    assert_eq!(ids(&board, Row::Done).len(), 5);
    let drawn = draw_at(&mut board, 120, 30).join("\n");
    assert!(drawn.contains("a: hide old"), "{drawn}");
    assert!(board.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)));
    assert_eq!(ids(&board, Row::Done).len(), 2);
    assert_eq!(
        fs::read_dir(dir.path().join(CHANGES_DIR)).expect("folder").count(),
        before,
        "no file moves"
    );
}

#[test]
fn a_is_left_to_the_prompt_when_no_done_card_is_old() {
    let dir = repo(&[("undated.md", "# Undated\n\nstatus: done\n".to_owned())]);
    let mut board = shown(dir.path(), Instant::now());
    assert!(!board.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE)));
    assert!(!draw_at(&mut board, 120, 30).join("\n").contains("older"));
}

/// The wheel over an open card reads on in the card; the rows under it stay where they were.
#[test]
fn the_wheel_over_an_open_card_scrolls_the_card_and_not_the_rows() {
    let history: Vec<String> = (0..40).map(|i| format!("- line {i:02}")).collect();
    let history = history.join("\n");
    let text = format!("# A card\n\nstatus: backlog\nsummary: s\n\n## History\n{history}");
    let dir = repo(&[("2026-12-20-long.md", text)]);
    let mut board = shown(dir.path(), Instant::now());
    let rows = lines(&mut board);
    assert!(board.on_key(key(KeyCode::Enter)));
    let opened = lines(&mut board);
    mouse(&mut board, MouseEventKind::ScrollDown, 10, 5, KeyModifiers::NONE);
    let down = lines(&mut board);
    assert_ne!(down, opened, "the card moved");
    mouse(&mut board, MouseEventKind::ScrollLeft, 10, 5, KeyModifiers::NONE);
    assert_eq!(lines(&mut board), down, "a sideways wheel moves nothing");
    mouse(&mut board, MouseEventKind::ScrollUp, 10, 5, KeyModifiers::NONE);
    assert_eq!(lines(&mut board), opened, "and back");
    mouse(&mut board, MouseEventKind::ScrollDown, 10, 5, KeyModifiers::NONE);
    assert!(board.on_key(key(KeyCode::Esc)));
    assert_eq!(lines(&mut board), rows, "the rows did not move");
}
