//! Unit tests of the watchdog's disk and git reads, on temp trees and a temp repo.

use std::fs;
use std::path::Path;
use std::process::Command;

use super::*;

/// Runs git in `dir` with git's own environment removed, so a hook-inherited `GIT_DIR` cannot point it at another repo.
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn files_walks_four_levels_and_keeps_only_the_named_ones() {
    let root = tempfile::tempdir().expect("tempdir");
    let deep = root.path().join("d1/d2/d3/d4");
    fs::create_dir_all(deep.join("d5")).expect("dirs");
    fs::write(root.path().join("top.txt"), "t").expect("write");
    fs::write(deep.join("keep.txt"), "k").expect("write");
    fs::write(deep.join("d5/too-deep.txt"), "x").expect("write");

    let mut names: Vec<String> = files(root.path(), None).into_iter().map(|f| f.name).collect();
    names.sort();
    assert_eq!(names, ["keep.txt", "top.txt"], "the fifth level is not walked");

    let only_top: Vec<String> = files(root.path(), Some(|n| n.starts_with("top")))
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert_eq!(only_top, ["top.txt"]);
}

#[test]
fn files_reports_the_modification_time_in_epoch_milliseconds() {
    let root = tempfile::tempdir().expect("tempdir");
    fs::write(root.path().join("a.txt"), "a").expect("write");
    let found = files(root.path(), None);
    assert_eq!(found.len(), 1);
    // 1.6e12 ms is 2020, 1e14 ms is the year 5138: seconds and microseconds both fall outside.
    assert!(
        found[0].mtime > 1.6e12 && found[0].mtime < 1e14,
        "epoch ms, got {}",
        found[0].mtime
    );
    assert_eq!(found[0].path, root.path().join("a.txt"));
}

#[test]
fn files_of_a_missing_directory_are_empty() {
    assert_eq!(files(Path::new("/definitely/not/a/dir/for/ext-away"), None).len(), 0);
}

#[test]
fn tail_returns_the_last_whole_lines_of_a_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("log.txt");
    fs::write(&path, "line1\nline2\nline3\n").expect("write");
    assert_eq!(tail(&path, 8), "line3\n", "the cut first line is dropped");
    assert_eq!(tail(&path, 1000), "line1\nline2\nline3\n", "a short file is read whole");
}

#[test]
fn tail_from_the_middle_without_a_newline_keeps_the_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("one.txt");
    fs::write(&path, "abcdefghij").expect("write");
    assert_eq!(tail(&path, 4), "ghij");
}

#[test]
fn tail_of_a_missing_file_is_empty() {
    assert_eq!(tail(Path::new("/definitely/not/a/file/for/ext-away"), 10), "");
}

#[test]
fn git_heads_of_a_repo_are_its_branch_heads_sorted_and_joined() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    let mut commits: Vec<String> = ["one", "two", "three"]
        .into_iter()
        .map(|message| {
            git(dir.path(), &["commit", "-q", "--allow-empty", "-m", message]);
            let head = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["rev-parse", "HEAD"])
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .expect("git runs");
            String::from_utf8_lossy(&head.stdout).trim().to_string()
        })
        .collect();
    // The default branch stays on the last commit. Branches whose names run against the ids: git lists by name.
    let last = commits[2].clone();
    commits.sort_unstable_by(|a, b| b.cmp(a));
    for (name, id) in ["a", "b", "c"].into_iter().zip(&commits) {
        git(dir.path(), &["branch", name, id]);
    }
    let repo = dir.path().to_string_lossy().into_owned();
    let heads = git_heads(&repo).expect("a readable repo has heads");
    let mut expected = commits.clone();
    expected.push(last);
    expected.sort_unstable();
    assert_eq!(heads, expected.join(","), "one id per branch, sorted");
}

#[test]
fn git_heads_of_an_empty_repo_is_an_empty_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    assert_eq!(git_heads(&dir.path().to_string_lossy()), Some(String::new()));
}

#[test]
fn git_heads_of_a_missing_path_is_none() {
    // A path that does not exist fails whatever repo the temp dir may sit in (TMPDIR can be inside one).
    assert_eq!(git_heads("/definitely/not/a/repo/for/ext-away"), None);
}

#[test]
fn the_walk_stops_at_the_entry_limit() {
    let root = tempfile::tempdir().expect("tempdir");
    for i in 0..=WALK_MAX_ENTRIES {
        fs::write(root.path().join(format!("f{i}.txt")), "x").expect("write");
    }
    assert_eq!(files(root.path(), None).len(), WALK_MAX_ENTRIES as usize);
}
