//! Tests of the Git tab's repository choice: the order the folders win in, the child-repository picker, the empty state
//! outside any repository and the `I` init behind its confirm box. The repositories are `git init` fixtures in temp dirs.

use std::path::{Path, PathBuf};

use crossterm::event::KeyCode;

use super::repos::Sources;
use super::tests::{ch, git, key, render_at, screen, settle, write};
use super::*;
use crate::panel::side::SideView;

/// A repository with one commit, at `dir` (created when missing).
fn repo_at(dir: &Path) {
    std::fs::create_dir_all(dir).expect("dir");
    git(dir, &["init", "-q", "-b", "main"]);
    write(dir, "inventory.py", "stock = 1\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

/// The fixture root: a folder that is not a repository, holding `shelf` (a repository) and `tools/cli` (a repository
/// two levels down).
fn workspace() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    repo_at(&root.path().join("shelf"));
    repo_at(&root.path().join("tools/cli"));
    root
}

fn sources(main_dir: Option<&Path>, files_dir: Option<&Path>, session: &Path) -> Sources {
    Sources {
        file_dir: main_dir.map(Path::to_path_buf),
        files_dir: files_dir.map(Path::to_path_buf),
        session: session.to_path_buf(),
    }
}

/// The repository the tab shows, as a canonical path (temp dirs may sit behind a link).
fn shown_repo(view: &GitView) -> Option<PathBuf> {
    view.status
        .as_ref()
        .map(|status| status.repo.canonicalize().expect("repo exists"))
}

fn canon(path: &Path) -> PathBuf {
    path.canonicalize().expect("path exists")
}

#[test]
fn the_open_files_repository_wins_over_the_files_folder_and_the_session() {
    let root = workspace();
    let shelf = root.path().join("shelf");
    let mut view = GitView::new();
    // The other two candidates are a repository of their own, so each of them would be shown if it won.
    let cli = root.path().join("tools/cli");
    view.set_sources(sources(Some(&shelf), Some(&cli), &cli));
    settle(&mut view);
    assert_eq!(
        shown_repo(&view),
        Some(canon(&shelf)),
        "the file's repository, not the Files folder's or the session's"
    );
    assert!(view.outside.is_none());
}

#[test]
fn the_files_folder_is_the_next_candidate_and_the_session_the_last() {
    let root = workspace();
    let shelf = root.path().join("shelf");
    let mut view = GitView::new();
    view.set_sources(sources(None, Some(&shelf), &root.path().join("tools/cli")));
    settle(&mut view);
    assert_eq!(
        shown_repo(&view),
        Some(canon(&shelf)),
        "no open file: the Files folder decides"
    );

    let mut view = GitView::new();
    view.set_sources(sources(None, None, &shelf));
    settle(&mut view);
    assert_eq!(
        shown_repo(&view),
        Some(canon(&shelf)),
        "no file and no Files folder: the session's"
    );
}

#[test]
fn a_folder_with_child_repositories_lists_them_and_enter_picks_one_for_the_session() {
    let root = workspace();
    let mut view = GitView::new();
    view.set_sources(sources(None, None, root.path()));
    settle(&mut view);
    assert!(view.repo_mode(), "the session folder is not a repository");
    assert_eq!(
        view.rows(),
        vec![Row::Repo(0), Row::Repo(1)],
        "shelf and tools/cli, sorted"
    );

    assert!(view.on_key(key(KeyCode::Enter)), "enter picks the first repository");
    settle(&mut view);
    let shelf = canon(&root.path().join("shelf"));
    assert_eq!(shown_repo(&view), Some(shelf), "the picked repository is shown");
    assert!(!view.repo_mode());

    // Remembered for the session: a Files folder outside it does not take the tab away from the pick.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    view.set_sources(sources(None, Some(elsewhere.path()), root.path()));
    settle(&mut view);
    assert_eq!(shown_repo(&view), Some(canon(&root.path().join("shelf"))));

    // A new session folder forgets the pick.
    view.set_sources(sources(None, None, elsewhere.path()));
    settle(&mut view);
    assert!(view.repo_mode(), "a new session folder is an empty state again");
}

#[test]
fn r_reopens_the_repository_list_inside_a_repository_and_esc_closes_it() {
    let root = workspace();
    let shelf = root.path().join("shelf");
    let mut view = GitView::new();
    view.set_sources(sources(Some(&shelf), None, root.path()));
    settle(&mut view);
    assert!(!view.repo_mode());

    assert!(view.on_key(ch('R')), "R is taken inside a repository");
    settle(&mut view);
    assert_eq!(
        view.rows(),
        vec![Row::Repo(0), Row::Repo(1)],
        "the list replaces the rows"
    );
    assert!(view.on_key(key(KeyCode::Esc)), "esc closes the list");
    assert!(!view.repo_mode());
    assert_eq!(shown_repo(&view), Some(canon(&shelf)));
}

#[test]
fn the_empty_state_names_the_folder_and_draws_no_repository_parts() {
    let mut view = GitView::new();
    view.set_sources(sources(None, None, Path::new("/definitely/not/a/repo")));
    settle(&mut view);
    let rendered = screen(&render_at(&mut view, 36, 9));
    assert!(!rendered.contains("STAGED"), "no section headers: {rendered}");
    assert!(!rendered.contains("Stage all"), "no button: {rendered}");
    assert!(!rendered.contains("space stage"), "no hints: {rendered}");
    assert!(!rendered.contains('…'), "the message is wrapped, not cut: {rendered}");
    assert!(
        rendered.contains("/definitely/not/a/repo"),
        "the full path is named: {rendered}"
    );
    insta::with_settings!({ snapshot_path => "../side/snapshots" }, {
        insta::assert_snapshot!("git_empty_outside_36", rendered);
    });
}

#[test]
fn i_asks_first_and_y_makes_the_repository_in_the_named_folder() {
    let root = tempfile::tempdir().expect("tempdir");
    let mut view = GitView::new();
    view.set_sources(sources(None, None, root.path()));
    settle(&mut view);
    assert!(view.on_key(ch('I')), "I opens the confirm box");
    assert!(view.confirm.is_some(), "the box asks before anything runs");
    assert!(!root.path().join(".git").exists(), "nothing ran yet");

    assert!(view.on_key(ch('y')), "y runs the init");
    settle(&mut view);
    assert!(root.path().join(".git").exists(), "git init ran in the folder");
    assert!(!view.repo_mode(), "the folder is a repository now");
    assert_eq!(shown_repo(&view), Some(canon(root.path())));
}

#[test]
fn a_picked_repository_yields_to_the_open_file_and_returns_when_the_file_leaves_a_repository() {
    let root = workspace();
    let mut view = GitView::new();
    view.set_sources(sources(None, None, root.path()));
    settle(&mut view);
    assert!(view.on_key(key(KeyCode::Enter)), "enter picks shelf");
    settle(&mut view);
    assert_eq!(shown_repo(&view), Some(canon(&root.path().join("shelf"))));

    let cli = root.path().join("tools/cli");
    view.set_sources(sources(Some(&cli), None, root.path()));
    settle(&mut view);
    assert_eq!(shown_repo(&view), Some(canon(&cli)), "follow wins over the pick");

    view.set_sources(sources(None, None, root.path()));
    settle(&mut view);
    assert_eq!(
        shown_repo(&view),
        Some(canon(&root.path().join("shelf"))),
        "no file or Files repository: the pick applies again"
    );
}

#[test]
fn the_child_repository_scan_is_kept_until_r_or_a_folder_change() {
    let root = workspace();
    let mut view = GitView::new();
    view.set_sources(sources(None, None, root.path()));
    settle(&mut view);
    assert_eq!(view.repos.len(), 2);

    repo_at(&root.path().join("late"));
    view.refresh();
    settle(&mut view);
    assert_eq!(view.repos.len(), 2, "a poll does not rescan the folder");

    assert!(view.on_key(ch('R')), "R rescans");
    settle(&mut view);
    assert_eq!(view.repos.len(), 3, "the new repository is listed after R");

    let other = workspace();
    view.set_sources(sources(None, None, other.path()));
    settle(&mut view);
    assert_eq!(view.repos.len(), 2, "a new folder is scanned at once");
    assert_eq!(view.repos_of.as_deref(), Some(other.path()));
}
