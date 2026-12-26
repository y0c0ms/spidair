//! Two spidairs on one session, each with the store open, and files edited through a link.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use std::fs;
use std::path::Path;

use spidair_checkpoint::{Checkpoints, KEEP_TURNS};
use tempfile::TempDir;

/// A folder with the workspace `w` and the session folder `s`.
fn folder() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    fs::create_dir(dir.path().join("w")).expect("workspace");
    dir
}

fn open(dir: &TempDir) -> Checkpoints {
    Checkpoints::open(&dir.path().join("s"), &dir.path().join("w")).expect("open store")
}

fn read(dir: &TempDir, name: &str) -> String {
    fs::read_to_string(dir.path().join("w").join(name)).unwrap_or_else(|e| format!("({e})"))
}

/// An edit as the tool hook sees it: snapshot first, then the write, which follows links.
fn edit(dir: &TempDir, store: &mut Checkpoints, name: &str, text: &str) {
    store.snapshot(Path::new(name)).expect("snapshot");
    fs::write(dir.path().join("w").join(name), text).expect("write edit");
}

fn turn(dir: &TempDir, store: &mut Checkpoints, name: &str, text: &str) -> u64 {
    let id = store.begin_turn(text).expect("begin");
    edit(dir, store, name, text);
    store.finish_turn().expect("finish");
    id
}

#[test]
fn two_panes_on_one_session_keep_each_others_checkpoints() {
    let dir = folder();
    fs::write(dir.path().join("w/a"), "a0").expect("a");
    fs::write(dir.path().join("w/b"), "b0").expect("b");
    let (mut one, mut two) = (open(&dir), open(&dir));
    assert_eq!(turn(&dir, &mut one, "a", "a1"), 1);
    assert_eq!(turn(&dir, &mut two, "b", "b1"), 2, "the next free number, not its own");
    let ids = |store: &mut Checkpoints| store.list().iter().map(|t| t.id).collect::<Vec<_>>();
    assert_eq!(ids(&mut one), [2, 1], "a pane lists the turns of the other");
    // One pane's rewind drops its turn and leaves the content the other turn needs.
    let report = one.restore(2, false).expect("restore in one");
    assert_eq!(
        (report.restored, read(&dir, "b")),
        (vec!["b".to_owned()], "b0".to_owned())
    );
    assert_eq!(ids(&mut two), [1]);
    let report = two.restore(1, false).expect("restore in two");
    assert_eq!(
        (report.restored, read(&dir, "a")),
        (vec!["a".to_owned()], "a0".to_owned())
    );
}

#[test]
fn a_turn_stays_open_while_the_other_pane_starts_and_ends_its_own() {
    let dir = folder();
    fs::write(dir.path().join("w/a"), "a0").expect("a");
    let mut one = open(&dir);
    one.begin_turn("long").expect("begin");
    edit(&dir, &mut one, "a", "a1");
    // The second pane opens the store and works meanwhile.
    let mut two = open(&dir);
    assert_eq!(turn(&dir, &mut two, "b", "b1"), 2);
    one.tag_open_turn("entry-1").expect("tag");
    edit(&dir, &mut one, "a", "a2");
    edit(&dir, &mut one, "c", "c1");
    one.finish_turn().expect("finish");
    let listed: Vec<(u64, usize, Option<String>)> =
        two.list().into_iter().map(|t| (t.id, t.files.len(), t.entry)).collect();
    assert_eq!(listed, [(2, 1, None), (1, 2, Some("entry-1".to_owned()))]);
    let report = two.restore(1, false).expect("restore");
    assert_eq!(report.conflicts, Vec::<String>::new());
    assert_eq!(read(&dir, "a"), "a0");
    assert!(!dir.path().join("w/b").exists() && !dir.path().join("w/c").exists());
}

#[test]
fn a_rewind_asks_before_it_takes_files_a_turn_of_the_other_pane_is_changing() {
    let dir = folder();
    fs::write(dir.path().join("w/a"), "a0").expect("a");
    let mut two = open(&dir);
    let mut one = open(&dir);
    one.begin_turn("long").expect("begin");
    edit(&dir, &mut one, "a", "a1");
    let report = two.restore(1, false).expect("restore");
    assert_eq!((report.conflicts, report.restored), (vec!["a".to_owned()], vec![]));
    assert_eq!(read(&dir, "a"), "a1");
}

#[test]
fn the_prune_of_one_pane_keeps_the_content_of_the_others_newest_turn() {
    let dir = folder();
    fs::write(dir.path().join("w/a"), "a0").expect("a");
    let (mut one, mut two) = (open(&dir), open(&dir));
    for i in 0..KEEP_TURNS {
        turn(&dir, &mut one, "x", &format!("x{i}"));
    }
    let id = turn(&dir, &mut two, "a", "a1");
    turn(&dir, &mut one, "x", "last");
    assert_eq!(one.list().len(), KEEP_TURNS, "the limit counts the turns of both");
    let report = two.restore(id, false).expect("restore");
    assert_eq!((report.errors, read(&dir, "a")), (vec![], "a0".to_owned()));
}

#[test]
fn panes_that_open_and_begin_at_the_same_time_lose_no_turn() {
    let dir = folder();
    let turns = 12;
    // Each turn on a store that was just opened: the other panes' turns are open meanwhile.
    let pane = &|name: &str| {
        for i in 0..turns {
            turn(&dir, &mut open(&dir), name, &format!("{name}{i}"));
        }
    };
    std::thread::scope(|s| {
        for name in ["a", "b", "c", "d"] {
            s.spawn(move || pane(name));
        }
    });
    let mut listed = open(&dir).list();
    listed.retain(|t| t.files.len() == 1);
    assert_eq!(listed.len(), 4 * turns, "no turn replaced another's manifest");
}

#[cfg(unix)]
#[test]
fn a_restore_through_a_link_restores_the_file_and_keeps_the_link() {
    let dir = folder();
    let w = dir.path().join("w");
    fs::create_dir(dir.path().join("dotfiles")).expect("dotfiles");
    fs::write(w.join("AGENTS.md"), "original").expect("file");
    fs::write(dir.path().join("dotfiles/rc"), "rc0").expect("file");
    // A link in the folder, one through another link, one out of the folder, and one whose file does not exist yet.
    for (target, link) in [
        ("AGENTS.md", "CLAUDE.md"),
        ("CLAUDE.md", "GEMINI.md"),
        ("../dotfiles/rc", "rc"),
        ("new", "soon"),
    ] {
        std::os::unix::fs::symlink(target, w.join(link)).expect("link");
    }
    let mut store = open(&dir);
    store.begin_turn("p").expect("begin");
    for link in ["GEMINI.md", "rc", "soon"] {
        edit(&dir, &mut store, link, "agent");
    }
    store.finish_turn().expect("finish");
    let rc = fs::canonicalize(dir.path().join("dotfiles/rc")).expect("rc");
    let files = store.list()[0].files.clone();
    assert_eq!(
        files,
        [rc.to_str().expect("utf-8"), "AGENTS.md", "new"],
        "the files that changed are named"
    );
    let report = store.restore(1, false).expect("restore");
    assert_eq!((report.errors.len(), report.restored.len()), (0, 3), "{report:?}");
    assert_eq!(
        (read(&dir, "AGENTS.md"), read(&dir, "rc")),
        ("original".to_owned(), "rc0".to_owned())
    );
    assert!(
        !w.join("new").exists(),
        "a file the agent created through a link is gone"
    );
    for link in ["CLAUDE.md", "GEMINI.md", "rc", "soon"] {
        assert!(w.join(link).is_symlink(), "{link} is still a link");
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_a_workspace_that_is_itself_behind_a_link_keeps_its_short_name() {
    let dir = folder();
    fs::write(dir.path().join("w/real.md"), "original").expect("file");
    std::os::unix::fs::symlink("real.md", dir.path().join("w/link.md")).expect("link");
    std::os::unix::fs::symlink("w", dir.path().join("home")).expect("link");
    let mut store = Checkpoints::open(&dir.path().join("s"), &dir.path().join("home")).expect("open");
    store.begin_turn("p").expect("begin");
    edit(&dir, &mut store, "link.md", "agent");
    // The same file under its own name is the same file: its first content is what a restore puts back.
    edit(&dir, &mut store, "real.md", "agent again");
    store.finish_turn().expect("finish");
    assert_eq!(store.list()[0].files, ["real.md"]);
    store.restore(1, false).expect("restore");
    assert_eq!(read(&dir, "real.md"), "original");
}
