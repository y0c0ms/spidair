//! Worktree pruning on temp git repositories (never the operator's repos).

#![expect(clippy::unwrap_used, reason = "test helpers fail the test loudly")]

use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use spidair_subagents::prune::{Report, prune, prune_at_depth};
use spidair_subagents::worktree::create;

fn run(dir: &Path, args: &[&str]) -> String {
    let out = StdCommand::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A repo at `<tmp>/repo` on branch `main` with one commit.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    run(&repo, &["init", "-q"]);
    run(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    run(&repo, &["config", "user.name", "t"]);
    run(&repo, &["config", "user.email", "t@t"]);
    run(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("f.txt"), "x").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-qm", "init"]);
    (tmp, repo)
}

fn commit_in(dir: &Path, file: &str) {
    std::fs::write(dir.join(file), file).unwrap();
    run(dir, &["add", file]);
    run(dir, &["commit", "-qm", &format!("add {file}")]);
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    StdCommand::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .output()
        .unwrap()
        .status
        .success()
}

/// Ends the run of `info`: its worktree lock goes, as the runner does when a run ends.
fn end_run(repo: &Path, path: &Path) {
    run(repo, &["worktree", "unlock", path.to_str().unwrap()]);
}

/// A pid that is not running: a child spawned and reaped. `git` is the program every one of these tests already needs
/// (a Unix shell has `true`, Windows has no such program); git's own environment is dropped, as everywhere else.
fn dead_pid() -> u32 {
    let mut child = StdCommand::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("--version")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn days(n: u64) -> SystemTime {
    SystemTime::now() + Duration::from_secs(n * 86_400)
}

#[tokio::test]
async fn merged_worktree_is_removed_with_its_branch() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-m").await.unwrap();
    end_run(&repo, &info.path);
    commit_in(&wt, "a.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-m"]);
    let report = prune(&repo, 7, SystemTime::now());
    assert_eq!(report.errors, Vec::<String>::new());
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert_eq!(report.removed[0].path, info.path);
    assert_eq!(report.removed[0].branch, "subagent/run-m");
    assert!(report.removed[0].reason.starts_with("merged into main"), "{report:?}");
    assert!(!info.path.exists());
    assert!(!branch_exists(&repo, "subagent/run-m"));
    assert!(repo.join("a.txt").is_file(), "the merged commit stays in the base");
}

#[tokio::test]
async fn unmerged_commits_are_kept_even_when_old() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-u").await.unwrap();
    end_run(&repo, &info.path);
    commit_in(&wt, "b.txt");
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert_eq!(report.kept[0].reason, "1 commit(s) not in main");
    assert!(info.path.join("b.txt").is_file());
    assert!(branch_exists(&repo, "subagent/run-u"));
}

#[tokio::test]
async fn clean_old_worktree_without_commits_is_removed() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-c").await.unwrap();
    end_run(&repo, &info.path);
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert!(
        report.removed[0]
            .reason
            .starts_with("clean, nothing outside main, idle "),
        "{report:?}"
    );
    assert!(!info.path.exists());
    assert!(!branch_exists(&repo, "subagent/run-c"));
}

#[tokio::test]
async fn dirty_old_worktree_is_kept() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-d").await.unwrap();
    end_run(&repo, &info.path);
    std::fs::write(wt.join("untracked.txt"), "work").unwrap();
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept.len(), 1);
    assert_eq!(report.kept[0].reason, "1 uncommitted, untracked or ignored change(s)");
    assert!(info.path.join("untracked.txt").is_file());
    assert!(branch_exists(&repo, "subagent/run-d"));
}

#[tokio::test]
async fn retain_zero_disables_the_age_rule() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-z").await.unwrap();
    end_run(&repo, &info.path);
    let report = prune(&repo, 0, days(365));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "not merged into main (age rule off)");
    assert!(info.path.is_dir());
}

#[tokio::test]
async fn fresh_clean_worktree_is_kept_until_it_is_old() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-f").await.unwrap();
    end_run(&repo, &info.path);
    // No commits of its own: the fork check keeps it out of the merged rule, the age rule is not due yet.
    let report = prune(&repo, 7, SystemTime::now());
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "not merged into main; younger than 7 day(s)");
    assert!(info.path.is_dir());
}

#[tokio::test]
async fn worktree_of_this_process_is_kept() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-h").await.unwrap();
    commit_in(&wt, "h.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-h"]);
    let report = prune(&info.path, 7, SystemTime::now());
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "this process runs in it");
    assert!(info.path.is_dir());
}

#[tokio::test]
async fn worktree_without_creation_record_is_judged_by_age_only() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-r").await.unwrap();
    end_run(&repo, &info.path);
    commit_in(&wt, "r.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-r"]);
    run(&repo, &["config", "--unset", "branch.subagent/run-r.spidairFork"]);
    let fresh = prune(&repo, 7, SystemTime::now());
    assert_eq!(fresh.removed, Vec::new(), "{fresh:?}");
    assert!(info.path.is_dir());
    let old = prune(&repo, 7, days(30));
    assert_eq!(old.removed.len(), 1, "{old:?}");
    assert!(!info.path.exists());
}

#[tokio::test]
async fn unrelated_worktrees_are_not_reported() {
    let (tmp, repo) = repo();
    let other = tmp.path().join("other");
    run(
        &repo,
        &["worktree", "add", "-q", "-b", "feature/x", other.to_str().unwrap()],
    );
    let report = prune(&repo, 7, days(30));
    assert_eq!(report, Report::default());
    assert!(other.is_dir());
}

#[tokio::test]
async fn cwd_outside_a_repository_gives_an_empty_report() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join(".git"), "gitdir: /nonexistent\n").unwrap();
    assert_eq!(prune(tmp.path(), 7, days(30)), Report::default());
}

#[tokio::test]
async fn creation_records_the_base_branch_and_fork() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-k").await.unwrap();
    assert_eq!(
        run(&repo, &["config", "--get", "branch.subagent/run-k.spidairBase"]).trim(),
        "main"
    );
    assert_eq!(
        run(&repo, &["config", "--get", "branch.subagent/run-k.spidairFork"]).trim(),
        info.base
    );
}

#[tokio::test]
async fn live_locked_worktree_is_kept_even_when_merged_and_clean() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-lv").await.unwrap();
    commit_in(&wt, "lv.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-lv"]);
    // The lock names this test process, which is alive: the run is still going.
    let report = prune(&repo, 7, SystemTime::now());
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert_eq!(
        report.kept[0].reason,
        format!("locked by a live run (pid {})", std::process::id())
    );
    assert!(info.path.join("lv.txt").is_file());
    assert!(branch_exists(&repo, "subagent/run-lv"));
}

#[tokio::test]
async fn dead_pid_lock_is_cleared_and_merged_worktree_removed() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-dl").await.unwrap();
    commit_in(&wt, "dl.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-dl"]);
    end_run(&repo, &info.path);
    let reason = format!("spidair run run-dl pid {}", dead_pid());
    run(
        &repo,
        &["worktree", "lock", "--reason", &reason, info.path.to_str().unwrap()],
    );
    let report = prune(&repo, 7, SystemTime::now());
    assert_eq!(report.errors, Vec::<String>::new(), "{report:?}");
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert!(report.removed[0].reason.starts_with("merged into main"), "{report:?}");
    assert!(!info.path.exists());
    assert!(!branch_exists(&repo, "subagent/run-dl"));
    assert!(repo.join("dl.txt").is_file());
}

#[tokio::test]
async fn dead_pid_lock_on_unmerged_worktree_is_unlocked_then_kept() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-dk").await.unwrap();
    commit_in(&wt, "dk.txt");
    end_run(&repo, &info.path);
    let reason = format!("spidair run run-dk pid {}", dead_pid());
    run(
        &repo,
        &["worktree", "lock", "--reason", &reason, info.path.to_str().unwrap()],
    );
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "1 commit(s) not in main");
    let list = run(&repo, &["worktree", "list", "--porcelain"]);
    assert!(!list.contains("locked"), "the stale lock is cleared: {list}");
}

#[tokio::test]
async fn only_a_top_level_process_prunes_at_startup() {
    let (_tmp, repo) = repo();
    let (info, wt) = create(&repo, "run-t").await.unwrap();
    end_run(&repo, &info.path);
    commit_in(&wt, "t.txt");
    run(&repo, &["merge", "--ff-only", "-q", "subagent/run-t"]);
    prune_at_depth(&repo, 1, 7);
    assert!(info.path.is_dir(), "a child prunes nothing");
    prune_at_depth(&repo, 0, 7);
    assert!(!info.path.exists(), "the merged worktree is removed");
}

/// Somebody's own worktree on a `subagent/` branch is not one the engine made: those are in a folder of the run's id.
#[tokio::test]
async fn a_subagent_branch_in_a_folder_of_another_name_is_left_alone() {
    let (tmp, repo) = repo();
    let other = tmp.path().join("mine");
    run(
        &repo,
        &["worktree", "add", "-q", "-b", "subagent/run-o", other.to_str().unwrap()],
    );
    assert_eq!(prune(&repo, 7, days(30)), Report::default());
    assert!(other.is_dir());
}

/// The folder lost its `.git` file: git calls the worktree prunable, and what is still in the folder is kept.
#[tokio::test]
async fn a_worktree_git_calls_prunable_is_kept() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-g").await.unwrap();
    end_run(&repo, &info.path);
    std::fs::remove_file(info.path.join(".git")).unwrap();
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "folder missing (git worktree prune)");
    assert!(info.path.join("f.txt").is_file());
}

/// The folder is gone and a dead run's lock is still there: git does not call a locked worktree prunable.
#[tokio::test]
async fn a_missing_worktree_with_a_stale_lock_is_reported_as_missing() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-n").await.unwrap();
    end_run(&repo, &info.path);
    let reason = format!("spidair run run-n pid {}", dead_pid());
    run(
        &repo,
        &["worktree", "lock", "--reason", &reason, info.path.to_str().unwrap()],
    );
    std::fs::remove_dir_all(&info.path).unwrap();
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "folder missing (git worktree prune)");
}

#[tokio::test]
async fn a_worktree_whose_base_branch_was_deleted_is_judged_against_the_main_checkout() {
    let (_tmp, repo) = repo();
    run(&repo, &["checkout", "-q", "-b", "topic"]);
    let (info, _wt) = create(&repo, "run-b").await.unwrap();
    end_run(&repo, &info.path);
    run(&repo, &["checkout", "-q", "main"]);
    run(&repo, &["branch", "-q", "-D", "topic"]);
    let report = prune(&repo, 7, days(30));
    assert_eq!(report.removed.len(), 1, "{report:?}");
    assert!(
        report.removed[0]
            .reason
            .starts_with("clean, nothing outside main, idle "),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_worktree_is_kept_for_all_of_its_retain_days() {
    let (_tmp, repo) = repo();
    let (info, _wt) = create(&repo, "run-w").await.unwrap();
    end_run(&repo, &info.path);
    let report = prune(&repo, 7, days(6));
    assert_eq!(report.removed, Vec::new(), "{report:?}");
    assert_eq!(report.kept[0].reason, "not merged into main; younger than 7 day(s)");
    let report = prune(&repo, 7, days(8));
    assert_eq!(report.removed.len(), 1, "{report:?}");
}

/// What git itself would delete without a word: a file its ignore rules hide. And a change to a tracked file.
#[tokio::test]
async fn ignored_and_changed_tracked_files_keep_the_worktree() {
    for (id, file) in [("run-i", "secret.local"), ("run-t", "kept.txt")] {
        let (_tmp, repo) = repo();
        std::fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
        std::fs::write(repo.join("kept.txt"), "committed").unwrap();
        run(&repo, &["add", ".gitignore", "kept.txt"]);
        run(&repo, &["commit", "-qm", "base files"]);
        let (info, wt) = create(&repo, id).await.unwrap();
        end_run(&repo, &info.path);
        std::fs::write(wt.join(file), "work").unwrap();
        let report = prune(&repo, 7, days(30));
        assert_eq!(report.removed, Vec::new(), "{id}: {report:?}");
        assert_eq!(
            report.kept[0].reason, "1 uncommitted, untracked or ignored change(s)",
            "{id}"
        );
        assert_eq!(std::fs::read_to_string(info.path.join(file)).unwrap(), "work", "{id}");
    }
}
