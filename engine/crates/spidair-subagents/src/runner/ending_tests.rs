//! A finished run while what it left in its worktree is being listed: it takes no more steers, and a reply waits.
//! `git status` is made slow by a file system monitor hook. Unix only: the hook is a shell script.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{LaunchRequest, Runner};
use crate::child::tests::fake_program;
use crate::model::{AgentDef, RunStatus};
use crate::settings::Settings;

const LONG: Duration = Duration::from_secs(30);

#[expect(clippy::unwrap_used, reason = "test helper: a failure should fail the test loudly")]
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[tokio::test]
async fn a_steer_while_the_worktree_is_listed_is_refused_and_a_reply_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("f.txt"), "x").unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "t"],
        &["config", "user.email", "t@t"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "-qm", "init"],
    ] {
        git(&repo, args);
    }
    let listing = dir.path().join("listing");
    let hook = dir.path().join("hook.sh");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ntouch {}\nsleep 2\nexit 1\n", listing.display()),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&repo, &["config", "core.fsmonitor", hook.to_str().unwrap()]);
    let settings = Settings {
        child_command: fake_program("rpc"),
        ..Settings::default()
    };
    let worker = AgentDef {
        name: "worker".into(),
        ..AgentDef::default()
    };
    let runner = Runner::new(settings, vec![worker], dir.path().join("runs"), repo.clone(), 0, None);
    let id = runner
        .launch(LaunchRequest {
            agent: None,
            task: "hello".into(),
            cwd: repo,
            worktree: true,
            model: None,
            thinking: None,
            budget: None,
        })
        .unwrap();
    // Creating the worktree may run the hook too: only the listing after the reply counts, when the child has spoken.
    let spoke = async {
        while runner.registry().get(&id).is_none_or(|n| n.turns == 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let _ = std::fs::remove_file(&listing);
        while !listing.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(LONG, spoke).await.unwrap();

    let steered = runner.steer(&id, "one more thing").await;
    assert!(steered.is_err(), "a steer now would be lost");
    tokio::time::timeout(LONG, runner.reply(&id, "again"))
        .await
        .unwrap()
        .unwrap();
    let segment = tokio::time::timeout(LONG, runner.wait(&id)).await.unwrap().unwrap();
    assert_eq!(segment.status, RunStatus::Done, "{}", segment.text);
    assert!(segment.text.starts_with("done: again\n\nworktree "), "{}", segment.text);
}
