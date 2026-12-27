//! Tests of the edit pane's compare and commit tabs: the compare read lands, `enter` on a commit or a file asks the app
//! for its tab, and a file marked against a branch reads that branch's version.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::panel::changes_local::real_path;
use crate::theme::Theme;

use super::compare::Open;
use super::{EditView, Mode, marks};

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        // Fixed dates: the commit hashes are the same on every run, and the ages read `now`.
        .env("GIT_AUTHOR_DATE", "@4070908800 +0000")
        .env("GIT_COMMITTER_DATE", "@4070908800 +0000")
        .stderr(std::process::Stdio::null())
        .status()
        .expect("git runs")
        .success();
    assert!(ok, "git {args:?} failed");
}

fn commit(dir: &Path, file: &str, body: &str, message: &str) {
    std::fs::write(dir.join(file), body).expect("write");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

/// `main` with `a.txt`, and `feat` one commit ahead (`b.txt`) while `main` has `c.txt` of its own.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    commit(dir.path(), "a.txt", "one\ntwo\n", "init");
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    commit(dir.path(), "a.txt", "one\nTWO\n", "feat changes a");
    git(dir.path(), &["switch", "-q", "main"]);
    commit(dir.path(), "c.txt", "c\n", "main one");
    dir
}

fn press(view: &mut EditView, code: KeyCode) -> bool {
    view.on_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

/// Ticks the pane until its compare read lands.
fn settled(view: &mut EditView) {
    let deadline = Instant::now() + Duration::from_mins(1);
    while view.compare.as_ref().is_some_and(|state| state.read.is_none()) {
        assert!(Instant::now() < deadline, "the compare did not land");
        view.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn compare_view(dir: &Path) -> EditView {
    let mut view = EditView::new();
    view.set_repo(dir.to_path_buf());
    view.open_compare_view(
        dir.join("compare feat"),
        dir.to_path_buf(),
        "feat".to_owned(),
        "main".to_owned(),
    );
    settled(&mut view);
    view
}

#[test]
fn the_compare_view_opens_in_its_mode_with_its_title_and_reads_both_sides() {
    let dir = fixture();
    let view = compare_view(dir.path());
    assert_eq!(view.mode(), Mode::Compare);
    assert_eq!(view.title_text(), "compare feat with main");
    let state = view.compare.as_ref().expect("state");
    let read = state.read.as_ref().expect("read").as_ref().expect("reads");
    assert_eq!(read.ahead.len(), 1);
    assert_eq!(read.behind.len(), 1);
    assert_eq!(read.files.len(), 1, "the branch's side: a.txt");
    assert_eq!(read.files[0].path, "a.txt");
    assert_eq!(read.ahead[0].subject, "feat changes a");
    assert_eq!(read.behind[0].subject, "main one");
}

#[test]
fn enter_on_a_commit_asks_for_its_diff_and_enter_on_a_file_asks_for_it_marked_against_the_branch() {
    let dir = fixture();
    let mut view = compare_view(dir.path());
    // The cursor starts on the first commit (ahead of current): enter asks for its diff.
    assert!(press(&mut view, KeyCode::Enter));
    match view.take_compare_open() {
        Some(Open::Commit { subject, .. }) => assert_eq!(subject, "feat changes a"),
        other => panic!("unexpected open: {other:?}"),
    }
    // Down past the commits to the file row, which asks for the file against the branch.
    for _ in 0..4 {
        press(&mut view, KeyCode::Down);
    }
    assert!(press(&mut view, KeyCode::Enter));
    match view.take_compare_open() {
        Some(Open::File { path, branch }) => {
            // Both sides in one spelling: git prints the long path, and the temp dir may be 8.3-shortened.
            assert_eq!(real_path(&path), real_path(&dir.path().join("a.txt")));
            assert_eq!(branch, "feat");
        }
        other => panic!("unexpected open: {other:?}"),
    }
}

#[test]
fn a_file_marked_against_a_branch_shows_the_changes_from_that_branch() {
    let dir = fixture();
    let path = dir.path().join("a.txt");
    let against = marks::read(&path, Some("feat")).expect("reads");
    assert!(!against.untracked, "a base is a tracked comparison");
    assert_eq!(
        against.changes.len(),
        1,
        "the one line that differs from the branch's version"
    );
    let against_index = marks::read(&path, None).expect("reads");
    assert!(against_index.changes.is_empty(), "the index and the file agree");
}

#[test]
fn a_file_with_only_staged_changes_is_marked_against_head_and_read_only() {
    let dir = fixture();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "one\nTWO staged\n").expect("write");
    git(dir.path(), &["add", "a.txt"]);
    let marks = marks::read(&path, None).expect("reads");
    assert!(marks.against_head, "the staged change is marked against HEAD");
    assert_eq!(marks.changes.len(), 1, "the staged line is marked, not an empty view");
    assert!(!marks.untracked);
}

#[test]
fn the_compare_keys_do_not_reach_the_file_keys_and_a_commit_scrolls() {
    let dir = fixture();
    let mut view = compare_view(dir.path());
    // `t` is the file view's switch: the compare view has no file, so the key is the app's and the mode stays.
    assert!(!press(&mut view, KeyCode::Char('t')));
    assert_eq!(view.mode(), Mode::Compare);
    assert!(!press(&mut view, KeyCode::Esc), "esc is the app's");
    assert!(view.take_compare_open().is_none());

    // The commit's own tab scrolls.
    view.open_patch_view(
        dir.path().join("commit feat"),
        dir.path().to_path_buf(),
        "feat",
        "feat changes a",
    );
    let deadline = Instant::now() + Duration::from_mins(1);
    while view.lines() == 0 {
        assert!(Instant::now() < deadline, "the patch did not land");
        view.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(press(&mut view, KeyCode::Down));
    assert_eq!(view.scroll, 1);
}

#[test]
fn a_commit_opened_as_a_patch_is_read_only_and_titled_with_the_commit() {
    let dir = fixture();
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    let hash = {
        let out = Command::new("git")
            .args(["log", "-1", "--format=%h", "feat"])
            .current_dir(dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("git runs");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    view.open_patch_view(
        dir.path().join(format!("commit {hash}")),
        dir.path().to_path_buf(),
        &hash,
        "feat changes a",
    );
    assert_eq!(view.mode(), Mode::Patch);
    assert_eq!(view.title_text(), format!("commit {hash} feat changes a"));
    let deadline = Instant::now() + Duration::from_mins(1);
    while view.lines() == 0 {
        assert!(Instant::now() < deadline, "the patch did not land");
        view.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!press(&mut view, KeyCode::Char('i')), "a commit is not editable");
    assert_eq!(view.mode(), Mode::Patch);
}

/// The pane drawn at `width` by `height` cells, as text: each row's symbols, trailing spaces kept out.
fn pane_at(view: &mut EditView, width: u16, height: u16) -> String {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, &Theme::default(), Instant::now());
    (0..height)
        .map(|y| {
            (0..width)
                .filter_map(|x| buf.cell((x, y)).map(|cell| cell.symbol().to_owned()))
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The rows under the pane's title row and rule.
fn body_of(text: &str) -> String {
    text.lines().skip(2).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_compare_view_draws_at_36_60_and_100_columns() {
    let dir = fixture();
    let mut view = compare_view(dir.path());
    insta::assert_snapshot!("compare_36", pane_at(&mut view, 36, 14));
    insta::assert_snapshot!("compare_60", pane_at(&mut view, 60, 14));
    insta::assert_snapshot!("compare_100", pane_at(&mut view, 100, 14));
}

#[test]
fn the_whole_file_with_its_changes_marked_draws_at_36_60_and_100_columns() {
    let dir = fixture();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "one\nTWO changed\n").expect("write");
    let mut view = EditView::new();
    view.set_repo(dir.path().to_path_buf());
    view.open(path, None);
    view.set_mode(Mode::Marked);
    let deadline = Instant::now() + Duration::from_mins(1);
    while view.change_position().is_none() {
        assert!(Instant::now() < deadline, "the marks did not land");
        view.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
    // The title row says how long ago the file was read, which is the clock: the body is the snapshot.
    insta::assert_snapshot!("marked_36", body_of(&pane_at(&mut view, 36, 10)));
    // The title row says how long ago the file was read, which is the clock: the body is the snapshot.
    insta::assert_snapshot!("marked_60", body_of(&pane_at(&mut view, 60, 10)));
    // The title row says how long ago the file was read, which is the clock: the body is the snapshot.
    insta::assert_snapshot!("marked_100", body_of(&pane_at(&mut view, 100, 10)));
}
