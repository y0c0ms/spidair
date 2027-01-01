//! A run that failed after its worktree was made can still be revived: its worktree is used, not created twice.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{LaunchRequest, Runner};
use crate::model::{AgentDef, RunStatus};
use crate::settings::Settings;

const LONG: Duration = Duration::from_secs(20);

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

/// The child program does not exist: the run fails after its worktree was made (no session file), and a reply must
/// fail because the program is missing, not because `git worktree add -b` finds the branch already there.
#[tokio::test]
async fn a_failed_worktree_run_is_revived_without_creating_its_worktree_twice() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "T"]);
    std::fs::write(repo.join("f"), "x").unwrap();
    git(&repo, &["add", "f"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let settings = Settings {
        child_command: vec!["/nonexistent/spidair-no-child".into()],
        ..Settings::default()
    };
    let worker = AgentDef {
        name: "worker".into(),
        ..AgentDef::default()
    };
    let r = Runner::with_timeout(
        settings,
        vec![worker],
        dir.path().join("runs"),
        repo.clone(),
        0,
        None,
        None,
        None,
    );
    let id = r
        .launch(LaunchRequest {
            agent: None,
            task: "work".into(),
            cwd: repo,
            worktree: true,
            model: None,
            thinking: None,
            budget: None,
        })
        .unwrap();
    let seg = tokio::time::timeout(LONG, r.wait(&id)).await.unwrap().unwrap();
    assert_eq!(seg.status, RunStatus::Failed, "{}", seg.text);
    let err = r.reply(&id, "again").await.expect_err("the child program is missing");
    let text = err.to_string();
    assert!(
        !text.contains("already exists") && !text.contains("worktree add"),
        "not a worktree failure: {text}"
    );
}
