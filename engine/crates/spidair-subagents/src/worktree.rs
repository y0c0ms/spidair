//! Optional git worktree per child.
//!
//! A child that should not touch the parent's checkout gets its own worktree on a fresh branch
//! `subagent/<run id>`, next to the repository in `<parent of top>/.<top name>-subagents/<run id>`. The base branch and
//! the fork commit are recorded in the repository config (see [`create`]); [`crate::prune`] removes finished worktrees.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::model::{Error, Result, WorktreeInfo};

/// Lines of `git log` and `git status` shown in a [`summary`] before the rest is counted.
const MAX_LINES: usize = 20;

/// Variables that would override `-C` (git hooks set them); git must find the repository from the directory alone.
pub(crate) const GIT_ENV: [&str; 3] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"];

/// Runs `git -C <dir> <args>` and returns stdout; a failure becomes [`Error::Git`] with the command and its stderr.
async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let cmd = format!("git {}", args.join(" "));
    let mut command = Command::new("git");
    for var in GIT_ENV {
        command.env_remove(var);
    }
    let out = command
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|e| Error::Git(format!("{cmd}: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Git(format!("{cmd}: {}", stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Config key (in the branch section) with the branch the run was created from; read by the pruning.
pub(crate) const BASE_KEY: &str = "spidairBase";
/// Config key (in the branch section) with the commit the run's branch was forked at.
pub(crate) const FORK_KEY: &str = "spidairFork";

/// Prefix of the git lock reason on a run's worktree: `spidair run <run id> pid <pid>`.
const LOCK_PREFIX: &str = "spidair run";

/// The pid a worktree lock reason names (`spidair run <id> pid <pid>`), or `None` for any other reason.
pub(crate) fn lock_pid(reason: &str) -> Option<u32> {
    let rest = reason.strip_prefix(LOCK_PREFIX)?;
    let (_, pid) = rest.rsplit_once(" pid ")?;
    pid.trim().parse().ok()
}

/// Locks the worktree at `path` with git's own lock, naming run `run_id` and this process's pid. Pruning skips a
/// locked worktree while that pid lives; `git worktree remove` without `--force` refuses it too.
async fn lock(top: &Path, path: &Path, run_id: &str) -> Result<()> {
    let reason = format!("{LOCK_PREFIX} {run_id} pid {}", std::process::id());
    let path_arg = path.to_string_lossy();
    git(top, &["worktree", "lock", "--reason", &reason, &path_arg]).await?;
    Ok(())
}

/// Removes the lock of a run's worktree when the run ends, so pruning judges it by the normal rules. Git refuses an
/// unlock of a worktree that is not locked; the caller ignores that.
pub(crate) async fn unlock(info: &WorktreeInfo) -> Result<()> {
    let path_arg = info.path.to_string_lossy();
    git(&info.path, &["worktree", "unlock", &path_arg]).await?;
    Ok(())
}

/// Locks the worktree of a run that works again (a reply revived it) for this process, as [`create`] did. A lock left by a
/// process that died while the run worked names its pid, so it is replaced.
pub(crate) async fn relock(info: &WorktreeInfo, run_id: &str) -> Result<()> {
    let _ = unlock(info).await;
    lock(&info.path, &info.path, run_id).await
}

/// Creates a worktree for run `run_id` from the HEAD of the repository containing `cwd`.
///
/// The base branch (when HEAD is on one) and the fork commit are recorded in the branch's config section, so that
/// pruning knows what the run was created from. The worktree is locked for this process until [`unlock`]. Returns the
/// worktree info and the child's working directory: the worktree joined with `cwd` relative to the repository top, so a
/// child started from a subdirectory lands in the same subdirectory.
pub async fn create(cwd: &Path, run_id: &str) -> Result<(WorktreeInfo, PathBuf)> {
    let top = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).await?.trim());
    let base = git(&top, &["rev-parse", "HEAD"]).await?.trim().to_owned();
    let base_branch = git(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await.ok();
    let name = top
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = top.parent().unwrap_or(&top);
    let path = parent.join(format!(".{name}-subagents")).join(run_id);
    let branch = format!("subagent/{run_id}");
    let path_arg = path.to_string_lossy();
    git(&top, &["worktree", "add", "-b", &branch, &path_arg, "HEAD"]).await?;
    if let Some(name) = base_branch.map(|b| b.trim().to_owned()).filter(|b| !b.is_empty()) {
        let key = format!("branch.{branch}.{BASE_KEY}");
        git(&top, &["config", &key, &name]).await?;
    }
    let fork_key = format!("branch.{branch}.{FORK_KEY}");
    git(&top, &["config", &fork_key, &base]).await?;
    lock(&top, &path, run_id).await?;
    let real_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let real_top = std::fs::canonicalize(&top).unwrap_or_else(|_| top.clone());
    let child_cwd = match real_cwd.strip_prefix(&real_top) {
        Ok(rel) if !rel.as_os_str().is_empty() => path.join(rel),
        _ => path.clone(),
    };
    Ok((WorktreeInfo { path, branch, base }, child_cwd))
}

/// The directory in the worktree `info` that stands for `cwd` in the repository: where [`create`] put the child, and where
/// a revived one works again. The worktree's top when `cwd` was the top, or is not in the worktree.
pub fn dir_in(info: &WorktreeInfo, cwd: &Path) -> PathBuf {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let top = cwd.ancestors().find(|dir| dir.join(".git").exists());
    let inside = top
        .and_then(|top| cwd.strip_prefix(top).ok())
        .map(|rel| info.path.join(rel));
    inside.filter(|dir| dir.is_dir()).unwrap_or_else(|| info.path.clone())
}

/// Describes what a child did in its worktree: commits since the base and uncommitted changes.
///
/// The first line is `worktree <path> (branch <branch>): N commits, M changed files`, followed by the
/// `git log --oneline <base>..HEAD` and `git status --short` lines, each list capped at 20 lines plus
/// `... and K more`.
pub async fn summary(info: &WorktreeInfo) -> Result<String> {
    let range = format!("{}..HEAD", info.base);
    let log = git(&info.path, &["log", "--oneline", &range]).await?;
    let status = git(&info.path, &["status", "--short"]).await?;
    let commits: Vec<&str> = log.lines().filter(|l| !l.is_empty()).collect();
    let changes: Vec<&str> = status.lines().filter(|l| !l.is_empty()).collect();
    let mut out = format!(
        "worktree {} (branch {}): {} commits, {} changed files",
        info.path.display(),
        info.branch,
        commits.len(),
        changes.len()
    );
    push_capped(&mut out, &commits);
    push_capped(&mut out, &changes);
    Ok(out)
}

/// Appends up to [`MAX_LINES`] lines, then `... and K more` for the rest.
fn push_capped(out: &mut String, lines: &[&str]) {
    for line in lines.iter().take(MAX_LINES) {
        out.push('\n');
        out.push_str(line);
    }
    if lines.len() > MAX_LINES {
        // Writing to a String cannot fail.
        let _ = write!(out, "\n... and {} more", lines.len() - MAX_LINES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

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

    /// A repo at `<tmp>/repo` with one commit that tracks `sub/dir/f.txt`.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("sub/dir")).unwrap();
        std::fs::write(repo.join("sub/dir/f.txt"), "x").unwrap();
        run(&repo, &["init", "-q"]);
        run(&repo, &["config", "user.name", "t"]);
        run(&repo, &["config", "user.email", "t@t"]);
        run(&repo, &["config", "commit.gpgsign", "false"]);
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "init"]);
        (tmp, repo)
    }

    fn commit(dir: &Path, file: &str) {
        std::fs::write(dir.join(file), file).unwrap();
        run(dir, &["add", file]);
        run(dir, &["commit", "-qm", &format!("add {file}")]);
    }

    #[tokio::test]
    async fn create_from_top() {
        let (tmp, repo) = repo();
        let (info, cwd) = create(&repo, "run-1").await.unwrap();
        let top = PathBuf::from(run(&repo, &["rev-parse", "--show-toplevel"]).trim());
        let expected = top.parent().unwrap().join(".repo-subagents/run-1");
        assert_eq!(info.path, expected);
        assert_eq!(cwd, expected);
        assert_eq!(info.branch, "subagent/run-1");
        assert_eq!(info.base, run(&repo, &["rev-parse", "HEAD"]).trim());
        assert!(cwd.join("sub/dir/f.txt").is_file());
        assert!(tmp.path().join(".repo-subagents/run-1").is_dir());
        run(&repo, &["rev-parse", "--verify", "refs/heads/subagent/run-1"]);
        assert_eq!(run(&cwd, &["branch", "--show-current"]).trim(), "subagent/run-1");
    }

    #[tokio::test]
    async fn create_from_subdir_maps_cwd() {
        let (_tmp, repo) = repo();
        let (info, cwd) = create(&repo.join("sub/dir"), "run-2").await.unwrap();
        assert_eq!(cwd, info.path.join("sub/dir"));
        assert!(cwd.join("f.txt").is_file());
    }

    #[tokio::test]
    async fn create_twice_fails_with_command_and_stderr() {
        let (_tmp, repo) = repo();
        create(&repo, "run-3").await.unwrap();
        let err = create(&repo, "run-3").await.unwrap_err().to_string();
        assert!(err.starts_with("git: git worktree add -b subagent/run-3"), "{err}");
        assert!(err.contains("already exists"), "{err}");
    }

    #[tokio::test]
    async fn error_outside_repo() {
        // A broken `.git` file stops git's upward search even when the temp dir lies inside another repo.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".git"), "gitdir: /nonexistent\n").unwrap();
        let err = create(tmp.path(), "run-4").await.unwrap_err();
        let Error::Git(msg) = err else { panic!("{err:?}") };
        assert!(msg.starts_with("git rev-parse --show-toplevel: "), "{msg}");
        assert!(msg.contains("fatal: "), "{msg}");
        assert!(!msg.ends_with('\n'));
    }

    #[tokio::test]
    async fn summary_lists_commits_and_changes() {
        let (_tmp, repo) = repo();
        let (info, cwd) = create(&repo, "run-5").await.unwrap();
        let empty = summary(&info).await.unwrap();
        assert_eq!(
            empty,
            format!(
                "worktree {} (branch subagent/run-5): 0 commits, 0 changed files",
                info.path.display()
            )
        );
        commit(&cwd, "a.txt");
        std::fs::write(cwd.join("new.txt"), "n").unwrap();
        std::fs::write(cwd.join("sub/dir/f.txt"), "changed").unwrap();
        let s = summary(&info).await.unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(
            lines[0],
            format!(
                "worktree {} (branch subagent/run-5): 1 commits, 2 changed files",
                info.path.display()
            )
        );
        assert!(lines[1].ends_with(" add a.txt"), "{s}");
        assert_eq!(&lines[2..], [" M sub/dir/f.txt", "?? new.txt"]);
        assert!(!s.contains("more"));
    }

    #[tokio::test]
    async fn summary_caps_long_lists() {
        let (_tmp, repo) = repo();
        let (info, cwd) = create(&repo, "run-6").await.unwrap();
        for i in 0..23 {
            commit(&cwd, &format!("c{i:02}.txt"));
        }
        for i in 0..25 {
            std::fs::write(cwd.join(format!("u{i:02}.txt")), "u").unwrap();
        }
        let s = summary(&info).await.unwrap();
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[0].ends_with(": 23 commits, 25 changed files"), "{s}");
        assert_eq!(lines.len(), 1 + 21 + 21);
        assert!(lines[1].ends_with(" add c22.txt"), "{s}");
        assert_eq!(lines[21], "... and 3 more");
        assert_eq!(lines[22], "?? u00.txt");
        assert_eq!(lines[42], "... and 5 more");
    }

    #[tokio::test]
    async fn summary_fails_for_missing_worktree() {
        let info = WorktreeInfo {
            path: "/nonexistent/wt".into(),
            branch: "b".into(),
            base: "HEAD".into(),
        };
        let err = summary(&info).await.unwrap_err().to_string();
        assert!(err.starts_with("git: git log --oneline HEAD..HEAD: "), "{err}");
    }

    #[test]
    fn lock_reason_names_the_pid() {
        assert_eq!(lock_pid("spidair run abc pid 4242"), Some(4242));
        assert_eq!(lock_pid("spidair run a pid b pid 7"), Some(7));
        assert_eq!(lock_pid("spidair run abc"), None);
        assert_eq!(lock_pid("spidair run abc pid x"), None);
        assert_eq!(lock_pid("someone else pid 7"), None);
        assert_eq!(lock_pid(""), None);
    }

    #[tokio::test]
    async fn creation_locks_and_unlock_releases() {
        let (_tmp, repo) = repo();
        let (info, _cwd) = create(&repo, "run-l").await.unwrap();
        let reason = format!("locked spidair run run-l pid {}", std::process::id());
        let list = run(&repo, &["worktree", "list", "--porcelain"]);
        assert!(list.contains(&reason), "{list}");
        unlock(&info).await.unwrap();
        let list = run(&repo, &["worktree", "list", "--porcelain"]);
        assert!(!list.contains("locked"), "{list}");
        assert!(unlock(&info).await.is_err(), "a second unlock is refused by git");
    }

    #[test]
    fn push_capped_exact_limit_has_no_tail() {
        let lines: Vec<String> = (0..MAX_LINES).map(|i| i.to_string()).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut out = String::new();
        push_capped(&mut out, &refs);
        assert_eq!(out.lines().count(), MAX_LINES + 1);
        assert!(!out.contains("more"));
    }
}
