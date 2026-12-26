//! Tests of what the Git tab's writes act on: the repository, the stash, the rename, the commit and the push the operator
//! asked for, also when a read, another write or another git moves something in between.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;

use super::tests::{ch, cloned_repo, git, key, repo, session_only, settle, view_of, write};
use super::*;
use crate::panel::side::SideView;

/// git's stdout in `dir`.
fn out(dir: &Path, args: &[&str]) -> String {
    status::git(dir, args, Duration::from_secs(20)).expect("git runs")
}

/// `git status --short` of `dir`, one entry a line.
fn short(dir: &Path) -> Vec<String> {
    out(dir, &["status", "--short", "--untracked-files=all"])
        .lines()
        .map(str::to_owned)
        .collect()
}

fn file(group: Group, index: usize) -> Row {
    Row::File { group, index }
}

#[test]
fn ctrl_enter_refused_while_a_write_runs_leaves_no_push_for_the_next_commit() {
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "a\nB\n");
    git(dir.path(), &["add", "-A"]);
    let mut view = view_of(dir.path());
    assert!(view.on_key(ch('c')));
    assert!(view.message.on_paste("only a commit"));
    // A fetch is in flight: the commit does not start, and nothing is remembered of it.
    view.running = Some(act::Act::Fetch);
    view.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
    view.running = None;
    assert!(view.on_key(key(KeyCode::Enter)), "enter commits");
    settle(&mut view);
    let status = view.status.as_ref().expect("a status");
    assert_eq!(
        status.ahead, 1,
        "committed and not pushed: enter was asked, not ctrl+enter"
    );
}

#[test]
fn a_read_from_before_the_commit_does_not_name_it() {
    let dir = repo();
    write(dir.path(), "a.txt", "a\nB\n");
    git(dir.path(), &["add", "-A"]);
    let mut view = view_of(dir.path());
    // A poll's read looked at the repository before the commit, and lands after it.
    let sources = session_only(dir.path().to_path_buf());
    let query = view.graph_query();
    let early = read_all(&sources, None, false, false, &query);
    view.reading = true;
    view.on_key(ch('c'));
    view.message.on_paste("the new commit");
    view.on_key(key(KeyCode::Enter));
    let deadline = Instant::now() + Duration::from_mins(1);
    while view.running.is_some() {
        assert!(Instant::now() < deadline, "the commit did not finish");
        view.tick(Instant::now(), true);
        thread::sleep(Duration::from_millis(2));
    }
    view.read_tx.send(early).expect("the view listens");
    view.tick(Instant::now(), true);
    assert_eq!(view.commit, None, "`init` is not the commit that just landed");
    settle(&mut view);
    let commit = view.commit.as_ref().expect("the commit is named");
    assert_eq!(commit.subject, "the new commit");
}

#[test]
fn a_question_is_dropped_when_the_tab_moves_to_another_repository() {
    let (one, two) = (repo(), repo());
    write(one.path(), "a.txt", "one\n");
    write(two.path(), "a.txt", "an hour of work\n");
    let mut view = view_of(one.path());
    view.select(file(Group::Changed, 0));
    assert!(view.on_key(ch('x')));
    assert!(view.confirm.is_some());
    // The open file or the Files folder moves the tab while the question waits.
    view.set_sources(session_only(two.path().to_path_buf()));
    view.refresh();
    settle(&mut view);
    assert!(view.confirm.is_none(), "the question was about the first repository");
    view.on_key(ch('y'));
    settle(&mut view);
    let kept = std::fs::read_to_string(two.path().join("a.txt")).expect("the file");
    assert_eq!(kept, "an hour of work\n");
}

#[test]
fn drop_takes_the_stash_that_was_chosen_when_another_one_was_made_meanwhile() {
    let dir = repo();
    write(dir.path(), "a.txt", "old\n");
    git(dir.path(), &["stash", "push", "-q", "-m", "old"]);
    let mut view = view_of(dir.path());
    view.focus_tree();
    view.select(Row::Stash(0));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(view.on_key(ch('d')));
    // The agent stashes while the question is open: `stash@{0}` is now its stash.
    write(dir.path(), "a.txt", "new\n");
    git(dir.path(), &["stash", "push", "-q", "-m", "new"]);
    assert!(view.on_key(ch('y')));
    settle(&mut view);
    assert_eq!(view.error, None);
    assert_eq!(out(dir.path(), &["stash", "list", "--format=%gs"]), "On main: new\n");
}

#[test]
fn a_stash_that_is_gone_is_said_and_no_other_is_taken() {
    let dir = repo();
    for name in ["kept", "chosen"] {
        write(dir.path(), "a.txt", name);
        git(dir.path(), &["stash", "push", "-q", "-m", name]);
    }
    let mut view = view_of(dir.path());
    view.focus_tree();
    view.select(Row::Stash(0));
    view.on_key(key(KeyCode::Enter));
    git(dir.path(), &["stash", "drop", "-q"]);
    assert!(view.on_key(ch('p')));
    settle(&mut view);
    let error = view.error.as_deref().expect("the red row");
    assert!(error.contains("that stash is gone"), "{error}");
    assert_eq!(out(dir.path(), &["stash", "list", "--format=%gs"]), "On main: kept\n");
}

#[test]
fn stash_and_switch_gives_the_changes_back_when_git_refuses_the_switch() {
    let dir = repo();
    let other = tempfile::tempdir().expect("tempdir");
    let tree = other.path().join("tree");
    git(dir.path(), &["branch", "taken"]);
    git(dir.path(), &["worktree", "add", "-q", &tree.to_string_lossy(), "taken"]);
    write(dir.path(), "a.txt", "changed\n");
    write(dir.path(), "staged.txt", "staged\n");
    git(dir.path(), &["add", "staged.txt"]);
    write(dir.path(), "new.txt", "untracked\n");
    let before = short(dir.path());
    let error = act::run(dir.path(), &act::Act::StashSwitch("taken".to_owned())).expect_err("taken elsewhere");
    assert!(error.contains("already used by worktree"), "{error}");
    assert_eq!(short(dir.path()), before, "the tree is as it was");
    assert_eq!(out(dir.path(), &["stash", "list"]), "", "and no stash stays behind");
}

#[test]
fn space_on_a_renamed_file_unstages_both_of_its_names() {
    let dir = repo();
    git(dir.path(), &["mv", "a.txt", "b.txt"]);
    let mut view = view_of(dir.path());
    let row = view.entry(Group::Staged, 0).cloned().expect("the rename");
    assert_eq!(
        (row.letter, row.path.as_str(), row.from.as_deref()),
        ('R', "b.txt", Some("a.txt"))
    );
    view.select(file(Group::Staged, 0));
    assert!(view.on_key(ch(' ')));
    settle(&mut view);
    assert_eq!(
        short(dir.path()),
        [" D a.txt", "?? b.txt"],
        "nothing of the rename stays staged"
    );
}

#[test]
fn unstaging_works_before_the_first_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    write(dir.path(), "a.txt", "a\n");
    write(dir.path(), "b.txt", "b\n");
    git(dir.path(), &["add", "-A"]);
    let mut view = view_of(dir.path());
    view.select(file(Group::Staged, 0));
    assert!(view.on_key(ch(' ')));
    settle(&mut view);
    assert_eq!(
        (view.error.as_deref(), short(dir.path())),
        (None, vec!["A  b.txt".to_owned(), "?? a.txt".to_owned()])
    );
    assert!(view.on_key(ch('u')));
    settle(&mut view);
    assert_eq!(
        (view.error.as_deref(), short(dir.path())),
        (None, vec!["?? a.txt".to_owned(), "?? b.txt".to_owned()])
    );
}

#[test]
fn a_group_longer_than_a_command_line_is_staged_whole() {
    // Past the system's limit for one command line: 32,767 characters on Windows, 2 MB on Linux.
    let (count, width) = if cfg!(windows) { (400, 100) } else { (11_000, 200) };
    let dir = repo();
    for index in 0..count {
        write(dir.path(), &format!("{index:0>width$}"), "");
    }
    let mut view = view_of(dir.path());
    view.select(Row::Header(Group::Untracked));
    assert!(view.on_key(ch(' ')));
    settle(&mut view);
    assert_eq!(view.error, None);
    let status = view.status.as_ref().expect("a status");
    assert_eq!((status.staged.len(), status.untracked.len()), (count, 0));
}

#[test]
fn a_repository_inside_this_one_is_not_offered_for_deletion() {
    let dir = repo();
    let inner = dir.path().join("inner");
    std::fs::create_dir(&inner).expect("dir");
    git(&inner, &["init", "-q"]);
    let mut view = view_of(dir.path());
    assert_eq!(view.paths(Group::Untracked), ["inner/"]);
    for row in [file(Group::Untracked, 0), Row::Header(Group::Untracked)] {
        view.error = None;
        view.select(row);
        assert!(view.on_key(ch('x')));
        assert!(view.confirm.is_none(), "git would delete nothing and say nothing");
        let error = view.error.as_deref().expect("the reason");
        assert!(error.contains("inner/ is a git repository of its own"), "{error}");
    }
    // Beside a file, the question counts what is deleted.
    write(dir.path(), "z.txt", "z\n");
    view.refresh();
    settle(&mut view);
    view.select(Row::Header(Group::Untracked));
    assert!(view.on_key(ch('x')));
    assert_eq!(
        view.confirm.as_ref().expect("asks").question,
        "delete all 1 untracked files"
    );
}

#[test]
fn a_push_box_opened_while_a_file_is_staged_stays_open() {
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "a\nB\n");
    let mut view = view_of(dir.path());
    view.select(file(Group::Changed, 0));
    assert!(view.on_key(ch(' ')));
    assert!(view.on_key(ch('P')), "the box opens while git add runs");
    settle(&mut view);
    assert!(view.boxed.is_some(), "the stage that landed is not the box's push");
}

proptest! {
    /// Every path reaches git once and in order, and no call but one of a single path is over the limit.
    #[test]
    fn batches_carry_every_path_once(sizes in prop::collection::vec(1usize..60_000, 0..40)) {
        let paths: Vec<String> = sizes.iter().map(|&size| "p".repeat(size)).collect();
        let mut seen = Vec::new();
        act::in_batches(&paths, |batch| {
            let bytes: usize = batch.iter().map(|path| path.len() + 1).sum();
            assert!(batch.len() == 1 || bytes <= act::BATCH_BYTES, "{bytes}");
            seen.extend(batch.iter().map(String::len));
            Ok(status::Output::default())
        })
        .expect("no call fails");
        prop_assert_eq!(seen, sizes);
    }
}
