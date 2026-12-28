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

/// A file the turn saw before it was deleted: its diff shows every line removed, not an error.
#[test]
fn diff_of_a_file_deleted_after_the_turn_shows_its_lines_removed() {
    let fx = Fixture::new();
    fx.write("a.txt", "old\n");
    let mut cp = fx.open();
    cp.begin_turn("remove a").expect("begin");
    cp.snapshot(Path::new("a.txt")).expect("snapshot");
    cp.finish_turn().expect("finish");
    fs::remove_file(fx.root().join("a.txt")).expect("remove");
    let id = cp.list()[0].id;
    let diff = cp.diff(id, "a.txt").expect("a deleted file has a diff");
    assert!(diff.contains("-old"), "{diff}");
}

/// A path that is now a directory is not an empty file: its diff is an error, not a diff against nothing.
#[test]
fn diff_of_a_path_that_is_now_a_directory_is_an_error() {
    let fx = Fixture::new();
    fx.write("a.txt", "old\n");
    let mut cp = fx.open();
    cp.begin_turn("replace a").expect("begin");
    cp.snapshot(Path::new("a.txt")).expect("snapshot");
    cp.finish_turn().expect("finish");
    fs::remove_file(fx.root().join("a.txt")).expect("remove");
    fs::create_dir(fx.root().join("a.txt")).expect("mkdir");
    let id = cp.list()[0].id;
    assert!(cp.diff(id, "a.txt").is_err(), "a directory has no text to diff");
}

/// A file the turn created, which the user deleted since: restoring the turn has nothing left to delete and succeeds.
#[test]
fn restore_of_a_created_file_the_user_already_deleted_is_not_an_error() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    cp.begin_turn("create").expect("begin");
    fx.edit(&mut cp, "made.txt", "made");
    cp.finish_turn().expect("finish");
    fs::remove_file(fx.root().join("made.txt")).expect("remove");
    let id = cp.list()[0].id;
    let report = cp.restore(id, false).expect("restore");
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.restored, ["made.txt"]);
}

/// A created file that cannot be deleted (its directory is read-only) is reported as an error, and the turn is kept.
#[cfg(unix)]
#[test]
fn restore_reports_a_created_file_it_cannot_delete_as_an_error() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let locked = fx.root().join("locked");
    fs::create_dir(&locked).expect("mkdir");
    let mut cp = fx.open();
    cp.begin_turn("create").expect("begin");
    fx.edit(&mut cp, "locked/made.txt", "made");
    cp.finish_turn().expect("finish");
    let id = cp.list()[0].id;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).expect("lock");
    let report = cp.restore(id, false);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("unlock");
    let report = report.expect("restore");
    assert_eq!(report.errors.len(), 1, "{report:?}");
    assert!(
        locked.join("made.txt").exists(),
        "the file it could not delete is still there"
    );
    // The turn stays, so a second try can do what the first could not.
    assert_eq!(cp.list().len(), 1, "the turn of a failed restore is kept");
    let again = cp.restore(id, false).expect("second restore");
    assert_eq!(again.errors, Vec::<String>::new());
    assert!(!locked.join("made.txt").exists());
}

/// The agent edits a file and then puts a folder in its place (`rm out && mkdir out`): the turn still ends, the store still
/// opens, and a rewind says which path it leaves alone.
#[test]
fn a_path_that_became_a_folder_does_not_turn_rewind_off() {
    let fx = Fixture::new();
    fx.write("out", "a file");
    fx.write("other", "before");
    let mut cp = fx.open();
    cp.begin_turn("build").expect("begin");
    fx.edit(&mut cp, "out", "changed");
    fx.edit(&mut cp, "other", "after");
    fs::remove_file(fx.root().join("out")).expect("remove");
    fs::create_dir(fx.root().join("out")).expect("mkdir");
    cp.finish_turn().expect("the turn ends");
    let id = cp.begin_turn("next").expect("a next turn begins") - 1;
    cp.finish_turn().expect("finish");
    drop(cp);
    let mut cp = fx.open();

    let asked = cp.restore(id, false).expect("restore");
    assert_eq!(asked.conflicts, ["out"]);
    assert_eq!(fx.read("other").as_deref(), Some("after"), "nothing is written unasked");
    let forced = cp.restore(id, true).expect("forced restore");
    assert_eq!(forced.restored, ["other"]);
    assert_eq!(forced.errors.len(), 1, "{forced:?}");
    assert_eq!(fx.read("other").as_deref(), Some("before"));
    assert_eq!(cp.list().len(), 2, "the turns are kept");
    fs::remove_dir(fx.root().join("out")).expect("rmdir");
    let done = cp.restore(id, true).expect("restore once the folder is gone");
    assert_eq!(done.errors, Vec::<String>::new());
    assert_eq!(fx.read("out").as_deref(), Some("a file"));
}

/// A script that was deleted comes back executable. A file that is still there keeps the mode it has now.
#[cfg(unix)]
#[test]
fn a_deleted_file_comes_back_with_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = Fixture::new();
    let mode = |name: &str| fs::metadata(fx.root().join(name)).expect("meta").permissions().mode() & 0o777;
    let set =
        |name: &str, m: u32| fs::set_permissions(fx.root().join(name), fs::Permissions::from_mode(m)).expect("mode");
    fx.write("gone.sh", "one");
    fx.write("kept.sh", "one");
    set("gone.sh", 0o751);
    set("kept.sh", 0o751);
    let mut cp = fx.open();
    let id = cp.begin_turn("edit").expect("begin");
    fx.edit(&mut cp, "gone.sh", "two");
    fx.edit(&mut cp, "kept.sh", "two");
    cp.finish_turn().expect("finish");
    fs::remove_file(fx.root().join("gone.sh")).expect("remove");
    set("kept.sh", 0o700);
    cp.restore(id, true).expect("restore");
    assert_eq!(fx.read("gone.sh").as_deref(), Some("one"));
    assert_eq!(mode("gone.sh"), 0o751);
    assert_eq!(mode("kept.sh"), 0o700);
}

/// The manifests of the restored turns are removed from disk: a reopened store lists only the turn that was kept.
#[test]
fn a_restored_turn_is_gone_after_reopen() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    cp.restore(2, false).expect("restore 2");
    drop(cp);
    assert_eq!(fx.open().list().len(), 1, "the restored turns' manifests are removed");
}

/// A turn whose manifest was removed by hand is already gone: restoring it succeeds.
#[test]
fn a_restore_whose_turn_manifest_is_already_gone_succeeds() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    fs::remove_file(fx.session.path().join("checkpoints/turns/3.json")).expect("remove manifest");
    let report = cp.restore(2, false).expect("restore 2");
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(cp.list().len(), 1);
}

/// A manifest that cannot be removed for a reason other than "already gone" (a directory is in its place, which fails
/// on every platform) fails the restore.
#[test]
fn a_restore_that_cannot_remove_a_turn_manifest_is_an_error() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    let manifest = fx.session.path().join("checkpoints/turns/2.json");
    fs::remove_file(&manifest).expect("remove the manifest");
    fs::create_dir(&manifest).expect("a directory where the manifest was");
    fs::write(manifest.join("held"), "").expect("a file in it");
    assert!(cp.restore(2, false).is_err());
}

/// A turns directory that cannot be read fails the open: the store must not start empty over the turns it holds.
#[test]
fn a_turns_path_that_is_not_a_directory_fails_the_open() {
    let fx = Fixture::new();
    let checkpoints = fx.session.path().join("checkpoints");
    fs::create_dir_all(&checkpoints).expect("mkdir");
    fs::write(checkpoints.join("turns"), "not a directory").expect("write");
    assert!(Checkpoints::open(fx.session.path(), fx.root()).is_err());
}

#[test]
fn a_turn_keeps_the_entry_of_its_prompt_across_a_reopen_and_a_steer_does_not_replace_it() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    cp.begin_turn("prompt").expect("begin");
    cp.tag_open_turn("entry-1").expect("tag");
    cp.tag_open_turn("entry-2").expect("a steer's entry");
    fx.edit(&mut cp, "a.txt", "changed");
    cp.finish_turn().expect("finish");
    drop(cp);

    let mut reopened = fx.open();
    let turns = reopened.list();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].entry.as_deref(), Some("entry-1"));
    assert_eq!(turns[0].files, ["a.txt"]);
}

/// The tools expand `@`, `~` and `file://` before they open a file. The snapshot looked for a file of that very name, found
/// none, and `/rewind` then "restored" it by deleting nothing.
#[test]
fn a_file_is_snapshotted_under_every_spelling_the_tools_take() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("w");
    fs::create_dir_all(&cwd).unwrap();
    let file = cwd.join("f.txt");
    let url = format!("file://{}", file.display());
    for (turn, path) in ["@f.txt", url.as_str()].into_iter().enumerate() {
        if cfg!(windows) && path != "@f.txt" {
            continue;
        }
        fs::write(&file, "original").unwrap();
        let shared = spidair_checkpoint::open(&dir.path().join(format!("s{turn}")), &cwd).unwrap();
        shared.lock().unwrap().begin_turn("p").unwrap();
        let args = serde_json::json!({"path": path, "content": "new"});
        spidair_checkpoint::hook(&shared).before("write", &args).unwrap();
        fs::write(&file, "new").unwrap();
        let mut store = shared.lock().unwrap();
        store.finish_turn().unwrap();
        let report = store.restore(1, false).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "original", "{path}: {report:?}");
    }
}

#[test]
fn tagging_with_no_open_turn_changes_nothing() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    cp.begin_turn("done").expect("begin");
    cp.finish_turn().expect("finish");
    cp.tag_open_turn("late").expect("a no-op");
    assert_eq!(cp.list()[0].entry, None);
}

/// A store that holds many more turns than are kept (pruning failed for a while, or an older build kept more) is back at
/// the limit after one turn.
#[test]
fn a_store_far_over_the_limit_is_pruned_to_it_by_the_next_turn() {
    let fx = Fixture::new();
    let mut cp = fx.open();
    cp.begin_turn("turn").expect("begin");
    cp.finish_turn().expect("finish");
    let turns = fx.session.path().join("checkpoints/turns");
    let first = fs::read_to_string(turns.join("1.json")).expect("manifest");
    assert!(first.contains("\"id\": 1,"), "{first}");
    for id in 2..=200 {
        let copy = first.replace("\"id\": 1,", &format!("\"id\": {id},"));
        fs::write(turns.join(format!("{id}.json")), copy).expect("write manifest");
    }
    let mut cp = fx.open();
    assert_eq!(cp.list().len(), 200);

    cp.begin_turn("the next one").expect("begin");
    cp.finish_turn().expect("finish");
    let ids: Vec<u64> = cp.list().iter().map(|t| t.id).collect();
    assert_eq!((ids.len(), ids[0], ids[49]), (50, 201, 152), "the newest 50");
    assert_eq!(fs::read_dir(&turns).expect("turns").count(), 50);
}

/// The rewind panel lists what a restore would change before it does: the files of the later turns too, each with the turn that
/// touched it first.
#[test]
fn the_plan_of_a_restore_names_every_file_it_puts_back() {
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    let plan = |cp: &Checkpoints, id| cp.plan(id).expect("plan");
    let file = |name: &str, turn| (name.to_owned(), turn);
    assert_eq!(plan(&cp, 1), [file("a.txt", 1), file("b.txt", 3), file("c.txt", 2)]);
    assert_eq!(plan(&cp, 2), [file("a.txt", 2), file("b.txt", 3), file("c.txt", 2)]);
    assert_eq!(plan(&cp, 3), [file("b.txt", 3)]);
    assert!(matches!(cp.plan(9), Err(Error::NoTurn(9))));
    assert_eq!(
        cp.restore(2, false).expect("restore").restored,
        ["a.txt", "b.txt", "c.txt"]
    );
}

/// A rewind drops the turns it undid. A record that is gone already is no error; one whose record cannot be removed is
/// reported, so that the turn does not come back unsaid at the next start.
#[cfg(unix)]
#[test]
fn a_rewind_says_when_it_cannot_drop_an_undone_turn() {
    use std::os::unix::fs::PermissionsExt as _;
    fn turns_dir(under: &Path) -> Option<PathBuf> {
        let dirs = fs::read_dir(under)
            .ok()?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.is_dir());
        dirs.into_iter()
            .find_map(|d| if d.ends_with("turns") { Some(d) } else { turns_dir(&d) })
    }
    let fx = Fixture::new();
    let mut cp = three_turns(&fx);
    let turns = turns_dir(fx.session.path()).expect("the turns' records");

    // A copy of a record, as a file sync leaves one on a conflict: the turn is there twice, and dropping its record once is enough.
    fs::copy(turns.join("3.json"), turns.join("3.conflict.json")).expect("a copy of the record of turn 3");
    cp.restore(3, false).expect("the record is gone at the second drop");
    fs::remove_file(turns.join("3.conflict.json")).expect("the copy");

    fs::set_permissions(&turns, fs::Permissions::from_mode(0o555)).expect("lock");
    let report = cp.restore(2, false);
    fs::set_permissions(&turns, fs::Permissions::from_mode(0o755)).expect("unlock");
    assert!(report.is_err(), "{report:?}");
}
