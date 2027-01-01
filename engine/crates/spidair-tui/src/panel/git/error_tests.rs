//! Tests of what the Git tab says when git fails, and of the calls that end late or not at all: a push that asks for a
//! password, a write past its time, a hook that leaves a process behind.

#[cfg(unix)]
use std::path::Path;

use crossterm::event::KeyCode;

use super::tests::{ch, cloned_repo, git, key, render_at, repo, screen, session_only, settle, view_of, write};
use super::*;
use crate::panel::side::SideView;

/// A clone whose `main` and whose remote's `main` have a commit each that the other lacks.
fn diverged() -> (tempfile::TempDir, tempfile::TempDir) {
    let (origin, dir) = cloned_repo();
    for (repo, name) in [(&origin, "theirs.txt"), (&dir, "ours.txt")] {
        write(repo.path(), name, "x\n");
        git(repo.path(), &["add", "-A"]);
        git(repo.path(), &["commit", "-q", "-m", name]);
    }
    (origin, dir)
}

/// The screen's text with its line breaks taken out: a wrapped reason reads as one.
fn words(view: &mut GitView, width: u16) -> String {
    screen(&render_at(view, width, 30))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_rejected_push_and_a_refused_pull_say_why_in_a_narrow_column() {
    let (_origin, dir) = diverged();
    let mut view = view_of(dir.path());
    view.on_key(ch('P'));
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    let shown = words(&mut view, 32);
    assert!(
        shown.contains("`git push` failed: ! [rejected] main -> main"),
        "{shown}"
    );
    view.on_key(key(KeyCode::Esc));
    view.on_key(ch('p'));
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    let shown = words(&mut view, 32);
    assert!(
        shown.contains("`git pull` failed: Not possible to fast-forward, aborting."),
        "{shown}"
    );
}

#[test]
fn a_merge_conflict_names_the_file() {
    let dir = repo();
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    write(dir.path(), "a.txt", "feat\n");
    git(dir.path(), &["commit", "-q", "-a", "-m", "feat"]);
    git(dir.path(), &["switch", "-q", "main"]);
    write(dir.path(), "a.txt", "main\n");
    git(dir.path(), &["commit", "-q", "-a", "-m", "main"]);
    let mut view = view_of(dir.path());
    view.start(Some(act::Act::Merge("feat".to_owned())));
    settle(&mut view);
    let shown = words(&mut view, 60);
    assert!(shown.contains("CONFLICT (content): Merge conflict in a.txt"), "{shown}");
    let changed = view.entries(Group::Changed);
    assert_eq!(
        changed.first().map(|entry| entry.letter),
        Some('U'),
        "and the list has it at once"
    );
}

#[test]
fn an_empty_commit_says_there_is_nothing_to_commit() {
    let dir = repo();
    write(dir.path(), "new.txt", "n\n");
    let mut view = view_of(dir.path());
    // The tab asks before it takes all files; this is a commit whose files were unstaged by another git meanwhile.
    view.start(Some(act::Act::Commit {
        message: "nothing is staged".to_owned(),
        amend: false,
        signoff: false,
    }));
    settle(&mut view);
    let shown = words(&mut view, 60);
    assert!(
        shown.contains("`git commit` failed: nothing added to commit"),
        "{shown}"
    );
}

#[test]
fn a_failed_read_is_forgotten_once_a_read_works() {
    let dir = repo();
    let mut view = view_of(dir.path());
    view.reading = true;
    view.read_tx
        .send(Err("`git status` timed out after 10 s".to_owned()))
        .expect("sent");
    assert!(view.tick(Instant::now(), true), "the failure is drawn");
    assert!(words(&mut view, 60).contains("timed out"));
    view.refresh();
    let mut drawn = false;
    while view.in_flight() {
        drawn |= view.tick(Instant::now(), true);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(drawn, "the row is taken off the screen");
    assert!(!words(&mut view, 60).contains("timed out"));
}

#[test]
fn the_reason_a_commit_was_refused_goes_when_a_message_is_typed() {
    let dir = repo();
    write(dir.path(), "a.txt", "changed\n");
    let mut view = view_of(dir.path());
    view.on_key(ch('c'));
    view.on_key(key(KeyCode::Enter));
    let shown = words(&mut view, 60);
    assert!(shown.contains("a commit needs a message"), "{shown}");
    assert!(
        shown.contains("[ Commit 1 file enter ]"),
        "the buttons keep their row: {shown}"
    );
    view.on_key(ch('f'));
    let shown = words(&mut view, 60);
    assert!(!shown.contains("a commit needs a message"), "{shown}");
}

#[test]
fn a_folder_git_refuses_is_not_called_a_folder_without_a_repository() {
    let dir = repo();
    // A repository git will not read, as one that another user owns: the tab must not offer `git init` for it.
    write(dir.path(), ".git/config", "[core\n");
    let mut view = GitView::new();
    view.set_sources(session_only(dir.path().to_path_buf()));
    view.refresh();
    settle(&mut view);
    assert!(!view.repo_mode(), "not the empty state");
    let shown = words(&mut view, 100);
    assert!(shown.contains("git failed: fatal: bad config"), "{shown}");
}

#[test]
fn a_read_leaves_the_index_alone() {
    let dir = repo();
    let index = dir.path().join(".git/index");
    // The file's time moves and its content does not: `git diff` writes the new time into the index, under its lock.
    thread::sleep(Duration::from_millis(1100));
    write(dir.path(), "a.txt", "a\nb\n");
    let before = std::fs::read(&index).expect("the index");
    status::read(dir.path()).expect("reads");
    assert!(
        std::fs::read(&index).expect("the index") == before,
        "the poll rewrote the index"
    );
}

#[cfg(unix)]
mod hooks {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn hook(dir: &Path, name: &str, script: &str) {
        let path = dir.join(".git/hooks").join(name);
        write(dir, &format!(".git/hooks/{name}"), &format!("#!/bin/sh\n{script}\n"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn a_process_a_hook_leaves_behind_does_not_hold_the_commit() {
        let dir = repo();
        hook(dir.path(), "post-commit", "echo from the hook >&2\nsleep 20 &");
        write(dir.path(), "a.txt", "changed\n");
        let started = Instant::now();
        let output = status::git_output(dir.path(), &["commit", "-a", "-m", "x"], Duration::from_secs(15));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
        let warnings = output.expect("committed").warnings;
        assert!(
            warnings.contains("from the hook"),
            "what was printed is kept: {warnings:?}"
        );
    }

    #[test]
    fn a_write_past_its_time_leaves_no_lock_and_no_hook_behind() {
        let dir = repo();
        let pid = dir.path().join(".git/filter-pid");
        write(dir.path(), ".gitattributes", "*.slow filter=slow\n");
        let clean = format!("echo $$ > '{}'; exec sleep 60", pid.display());
        git(dir.path(), &["config", "filter.slow.clean", &clean]);
        write(dir.path(), "x.slow", "x\n");
        let error = status::git_output(dir.path(), &["add", "x.slow"], Duration::from_secs(2)).expect_err("too slow");
        assert!(error.contains("timed out"), "{error}");
        assert!(
            !dir.path().join(".git/index.lock").exists(),
            "the next write would fail on it"
        );
        let pid: i32 = std::fs::read_to_string(&pid)
            .expect("it ran")
            .trim()
            .parse()
            .expect("a pid");
        let gone = (0..200).any(|_| {
            thread::sleep(Duration::from_millis(10));
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err()
        });
        assert!(gone, "the filter outlived the write");
    }

    #[test]
    fn a_write_has_no_terminal_to_ask_on() {
        let dir = repo();
        hook(
            dir.path(),
            "pre-commit",
            "if (: < /dev/tty) 2>/dev/null; then exit 1; fi",
        );
        write(dir.path(), "a.txt", "changed\n");
        let output = status::git_output(dir.path(), &["commit", "-a", "-m", "x"], Duration::from_secs(20));
        assert!(output.is_ok(), "the hook could open the terminal: {output:?}");
        assert_eq!(
            status::git(dir.path(), &["log", "-1", "--format=%s"], Duration::from_secs(20)).as_deref(),
            Ok("x\n")
        );
    }
}
