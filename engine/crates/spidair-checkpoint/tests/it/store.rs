//! The store on a plain directory (no git): turns, restore, conflicts, creation, prune, diff, reopen.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use std::fs;
use std::path::{Path, PathBuf};

use spidair_checkpoint::{Checkpoints, Error, KEEP_TURNS};
use tempfile::TempDir;

/// A workspace directory and a separate session directory.
struct Fixture {
    work: TempDir,
    session: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            work: TempDir::new().expect("work dir"),
            session: TempDir::new().expect("session dir"),
        }
    }

    fn root(&self) -> &Path {
        self.work.path()
    }

    fn open(&self) -> Checkpoints {
        Checkpoints::open(self.session.path(), self.root()).expect("open store")
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.root().join(name), text).expect("write fixture file");
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.root().join(name)).ok()
    }

    /// An edit as the tool hook sees it: snapshot first, then the write.
    fn edit(&self, cp: &mut Checkpoints, name: &str, text: &str) {
        cp.snapshot(Path::new(name)).expect("snapshot");
        let path = self.root().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write edit");
    }
}

/// Three turns over a.txt, b.txt and a file the agent creates (c.txt). Returns the store with turns 1..=3 finished.
fn three_turns(fx: &Fixture) -> Checkpoints {
    fx.write("a.txt", "one");
    fx.write("b.txt", "two");
    let mut cp = fx.open();
    cp.begin_turn("first").expect("begin 1");
    fx.edit(&mut cp, "a.txt", "one-1");
    cp.finish_turn().expect("finish 1");
    cp.begin_turn("second").expect("begin 2");
    fx.edit(&mut cp, "a.txt", "one-2");
    fx.edit(&mut cp, "c.txt", "created");
    cp.finish_turn().expect("finish 2");
    cp.begin_turn("third").expect("begin 3");
    fx.edit(&mut cp, "b.txt", "two-3");
    cp.finish_turn().expect("finish 3");
    cp
}

/// The restore scenarios every backend must pass: rewind to the last turn, to an earlier one, and across several.
fn restore_scenarios(fx: &Fixture) {
    let mut cp = three_turns(fx);
    assert_eq!(fx.read("a.txt").as_deref(), Some("one-2"));
    let ids: Vec<u64> = cp.list().iter().map(|t| t.id).collect();
    assert_eq!(ids, [3, 2, 1], "turns newest first");

    let report = cp.restore(3, false).expect("restore 3");
    assert_eq!(report.conflicts, Vec::<String>::new());
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(fx.read("b.txt").as_deref(), Some("two"));
    assert_eq!(fx.read("a.txt").as_deref(), Some("one-2"));
    assert_eq!(cp.list().len(), 2, "turn 3 is dropped");

    // Rewind across turns 1 and 2: a.txt goes back to its state before turn 2 ... and the created file goes.
    cp.restore(2, false).expect("restore 2");
    assert_eq!(fx.read("a.txt").as_deref(), Some("one-1"));
    assert_eq!(fx.read("c.txt"), None, "file created by turn 2 is deleted");
    assert_eq!(cp.list().len(), 1);

    cp.restore(1, false).expect("restore 1");
    assert_eq!(fx.read("a.txt").as_deref(), Some("one"));
    assert_eq!(fx.read("b.txt").as_deref(), Some("two"));
    assert_eq!(cp.list().len(), 0);
}

#[test]
fn restore_in_plain_directory() {
    restore_scenarios(&Fixture::new());
}

#[test]
fn rewind_across_several_turns_to_the_earliest() {
    let fx = Fixture::new();
    fx.write("a.txt", "v0");
    let mut cp = fx.open();
    for i in 1..=5 {
        cp.begin_turn(&format!("turn {i}")).expect("begin");
        fx.edit(&mut cp, "a.txt", &format!("v{i}"));
        cp.finish_turn().expect("finish");
    }
    let report = cp.restore(2, false).expect("restore 2");
    assert_eq!(report.restored, ["a.txt"]);
    assert_eq!(fx.read("a.txt").as_deref(), Some("v1"));
    assert_eq!(cp.list().len(), 1);
}

#[test]
fn external_edit_is_a_conflict_until_forced() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    fx.write("a.txt", "someone else");

    let blocked = cp.restore(2, false).expect("restore 2");
    assert_eq!(blocked.conflicts, ["a.txt"]);
    assert!(blocked.restored.is_empty(), "nothing is written on conflict");
    assert_eq!(fx.read("a.txt").as_deref(), Some("someone else"));
    assert_eq!(cp.list().len(), 3, "turns are kept after a blocked restore");
    assert_eq!(fx.read("c.txt").as_deref(), Some("created"));

    let forced = cp.restore(2, true).expect("forced restore");
    assert_eq!(forced.conflicts, ["a.txt"]);
    assert_eq!(fx.read("a.txt").as_deref(), Some("one-1"));
    assert_eq!(fx.read("c.txt"), None);
}

/// A restore writes its files one at a time and ends the turns only when all are written, so a restore cut short leaves
/// some files at their targets and the turns still there. Running the same restore again must not report those files
/// as changed outside: they are at their targets already.
#[test]
fn a_restore_cut_short_is_run_again_without_a_conflict() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    // The state an interrupted `restore(2)` leaves: a.txt written to its target (turn 2's before-state), the rest not.
    fx.write("a.txt", "one-1");

    let report = cp.restore(2, false).expect("restore 2 again");
    assert_eq!(
        report.conflicts,
        Vec::<String>::new(),
        "a file at its target is not a conflict"
    );
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(fx.read("a.txt").as_deref(), Some("one-1"));
    assert_eq!(fx.read("b.txt").as_deref(), Some("two"), "turn 3's file is restored");
    assert_eq!(fx.read("c.txt"), None, "turn 2's created file is deleted");
    assert_eq!(cp.list().len(), 1, "the restored turns are dropped");
}

/// A power cut can leave a turn's manifest empty (written, not flushed). That turn is lost, but the store must still open
/// and restore the other turns: an unreadable manifest used to turn the checkpoints off for the whole session.
#[test]
fn an_empty_turn_manifest_from_a_power_cut_does_not_stop_the_store() {
    let fx = Fixture::new();
    let cp = three_turns(&fx);
    drop(cp);
    fs::write(fx.session.path().join("checkpoints/turns/2.json"), b"").expect("empty manifest");

    let mut cp = fx.open();
    let ids: Vec<u64> = cp.list().iter().map(|t| t.id).collect();
    assert_eq!(ids, [3, 1], "the readable turns are listed, newest first");
    cp.restore(3, false).expect("restore 3");
    assert_eq!(fx.read("b.txt").as_deref(), Some("two"), "turn 3's file is restored");
}

#[test]
fn restore_of_a_created_file_deletes_it() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    cp.begin_turn("make").expect("begin");
    fx.edit(&mut cp, "new/deep/file.txt", "hello");
    cp.finish_turn().expect("finish");
    assert_eq!(fx.read("new/deep/file.txt").as_deref(), Some("hello"));
    let report = cp.restore(1, false).expect("restore");
    // Keys are the OS-native relative path (`new\deep\file.txt` on Windows), so build the expectation the same way.
    let key = Path::new("new")
        .join("deep")
        .join("file.txt")
        .to_string_lossy()
        .into_owned();
    assert_eq!(report.restored, [key]);
    assert!(!fx.root().join("new/deep/file.txt").exists());
}

#[test]
fn absolute_paths_outside_the_workspace_are_kept_absolute() {
    let fx = Fixture::new();
    let outside = TempDir::new().expect("outside dir");
    let file: PathBuf = outside.path().join("x.txt");
    fs::write(&file, "before").expect("write");
    let mut cp = fx.open();
    cp.begin_turn("outside").expect("begin");
    cp.snapshot(&file).expect("snapshot");
    fs::write(&file, "after").expect("write");
    cp.finish_turn().expect("finish");
    let info = cp.list();
    assert_eq!(info[0].files, [file.to_string_lossy().into_owned()]);
    cp.restore(1, false).expect("restore");
    assert_eq!(fs::read_to_string(&file).expect("read"), "before");
}

#[test]
fn second_touch_in_a_turn_keeps_the_first_snapshot() {
    let fx = Fixture::new();
    fx.write("a.txt", "orig");
    let mut cp = fx.open();
    cp.begin_turn("twice").expect("begin");
    fx.edit(&mut cp, "a.txt", "mid");
    fx.edit(&mut cp, "a.txt", "last");
    cp.finish_turn().expect("finish");
    cp.restore(1, false).expect("restore");
    assert_eq!(fx.read("a.txt").as_deref(), Some("orig"));
}

#[test]
fn diff_is_current_against_before_the_turn() {
    let fx = Fixture::new();
    fx.write("a.txt", "one\ntwo\n");
    let mut cp = fx.open();
    cp.begin_turn("edit").expect("begin");
    fx.edit(&mut cp, "a.txt", "one\nTWO\n");
    cp.finish_turn().expect("finish");
    let diff = cp.diff(1, "a.txt").expect("diff");
    assert!(diff.contains("-two"), "{diff}");
    assert!(diff.contains("+TWO"), "{diff}");
    fs::write(fx.root().join("bin.dat"), [0xff, 0xfe, 0x00]).expect("write bin");
    cp.begin_turn("binary").expect("begin");
    fx.edit(&mut cp, "bin.dat", "text now");
    cp.finish_turn().expect("finish");
    assert!(cp.diff(2, "bin.dat").expect("diff").starts_with("Binary files differ"));
    assert!(matches!(cp.diff(1, "missing.txt"), Err(Error::NotInTurn(_, 1))));
    assert!(matches!(cp.diff(9, "a.txt"), Err(Error::NoTurn(9))));
}

#[test]
fn restore_refuses_a_running_turn_and_an_unknown_turn() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    assert!(matches!(cp.restore(7, false), Err(Error::NoTurn(7))));
    cp.begin_turn("running").expect("begin");
    assert!(matches!(cp.restore(1, false), Err(Error::TurnOpen)));
}

#[test]
fn a_finished_turn_stays_across_reopen_and_an_open_one_is_finished() {
    let fx = Fixture::new();
    fx.write("a.txt", "orig");
    {
        let mut cp = fx.open();
        cp.begin_turn("first").expect("begin");
        fx.edit(&mut cp, "a.txt", "edited");
        cp.finish_turn().expect("finish");
        cp.begin_turn("crashed").expect("begin");
        fx.edit(&mut cp, "a.txt", "crash-edit");
        // dropped without finish_turn: as after a crash
    }
    let mut cp = fx.open();
    let turns = cp.list();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].prompt, "crashed");
    let report = cp.restore(2, false).expect("restore 2");
    assert!(
        report.conflicts.is_empty(),
        "the crashed turn is finished with the current content"
    );
    assert_eq!(fx.read("a.txt").as_deref(), Some("edited"));
}

#[test]
fn prune_keeps_the_newest_turns_and_drops_unreferenced_blobs() {
    let fx = Fixture::new();
    fx.write("a.txt", "v0");
    let mut cp = fx.open();
    let turns = KEEP_TURNS + 5;
    for i in 1..=turns {
        cp.begin_turn(&format!("turn {i}")).expect("begin");
        fx.edit(&mut cp, "a.txt", &format!("v{i}"));
        cp.finish_turn().expect("finish");
    }
    let kept = cp.list();
    assert_eq!(kept.len(), KEEP_TURNS);
    assert_eq!(kept[0].id, turns as u64, "newest first");
    assert_eq!(kept[KEEP_TURNS - 1].id, (turns - KEEP_TURNS + 1) as u64);
    // Only "before" contents are stored (after-states are hashes for the conflict check): the kept turns 6..=55
    // hold v4..=v54, so the blobs of v0..=v3 are gone.
    let blobs = fs::read_dir(fx.session.path().join("checkpoints/blobs"))
        .expect("blobs")
        .count();
    assert_eq!(blobs, KEEP_TURNS);
    // Rewinding to the oldest kept turn still works.
    let oldest = kept[KEEP_TURNS - 1].id;
    cp.restore(oldest, false).expect("restore oldest kept");
    assert_eq!(
        fx.read("a.txt").as_deref(),
        Some(format!("v{}", turns - KEEP_TURNS).as_str())
    );
}

/// A session with no file yet: opening its store creates no directory, so no `checkpoints/` appears under a session id
/// that has no transcript. The first turn creates them.
#[test]
fn the_directories_are_made_by_the_first_turn_not_by_open() {
    let fixture = Fixture::new();
    let session_dir = fixture.session.path().join("2026-12-06T00-26-54-863Z_01a248bf");
    let mut store = Checkpoints::open(&session_dir, fixture.root()).expect("open store");
    assert!(!session_dir.exists(), "open made {}", session_dir.display());

    fixture.write("a.txt", "one");
    store.begin_turn("edit a").expect("begin");
    store.snapshot(&fixture.root().join("a.txt")).expect("snapshot");
    fixture.write("a.txt", "two");
    store.finish_turn().expect("finish");
    assert!(session_dir.join("checkpoints/turns/1.json").is_file());
    assert!(
        fs::read_dir(session_dir.join("checkpoints/blobs"))
            .expect("blobs")
            .next()
            .is_some()
    );
}
