//! Staging and discarding one change of the marked view changes no byte outside it: line ends, characters that are not
//! UTF-8, and the operator's own `diff.*` and `apply.*` settings, against real repositories.

use std::path::Path;
use std::process::Command;

use super::jobs::{Write, run_write};
use super::marks;

/// `git args` in `dir` with git's own environment dropped; its stdout.
fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// A repository whose one commit holds `name` with `bytes`, with no line end conversion whatever the machine's config
/// says.
fn repo_with(name: &str, bytes: &[u8]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    let path = dir.path().join(name);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, bytes).expect("write");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

/// What `s` or `x` on change `change` of `name` does: the marked file is read, and the write gets its patch.
fn act(dir: &Path, name: &str, change: usize, write: Write) -> Result<String, String> {
    let marks = marks::read(&dir.join(name), None).expect("the marked file");
    let patch = marks.patch(change).expect("a change");
    let span = marks.span(change).expect("its lines");
    run_write(&marks.repo, &marks.rel, write, Some((&patch, span)))
}

fn index(dir: &Path, name: &str) -> Vec<u8> {
    git(dir, &["show", &format!(":{name}")])
}

fn file(dir: &Path, name: &str) -> Vec<u8> {
    std::fs::read(dir.join(name)).expect("read")
}

fn put(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(dir.join(name), bytes).expect("write");
}

#[test]
fn staging_an_added_crlf_line_keeps_its_line_end() {
    let dir = repo_with("f.txt", b"a\r\nb\r\n");
    put(dir.path(), "f.txt", b"a\r\nnew\r\nb\r\n");
    act(dir.path(), "f.txt", 0, Write::StageHunk).expect("staged");
    assert_eq!(index(dir.path(), "f.txt"), b"a\r\nnew\r\nb\r\n");
}

#[test]
fn discarding_a_removed_crlf_line_brings_it_back_with_its_line_end() {
    let dir = repo_with("f.txt", b"a\r\nb\r\nc\r\n");
    put(dir.path(), "f.txt", b"a\r\nc\r\n");
    act(dir.path(), "f.txt", 0, Write::DiscardHunk).expect("discarded");
    assert_eq!(file(dir.path(), "f.txt"), b"a\r\nb\r\nc\r\n");
}

#[test]
fn a_changed_crlf_line_can_be_staged_and_discarded() {
    let dir = repo_with("f.txt", b"a\r\nb\r\nc\r\n");
    put(dir.path(), "f.txt", b"a\r\nB\r\nc\r\n");
    act(dir.path(), "f.txt", 0, Write::StageHunk).expect("staged");
    assert_eq!(index(dir.path(), "f.txt"), b"a\r\nB\r\nc\r\n");
    put(dir.path(), "f.txt", b"a\r\nB\r\nC\r\n");
    act(dir.path(), "f.txt", 0, Write::DiscardHunk).expect("discarded");
    assert_eq!(file(dir.path(), "f.txt"), b"a\r\nB\r\nc\r\n");
}

#[test]
fn discarding_gives_bytes_that_are_not_utf_8_back() {
    // The degree sign as Latin-1 writes it in the commit, as UTF-8 in the working file.
    let dir = repo_with("f.txt", b"20 \xb0\nx\n");
    put(dir.path(), "f.txt", "20 °\nx\n".as_bytes());
    act(dir.path(), "f.txt", 0, Write::DiscardHunk).expect("discarded");
    assert_eq!(file(dir.path(), "f.txt"), b"20 \xb0\nx\n");
}

#[test]
fn a_discard_that_would_rewrite_the_other_line_ends_changes_nothing() {
    let dir = repo_with("f.txt", b"a\nb\n");
    // With this attribute `git apply` writes the whole file with LF, the lines outside the change too.
    put(dir.path(), ".gitattributes", b"* text eol=lf\n");
    let mine: &[u8] = b"a\r\nX\r\nb\r\n";
    put(dir.path(), "f.txt", mine);
    let refused = act(dir.path(), "f.txt", 0, Write::DiscardHunk).expect_err("refused");
    assert!(refused.contains("line ends"), "{refused}");
    assert_eq!(file(dir.path(), "f.txt"), mine);
}

#[test]
fn the_operators_whitespace_fixing_does_not_rewrite_a_staged_or_discarded_line() {
    let dir = repo_with("f.txt", b"a\nkeep   \nb\n");
    git(dir.path(), &["config", "apply.whitespace", "fix"]);
    put(dir.path(), "f.txt", b"a\nkeep   \nb\nadded   \n");
    act(dir.path(), "f.txt", 0, Write::StageHunk).expect("staged");
    assert_eq!(index(dir.path(), "f.txt"), b"a\nkeep   \nb\nadded   \n");
    put(dir.path(), "f.txt", b"a\nb\nadded   \n");
    act(dir.path(), "f.txt", 0, Write::DiscardHunk).expect("discarded");
    assert_eq!(file(dir.path(), "f.txt"), b"a\nkeep   \nb\nadded   \n");
}

#[test]
fn diff_noprefix_does_not_send_a_change_to_the_file_of_the_same_name_above() {
    let dir = repo_with("sub/f.txt", b"a\n");
    put(dir.path(), "f.txt", b"a\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "the one above"]);
    git(dir.path(), &["config", "diff.noprefix", "true"]);
    put(dir.path(), "sub/f.txt", b"a\nnew\n");
    act(dir.path(), "sub/f.txt", 0, Write::StageHunk).expect("staged");
    assert_eq!(index(dir.path(), "sub/f.txt"), b"a\nnew\n");
    assert_eq!(index(dir.path(), "f.txt"), b"a\n");
}

#[test]
fn a_textconv_driver_does_not_reach_the_patch() {
    let dir = repo_with("f.txt", b"abc\n");
    put(dir.path(), ".gitattributes", b"f.txt diff=upper\n");
    git(dir.path(), &["config", "diff.upper.textconv", "tr a-z A-Z <"]);
    put(dir.path(), "f.txt", b"abc\nnew\n");
    act(dir.path(), "f.txt", 0, Write::StageHunk).expect("staged");
    assert_eq!(index(dir.path(), "f.txt"), b"abc\nnew\n");
}
