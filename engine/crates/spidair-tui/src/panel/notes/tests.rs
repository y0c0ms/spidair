//! Tests of the notes store: the scan and its ordering, creating and its name collisions, renaming, the move to the
//! trash, and the one-time import of the legacy `notes.md`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::store::{self, Store, TRASH};

/// The notes folder of a fresh temp directory, and the directory itself.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let notes = store::notes_dir(dir.path());
    (dir, notes)
}

/// Ticks the store until no background job is in flight (a busy store asks for a tick 25 ms out, a quiet one for the
/// next scan a second out).
fn settle(store: &mut Store) {
    for _ in 0..800 {
        store.tick(Instant::now(), true);
        let now = Instant::now();
        let busy = store
            .next_deadline(now, true)
            .is_some_and(|at| at < now + Duration::from_millis(150));
        if !busy {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the store never settled");
}

/// Ticks until `done` holds; a scan that finds a change is a second away.
fn wait_for(store: &mut Store, done: impl Fn(&Store) -> bool) {
    for _ in 0..800 {
        store.tick(Instant::now(), true);
        if done(store) {
            settle(store);
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the store never reached the wanted state");
}

/// A store of the notes folder in a fresh temp directory, with the folder set and the first scan done.
fn loaded(dir: &Path) -> Store {
    let mut store = Store::new();
    store.set_dir(dir.to_path_buf());
    store.load();
    settle(&mut store);
    store
}

/// Writes a note file `name` under `dir`, with `text`, and sets its modified time to `modified` when one is given.
fn write_note(dir: &Path, name: &str, text: &str, modified: Option<SystemTime>) {
    fs::create_dir_all(dir).expect("mkdir");
    let path = dir.join(name);
    fs::write(&path, text).expect("write");
    if let Some(modified) = modified {
        let stamp = fs::File::options().write(true).open(&path).expect("open");
        stamp
            .set_times(fs::FileTimes::new().set_modified(modified))
            .expect("set mtime");
    }
}

/// `now` moved back by `ago`.
fn ago(ago: Duration) -> SystemTime {
    SystemTime::now() - ago
}

#[test]
fn an_absent_folder_is_an_empty_list_and_creates_nothing() {
    let (dir, notes) = temp();
    let store = loaded(&notes);
    assert_eq!(store.count(), 0);
    assert_eq!(store.error(), None);
    assert!(!dir.path().join(store::DIR).exists(), "a scan creates no folder");
    assert!(!notes.exists(), "and no notes folder");
}

#[test]
fn creating_writes_one_slugged_file_and_a_collision_gets_a_suffix() {
    let (_dir, notes) = temp();
    let mut store = loaded(&notes);
    assert!(store.create("Buy Milk"));
    wait_for(&mut store, |store| store.count() == 1);
    let first = notes.join("buy-milk.md");
    assert_eq!(
        fs::read_to_string(&first).expect("read"),
        "# Buy Milk\n",
        "a new note is its heading"
    );
    assert_eq!(store.notes()[0].title, "Buy Milk");

    assert!(store.create("Buy Milk"));
    wait_for(&mut store, |store| store.count() == 2);
    assert!(notes.join("buy-milk-2.md").is_file(), "the second title collides");
    assert_eq!(
        fs::read_to_string(notes.join("buy-milk-2.md")).expect("read"),
        "# Buy Milk\n"
    );
}

#[test]
fn a_rename_rewrites_the_heading_and_moves_the_file() {
    let (_dir, notes) = temp();
    let mut store = loaded(&notes);
    assert!(store.create("Buy Milk"));
    wait_for(&mut store, |store| store.count() == 1);
    let old = store.notes()[0].path.clone();
    assert!(store.rename(old.clone(), "Buy Oat Milk"));
    wait_for(&mut store, |store| {
        store.notes().first().is_some_and(|n| n.title == "Buy Oat Milk")
    });
    assert!(!old.exists(), "the old file moved");
    let new = notes.join("buy-oat-milk.md");
    assert!(new.is_file());
    assert_eq!(fs::read_to_string(&new).expect("read"), "# Buy Oat Milk\n");
}

#[test]
fn a_rename_to_the_same_slug_rewrites_in_place() {
    let (_dir, notes) = temp();
    let mut store = loaded(&notes);
    write_note(&notes, "buy-milk.md", "# Buy Milk\n- [ ] one\n", None);
    wait_for(&mut store, |store| store.count() == 1);
    let path = store.notes()[0].path.clone();
    assert!(store.rename(path.clone(), "buy milk"));
    wait_for(&mut store, |store| {
        store.notes().first().is_some_and(|n| n.title == "buy milk")
    });
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "# buy milk\n- [ ] one\n",
        "the body is kept"
    );
}

#[test]
fn delete_moves_the_file_to_the_trash_and_never_unlinks_it() {
    let (_dir, notes) = temp();
    let mut store = loaded(&notes);
    write_note(&notes, "buy-milk.md", "# Buy Milk\n- [ ] one\n", None);
    wait_for(&mut store, |store| store.count() == 1);
    let path = store.notes()[0].path.clone();
    assert!(store.delete(path.clone()));
    wait_for(&mut store, |store| store.count() == 0);
    assert!(!path.exists(), "the note left the folder");
    let trashed = notes.join(TRASH).join("buy-milk.md");
    assert!(trashed.is_file(), "the file is in .trash");
    assert_eq!(
        fs::read_to_string(&trashed).expect("read"),
        "# Buy Milk\n- [ ] one\n",
        "and its text is whole"
    );
}

#[test]
fn the_legacy_file_is_imported_once_and_left_where_it_was() {
    let (dir, notes) = temp();
    let legacy = dir.path().join(store::DIR).join(store::LEGACY);
    fs::create_dir_all(legacy.parent().expect("parent")).expect("mkdir");
    let text = "- [ ] first thing\n  its body\n- [x] a done one\n";
    fs::write(&legacy, text).expect("write");

    let mut store = loaded(&notes);
    assert_eq!(store.count(), 1, "the legacy file is one note");
    assert_eq!(store.notes()[0].title, "first thing");
    assert_eq!(store.notes()[0].hint.as_deref(), Some("first thing"));
    assert_eq!(
        store.take_notice().as_deref(),
        Some("imported notes.md as one note"),
        "the view is told once"
    );
    assert_eq!(store.take_notice(), None, "and only once");
    assert_eq!(
        fs::read_to_string(&legacy).expect("read"),
        text,
        "the original is untouched"
    );
    let imported = notes.join("first-thing.md");
    assert!(imported.is_file());
    assert_eq!(
        fs::read_to_string(&imported).expect("read"),
        format!("# first thing\n\n{text}")
    );

    // The folder exists now: a later scan reads it and does not import again.
    settle(&mut store);
    assert_eq!(store.count(), 1);
    assert_eq!(store.take_notice(), None);
}

#[test]
fn the_legacy_file_is_not_imported_when_the_folder_exists() {
    let (dir, notes) = temp();
    fs::create_dir_all(&notes).expect("mkdir");
    fs::write(dir.path().join(store::DIR).join(store::LEGACY), "- [ ] old\n").expect("write");
    let store = loaded(&notes);
    assert_eq!(store.count(), 0, "one note in the folder is not a legacy import");
}

#[test]
fn the_list_is_newest_first_and_shows_each_note_hint() {
    let (_dir, notes) = temp();
    write_note(
        &notes,
        "old.md",
        "# Old\n- [x] done\n- [ ] later\n",
        Some(ago(Duration::from_hours(96))),
    );
    write_note(
        &notes,
        "middle.md",
        "# Middle\n- [ ] do this\n",
        Some(ago(Duration::from_hours(2))),
    );
    write_note(
        &notes,
        "new.md",
        "# New\n- [x] all done\n",
        Some(ago(Duration::from_mins(3))),
    );
    let store = loaded(&notes);
    let titles: Vec<&str> = store.notes().iter().map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["New", "Middle", "Old"], "most recently edited first");
    assert_eq!(store.notes()[2].hint.as_deref(), Some("later"));
    assert_eq!(store.notes()[1].hint.as_deref(), Some("do this"));
    assert_eq!(store.notes()[0].hint, None, "every item is done");
    assert!(store.notes()[0].age >= Duration::from_mins(3));
}

#[test]
fn a_file_edited_behind_the_store_is_rescanned() {
    let (_dir, notes) = temp();
    write_note(&notes, "one.md", "# One\n- [ ] first\n", None);
    let mut store = loaded(&notes);
    assert_eq!(store.notes()[0].title, "One");

    fs::write(notes.join("one.md"), "# One again\n- [ ] second\n").expect("write");
    wait_for(&mut store, |store| {
        store.notes().first().is_some_and(|n| n.title == "One again")
    });
    assert_eq!(store.notes()[0].hint.as_deref(), Some("second"));
}

#[test]
fn only_markdown_files_that_are_not_dot_files_are_notes() {
    let (_dir, notes) = temp();
    write_note(&notes, "one.md", "# One\n", None);
    write_note(&notes, "notes.txt", "not a note\n", None);
    write_note(&notes, ".hidden.md", "# Hidden\n", None);
    fs::create_dir_all(notes.join(TRASH)).expect("mkdir");
    fs::write(notes.join(TRASH).join("gone.md"), "# Gone\n").expect("write");
    let store = loaded(&notes);
    assert_eq!(store.count(), 1, "only one.md is a note");
    assert_eq!(store.notes()[0].title, "One");
}

/// A hidden store reads no folder: a note written while it is hidden is read once the tab is shown, not before.
#[test]
fn a_hidden_store_does_not_rescan_its_folder() {
    let (_dir, notes) = temp();
    write_note(&notes, "first.md", "# First\n", None);
    let mut store = loaded(&notes);
    write_note(&notes, "second.md", "# Second\n", None);
    let later = Instant::now() + Duration::from_secs(3);
    for _ in 0..50 {
        store.tick(later, false);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(store.count(), 1, "hidden: the new note is not read");
    assert_eq!(store.next_deadline(later, false), None, "hidden: no scan is due");
    wait_for(&mut store, |s| s.count() == 2);
}

#[test]
fn the_store_works_without_a_folder() {
    let mut store = Store::new();
    assert_eq!(store.dir(), None);
    assert_eq!(store.next_deadline(Instant::now(), true), None, "nothing to poll");
    store.load();
    assert!(!store.tick(Instant::now(), true), "and nothing to read");
    assert_eq!(store.count(), 0);
    assert!(!store.create("anything"), "no folder, no write");
}

/// A scan that finds the notes it found before is not a change: the store asks for no draw.
#[test]
fn a_scan_that_finds_the_same_notes_is_not_a_change() {
    let (_dir, notes) = temp();
    write_note(&notes, "first.md", "# First\n", None);
    let mut store = loaded(&notes);
    let later = Instant::now() + Duration::from_secs(2);
    let drawn = drawn_until_quiet(&mut store, later);
    assert!(!drawn, "a scan with the same list must not draw");
    write_note(&notes, "second.md", "# Second\n", None);
    // The first scan set the next one a second after `later`: this one is due three seconds on.
    let drawn = drawn_until_quiet(&mut store, later + Duration::from_secs(3));
    assert!(drawn, "a scan that finds a new note is a change");
}

/// Ticks `store` at `now` until no job is in flight; true when any tick asked for a draw.
fn drawn_until_quiet(store: &mut Store, now: Instant) -> bool {
    let mut drawn = store.tick(now, true);
    for _ in 0..800 {
        std::thread::sleep(Duration::from_millis(2));
        drawn |= store.tick(Instant::now(), true);
        let at = Instant::now();
        if store
            .next_deadline(at, true)
            .is_none_or(|due| due >= at + Duration::from_millis(150))
        {
            return drawn;
        }
    }
    panic!("the store never settled");
}

/// An age moves on every scan, but the row shows it to the minute: a move within the label is not a change, a label
/// that moves is.
#[test]
fn an_age_that_moves_within_its_label_is_not_a_change() {
    let note = |secs| store::Note {
        path: PathBuf::from("a.md"),
        title: "A".to_owned(),
        hint: None,
        done: 0,
        total: 0,
        modified: SystemTime::UNIX_EPOCH,
        age: Duration::from_secs(secs),
    };
    assert!(store::same_shown(&[note(61)], &[note(75)]), "1m both: the same row");
    assert!(
        !store::same_shown(&[note(119)], &[note(121)]),
        "1m to 2m: the row changed"
    );
}
