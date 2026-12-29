//! Tests of the Git tab's cursor, its keys at the ends of a list, its overlays and its mouse: what the operator points at
//! is what a key or a click acts on, and what has the keys is on screen.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::tests::{ch, git, key, render_at, repo, sample_view, screen, settle, view_of, write};
use super::waiting::Head;
use super::*;
use crate::panel::side::SideView;
use crate::panel::wheel::Wheel;

fn click(view: &mut GitView, column: u16, row: u16) -> bool {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    view.on_mouse(event, Rect::new(0, 0, 60, 30), Wheel::default())
}

/// The cell `text` starts at after a render at 60x30.
fn find(view: &mut GitView, text: &str) -> (u16, u16) {
    let shown = screen(&render_at(view, 60, 30));
    shown
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let (before, _) = line.split_once(text)?;
            Some((u16::try_from(before.chars().count()).ok()?, u16::try_from(y).ok()?))
        })
        .unwrap_or_else(|| panic!("no {text:?} in:\n{shown}"))
}

/// The path of the file under the cursor.
fn path(view: &GitView) -> Option<(Group, &str)> {
    match view.current()? {
        Row::File { group, index } => Some((group, view.entry(group, index)?.path.as_str())),
        _ => None,
    }
}

/// A repository with `a.txt` to `d.txt` changed.
fn four_changes() -> tempfile::TempDir {
    let dir = repo();
    for name in ["b.txt", "c.txt", "d.txt"] {
        write(dir.path(), name, "x\n");
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "four files"]);
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        write(dir.path(), name, "changed\n");
    }
    dir
}

#[test]
fn space_again_stages_the_next_file_and_never_the_whole_group() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.select(Row::File {
        group: Group::Changed,
        index: 1,
    });
    for (next, staged) in [("c.txt", 1), ("d.txt", 2), ("a.txt", 3)] {
        view.on_key(ch(' '));
        settle(&mut view);
        assert_eq!(view.entries(Group::Staged).len(), staged);
        assert_eq!(path(&view), Some((Group::Changed, next)));
    }
    // The last one of the group takes the cursor along to where it went.
    view.on_key(ch(' '));
    settle(&mut view);
    assert_eq!(path(&view), Some((Group::Staged, "a.txt")));
}

#[test]
fn the_cursor_stays_on_its_file_when_another_git_moves_the_rows() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.select(Row::File {
        group: Group::Changed,
        index: 2,
    });
    git(dir.path(), &["add", "a.txt", "d.txt"]);
    view.refresh();
    settle(&mut view);
    assert_eq!(path(&view), Some((Group::Changed, "c.txt")));
}

#[test]
fn the_graph_cursor_stays_on_its_commit_when_one_is_added() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    view.on_key(ch('j'));
    git(dir.path(), &["commit", "-q", "-a", "-m", "from the agent"]);
    view.refresh();
    settle(&mut view);
    view.on_key(key(KeyCode::Enter));
    match view.take_request() {
        Some(ViewRequest::OpenCommit { subject, .. }) => assert_eq!(subject, "init"),
        other => panic!("unexpected request: {other:?}"),
    }
    // History cut short: the cursor stands on a commit that exists.
    view.graph_cursor = 2;
    git(dir.path(), &["reset", "-q", "--hard", "HEAD~2"]);
    view.refresh();
    settle(&mut view);
    assert_eq!((view.graph_cursor, view.graph_shown().len()), (0, 1));
}

#[test]
fn a_key_of_the_tab_is_taken_where_it_has_nothing_to_do() {
    let mut view = sample_view();
    view.on_key(key(KeyCode::Home));
    for code in [
        KeyCode::Up,
        KeyCode::Char('k'),
        KeyCode::Enter,
        KeyCode::Char(' '),
        KeyCode::Char('l'),
    ] {
        assert!(view.on_key(key(code)), "{code:?} on the empty STAGED header");
    }
    view.on_key(key(KeyCode::End));
    for code in [
        KeyCode::Down,
        KeyCode::Char('j'),
        KeyCode::Char('m'),
        KeyCode::Char('S'),
    ] {
        assert!(view.on_key(key(code)), "{code:?} on the last file");
    }
    view.on_key(ch('g'));
    for code in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Enter,
        KeyCode::Char('m'),
        KeyCode::End,
    ] {
        assert!(view.on_key(key(code)), "{code:?} in a graph without commits");
    }
}

#[test]
fn esc_closes_the_branch_list_the_picker_and_the_repository_list_before_the_panel_takes_it() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Changed,
        index: 2,
    });
    for open in ['b', 'B'] {
        assert!(!view.takes_esc());
        view.on_key(ch(open));
        assert!(view.takes_esc(), "{open} opened a list that esc closes");
        view.on_key(key(KeyCode::Esc));
        assert_eq!(
            path(&view),
            Some((Group::Changed, "crates/spidair-tui/src/panel/side/header.rs")),
            "the cursor is where it was before {open}"
        );
    }
    view.repo_list_open = true;
    assert!(view.takes_esc());
}

#[test]
fn a_click_on_a_verb_of_the_commit_menu_runs_it() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    view.on_key(ch('m'));
    let (x, y) = find(&mut view, "branch here");
    assert!(click(&mut view, x, y));
    assert!(view.prompt.is_some(), "the name of the new branch is asked");
}

#[test]
fn the_branch_name_opens_the_picker_over_the_graph_too() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    let (x, y) = find(&mut view, "main");
    assert!(click(&mut view, x, y));
    let shown = screen(&render_at(&mut view, 60, 30));
    assert!(
        shown.contains("+ new branch from main"),
        "what has the keys is drawn:\n{shown}"
    );
}

#[test]
fn a_double_click_in_the_picker_picks() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").changed.clear();
    view.on_key(ch('B'));
    let (x, y) = find(&mut view, "fix/keys");
    click(&mut view, x, y);
    assert!(view.running.is_none(), "one click only selects");
    click(&mut view, x, y);
    assert!(matches!(view.running.as_ref(), Some(act::Act::Switch(name)) if name == "fix/keys"));
}

#[test]
fn ctrl_c_does_not_answer_a_question() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    view.on_key(ch('S'));
    view.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(view.running.is_none(), "`c` carries the changes, ctrl+c does not");
    assert!(view.confirm.is_some());
}

#[test]
fn a_taller_commit_box_shows_more_of_the_message() {
    let mut view = sample_view();
    view.on_key(ch('+'));
    view.on_key(ch('+'));
    view.on_key(ch('c'));
    view.message.on_paste("one\ntwo\nthree\nfour");
    let shown = screen(&render_at(&mut view, 60, 30));
    for line in ["one", "two", "three", "four"] {
        assert!(shown.contains(line), "{line} is not shown:\n{shown}");
    }
}

#[test]
fn the_commit_box_is_on_screen_while_it_has_the_keys() {
    let mut view = sample_view();
    let shown = screen(&render_at(&mut view, 40, 10));
    assert!(!shown.contains("╭ Commit"), "no room beside the list:\n{shown}");
    assert!(shown.contains("[ Commit all 5  c ]"), "the button is there:\n{shown}");
    view.on_key(ch('c'));
    view.on_key(ch('f'));
    view.on_key(ch('x'));
    let shown = screen(&render_at(&mut view, 40, 10));
    assert!(shown.contains("╭ Commit") && shown.contains("fx"), "{shown}");
}

#[test]
fn the_commit_box_shows_a_cursor_only_while_it_has_the_keys() {
    use ratatui::style::Modifier;
    let mut view = sample_view();
    let cursor = |view: &mut GitView| {
        let buf = render_at(view, 60, 30);
        let area = view.message_area;
        buf[(area.x + 1, area.y + 1)].modifier.contains(Modifier::REVERSED)
    };
    assert!(!cursor(&mut view), "the list has the keys");
    view.on_key(ch('c'));
    assert!(cursor(&mut view));
}

#[test]
fn a_filtered_header_counts_what_its_keys_take() {
    let mut view = sample_view();
    view.filter = "files.rs".to_owned();
    let shown = screen(&render_at(&mut view, 60, 30));
    assert!(shown.contains("CHANGES (1 of 3)"), "{shown}");
    assert_eq!(view.paths(Group::Changed).len(), 1);
}

#[test]
fn a_narrow_column_shows_the_branch_and_cuts_the_folder() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").repo = PathBuf::from("/work/a-folder-with-a-long-name");
    for (width, chip, over_the_graph) in [
        (21, "a-folder-… · main v", "main v  ↑2 ↓0"),
        (27, "a-folder-with-a… · main v", "a-folder… · main v  ↑2 ↓0"),
        (
            60,
            "a-folder-with-a-long-name · main v",
            "a-folder-with-a-long-name · main v  ↑2 ↓0",
        ),
    ] {
        for (graph, chip) in [(false, chip), (true, over_the_graph)] {
            view.graph_focus = graph;
            let shown = screen(&render_at(&mut view, width, 20));
            let first = shown.lines().next().unwrap_or_default();
            assert!(first.ends_with(chip), "{width}: {first:?}");
        }
    }
}

#[test]
fn a_long_stash_or_branch_is_cut_before_what_stands_at_the_right_edge() {
    let mut view = sample_view();
    view.stashes = vec![stash::Stash {
        reference: "stash@{0}".to_owned(),
        hash: "5ta5h".to_owned(),
        subject: "WIP on main: 8be1a2c a long subject".to_owned(),
        when: status::now_secs(),
    }];
    let branches = view.branches.as_mut().expect("branches");
    branches.local[0].name = "feat/a-branch-with-a-long-name".to_owned();
    branches.local[0].ahead = 12;
    view.on_key(ch('b'));
    let shown = screen(&render_at(&mut view, 32, 24));
    assert!(shown.contains("… now"), "{shown}");
    assert!(shown.contains("… ↑12 ↓0"), "{shown}");
}

#[test]
fn no_key_list_names_a_key_twice() {
    let mut view = sample_view();
    for open in ['b', 'B', 'c', 'g'] {
        view.on_key(ch(open));
        let keys: Vec<&str> = view.key_help().iter().map(|help| help.key).collect();
        let once: HashSet<&str> = keys.iter().copied().collect();
        assert_eq!(keys.len(), once.len(), "{open}: {keys:?}");
        view.on_key(key(KeyCode::Esc));
    }
}

#[test]
fn a_branch_too_long_for_the_column_is_cut_and_keeps_its_ahead_and_behind() {
    let mut view = sample_view();
    view.graph_focus = true;
    view.status.as_mut().expect("status").branch = "feature/a-branch-with-a-long-name".to_owned();
    let shown = screen(&render_at(&mut view, 24, 20));
    let first = shown.lines().next().unwrap_or_default();
    assert!(first.ends_with("feature/a-br… v  ↑2 ↓0"), "{first:?}");
    view.status.as_mut().expect("status").ahead = 0;
    view.status.as_mut().expect("status").behind = 0;
    let shown = screen(&render_at(&mut view, 24, 20));
    let first = shown.lines().next().unwrap_or_default();
    assert!(first.ends_with("feature/a-branch-wi… v"), "{first:?}");
}

#[test]
fn a_narrow_commit_box_drops_the_key_and_then_cancel() {
    let mut view = sample_view();
    let shown = screen(&render_at(&mut view, 60, 30));
    assert!(!shown.contains("Cancel"), "there is nothing to cancel yet:\n{shown}");
    view.on_key(ch('c'));
    // 23 cells for `[ Commit all 5  enter ]`, 16 without the key, 10 for `[ Cancel ]`.
    for (width, button, cancel) in [
        (37, "[ Commit all 5  enter ]", true),
        (36, "[ Commit all 5  enter ]", false),
        (26, "[ Commit all 5  enter ]", false),
        (25, "[ Commit all 5 ]", false),
        (18, "[ Commit ]", false),
    ] {
        let shown = screen(&render_at(&mut view, width, 30));
        assert!(shown.contains(button), "{width}:\n{shown}");
        assert_eq!(shown.contains("[ Cancel ]"), cancel, "{width}:\n{shown}");
    }
}

#[test]
fn the_box_is_drawn_from_the_height_that_leaves_the_list_its_rows() {
    use super::view::BOX_HEIGHT;
    let view = sample_view();
    assert_eq!(view.box_height(BOX_HEIGHT + MIN_LIST), BOX_HEIGHT);
    assert_eq!(view.box_height(BOX_HEIGHT + MIN_LIST - 1), 0);
}

#[test]
fn a_folder_cut_to_two_columns_is_still_named() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").repo = PathBuf::from("/work/abc");
    view.graph_focus = true;
    let shown = screen(&render_at(&mut view, 20, 20));
    let first = shown.lines().next().unwrap_or_default();
    assert!(first.ends_with("a… · main v  ↑2 ↓0"), "{first:?}");
}

#[test]
fn the_cursor_on_the_newest_commit_stays_on_the_newest() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    git(dir.path(), &["commit", "-q", "-a", "-m", "from the agent"]);
    view.refresh();
    settle(&mut view);
    assert_eq!(view.graph_cursor, 0);
}

#[test]
fn home_and_the_filter_key_work_in_the_graph_and_a_chord_is_not_its_letter() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('g'));
    assert!(view.on_key(ch('j')));
    assert_eq!(view.graph_cursor, 1);
    assert!(view.on_key(key(KeyCode::Home)));
    assert_eq!(view.graph_cursor, 0);
    let ctrl_j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL);
    assert!(!view.on_key(ctrl_j), "not the graph's key");
    assert_eq!(view.graph_cursor, 0);
    assert!(view.on_key(ch('F')));
    assert!(!matches!(view.graph_filter, graph::Filter::All), "the filter went on");
}

#[test]
fn a_chord_on_the_list_is_left_to_the_app() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    for code in [KeyCode::Char('j'), KeyCode::Char(' ')] {
        assert!(!view.on_key(KeyEvent::new(code, KeyModifiers::CONTROL)), "{code:?}");
        assert!(!view.on_key(KeyEvent::new(code, KeyModifiers::ALT)), "{code:?}");
    }
    assert!(view.running.is_none(), "ctrl+space stages nothing");
    assert_eq!(path(&view), Some((Group::Changed, "a.txt")));
}

#[test]
fn r_reads_again_in_the_list_and_in_the_repository_list() {
    let dir = four_changes();
    let mut view = view_of(dir.path());
    write(dir.path(), "new.txt", "n\n");
    assert!(view.on_key(ch('r')), "the tab's key");
    settle(&mut view);
    assert_eq!(view.entries(Group::Untracked).len(), 1);
    view.on_key(ch('R'));
    settle(&mut view);
    write(dir.path(), "newer.txt", "n\n");
    assert!(view.on_key(ch('r')), "the tab's key over the repository list");
    settle(&mut view);
    view.on_key(key(KeyCode::Esc));
    settle(&mut view);
    assert_eq!(view.entries(Group::Untracked).len(), 2);
}

#[test]
fn esc_from_the_picker_over_the_branch_list_keeps_the_cursor_of_the_changes() {
    let mut view = sample_view();
    view.select(Row::File {
        group: Group::Changed,
        index: 2,
    });
    let on = view.current();
    view.on_key(ch('b'));
    view.on_key(ch('j'));
    view.on_key(ch('B'));
    view.on_key(key(KeyCode::Esc));
    view.on_key(key(KeyCode::Esc));
    assert_eq!(view.current(), on);
}

#[test]
fn backspace_takes_the_last_character_of_the_filter_and_the_search_and_a_chord_types_nothing() {
    let chords = [KeyModifiers::CONTROL, KeyModifiers::ALT];
    let dir = four_changes();
    let mut view = view_of(dir.path());
    view.on_key(ch('/'));
    view.on_key(ch('a'));
    view.on_key(ch('b'));
    view.on_key(key(KeyCode::Backspace));
    for held in chords {
        view.on_key(KeyEvent::new(KeyCode::Char('x'), held));
    }
    assert_eq!(view.filter, "a");
    view.on_key(key(KeyCode::Esc));
    view.on_key(ch('g'));
    view.on_key(ch('/'));
    view.on_key(ch('i'));
    view.on_key(ch('n'));
    view.on_key(key(KeyCode::Backspace));
    for held in chords {
        view.on_key(KeyEvent::new(KeyCode::Char('x'), held));
    }
    assert_eq!(view.graph_search, "i");
}

#[test]
fn space_on_the_step_row_runs_the_step() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").changed.clear();
    view.status.as_mut().expect("status").untracked.clear();
    assert!(view.rows().contains(&Row::Step), "the push step has its button row");
    view.select(Row::Step);
    assert!(view.act_on_cursor(), "space on the button row runs it");
    assert!(view.boxed.is_some(), "the push box opens");
}

#[test]
fn amend_names_the_staged_files_beside_the_last_commit() {
    let mut view = sample_view();
    view.status.as_mut().expect("status").staged = vec![status::Entry {
        letter: 'M',
        path: "a.txt".into(),
        from: None,
        added: Some(1),
        removed: Some(0),
    }];
    assert!(view.ask_amend());
    assert_eq!(view.commit_button(), ("Amend with 1 file".to_owned(), "enter"));
    // With nothing staged it amends the last commit's message only.
    view.status.as_mut().expect("status").staged.clear();
    assert_eq!(view.commit_button(), ("Amend last commit".to_owned(), "enter"));
}

#[test]
fn amend_refuses_with_no_repository_or_no_commit_yet() {
    let mut unborn = sample_view();
    unborn.waiting.head = Head::Unborn;
    assert!(unborn.ask_amend());
    assert_eq!(unborn.warning.as_deref(), Some("there is no commit to amend yet"));
    assert!(!unborn.message.options().0, "no amend is turned on");
    let mut none = sample_view();
    none.status = None;
    assert!(none.ask_amend());
    assert_eq!(
        none.warning.as_deref(),
        Some("there is no commit to amend yet"),
        "no status is nothing to amend"
    );
    assert!(!none.message.options().0);
}

#[test]
fn a_pull_box_opens_on_a_detached_head_where_only_a_push_is_refused() {
    use crate::overlay::git_commit::Verb as BoxVerb;
    let mut view = sample_view();
    view.waiting.head = Head::Detached;
    assert!(view.open_transfer(BoxVerb::Pull));
    assert!(view.boxed.is_some(), "pull needs no branch to push");
    assert!(view.error.is_none(), "{:?}", view.error);
    // The same head refuses the push with its reasons, and keeps the pull box that was open.
    assert!(view.open_transfer(BoxVerb::Push));
    assert_eq!(
        view.error.as_deref(),
        Some("no branch is checked out: there is nothing to push")
    );
    assert!(view.boxed_act.is_some(), "the pull box stays");
    let mut fresh = sample_view();
    fresh.waiting.head = Head::Detached;
    assert!(fresh.open_transfer(BoxVerb::Push));
    assert!(fresh.boxed.is_none());
    assert_eq!(
        fresh.error.as_deref(),
        Some("no branch is checked out: there is nothing to push")
    );
}

#[test]
fn an_unanswered_commit_all_drops_the_push_that_was_to_follow() {
    let mut view = sample_view();
    view.confirm = Some(Confirm {
        question: "commit all 1 (1 new)?".to_owned(),
        options: vec![Choice {
            key: 'y',
            label: "yes",
            act: act::Act::CommitAll {
                paths: vec!["a.txt".into()],
                message: "m".into(),
                signoff: false,
            },
        }],
    });
    view.push_after_commit = Some(act::Act::Push);
    view.drop_commit_all();
    assert!(view.push_after_commit.is_none(), "the push waits for no commit");
    // Another question keeps the push that waits.
    view.confirm = Some(Confirm {
        question: "discard a.txt?".to_owned(),
        options: vec![Choice {
            key: 'y',
            label: "discard",
            act: act::Act::Push,
        }],
    });
    view.push_after_commit = Some(act::Act::Push);
    view.drop_commit_all();
    assert!(view.push_after_commit.is_some());
}
