//! Who has the keys, the clicks and the screen in the Git tab: the cursor across reads, pasted text, the panes `esc`
//! leaves, the menu's clicks, the empty state and the graph's picture.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::tests::{ch, git, key, render_at, repo, sample_view, session_only, settle, view_of, write};
use super::*;
use crate::panel::image::{Caps, ImageMode};
use crate::panel::side::{SideView, ViewRequest};
use crate::panel::wheel::Wheel;

/// A repository whose files `a.txt` to `d.txt` are all changed, with the cursor on the first of them.
fn four_changed() -> (tempfile::TempDir, GitView) {
    let dir = repo();
    for name in ["b.txt", "c.txt", "d.txt"] {
        write(dir.path(), name, "1\n");
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "files"]);
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(dir.path(), name, "2\n");
    }
    let mut view = view_of(dir.path());
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    (dir, view)
}

/// The group and path under the cursor.
fn under_cursor(view: &GitView) -> Option<(Group, String)> {
    let Some(Row::File { group, index }) = view.current() else {
        return None;
    };
    view.entry(group, index).map(|entry| (group, entry.path.clone()))
}

fn put_cursor(view: &mut GitView, group: Group, path: &str) {
    let index = view
        .entries(group)
        .iter()
        .position(|entry| entry.path == path)
        .expect("the file is listed");
    view.select(Row::File { group, index });
}

fn read_again(view: &mut GitView) {
    view.refresh();
    settle(view);
}

#[test]
fn a_second_space_stages_the_next_file_and_not_the_group() {
    let (_dir, mut view) = four_changed();
    view.on_key(ch(' '));
    settle(&mut view);
    assert_eq!(under_cursor(&view), Some((Group::Changed, "b.txt".to_owned())));
    view.on_key(ch(' '));
    settle(&mut view);
    let staged: Vec<&str> = view
        .entries(Group::Staged)
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(staged, ["a.txt", "b.txt"]);
}

#[test]
fn the_cursor_stays_on_its_file_when_the_list_changes_under_it() {
    let (dir, mut view) = four_changed();
    put_cursor(&mut view, Group::Changed, "c.txt");
    // A file appears above: the same file, not the same row.
    git(dir.path(), &["add", "a.txt"]);
    read_again(&mut view);
    assert_eq!(under_cursor(&view), Some((Group::Changed, "c.txt".to_owned())));
    // The last one of the group leaves: the one before it.
    put_cursor(&mut view, Group::Changed, "d.txt");
    git(dir.path(), &["add", "d.txt"]);
    read_again(&mut view);
    assert_eq!(under_cursor(&view), Some((Group::Changed, "c.txt".to_owned())));
    // The whole group leaves: the same file where it is now.
    git(dir.path(), &["add", "-A"]);
    read_again(&mut view);
    assert_eq!(under_cursor(&view), Some((Group::Staged, "c.txt".to_owned())));
}

#[test]
fn a_header_gets_the_cursor_only_when_it_was_on_that_header() {
    let (dir, mut view) = four_changed();
    view.select(Row::Header(Group::Changed));
    write(dir.path(), "new.txt", "n\n");
    git(dir.path(), &["add", "new.txt"]);
    read_again(&mut view);
    assert_eq!(view.current(), Some(Row::Header(Group::Changed)));
    // The group and its header leave: a file, never the header of another group.
    git(dir.path(), &["add", "-A"]);
    read_again(&mut view);
    assert!(under_cursor(&view).is_some(), "{:?}", view.current());
}

#[test]
fn a_branch_stays_chosen_in_the_picker_when_another_one_appears() {
    let dir = repo();
    git(dir.path(), &["branch", "feat/b"]);
    let mut view = view_of(dir.path());
    view.on_key(ch('B'));
    view.on_key(key(KeyCode::Down));
    let chosen = |view: &GitView| match view.current() {
        Some(Row::Pick(index)) => view.branch_name(index),
        _ => None,
    };
    assert_eq!(chosen(&view).as_deref(), Some("feat/b"));
    git(dir.path(), &["branch", "feat/a"]);
    read_again(&mut view);
    assert_eq!(chosen(&view).as_deref(), Some("feat/b"));
}

#[test]
fn a_deleted_branch_or_stash_leaves_the_cursor_on_the_next_one() {
    let dir = repo();
    for branch in ["b", "c", "d"] {
        git(dir.path(), &["branch", branch]);
    }
    for change in ["one\n", "two\n"] {
        write(dir.path(), "a.txt", change);
        git(dir.path(), &["stash", "push", "-q", "-m", change.trim()]);
    }
    let mut view = view_of(dir.path());
    view.on_key(ch('b'));
    let branch = |view: &GitView| match view.current() {
        Some(Row::Branch(index)) => view.branch_name(index),
        _ => None,
    };
    view.select(Row::Branch(1));
    assert_eq!(branch(&view).as_deref(), Some("c"));
    render_at(&mut view, 60, 20);
    git(dir.path(), &["branch", "-D", "c"]);
    view.follow = false;
    read_again(&mut view);
    assert_eq!(branch(&view).as_deref(), Some("d"));

    view.select(Row::Stash(0));
    render_at(&mut view, 60, 20);
    git(dir.path(), &["stash", "drop", "-q"]);
    read_again(&mut view);
    assert_eq!(
        view.current(),
        Some(Row::Stash(0)),
        "the stash that is left, not the header"
    );

    // A row that was on screen and moves stays on screen.
    view.select(Row::Branch(1));
    render_at(&mut view, 60, 20);
    git(dir.path(), &["branch", "a"]);
    view.follow = false;
    read_again(&mut view);
    assert_eq!(branch(&view).as_deref(), Some("d"));
    assert!(view.follow);
}

#[test]
fn a_row_that_was_scrolled_away_does_not_pull_the_list_back() {
    let dir = repo();
    for n in 10..40 {
        git(dir.path(), &["branch", &format!("b{n}")]);
    }
    let mut view = view_of(dir.path());
    view.on_key(ch('b'));
    view.select(Row::Branch(29));
    render_at(&mut view, 60, 20);
    // The wheel took the list to its top, and the cursor's row with it.
    view.scroll = 0;
    render_at(&mut view, 60, 20);
    let before = view.cursor;
    git(dir.path(), &["branch", "a"]);
    read_again(&mut view);
    assert_eq!(view.cursor, before + 1, "the cursor stays on its branch");
    assert!(!view.follow, "and the list where the operator left it");
}

#[test]
fn pasted_text_goes_to_the_field_that_has_the_keys() {
    let mut view = sample_view();
    assert!(!view.on_paste("x"), "no field: the prompt's");
    view.on_key(ch('B'));
    assert!(view.takes_text());
    assert!(view.on_paste("fix\n"));
    assert_eq!(view.picker.as_ref().map(|picker| picker.filter.as_str()), Some("fix"));
    view.on_key(key(KeyCode::Esc));

    view.on_key(ch('B'));
    view.on_key(key(KeyCode::Enter));
    assert!(view.takes_text(), "the name prompt is a text field");
    assert!(view.on_paste("feat/pasted\n"));
    assert_eq!(
        view.prompt.as_ref().map(|prompt| prompt.text.as_str()),
        Some("feat/pasted")
    );
    view.on_key(key(KeyCode::Esc));

    view.on_key(ch('c'));
    assert!(view.on_paste("a message"));
    assert_eq!(view.message.message(), "a message");
    view.on_key(key(KeyCode::Esc));

    view.on_key(ch('/'));
    assert!(view.on_paste("draw\n"));
    assert_eq!(view.filter, "draw ");
    view.on_key(key(KeyCode::Esc));

    view.on_key(ch('g'));
    view.on_key(ch('/'));
    assert!(view.on_paste("merge"));
    assert_eq!(view.graph_search, "merge");
    view.on_key(key(KeyCode::Esc));
    view.on_key(ch('g'));
}

#[test]
fn a_menu_and_a_question_take_no_pasted_text() {
    let mut view = sample_view();
    view.message_focus = true;
    view.menu = Some(menu::Menu::new(Vec::new(), ratatui::layout::Position::new(0, 0)));
    assert!(!view.on_paste("y"), "a menu takes no text");
    view.menu = None;
    view.confirm = Some(Confirm {
        question: "q".to_owned(),
        options: Vec::new(),
    });
    assert!(!view.on_paste("y"), "a question takes no text");
}

fn click(view: &mut GitView, column: u16, row: u16) -> bool {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    view.on_mouse(event, Rect::new(0, 0, 60, 20), Wheel { rows: 3, lines: 3 })
}

/// The screen row that holds `text`.
fn row_of(view: &mut GitView, text: &str) -> Option<u16> {
    let buf = render_at(view, 60, 20);
    (0..20).find(|&y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>().contains(text))
}

#[test]
fn a_click_on_a_verb_of_the_commit_menu_runs_it() {
    let dir = repo();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    render_at(&mut view, 60, 20);
    view.on_key(ch('m'));
    let y = row_of(&mut view, "copy hash").expect("the menu is drawn");
    click(&mut view, 8, y);
    assert!(
        matches!(view.take_request(), Some(ViewRequest::CopyText(_))),
        "the verb ran"
    );
}

#[test]
fn the_empty_state_takes_the_keys_back_and_shows_its_question() {
    let outside = tempfile::tempdir().expect("tempdir");
    let dir = repo();
    let mut view = view_of(dir.path());
    render_at(&mut view, 60, 20);
    view.graph_focus = true;
    view.graph_typing = true;
    view.message_focus = true;
    view.branches_focus = true;
    view.typing = true;
    view.set_sources(session_only(outside.path().to_path_buf()));
    read_again(&mut view);
    assert!(view.outside.is_some());
    assert!(!view.takes_esc() && !view.takes_text(), "no pane has the keys");
    assert_eq!(view.key_help()[0].key, "I");
    render_at(&mut view, 60, 20);
    // Where the branch name was on the last repository frame.
    click(&mut view, 2, 0);
    assert!(view.picker.is_none(), "no invisible picker");
    view.on_key(ch('I'));
    assert!(
        row_of(&mut view, "make a git repository in").is_some(),
        "the question is drawn"
    );
    view.on_key(ch('n'));
    assert!(row_of(&mut view, "make a git repository in").is_none());
    // A failed or a noisy `git init` is said there, too.
    view.error = Some("fatal: cannot mkdir .git".to_owned());
    assert!(row_of(&mut view, "cannot mkdir .git").is_some());
    view.error = None;
    view.warning = Some("hint: the default branch".to_owned());
    assert!(row_of(&mut view, "the default branch").is_some());
}

#[test]
fn the_repository_list_and_the_branch_overlay_are_left_with_esc() {
    let dir = repo();
    let mut view = view_of(dir.path());
    view.on_key(ch('R'));
    assert!(view.takes_esc());
    assert_eq!(view.key_help()[0].key, "enter");
    view.on_key(key(KeyCode::Esc));
    assert!(!view.takes_esc());
}

#[test]
fn the_graph_is_drawn_again_until_its_picture_is_there() {
    let mut view = sample_view();
    view.graph_commits = vec![graph::Commit {
        hash: "1111111aaaa".to_owned(),
        short: "1111111".to_owned(),
        parents: Vec::new(),
        refs: Vec::new(),
        author: "test".to_owned(),
        when: 0,
        subject: "init".to_owned(),
        lit: false,
    }];
    view.graph = graph::layout(&view.graph_commits);
    view.graph_env = None;
    let caps = Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    view.set_graph_images(ImageMode::Auto, caps, GitGraph::Image);
    view.on_key(ch('g'));
    let now = Instant::now();
    view.poll_at = Some(now + POLL);
    assert!(!view.tick(now, true), "nothing asked for yet");
    render_at(&mut view, 60, 10);
    assert_eq!(view.next_deadline(now, true), Some(now + DRAIN));
    assert!(view.tick(now, true), "draw again");
    assert!(!view.tick(now, false), "not while another tab is shown");
    view.graph_focus = false;
    assert!(!view.tick(now, true), "nor while the changes are shown");
    view.graph_focus = true;
    // No row drawn (a search that matches nothing): no draw would take the picture.
    let hits = std::mem::take(&mut view.graph_hits);
    assert!(!view.tick(now, true));
    view.graph_hits = hits;
    let deadline = Instant::now() + Duration::from_secs(20);
    while view.tick(now, true) {
        assert!(Instant::now() < deadline, "the picture never came");
        thread::sleep(Duration::from_millis(2));
        render_at(&mut view, 60, 10);
    }
    assert_eq!(view.next_deadline(now, true), Some(now + POLL));
    let written = String::from_utf8_lossy(&view.take_graph_image_write().expect("sent")).into_owned();
    assert!(written.contains("a=t"), "{written:?}");

    // A search that matches nothing takes the picture off the terminal.
    view.graph_search = "zzz".to_owned();
    render_at(&mut view, 60, 10);
    let written = String::from_utf8_lossy(&view.take_graph_image_write().expect("removed")).into_owned();
    assert!(written.contains("a=d"), "{written:?}");
}
