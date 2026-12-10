//! Tests of the diff base (`b`) in the edit pane: the bases of a branch that moved on, the default they open on (the
//! merge-base for a clean branch, HEAD for a dirty worktree), and the diff against each.

use std::fs;
use std::path::Path;
use std::process::Command;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::tests::settle;
use super::*;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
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
        .stderr(std::process::Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

/// A repository on `feat` whose commit changed `a.txt` from `main`, and whose `main` moved on after the branch point,
/// so the merge-base differs from `main`'s tip. The worktree is clean.
fn branch_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a.txt"), "a\nb\nc\n").expect("write");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "init"]);
    git(root, &["checkout", "-q", "-b", "feat"]);
    fs::write(root.join("a.txt"), "a\nB\nc\n").expect("write");
    git(root, &["commit", "-q", "-am", "feat: B"]);
    git(root, &["checkout", "-q", "main"]);
    fs::write(root.join("other.txt"), "x\n").expect("write");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "main moves on"]);
    git(root, &["checkout", "-q", "feat"]);
    dir
}

fn press(view: &mut EditView, c: char) {
    assert!(
        view.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), Instant::now()),
        "{c} is taken"
    );
}

fn opened(dir: &Path) -> EditView {
    let mut view = EditView::new();
    view.set_repo(dir.to_path_buf());
    view.open(dir.join("a.txt"), None);
    settle(&mut view, |view| !view.bases.is_empty());
    view
}

#[test]
fn a_clean_branch_opens_on_the_merge_base_and_b_cycles_head_main_merge_base() {
    let dir = branch_fixture();
    let mut view = opened(dir.path());
    let labels: Vec<&str> = view.bases.iter().map(|base| base.label.as_str()).collect();
    assert_eq!(labels, vec!["HEAD", "main", "merge-base main"]);
    assert_eq!(
        view.base_index, 2,
        "clean and not on main: the merge-base is the default"
    );
    assert_eq!(
        view.mode(),
        Mode::File,
        "a file the branch changed in its commits is not a session change"
    );

    press(&mut view, 't');
    assert_eq!(view.mode(), Mode::Diff);
    settle(&mut view, |view| view.diff.is_some());
    let rows = view.diff.as_ref().expect("diff");
    assert!(
        rows.iter().any(|row| row.text == "+B"),
        "the branch's own change: {rows:?}"
    );
    assert_eq!(view.base_label(), Some("merge-base main"), "the title names the base");

    press(&mut view, 'b');
    assert_eq!(view.base_index, 0, "after the last base comes HEAD");
    assert!(view.diff.is_none(), "a file HEAD does not change has no rows to show");
    assert!(!view.compared(), "the title says not a changed file again");

    press(&mut view, 'b');
    assert_eq!(view.base_label(), Some("main"));
    settle(&mut view, |view| view.diff.is_some());
    assert!(view.diff.as_ref().expect("diff").iter().any(|row| row.text == "+B"));

    press(&mut view, 'b');
    assert_eq!(view.base_label(), Some("merge-base main"), "and round again");
}

#[test]
fn a_dirty_worktree_opens_on_head_not_the_merge_base() {
    let dir = branch_fixture();
    fs::write(dir.path().join("a.txt"), "a\nB\nC\n").expect("write");
    let view = opened(dir.path());
    assert_eq!(view.bases.len(), 3, "the bases are still listed");
    assert_eq!(view.base_index, 0, "uncommitted changes: the pane opens on HEAD");
}

#[test]
fn a_branch_that_is_main_has_no_merge_base_entry() {
    let dir = branch_fixture();
    git(dir.path(), &["checkout", "-q", "main"]);
    let view = opened(dir.path());
    let labels: Vec<&str> = view.bases.iter().map(|base| base.label.as_str()).collect();
    assert_eq!(labels, vec!["HEAD", "main"], "main's merge-base with itself is its tip");
    assert_eq!(view.base_index, 0);
}
