//! The store in a temp git repo: snapshot and restore leave the index, the branch and the status as they were.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use std::fs;
use std::path::Path;
use std::process::Command;

use spidair_checkpoint::Checkpoints;
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn snapshot_and_restore_leave_git_state_alone() {
    let repo = TempDir::new().expect("repo");
    let session = TempDir::new().expect("session");
    let root = repo.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "user.name", "test"]);
    fs::write(root.join("tracked.txt"), "base\n").expect("write");
    git(root, &["add", "tracked.txt"]);
    git(root, &["commit", "-q", "-m", "base"]);
    assert_eq!(git(root, &["status", "--porcelain"]), "");

    let index_before = fs::read(root.join(".git/index")).expect("index");
    let branch_before = git(root, &["branch", "--list"]);

    let mut cp = Checkpoints::open(session.path(), root).expect("open");
    cp.begin_turn("edit tracked").expect("begin");
    cp.snapshot(Path::new("tracked.txt")).expect("snapshot");
    fs::write(root.join("tracked.txt"), "changed\n").expect("write");
    cp.snapshot(Path::new("new.txt")).expect("snapshot new");
    fs::write(root.join("new.txt"), "new\n").expect("write new");
    cp.finish_turn().expect("finish");
    let report = cp.restore(1, false).expect("restore");
    assert_eq!(report.errors, Vec::<String>::new());

    // Checked without running git in between: `git status` itself can refresh the index.
    assert_eq!(
        fs::read(root.join(".git/index")).expect("index"),
        index_before,
        "index bytes unchanged"
    );
    assert_eq!(git(root, &["branch", "--list"]), branch_before, "branches unchanged");
    assert_eq!(
        git(root, &["status", "--porcelain"]),
        "",
        "worktree back to the committed state"
    );
    assert_eq!(fs::read_to_string(root.join("tracked.txt")).expect("read"), "base\n");
    assert!(!root.join("new.txt").exists());
}

#[test]
fn git_refs_and_objects_are_not_written() {
    let repo = TempDir::new().expect("repo");
    let session = TempDir::new().expect("session");
    let root = repo.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "user.name", "test"]);
    fs::write(root.join("a.txt"), "a\n").expect("write");
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let refs_before = git(root, &["for-each-ref"]);
    let objects_before = git(root, &["count-objects", "-v"]);

    let mut cp = Checkpoints::open(session.path(), root).expect("open");
    cp.begin_turn("edit").expect("begin");
    cp.snapshot(Path::new("a.txt")).expect("snapshot");
    fs::write(root.join("a.txt"), "b\n").expect("write");
    cp.finish_turn().expect("finish");
    cp.restore(1, false).expect("restore");

    assert_eq!(git(root, &["for-each-ref"]), refs_before, "refs unchanged");
    assert_eq!(git(root, &["count-objects", "-v"]), objects_before, "objects unchanged");
    assert!(
        !root.join("checkpoints").exists(),
        "the store lives in the session dir only"
    );
}
