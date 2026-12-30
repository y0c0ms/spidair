//! The Git tab in the real terminal: a session in a clean repository on `main` (no changes, no edit pane), `alt+4`, and
//! the branch line must reach the screen. The tab draws its branch line from a read on its own thread, so this is the
//! path a user sees: a key, a few frames, then the read lands.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]

use std::time::Duration;

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL};

/// The Git tab's `alt+4`.
const ALT_FOUR: &[u8] = &[0x1b, b'4'];

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=spidair test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn alt_four_in_a_clean_repository_shows_the_branch_line() {
    let h = Harness::new(vec![Reply::Text("ready".to_owned())]);
    std::fs::write(h.cwd.join("notes.txt"), "first line\n").expect("notes");
    git(&h.cwd, &["init", "-q", "-b", "main"]);
    git(&h.cwd, &["add", "notes.txt"]);
    git(&h.cwd, &["commit", "-q", "-m", "notes"]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.send(b"hello");
    term.send(ENTER);
    term.wait_for("ready");
    term.wait_settled(Duration::from_millis(300));
    let branch = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&h.cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git runs");
    let branch = String::from_utf8_lossy(&branch.stdout).trim().to_owned();
    term.send(ALT_FOUR);
    term.wait_for(&format!("· {branch}"));
    term.wait_settled(Duration::from_millis(300));
    let screen = term.screen();
    assert!(
        screen.contains(&format!("· {branch}")),
        "the branch line names {branch}:\n{screen}"
    );
    assert!(
        screen.contains("branch is only on this PC"),
        "the state in words:\n{screen}"
    );
    term.quit();
}
