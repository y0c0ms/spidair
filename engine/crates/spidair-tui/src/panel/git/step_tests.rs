//! Tests of the next step (issue #116): for every state of the repository the words above the list, the one button, what
//! its key, `enter` and a click do, and what is said once it is done. The repositories are real, with a remote on disk.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::step::{Side, Step};
use super::tests::{ch, cloned_repo, git, key, render_at, repo, sample_view, screen, settle, view_of, write};
use super::*;
use crate::panel::side::SideView;
use crate::panel::wheel::Wheel;

/// The widths of the side column: a narrow terminal, a 100 column one, a wide one.
const WIDTHS: [u16; 4] = [27, 33, 38, 60];

fn commit(dir: &Path, name: &str) {
    write(dir, name, "x\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", name]);
}

fn read_again(view: &mut GitView) {
    view.refresh();
    settle(view);
}

/// The tab's screen at `width`.
fn shown(view: &mut GitView, width: u16) -> String {
    screen(&render_at(view, width, 30))
}

/// The screen with its line breaks taken out.
fn words(view: &mut GitView, width: u16) -> String {
    shown(view, width).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Left-clicks the first cell of `text` on the tab's screen at 38 columns.
fn click(view: &mut GitView, text: &str) {
    let shown = shown(view, 38);
    let (column, row) = shown
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let (before, _) = line.split_once(text)?;
            Some((before.chars().count(), y))
        })
        .unwrap_or_else(|| panic!("no {text:?} in:\n{shown}"));
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: u16::try_from(column).expect("a column"),
        row: u16::try_from(row).expect("a row"),
        modifiers: KeyModifiers::NONE,
    };
    view.on_mouse(event, Rect::new(0, 0, 38, 30), Wheel::default());
}

/// `text` and `button` are on the screen at every width, and no other button is. In the narrowest column the commit box
/// leaves the key out of its button.
fn says(view: &mut GitView, text: &str, button: Option<&str>) {
    for width in WIDTHS {
        let shown = shown(view, width);
        let words = shown.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words.contains(text), "{width}: no {text:?} in:\n{shown}");
        let buttons: Vec<&str> = shown
            .split("[ ")
            .skip(1)
            .filter_map(|rest| rest.split_once(" ]").map(|(label, _)| label))
            .filter(|label| *label != "Cancel" && !label.contains(']'))
            .collect();
        let button = match button {
            Some(label) if width == 27 && label.ends_with("  enter") => label.strip_suffix("  enter"),
            other => other,
        };
        assert_eq!(buttons, button.into_iter().collect::<Vec<_>>(), "{width}:\n{shown}");
    }
}

fn subject(repo: &Path, name: &str) -> String {
    let out = status::git(repo, &["log", "-1", "--format=%s", name], Duration::from_secs(20));
    out.expect("git log").trim().to_owned()
}

fn head(repo: &Path) -> String {
    subject(repo, "HEAD")
}

/// A clone that is two commits ahead of its remote.
fn ahead() -> (tempfile::TempDir, tempfile::TempDir) {
    let (origin, dir) = cloned_repo();
    commit(dir.path(), "add CSP header");
    commit(dir.path(), "add HSTS header");
    (origin, dir)
}

/// A clone whose remote has one commit more, fetched.
fn behind() -> (tempfile::TempDir, tempfile::TempDir) {
    let (origin, dir) = cloned_repo();
    commit(origin.path(), "theirs");
    git(dir.path(), &["fetch", "-q"]);
    (origin, dir)
}

#[test]
fn staged_files_are_ready_and_the_button_commits_them() {
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "changed\n");
    write(dir.path(), "b.txt", "new\n");
    git(dir.path(), &["add", "-A"]);
    write(dir.path(), "later.txt", "not staged\n");
    let mut view = view_of(dir.path());
    says(&mut view, "2 files ready", Some("Commit 2 files  c"));
    // Without a message the button goes to the message; with one it commits, and only what is staged.
    click(&mut view, "Commit 2 files");
    assert!(view.message_focus && view.running.is_none());
    says(&mut view, "2 files ready", Some("Commit 2 files  enter"));
    view.message.on_paste("two files");
    click(&mut view, "Commit 2 files");
    settle(&mut view);
    assert_eq!(head(dir.path()), "two files");
    assert!(words(&mut view, 60).contains("Committed"), "{}", shown(&mut view, 60));
    assert!(dir.path().join("later.txt").exists());
    says(&mut view, "1 file changed", Some("Commit 1 file  c"));
}

#[test]
fn with_nothing_staged_the_button_takes_all_files_after_a_question() {
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "changed\n");
    write(dir.path(), "b.txt", "new\n");
    write(dir.path(), "c.txt", "new\n");
    let mut view = view_of(dir.path());
    says(&mut view, "3 files changed", Some("Commit all 3  c"));
    view.on_key(ch('c'));
    view.message.on_paste("all of it");
    for no in [ch('n'), key(KeyCode::Esc)] {
        view.on_key(key(KeyCode::Enter));
        assert!(view.running.is_none(), "it asks first");
        assert!(words(&mut view, 33).contains("commit all 3 (2 new)?"));
        view.on_key(no);
        settle(&mut view);
        assert_eq!(head(dir.path()), "init");
        assert_eq!(view.message.message(), "all of it", "the message is kept");
    }
    // A file that appears while the question is up was not asked about.
    view.on_key(key(KeyCode::Enter));
    write(dir.path(), "unseen.txt", "from the agent\n");
    view.on_key(ch('y'));
    settle(&mut view);
    assert_eq!((view.error.as_deref(), head(dir.path()).as_str()), (None, "all of it"));
    let left: Vec<_> = view
        .entries(Group::Untracked)
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert_eq!(left, ["unseen.txt"]);
    assert_eq!(view.message.message(), "", "the message was used");
}

#[test]
fn a_push_after_commit_all_waits_for_the_yes_and_is_forgotten_with_a_no() {
    let (origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "changed\n");
    let ctrl_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    let mut view = view_of(dir.path());
    view.on_key(ch('c'));
    view.message.on_paste("one");
    view.on_key(ctrl_enter);
    view.on_key(ch('n'));
    view.on_key(key(KeyCode::Enter));
    view.on_key(ch('y'));
    settle(&mut view);
    assert_eq!(head(dir.path()), "one");
    assert_eq!(
        subject(origin.path(), "main"),
        "init",
        "enter was asked, not ctrl+enter"
    );
    write(dir.path(), "a.txt", "again\n");
    read_again(&mut view);
    view.on_key(ch('c'));
    view.message.on_paste("two");
    view.on_key(ctrl_enter);
    view.on_key(ch('y'));
    settle(&mut view);
    assert_eq!(subject(origin.path(), "main"), "two");
    let shown = words(&mut view, 60);
    assert!(
        shown.contains("Committed") && shown.contains("✓ Pushed 2 commits to origin/main"),
        "{shown}"
    );
}

#[test]
fn a_clean_branch_ahead_lists_its_commits_and_the_button_pushes_them() {
    let (origin, dir) = ahead();
    let mut view = view_of(dir.path());
    says(&mut view, "2 commits to push to origin", Some("Push 2 commits  P"));
    let screen = shown(&mut view, 38);
    assert!(screen.contains("TO PUSH (2)"), "{screen}");
    let newest = screen.find("add HSTS header").expect("the newest commit");
    assert!(
        newest < screen.find("add CSP header").expect("the older one"),
        "{screen}"
    );
    for gone in ["STAGED", "╭ Commit", "Cancel", "↑2"] {
        assert!(!screen.contains(gone), "{gone} says nothing here:\n{screen}");
    }
    // Neither the button nor its key pushes by itself: the box shows what goes, and its `enter` or its button sends it.
    for open in 0..3 {
        match open {
            0 => click(&mut view, "Push 2 commits"),
            1 => drop(view.on_key(ch('P'))),
            _ => {
                view.on_key(key(KeyCode::End));
                assert_eq!(view.current(), Some(Row::Step), "the cursor reaches the button");
                view.on_key(key(KeyCode::Enter));
            }
        }
        settle(&mut view);
        assert!(view.boxed.is_some(), "{open} opens the box");
        assert_eq!(subject(origin.path(), "main"), "init", "and pushes nothing");
        if open < 2 {
            view.on_key(key(KeyCode::Esc));
        }
    }
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(subject(origin.path(), "main"), "add HSTS header");
    says(&mut view, "up to date with origin", None);
    let shown = words(&mut view, 38);
    assert!(shown.contains("✓ Pushed 2 commits to origin/main"), "{shown}");
    assert!(
        !shown.contains("TO PUSH") && !shown.contains(".."),
        "not git's own words: {shown}"
    );
}

#[test]
fn enter_or_a_click_on_a_waiting_commit_opens_its_diff() {
    let (_origin, dir) = ahead();
    let mut view = view_of(dir.path());
    let opened = |view: &mut GitView| match view.take_request() {
        Some(ViewRequest::OpenCommit { hash, subject, .. }) => (hash.len(), subject),
        other => panic!("unexpected request: {other:?}"),
    };
    // The cursor starts on the newest commit, not on the heading.
    view.on_key(key(KeyCode::Enter));
    assert_eq!(opened(&mut view), (40, "add HSTS header".to_owned()));
    view.on_key(ch('j'));
    view.on_key(ch('o'));
    assert_eq!(opened(&mut view).1, "add CSP header");
    click(&mut view, "add HSTS");
    assert_eq!(opened(&mut view).1, "add HSTS header");
    assert!(view.on_key(ch(' ')), "space has nothing to stage there");
    assert!(view.running.is_none());
    // The cursor stays on its commit when a newer one arrives.
    commit(dir.path(), "third");
    read_again(&mut view);
    view.on_key(key(KeyCode::Enter));
    assert_eq!(opened(&mut view).1, "add HSTS header");
}

#[test]
fn a_branch_only_on_this_pc_is_published() {
    let (origin, dir) = cloned_repo();
    git(dir.path(), &["switch", "-q", "-c", "feat/x"]);
    let mut view = view_of(dir.path());
    says(&mut view, "branch is only on this PC", Some("Publish branch  P"));
    commit(dir.path(), "on feat");
    read_again(&mut view);
    says(&mut view, "branch is only on this PC", Some("Publish branch  P"));
    assert!(
        words(&mut view, 38).contains("TO PUSH (1)"),
        "the init commit is there already"
    );
    click(&mut view, "Publish branch");
    assert_eq!(
        view.boxed.as_ref().map(GitBox::is_working),
        Some(false),
        "it asks first"
    );
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(view.error, None);
    assert_eq!(subject(origin.path(), "feat/x"), "on feat");
    says(&mut view, "up to date with origin", None);
    assert!(words(&mut view, 38).contains("✓ Published feat/x to origin"));
    // From now on it is an ordinary push.
    commit(dir.path(), "more");
    read_again(&mut view);
    says(&mut view, "1 commit to push to origin", Some("Push 1 commit  P"));
}

#[test]
fn a_branch_made_from_the_remotes_main_is_published_under_its_own_name() {
    let (origin, dir) = cloned_repo();
    // `git switch -c feat origin/main` and `git worktree add -b` follow origin/main, and `git push` then refuses.
    git(dir.path(), &["config", "push.default", "simple"]);
    git(dir.path(), &["switch", "-q", "-c", "feat", "--track", "origin/main"]);
    let mut view = view_of(dir.path());
    says(&mut view, "up to date with origin/main", None);
    commit(dir.path(), "on feat");
    read_again(&mut view);
    says(&mut view, "branch is only on this PC", Some("Publish branch  P"));
    view.on_key(ch('P'));
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(view.error, None);
    assert_eq!(subject(origin.path(), "feat"), "on feat");
    assert_eq!(subject(origin.path(), "main"), "init", "main is not touched");
}

#[test]
fn a_branch_pushed_without_an_upstream_is_not_called_only_here() {
    let (_origin, dir) = cloned_repo();
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    git(dir.path(), &["push", "-q", "origin", "feat"]);
    let mut view = view_of(dir.path());
    says(&mut view, "branch does not follow", Some("Publish branch  P"));
    assert!(words(&mut view, 33).contains("branch does not follow origin/feat yet"));
}

#[test]
fn without_a_remote_the_tab_says_how_to_add_one() {
    let dir = repo();
    let mut view = view_of(dir.path());
    says(&mut view, "branch is only on this PC", None);
    assert!(words(&mut view, 38).contains("git remote add origin <url>"));
    view.on_key(ch('P'));
    assert!(view.boxed.is_none(), "there is nowhere to push");
    assert!(view.error.as_deref().is_some_and(|error| error.contains("no remote")));
}

#[test]
fn a_clean_branch_behind_lists_the_commits_and_the_button_pulls_them() {
    let (_origin, dir) = behind();
    let mut view = view_of(dir.path());
    says(&mut view, "1 commit to pull from origin", Some("Pull 1 commit  p"));
    let shown = words(&mut view, 38);
    assert!(shown.contains("TO PULL (1)") && shown.contains("theirs"), "{shown}");
    click(&mut view, "Pull 1 commit");
    settle(&mut view);
    assert_eq!(head(dir.path()), "init", "the box asks first");
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(head(dir.path()), "theirs");
    says(&mut view, "up to date with origin", None);
    assert!(words(&mut view, 38).contains("✓ Pulled 1 commit from origin/main"));
}

#[test]
fn with_commits_on_both_sides_there_is_no_button_and_the_way_out_is_said() {
    let (_origin, dir) = behind();
    commit(dir.path(), "ours");
    let mut view = view_of(dir.path());
    says(&mut view, "both sides have new commits", None);
    let shown = words(&mut view, 38);
    for part in [
        "fast-forward only",
        "git pull --rebase",
        "TO PUSH (1)",
        "ours",
        "TO PULL (1)",
        "theirs",
    ] {
        assert!(shown.contains(part), "no {part:?}: {shown}");
    }
}

#[test]
fn level_with_the_remote_there_is_nothing_to_press() {
    let (origin, dir) = cloned_repo();
    let mut view = view_of(dir.path());
    says(&mut view, "up to date with origin", None);
    let shown = words(&mut view, 38);
    for gone in ["STAGED", "Commit", "Cancel"] {
        assert!(!shown.contains(gone), "{shown}");
    }
    // `c` has nothing to commit and says so, instead of a commit that git refuses.
    view.on_key(ch('c'));
    assert!(!view.message_focus);
    assert!(words(&mut view, 38).contains("nothing to commit"));
    commit(origin.path(), "theirs");
    view.on_key(ch('f'));
    settle(&mut view);
    assert!(words(&mut view, 38).contains("✓ Fetched: 1 commit to pull"));
}

#[test]
fn amend_is_asked_for_with_its_key_on_a_clean_tree() {
    let (_origin, dir) = ahead();
    let mut view = view_of(dir.path());
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    view.on_key(alt_a);
    assert!(view.message_focus);
    assert!(
        words(&mut view, 38).contains("[ Amend last commit enter ]"),
        "{}",
        shown(&mut view, 38)
    );
    view.on_key(alt_a);
    view.on_key(key(KeyCode::Esc));
    assert!(!view.wants_box(), "off again, and the box is gone");
    view.on_key(alt_a);
    view.message.on_paste("a better subject");
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(head(dir.path()), "a better subject");
    says(&mut view, "2 commits to push to origin", Some("Push 2 commits  P"));
}

#[test]
fn commits_that_wait_beside_changes_are_listed_with_their_key() {
    let (_origin, dir) = ahead();
    write(dir.path(), "a.txt", "changed\n");
    let mut view = view_of(dir.path());
    says(&mut view, "1 file changed", Some("Commit 1 file  c"));
    let screen = shown(&mut view, 38);
    let heading = screen
        .lines()
        .find(|line| line.starts_with("TO PUSH (2)"))
        .expect("the heading");
    assert!(heading.ends_with("P push"), "{heading:?}");
    click(&mut view, "TO PUSH (2)");
    assert!(view.boxed.is_some(), "a click on it is its key");
}

#[test]
fn a_switch_says_where_it_arrived() {
    let (_origin, dir) = ahead();
    git(
        dir.path(),
        &["switch", "-q", "-c", "other", "--no-track", "origin/main"],
    );
    let mut view = view_of(dir.path());
    view.checkout("main".to_owned());
    settle(&mut view);
    let said = view.news.note.clone();
    assert_eq!(said.as_deref(), Some("On main · 2 commits to push to origin"));
    assert_eq!(view.warning, None, "not git's own words");
    write(dir.path(), "a.txt", "changed\n");
    read_again(&mut view);
    assert_eq!(view.news.note, None, "old news once something else changed");
    view.start(Some(act::Act::StashSwitch("other".to_owned())));
    settle(&mut view);
    let said = view.news.note.clone().expect("said");
    assert_eq!(
        said,
        "On other · your changes are in the stash · branch is only on this PC"
    );
    view.start(Some(act::Act::SwitchDetached("HEAD".to_owned())));
    settle(&mut view);
    says(&mut view, "no branch is checked out", None);
}

#[test]
fn a_conflict_has_no_commit_button_and_is_not_staged_by_commit_all() {
    let dir = repo();
    for (branch, body) in [("feat", "feat\n"), ("main", "main\n")] {
        git(
            dir.path(),
            if branch == "feat" {
                &["switch", "-q", "-c", "feat"]
            } else {
                &["switch", "-q", "main"]
            },
        );
        write(dir.path(), "a.txt", body);
        git(dir.path(), &["commit", "-q", "-am", branch]);
    }
    let mut view = view_of(dir.path());
    view.start(Some(act::Act::Merge("feat".to_owned())));
    settle(&mut view);
    says(&mut view, "1 file has a conflict", None);
    view.on_key(ch('c'));
    view.message.on_paste("merge");
    view.on_key(key(KeyCode::Enter));
    assert!(view.confirm.is_none() && view.running.is_none());
    assert!(words(&mut view, 60).contains("a.txt has a conflict"));
}

#[test]
fn before_the_first_commit_the_tab_says_so() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let mut view = view_of(dir.path());
    says(&mut view, "no commit yet", None);
    view.on_key(ch('P'));
    assert!(
        view.error
            .as_deref()
            .is_some_and(|error| error.contains("no commit to push"))
    );
    write(dir.path(), "a.txt", "a\n");
    read_again(&mut view);
    says(&mut view, "1 file changed", Some("Commit 1 file  c"));
}

#[test]
fn the_box_buttons_take_a_click_anywhere_on_the_screen() {
    let (origin, dir) = ahead();
    let mut view = view_of(dir.path());
    let button = |view: &mut GitView, text: &str| {
        let theme = crate::theme::Theme::default();
        let area = Rect::new(0, 0, 100, 30);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        let cx = crate::panel::side::RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: view.icons,
        };
        view.overlay().expect("the box").render(area, &mut buf, &cx);
        let shown = screen(&buf);
        let at = shown.lines().enumerate().find_map(|(y, line)| {
            let (before, _) = line.split_once(text)?;
            Some((before.chars().count(), y))
        });
        let (x, y) = at.unwrap_or_else(|| panic!("no {text} in:\n{shown}"));
        Position::new(u16::try_from(x).expect("x"), u16::try_from(y).expect("y"))
    };
    view.on_key(ch('P'));
    settle(&mut view);
    let cancel = button(&mut view, "[ Cancel ]");
    view.overlay_click(Position::new(0, 0));
    assert!(view.boxed.is_some(), "beside the buttons nothing happens");
    view.overlay_click(cancel);
    assert!(view.boxed.is_none());
    view.on_key(ch('P'));
    settle(&mut view);
    let push = button(&mut view, "[ Push ]");
    view.overlay_click(push);
    settle(&mut view);
    assert_eq!(subject(origin.path(), "main"), "add HSTS header");
}

#[test]
fn a_long_list_keeps_the_button_on_screen_and_counts_what_it_leaves_out() {
    let mut view = sample_view();
    let status = view.status.as_mut().expect("a status");
    status.changed.clear();
    status.untracked.clear();
    status.ahead = 250;
    view.waiting.push = waiting::Commits {
        listed: (0..200)
            .map(|index| waiting::Commit {
                hash: format!("{index:040}"),
                short: format!("{index:07}"),
                when: 0,
                subject: format!("commit {index}"),
            })
            .collect(),
        count: 250,
    };
    assert_eq!(view.step(), Some(Step::Push(250)));
    says(&mut view, "TO PUSH (250)", Some("Push 250 commits  P"));
    view.on_key(key(KeyCode::End));
    says(&mut view, "… 50 more", Some("Push 250 commits  P"));
    assert_eq!(view.side(Side::Push).listed.len(), 200);
    // A low column gives up the blank rows, not the button.
    for height in 5..12 {
        let shown = screen(&render_at(&mut view, 38, height));
        assert!(shown.contains("[ Push 250 commits  P ]"), "{height}:\n{shown}");
    }
}

#[test]
fn a_filter_keeps_the_commits_that_match() {
    let (_origin, dir) = ahead();
    let mut view = view_of(dir.path());
    view.on_key(ch('/'));
    for c in "csp".chars() {
        view.on_key(ch(c));
    }
    let shown = words(&mut view, 38);
    assert!(
        shown.contains("add CSP header") && !shown.contains("add HSTS header"),
        "{shown}"
    );
}

/// A view of `/repo` on `main`, clean, that lists `subjects` as the commits to push.
fn waiting_view(subjects: &[&str]) -> GitView {
    let mut view = sample_view();
    let status = view.status.as_mut().expect("a status");
    status.changed.clear();
    status.untracked.clear();
    status.ahead = u32::try_from(subjects.len()).expect("a count");
    view.waiting.push = waiting::Commits {
        listed: subjects
            .iter()
            .enumerate()
            .map(|(index, subject)| waiting::Commit {
                hash: format!("{index:040}"),
                short: format!("{index:07}"),
                when: status::now_secs() - 120,
                subject: (*subject).to_owned(),
            })
            .collect(),
        count: subjects.len(),
    };
    view
}

/// The first line of the tab at `width` that contains `text`, without the blanks at its end.
fn line(view: &mut GitView, width: u16, text: &str) -> String {
    let shown = shown(view, width);
    let found = shown.lines().find(|line| line.contains(text));
    found.unwrap_or_else(|| panic!("no {text:?} in:\n{shown}")).to_owned()
}

#[test]
fn a_waiting_commit_keeps_its_subject_and_gives_up_its_age_in_a_narrow_column() {
    let mut view = waiting_view(&["add the first few headers"]);
    assert_eq!(
        line(&mut view, 40, "0000000"),
        "  0000000  add the first few headers  2m"
    );
    // 16 columns are the least a subject keeps beside its age: 2 + 7 + 2 before it, a blank and the age behind it.
    assert_eq!(line(&mut view, 30, "0000000"), "  0000000  add the first f… 2m");
    assert_eq!(line(&mut view, 29, "0000000"), "  0000000  add the first few…");
    assert_eq!(line(&mut view, 10, "0000000"), "  0000000");
}

#[test]
fn the_heading_of_a_side_names_its_key_only_where_the_push_or_pull_can_run() {
    let mut view = waiting_view(&["ours"]);
    view.waiting.pull = view.waiting.push.clone();
    assert_eq!(line(&mut view, 38, "TO PUSH"), "TO PUSH (1)", "the button has the key");
    let set = |view: &mut GitView, ahead: u32, behind: u32| {
        let status = view.status.as_mut().expect("a status");
        status.untracked = vec![status::Entry {
            letter: 'U',
            path: "new.txt".to_owned(),
            from: None,
            added: None,
            removed: None,
        }];
        (status.ahead, status.behind) = (ahead, behind);
    };
    let right = |text: &str, key: &str| format!("{text}{}{key}", " ".repeat(38 - text.len() - key.len()));
    set(&mut view, 1, 0);
    assert_eq!(line(&mut view, 38, "TO PUSH"), right("TO PUSH (1)", "P push"));
    set(&mut view, 0, 1);
    assert_eq!(line(&mut view, 38, "TO PULL"), right("TO PULL (1)", "p pull"));
    set(&mut view, 1, 1);
    assert_eq!(line(&mut view, 38, "TO PUSH"), "TO PUSH (1)", "git would refuse it");
    assert_eq!(line(&mut view, 38, "TO PULL"), "TO PULL (1)");
    // A branch on no remote: the key publishes, where there is a remote.
    view.waiting.apart = true;
    assert_eq!(view.side_key(Side::Push), None);
    view.waiting.remote = Some("origin".to_owned());
    assert_eq!(view.side_key(Side::Push), Some("P publish"));
    // The key gives way in a column that holds the heading only.
    set(&mut view, 1, 0);
    view.waiting.apart = false;
    assert_eq!(line(&mut view, 19, "TO PUSH"), "TO PUSH (1)  P push");
    assert_eq!(line(&mut view, 18, "TO PUSH"), "TO PUSH (1)");
}

#[test]
fn a_running_write_takes_the_place_of_the_button() {
    let mut view = waiting_view(&["ours"]);
    view.running = Some(act::Act::Push);
    let shown = shown(&mut view, 38);
    assert!(shown.contains("working…") && !shown.contains("[ Push"), "{shown}");
}

#[test]
fn a_button_too_narrow_for_its_key_keeps_its_label() {
    let mut view = waiting_view(&["ours"]);
    assert_eq!(line(&mut view, 21, "[ "), "[ Push 1 commit  P ]");
    assert_eq!(line(&mut view, 20, "[ "), "[ Push 1 commit  P ]");
    assert_eq!(line(&mut view, 19, "[ "), "[ Push 1 commit ]");
}

#[test]
fn the_rows_of_the_tab_stand_where_they_are_expected() {
    let mut view = waiting_view(&["second", "first"]);
    let tab = |view: &mut GitView, height: u16| {
        screen(&render_at(view, 38, height))
            .lines()
            .skip(1)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tab(&mut view, 12),
        [
            "2 commits to push to origin",
            "",
            "TO PUSH (2)",
            "  0000000  second                   2m",
            "  0000001  first                    2m",
            "",
            "[ Push 2 commits  P ]",
            "",
            "",
            "",
            "b branches · g history · ? all keys",
        ]
    );
    // The blank rows go first, then the list; the words and the button stay.
    assert_eq!(
        tab(&mut view, 7),
        [
            "2 commits to push to origin",
            "TO PUSH (2)",
            "  0000000  second                   2m",
            "",
            "[ Push 2 commits  P ]",
            "b branches · g history · ? all keys",
        ]
    );
    assert_eq!(
        tab(&mut view, 5),
        [
            "2 commits to push to origin",
            "TO PUSH (2)",
            "[ Push 2 commits  P ]",
            "b branches · g history · ? all keys",
        ]
    );
}

#[test]
fn the_advice_gives_way_to_the_list_in_a_low_column() {
    let mut view = waiting_view(&[]);
    let level = |view: &mut GitView, height: u16| screen(&render_at(view, 38, height));
    assert!(level(&mut view, 12).contains("Nothing to commit"));
    let low = level(&mut view, 6);
    assert!(
        low.contains("up to date with origin") && !low.contains("Nothing to commit"),
        "{low}"
    );
}

#[test]
fn a_question_names_both_answers_in_a_narrow_column() {
    let (_origin, dir) = cloned_repo();
    write(dir.path(), "a.txt", "changed\n");
    let mut view = view_of(dir.path());
    view.on_key(ch('c'));
    view.message.on_paste("one");
    view.on_key(key(KeyCode::Enter));
    assert!(shown(&mut view, 37).contains("╭ commit 1 file?\n╰ y / enter commits · n / esc cancels"));
    assert!(shown(&mut view, 36).contains("╰ y commits · n cancels"));
    view.on_key(key(KeyCode::Esc));
    git(dir.path(), &["checkout", "-q", "a.txt"]);
    write(dir.path(), "new.txt", "new\n");
    read_again(&mut view);
    view.on_key(key(KeyCode::Enter));
    assert!(shown(&mut view, 38).contains("commit 1 new file?"));
}

/// Runs `act` in the tab and gives what the tab says about it, with none of git's own words beside it.
fn said_of(view: &mut GitView, act: act::Act) -> String {
    view.start(Some(act));
    settle(view);
    assert_eq!((view.error.as_deref(), view.warning.as_deref()), (None, None));
    view.news.note.clone().unwrap_or_default()
}

/// The hash `name` stands for, and its first seven characters.
fn hash(repo: &Path, name: &str) -> (String, String) {
    let out = status::git(repo, &["rev-parse", name], Duration::from_secs(20)).expect("a hash");
    (out.trim().to_owned(), out.chars().take(7).collect())
}

#[test]
fn a_push_a_pull_and_a_fetch_say_what_they_moved() {
    use act::Act;
    let (origin, dir) = cloned_repo();
    let mut view = view_of(dir.path());
    let mut said = |act: Act| said_of(&mut view, act);
    assert_eq!(said(Act::Push), "Nothing new to push to origin/main");
    assert_eq!(said(Act::Pull), "Already up to date with origin/main");
    assert_eq!(said(Act::Fetch), "Fetched: nothing to pull");
    commit(origin.path(), "theirs");
    assert_eq!(said(Act::Fetch), "Fetched: 1 commit to pull");
    assert_eq!(said(Act::Fetch), "Fetched: nothing newer, 1 commit to pull");
    assert_eq!(said(Act::Pull), "Pulled 1 commit from origin/main");
    let push = |set_upstream| Act::PushBranch {
        remote: "origin".to_owned(),
        branch: "main".to_owned(),
        set_upstream,
    };
    assert_eq!(said(push(false)), "Pushed main to origin");
    assert_eq!(said(push(true)), "Published main to origin");
}

#[test]
fn the_verbs_of_a_branch_and_a_commit_say_what_they_did() {
    use act::Act;
    let (_origin, dir) = cloned_repo();
    let mut view = view_of(dir.path());
    let mut said = |act: Act| said_of(&mut view, act);
    let name = |name: &str| name.to_owned();
    assert_eq!(
        said(Act::CreateBranch(name("feat"))),
        "On feat · branch is only on this PC"
    );
    commit(dir.path(), "on feat");
    assert_eq!(said(Act::Switch(name("main"))), "On main · up to date with origin");
    assert_eq!(said(Act::Merge(name("feat"))), "Merged feat");
    assert_eq!(said(Act::Merge(name("feat"))), "Nothing to merge from feat");
    assert_eq!(said(Act::Rebase(name("feat"))), "Already on top of feat");
    git(dir.path(), &["switch", "-q", "-c", "side", "HEAD~1"]);
    commit(dir.path(), "aside");
    let (aside, short) = hash(dir.path(), "side");
    assert_eq!(said(Act::Rebase(name("feat"))), "Rebased onto feat");
    let (undone, undone_short) = hash(dir.path(), "HEAD");
    assert_eq!(said(Act::Revert(undone)), format!("Reverted {undone_short}"));
    assert_eq!(said(Act::CherryPick(aside)), format!("Cherry-picked {short}"));
    assert_eq!(said(Act::Rename(name("side"), name("aside"))), "Renamed side to aside");
    assert_eq!(said(Act::Delete(name("feat"))), "Deleted the branch feat");
    let (at, short) = hash(dir.path(), "HEAD");
    assert_eq!(
        said(Act::SwitchDetached(at)),
        format!("On {short} · no branch is checked out")
    );
}

#[test]
fn the_verbs_of_a_stash_say_what_they_did() {
    use act::Act;
    let (_origin, dir) = cloned_repo();
    let mut view = view_of(dir.path());
    let mut said = |act: Act| said_of(&mut view, act);
    let newest = || hash(dir.path(), "stash@{0}").0;
    assert_eq!(said(Act::StashPush), "Nothing to stash");
    write(dir.path(), "a.txt", "one\n");
    assert_eq!(said(Act::StashPush), "Stashed the changes");
    assert_eq!(said(Act::StashApply(newest())), "Applied the stash and kept it");
    git(dir.path(), &["checkout", "-q", "a.txt"]);
    assert_eq!(said(Act::StashPop(newest())), "Applied the stash and dropped it");
    assert_eq!(said(Act::StashPush), "Stashed the changes");
    assert_eq!(said(Act::StashDrop(newest())), "Dropped the stash");
}

#[test]
fn of_gits_own_words_only_warnings_are_kept_and_a_hooks_words_after_a_commit() {
    use act::Act;
    let printed = || "To ../remote.git\nwarning: redirecting to x\n   1..2  main -> main".to_owned();
    assert_eq!(said::notices(&Act::Push, printed()), "warning: redirecting to x");
    assert_eq!(said::notices(&Act::StageAll, printed()), printed());
}

#[test]
fn more_commits_than_are_listed_are_counted() {
    let (_origin, dir) = cloned_repo();
    let tree = status::git(dir.path(), &["rev-parse", "HEAD^{tree}"], Duration::from_secs(20)).expect("a tree");
    let mut stream = String::from("reset refs/heads/main\nfrom refs/heads/main^0\n\n");
    for index in 0..203 {
        use std::fmt::Write as _;
        let _ = write!(
            stream,
            "commit refs/heads/main\ncommitter t <t@x> {} +0000\ndata 1\nx\nM 040000 {} \n\n",
            1_700_000_000 + index,
            tree.trim()
        );
    }
    status::git_input(
        dir.path(),
        &["fast-import", "--quiet"],
        stream.as_bytes(),
        Duration::from_mins(1),
    )
    .expect("imported");
    let mut view = view_of(dir.path());
    assert_eq!(
        (view.side(Side::Push).listed.len(), view.side(Side::Push).count),
        (200, 203)
    );
    view.on_key(key(KeyCode::End));
    assert!(shown(&mut view, 38).contains("  … 3 more"));
}

#[test]
fn the_publish_box_names_the_branch_and_its_commits() {
    let (_origin, dir) = cloned_repo();
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    let mut view = view_of(dir.path());
    let boxed = |view: &mut GitView, width: u16| {
        let theme = crate::theme::Theme::default();
        let area = Rect::new(0, 0, width, 24);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        let cx = crate::panel::side::RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: view.icons,
        };
        view.overlay().expect("the box").render(area, &mut buf, &cx);
        screen(&buf)
    };
    view.on_key(ch('P'));
    let shown = boxed(&mut view, 80);
    assert!(
        shown.contains("feat → origin/feat") && shown.contains("no new commits"),
        "{shown}"
    );
    view.on_key(key(KeyCode::Esc));
    commit(dir.path(), "on feat");
    read_again(&mut view);
    view.on_key(ch('P'));
    let shown = boxed(&mut view, 80);
    assert!(shown.contains("1 commit ") && shown.contains("on feat"), "{shown}");
    // `feat → origin/feat` is 18 columns behind a margin of two: a box of 22 with its borders.
    let shown = boxed(&mut view, 26);
    assert!(shown.contains("feat → origin/feat"), "{shown}");
    let shown = boxed(&mut view, 25);
    assert!(
        shown.contains("│  → origin/feat") && !shown.contains("feat →"),
        "{shown}"
    );
}

#[test]
fn the_graph_says_in_its_foot_what_was_done_there() {
    let (_origin, dir) = ahead();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    view.start(Some(act::Act::Revert("HEAD".to_owned())));
    settle(&mut view);
    let shown = shown(&mut view, 60);
    assert!(shown.contains("GRAPH") && shown.contains("✓ Reverted HEAD"), "{shown}");
}

#[test]
fn the_commits_of_a_side_get_a_blank_row_above_them_when_the_list_has_rows() {
    use super::waiting::{Commit as Waited, Commits, Head as WHead, Waiting};
    let mut view = sample_view();
    view.waiting = Waiting {
        push: Commits {
            listed: vec![Waited {
                hash: "a".repeat(40),
                short: "aaaaaaa".into(),
                when: 1,
                subject: "a commit".into(),
            }],
            count: 1,
        },
        head: WHead::Branch,
        apart: false,
        remote: Some("origin".into()),
        known: false,
        ..Waiting::default()
    };
    let below = view.waiting_rows(true);
    assert_eq!(below.first(), Some(&Row::Blank), "a blank row under the files");
    let top = view.waiting_rows(false);
    assert_eq!(top.first(), Some(&Row::Waiting(Side::Push)), "no blank row at the top");
}

#[test]
fn run_step_commits_staged_files_and_opens_the_commit_box_for_all() {
    let mut staged = sample_view();
    staged.status.as_mut().expect("status").staged = vec![status::Entry {
        letter: 'M',
        path: "a.txt".into(),
        from: None,
        added: Some(1),
        removed: Some(0),
    }];
    assert!(staged.run_step());
    assert!(staged.message_focus, "no message yet: the commit box takes the keys");
    let mut all = sample_view();
    assert!(all.run_step(), "Commit all with no message also opens the box");
    assert!(all.message_focus);
}

#[test]
fn a_push_is_a_plain_push_or_a_publish_with_the_branch_beside_it() {
    use super::waiting::{Head as WHead, Waiting};
    let act_of = |apart: bool, head: WHead| {
        let mut view = sample_view();
        view.waiting = Waiting {
            head,
            apart,
            remote: Some("origin".into()),
            ..Waiting::default()
        };
        view.push_act()
    };
    assert!(matches!(
        act_of(true, WHead::Branch),
        act::Act::PushBranch { remote, branch, set_upstream: true } if remote == "origin" && branch == "main"
    ));
    assert!(matches!(act_of(false, WHead::Branch), act::Act::Push));
    assert!(matches!(act_of(true, WHead::Detached), act::Act::Push));
    assert!(matches!(act_of(true, WHead::Unborn), act::Act::Push));
    assert!(matches!(act_of(false, WHead::Unborn), act::Act::Push));
}

#[test]
fn the_step_button_is_highlighted_only_under_the_cursor() {
    use super::view::Canvas;
    use crate::theme::{Theme, Token};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    let theme = Theme::default();
    let selected = theme.bg(Token::SelectedBg).bg.expect("selected background");
    let bg_at = |view: &mut GitView| {
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 1));
        let mut canvas = Canvas {
            buf: &mut buf,
            theme: &theme,
        };
        view.draw_step(Rect::new(0, 0, 30, 1), &mut canvas);
        buf.cell((29, 0)).expect("cell").bg
    };
    let mut on_step = sample_view();
    on_step.status.as_mut().expect("status").changed.clear();
    on_step.status.as_mut().expect("status").untracked.clear();
    on_step.select(Row::Step);
    assert_eq!(on_step.current(), Some(Row::Step));
    assert_eq!(bg_at(&mut on_step), selected, "the cursor is on the button");
    let mut on_file = sample_view();
    assert_ne!(on_file.current(), Some(Row::Step));
    assert_ne!(bg_at(&mut on_file), selected, "the cursor is on a file");
}
