//! Tests of the Git tab's branch and stash verbs: the compare request, the branch menu, the checkout with its dirty-tree
//! choice, the picker, the name prompt, the stash rows and menu, and the compare read against a real fixture.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::tests::{ch, git, key, render_at, sample_view, settle, write};
use super::*;
use crate::panel::side::SideView;
use crate::panel::wheel::Wheel;

/// A left click at screen `row` (the column is the list's first one).
fn click(view: &mut GitView, row: u16) -> bool {
    view.on_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 6,
            row,
            modifiers: KeyModifiers::NONE,
        },
        Rect::new(0, 0, 52, 40),
        Wheel::default(),
    )
}

/// The screen row the cursor-less list draws `row` at, after a render.
fn row_at(view: &mut GitView, row: Row) -> u16 {
    render_at(view, 52, 40);
    view.hits
        .iter()
        .find(|(_, drawn)| *drawn == row)
        .map(|(y, _)| *y)
        .expect("the row is drawn")
}

/// The stash rows of the mock: `stash@{0}` on `main`.
fn with_stash(view: &mut GitView) {
    view.stashes = vec![stash::Stash {
        reference: "stash@{0}".to_owned(),
        hash: "5ta5h".to_owned(),
        subject: "On main: wip".to_owned(),
        when: status::now_secs() - 120,
    }];
}

#[test]
fn enter_on_a_branch_row_asks_for_the_compare_view_of_that_branch_with_the_current_one() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(key(KeyCode::Enter)));
    match view.take_request() {
        Some(ViewRequest::OpenCompare { branch, current, .. }) => {
            assert_eq!(branch, "feat/edit-view");
            assert_eq!(current, "main");
        }
        other => panic!("unexpected request: {other:?}"),
    }
}

#[test]
fn a_click_on_a_branch_row_compares_and_a_double_click_checks_it_out() {
    let mut view = sample_view();
    view.focus_tree();
    let y = row_at(&mut view, Row::Branch(1));
    assert!(click(&mut view, y));
    assert!(matches!(view.take_request(), Some(ViewRequest::OpenCompare { .. })));
    assert!(view.confirm.is_none(), "one click does not switch");
    assert!(click(&mut view, y), "the second click on the row is a double click");
    let confirm = view.confirm.as_ref().expect("the dirty tree asks first");
    assert!(confirm.question.contains("feat/edit-view"));
}

#[test]
fn s_on_a_dirty_tree_offers_stash_and_switch_or_carry_and_esc_cancels() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('S')));
    let keys: Vec<char> = view
        .confirm
        .as_ref()
        .expect("asks")
        .options
        .iter()
        .map(|choice| choice.key)
        .collect();
    assert_eq!(keys, vec!['s', 'c']);
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.confirm.is_none() && view.running.is_none());
}

#[test]
fn s_on_a_clean_tree_switches_at_once() {
    let mut view = sample_view();
    view.focus_tree();
    view.status.as_mut().expect("status").changed.clear();
    view.status.as_mut().expect("status").untracked.clear();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('S')));
    assert!(view.confirm.is_none());
    assert!(matches!(
        view.running.as_ref(),
        Some(act::Act::Switch(name)) if name == "feat/edit-view"
    ));
}

#[test]
fn the_branch_menu_offers_the_verbs_and_its_keys_run_them() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('m')));
    let keys: Vec<char> = view
        .menu
        .as_ref()
        .expect("opened")
        .items
        .iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(keys, vec!['c', 'v', 'm', 'r', 'P', 'R', 'd']);
    assert!(view.on_key(ch('v')));
    assert!(view.menu.is_none(), "a verb closes the menu");
    assert!(matches!(view.take_request(), Some(ViewRequest::OpenCompare { .. })));
}

#[test]
fn push_from_the_branch_menu_asks_first_because_it_writes_to_the_remote() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('P')));
    assert!(view.running.is_none(), "nothing is pushed before the answer");
    assert!(
        view.confirm
            .as_ref()
            .is_some_and(|c| c.question == "push feat/edit-view to origin")
    );
    assert!(view.on_key(ch('n')));
    assert!(view.confirm.is_none());
}

#[test]
fn the_current_branch_has_no_checkout_merge_or_delete_in_its_menu() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(0));
    assert!(view.on_key(ch('m')));
    let keys: Vec<char> = view
        .menu
        .as_ref()
        .expect("opened")
        .items
        .iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(keys, vec!['P', 'R']);
}

#[test]
fn merge_and_delete_from_the_menu_ask_first_and_n_drops_them() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('m')), "m merges into the current branch");
    assert!(view.confirm.is_some() && view.running.is_none(), "merging asks first");
    assert!(view.on_key(ch('n')));
    assert!(view.confirm.is_none());
    assert!(view.running.is_none(), "n drops the merge");
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('d')));
    assert!(
        view.confirm
            .as_ref()
            .is_some_and(|c| c.question.contains("delete the branch feat/edit-view"))
    );
}

#[test]
fn the_branch_picker_filters_and_enter_checks_out_the_match() {
    let mut view = sample_view();
    view.focus_tree();
    view.status.as_mut().expect("status").changed.clear();
    assert!(view.on_key(ch('B')));
    assert!(view.picker.is_some());
    for c in "fix".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert_eq!(view.rows(), vec![Row::NewBranch, Row::Pick(2)], "only fix/keys matches");
    assert_eq!(view.current(), Some(Row::Pick(2)), "the cursor goes to the match");
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(view.picker.is_none());
    assert!(matches!(view.running.as_ref(), Some(act::Act::Switch(name)) if name == "fix/keys"));
}

#[test]
fn the_picker_new_branch_row_names_a_branch_from_the_filter_and_creates_it() {
    let mut view = sample_view();
    view.focus_tree();
    assert!(view.on_key(ch('B')));
    for c in "wip".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert!(
        view.on_key(key(KeyCode::Enter)),
        "no branch matches, so the cursor is on the new row"
    );
    let prompt = view.prompt.clone().expect("the prompt opens");
    assert_eq!(prompt.text, "wip");
    assert!(view.on_key(ch('2')));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(view.prompt.is_none());
    assert!(matches!(view.running.as_ref(), Some(act::Act::CreateBranch(name)) if name == "wip2"));
}

#[test]
fn a_blank_name_is_refused_and_the_rename_prompt_starts_with_the_old_name() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(2));
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('R')));
    assert_eq!(
        view.prompt.as_ref().map(|p| p.text.clone()),
        Some("fix/keys".to_owned())
    );
    for _ in 0.."fix/keys".len() {
        assert!(view.on_key(key(KeyCode::Backspace)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(view.prompt.is_some(), "a blank name keeps the prompt open");
    assert_eq!(view.error.as_deref(), Some("a branch needs a name"));
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.prompt.is_none());
}

#[test]
fn stashes_list_after_the_groups_and_space_on_the_header_stashes_everything() {
    let mut view = sample_view();
    view.focus_tree();
    with_stash(&mut view);
    let rows = view.rows();
    let header = rows.iter().position(|row| *row == Row::Stashes).expect("header");
    assert_eq!(rows[header + 1], Row::Stash(0));
    view.select(Row::Stashes);
    assert!(view.on_key(ch(' ')));
    assert!(matches!(view.running.as_ref(), Some(act::Act::StashPush)));
}

#[test]
fn a_stash_menu_applies_pops_and_drops_with_drop_asking_first() {
    let mut view = sample_view();
    view.focus_tree();
    with_stash(&mut view);
    view.select(Row::Stash(0));
    assert!(view.on_key(key(KeyCode::Enter)), "enter opens the stash menu");
    let keys: Vec<char> = view
        .menu
        .as_ref()
        .expect("opened")
        .items
        .iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(keys, vec!['a', 'p', 'd']);
    assert!(view.on_key(ch('d')));
    assert!(view.running.is_none(), "drop waits for the answer");
    assert!(view.confirm.as_ref().is_some_and(|c| c.question == "drop stash@{0}"));
    assert!(view.on_key(ch('y')));
    assert!(matches!(view.running.as_ref(), Some(act::Act::StashDrop(hash)) if hash == "5ta5h"));

    assert_apply_and_pop_run_at_once();
}

fn assert_apply_and_pop_run_at_once() {
    // Apply and pop run at once, each on a view with nothing else running.
    let pick = |verb: char| {
        let mut view = sample_view();
        view.focus_tree();
        with_stash(&mut view);
        view.select(Row::Stash(0));
        assert!(view.on_key(key(KeyCode::Enter)));
        assert!(view.on_key(ch(verb)));
        view
    };
    let applied = pick('a');
    assert!(matches!(applied.running.as_ref(), Some(act::Act::StashApply(hash)) if hash == "5ta5h"));
    let popped = pick('p');
    assert!(matches!(popped.running.as_ref(), Some(act::Act::StashPop(hash)) if hash == "5ta5h"));
}

#[test]
fn a_menu_holds_keys_it_does_not_know_and_esc_closes_it() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('z')), "an unknown key is held by the menu");
    assert!(view.menu.is_some());
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(view.menu.is_none());
}

#[test]
fn a_branch_click_outside_the_open_menu_closes_it() {
    let mut view = sample_view();
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(ch('m')));
    assert!(click(&mut view, 39), "a click far from the menu is taken by it");
    assert!(view.menu.is_none());
}

#[test]
fn the_compare_view_lists_the_commits_each_side_has_and_the_files_that_differ() {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    write(dir.path(), "a.txt", "a\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    write(dir.path(), "b.txt", "b\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "feat one"]);
    git(dir.path(), &["switch", "-q", "main"]);
    write(dir.path(), "c.txt", "c\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "main one"]);

    let compare = compare::read(dir.path(), "feat", "main").expect("reads");
    assert_eq!(compare.ahead.len(), 1, "feat has one commit main lacks");
    assert_eq!(compare.ahead[0].subject, "feat one");
    assert_eq!(compare.behind.len(), 1, "main has one commit feat lacks");
    assert_eq!(compare.behind[0].subject, "main one");
    // `current...branch`: the changes the branch made since the merge base, not main's own.
    let paths: Vec<&str> = compare.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["b.txt"],
        "the stat of the branch's side from the merge base"
    );
    assert_eq!(compare.top.canonicalize().ok(), dir.path().canonicalize().ok());
}

#[test]
fn a_folder_outside_a_repository_has_no_stashes_and_no_rows() {
    let mut view = GitView::new();
    view.set_sources(repos::Sources {
        file_dir: None,
        files_dir: None,
        session: PathBuf::from("/definitely/not/a/repo"),
    });
    view.refresh();
    settle(&mut view);
    assert_eq!(view.stashes, Vec::new());
    assert!(view.repo_mode(), "the empty state, not a repository's rows");
    assert_eq!(view.rows(), Vec::new(), "no repository and no repository below it");
}
