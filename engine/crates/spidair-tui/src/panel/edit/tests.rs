use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::panel::changes;
use crate::panel::changes::Baseline;
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(super) fn ctrl(code: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL)
}

/// Ticks the pane until `done` holds: the background jobs answer on their own thread.
pub(super) fn settle(view: &mut EditView, done: impl Fn(&EditView) -> bool) {
    let start = Instant::now();
    loop {
        view.tick(Instant::now());
        if done(view) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "the background job never answered"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub(super) fn render_at(view: &mut EditView, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, &Theme::default(), Instant::now());
    buf
}

pub(super) fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

pub(super) fn change(path: &str, added: u32, removed: u32) -> Change {
    Change {
        path: path.to_owned(),
        kind: changes::ChangeKind::Modified,
        added: Some(added),
        removed: Some(removed),
    }
}

pub(super) fn write(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, body).expect("write");
}

/// `git args` in `dir`, with git's environment dropped (a hook's `GIT_DIR` must not point at another repository).
pub(super) fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args([
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// A repository with `a.txt` committed as `a`, `b`, `c`.
pub(super) fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    // The fixture's text is LF whatever the machine's git config says (a Windows runner has core.autocrlf=true).
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    git(dir.path(), &["config", "core.eol", "lf"]);
    write(&dir.path().join("a.txt"), "a\nb\nc\n");
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

#[test]
fn opening_a_plain_file_loads_it_in_file_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("note.txt");
    write(&path, "one\ntwo\nthree\n");
    let mut view = EditView::new();

    view.open(path.clone(), None);
    settle(&mut view, |view| view.loaded);

    assert!(view.is_open());
    assert_eq!(
        view.mode(),
        Mode::File,
        "a path that is not a changed file opens as the file"
    );
    assert_eq!(
        view.text(),
        "one\ntwo\nthree\n",
        "the bytes are the buffer, byte for byte"
    );
    assert_eq!(view.path(), Some(path.as_path()));
    assert_eq!(view.last(), Some(path.as_path()), "a reopen remembers the file");
    assert!(!view.dirty());
    assert!(
        view.next_deadline(Instant::now()).is_some(),
        "the stamp is polled while it is open"
    );

    view.close();
    assert!(!view.is_open());
    assert_eq!(view.last(), Some(path.as_path()), "a close keeps the file");
}

/// `enter` on such a row of the Files tab: the pane says why it shows nothing, instead of `reading the file…` for ever
/// (a pipe) or the machine's memory (a disk image; this one is sparse).
#[test]
fn a_pipe_and_a_file_too_large_to_open_say_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    let disk = dir.path().join("disk.img");
    let file = fs::File::create(&disk).expect("create");
    file.set_len(jobs::MAX_OPEN + 1).expect("set_len");
    let mut view = EditView::new();
    view.open(disk, None);
    settle(&mut view, |view| view.error.is_some());
    let error = view.error.clone().expect("an error");
    assert!(
        error == "disk.img: too large to open (256 MiB, limit 256 MiB)",
        "{error}"
    );

    #[cfg(unix)]
    {
        let pipe = dir.path().join("pipe.txt");
        changes::tests::mkfifo(&pipe);
        view.open(pipe, None);
        settle(&mut view, |view| !view.loading);
        let error = view.error.clone().expect("an error");
        assert!(error == "pipe.txt: a pipe or a device, not a file", "{error}");
    }
}

#[test]
fn typing_marks_the_buffer_dirty_and_ctrl_s_writes_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = EditView::new();
    view.open(path.clone(), None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();

    assert!(!view.on_key(key(KeyCode::Esc), now), "esc in Nav is the app's");
    assert!(view.on_key(key(KeyCode::Char('i')), now), "i enters Edit");
    assert!(view.on_key(key(KeyCode::Char('X')), now), "typing goes to the buffer");
    assert_eq!(view.text(), "Xone\n");
    assert!(view.dirty(), "the buffer differs from the file");
    assert!(!view.on_paste(""), "an empty paste takes nothing");

    assert!(view.on_key(ctrl('s'), now), "ctrl+s is the pane's");
    settle(&mut view, |view| !view.saving);
    assert!(!view.dirty(), "the buffer matches what was written");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "Xone\n",
        "the file holds the text"
    );

    // Esc drops Edit for Nav; the app turns that one into "back to the prompt".
    assert!(view.on_key(key(KeyCode::Esc), now));
    assert!(!view.on_key(key(KeyCode::Esc), now), "esc in Nav is not consumed");
}

#[test]
fn a_changed_file_shows_its_diff_and_t_flips_to_the_file() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\n");
    let found = changes::scan(dir.path(), &Baseline::default()).expect("scan");
    assert_eq!(found.len(), 1, "{found:?}");

    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(found);
    view.open(dir.path().join("a.txt"), None);
    settle(&mut view, |view| view.diff.is_some());

    assert_eq!(view.mode(), Mode::Diff, "a changed file shows its diff first");
    let rows = view.diff.as_ref().expect("diff");
    assert!(rows.iter().any(|row| row.text.starts_with("@@")), "{rows:?}");
    assert!(rows.iter().any(|row| row.text.as_str() == "+B"), "{rows:?}");
    let body = rows.iter().find(|row| row.text == "+B").expect("added line");
    assert_eq!(body.number, Some(2), "the gutter counts the new file's lines");

    assert!(view.on_key(key(KeyCode::Char('t')), Instant::now()), "t toggles");
    assert_eq!(view.mode(), Mode::File);
    settle(&mut view, |view| view.loaded);
    assert_eq!(view.text(), "a\nB\nc\n");
}

#[test]
fn brackets_walk_the_changed_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, second) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    write(&first, "a\n");
    write(&second, "b\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("a.txt", 1, 0), change("b.txt", 2, 0)]);
    view.open(first.clone(), None);
    let now = Instant::now();
    assert_eq!(view.path(), Some(first.as_path()));

    // The app opens what a walk asks for: it owns the tabs.
    assert!(view.on_key(key(KeyCode::Char(']')), now), "] is the pane's");
    assert_eq!(view.take_switch().as_ref(), Some(&second));
    view.open(second, None);
    assert!(
        view.on_key(key(KeyCode::Char(']')), now),
        "the last one is the end of the walk"
    );
    assert_eq!(view.take_switch(), None, "there is no file past the last one");
    assert!(view.on_key(key(KeyCode::Char('[')), now));
    assert_eq!(view.take_switch().as_ref(), Some(&first));

    view.set_changes(Vec::new());
    assert!(!view.on_key(key(KeyCode::Char(']')), now), "nothing to walk");
}

#[test]
fn y_copies_the_absolute_path_and_e_asks_for_the_editor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\ntwo\n");
    let mut view = EditView::new();
    view.open(path.clone(), None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();

    assert!(view.on_key(key(KeyCode::Char('y')), now));
    assert_eq!(view.take_copy(), Some(path.display().to_string()));
    assert_eq!(view.take_copy(), None, "the copy is taken once");

    assert!(view.on_key(key(KeyCode::Char('e')), now));
    assert_eq!(view.take_external(), Some((path, 1)));
    assert_eq!(view.take_external(), None);
}

/// A directory whose two files, `a.txt` and `b.txt`, are the pane's changed files, in that order.
fn two_changed_files() -> (tempfile::TempDir, EditView, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, second) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    write(&first, "a\n");
    write(&second, "b\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("a.txt", 1, 0), change("b.txt", 2, 0)]);
    (dir, view, first, second)
}

/// `path` open in the pane with `text` typed into it, back in Nav: the dirty buffer a walk must not throw away.
fn opened_and_dirty(view: &mut EditView, path: PathBuf, typed: char) {
    let now = Instant::now();
    view.open(path, None);
    settle(view, |view| view.loaded);
    if view.mode() == Mode::Diff {
        assert!(
            view.on_key(key(KeyCode::Char('t')), now),
            "t shows the file of a changed one"
        );
    }
    assert!(view.on_key(key(KeyCode::Char('i')), now), "i edits it");
    assert!(view.on_key(key(KeyCode::Char(typed)), now));
    assert!(
        view.on_key(key(KeyCode::Esc), now),
        "esc is back to Nav, where `[` and `]` are the pane's"
    );
    assert!(view.dirty());
}

#[test]
fn brackets_on_a_dirty_buffer_leave_the_next_file_for_the_app_to_ask_about() {
    let (_dir, mut view, first, second) = two_changed_files();
    opened_and_dirty(&mut view, first.clone(), '!');

    assert!(
        view.on_key(key(KeyCode::Char(']')), Instant::now()),
        "] is still the pane's"
    );
    assert_eq!(
        view.take_switch(),
        Some(second),
        "the next file waits for the app's question"
    );
    assert_eq!(view.take_switch(), None, "the request is taken once");
    assert_eq!(view.path(), Some(first.as_path()), "nothing was opened over the buffer");
    assert_eq!(view.text(), "!a\n", "the typed text is still there");
    assert!(view.dirty(), "and still unsaved");
}

#[test]
fn the_opening_bracket_asks_about_the_file_before_a_dirty_one() {
    let (_dir, mut view, first, second) = two_changed_files();
    opened_and_dirty(&mut view, second, '!');

    assert!(view.on_key(key(KeyCode::Char('[')), Instant::now()));
    assert_eq!(
        view.take_switch(),
        Some(first),
        "the file before it waits for the question"
    );
    assert_eq!(view.text(), "!b\n");
    assert!(view.dirty());
}

#[test]
fn brackets_on_a_dirty_buffer_at_the_same_file_keep_its_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let only = dir.path().join("a.txt");
    write(&only, "a\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("a.txt", 1, 0)]);
    opened_and_dirty(&mut view, only.clone(), '!');

    // One changed file: `]` and `[` walk back onto it, which keeps the buffer instead of reading over it.
    let now = Instant::now();
    assert!(view.on_key(key(KeyCode::Char(']')), now));
    assert!(view.on_key(key(KeyCode::Char('[')), now));
    assert_eq!(view.take_switch(), None, "the same file is not a question");
    assert_eq!(view.path(), Some(only.as_path()));
    assert_eq!(view.text(), "!a\n");
    assert!(view.dirty());
}

#[test]
fn e_on_a_dirty_buffer_is_a_notice_and_opens_no_editor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();
    assert!(view.on_key(key(KeyCode::Char('i')), now));
    assert!(view.on_key(key(KeyCode::Char('!')), now));
    assert!(view.on_key(key(KeyCode::Esc), now));

    // The editor would open the text on disk, without the buffer's: the key says to save first instead.
    assert!(view.on_key(key(KeyCode::Char('e')), now));
    assert_eq!(view.take_external(), None, "no editor was asked for");
    assert_eq!(view.take_notice(), Some((UNSAVED.to_owned(), Level::Warning)));
}

#[test]
fn i_in_diff_mode_is_a_notice_not_an_edit() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("a.txt", 1, 0)]);
    view.open(dir.path().join("a.txt"), None);
    let now = Instant::now();

    assert!(view.on_key(key(KeyCode::Char('i')), now));
    assert_eq!(
        view.take_notice(),
        Some(("press t for the file to edit".to_owned(), Level::Info))
    );
    assert_eq!(view.mode(), Mode::Diff);
}

#[test]
fn the_title_row_has_the_path_the_chips_the_counts_and_the_foot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("a.txt", 12, 3)]);
    view.open(path, None);
    settle(&mut view, |view| view.diff.is_some() && view.loaded);
    let theme = Theme::default();
    let buf = render_at(&mut view, 60, 6);

    let title = row(&buf, 0);
    assert!(title.starts_with(" DIFF "), "the stage's badge leads: {title:?}");
    assert!(title.contains("a.txt"), "{title:?}");
    assert!(title.contains(" diff  file "), "{title:?}");
    assert!(title.contains("+12 -3"), "{title:?}");
    assert!(title.ends_with("reloaded 0s ago"), "{title:?}");
    let diff_chip = view.chips.expect("the chips have hit rectangles").0;
    assert_eq!(
        buf.cell((diff_chip.x, 0)).map(|c| c.bg),
        Some(theme.color(Token::SelectedBg)),
        "the active chip is on the selected background"
    );
    assert!(row(&buf, 1).starts_with('─'), "the rule is under the title");
    assert!(row(&buf, 5).contains("lines · "), "{:?}", row(&buf, 5));

    // A click on the `file` chip is the mode switch.
    let file_chip = view.chips.expect("chips").1;
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: file_chip.x + 1,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(click, Rect::new(0, 0, 60, 6), Wheel::default()));
    assert_eq!(view.mode(), Mode::File);
}

#[test]
fn a_small_rect_renders_what_fits_and_never_panics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\ntwo\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);

    for (width, height) in [(0, 0), (1, 1), (8, 1), (20, 2), (20, 3)] {
        let buf = render_at(&mut view, width, height);
        assert_eq!(buf.area.height, height);
    }
    // The badge takes the narrow rows first (it never gives way), then the path gets what is left, cut from the left
    // so the end of it is what stays.
    let narrow = render_at(&mut view, 8, 2);
    assert!(row(&narrow, 0).starts_with(" VIEW "), "{:?}", row(&narrow, 0));
    assert!(row(&narrow, 0).ends_with("…t"), "{:?}", row(&narrow, 0));
    let wider = render_at(&mut view, 14, 2);
    assert!(row(&wider, 0).starts_with(" VIEW "), "{:?}", row(&wider, 0));
    assert!(row(&wider, 0).ends_with("a.txt"), "{:?}", row(&wider, 0));
}

#[test]
fn a_deleted_or_binary_file_says_why_it_cannot_be_edited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let text = dir.path().join("gone.txt");
    // What the system says of a file that is not there.
    let missing = fs::read(&text).expect_err("no file").to_string();
    let mut view = EditView::new();
    view.open(text, None);
    settle(&mut view, |view| view.error.is_some());
    assert!(!view.loaded);
    let notice = view.take_notice().expect("a notice");
    assert_eq!(notice.1, Level::Error);
    assert!(notice.0.contains("gone.txt"), "{notice:?}");
    assert!(notice.0.contains(&missing), "the notice says why: {notice:?}");

    let binary = dir.path().join("blob.bin");
    fs::write(&binary, [0xff, 0xfe, 0x00]).expect("write");
    let mut view = EditView::new();
    view.open(binary, None);
    settle(&mut view, |view| view.error.is_some());
    assert!(!view.loaded);
    assert!(view.error.as_deref().expect("error").contains("UTF-8"));
}

#[test]
fn a_file_that_changed_on_disk_is_reloaded_but_not_over_a_dirty_buffer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = EditView::new();
    view.open(path.clone(), None);
    settle(&mut view, |view| view.loaded);

    // A stamp that moved while the buffer is clean is read again.
    write(&path, "one\ntwo\n");
    view.next_check = Some(Instant::now());
    let start = Instant::now();
    while view.text() != "one\ntwo\n" {
        view.tick(Instant::now());
        assert!(start.elapsed() < Duration::from_secs(20), "the reload never landed");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!view.dirty());

    // A dirty buffer keeps its text and the title says the file moved.
    assert!(view.on_key(key(KeyCode::Char('i')), Instant::now()));
    assert!(view.on_key(key(KeyCode::Char('!')), Instant::now()));
    write(&path, "one\ntwo\nthree\n");
    view.next_check = Some(Instant::now());
    assert!(view.tick(Instant::now()));
    assert!(view.external);
    assert!(!view.loading, "no read starts over a dirty buffer");
    assert_eq!(view.text(), "!one\ntwo\n");
    assert!(view.dirty());
}

#[test]
fn the_foot_counts_the_lines_of_the_file_not_the_row_after_its_newline() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 4 rows: the title, the rule, the first line and the foot.
    let with = dir.path().join("with.txt");
    write(&with, "one\ntwo\nthree\n");
    let mut view = EditView::new();
    view.open(with, None);
    settle(&mut view, |view| view.loaded);
    let buf = render_at(&mut view, 40, 4);
    assert!(row(&buf, 3).contains("3 lines · "), "{:?}", row(&buf, 3));

    let without = dir.path().join("without.txt");
    write(&without, "one\ntwo\nthree");
    let mut view = EditView::new();
    view.open(without, None);
    settle(&mut view, |view| view.loaded);
    let buf = render_at(&mut view, 40, 4);
    assert!(row(&buf, 3).contains("3 lines · "), "{:?}", row(&buf, 3));

    // One line and its newline is one line, never two.
    let one = dir.path().join("one.txt");
    write(&one, "only\n");
    let mut view = EditView::new();
    view.open(one, None);
    settle(&mut view, |view| view.loaded);
    let buf = render_at(&mut view, 40, 4);
    assert!(row(&buf, 3).contains("1 lines · "), "{:?}", row(&buf, 3));
}

#[test]
fn nav_scrolls_the_file_and_the_foot_reports_the_position() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\ntwo\nthree\nfour\nfive\nsix\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();

    // 5 rows: the title, the rule, two lines of the file and the foot.
    let buf = render_at(&mut view, 20, 5);
    assert!(row(&buf, 2).ends_with("one"), "{:?}", row(&buf, 2));
    // Six lines of text, not the empty row the last newline starts.
    assert!(row(&buf, 4).contains("6 lines · 0%"), "{:?}", row(&buf, 4));

    assert!(view.on_key(key(KeyCode::Char('j')), now), "j scrolls in Nav");
    let buf = render_at(&mut view, 20, 5);
    assert!(row(&buf, 2).ends_with("two"), "{:?}", row(&buf, 2));
    assert!(row(&buf, 4).contains("25%"), "{:?}", row(&buf, 4));

    assert!(view.on_key(key(KeyCode::Char('G')), now), "G is the end");
    let buf = render_at(&mut view, 20, 5);
    // The last page of lines ends with the last line of the file: no row is left for a line that is not there.
    assert!(row(&buf, 2).ends_with("five"), "{:?}", row(&buf, 2));
    assert!(row(&buf, 3).ends_with("six"), "{:?}", row(&buf, 3));
    assert!(row(&buf, 4).contains("100%"), "{:?}", row(&buf, 4));

    assert!(view.on_key(key(KeyCode::Char('g')), now), "g is the start");
    let buf = render_at(&mut view, 20, 5);
    assert!(row(&buf, 2).ends_with("one"), "{:?}", row(&buf, 2));

    // One wheel event is one line (`panel.wheelLines`), so the top line moves by one.
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 3,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(wheel, Rect::new(0, 0, 20, 5), Wheel::default()));
    let buf = render_at(&mut view, 20, 5);
    assert!(row(&buf, 2).ends_with("two"), "{:?}", row(&buf, 2));
}

#[test]
fn a_wheel_event_steps_the_edit_pane_by_the_wheel_lines_setting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\ntwo\nthree\nfour\nfive\nsix\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    render_at(&mut view, 20, 5);
    // With `panel.wheelLines` at three, one event moves three lines: the top line goes from `one` to `four`.
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 3,
        row: 3,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(wheel, Rect::new(0, 0, 20, 5), Wheel { lines: 3, rows: 1 }));
    let buf = render_at(&mut view, 20, 5);
    assert!(row(&buf, 2).ends_with("four"), "{:?}", row(&buf, 2));
}

#[test]
fn an_empty_diff_draws_no_changes_instead_of_a_blank_body() {
    let mut view = EditView::new();
    view.repo = Some(PathBuf::from("/w"));
    view.path = Some(PathBuf::from("/w/a.txt"));
    view.index = Some(0);
    view.changes = vec![change("a.txt", 0, 0)];
    view.open = true;
    view.mode = Mode::Diff;
    view.diff = Some(Vec::new());

    let buf = render_at(&mut view, 40, 4);

    assert!(
        row(&buf, 0).contains("a.txt"),
        "the title still draws: {:?}",
        row(&buf, 0)
    );
    assert!(
        row(&buf, 2).contains("(no changes)"),
        "an empty diff says so: {:?}",
        row(&buf, 2)
    );
}

#[test]
fn an_empty_file_draws_empty_file_instead_of_a_blank_body() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("empty.txt");
    write(&path, "");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);

    let buf = render_at(&mut view, 40, 4);

    assert!(
        row(&buf, 0).contains("empty.txt"),
        "the title still draws: {:?}",
        row(&buf, 0)
    );
    assert!(
        row(&buf, 2).contains("(empty file)"),
        "an empty file says so: {:?}",
        row(&buf, 2)
    );
}

#[test]
fn a_space_on_a_checkbox_line_flips_the_box_and_on_prose_it_types() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("note.md");
    write(&path, "# Note\n- [ ] milk\n  - [X] done\nplain prose\n");
    let mut view = EditView::new();
    view.open(path, None);
    view.set_mode(Mode::File);
    view.set_title(Some("Note".to_owned()));
    view.begin_edit();
    settle(&mut view, |view| view.loaded);

    // The cursor is on the heading: a space there is text, not a box.
    assert!(view.on_key(key(KeyCode::Char(' ')), Instant::now()));
    assert_eq!(view.text(), " # Note\n- [ ] milk\n  - [X] done\nplain prose\n");

    // Down onto the first box: space ticks it.
    assert_eq!(view.focus, Focus::Edit, "the pane opens ready to edit a note");
    // The cursor moves by screen rows, so the area has to have been laid out once (the app renders every frame).
    let _ = render_at(&mut view, 40, 12);
    let _ = view.on_key(key(KeyCode::Down), Instant::now());
    assert_eq!(
        view.area.as_ref().expect("loaded").cursor_line(),
        1,
        "the cursor is on the first box"
    );
    assert!(view.on_key(key(KeyCode::Char(' ')), Instant::now()));
    assert!(view.dirty());
    assert_eq!(view.text(), " # Note\n- [x] milk\n  - [X] done\nplain prose\n");

    // And on the indented `[X]` it untick, keeping the indentation.
    assert!(view.on_key(key(KeyCode::Down), Instant::now()));
    assert!(view.on_key(key(KeyCode::Char(' ')), Instant::now()));
    assert_eq!(view.text(), " # Note\n- [x] milk\n  - [ ] done\nplain prose\n");
}

#[test]
fn toggle_box_keeps_indentation_and_declines_a_line_without_one() {
    assert_eq!(toggle_box("- [ ] one"), Some("- [x] one".to_owned()));
    assert_eq!(toggle_box("  - [x] two"), Some("  - [ ] two".to_owned()));
    assert_eq!(toggle_box("\t- [X] three"), Some("\t- [ ] three".to_owned()));
    assert_eq!(toggle_box("- [x]  trailing  "), Some("- [ ]  trailing  ".to_owned()));
    assert_eq!(toggle_box("plain"), None);
    assert_eq!(toggle_box("- [y] other"), None);
}

/// The pane's title row and foot at the current stage, as text: the badge, the path, the state and the keys.
fn stage_screen(view: &mut EditView) -> String {
    let buf = render_at(view, 70, 6);
    format!("{}\n{}", row(&buf, 0), row(&buf, 5))
}

#[test]
fn the_stage_badge_leads_the_title_and_the_foot_names_that_stages_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\ntwo\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.open(path, None);
    settle(&mut view, |view| view.loaded);

    // A file that is not a changed file opens in File mode: the stage is VIEW.
    assert_eq!(view.stage(), Stage::View);
    let view_stage = stage_screen(&mut view);
    assert!(view_stage.starts_with(" VIEW a.txt"), "{view_stage}");
    assert!(
        view_stage.ends_with("i edit · t diff · [ ] next file · esc to prompt"),
        "{view_stage}"
    );

    // `i` takes the buffer's keys: EDIT.
    assert!(view.on_key(key(KeyCode::Char('i')), Instant::now()));
    assert_eq!(view.stage(), Stage::Edit);
    let edit_stage = stage_screen(&mut view);
    assert!(edit_stage.starts_with(" EDIT a.txt"), "{edit_stage}");
    assert!(edit_stage.ends_with("ctrl+s save · esc stop editing"), "{edit_stage}");

    // `ctrl+t` shows the diff: DIFF, read-only.
    assert!(view.on_key(ctrl('t'), Instant::now()));
    assert_eq!(view.stage(), Stage::Diff);
    let diff_stage = stage_screen(&mut view);
    assert!(diff_stage.starts_with(" DIFF a.txt"), "{diff_stage}");
    assert!(
        diff_stage.ends_with("t file · [ ] next file · esc to prompt"),
        "{diff_stage}"
    );

    insta::assert_snapshot!(
        "stage_titles",
        format!("{view_stage}\n--\n{edit_stage}\n--\n{diff_stage}")
    );
}

#[test]
fn the_rule_is_the_accent_while_the_pane_has_the_keys_and_muted_while_the_prompt_does() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    let theme = Theme::default();

    assert!(view.is_focused(), "an open gives the pane its keys");
    let buf = render_at(&mut view, 40, 4);
    assert_eq!(
        buf[(0, 1)].fg,
        theme.color(Token::Accent),
        "the pane with the keys rules in the accent"
    );

    view.blur();
    let buf = render_at(&mut view, 40, 4);
    assert_eq!(
        buf[(0, 1)].fg,
        theme.color(Token::BorderMuted),
        "the prompt with the keys mutes the pane's rule"
    );
    assert_eq!(buf[(0, 0)].fg, theme.color(Token::Muted), "the badge of VIEW is muted");
}

/// The theme the colour tests draw with: a text colour of its own, so a cell that carries no syntax colour can be
/// told from a coloured one (the built-in theme's text is the terminal's own colour).
fn colour_theme() -> Theme {
    let mut theme = Theme::default();
    theme.colors.text = ratatui::style::Color::Rgb(0xd0, 0xd0, 0xd0);
    theme
}

/// The pane drawn into a fresh buffer with `theme`.
fn render_in(view: &mut EditView, width: u16, height: u16, theme: &Theme) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, theme, Instant::now());
    buf
}

/// The foreground colour of the cell at the first `needle` in row `y`; `None` when the row does not hold it.
fn fg_at(buf: &Buffer, y: u16, needle: &str) -> Option<ratatui::style::Color> {
    let text = row(buf, y);
    let at = text.find(needle)?;
    let x = u16::try_from(text.get(..at).map_or(0, |head| head.chars().count())).ok()?;
    buf.cell((x, y)).map(|cell| cell.fg)
}

/// Every cell of the body rows from `first_x` on carries the plain text colour.
fn assert_plain(buf: &Buffer, rows: std::ops::RangeInclusive<u16>, first_x: u16, plain: ratatui::style::Color) {
    for y in rows {
        for x in first_x..buf.area.width {
            assert_eq!(
                buf.cell((x, y)).map(|cell| cell.fg),
                Some(plain),
                "cell ({x}, {y}) is not coloured"
            );
        }
    }
}

#[test]
fn a_rust_and_a_python_file_show_their_colours_in_view() {
    let dir = tempfile::tempdir().expect("tempdir");
    let theme = colour_theme();
    let plain = theme.color(Token::Text);

    // The cursor sits on the first cell of the first line, so the tokens are not there.
    let rust = dir.path().join("a.rs");
    write(&rust, "// head\nfn main() {\n}\n");
    let mut view = EditView::new();
    view.open(rust, None);
    settle(&mut view, |view| view.loaded);
    assert_eq!(view.stage(), Stage::View, "a plain path opens in VIEW");
    let buf = render_in(&mut view, 40, 8, &theme);
    assert_eq!(row(&buf, 2), "1 // head");
    assert_eq!(row(&buf, 3), "2 fn main() {");
    let keyword = fg_at(&buf, 3, "fn").expect("the keyword is coloured");
    let function = fg_at(&buf, 3, "main").expect("the function name is coloured");
    assert_ne!(keyword, function, "a keyword and a function name differ");
    assert_ne!(keyword, plain, "the keyword is not the pane's plain text");
    assert_eq!(fg_at(&buf, 3, "("), Some(plain), "punctuation stays plain");
    let comment = fg_at(&buf, 2, "head").expect("the comment is coloured");
    assert_ne!(comment, plain, "the comment is not plain");
    assert_ne!(comment, keyword, "a comment and a keyword differ");

    let python = dir.path().join("b.py");
    write(&python, "# head\ndef f(x):\n    return x\n");
    let mut view = EditView::new();
    view.open(python, None);
    settle(&mut view, |view| view.loaded);
    let buf = render_in(&mut view, 40, 8, &theme);
    assert_eq!(row(&buf, 3), "2 def f(x):");
    assert_ne!(
        fg_at(&buf, 3, "def"),
        fg_at(&buf, 3, "f("),
        "python's keyword and function name differ"
    );
    assert_ne!(fg_at(&buf, 3, "def"), Some(plain), "the keyword is coloured");
    assert_eq!(fg_at(&buf, 3, ":"), Some(plain), "punctuation stays plain");
}

#[test]
fn typing_recolours_the_touched_line_and_parses_once_per_frame() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.rs");
    write(&path, "// head\nlet a = 1;\nlet b = 2;\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    let theme = colour_theme();
    let plain = theme.color(Token::Text);

    let buf = render_in(&mut view, 40, 8, &theme);
    let keyword = fg_at(&buf, 3, "let").expect("`let` is coloured");
    assert_ne!(keyword, plain);
    assert_eq!(view.area.as_ref().expect("buffer").parses(), 1, "one parse of the file");

    // Two characters typed into the second line make it a comment. The frame after them reparses once (not once per
    // key), and only the drawn rows are coloured (the area's own test pins that).
    let now = Instant::now();
    assert!(view.on_key(key(KeyCode::Char('i')), now), "i enters Edit");
    assert!(
        view.on_key(key(KeyCode::Down), now),
        "the cursor goes to the second line"
    );
    assert!(view.on_key(key(KeyCode::Char('/')), now));
    assert!(view.on_key(key(KeyCode::Char('/')), now));
    assert!(view.on_key(key(KeyCode::Down), now), "and the cursor leaves it");
    let buf = render_in(&mut view, 40, 8, &theme);
    assert_eq!(view.stage(), Stage::Edit);
    assert_eq!(row(&buf, 3), "2 //let a = 1;");
    let comment = fg_at(&buf, 3, "let").expect("the commented line is coloured");
    assert_ne!(comment, keyword, "the line is coloured as a comment now");
    assert_ne!(comment, plain);
    assert_eq!(
        fg_at(&buf, 4, "let"),
        Some(keyword),
        "an untouched line keeps its own colours"
    );
    assert_eq!(
        view.area.as_ref().expect("buffer").parses(),
        2,
        "two keys and one frame parse once"
    );
}

#[test]
fn a_file_with_an_unknown_extension_is_plain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.txt");
    write(&path, "fn main() {}\n// not rust\n");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);

    let theme = colour_theme();
    let buf = render_in(&mut view, 40, 8, &theme);
    assert_eq!(row(&buf, 2), "1 fn main() {}");
    // The first cell of the body is the cursor, which is a style of its own: the text after it is plain.
    assert_plain(&buf, 2..=3, 3, theme.color(Token::Text));
    assert!(
        !row(&buf, 7).contains("plain"),
        "an unknown extension says nothing: {:?}",
        row(&buf, 7)
    );
}

#[test]
fn a_large_file_is_plain_and_the_foot_says_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("big.rs");
    // Over the 256 KiB threshold: 120k short lines.
    write(&path, &"fn f() {}\n".repeat(120_000));
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);

    let theme = colour_theme();
    let buf = render_in(&mut view, 60, 8, &theme);
    assert!(row(&buf, 2).ends_with("1 fn f() {}"), "{:?}", row(&buf, 2));
    // 120k lines make the gutter seven columns wide; the cursor takes the first cell of the text.
    assert_plain(&buf, 2..=4, 8, theme.color(Token::Text));
    let foot = row(&buf, 7);
    assert!(foot.contains("plain: large file"), "{foot:?}");
    assert_eq!(
        foot.matches("plain: large file").count(),
        1,
        "the foot says it once: {foot:?}"
    );
}

#[test]
fn the_diff_keeps_its_own_colours() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nfn main() {}\nc\n");
    let found = changes::scan(dir.path(), &Baseline::default()).expect("scan");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(found);
    view.open(dir.path().join("a.txt"), None);
    settle(&mut view, |view| view.diff.is_some());
    assert_eq!(view.mode(), Mode::Diff);

    let theme = colour_theme();
    // Tall enough for the whole diff: its header, the hunk header, the context, the removed and the added line.
    let buf = render_in(&mut view, 60, 16, &theme);
    let added = (2..buf.area.height)
        .find(|&y| row(&buf, y).contains("+fn main() {}"))
        .expect("the added line is in the diff");
    assert_eq!(
        fg_at(&buf, added, "fn"),
        Some(theme.color(Token::ToolDiffAdded)),
        "an added line is green, not highlighted"
    );
    assert_eq!(
        fg_at(&buf, added, "fn"),
        fg_at(&buf, added, "main"),
        "the diff colour is not split by the syntax"
    );
}

/// Opens `path` in the marked view and waits for its marks.
pub(super) fn opened_marked(dir: &Path, path: &str) -> EditView {
    let mut view = EditView::new();
    view.set_repo(dir.to_path_buf());
    view.open(dir.join(path), None);
    view.set_mode(Mode::Marked);
    settle(&mut view, |view| view.marks.is_some());
    view
}

#[test]
fn a_changed_file_opens_whole_with_its_changes_marked_and_the_counter() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let view = opened_marked(dir.path(), "a.txt");

    assert_eq!(view.stage(), Stage::Marked);
    assert_eq!(view.change_position(), Some((1, 2)), "two changes: b to B, and d");
    let marks = view.marks.as_ref().expect("marks");
    assert!(
        marks
            .rows
            .iter()
            .any(|row| row.text == "B" && row.kind == marks::Kind::Modified)
    );
    assert!(
        marks
            .rows
            .iter()
            .any(|row| row.text == "d" && row.kind == marks::Kind::Added)
    );
    assert!(
        marks
            .rows
            .iter()
            .any(|row| row.text == "c" && row.kind == marks::Kind::Same)
    );
    assert!(
        marks
            .rows
            .iter()
            .any(|row| row.text == "b" && row.kind == marks::Kind::Removed)
    );
}

#[test]
fn the_marked_view_draws_the_whole_file_and_the_counter() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    let buf = render_at(&mut view, 60, 12);
    let text = (0..12).map(|y| row(&buf, y)).collect::<Vec<_>>().join("\n");
    assert!(text.contains("MARKED"), "{text}");
    assert!(text.contains("change 1/2"), "{text}");
    assert!(text.contains('B'), "the new line is drawn: {text}");
    assert!(
        text.lines().any(|line| line == "3   c"),
        "the unchanged lines are drawn too: {text}"
    );
}

#[test]
fn brackets_jump_between_changes_wrap_round_and_the_c_of_bracket_c_is_swallowed() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    assert!(view.on_key(key(KeyCode::Char(']')), Instant::now()));
    assert_eq!(view.change_position(), Some((2, 2)));
    assert!(view.on_key(key(KeyCode::Char(']')), Instant::now()));
    assert_eq!(
        view.change_position(),
        Some((1, 2)),
        "the last change wraps to the first"
    );
    assert!(view.on_key(key(KeyCode::Char('[')), Instant::now()));
    assert_eq!(view.change_position(), Some((2, 2)));
    assert!(
        view.on_key(key(KeyCode::Char('c')), Instant::now()),
        "c is the pane's, not the prompt's"
    );
    assert_eq!(view.change_position(), Some((2, 2)), "c moves nothing");
    assert_eq!(view.mode(), Mode::Marked, "the walk never leaves the marked view");
}

#[test]
fn d_toggles_the_diff_only_rows_and_keeps_the_change_in_view() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    let whole = view.marks.as_ref().expect("marks").shown(false);
    assert!(view.on_key(key(KeyCode::Char('d')), Instant::now()));
    assert!(view.diff_only);
    assert!(view.marks.as_ref().expect("marks").shown(true) < whole);
    assert!(view.on_key(key(KeyCode::Char('d')), Instant::now()));
    assert!(!view.diff_only);

    // A change far down a long file is on screen again after the whole file comes back.
    let body = (1..=40).map(|n| format!("line {n}\n")).collect::<Vec<_>>().concat();
    write(&dir.path().join("long.txt"), &body);
    git(dir.path(), &["add", "long.txt"]);
    git(dir.path(), &["commit", "-q", "-m", "long"]);
    write(&dir.path().join("long.txt"), &body.replace("line 35\n", "CHANGED\n"));
    let mut view = opened_marked(dir.path(), "long.txt");
    render_at(&mut view, 60, 8);
    assert!(view.on_key(key(KeyCode::Char('d')), Instant::now()));
    render_at(&mut view, 60, 8);
    assert!(view.on_key(key(KeyCode::Char('d')), Instant::now()));
    let buf = render_at(&mut view, 60, 8);
    let text = (0..8).map(|y| row(&buf, y)).collect::<Vec<_>>().join("\n");
    assert!(text.contains("CHANGED"), "the change is in view: {text}");
}

#[test]
fn x_asks_once_then_discards_the_change_under_the_cursor() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");

    assert!(view.on_key(key(KeyCode::Char('x')), Instant::now()));
    assert_eq!(
        view.confirm_question().as_deref(),
        Some("discard change 1/2"),
        "the confirm box asks"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "a\nB\nc\nd\n",
        "nothing written yet"
    );

    assert!(view.on_key(key(KeyCode::Char('y')), Instant::now()));
    settle(&mut view, |view| {
        !view.writing && view.marks.as_ref().is_some_and(|marks| marks.changes.len() == 1)
    });
    assert_eq!(
        fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "a\nb\nc\nd\n",
        "the first change is discarded, the second stays"
    );
}

#[test]
fn n_cancels_a_pending_discard_and_other_keys_wait_for_the_answer() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    assert!(view.on_key(key(KeyCode::Char('x')), Instant::now()));
    assert!(view.on_key(key(KeyCode::Char(']')), Instant::now()));
    assert!(view.confirm.is_some(), "the box holds the keys");
    assert_eq!(view.change_position(), Some((1, 2)), "the jump waits behind the box");
    assert!(view.on_key(key(KeyCode::Char('n')), Instant::now()));
    assert!(view.confirm.is_none(), "n cancels");
    assert!(!view.writing);
}

#[test]
fn s_stages_the_change_under_the_cursor_into_the_index() {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    // The second change, so that acting on the first one whatever the cursor says would show.
    assert!(view.on_key(key(KeyCode::Char(']')), Instant::now()));
    assert!(view.on_key(key(KeyCode::Char('s')), Instant::now()));
    settle(&mut view, |view| {
        !view.writing && view.marks.as_ref().is_some_and(|marks| marks.changes.len() == 1)
    });
    let staged = Command::new("git")
        .current_dir(dir.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["diff", "--cached", "--no-color"])
        .output()
        .expect("git");
    let staged = String::from_utf8_lossy(&staged.stdout).to_string();
    assert!(staged.contains("+d"), "{staged}");
    assert!(
        !staged.contains("+B"),
        "only the change under the cursor is staged: {staged}"
    );
}

#[test]
fn an_untracked_file_is_all_new_and_s_then_x_stage_and_delete_it() {
    let dir = repo();
    write(&dir.path().join("new.txt"), "x\ny\n");
    let mut view = opened_marked(dir.path(), "new.txt");
    assert_eq!(view.change_position(), Some((1, 1)));
    let marks = view.marks.as_ref().expect("marks");
    assert!(marks.untracked);
    assert!(marks.rows.iter().all(|row| row.kind == marks::Kind::Added));

    assert!(view.on_key(key(KeyCode::Char('s')), Instant::now()));
    settle(&mut view, |view| {
        !view.writing && view.marks.as_ref().is_some_and(|m| !m.untracked)
    });
    assert!(dir.path().join("new.txt").exists());

    write(&dir.path().join("gone.txt"), "z\n");
    let mut view = opened_marked(dir.path(), "gone.txt");
    assert!(view.on_key(key(KeyCode::Char('x')), Instant::now()));
    assert!(dir.path().join("gone.txt").exists(), "x asks first");
    assert!(view.on_key(key(KeyCode::Char('y')), Instant::now()));
    settle(&mut view, |view| !view.writing && !view.loading);
    assert!(
        !dir.path().join("gone.txt").exists(),
        "the second x deletes the untracked file"
    );
}

/// The keys an operator can press in the buffer: the cursor, the editing keys and the Tab that rat-text's `insert_tab`
/// once panicked on.
const EDIT_KEYS: &[KeyCode] = &[
    KeyCode::Tab,
    KeyCode::Enter,
    KeyCode::Backspace,
    KeyCode::Delete,
    KeyCode::Left,
    KeyCode::Right,
    KeyCode::Up,
    KeyCode::Down,
    KeyCode::Home,
    KeyCode::End,
    KeyCode::PageUp,
    KeyCode::PageDown,
    KeyCode::Char('a'),
];

/// A file with no newline at its end, in Edit: Right at its end and then Tab used to panic in rat-text.
#[test]
fn tab_after_right_at_the_end_of_a_file_without_a_newline_keeps_the_app_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "    x");
    let mut view = EditView::new();
    view.open(path, None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();
    assert!(view.on_key(key(KeyCode::Char('i')), now));
    assert!(view.on_key(key(KeyCode::End), now));
    assert!(view.on_key(key(KeyCode::Right), now));
    assert!(view.on_key(key(KeyCode::Tab), now), "tab is the buffer's");
    assert_eq!(
        view.text(),
        "    x   ",
        "the cursor stays on the line: a tab from column 5 fills to column 8"
    );
}

/// The external editor empties the file while the pane is in Edit, and the keys that follow reach the buffer: the
/// reload leaves no cursor past the new text.
#[test]
fn tab_and_edit_keys_after_an_external_editor_emptied_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "abcdef\nxyz\n");
    let mut view = EditView::new();
    view.open(path.clone(), None);
    settle(&mut view, |view| view.loaded);
    let now = Instant::now();
    assert!(view.on_key(key(KeyCode::Char('i')), now));
    for _ in 0..5 {
        view.on_key(key(KeyCode::Right), now);
    }
    write(&path, "");
    view.reload();
    settle(&mut view, |view| view.loaded);
    assert!(view.on_key(key(KeyCode::Char('i')), now));
    assert!(view.on_key(key(KeyCode::Tab), now));
    assert_eq!(view.text(), "    ");
    for code in EDIT_KEYS {
        view.on_key(key(*code), now);
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]

    /// Random edit keys, interleaved with the file being replaced on disk and read back (what the external editor and
    /// the stamp check do), never panic the buffer.
    #[test]
    fn random_edit_keys_and_text_replacements_never_panic(
        replacements in proptest::collection::vec(
            proptest::collection::vec(proptest::sample::select(vec!["", "x", "\n", "\tyz", "é", "ab\n\n"]), 0..6),
            1..6,
        ),
        steps in proptest::collection::vec(0..14usize, 1..80),
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a.txt");
        write(&path, &replacements[0].concat());
        let mut view = EditView::new();
        view.open(path.clone(), None);
        settle(&mut view, |view| view.loaded);
        let now = Instant::now();
        view.on_key(key(KeyCode::Char('i')), now);
        let mut next_text = replacements.iter().cycle();
        for step in steps {
            if let Some(code) = EDIT_KEYS.get(step) {
                view.on_key(key(*code), now);
            } else {
                write(&path, &next_text.next().map(|pieces| pieces.concat()).unwrap_or_default());
                view.reload();
                settle(&mut view, |view| view.loaded);
                view.on_key(key(KeyCode::Char('i')), now);
            }
        }
    }
}
