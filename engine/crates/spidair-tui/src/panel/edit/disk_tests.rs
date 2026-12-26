//! Tests of the pane's buffer against the file on disk: what a save keeps and refuses, what a reload keeps, and what
//! the marked view's writes may touch.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};

use super::chrome::fit_left;
use super::disk::{read_stamped, stamp_of};
use super::jobs::Reply;
use super::tests::{change, ctrl, git, key, opened_marked, render_at, repo, row, settle, write};
use super::{EditView, Mode, POLL};
use crate::panel::changes;
use crate::panel::changes::Baseline;
use crate::panel::wheel::Wheel;

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

fn press(view: &mut EditView, code: KeyCode) {
    view.on_key(key(code), Instant::now());
}

/// `path` in the file view, read.
fn opened(path: &Path) -> EditView {
    let mut view = EditView::new();
    view.open(path.to_path_buf(), None);
    settle(&mut view, |view| view.loaded);
    view
}

/// Types `!` at the start of the buffer and saves it.
#[cfg(unix)]
fn type_and_save(view: &mut EditView) {
    press(view, KeyCode::Char('i'));
    press(view, KeyCode::Char('!'));
    view.on_key(ctrl('s'), Instant::now());
    settle(view, |view| !view.saving);
}

/// Makes the next tick look at the file.
fn check_now(view: &mut EditView) {
    view.next_check = Some(Instant::now());
}

#[cfg(unix)]
#[test]
fn a_save_keeps_the_files_permissions_and_its_symlink() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().expect("tempdir");
    for mode in [0o600, 0o755] {
        let path = dir.path().join(format!("f{mode:o}"));
        write(&path, "one\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");
        type_and_save(&mut opened(&path));
        assert_eq!(read(&path), "!one\n");
        let kept = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(kept, mode, "{kept:o}");
    }

    let real = dir.path().join("real/rc");
    write(&real, "one\n");
    let link = dir.path().join("rc");
    symlink("real/rc", &link).expect("symlink");
    let mut view = opened(&link);
    type_and_save(&mut view);
    assert!(link.is_symlink(), "the link is still a link");
    assert_eq!(read(&real), "!one\n", "and its target has the text");
    assert!(!view.dirty());
    assert_eq!(
        fs::read_dir(dir.path().join("real")).expect("dir").count(),
        1,
        "no temp file left"
    );
}

#[test]
fn a_save_over_a_file_that_changed_on_disk_writes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    press(&mut view, KeyCode::Char('i'));
    press(&mut view, KeyCode::Char('!'));
    write(&path, "one\nthe agent's line\n");

    view.on_key(ctrl('s'), Instant::now());
    settle(&mut view, |view| !view.saving);

    assert_eq!(read(&path), "one\nthe agent's line\n");
    assert!(view.dirty() && view.external);
    assert_eq!(view.take_conflict().as_deref(), Some(path.as_path()));
    assert_eq!(view.take_conflict(), None, "asked once");

    view.overwrite(Instant::now());
    settle(&mut view, |view| !view.saving);
    assert_eq!(read(&path), "!one\n", "the operator's answer writes it");
    assert_eq!(view.take_conflict(), None);
}

#[test]
fn leaving_the_file_view_while_editing_gives_the_keys_back() {
    for by_click in [false, true] {
        let dir = repo();
        write(&dir.path().join("a.txt"), "a\nB\nc\n");
        let mut view = EditView::new();
        view.set_repo(dir.path().to_path_buf());
        view.set_changes(changes::scan(dir.path(), &Baseline::default()).expect("scan"));
        view.open(dir.path().join("a.txt"), None);
        settle(&mut view, |view| view.loaded);
        press(&mut view, KeyCode::Char('t'));
        press(&mut view, KeyCode::Char('i'));
        if by_click {
            render_at(&mut view, 100, 10);
            let (diff, _) = view.chips.expect("chips");
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: diff.x + 1,
                row: diff.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            };
            assert!(view.on_mouse(click, ratatui::layout::Rect::new(0, 0, 100, 10), Wheel::default()));
        } else {
            view.on_key(ctrl('t'), Instant::now());
        }
        assert_eq!(view.mode(), Mode::Diff, "by click: {by_click}");

        press(&mut view, KeyCode::Char('j'));
        assert!(!view.on_paste("pasted"), "by click: {by_click}");
        assert_eq!(view.text(), "a\nB\nc\n", "by click: {by_click}");
        assert!(!view.dirty());
    }
}

#[test]
fn a_reload_keeps_the_cursors_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    let lines = "line\n".repeat(100);
    write(&path, &lines);
    let mut view = EditView::new();
    view.open(path.clone(), Some(50));
    settle(&mut view, |view| view.loaded);

    write(&path, &format!("{lines}one more\n"));
    check_now(&mut view);
    settle(&mut view, |view| view.text().ends_with("one more\n"));

    assert_eq!(view.area.as_ref().expect("buffer").cursor_line(), 49);
}

#[test]
fn text_typed_while_a_reload_runs_is_kept() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    press(&mut view, KeyCode::Char('i'));
    press(&mut view, KeyCode::Char('!'));

    // The reply of a read that started while the buffer was still clean.
    let reply = Reply::Loaded {
        id: view.job,
        text: "two\n".to_owned(),
        stamp: stamp_of(&path),
    };
    view.apply(reply, Instant::now());

    assert_eq!(view.text(), "!one\n");
    assert!(view.dirty() && view.external);
}

#[test]
fn a_write_during_the_read_shows_as_a_change() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let (stamp, old) = read_stamped(&path, |path| {
        let old = read(path);
        write(path, "one\ntwo\n");
        old
    });
    assert_eq!(old, "one\n");
    assert_ne!(stamp, stamp_of(&path), "the old text must not pass for the new");
}

/// `a.txt` with a change on line 2 and one added line, open in the marked view with its whole file read.
fn marked_two_changes() -> (tempfile::TempDir, EditView) {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\nd\n");
    let mut view = opened_marked(dir.path(), "a.txt");
    settle(&mut view, |view| view.loaded && view.marks.is_some());
    (dir, view)
}

#[test]
fn after_a_discard_the_file_view_shows_the_file_on_disk() {
    let (dir, mut view) = marked_two_changes();
    press(&mut view, KeyCode::Char('x'));
    press(&mut view, KeyCode::Char('y'));
    settle(&mut view, |view| {
        !view.writing && view.marks.as_ref().is_some_and(|marks| marks.changes.len() == 1)
    });

    press(&mut view, KeyCode::Char('t'));
    settle(&mut view, |view| view.mode() == Mode::File && !view.loading);
    assert_eq!(view.text(), read(&dir.path().join("a.txt")));
    assert_eq!(view.text(), "a\nb\nc\nd\n");
}

#[test]
fn a_discard_question_is_dropped_when_the_marks_change() {
    let (dir, mut view) = marked_two_changes();
    let file = dir.path().join("a.txt");
    press(&mut view, KeyCode::Char('x'));
    write(&file, "new first\na\nB\nc\nd\n");
    check_now(&mut view);
    settle(&mut view, |view| {
        !view.loading && view.marks.as_ref().is_some_and(|marks| marks.changes.len() == 3)
    });

    assert_eq!(view.confirm_question(), None, "change 1 is another change now");
    press(&mut view, KeyCode::Char('y'));
    settle(&mut view, |view| !view.writing);
    assert_eq!(read(&file), "new first\na\nB\nc\nd\n");
}

#[test]
fn a_discard_of_a_file_written_since_it_was_marked_is_refused() {
    let (dir, mut view) = marked_two_changes();
    let file = dir.path().join("a.txt");
    press(&mut view, KeyCode::Char('x'));
    // The marks have not been read again yet.
    write(&file, "new first\na\nB\nc\nd\n");
    view.next_check = None;
    press(&mut view, KeyCode::Char('y'));
    settle(&mut view, |view| !view.writing);

    assert_eq!(read(&file), "new first\na\nB\nc\nd\n");
    let notice = view.take_notice().expect("says why").0;
    assert!(notice.contains("the file changed"), "{notice}");
}

#[test]
fn a_file_missing_for_a_moment_is_read_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "old\n");
    let mut view = opened(&path);

    fs::remove_file(&path).expect("remove");
    check_now(&mut view);
    settle(&mut view, |view| view.error.is_some());
    let buf = render_at(&mut view, 80, 10);
    assert!(
        row(&buf, 2).contains("a.txt"),
        "the error stands above the old text: {}",
        row(&buf, 2)
    );
    assert_eq!(row(&buf, 3).trim_start_matches(|c: char| !c.is_alphabetic()), "old");

    write(&path, "new text\n");
    check_now(&mut view);
    settle(&mut view, |view| view.text() == "new text\n");
    assert_eq!(view.error, None);
}

#[test]
fn a_discard_with_diff_noprefix_changes_the_file_it_was_asked_for() {
    let dir = repo();
    write(&dir.path().join("f"), "one\n");
    write(&dir.path().join("src/f"), "one\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "two files"]);
    git(dir.path(), &["config", "diff.noprefix", "true"]);
    write(&dir.path().join("f"), "two\n");
    write(&dir.path().join("src/f"), "two\n");

    let mut view = opened_marked(dir.path(), "src/f");
    press(&mut view, KeyCode::Char('x'));
    press(&mut view, KeyCode::Char('y'));
    settle(&mut view, |view| !view.writing);

    assert_eq!(read(&dir.path().join("src/f")), "one\n");
    assert_eq!(read(&dir.path().join("f")), "two\n");
}

#[cfg(unix)]
#[test]
fn deleting_an_untracked_file_deletes_that_name_and_nothing_else() {
    let dir = repo();
    let target = dir.path().join("a.txt");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink("a.txt", &link).expect("symlink");
    // A backslash is part of a name here, not a folder.
    let odd = dir.path().join("x\\y");
    write(&dir.path().join("x/y"), "kept\n");
    write(&odd, "goes\n");
    for name in ["link", "x\\y"] {
        let mut view = opened_marked(dir.path(), name);
        press(&mut view, KeyCode::Char('x'));
        press(&mut view, KeyCode::Char('y'));
        settle(&mut view, |view| !view.writing);
    }
    assert!(!link.is_symlink() && !odd.exists(), "both asked-for names went");
    assert_eq!(read(&target), "a\nb\nc\n");
    assert_eq!(read(&dir.path().join("x/y")), "kept\n");
}

#[test]
fn a_tab_with_nothing_to_check_asks_for_no_wake_up() {
    let dir = tempfile::tempdir().expect("tempdir");
    let binary = dir.path().join("blob.bin");
    fs::write(&binary, [0xff, 0xfe, 0x00]).expect("write");
    let mut failed = EditView::new();
    failed.open(binary, None);
    settle(&mut failed, |view| view.error.is_some());

    let mut compare = EditView::new();
    compare.open_compare_view(
        dir.path().join("compare dev"),
        dir.path().to_path_buf(),
        "dev".to_owned(),
        "main".to_owned(),
    );
    compare.reveal();
    settle(&mut compare, |view| {
        view.compare.as_ref().is_some_and(|state| state.read.is_some())
    });

    for view in [&mut failed, &mut compare] {
        view.take_notice();
        let later = Instant::now() + Duration::from_secs(2);
        view.tick(later);
        assert!(
            view.next_deadline(later).is_none_or(|due| due > later),
            "a past deadline spins the loop"
        );
    }
    // The file that could not be read is not read again while it stays the same.
    assert!(!failed.loading && failed.take_notice().is_none());
}

#[test]
fn the_diff_view_follows_the_file() {
    let dir = repo();
    let file = dir.path().join("a.txt");
    write(&file, "a\nB\nc\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(changes::scan(dir.path(), &Baseline::default()).expect("scan"));
    view.open(file.clone(), None);
    settle(&mut view, |view| view.loaded && view.diff.is_some());

    write(&file, "a\nB\nc\nanother\n");
    check_now(&mut view);
    settle(&mut view, |view| {
        view.diff
            .as_ref()
            .is_some_and(|rows| rows.iter().any(|row| row.text == "+another"))
    });
}

#[test]
fn a_file_is_not_taken_for_a_changed_file_of_the_same_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let nested = dir.path().join("docs/README.md");
    write(&dir.path().join("README.md"), "top\n");
    write(&nested, "docs\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(vec![change("README.md", 1, 0)]);
    view.open(nested, None);
    assert_eq!(view.mode(), Mode::File);
    assert_eq!(view.counts(), None);
}

/// `main` with `a.txt`, a branch `feat` that changes it, and a branch `work` with a commit of its own, checked out.
fn three_branches() -> tempfile::TempDir {
    let dir = repo();
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    write(&dir.path().join("a.txt"), "a\nfeat\nc\n");
    git(dir.path(), &["commit", "-q", "-a", "-m", "feat"]);
    git(dir.path(), &["switch", "-q", "-"]);
    git(dir.path(), &["branch", "-M", "main"]);
    git(dir.path(), &["switch", "-q", "-c", "work"]);
    write(&dir.path().join("a.txt"), "a\nwork\nc\n");
    git(dir.path(), &["commit", "-q", "-a", "-m", "work"]);
    dir
}

#[test]
fn a_file_marked_against_a_branch_is_labelled_with_it() {
    let dir = three_branches();
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.open(dir.path().join("a.txt"), None);
    view.set_marks_base(Some("feat".to_owned()));
    view.set_mode(Mode::Marked);
    settle(&mut view, |view| view.marks.is_some() && !view.bases.is_empty());

    assert_eq!(view.base_label(), Some("feat"));
    let title = row(&render_at(&mut view, 100, 8), 0);
    assert!(title.contains("vs feat · change 1/1"), "{title}");
    press(&mut view, KeyCode::Char('s'));
    let notice = view.take_notice().expect("says why").0;
    assert!(notice.starts_with("read only against feat:"), "{notice}");

    // The file view compares nothing, so it names no base.
    view.set_mode(Mode::File);
    let title = row(&render_at(&mut view, 100, 8), 0);
    assert!(!title.contains("vs feat"), "{title}");
}

#[test]
fn an_unreadable_commit_says_so() {
    let dir = repo();
    let mut view = EditView::new();
    view.open_patch_view(dir.path().join("commit beef"), dir.path().to_path_buf(), "beef", "gone");
    settle(&mut view, |view| view.diff.is_some());
    let first = view
        .diff
        .as_ref()
        .and_then(|rows| rows.first())
        .map(|row| row.text.clone());
    assert!(
        first
            .as_deref()
            .is_some_and(|line| line.starts_with("could not read the commit")),
        "{first:?}"
    );
    // A commit tab has no file and diff views to switch between.
    view.set_mode(Mode::File);
    assert_eq!(view.mode(), Mode::Patch);
    render_at(&mut view, 100, 8);
    assert_eq!(view.chips, None);
}

#[test]
fn a_path_is_cut_from_the_left_to_its_room() {
    assert_eq!(fit_left("ab", 2), "ab");
    assert_eq!(fit_left("abcdef", 4), "…def");
    assert_eq!(fit_left("abc", 1), "…");
    assert_eq!(fit_left("abc", 0), "");
}

#[test]
fn the_file_is_looked_at_only_when_due_and_nothing_else_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    write(&path, "one\ntwo\n");
    let due = Instant::now();

    for gate in ["closed", "loading", "saving", "early"] {
        // Early: the check is due a second after the tick.
        let check_at = if gate == "early" {
            due + Duration::from_secs(1)
        } else {
            due
        };
        view.next_check = Some(check_at);
        view.open = gate != "closed";
        view.loading = gate == "loading";
        view.saving = gate == "saving";
        assert!(!view.check_stamp(due), "{gate}");
        assert_eq!(view.next_check, Some(check_at), "{gate}");
    }
    // A read or a write in flight is waited for, not started again.
    for gate in ["loading", "saving"] {
        view.loading = gate == "loading";
        view.saving = gate == "saving";
        view.error = Some("kept".to_owned());
        view.refresh_buffer();
        assert_eq!(view.error.as_deref(), Some("kept"), "{gate}: no second read");
    }

    (view.loading, view.saving) = (false, false);
    view.error = None;
    view.next_check = Some(due);
    assert!(view.check_stamp(due), "due now, not only after");
    assert!(view.next_check.is_some_and(|next| next > due));
    assert!(view.loading);
}

#[test]
fn a_dirty_buffer_is_told_once_and_never_read_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    press(&mut view, KeyCode::Char('i'));
    press(&mut view, KeyCode::Char('!'));
    check_now(&mut view);
    assert!(!view.check_stamp(Instant::now()));
    assert!(!view.external, "nothing changed on disk");

    write(&path, "one\ntwo\n");
    check_now(&mut view);
    assert!(view.check_stamp(Instant::now()));
    assert!(view.external && !view.loading);
    check_now(&mut view);
    assert!(!view.check_stamp(Instant::now()), "the title says it already");

    // Back to the file view from another mode: the same answer, and no read.
    view.external = false;
    view.refresh_buffer();
    assert!(view.external && !view.loading);
}

#[test]
fn an_unchanged_marked_file_is_not_read_again() {
    let (_dir, mut view) = marked_two_changes();
    check_now(&mut view);
    assert!(!view.check_stamp(Instant::now()));
    assert!(!view.loading);
}

#[test]
fn a_new_read_of_the_same_marks_keeps_the_question_and_says_nothing_without_one() {
    let (dir, mut view) = marked_two_changes();
    view.take_notice();
    press(&mut view, KeyCode::Char('x'));
    view.start_marks();
    settle(&mut view, |view| !view.loading);
    assert_eq!(view.confirm_question().as_deref(), Some("discard change 1/2"));
    press(&mut view, KeyCode::Char('n'));

    write(&dir.path().join("a.txt"), "a\nB\nc\nd\ne\n");
    view.start_marks();
    settle(&mut view, |view| !view.loading);
    assert_eq!(view.take_notice(), None);
}

#[test]
fn a_reply_of_an_earlier_job_is_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    let id = view.job.wrapping_add(1);
    let stale = [
        Reply::Loaded {
            id,
            text: "other\n".to_owned(),
            stamp: None,
        },
        Reply::LoadFailed {
            id,
            error: "gone".to_owned(),
            stamp: None,
        },
        Reply::Saved {
            id,
            text: "other\n".to_owned(),
            stamp: None,
        },
        Reply::SaveFailed {
            id,
            error: "full".to_owned(),
        },
        Reply::Conflict { id },
        Reply::Diffed { id, rows: Vec::new() },
        Reply::Bases { id, bases: None },
    ];
    for reply in stale {
        assert!(!view.apply(reply, Instant::now()));
    }
    assert_eq!(view.text(), "one\n");
    assert_eq!(view.take_conflict(), None);
    assert_eq!(view.take_notice(), None);
}

/// A changed `a.txt` on its diff, with the diff and the file read.
fn diffed() -> (tempfile::TempDir, EditView) {
    let dir = repo();
    write(&dir.path().join("a.txt"), "a\nB\nc\n");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.set_changes(changes::scan(dir.path(), &Baseline::default()).expect("scan"));
    view.open(dir.path().join("a.txt"), None);
    settle(&mut view, |view| view.loaded && view.diff.is_some());
    (dir, view)
}

fn has_row(view: &EditView, text: &str) -> bool {
    view.diff
        .as_ref()
        .is_some_and(|rows| rows.iter().any(|row| row.text == text))
}

#[test]
fn a_list_that_moves_takes_the_diff_again() {
    let (dir, mut view) = diffed();
    write(&dir.path().join("a.txt"), "a\nB\nc\nlisted\n");
    view.next_check = None;
    view.set_changes(changes::scan(dir.path(), &Baseline::default()).expect("scan"));
    settle(&mut view, |view| has_row(view, "+listed"));

    // Under the file view the diff is left for the next `t`.
    view.set_mode(Mode::File);
    view.set_changes(Vec::new());
    assert!(has_row(&view, "+listed"));
}

#[test]
fn reading_the_file_again_on_the_diff_takes_the_diff_again() {
    let (dir, mut view) = diffed();
    write(&dir.path().join("a.txt"), "a\nB\nc\nreread\n");
    view.reload_dropping();
    settle(&mut view, |view| has_row(view, "+reread"));
}

#[test]
fn a_second_merge_waits_for_the_first() {
    let dir = three_branches();
    let mut view = EditView::new();
    view.open_compare_view(
        dir.path().join("compare feat"),
        dir.path().to_path_buf(),
        "feat".to_owned(),
        "work".to_owned(),
    );
    settle(&mut view, |view| {
        view.compare.as_ref().is_some_and(|state| state.read.is_some())
    });
    view.writing = true;
    press(&mut view, KeyCode::Char('m'));
    view.take_notice();
    press(&mut view, KeyCode::Char('y'));
    assert_eq!(view.take_notice().expect("told").0, "a write is still running");
}

#[cfg(unix)]
#[test]
fn a_tracked_symlink_is_marked_as_the_file_it_points_at() {
    let dir = repo();
    std::os::unix::fs::symlink("a.txt", dir.path().join("link")).expect("symlink");
    git(dir.path(), &["add", "link"]);
    git(dir.path(), &["commit", "-q", "-m", "link"]);
    let marks = super::marks::read(&dir.path().join("link"), None).expect("reads");
    assert_eq!(marks.rel, "a.txt");
}

#[test]
fn a_save_puts_the_next_look_at_the_file_after_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.txt");
    write(&path, "one\n");
    let mut view = opened(&path);
    press(&mut view, KeyCode::Char('i'));
    press(&mut view, KeyCode::Char('!'));
    let now = Instant::now();
    view.on_key(ctrl('s'), now);
    assert_eq!(view.next_check, Some(now + POLL));
}

#[test]
fn another_file_in_the_view_starts_with_nothing_of_the_last_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (first, second) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    write(&first, "one\ntwo\nthree\n");
    write(&second, "other\ntext\n");
    let mut view = opened(&first);
    press(&mut view, KeyCode::Char('i'));
    press(&mut view, KeyCode::Down);

    view.open(second, None);
    assert_eq!(
        view.text(),
        "",
        "the last file's text is not shown, or saved, under the new name"
    );
    settle(&mut view, |view| view.loaded);
    assert_eq!(view.area.as_ref().expect("buffer").cursor_line(), 0);
}
