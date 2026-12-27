//! The tool hook: which calls it snapshots, and that a failed snapshot blocks the call.

use std::fs;

use serde_json::json;
use spidair_checkpoint::{hook, open};
use spidair_types::ToolOutput;
use tempfile::TempDir;

#[test]
fn edit_and_write_are_snapshotted_and_other_tools_are_not() {
    let work = TempDir::new().expect("work");
    let session = TempDir::new().expect("session");
    fs::write(work.path().join("a.txt"), "orig").expect("write");
    let shared = open(session.path(), work.path()).expect("open");
    let hook = hook(&shared);

    assert!(hook.before("read", &json!({"path": "a.txt"})).is_ok());
    assert!(hook.before("bash", &json!({"command": "echo hi > a.txt"})).is_ok());
    assert!(hook.before("grep", &json!({"pattern": "x"})).is_ok());
    assert!(
        hook.before("edit", &json!({"edits": []})).is_ok(),
        "no path: nothing to snapshot"
    );
    assert!(
        shared.lock().expect("lock").list().is_empty(),
        "untracked calls open no turn"
    );

    assert!(hook.before("edit", &json!({"path": "a.txt", "edits": []})).is_ok());
    fs::write(work.path().join("a.txt"), "changed").expect("write");
    assert!(
        hook.before("write", &json!({"path": "b.txt", "content": "new"}))
            .is_ok()
    );
    fs::write(work.path().join("b.txt"), "new").expect("write");

    let turns = shared.lock().expect("lock").list();
    assert_eq!(turns.len(), 1, "an implicit turn opened by the first edit");
    assert_eq!(turns[0].files, ["a.txt", "b.txt"]);

    shared.lock().expect("lock").finish_turn().expect("finish");
    shared
        .lock()
        .expect("lock")
        .restore(turns[0].id, false)
        .expect("restore");
    assert_eq!(fs::read_to_string(work.path().join("a.txt")).expect("read"), "orig");
    assert!(!work.path().join("b.txt").exists());
}

#[test]
fn a_failed_snapshot_blocks_the_call() {
    let work = TempDir::new().expect("work");
    let session = TempDir::new().expect("session");
    fs::create_dir(work.path().join("dir")).expect("mkdir");
    let shared = open(session.path(), work.path()).expect("open");
    let hook = hook(&shared);
    let err = hook
        .before("edit", &json!({"path": "dir", "edits": []}))
        .expect_err("a directory cannot be snapshotted");
    assert!(err.starts_with("Blocked: could not checkpoint dir"), "{err}");
}

#[test]
fn after_passes_the_result_through() {
    let work = TempDir::new().expect("work");
    let session = TempDir::new().expect("session");
    let shared = open(session.path(), work.path()).expect("open");
    let out = ToolOutput::text("the edit's result");
    let kept = hook(&shared).after("edit", out.clone());
    assert_eq!(kept, out);
}
