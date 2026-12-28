//! Tests of the Notes tab: the list's order and ages, the keys and what they write, the one-confirmation delete, the
//! filter, the requests it hands the app, and the renders of the design's frames.

use crate::prompt_frame::icons::IconMode;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::render::{Section, State};
use super::*;
use crate::panel::notes::store::{self, Note, Store};
use crate::theme::{Theme, Token};
use time::{Date, Month, PrimitiveDateTime, Time, UtcOffset};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// One note of a seeded store, its age as the list shows it; no task list, so no count.
fn note(title: &str, hint: Option<&str>, age: Duration) -> Note {
    note_with(title, hint, age, 0, 0)
}

/// One note with `done` of its `total` boxes checked.
fn note_with(title: &str, hint: Option<&str>, age: Duration, done: usize, total: usize) -> Note {
    Note {
        path: PathBuf::from(format!("/home/op/notes/{}.md", title.to_lowercase().replace(' ', "-"))),
        title: title.to_owned(),
        hint: hint.map(str::to_owned),
        done,
        total,
        modified: SystemTime::now() - age,
        age,
    }
}

/// Three notes, newest first, one per age section: what the design's frames show. The ages are whole days or zero so
/// the sections are the same whenever the tests run — a few minutes of age can fall on the other side of midnight.
fn design_notes() -> Vec<Note> {
    vec![
        note_with(
            "paste this into the prompt",
            Some("needs_approval is checked in"),
            Duration::ZERO,
            2,
            5,
        ),
        note_with("tidy the panel", Some("first the header"), TWO_DAYS, 0, 3),
        note_with("ship the notes tab", None, EIGHT_DAYS, 5, 5),
    ]
}

/// A mixed set for the sections: two today, one this week, one older and complete.
fn mixed_notes() -> Vec<Note> {
    vec![
        note_with(
            "paste this into the prompt",
            Some("needs_approval is checked in"),
            Duration::ZERO,
            2,
            5,
        ),
        note_with(
            "buy oat milk",
            Some("the barista one, not the carton"),
            Duration::ZERO,
            0,
            2,
        ),
        note_with("tidy the panel", Some("first the header"), TWO_DAYS, 0, 3),
        note_with("ship the notes tab", None, EIGHT_DAYS, 5, 5),
    ]
}

/// Two whole days, and eight: one lands in `this week` at any hour, the other in `older`.
const TWO_DAYS: Duration = Duration::from_hours(48);
const EIGHT_DAYS: Duration = Duration::from_hours(192);

/// A view whose store holds `notes` and points into a fresh temp directory; nothing is on disk.
fn view_of(notes: Vec<Note>) -> (tempfile::TempDir, NotesView) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut view = NotesView::new();
    view.store = Store::seeded(store::notes_dir(dir.path()), notes);
    view.home = None;
    (dir, view)
}

/// A view of the design's notes at a fixed path, for the snapshots.
fn snapshot_view(notes: Vec<Note>) -> NotesView {
    let mut view = NotesView::new();
    view.store = Store::seeded(PathBuf::from("/home/op/projects/spidair-dev/.spidair/notes"), notes);
    view.home = None;
    view
}

/// A view of a real notes folder holding `notes` (file name, text), read in.
fn loaded(notes: &[(&str, &str)]) -> (tempfile::TempDir, NotesView, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = store::notes_dir(dir.path());
    fs::create_dir_all(&folder).expect("mkdir");
    for (name, text) in notes {
        fs::write(folder.join(name), text).expect("write");
    }
    let mut view = NotesView::new();
    view.home = None;
    view.set_cwd(dir.path().to_path_buf());
    settle(&mut view);
    (dir, view, folder)
}

/// Ticks the view until no background job is in flight (a busy store asks for a tick 25 ms out).
fn settle(view: &mut NotesView) {
    for _ in 0..800 {
        view.tick(Instant::now(), true);
        let now = Instant::now();
        let busy = view
            .next_deadline(now, true)
            .is_some_and(|at| at < now + Duration::from_millis(150));
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the notes view never settled");
}

/// Renders the view's body at `width` x `height` columns and rows.
fn render(view: &mut NotesView, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    buf
}

/// One row of `buf` as text, trailing blanks cut.
fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .filter_map(|x| buf.cell(ratatui::layout::Position::new(x, y)))
        .map(|cell| cell.symbol().to_owned())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// The rows of `buf`, trailing blanks cut: what a snapshot shows.
fn screen(buf: &Buffer) -> String {
    (0..buf.area.height).map(|y| row(buf, y)).collect::<Vec<_>>().join("\n")
}

/// Types `text` into the view, one key at a time.
fn type_text(view: &mut NotesView, text: &str) {
    for c in text.chars() {
        assert!(view.on_key(key(KeyCode::Char(c))), "the row takes {c:?}");
    }
}

#[test]
fn the_header_counts_the_notes_and_the_modeline_shows_the_folder() {
    let mut view = snapshot_view(design_notes());
    assert_eq!(view.count(), 3);
    assert_eq!(view.meta(), "3 notes");
    assert_eq!(view.title(), "Notes");
    assert_eq!(view.icon(), ViewIcon::Notes);
    assert_eq!(view.id(), "notes");

    let buf = render(&mut view, 48, 12);
    assert_eq!(
        row(&buf, 0),
        "/home/op/projects/spidair-dev/.spidair/notes",
        "the folder is on screen, so the agent can be pointed at it"
    );
    assert_eq!(row(&buf, 1), "─".repeat(48), "and a rule under it");

    view.home = Some(PathBuf::from("/home/op"));
    let buf = render(&mut view, 48, 12);
    assert_eq!(row(&buf, 0), "~/projects/spidair-dev/.spidair/notes");
}

#[test]
fn the_list_shows_the_state_glyph_the_title_the_count_and_the_hint() {
    let (_dir, mut view) = view_of(design_notes());
    let buf = render(&mut view, 48, 14);
    assert!(row(&buf, 2).starts_with("+ new note"), "{:?}", row(&buf, 2));
    assert_eq!(row(&buf, 3), "today", "the label over the first section");
    let title = row(&buf, 4);
    assert!(
        title.starts_with("▎o paste this into the prompt"),
        "the bar, the open-box glyph and the title: {title:?}"
    );
    assert!(
        title.ends_with("now 2/5"),
        "the age and the count at the right: {title:?}"
    );
    assert_eq!(
        row(&buf, 5),
        "   needs_approval is checked in",
        "the hint, under the title"
    );
    assert_eq!(row(&buf, 6), "this week", "the next section's label");
    assert!(row(&buf, 7).starts_with(" o tidy the panel"), "{:?}", row(&buf, 7));
    assert!(row(&buf, 7).ends_with("2d 0/3"), "{:?}", row(&buf, 7));
    assert_eq!(row(&buf, 9), "older");
    let complete = row(&buf, 10);
    assert!(complete.starts_with(" x ship the notes tab"), "{complete:?}");
    assert!(complete.ends_with("8d 5/5"), "{complete:?}");
    assert_eq!(row(&buf, 11), "", "a note with no open item has no hint row");
    assert_eq!(view.selected, 0);
}

#[test]
fn a_complete_note_recedes_and_the_open_and_editing_glyphs_are_one_cell() {
    for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
        for state in [State::Open, State::Complete, State::Editing, State::Plain] {
            assert_eq!(text::width(state.glyph(mode)), 1, "{state:?} {mode:?} is one cell");
        }
    }
    let mut view = snapshot_view(design_notes());
    view.selected = 0;
    let buf = render(&mut view, 44, 14);
    let open = row(&buf, 4);
    let complete = row(&buf, 10);
    // The open note's title is bold text; the complete one is dim, like its count.
    assert_ne!(open, complete);
    assert!(complete.ends_with("8d 5/5"));
    assert_eq!(
        buf.cell(ratatui::layout::Position::new(3, 4)).expect("cell").style().fg,
        Some(Theme::default().color(Token::Text)),
        "the open note's title is not"
    );
    assert_eq!(
        buf.cell(ratatui::layout::Position::new(3, 10))
            .expect("cell")
            .style()
            .fg,
        Some(Theme::default().color(Token::Dim)),
        "the complete note's title is dim"
    );
}

#[test]
fn j_k_and_the_g_keys_move_a_note_at_a_time() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('j'))));
    assert_eq!(view.selected, 1);
    assert!(view.on_key(key(KeyCode::Down)));
    assert_eq!(view.selected, 2);
    assert!(view.on_key(key(KeyCode::Down)));
    assert_eq!(view.selected, 2, "clamped to the last note");
    assert!(view.on_key(key(KeyCode::Char('g'))));
    assert_eq!(view.selected, 0);
    assert!(view.on_key(key(KeyCode::Char('G'))));
    assert_eq!(view.selected, 2);
    assert!(view.on_key(key(KeyCode::Up)));
    assert_eq!(view.selected, 1);
    assert!(!view.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)));
}

#[test]
fn enter_asks_the_app_to_open_the_selected_note_under_its_title() {
    let (_dir, mut view) = view_of(design_notes());
    assert_eq!(view.take_request(), None);
    assert!(view.on_key(key(KeyCode::Enter)));
    let note = view.store.notes()[0].clone();
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::OpenNote {
            path: note.path,
            title: "paste this into the prompt".to_owned(),
        })
    );
    assert_eq!(view.take_request(), None, "taken once");
}

#[test]
fn n_asks_for_a_title_and_creates_the_note() {
    let (_dir, mut view, folder) = loaded(&[("one.md", "# One\n")]);
    assert!(!view.modal(), "no row is open yet");
    assert!(view.on_key(key(KeyCode::Char('n'))));
    assert!(view.modal(), "the input row keeps the keys");
    let buf = render(&mut view, 48, 12);
    assert!(screen(&buf).contains("new note:"), "{}", screen(&buf));
    type_text(&mut view, "Buy Milk");
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(!view.modal(), "saving closes the row");
    settle(&mut view);
    assert_eq!(view.count(), 2);
    assert_eq!(view.store.notes()[0].title, "Buy Milk", "the new note is first");
    assert!(folder.join("buy-milk.md").is_file());
}

#[test]
fn n_with_an_empty_title_creates_nothing_and_esc_cancels() {
    let (_dir, mut view, folder) = loaded(&[("one.md", "# One\n")]);
    assert!(view.on_key(key(KeyCode::Char('n'))));
    assert!(view.on_key(key(KeyCode::Enter)));
    settle(&mut view);
    assert_eq!(view.count(), 1, "an empty title adds nothing");
    assert_eq!(fs::read_dir(&folder).expect("read").count(), 1);

    assert!(view.on_key(key(KeyCode::Char('n'))));
    type_text(&mut view, "never mind");
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.modal(), "esc cancels");
    settle(&mut view);
    assert_eq!(view.count(), 1);
}

#[test]
fn r_prefills_the_row_with_the_title_and_renames_the_note() {
    let (_dir, mut view, folder) = loaded(&[("buy-milk.md", "# Buy Milk\n- [ ] milk\n")]);
    assert!(view.on_key(key(KeyCode::Char('r'))));
    assert!(view.modal());
    let input = view.input.as_mut().expect("open");
    assert_eq!(input.area.text(), "Buy Milk", "the row starts at the title");
    input.area.set_text("Buy Oat Milk");
    assert!(view.on_key(key(KeyCode::Enter)));
    settle(&mut view);
    assert_eq!(view.store.notes()[0].title, "Buy Oat Milk");
    assert!(!folder.join("buy-milk.md").exists());
    assert_eq!(
        fs::read_to_string(folder.join("buy-oat-milk.md")).expect("read"),
        "# Buy Oat Milk\n- [ ] milk\n"
    );
}

#[test]
fn d_asks_once_and_the_second_d_moves_the_file_to_the_trash() {
    let (_dir, mut view, folder) = loaded(&[("buy-milk.md", "# Buy Milk\n- [ ] milk\n")]);
    assert!(view.on_key(key(KeyCode::Char('d'))));
    assert_eq!(view.count(), 1, "the first d only asks");
    assert!(view.confirm.is_some(), "the delete is armed");
    let buf = render(&mut view, 48, 12);
    let text = screen(&buf);
    assert!(
        row(&buf, 4).ends_with(CONFIRM_HINT),
        "the confirmation is in the row, at the right edge:\n{text}"
    );
    assert!(
        text.contains("moves to .trash/"),
        "and the foot says where it goes:\n{text}"
    );

    assert!(view.on_key(key(KeyCode::Char('d'))));
    settle(&mut view);
    assert_eq!(view.count(), 0, "the second d deletes");
    assert!(!folder.join("buy-milk.md").exists());
    assert!(
        folder.join(store::TRASH).join("buy-milk.md").is_file(),
        "recoverable in .trash"
    );
}

#[test]
fn a_rename_of_a_note_that_is_not_text_keeps_its_bytes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = store::notes_dir(dir.path());
    fs::create_dir_all(&folder).expect("mkdir");
    // Bytes no UTF-8 string has: the scan titles the note after its file name and the file stays as it is.
    let bytes = b"# Buy Milk\n\xff\xfe not text\n";
    fs::write(folder.join("buy-milk.md"), bytes).expect("write");
    let mut view = NotesView::new();
    view.home = None;
    view.set_cwd(dir.path().to_path_buf());
    settle(&mut view);
    assert_eq!(view.count(), 1, "the note is listed");

    assert!(view.on_key(key(KeyCode::Char('r'))));
    let input = view.input.as_mut().expect("open");
    input.area.set_text("Buy Oat Milk");
    assert!(view.on_key(key(KeyCode::Enter)));
    settle(&mut view);
    assert_eq!(
        fs::read(folder.join("buy-milk.md")).expect("read"),
        bytes,
        "the bytes are untouched, not replaced with a bare heading"
    );
    assert!(
        !folder.join("buy-oat-milk.md").exists(),
        "nothing was written under the new name either"
    );
    let buf = render(&mut view, 48, 12);
    assert!(
        screen(&buf).contains("not saved:"),
        "the failure is on screen: {}",
        screen(&buf)
    );
}

#[test]
fn a_busy_store_keeps_the_delete_armed_for_the_next_d() {
    let (_dir, mut view, folder) = loaded(&[("buy-milk.md", "# Buy Milk\n")]);
    assert!(view.on_key(key(KeyCode::Char('d'))));
    assert!(view.confirm.is_some(), "the first d arms the delete");

    // A job in flight (a scan) makes the store refuse the change; the arm stays, so the next `d` is the one that does
    // it instead of the press being dropped in silence.
    view.store.set_busy(true);
    assert!(view.on_key(key(KeyCode::Char('d'))));
    assert!(view.confirm.is_some(), "still armed: the store refused");
    assert!(folder.join("buy-milk.md").is_file(), "nothing was moved");

    view.store.set_busy(false);
    assert!(view.on_key(key(KeyCode::Char('d'))), "the retry");
    assert!(view.confirm.is_none());
    settle(&mut view);
    assert_eq!(view.count(), 0);
    assert!(!folder.join("buy-milk.md").exists());
    assert!(folder.join(store::TRASH).join("buy-milk.md").is_file(), "in the trash");
}

#[test]
fn esc_drops_an_armed_delete_without_deleting() {
    let (_dir, mut view, _folder) = loaded(&[("buy-milk.md", "# Buy Milk\n")]);
    assert!(view.on_key(key(KeyCode::Char('d'))));
    assert!(view.takes_esc(), "esc belongs to the view while it asks");
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.confirm.is_none());
    assert_eq!(view.count(), 1);
}

#[test]
fn moving_drops_an_armed_delete() {
    let (_dir, mut view, _folder) = loaded(&[("one.md", "# One\n"), ("two.md", "# Two\n")]);
    assert!(view.on_key(key(KeyCode::Char('d'))));
    assert!(view.on_key(key(KeyCode::Char('j'))));
    assert!(view.confirm.is_none(), "a delete never follows the selection");
}

#[test]
fn slash_filters_by_title_as_it_is_typed_and_esc_clears_it() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('/'))));
    assert!(view.modal());
    assert_eq!(view.visible_count(), 3, "the filter starts empty");
    type_text(&mut view, "panel");
    assert_eq!(view.filter, "panel");
    assert_eq!(view.visible_count(), 1, "only 'tidy the panel'");
    assert_eq!(view.meta(), "1/3 notes");

    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(!view.modal(), "enter keeps the filter");
    assert_eq!(view.visible_count(), 1);
    assert!(view.takes_esc());
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.filter.is_empty(), "esc clears it");
    assert_eq!(view.visible_count(), 3);
}

#[test]
fn a_filter_that_matches_nothing_says_so() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('/'))));
    type_text(&mut view, "zzz");
    assert_eq!(view.visible_count(), 0);
    let buf = render(&mut view, 48, 12);
    assert!(screen(&buf).contains(NO_MATCH), "{}", screen(&buf));
    assert_eq!(view.meta(), "0/3 notes");
}

#[test]
fn a_double_click_opens_the_note_and_a_single_click_only_selects() {
    let (_dir, mut view) = view_of(design_notes());
    let area = Rect::new(0, 0, 48, 12);
    let _ = render(&mut view, 48, 12);
    // The second note's title row (see the next test for the row layout).
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: view.list_top + 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(press, area, Wheel::default()));
    assert_eq!(view.take_request(), None, "one click selects");
    let note = view.selected_note().cloned().expect("the click selected a note");
    assert!(view.on_mouse(press, area, Wheel::default()));
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::OpenNote {
            path: note.path,
            title: note.title,
        }),
        "a second click on the same note opens it, as Enter does"
    );
    // A third click starts a new pair: it selects again without opening.
    assert!(view.on_mouse(press, area, Wheel::default()));
    assert_eq!(view.take_request(), None);
    // A click on another note in between breaks the pair.
    let first = MouseEvent {
        row: view.list_top + 1,
        ..press
    };
    assert!(view.on_mouse(first, area, Wheel::default()));
    assert!(view.on_mouse(press, area, Wheel::default()));
    assert_eq!(view.take_request(), None, "two clicks on two notes open nothing");
}

#[test]
fn the_wheel_and_a_click_select_and_the_wheel_clamps() {
    let (_dir, mut view) = view_of(design_notes());
    let area = Rect::new(0, 0, 48, 12);
    let _ = render(&mut view, 48, 12);
    // The list's rows are `today`, the first note, its hint, `this week`, the second note, …: the second note's
    // title is the fifth row, the fourth one past `list_top`.
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 5,
        row: view.list_top + 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(press, area, Wheel::default()));
    assert_eq!(
        view.selected, 1,
        "the row past the first note's hint and the next label is the second note's title"
    );
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        ..press
    };
    assert!(view.on_mouse(wheel, area, Wheel::default()));
    assert_eq!(view.selected, 2, "one wheel event is one row");
    assert!(view.on_mouse(wheel, area, Wheel::default()));
    assert_eq!(view.selected, 2, "the wheel stops at the last note");
    let up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        ..press
    };
    assert!(view.on_mouse(up, area, Wheel::default()));
    assert_eq!(view.selected, 1);
    assert!(view.on_mouse(up, area, Wheel::default()));
    assert_eq!(view.selected, 0);
    assert!(view.on_mouse(up, area, Wheel::default()));
    assert_eq!(view.selected, 0, "and at the first one");
}

#[test]
fn an_empty_list_counts_zero_and_says_so() {
    let (_dir, mut view) = view_of(Vec::new());
    assert_eq!(view.count(), 0);
    assert_eq!(view.meta(), "0 notes");
    let buf = render(&mut view, 48, 12);
    let text = screen(&buf);
    assert!(text.contains("+ new note"), "the + row keeps its place:\n{text}");
    assert!(text.contains("no notes yet"), "{text}");
    assert!(text.contains("n starts one"), "{text}");
    for label in ["today", "this week", "older"] {
        assert!(!text.contains(label), "no {label} label over nothing:\n{text}");
    }
    let wide = render(&mut view, 200, 12);
    assert_eq!(row(&wide, 0), view.store.dir().expect("dir").display().to_string());
}

#[test]
fn a_missing_folder_reads_and_writes_nothing() {
    let mut view = NotesView::new();
    view.home = None;
    assert_eq!(view.count(), 0);
    assert_eq!(view.next_deadline(Instant::now(), true), None);
    assert!(!view.on_key(key(KeyCode::Enter)), "nothing to open");
    assert_eq!(view.take_request(), None);
    let buf = render(&mut view, 20, 6);
    assert_eq!(row(&buf, 0), "", "no modeline without a folder");
}

#[test]
fn a_failed_write_takes_the_first_hint_row() {
    // A notes folder whose path is a regular file, so the folder cannot be made.
    let dir = tempfile::tempdir().expect("tempdir");
    let blocker = dir.path().join("notes-is-a-file");
    fs::write(&blocker, "x").expect("write");
    let mut view = NotesView::new();
    view.home = None;
    view.store = Store::seeded(blocker, Vec::new());
    assert!(view.on_key(key(KeyCode::Char('n'))));
    type_text(&mut view, "one");
    assert!(view.on_key(key(KeyCode::Enter)));
    settle(&mut view);
    assert!(view.store.error().is_some(), "the create failed");
    let buf = render(&mut view, 48, 12);
    assert!(screen(&buf).contains("not saved:"), "{:?}", screen(&buf));
}

#[test]
fn k_from_the_first_note_focuses_the_plus_row_and_enter_starts_a_note() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('k'))));
    assert!(view.plus_focused, "k at the top of the list reaches the + row");
    assert_eq!(view.selected, 0);
    let buf = render(&mut view, 44, 12);
    assert!(row(&buf, 2).starts_with("▎+ new note"), "{:?}", row(&buf, 2));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(
        matches!(view.input.as_ref().map(|input| &input.kind), Some(Kind::New)),
        "enter on the + row opens the new-note row"
    );
    assert!(!view.plus_focused, "the input row has the keys now");
}

#[test]
fn esc_drops_the_plus_row_focus_and_the_view_keeps_the_key() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('k'))));
    assert!(
        view.takes_esc(),
        "esc belongs to the view while the + row has the focus"
    );
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.plus_focused);
}

#[test]
fn j_from_the_plus_row_returns_to_the_first_note() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('g'))));
    assert!(view.plus_focused, "g goes to the top, which is the + row");
    assert!(view.on_key(key(KeyCode::Char('j'))));
    assert!(!view.plus_focused);
    assert_eq!(view.selected, 0);
    assert!(view.on_key(key(KeyCode::Char('G'))));
    assert!(!view.plus_focused);
    assert_eq!(view.selected, 2, "G skips the + row and goes to the last note");
}

#[test]
fn at_30_columns_the_label_stays_and_the_rows_keep_glyph_title_and_age() {
    let (_dir, mut view) = view_of(design_notes());
    let buf = render(&mut view, 30, 12);
    let text = screen(&buf);
    assert!(!text.contains("2/5"), "the count drops:\n{text}");
    assert!(!text.contains("needs_approval"), "so does the hint:\n{text}");
    assert_eq!(row(&buf, 3), "today", "the label stays at 30 columns");
    let first = row(&buf, 4);
    assert!(first.starts_with("▎o "), "the bar and the glyph stay: {first:?}");
    assert!(first.contains("paste this into the pr"), "{first:?}");
    assert!(first.ends_with("now"), "the age stays: {first:?}");
    assert_eq!(row(&buf, 5), "this week", "and so does every label");
    let second = row(&buf, 6);
    assert!(second.starts_with(" o tidy the panel"), "one row per note: {second:?}");
    assert!(second.ends_with("2d") && !second.contains('/'), "{second:?}");
    assert_eq!(row(&buf, 7), "older");
    assert!(row(&buf, 8).starts_with(" x ship the notes tab"), "{:?}", row(&buf, 8));
    assert!(row(&buf, 8).ends_with("8d"), "{:?}", row(&buf, 8));
}

/// A moment in a calendar: `year-month-day hour:minute` at `offset`, as the sections see it.
fn moment(year: i32, month: Month, day: u8, hour: u8, minute: u8, offset: UtcOffset) -> SystemTime {
    PrimitiveDateTime::new(
        Date::from_calendar_date(year, month, day).expect("a real date"),
        Time::from_hms(hour, minute, 0).expect("a real time"),
    )
    .assume_offset(offset)
    .into()
}

#[test]
fn the_sections_cut_at_the_local_calendar_day_and_at_seven_days() {
    let utc = UtcOffset::UTC;
    let now = moment(2026, Month::December, 2, 12, 0, utc);
    let of = |modified| Section::of(modified, now, utc);
    assert_eq!(
        of(moment(2026, Month::December, 2, 0, 1, utc)),
        Section::Today,
        "the same calendar day, however many hours ago"
    );
    assert_eq!(of(moment(2026, Month::December, 2, 11, 59, utc)), Section::Today);
    assert_eq!(
        of(moment(2026, Month::December, 1, 23, 59, utc)),
        Section::Week,
        "23:59 yesterday is minutes old but not today"
    );
    assert_eq!(
        of(moment(2026, Month::November, 25, 12, 0, utc)),
        Section::Week,
        "seven days, to the second, is still this week"
    );
    assert_eq!(
        of(moment(2026, Month::November, 25, 11, 59, utc)),
        Section::Older,
        "a minute over seven days is older"
    );
    assert_eq!(
        of(moment(2026, Month::November, 24, 12, 0, utc)),
        Section::Older,
        "eight days is older"
    );
    // The day boundary is the local calendar's: 00:30 at +02:00 is still yesterday in UTC.
    let plus_two = UtcOffset::from_hms(2, 0, 0).expect("+02:00");
    let now = moment(2026, Month::December, 2, 0, 30, plus_two);
    assert_eq!(
        Section::of(moment(2026, Month::December, 1, 23, 59, plus_two), now, plus_two),
        Section::Week,
        "the local day, not UTC's"
    );
    assert_eq!(
        Section::of(moment(2026, Month::December, 2, 0, 1, plus_two), now, plus_two),
        Section::Today
    );
}

#[test]
fn the_labels_sit_over_their_notes_and_an_empty_section_is_not_drawn() {
    let (_dir, mut view) = view_of(mixed_notes());
    let buf = render(&mut view, 44, 16);
    assert_eq!(row(&buf, 3), "today");
    assert!(
        row(&buf, 4).starts_with("▎o paste this into the prompt"),
        "{:?}",
        row(&buf, 4)
    );
    assert_eq!(row(&buf, 5), "   needs_approval is checked in");
    assert!(row(&buf, 6).starts_with(" o buy oat milk"), "{:?}", row(&buf, 6));
    assert_eq!(row(&buf, 7), "   the barista one, not the carton");
    assert_eq!(row(&buf, 8), "this week");
    assert!(row(&buf, 9).starts_with(" o tidy the panel"), "{:?}", row(&buf, 9));
    assert_eq!(row(&buf, 10), "   first the header");
    assert_eq!(row(&buf, 11), "older");
    assert!(
        row(&buf, 12).starts_with(" x ship the notes tab"),
        "{:?}",
        row(&buf, 12)
    );
    assert_eq!(row(&buf, 13), "", "the complete note has no hint row");

    // Today alone: one label, and no label over nothing.
    let (_dir, mut view) = view_of(vec![note("one", None, Duration::ZERO)]);
    let buf = render(&mut view, 44, 12);
    assert_eq!(row(&buf, 3), "today");
    let text = screen(&buf);
    assert!(!text.contains("this week"), "{text}");
    assert!(!text.contains("older"), "{text}");
}

#[test]
fn a_j_walk_lands_on_every_note_and_never_on_a_label() {
    let (_dir, mut view) = view_of(mixed_notes());
    let _ = render(&mut view, 44, 16);
    let mut seen = Vec::new();
    for step in 0..view.count() {
        if step > 0 {
            assert!(view.on_key(key(KeyCode::Char('j'))));
        }
        let note = view.selected_note().expect("the selection is always a note");
        seen.push(note.title.clone());
    }
    assert_eq!(
        seen,
        [
            "paste this into the prompt",
            "buy oat milk",
            "tidy the panel",
            "ship the notes tab"
        ],
        "every note once, in the list's order, with the labels stepped over"
    );
    assert_eq!(view.selected, 3, "and the selection is a note, never a label");
    assert!(
        view.on_key(key(KeyCode::Char('j'))),
        "j at the last note is still the list's key"
    );
    assert_eq!(view.selected, 3, "and it stays on the last note");
}

#[test]
fn a_click_on_a_label_changes_nothing_and_one_on_its_note_selects_it() {
    let (_dir, mut view) = view_of(mixed_notes());
    let area = Rect::new(0, 0, 44, 16);
    let _ = render(&mut view, 44, 16);
    let press = |row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row,
        modifiers: KeyModifiers::NONE,
    };
    assert!(
        view.on_mouse(press(3), area, Wheel::default()),
        "the click is the list's"
    );
    assert_eq!(view.selected, 0, "a label is not a row to select");
    assert!(!view.plus_focused);
    assert!(
        view.on_mouse(press(9), area, Wheel::default()),
        "the first note under `this week`"
    );
    assert_eq!(view.selected, 2);
}

#[test]
fn a_label_scrolls_with_its_notes_and_stays_above_the_selection() {
    let (_dir, mut view) = view_of(mixed_notes());
    let _ = render(&mut view, 44, 8);
    assert!(view.on_key(key(KeyCode::Char('G'))), "G goes to the last note");
    let buf = render(&mut view, 44, 8);
    assert_eq!(row(&buf, 4), "older", "the label came up with the note it belongs to");
    assert!(
        row(&buf, 5).starts_with("▎x ship the notes tab"),
        "and the selected note is right under it: {:?}",
        row(&buf, 5)
    );
}

#[test]
fn the_filter_is_one_flat_group_and_clearing_it_restores_the_labels() {
    let (_dir, mut view) = view_of(mixed_notes());
    let buf = render(&mut view, 44, 16);
    assert!(screen(&buf).contains("this week"), "the labels are there to start with");
    assert!(view.on_key(key(KeyCode::Char('/'))));
    type_text(&mut view, "panel");
    assert_eq!(view.meta(), "1/4 notes");
    let buf = render(&mut view, 44, 16);
    let text = screen(&buf);
    for label in ["today", "this week", "older"] {
        assert!(!text.contains(label), "no {label} label under a filter:\n{text}");
    }
    assert!(row(&buf, 3).starts_with("▎o tidy the panel"), "{:?}", row(&buf, 3));
    assert!(view.on_key(key(KeyCode::Esc)));
    let buf = render(&mut view, 44, 16);
    assert_eq!(row(&buf, 3), "today", "the labels are back");
    assert!(screen(&buf).contains("this week"));
}

#[test]
fn the_plus_row_stays_above_the_first_label() {
    for width in [30u16, 44] {
        let (_dir, mut view) = view_of(mixed_notes());
        let buf = render(&mut view, width, 16);
        assert!(
            row(&buf, 2).starts_with("+ new note"),
            "the + row is the list's first row at {width}: {:?}",
            row(&buf, 2)
        );
        assert_eq!(row(&buf, 3), "today", "and the first label comes after it at {width}");
    }
}

#[test]
fn the_note_being_renamed_draws_the_pencil() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.on_key(key(KeyCode::Char('r'))));
    let buf = render(&mut view, 44, 14);
    assert!(row(&buf, 4).starts_with("▎/ "), "{:?}", row(&buf, 4));
    assert!(row(&buf, 10).starts_with(" x "), "the others keep their own glyph");
}

#[test]
fn a_note_with_no_list_has_the_plain_glyph_and_no_count() {
    let (_dir, mut view) = view_of(vec![note("just prose", None, Duration::ZERO)]);
    let buf = render(&mut view, 44, 12);
    let row = row(&buf, 4);
    assert!(row.starts_with("▎· just prose"), "{row:?}");
    assert!(!row.contains('/'), "no count: {row:?}");
}

#[test]
fn a_scanned_note_counts_its_boxes() {
    let (_dir, view, _folder) = loaded(&[("errands.md", "# Errands\n- [x] rent\n- [ ] milk\n- [ ] call\n")]);
    assert_eq!(view.store.notes()[0].done, 1);
    assert_eq!(view.store.notes()[0].total, 3);
}

#[test]
fn snapshot_the_sections_at_44_and_30_columns() {
    for width in [44, 30] {
        let mut view = snapshot_view(mixed_notes());
        view.selected = 0;
        insta::assert_snapshot!(format!("sections_{width}"), screen(&render(&mut view, width, 16)));
    }
}

#[test]
fn snapshot_the_empty_state() {
    let mut view = snapshot_view(Vec::new());
    insta::assert_snapshot!("empty_44", screen(&render(&mut view, 44, 12)));
}

/// The `+ new note` row of `buf`: (text, y).
fn plus_row(buf: &Buffer) -> (&str, u16) {
    for y in 0..buf.area.height {
        let text = row(buf, y);
        if text.starts_with("+ new") {
            return (PLUS_ROW, y);
        }
    }
    panic!("no + row:\n{}", screen(buf));
}

#[test]
fn the_plus_row_sits_at_the_top_of_the_list_and_opens_a_note() {
    for width in [30u16, 44] {
        for notes in [Vec::new(), design_notes()] {
            let (_dir, mut view) = view_of(notes);
            let buf = render(&mut view, width, 20);
            let (_, y) = plus_row(&buf);
            assert_eq!(y, 2, "the row is the list's first row at {width}: {}", screen(&buf));
            assert!(view.input.is_none());
            let press = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: y,
                modifiers: KeyModifiers::NONE,
            };
            assert!(view.on_mouse(press, Rect::new(0, 0, width, 20), Wheel::default()));
            assert!(
                matches!(view.input.as_ref().map(|input| &input.kind), Some(Kind::New)),
                "the new-note row opened at {width}: {}",
                screen(&render(&mut view, width, 20))
            );
        }
    }
}

#[test]
fn new_note_opens_the_input_row_once_and_needs_a_folder() {
    let (_dir, mut view) = view_of(design_notes());
    assert!(view.new_note());
    assert!(matches!(view.input.as_ref().map(|input| &input.kind), Some(Kind::New)));
    type_text(&mut view, "abc");
    assert!(view.new_note(), "a second ctrl+n keeps the row already open");
    assert_eq!(
        view.input.as_ref().map(|input| input.area.text()).as_deref(),
        Some("abc"),
        "with what was typed into it"
    );
    let mut empty = NotesView::new();
    assert!(!empty.new_note(), "no folder: nothing to write a note into");
    assert!(empty.input.is_none());
}

#[test]
fn a_note_that_was_created_or_renamed_is_the_selected_one() {
    let (_dir, mut view, folder) = loaded(&[("one.md", "# One\n"), ("two.md", "# Two\n")]);
    let selected = |view: &NotesView| view.selected_note().map(|n| n.title.clone()).unwrap_or_default();
    assert!(view.on_key(key(KeyCode::Char('n'))));
    type_text(&mut view, "Buy Milk");
    assert!(view.on_key(key(KeyCode::Enter)));
    // The app's tick right after the key, before the worker has answered: `d d` meanwhile would be the old note's.
    view.reconcile();
    settle(&mut view);
    assert_eq!(selected(&view), "Buy Milk", "`d d` deletes the note that was just made");

    // Rename the one at the end of the list: its file changes its name and its place.
    let oldest = folder.join("one.md");
    let old = SystemTime::now() - EIGHT_DAYS;
    fs::OpenOptions::new()
        .write(true)
        .open(&oldest)
        .unwrap()
        .set_modified(old)
        .unwrap();
    view.store.load();
    settle(&mut view);
    view.on_key(key(KeyCode::Char('G')));
    assert_eq!(selected(&view), "One");
    view.on_key(key(KeyCode::Char('r')));
    type_text(&mut view, "My ");
    view.on_key(key(KeyCode::Enter));
    view.reconcile();
    settle(&mut view);
    assert_eq!(selected(&view), "My One");
    // It is selected once: a move after that stays.
    view.on_key(key(KeyCode::Char('G')));
    let moved = selected(&view);
    view.reconcile();
    assert_eq!(selected(&view), moved);
    assert_ne!(moved, "My One");
}

#[test]
fn the_note_written_in_the_folder_before_is_not_looked_for_in_the_next_one() {
    let (_dir, mut view, _folder) = loaded(&[("one.md", "# One\n")]);
    assert!(view.store.create("New"));
    while view
        .store
        .next_deadline(Instant::now(), true)
        .is_some_and(|at| at < Instant::now() + Duration::from_millis(150))
    {
        view.store.tick(Instant::now(), true);
        std::thread::sleep(Duration::from_millis(2));
    }
    let other = tempfile::tempdir().expect("tempdir");
    view.set_cwd(other.path().to_path_buf());
    assert_eq!(view.store.take_written(), None);
}

/// The first match stays selected when the folder is read again: the note selected before the filter is one that also
/// matches.
#[test]
fn a_filter_keeps_its_first_match_selected_over_the_next_tick() {
    let (_dir, mut view) = view_of(mixed_notes());
    view.on_key(key(KeyCode::Char('j')));
    let second = view.titles()[1].to_owned();
    view.on_key(key(KeyCode::Char('/')));
    view.on_key(key(KeyCode::Char('t')));
    assert!(
        view.titles().contains(&second.as_str()),
        "the note selected before matches too"
    );
    view.tick(Instant::now(), false);
    assert_eq!(view.selected, 0, "while typing");
    view.on_key(key(KeyCode::Enter));
    view.tick(Instant::now(), false);
    assert_eq!(view.selected, 0, "after enter");
    view.on_key(key(KeyCode::Char('j')));
    view.on_key(key(KeyCode::Char('/')));
    view.on_key(key(KeyCode::Esc));
    view.tick(Instant::now(), false);
    assert_eq!(view.selected, 0, "after esc");
}

/// `/hotkeys` lists only keys the tab takes.
#[test]
fn every_listed_notes_key_is_one_the_tab_takes() {
    let rows = crate::keys::PANEL
        .iter()
        .filter(|row| row.context == crate::keys::PanelContext::Notes);
    let mut listed = 0;
    for row in rows {
        for id in row.keys {
            let (_dir, mut view) = view_of(design_notes());
            // Down first, so a step up and `g` have somewhere to go.
            view.on_key(key(KeyCode::Char('j')));
            let event = match *id {
                "down" => key(KeyCode::Down),
                "up" => key(KeyCode::Up),
                "enter" => key(KeyCode::Enter),
                "shift+g" => KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT),
                other => key(KeyCode::Char(other.chars().next().expect("a key"))),
            };
            assert!(view.on_key(event), "{id}: {}", row.description);
            listed += 1;
        }
    }
    assert_eq!(listed, 11);
}

/// The title row has its label above it and its keys below it: each on a row of its own.
#[test]
fn the_title_row_shows_its_label_and_its_keys() {
    let (_dir, mut view) = view_of(design_notes());
    view.on_key(key(KeyCode::Char('n')));
    type_text(&mut view, "milk");
    let shown = screen(&render(&mut view, 44, 20));
    let rows: Vec<&str> = shown.lines().map(str::trim).collect();
    let at = rows.iter().position(|row| *row == "new note:").expect(&shown);
    assert_eq!(rows[at + 1], "milk", "{shown}");
    assert_eq!(rows[at + 2], "enter save · esc cancel", "{shown}");
}
