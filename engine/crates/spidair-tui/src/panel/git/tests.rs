//! Unit tests of the Git tab: the porcelain parse, the branches parse, the commit box, the writes against
//! real `git init` fixtures, the failing write, the 2 s poll and the tab's own snapshots.

use crate::prompt_frame::icons::IconMode;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::branches::{self, Branch, Remote};
use super::status::{self, Entry, Status};
use super::*;
use crate::panel::side::{RenderCtx, SideView};
use crate::panel::wheel::Wheel;
use crate::theme::Theme;
use ratatui::layout::Position;

// A fixture's git call: the local user and the commit signature are set so commits work everywhere, git's own
// environment is dropped (a hook that sets GIT_DIR must not point a test at the live repository), and the machine's
// line-end setting is not used: a global `core.autocrlf=true` (the Windows runners) would check a clone out CRLF and
// then show it modified once the repository pins LF. A fixture that tests the CRLF notice sets it on the repository.
pub(super) fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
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

/// A repository with one commit holding `a.txt` (`a`, `b`) and nothing else.
pub(super) fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    write(dir.path(), "a.txt", "a\nb\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

/// A repository whose `main` tracks `origin/main`: the clone's remote is the other fixture on disk, so a push stays
/// local. Both directories are returned, since dropping the remote's would break the push.
pub(super) fn cloned_repo() -> (tempfile::TempDir, tempfile::TempDir) {
    let origin = repo();
    // The remote is not bare, so it must allow a push into the branch it has checked out.
    git(origin.path(), &["config", "receive.denyCurrentBranch", "ignore"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let from = origin.path().to_string_lossy().into_owned();
    git(dir.path(), &["clone", "-q", &from, "."]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    (origin, dir)
}

pub(super) fn write(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent");
    }
    std::fs::write(path, body).expect("write");
}

/// A view on `dir`, read and idle.
pub(super) fn view_of(dir: &Path) -> GitView {
    let mut view = GitView::new();
    view.set_sources(session_only(dir.to_path_buf()));
    view.refresh();
    settle(&mut view);
    view
}

/// Ticks `view` until no read and no write is in flight: the tab's own async work, run to completion.
pub(super) fn settle(view: &mut GitView) {
    let deadline = Instant::now() + Duration::from_mins(1);
    loop {
        view.tick(Instant::now(), true);
        if !view.in_flight() {
            return;
        }
        assert!(Instant::now() < deadline, "the git calls did not finish");
        thread::sleep(Duration::from_millis(2));
    }
}

fn entries(view: &GitView, group: Group) -> Vec<(char, String)> {
    view.entries(group)
        .iter()
        .map(|entry| (entry.letter, entry.path.clone()))
        .collect()
}

fn entry(letter: char, path: &str, added: Option<u32>, removed: Option<u32>) -> Entry {
    Entry {
        letter,
        path: path.to_owned(),
        from: None,
        added,
        removed,
    }
}

fn branch(name: &str, current: bool, ahead: u32) -> Branch {
    Branch {
        name: name.to_owned(),
        current,
        ahead,
        behind: 0,
        push_remote: None,
        upstream_remote: None,
        pushes: false,
    }
}

/// A status of `main`, two ahead of `origin/main`, with three changed files.
fn sample_status() -> Status {
    Status {
        repo: PathBuf::from("/repo"),
        branch: "main".to_owned(),
        upstream: Some("origin/main".to_owned()),
        ahead: 2,
        behind: 0,
        staged: Vec::new(),
        changed: vec![
            entry('M', "crates/spidair-tui/src/app/draw.rs", Some(18), Some(4)),
            entry('M', "crates/spidair-tui/src/panel/side/files.rs", Some(12), Some(3)),
            entry('M', "crates/spidair-tui/src/panel/side/header.rs", Some(2), Some(1)),
        ],
        untracked: vec![
            entry('U', "notes.md", None, None),
            entry('U', "crates/spidair-tui/src/panel/git/mod.rs", None, None),
        ],
    }
}

/// The branches of the mock: `main` current, `origin` with three branches, collapsed.
fn sample_branches() -> branches::Branches {
    branches::Branches {
        local: vec![
            branch("main", true, 2),
            branch("feat/edit-view", false, 2),
            branch("fix/keys", false, 0),
        ],
        remotes: vec![Remote {
            name: "origin".to_owned(),
            branches: vec![
                "origin/feat/edit-view".to_owned(),
                "origin/fix/keys".to_owned(),
                "origin/main".to_owned(),
            ],
        }],
    }
}

/// A view on the mock's data, nothing running.
/// The sources of a view whose session folder is `session` and which has no open file or Files folder.
pub(super) fn session_only(session: PathBuf) -> repos::Sources {
    repos::Sources {
        file_dir: None,
        files_dir: None,
        session,
    }
}

pub(super) fn sample_view() -> GitView {
    let mut view = GitView::new();
    view.sources = Some(repos::Sources {
        file_dir: None,
        files_dir: None,
        session: PathBuf::from("/repo"),
    });
    view.status = Some(sample_status());
    view.branches = Some(sample_branches());
    view
}

pub(super) fn render_at(view: &mut GitView, width: u16, height: u16) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(Rect::new(0, 0, width, height), &mut buf, &cx);
    buf
}

fn row(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .filter_map(|x| buf.cell(Position::new(x, y)).map(|cell| cell.symbol().to_owned()))
        .collect::<String>()
        .trim_end()
        .to_owned()
}

pub(super) fn screen(buf: &Buffer) -> String {
    (0..buf.area.height).map(|y| row(buf, y)).collect::<Vec<_>>().join("\n")
}

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(super) fn ch(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
}

#[test]
fn porcelain_splits_the_two_letters_and_keeps_a_both_staged_and_modified_file_in_both() {
    let out = "A  added.txt\0MM both.txt\0 M changed.txt\0 D gone.txt\0R  new.txt\0old.txt\0?? untracked.txt\0UU conflict.txt\0";
    let groups = status::parse_porcelain(out);
    assert_eq!(
        groups.staged,
        vec![
            entry('A', "added.txt", None, None),
            entry('M', "both.txt", None, None),
            Entry {
                from: Some("old.txt".to_owned()),
                ..entry('R', "new.txt", None, None)
            },
        ],
        "the index letter of each record"
    );
    assert_eq!(
        groups.changed,
        vec![
            entry('M', "both.txt", None, None),
            entry('M', "changed.txt", None, None),
            entry('D', "gone.txt", None, None),
            entry('U', "conflict.txt", None, None),
        ],
        "the worktree letter; an unmerged pair is one conflict row"
    );
    assert_eq!(
        groups.untracked,
        vec![entry('U', "untracked.txt", None, None)],
        "an untracked file sits only under UNTRACKED"
    );
}

#[test]
fn numstat_gives_each_side_its_own_counts() {
    let counts = status::parse_numstat("4\t2\tboth.txt\0-\t-\timage.png\0");
    assert_eq!(counts.get("both.txt"), Some(&(Some(4), Some(2))));
    assert_eq!(
        counts.get("image.png"),
        Some(&(None, None)),
        "a binary file has no counts"
    );
}

#[test]
fn a_repository_reads_its_branch_and_its_groups() {
    let dir = repo();
    write(dir.path(), "a.txt", "a\nB\nc\n");
    write(dir.path(), "new.txt", "n\n");
    git(dir.path(), &["add", "new.txt"]);
    let view = view_of(dir.path());
    let read = view.status.clone().expect("a status");
    assert_eq!(read.branch, "main");
    assert_eq!(
        entries(&view, Group::Staged),
        vec![('A', "new.txt".to_owned())],
        "{:?}",
        read.staged
    );
    assert_eq!(entries(&view, Group::Changed), vec![('M', "a.txt".to_owned())]);
    assert_eq!(read.changed[0].added, Some(2), "-b, +B and +c");
    assert_eq!(read.changed[0].removed, Some(1));
    assert_eq!(view.count(), 2);
    assert_eq!(view.meta(), "main ↑0 ↓0 · 2 changed");
    let branches = view.branches.expect("branches");
    assert_eq!(branches.local.len(), 1);
    assert!(branches.local[0].current);
}

#[test]
fn branches_parse_ahead_behind_and_the_collapsed_origin_group() {
    let local = "main\t*\tahead 2, behind 1\nfeat/edit-view\t \t\nfix/keys\t \tgone\n";
    let parsed = branches::parse_branches(local);
    assert_eq!(
        parsed,
        vec![
            Branch {
                name: "main".to_owned(),
                current: true,
                ahead: 2,
                behind: 1,
                push_remote: None,
                upstream_remote: None,
                pushes: false,
            },
            branch("feat/edit-view", false, 0),
            branch("fix/keys", false, 0),
        ]
    );
    let remotes = branches::parse_remotes("origin\norigin/HEAD\norigin/main\norigin/feat/edit-view\nupstream/main\n");
    assert_eq!(remotes.len(), 2, "{remotes:?}");
    assert_eq!(remotes[0].name, "origin");
    assert_eq!(remotes[0].branches, ["origin/feat/edit-view", "origin/main"]);
    assert_eq!(remotes[1].name, "upstream");
}

#[test]
fn branches_parse_the_track_field() {
    assert_eq!(branches::parse_track("ahead 3"), (3, 0));
    assert_eq!(branches::parse_track("behind 4"), (0, 4));
    assert_eq!(branches::parse_track("ahead 1, behind 2"), (1, 2));
    assert_eq!(branches::parse_track("gone"), (0, 0));
    assert_eq!(branches::parse_track(""), (0, 0));
}

#[test]
fn space_stages_the_row_and_unstages_it_again() {
    let dir = repo();
    write(dir.path(), "a.txt", "a\nB\n");
    let mut view = view_of(dir.path());
    assert_eq!(view.rows()[0], Row::Header(Group::Staged));
    // The cursor starts on STAGED; the CHANGES header and then its one row follow.
    assert!(view.move_cursor(true));
    assert_eq!(view.current(), Some(Row::Header(Group::Changed)));
    assert!(view.move_cursor(true));
    assert!(matches!(
        view.current(),
        Some(Row::File {
            group: Group::Changed,
            ..
        })
    ));
    assert!(view.act_on_cursor());
    settle(&mut view);
    assert_eq!(entries(&view, Group::Staged), vec![('M', "a.txt".to_owned())]);
    assert_eq!(entries(&view, Group::Changed).len(), 0);
    assert!(view.running.is_none());
    // Space again on the staged row takes it back out.
    view.select(Row::File {
        group: Group::Staged,
        index: 0,
    });
    assert!(view.on_key(key(KeyCode::Char(' '))));
    settle(&mut view);
    assert_eq!(entries(&view, Group::Staged).len(), 0);
    assert_eq!(entries(&view, Group::Changed), vec![('M', "a.txt".to_owned())]);
}

#[test]
fn space_on_a_group_header_takes_the_whole_group() {
    let dir = repo();
    write(dir.path(), "b.txt", "b\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "a second file"]);
    write(dir.path(), "a.txt", "a\nB\n");
    write(dir.path(), "b.txt", "B\n");
    write(dir.path(), "new.txt", "n\n");
    let mut view = view_of(dir.path());
    // Nothing is staged, so the CHANGES header is the second row.
    assert_eq!(view.rows()[1], Row::Header(Group::Changed));
    view.select(Row::Header(Group::Changed));
    assert!(view.act_on_cursor());
    settle(&mut view);
    assert_eq!(
        entries(&view, Group::Staged),
        vec![('M', "a.txt".to_owned()), ('M', "b.txt".to_owned())],
        "the whole CHANGES group"
    );
    assert_eq!(entries(&view, Group::Changed).len(), 0);
    assert_eq!(
        entries(&view, Group::Untracked),
        vec![('U', "new.txt".to_owned())],
        "an untracked file has its own group"
    );
}

/// A view on the clone with `a.txt` staged and committed through the box: the tab right after a commit. The two
/// fixture directories come back with it, since dropping them deletes the repository the view reads.
fn committed() -> (tempfile::TempDir, tempfile::TempDir, GitView) {
    let (origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "a\nB\n");
    let mut view = view_of(dir.path());
    view.select(Row::Header(Group::Changed));
    assert!(view.act_on_cursor());
    settle(&mut view);
    assert!(view.on_key(ch('c')), "c focuses the commit message box");
    assert!(view.message_focus);
    assert!(
        view.message.on_paste("stage the change"),
        "a paste goes into the message"
    );
    assert!(view.on_key(key(KeyCode::Enter)), "enter commits");
    settle(&mut view);
    (origin, dir, view)
}

#[test]
fn commit_empties_the_message_box_and_shows_the_commit() {
    let (_origin, _dir, view) = committed();
    assert_eq!(
        view.message.message(),
        "",
        "a successful commit empties the message box"
    );
    assert!(!view.message_focus, "and leaves it");
    let commit = view.commit.clone().expect("the last commit is shown");
    assert_eq!(commit.subject, "stage the change");
    assert_eq!(commit.hash.len(), 7, "{commit:?}");
    let status = view.status.as_ref().expect("a status");
    assert_eq!(status.staged.len(), 0);
    assert_eq!(status.ahead, 1, "one commit ahead of origin/main");
    assert_eq!(view.error, None);
}

#[test]
fn a_push_clears_the_ahead_and_the_tab_goes_quiet() {
    let (_origin, _dir, mut view) = committed();
    // The push box previews the commit and pushes it: the tab goes quiet afterwards.
    assert!(view.on_key(ch('P')));
    assert!(view.modal());
    assert!(view.on_key(key(KeyCode::Enter)));
    settle(&mut view);
    assert_eq!(view.error, None, "a successful push records no red row");
    assert!(view.boxed.is_none(), "and closes the box");
    let status = view.status.as_ref().expect("a status");
    assert_eq!((status.ahead, status.behind), (0, 0), "pushed");
}

#[test]
fn a_failing_write_keeps_the_state_and_the_box_open() {
    let dir = repo();
    write(dir.path(), "a.txt", "a\nB\n");
    let mut view = view_of(dir.path());
    view.select(Row::Header(Group::Changed));
    assert!(view.act_on_cursor());
    settle(&mut view);
    let staged = entries(&view, Group::Staged);
    assert_eq!(staged, vec![('M', "a.txt".to_owned())]);
    // A remote that is not a repository: the push fails on the spot.
    git(
        dir.path(),
        &["remote", "add", "origin", "/nonexistent/spidair-git-test"],
    );
    view.refresh();
    settle(&mut view);
    assert!(view.on_key(ch('P')));
    assert!(view.on_key(key(KeyCode::Enter)), "enter pushes");
    settle(&mut view);
    let error = view.error.clone().expect("the red row");
    assert!(error.contains("git push"), "{error:?}");
    let Some(boxed) = &view.boxed else {
        panic!("a failed push keeps the box open");
    };
    assert!(!boxed.is_working());
    let shown = screen(&draw_box(&mut view, 100, 30));
    assert!(shown.contains("git push"), "the box keeps the message: {shown}");
    assert!(shown.contains("enter publish · esc cancel"), "and its keys: {shown}");
    assert_eq!(entries(&view, Group::Staged), staged, "the state is unchanged");
    // esc closes the box; the red row stays until the next action.
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.boxed.is_none());
    assert!(view.error.is_some());
}

#[test]
fn the_poll_runs_only_while_the_tab_is_shown() {
    let dir = repo();
    let mut view = GitView::new();
    view.set_sources(session_only(dir.path().to_path_buf()));
    let now = Instant::now();
    assert_eq!(view.next_deadline(now, false), None, "nothing while the tab is hidden");
    assert!(!view.tick(now, false), "and no read either");
    assert!(!view.in_flight());
    assert!(view.status.is_none());
    let deadline = view.next_deadline(now, true).expect("the 2 s poll while shown");
    assert_eq!(deadline, now + POLL);
    assert!(view.tick(now, true), "the poll starts a read when the tab is shown");
    assert!(view.in_flight());
    settle(&mut view);
    let after = Instant::now();
    let next = view.next_deadline(after, true).expect("the next poll");
    assert!(
        next <= after + POLL && next > after,
        "the poll deadline is 2 s after the read landed: {next:?}"
    );
    assert_eq!(view.next_deadline(after, false), None);
}

#[test]
fn a_view_without_a_folder_reads_and_asks_for_nothing() {
    let mut view = GitView::new();
    let now = Instant::now();
    assert_eq!(view.next_deadline(now, true), None);
    view.refresh();
    assert!(!view.tick(now, true));
    assert_eq!(view.count(), 0);
    assert_eq!(view.meta(), "");
    assert!(view.on_key(key(KeyCode::Enter)), "the tab's key, not the prompt's");
    assert!(view.running.is_none() && view.confirm.is_none(), "with nothing to do");
}

#[test]
fn enter_on_a_file_row_asks_the_app_for_the_whole_file() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    assert!(view.on_key(key(KeyCode::Enter)));
    let request = view.take_request().expect("a request");
    match request {
        ViewRequest::OpenMarked { path } => {
            assert_eq!(path, PathBuf::from("/repo/crates/spidair-tui/src/app/draw.rs"));
        }
        other => panic!("unexpected request: {other:?}"),
    }
    assert!(view.take_request().is_none(), "taken once");
}

#[test]
fn o_opens_the_file_row_as_enter_does() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    assert!(view.on_key(ch('o')));
    assert!(matches!(view.take_request(), Some(ViewRequest::OpenMarked { .. })));
}

#[test]
fn a_double_click_on_an_untracked_file_opens_it_and_a_single_click_only_selects() {
    let mut view = sample_view();
    let row = view
        .rows()
        .into_iter()
        .find(|row| {
            matches!(
                row,
                Row::File {
                    group: Group::Untracked,
                    ..
                }
            )
        })
        .expect("the sample has an untracked file");
    view.hits = vec![(4, row)];
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.on_mouse(click, Rect::default(), Wheel::default()));
    assert!(view.take_request().is_none(), "one click selects only");
    assert!(view.on_mouse(click, Rect::default(), Wheel::default()));
    match view.take_request() {
        Some(ViewRequest::OpenMarked { path }) => {
            assert_eq!(path, PathBuf::from("/repo/notes.md"));
        }
        other => panic!("a double click must open the file: {other:?}"),
    }
}

#[test]
fn the_branch_tree_focuses_moves_and_switches() {
    let mut view = sample_view();
    assert!(view.on_key(ch('b')), "b focuses the branch tree");
    assert!(view.branches_focus);
    assert_eq!(view.current(), Some(Row::Branch(0)), "on the current branch");
    assert!(view.on_key(ch('j')));
    assert_eq!(
        view.current(),
        Some(Row::Origin { remote: 0 }),
        "the remote group follows main"
    );
    assert!(view.on_key(ch('j')));
    assert_eq!(view.current(), Some(Row::Branch(1)));
    assert!(view.on_key(ch('S')), "S switches to the branch under the cursor");
    assert_asks_before_the_switch(&view);
    assert!(view.on_key(ch('n')), "n drops the switch");
    assert!(view.confirm.is_none());
    assert!(view.on_key(key(KeyCode::Esc)), "esc goes back to the rows");
    assert!(!view.branches_focus);
    assert!(!view.on_key(key(KeyCode::Esc)), "and the panel unfocuses next");
}

/// A dirty tree asks before it switches, and "carry the changes" switches to the branch under the cursor.
fn assert_asks_before_the_switch(view: &GitView) {
    let confirm = view.confirm.as_ref().expect("a dirty tree asks before it switches");
    assert_eq!(confirm.question, "switch to feat/edit-view with uncommitted changes");
    assert!(
        matches!(&confirm.options[1].act, act::Act::Switch(name) if name == "feat/edit-view"),
        "carry the changes switches to that branch"
    );
}

#[test]
fn the_origin_group_expands_on_l_and_its_branches_follow() {
    let mut view = sample_view();
    view.on_key(ch('b'));
    assert!(view.on_key(ch('j')), "to the origin group");
    assert_eq!(view.current(), Some(Row::Origin { remote: 0 }));
    assert!(view.on_key(ch('l')));
    let rows = view.rows();
    let at = rows.iter().position(|row| *row == Row::Origin { remote: 0 });
    assert!(matches!(rows.get(at.unwrap_or(0) + 1), Some(Row::Remote { .. })));
    assert!(view.on_key(key(KeyCode::Enter)), "enter collapses it again");
    let rows = view.rows();
    let at = rows.iter().position(|row| *row == Row::Origin { remote: 0 });
    assert!(!matches!(rows.get(at.unwrap_or(0) + 1), Some(Row::Remote { .. })));
}

fn with_two_remotes() -> GitView {
    let mut view = sample_view();
    view.branches = Some(branches::Branches {
        local: vec![branch("main", true, 0)],
        remotes: vec![
            Remote {
                name: "origin".to_owned(),
                branches: vec!["origin/main".to_owned()],
            },
            Remote {
                name: "upstream".to_owned(),
                branches: vec!["upstream/main".to_owned()],
            },
        ],
    });
    view
}

#[test]
fn each_remote_group_expands_on_its_own() {
    let mut view = with_two_remotes();
    assert!(view.on_key(ch('b')), "b focuses the branch tree");
    assert!(view.on_key(ch('j')), "to origin's group");
    assert!(view.on_key(ch('l')), "expand origin");
    let rows = view.rows();
    assert!(rows.contains(&Row::Remote { remote: 0, index: 0 }), "{rows:?}");
    assert!(
        !rows.contains(&Row::Remote { remote: 1, index: 0 }),
        "upstream stays collapsed when origin expands: {rows:?}"
    );
    assert!(view.on_key(ch('j')));
    assert!(view.on_key(ch('j')));
    assert!(view.on_key(key(KeyCode::Enter)), "enter expands upstream");
    let rows = view.rows();
    assert!(rows.contains(&Row::Remote { remote: 0, index: 0 }), "{rows:?}");
    assert!(rows.contains(&Row::Remote { remote: 1, index: 0 }), "{rows:?}");
}

#[test]
fn each_remote_group_collapses_on_its_own() {
    let mut view = with_two_remotes();
    assert!(view.on_key(ch('b')), "b focuses the branch tree");
    assert!(view.on_key(ch('j')), "to origin's group");
    assert!(view.on_key(ch('l')), "expand origin");
    assert!(view.on_key(ch('j')));
    assert!(view.on_key(ch('j')));
    assert!(view.on_key(key(KeyCode::Enter)), "expand upstream");
    assert!(view.on_key(ch('k')));
    assert!(view.on_key(ch('k')));
    assert!(view.on_key(ch('l')), "collapse origin");
    let rows = view.rows();
    assert!(
        !rows.contains(&Row::Remote { remote: 0, index: 0 }),
        "origin collapsed: {rows:?}"
    );
    assert!(
        rows.contains(&Row::Remote { remote: 1, index: 0 }),
        "upstream stays expanded: {rows:?}"
    );
}

#[test]
fn a_click_selects_a_row_and_a_header_click_stages_its_group() {
    let dir = repo();
    write(dir.path(), "a.txt", "a\nB\n");
    let mut view = view_of(dir.path());
    let _ = render_at(&mut view, 52, 16);
    let header = view
        .hits
        .iter()
        .find(|(_, row)| *row == Row::Header(Group::Changed))
        .map(|(y, _)| *y)
        .expect("the CHANGES header is drawn");
    let click = |y: u16| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: y,
        modifiers: KeyModifiers::NONE,
    };
    // A click on the CHANGES header takes the whole group.
    assert!(view.on_mouse(click(header), Rect::new(0, 0, 52, 16), Wheel::default()));
    settle(&mut view);
    assert_eq!(entries(&view, Group::Staged), vec![('M', "a.txt".to_owned())]);
    // A click on the commit box gives it the keys, and esc gives them back.
    let area = view.message_area;
    assert!(area.height > 0, "the commit box is drawn at 52x16");
    assert!(view.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 1,
            row: area.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, 52, 16),
        Wheel::default()
    ));
    assert!(view.message_focus, "the click focuses the commit box");
    assert!(view.on_key(key(KeyCode::Esc)), "esc leaves the box");
    assert!(!view.message_focus);
}

#[test]
fn the_filter_keeps_the_rows_that_match() {
    let mut view = sample_view();
    assert!(view.on_key(ch('/')));
    for c in "notes".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert_eq!(view.filter, "notes");
    let rows = view.rows();
    assert!(
        rows.contains(&Row::File {
            group: Group::Untracked,
            index: 0
        }),
        "{rows:?}"
    );
    assert!(
        !rows.contains(&Row::File {
            group: Group::Changed,
            index: 0
        }),
        "the changes are filtered out"
    );
    assert!(view.on_key(key(KeyCode::Esc)), "esc clears the filter");
    assert_eq!(view.filter, "");
    assert!(!view.typing);
}

#[test]
fn snapshot_clean_52_columns() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").behind = 0;
    let rendered = screen(&render_at(&mut view, 52, 20));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_clean_52", rendered);
    });
}

#[test]
fn snapshot_staged_52_columns() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").staged = vec![
        entry('A', "crates/spidair-tui/src/panel/git/mod.rs", Some(86), Some(0)),
        entry('M', "crates/spidair-tui/src/panel/side/files.rs", Some(12), Some(3)),
    ];
    let rendered = screen(&render_at(&mut view, 52, 20));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_staged_52", rendered);
    });
}

#[test]
fn snapshot_ahead_36_columns() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").ahead = 3;
    view.commit = Some(status::Commit {
        hash: "a1b2c3d".to_owned(),
        subject: "fix Files tab path bar".to_owned(),
    });
    let rendered = screen(&render_at(&mut view, 36, 20));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_ahead_36", rendered);
    });
}

/// The operator's fixture, in a folder named `repo` (the tab's chip names it, so the snapshots stay the same on every
/// run): `a.txt` changed and staged through the tab, which prints git's CRLF notice on stderr and exits 0 (as git does
/// with `autocrlf`), `b.txt` changed and not staged, `notes.md` untracked, and three branches.
fn fixture() -> (tempfile::TempDir, GitView) {
    let root = tempfile::tempdir().expect("tempdir");
    let dir = root.path().join("repo");
    std::fs::create_dir(&dir).expect("repo dir");
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.name", "test"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "core.autocrlf", "true"]);
    write(&dir, "a.txt", "a\nb\n");
    write(&dir, "b.txt", "b\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "init"]);
    git(&dir, &["branch", "feat/edit-view"]);
    git(&dir, &["branch", "fix/keys"]);
    write(&dir, "a.txt", "a\nB\n");
    write(&dir, "b.txt", "b\nC\n");
    write(&dir, "notes.md", "notes\n");
    let mut view = view_of(&dir);
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    assert!(view.on_key(key(KeyCode::Char(' '))), "space stages a.txt");
    settle(&mut view);
    (root, view)
}

#[test]
fn a_successful_write_that_warns_on_stderr_is_a_warning_and_not_an_error() {
    let (dir, mut view) = fixture();
    assert_eq!(view.error, None, "exit 0 is success: no red row");
    let warning = view.warning.clone().expect("git's notice is kept");
    assert!(warning.contains("in the working copy of 'a.txt'"), "{warning:?}");
    assert_eq!(
        entries(&view, Group::Staged),
        vec![('M', "a.txt".to_owned())],
        "and the file is staged"
    );
    assert!(dir.path().join("repo/a.txt").exists());
    let rendered = screen(&render_at(&mut view, 60, 30));
    assert!(!rendered.contains("failed"), "no failure is shown:\n{rendered}");
    assert!(
        rendered.contains("in the working copy of"),
        "the notice is shown:\n{rendered}"
    );
}

#[test]
fn each_crlf_notice_is_its_own_row() {
    let mut view = sample_view();
    view.warning = Some(
        "warning: in the working copy of 'a.txt', LF will be replaced by CRLF the next time Git touches it\n\
         warning: in the working copy of 'b.txt', LF will be replaced by CRLF the next time Git touches it"
            .to_owned(),
    );
    let rendered = screen(&render_at(&mut view, 100, 30));
    let rows: Vec<&str> = rendered
        .lines()
        .filter(|line| line.contains("in the working copy of"))
        .collect();
    assert_eq!(rows.len(), 2, "one row per notice:\n{rendered}");
    assert!(rows[0].contains("'a.txt'") && rows[1].contains("'b.txt'"), "{rendered}");
}

#[test]
fn a_long_notice_wraps_to_two_rows_and_the_rest_past_the_foot_are_counted() {
    let mut view = sample_view();
    view.warning = Some(
        (1..=5)
            .map(|n| format!("warning: in the working copy of 'f{n}.txt', LF will be replaced by CRLF the next time Git touches it"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    // At 52 columns a notice takes its two rows whole, and the `… N more` row keeps one of the four: the first notice
    // shows, the rest are counted.
    let rendered = screen(&render_at(&mut view, 52, 30));
    assert!(rendered.contains("'f1.txt'"), "{rendered}");
    assert!(!rendered.contains("'f2.txt'"), "{rendered}");
    assert!(rendered.contains("… 4 more"), "{rendered}");
    assert!(rendered.contains("CRLF"), "the note's second row is shown:\n{rendered}");
}

#[test]
fn a_failing_write_is_an_error_even_when_it_warned_first() {
    let (_dir, mut view) = fixture();
    view.warning = Some("warning: an earlier notice".to_owned());
    view.select(Row::File {
        group: Group::Staged,
        index: 0,
    });
    // Unstage through a missing repository path: the verb fails with git's own message, and the notice is gone.
    view.status.as_mut().expect("status").repo = PathBuf::from("/nonexistent/spidair-git-test");
    assert!(view.on_key(key(KeyCode::Char(' '))));
    settle(&mut view);
    assert!(view.error.is_some(), "a non-zero exit is the red row");
    assert_eq!(view.warning, None, "and clears the earlier notice");
}

#[test]
fn snapshot_fixture_60_columns() {
    let (_dir, mut view) = fixture();
    let rendered = screen(&render_at(&mut view, 60, 30));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_fixture_60", rendered);
    });
}

#[test]
fn snapshot_fixture_100_columns() {
    let (_dir, mut view) = fixture();
    let rendered = screen(&render_at(&mut view, 100, 30));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_fixture_100", rendered);
    });
}

#[test]
fn snapshot_fixture_branches_60_columns() {
    let (_dir, mut view) = fixture();
    assert!(view.on_key(ch('b')), "b opens the branch overlay");
    let rendered = screen(&render_at(&mut view, 60, 30));
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_fixture_branches_60", rendered);
    });
}

/// Renders the open box over a whole screen and returns the screen's rows.
fn draw_box(view: &mut GitView, width: u16, height: u16) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    let area = Rect::new(0, 0, width, height);
    match view.overlay() {
        Some(boxed) => boxed.render(area, &mut buf, &cx),
        None => panic!("no box is open"),
    }
    buf
}

/// A folder git refuses because nothing above it is a repository. This machine's temp root can sit inside a checkout
/// (git walks up from the folder), so the candidate roots are tried in order and the first one with no `.git` on it or
/// above it wins: the platform's temp root, then the Unix scratch roots (`/var/tmp`, `/tmp`), which are absent on
/// Windows where the temp root is the one that exists.
fn non_repo() -> tempfile::TempDir {
    let roots = [std::env::temp_dir(), PathBuf::from("/var/tmp"), PathBuf::from("/tmp")];
    let root = roots
        .iter()
        .find(|root| root.is_dir() && !inside_a_repository(root))
        .unwrap_or_else(|| panic!("no temp root outside a repository among {roots:?}"));
    tempfile::tempdir_in(root).expect("tempdir")
}

/// Whether `dir` or one of its ancestors holds a `.git`, which is what makes git read it as a repository.
fn inside_a_repository(dir: &Path) -> bool {
    dir.ancestors().any(|dir| dir.join(".git").exists())
}

/// Outside a repository the tab says where it is and how to start one, not git's stderr: the raw line
/// (`fatal: not a git repository (or any of the parent directories): .git`) names neither the folder nor a way out.
#[test]
fn outside_a_repository_the_reason_is_the_operators_not_gits_stderr() {
    let dir = non_repo();
    let err = status::read(dir.path()).expect_err("not a repository");
    assert!(err.starts_with("not a git repository · git init in "), "{err}");
    assert!(err.ends_with(" to start one"), "{err}");
    assert!(
        err.contains(&dir.path().display().to_string()),
        "the folder is named: {err}"
    );
    assert!(!err.contains("fatal:"), "not git's stderr: {err}");
}

/// The tab explains the folder in its body (the full path, wrapped), instead of git's stderr.
#[test]
fn the_tab_names_the_folder_outside_a_repository_in_its_body() {
    let dir = non_repo();
    let mut v = GitView::new();
    v.set_sources(session_only(dir.path().to_path_buf()));
    v.refresh();
    // The read runs on its thread: render until it lands. The path wraps at the tab's width (a Windows temp path is
    // longer than a Linux one), so the words are compared with the line breaks taken out.
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let deadline = Instant::now() + Duration::from_secs(5);
    let text = loop {
        v.tick(Instant::now(), true);
        let buf = render_at(&mut v, 64, 12);
        let text = screen(&buf);
        if words(&text).contains("is not inside a git repository.") || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert!(words(&text).contains("is not inside a git repository."), "{text}");
    let unbroken = |text: &str| text.split_whitespace().collect::<String>();
    assert!(
        unbroken(&text).contains(&unbroken(&dir.path().display().to_string())),
        "the folder is named: {text}"
    );
    assert!(text.contains("I  git init here"), "{text}");
}

#[test]
fn x_on_a_changed_file_asks_in_a_box_and_n_keeps_the_file() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    assert!(view.on_key(ch('x')));
    let confirm = view.confirm.as_ref().expect("the confirm box is up");
    assert!(
        confirm.question.starts_with("discard the changes to "),
        "{}",
        confirm.question
    );
    assert!(view.modal(), "the box holds the keys");
    assert!(view.on_key(key(KeyCode::Char('n'))));
    assert!(view.confirm.is_none(), "n drops the discard");
    assert!(view.running.is_none(), "n starts no write, so the file is kept");
    assert!(view.take_request().is_none());
}

#[test]
fn x_on_a_staged_file_asks_nothing() {
    let mut view = sample_view();
    view.status
        .as_mut()
        .expect("a status")
        .staged
        .push(entry('M', "a.rs", Some(1), Some(0)));
    let staged = Row::File {
        group: Group::Staged,
        index: 0,
    };
    view.select(staged);
    assert_eq!(view.current(), Some(staged));
    assert!(view.on_key(ch('x')), "the tab's key, not the prompt's");
    assert!(view.confirm.is_none(), "a staged file is not asked about");
}

#[test]
fn home_and_end_move_to_the_first_and_last_row_the_cursor_may_stand_on() {
    let mut view = sample_view();
    assert!(view.on_key(key(KeyCode::End)));
    let rows = view.rows();
    assert_eq!(
        rows[view.cursor],
        *rows.iter().rev().find(|row| row.selectable()).expect("a row")
    );
    assert!(view.on_key(key(KeyCode::Home)));
    assert_eq!(
        rows[view.cursor],
        *rows.iter().find(|row| row.selectable()).expect("a row")
    );
}

#[test]
fn g_is_reserved_for_the_graph_and_no_longer_switches_branches() {
    let mut view = sample_view();
    // A clean tree, so a switch would start at once instead of asking.
    view.status.as_mut().expect("a status").changed.clear();
    assert!(view.on_key(ch('b')), "the branch tree has the cursor");
    view.select(Row::Branch(1));
    assert_eq!(
        view.current(),
        Some(Row::Branch(1)),
        "on a branch that is not the current one"
    );
    assert!(view.on_key(ch('g')), "g goes to the graph");
    assert!(view.graph_focus);
    assert!(view.take_request().is_none());
    assert!(view.running.is_none(), "no switch started");
    assert!(view.confirm.is_none(), "and none is asked about");
}

#[test]
fn a_commit_with_amend_and_signoff_runs_with_both_flags() {
    use crate::panel::git::act::Act;
    let act = Act::Commit {
        message: "fix".to_owned(),
        amend: true,
        signoff: true,
    };
    assert_eq!(act.args(), ["commit", "--amend", "--signoff", "-m", "fix"]);
    let keep = Act::Commit {
        message: String::new(),
        amend: true,
        signoff: false,
    };
    assert_eq!(
        keep.args(),
        ["commit", "--amend", "--no-edit"],
        "an amend keeps the message"
    );
}

/// Git reads a path after `--` as a pattern unless it is told not to: `[ab].txt` is `a.txt` and `b.txt` too. A discard,
/// a clean, a stage and an unstage of the one file must leave the others as they are.
#[test]
fn acting_on_a_file_named_like_a_pattern_leaves_the_files_it_matches_alone() {
    use crate::panel::git::act::{Act, run};
    let dir = repo();
    // Git for Windows writes CRLF into the files it restores unless it is told not to.
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).ok();
    write(dir.path(), "[ab].txt", "committed\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "a file named like a pattern"]);

    let odd = || vec!["[ab].txt".to_owned()];
    write(dir.path(), "a.txt", "work of an hour\n");
    write(dir.path(), "[ab].txt", "to discard\n");
    run(dir.path(), &Act::Stage(odd())).expect("stage");
    let staged = || {
        let out = status::git(
            dir.path(),
            &["diff", "--cached", "--name-only"],
            Duration::from_secs(20),
        );
        out.expect("diff")
    };
    assert_eq!(staged(), "[ab].txt\n", "only the named file is staged");
    run(dir.path(), &Act::StageAll).expect("stage all");
    run(dir.path(), &Act::Unstage(odd())).expect("unstage");
    assert_eq!(staged(), "a.txt\n", "only the named file is unstaged");
    run(dir.path(), &Act::UnstageAll).expect("unstage all");
    run(dir.path(), &Act::Discard(odd())).expect("discard");
    assert_eq!(read("[ab].txt").as_deref(), Some("committed\n"));
    assert_eq!(read("a.txt").as_deref(), Some("work of an hour\n"), "never discarded");

    write(dir.path(), "[cd].txt", "untracked\n");
    write(dir.path(), "c.txt", "untracked too\n");
    run(dir.path(), &Act::Clean(vec!["[cd].txt".to_owned()])).expect("clean");
    assert_eq!(read("[cd].txt"), None);
    assert_eq!(read("c.txt").as_deref(), Some("untracked too\n"), "never deleted");
}

#[test]
fn discard_and_clean_and_fetch_are_the_git_verbs_they_name() {
    use crate::panel::git::act::Act;
    assert_eq!(
        Act::Discard(vec!["a.rs".to_owned()]).args(),
        ["restore", "--worktree", "--", "a.rs"]
    );
    assert_eq!(
        Act::Clean(vec!["n.md".to_owned()]).args(),
        ["clean", "-f", "--", "n.md"]
    );
    assert_eq!(Act::Fetch.args(), ["fetch"]);
}

#[test]
fn the_commit_box_toggles_amend_and_signoff_and_ctrl_enter_commits_and_pushes() {
    use crate::overlay::git_commit::{BoxKey, GitBox};
    let mut boxed = GitBox::commit();
    let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    assert!(matches!(boxed.on_key(alt('a')), BoxKey::Used));
    assert!(matches!(boxed.on_key(alt('s')), BoxKey::Used));
    assert_eq!(boxed.options(), (true, true));
    let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(matches!(boxed.on_key(ctrl_enter), BoxKey::SubmitAndPush));

    // In the tab the same key commits, then pushes: nothing is left ahead of origin.
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "a\nB\n");
    git(dir.path(), &["add", "-A"]);
    let mut view = view_of(dir.path());
    assert!(view.on_key(ch('c')), "c focuses the commit message box");
    assert!(view.message.on_paste("commit and push"));
    assert!(view.on_key(ctrl_enter));
    settle(&mut view);
    assert_eq!(view.error, None);
    let commit = view.commit.as_ref().expect("the last commit is shown");
    assert_eq!(commit.subject, "commit and push");
    let status = view.status.as_ref().expect("a status");
    assert_eq!(status.ahead, 0, "the commit was pushed");
}

/// A poll that finds the repository as it is shown draws nothing: the read lands, changes nothing, and the tab is not
/// drawn again for it.
#[test]
fn a_poll_that_finds_the_same_repository_draws_nothing() {
    let dir = repo();
    let mut view = view_of(dir.path());
    let due = Instant::now() + POLL * 2;
    assert!(
        !view.tick(due, true),
        "the poll starts a read; a read that starts draws nothing once loaded"
    );
    assert!(view.in_flight(), "the poll did start a read");
    let deadline = Instant::now() + Duration::from_mins(1);
    let mut drawn = false;
    while view.in_flight() {
        assert!(Instant::now() < deadline, "the git calls did not finish");
        drawn |= view.tick(Instant::now(), true);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!drawn, "a poll that found the same repository must not draw");
}

/// Every size from 1x1 to 40x12, with the filter and a commit line shown: the block above the list is drawn only where
/// it fits, and the commit box's click target stays inside the body. A body shorter than the block (the takeover or the
/// rail on a tiny terminal) used to draw the block past the body and panic.
#[test]
fn the_tab_draws_its_block_at_every_small_size_inside_the_body() {
    for w in 1..=40u16 {
        for h in 1..=12u16 {
            let mut view = sample_view();
            view.commit = Some(status::Commit {
                hash: "a1b2c3d".to_owned(),
                subject: "the commit".to_owned(),
            });
            view.filter = "notes".to_owned();
            let _ = render_at(&mut view, w, h);
            assert!(
                view.message_area.height == 0 || view.message_area.bottom() <= h,
                "the commit box's click target is inside the {w}x{h} body: {:?}",
                view.message_area
            );
        }
    }
}

#[test]
fn the_help_lists_the_keys_of_the_focused_pane_only() {
    let mut view = sample_view();
    let changes = view.key_help();
    assert!(
        changes.iter().any(|k| k.key == "space" && k.action == "stage"),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|k| k.key == "S"),
        "the branch keys are not the changes: {changes:?}"
    );

    view.graph_focus = true;
    assert!(view.key_help().iter().any(|k| k.key == "F" && k.action == "filter"));
    view.graph_focus = false;

    view.branches_focus = true;
    assert!(view.key_help().iter().any(|k| k.key == "S" && k.action == "switch"));
    view.branches_focus = false;

    view.message_focus = true;
    let message = view.key_help();
    assert!(
        message
            .iter()
            .any(|k| k.key == "ctrl+enter" && k.action == "commit & push"),
        "{message:?}"
    );
    assert!(!message.iter().any(|k| k.key == "space"), "{message:?}");
}

/// Before the first read lands the branch line says so: a blank line reads as a broken tab.
#[test]
fn the_branch_line_says_reading_until_the_first_read_lands() {
    let dir = repo();
    let mut view = GitView::new();
    view.set_sources(session_only(dir.path().to_path_buf()));
    view.refresh();
    let text = screen(&render_at(&mut view, 60, 6));
    assert!(text.contains("reading…"), "the pending branch line:\n{text}");
    settle(&mut view);
    let text = screen(&render_at(&mut view, 60, 6));
    assert!(text.contains("· main"), "the branch line once read:\n{text}");
}

/// A read that failed (no status yet) names the failure in the branch line, not only in the foot.
#[test]
fn a_failed_read_says_git_failed_in_the_branch_line() {
    let mut view = GitView::new();
    view.error = Some("fatal: detected dubious ownership".to_owned());
    let text = screen(&render_at(&mut view, 80, 6));
    assert!(
        text.contains("git failed: fatal: detected dubious ownership"),
        "the failure in the branch line:\n{text}"
    );
}

/// A read thread that panics still answers: its panic is the read's error, so `reading` clears and the tab says why.
/// Before this, a panic left the flag set for good and the tab drew nothing.
#[test]
fn a_read_that_panics_answers_with_its_panic_as_the_error() {
    let answer = guarded_read(|| panic!("read blew up"));
    assert_eq!(answer.err().as_deref(), Some("the git read panicked: read blew up"));
}
