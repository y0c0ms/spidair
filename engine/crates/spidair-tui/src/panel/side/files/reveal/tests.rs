use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::*;
use crate::EditBaselines;
use crate::panel::side::SideView;
use crate::panel::side::files::Showing;

fn tree(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for file in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, "x\n").expect("write");
    }
    dir
}

/// Ticks `view` until every folder read has landed.
fn settled(view: &mut FilesView) {
    let begun = Instant::now();
    while view.loading() || view.wanted.is_some() {
        assert!(begun.elapsed() < Duration::from_secs(20), "the folder was read in time");
        std::thread::sleep(Duration::from_millis(2));
        view.tick(Instant::now(), true);
    }
}

fn view_at(dir: &Path) -> FilesView {
    let mut view = FilesView::local(dir.to_path_buf(), EditBaselines::default());
    settled(&mut view);
    view
}

#[test]
fn a_file_is_selected_in_the_tree_with_the_folders_above_it_open() {
    let dir = tree(&["a/b/c.txt", "a/b/d.txt", "z.txt"]);
    let mut view = view_at(dir.path());
    let file = dir.path().join("a/b/d.txt");
    view.changed_only = true;
    view.search_for(dir.path(), "z");
    view.reveal(&file, false);
    assert_eq!(view.showing(), Showing::Tree, "the search is over");
    settled(&mut view);
    assert_eq!(view.selected_file(), Some(file));
    assert_eq!(view.dir(), dir.path(), "the project stays on show");
    assert!(view.open.contains(&dir.path().join("a")) && view.open.contains(&dir.path().join("a/b")));
    assert!(!view.open.contains(dir.path()), "only what is between them");
    assert!(!view.changed_only);
}

#[test]
fn a_folder_is_selected_and_open() {
    let dir = tree(&["a/b/c.txt", "z.txt"]);
    let mut view = view_at(dir.path());
    let folder = dir.path().join("a/b");
    view.reveal(&folder, true);
    settled(&mut view);
    assert_eq!(view.selected_path(), Some(folder.clone()));
    assert!(view.open.contains(&folder));
    let shown: Vec<PathBuf> = view.listing.entries().iter().map(|entry| entry.path.clone()).collect();
    assert!(shown.contains(&folder.join("c.txt")), "what is in it shows: {shown:?}");
}

#[test]
fn the_folder_shown_stays_when_the_path_is_below_it_and_the_session_is_next() {
    let dir = tree(&["a/b/c.txt", "z/y.txt"]);
    let mut view = view_at(dir.path());
    assert!(view.go(dir.path().join("a")));
    settled(&mut view);
    view.reveal(&dir.path().join("a/b/c.txt"), false);
    settled(&mut view);
    assert_eq!(view.dir(), dir.path().join("a"));
    view.reveal(&dir.path().join("z/y.txt"), false);
    settled(&mut view);
    assert_eq!(view.dir(), dir.path());
    assert_eq!(view.selected_file(), Some(dir.path().join("z/y.txt")));
}

#[test]
fn the_sessions_own_folder_is_shown_not_the_one_above_it() {
    let dir = tree(&["a/b.txt"]);
    let mut view = view_at(dir.path());
    assert!(view.go(dir.path().join("a")));
    settled(&mut view);
    view.reveal(dir.path(), true);
    settled(&mut view);
    assert_eq!(view.dir(), dir.path());
}

#[test]
fn a_path_outside_the_session_shows_the_folder_it_is_in() {
    let (dir, other) = (tree(&["z.txt"]), tree(&["one/two.txt", "one/three.txt"]));
    let mut view = view_at(dir.path());
    let file = other.path().join("one/two.txt");
    view.reveal(&file, false);
    settled(&mut view);
    assert_eq!(view.dir(), other.path().join("one"));
    assert_eq!(view.selected_file(), Some(file));
}

/// A folder above the path is not in the tree under that name: the path's own folder is shown instead. A path that is
/// not there at all ends it.
#[test]
fn a_path_the_tree_does_not_reach_is_shown_in_its_own_folder() {
    let dir = tree(&["a/b/c.txt", "z.txt"]);
    let mut view = view_at(dir.path());
    let file = dir.path().join("a/b/c.txt");
    view.reveal(&file, false);
    // The rows that arrive hold none of it.
    view.open.clear();
    view.read_again = false;
    view.listing = walk::Listing::default();
    view.rows.clear();
    view.select_wanted();
    settled(&mut view);
    assert_eq!(view.dir(), dir.path().join("a/b"));
    assert_eq!(view.selected_file(), Some(file));

    view.reveal(&dir.path().join("a/b/gone.txt"), false);
    settled(&mut view);
    assert_eq!(view.wanted, None, "given up");
}

#[test]
fn moving_on_forgets_the_path_waited_for() {
    let dir = tree(&["a/b.txt", "z.txt"]);
    let mut view = view_at(dir.path());
    view.reveal(&dir.path().join("a/b.txt"), false);
    view.select_row(0);
    assert_eq!(view.wanted, None, "the selection is the operator's");
    view.reveal(&dir.path().join("a/b.txt"), false);
    assert!(view.go(dir.path().join("a")));
    assert_eq!(view.wanted, None);
}

#[test]
fn a_part_of_a_path_is_searched_from_the_folder_it_is_seen_from() {
    let dir = tree(&["a/x/mod.rs", "a/y/mod.rs", "b/z.txt"]);
    let mut view = view_at(dir.path());
    assert!(view.go(dir.path().join("b")));
    settled(&mut view);
    view.set_mode(Mode::Contents);
    view.changed_only = true;
    view.search_for(dir.path(), "mod.rs");
    assert_eq!((view.showing(), view.focus), (Showing::Names, Focus::Search));
    assert_eq!(view.query.text, "mod.rs");
    let begun = Instant::now();
    while view.found.len() < 2 {
        assert!(begun.elapsed() < Duration::from_secs(20), "both are found");
        std::thread::sleep(Duration::from_millis(2));
        view.tick(Instant::now(), true);
    }
    assert_eq!(view.names_total(), 2);
}

#[test]
fn a_name_in_another_case_is_another_file_except_on_windows() {
    assert!(same_path(Path::new("/a/b"), Path::new("/a/b")));
    assert_eq!(same_path(Path::new("/a/B"), Path::new("/a/b")), cfg!(windows));
    assert!(!same_path(Path::new("/a/c"), Path::new("/a/b")));
}
