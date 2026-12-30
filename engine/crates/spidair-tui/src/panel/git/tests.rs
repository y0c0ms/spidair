//! Unit tests of the Git tab: the porcelain parse, the branches parse, the button's state machine, the writes against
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

// A fixture's git call: the local user and the commit signature are set so commits work everywhere, and git's own
// environment is dropped (a hook that sets GIT_DIR must not point a test at the live repository).
pub(super) fn git(dir: &Path, args: &[&str]) {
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

/// A repository with one commit holding `a.txt` (`a`, `b`) and nothing else.
pub(super) fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    write(dir.path(), "a.txt", "a\nb\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    dir
}

/// A repository whose `main` tracks `origin/main`: the clone's remote is the other fixture on disk, so a push stays
/// local. Both directories are returned, since dropping the remote's would break the push.
fn cloned_repo() -> (tempfile::TempDir, tempfile::TempDir) {
    let origin = repo();
    // The remote is not bare, so it must allow a push into the branch it has checked out.
    git(origin.path(), &["config", "receive.denyCurrentBranch", "ignore"]);
    let dir = tempfile::tempdir().expect("tempdir");
    let from = origin.path().to_string_lossy().into_owned();
    git(dir.path(), &["clone", "-q", &from, "."]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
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
            entry('R', "new.txt", None, None),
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
fn the_button_is_a_state_machine_of_five_states() {
    let mut view = sample_view();
    // Nothing staged, changes present: Stage all.
    assert_eq!(view.verb(), Verb::StageAll);
    assert_eq!(view.button_text(), ("Stage all".to_owned(), false));
    assert_eq!(view.subline(), "5 files · nothing staged");
    // Staged: Commit.
    view.status.as_mut().expect("status").staged = vec![entry('M', "a.txt", Some(2), Some(0))];
    assert_eq!(view.verb(), Verb::Commit);
    assert_eq!(view.button_text(), ("Commit".to_owned(), false));
    assert_eq!(
        view.subline(),
        "1 staged · 6 files",
        "five changed files plus the staged one"
    );
    // Staged and ahead: still Commit.
    view.status.as_mut().expect("status").ahead = 3;
    assert_eq!(view.verb(), Verb::Commit);
    // A commit that just landed: Push ↑N, even with files left over.
    view.status.as_mut().expect("status").staged.clear();
    view.commit = Some(status::Commit {
        hash: "a1b2c3d".to_owned(),
        subject: "the commit".to_owned(),
    });
    assert_eq!(view.verb(), Verb::Push(3));
    assert_eq!(view.button_text(), ("Push ↑3".to_owned(), false));
    assert_eq!(view.subline(), "main → origin/main");
}

#[test]
fn the_button_offers_no_push_without_a_fresh_commit_and_none_when_clean() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").ahead = 3;
    // Changes left over and no fresh commit: stage them.
    assert_eq!(view.verb(), Verb::StageAll);
    // A clean tree that is ahead pushes.
    let status = view.status.as_mut().expect("status");
    status.changed.clear();
    status.untracked.clear();
    assert_eq!(view.verb(), Verb::Push(3));
    // Clean and level: the dim spacer.
    view.status.as_mut().expect("status").ahead = 0;
    assert_eq!(view.verb(), Verb::Blocked);
    assert_eq!(view.button_text(), ("Stage all".to_owned(), true));
    assert_eq!(view.subline(), "");
    // A write in flight says so.
    view.running = Some(act::Act::StageAll);
    assert_eq!(view.verb(), Verb::Working);
    assert_eq!(view.button_text(), ("working…".to_owned(), false));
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
    write(dir.path(), "a.txt", "a\nB\n");
    write(dir.path(), "new.txt", "n\n");
    let mut view = view_of(dir.path());
    // Nothing is staged, so the CHANGES header is the second row.
    assert_eq!(view.rows()[1], Row::Header(Group::Changed));
    view.select(Row::Header(Group::Changed));
    assert!(view.act_on_cursor());
    settle(&mut view);
    assert_eq!(
        entries(&view, Group::Staged),
        vec![('M', "a.txt".to_owned())],
        "the whole CHANGES group"
    );
    assert_eq!(entries(&view, Group::Changed).len(), 0);
    assert_eq!(
        entries(&view, Group::Untracked),
        vec![('U', "new.txt".to_owned())],
        "an untracked file has its own group"
    );
    assert_eq!(view.verb(), Verb::Commit);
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
    assert!(view.on_key(ch('c')), "c opens the commit box");
    assert!(view.modal());
    let Some(boxed) = &mut view.boxed else {
        panic!("the commit box is open");
    };
    assert_eq!(boxed.verb(), crate::overlay::git_commit::Verb::Commit);
    assert!(boxed.on_paste("stage the change"), "a paste goes into the message");
    assert!(view.on_key(key(KeyCode::Enter)), "enter commits");
    settle(&mut view);
    (origin, dir, view)
}

#[test]
fn commit_closes_the_box_and_offers_a_push() {
    let (_origin, _dir, view) = committed();
    assert!(view.boxed.is_none(), "a successful commit closes the box");
    let commit = view.commit.clone().expect("the last commit is shown");
    assert_eq!(commit.subject, "stage the change");
    assert_eq!(commit.hash.len(), 7, "{commit:?}");
    let status = view.status.as_ref().expect("a status");
    assert_eq!(status.staged.len(), 0);
    assert_eq!(status.ahead, 1, "one commit ahead of origin/main");
    assert_eq!(view.verb(), Verb::Push(1), "the button now offers the push");
    assert_eq!(view.subline(), "main → origin/main");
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
    assert_eq!(view.verb(), Verb::Blocked, "a clean tree is the dim spacer");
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
    assert!(!view.on_key(key(KeyCode::Enter)));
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
    assert!(view.on_key(key(KeyCode::Esc)), "esc goes back to the rows");
    assert!(!view.branches_focus);
    assert!(!view.on_key(key(KeyCode::Esc)), "and the panel unfocuses next");
}

#[test]
fn the_origin_group_expands_on_l_and_its_branches_follow() {
    let mut view = sample_view();
    view.on_key(ch('b'));
    assert!(view.on_key(ch('j')), "to the origin group");
    assert_eq!(view.current(), Some(Row::Origin { remote: 0 }));
    assert!(view.on_key(ch('l')));
    assert!(view.remote_open);
    let rows = view.rows();
    let at = rows.iter().position(|row| *row == Row::Origin { remote: 0 });
    assert!(matches!(rows.get(at.unwrap_or(0) + 1), Some(Row::Remote { .. })));
    assert!(view.on_key(key(KeyCode::Enter)), "enter collapses it again");
    assert!(!view.remote_open);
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
    // The button row sits above the list: a click on it runs the verb (Commit opens the box).
    let button = view.button;
    assert!(view.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: button.x + 1,
            row: button.y,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, 52, 16),
        Wheel::default()
    ));
    assert!(view.modal(), "Commit opens the commit box");
    // While the box is up, a click is swallowed instead of acting on the rows it covers.
    let staged = entries(&view, Group::Staged);
    assert!(view.on_mouse(click(header), Rect::new(0, 0, 52, 16), Wheel::default()));
    settle(&mut view);
    assert!(view.modal(), "the box is still open");
    assert_eq!(entries(&view, Group::Staged), staged, "and nothing moved");
    assert!(view.on_key(key(KeyCode::Esc)));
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
    assert!(view.take_request().is_none());
}

#[test]
fn x_on_a_staged_file_asks_nothing() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Staged,
        index: 0,
    });
    assert!(!view.on_key(ch('x')));
    assert!(view.confirm.is_none());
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
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('g')), "g is consumed until the graph lands");
    assert!(view.take_request().is_none());
    assert!(view.running.is_none(), "no switch started");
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
    let mut boxed = GitBox::commit("1 file staged");
    let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
    assert!(matches!(boxed.on_key(alt('a')), BoxKey::Used));
    assert!(matches!(boxed.on_key(alt('s')), BoxKey::Used));
    assert_eq!(boxed.options(), (true, true));
    let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    assert!(matches!(boxed.on_key(ctrl_enter), BoxKey::SubmitAndPush));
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
/// it fits, and its button's click target stays inside the body. A body shorter than the block (the takeover or the rail
/// on a tiny terminal) used to draw the block past the body and panic.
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
                view.button.height == 0 || view.button.bottom() <= h,
                "the button's click target is inside the {w}x{h} body: {:?}",
                view.button
            );
        }
    }
}
