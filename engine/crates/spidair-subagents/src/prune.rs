//! Removes finished subagent worktrees (the ones [`crate::worktree::create`] made) at startup.
//!
//! A worktree on `subagent/<id>` is removed only when it is clean (no modified, untracked or ignored files), it has no
//! commit outside its base, and one of these holds:
//! - its branch had commits of its own and they are all in the base (merged), or
//! - it has been idle for `worktreeRetainDays` (0 = never by age).
//!
//! A worktree whose run is still going is locked by git (`git worktree lock`, reason `spidair run <id> pid <pid>`): it is
//! kept while that pid is alive. A lock whose pid is dead is stale; it is cleared and the worktree is judged as usual.
//!
//! The base is the branch the run was created from (recorded at creation). A worktree made before the record existed
//! falls back to `origin/HEAD`, then to the main checkout's branch. Anything else is kept and listed in the [`Report`].
//! Removal is `git worktree remove` (no `--force`) and then `git branch -d`, so git refuses what we did not check.
//!
//! The Node harness removes merged clean `pi-subagents/` worktrees (`lib/subagents/worktrees.mjs`, `sweepMergedWorktrees`)
//! but has no age rule; the age rule here is the engine's own.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use spidair_types::log_line;

use crate::model::{Error, Result};
use crate::platform::pid_alive;
use crate::worktree::{BASE_KEY, FORK_KEY, GIT_ENV, lock_pid};

/// Branch prefix of the worktrees this module may remove.
const BRANCH_PREFIX: &str = "subagent/";
const DAY: Duration = Duration::from_hours(24);

/// One worktree the pruning looked at: its path, its branch and why it was removed or kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The worktree folder.
    pub path: PathBuf,
    /// Its branch, `subagent/<id>`.
    pub branch: String,
    /// Why it was removed or kept.
    pub reason: String,
}

/// What a [`prune`] did. `errors` are failures that were skipped; the agent goes on.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Worktrees removed (and their branches, unless `errors` says otherwise).
    pub removed: Vec<Entry>,
    /// Subagent worktrees kept, with the reason.
    pub kept: Vec<Entry>,
    /// Failures that were skipped.
    pub errors: Vec<String>,
}

/// A linked worktree from `git worktree list --porcelain`.
#[derive(Debug)]
struct Wt {
    path: PathBuf,
    branch: Option<String>,
    /// The lock reason when git holds a lock on the worktree (empty when the lock has none); `None` when unlocked.
    locked: Option<String>,
    prunable: bool,
    bare: bool,
}

enum Verdict {
    Remove(String),
    Keep(String),
}

/// Runs `git -C <dir> <args>` and returns the raw output (the caller reads the exit status). Optional locks are off, so
/// `status` never rewrites the index: that write would reset the idle time the age rule reads (as in Node's `git()`).
fn git_raw(dir: &Path, args: &[&str]) -> std::io::Result<Output> {
    let mut command = Command::new("git");
    for var in GIT_ENV {
        command.env_remove(var);
    }
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.arg("-C").arg(dir).args(args).output()
}

/// Runs git and returns stdout; a failure becomes [`Error::Git`] with the command and its stderr.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let cmd = format!("git {}", args.join(" "));
    let out = git_raw(dir, args).map_err(|e| Error::Git(format!("{cmd}: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Git(format!("{cmd}: {}", stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The trimmed value of a git config key, or `None` when it is not set.
fn config(dir: &Path, key: &str) -> Option<String> {
    git(dir, &["config", "--get", key])
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Prunes the subagent worktrees of the repository containing `cwd`, judging their age at `now`.
///
/// Never fails: a problem is recorded in [`Report::errors`] and the worktree it concerns is kept. A `cwd` outside any
/// repository gives an empty report. The worktree `cwd` is in (or is) is always kept.
pub fn prune(cwd: &Path, retain_days: u32, now: SystemTime) -> Report {
    let mut report = Report::default();
    if git(cwd, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return report;
    }
    match worktrees(cwd) {
        Ok(list) => prune_list(&list, cwd, retain_days, now, &mut report),
        Err(e) => report.errors.push(e.to_string()),
    }
    report
}

/// Prunes at process startup: runs [`prune`] on the time now and prints each error on stderr (stdout is the protocol).
pub fn prune_at_startup(cwd: &Path, retain_days: u32) {
    for e in &prune(cwd, retain_days, SystemTime::now()).errors {
        log_line(&format!("worktree prune: {e}"));
    }
}

/// [`prune_at_startup`] for a process at spawn depth `depth`: only a top-level process (depth 0) prunes.
pub fn prune_at_depth(cwd: &Path, depth: u32, retain_days: u32) {
    if depth == 0 {
        prune_at_startup(cwd, retain_days);
    }
}

fn prune_list(list: &[Wt], cwd: &Path, retain_days: u32, now: SystemTime, report: &mut Report) {
    let Some(main) = list.first().filter(|m| !m.bare) else {
        return;
    };
    let here = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for wt in list.iter().skip(1) {
        let Some(branch) = wt.branch.as_deref().filter(|b| is_managed(b, &wt.path)) else {
            continue;
        };
        let entry = |reason: String| Entry {
            path: wt.path.clone(),
            branch: branch.to_owned(),
            reason,
        };
        if is_here(wt, &here) {
            report.kept.push(entry("this process runs in it".into()));
            continue;
        }
        match live_lock(&main.path, wt) {
            Ok(Some(reason)) => {
                report.kept.push(entry(reason));
                continue;
            }
            Ok(None) => {}
            Err(e) => {
                report.kept.push(entry(format!("check failed: {e}")));
                continue;
            }
        }
        match judge(&main.path, wt, branch, retain_days, now) {
            Ok(Verdict::Keep(reason)) => report.kept.push(entry(reason)),
            Ok(Verdict::Remove(reason)) => match remove(&main.path, &wt.path, branch) {
                Ok(branch_err) => {
                    report.errors.extend(branch_err);
                    report.removed.push(entry(reason));
                }
                Err(e) => report.errors.push(format!("{}: {e}", wt.path.display())),
            },
            Err(e) => report.kept.push(entry(format!("check failed: {e}"))),
        }
    }
}

/// Whether the canonical folder `here` is inside the worktree.
fn is_here(wt: &Wt, here: &Path) -> bool {
    let real = std::fs::canonicalize(&wt.path).unwrap_or_else(|_| wt.path.clone());
    here.starts_with(&real)
}

/// Whether git's lock on `wt` holds it. A lock whose reason names a live pid keeps the worktree (`Some(reason)`). A
/// lock whose pid is dead is stale: git unlocks it here and the worktree is judged as usual (`None`). A lock with no
/// spidair pid is not ours to judge, so it keeps the worktree.
fn live_lock(main: &Path, wt: &Wt) -> Result<Option<String>> {
    let Some(reason) = wt.locked.as_deref() else {
        return Ok(None);
    };
    match lock_pid(reason) {
        Some(pid) if pid_alive(pid) => Ok(Some(format!("locked by a live run (pid {pid})"))),
        Some(_) => {
            let path_arg = wt.path.to_string_lossy();
            git(main, &["worktree", "unlock", &path_arg])?;
            Ok(None)
        }
        None => Ok(Some("locked by git (no spidair pid)".into())),
    }
}

/// A worktree this module owns: a `subagent/<id>` branch in a folder named `<id>`, as [`crate::worktree::create`] makes.
fn is_managed(branch: &str, path: &Path) -> bool {
    let id = branch.strip_prefix(BRANCH_PREFIX);
    id.is_some_and(|id| !id.is_empty() && path.file_name().is_some_and(|name| name == id))
}

fn worktrees(dir: &Path) -> Result<Vec<Wt>> {
    let text = git(dir, &["worktree", "list", "--porcelain"])?;
    let mut out: Vec<Wt> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.push(Wt {
                path: PathBuf::from(path),
                branch: None,
                locked: None,
                prunable: false,
                bare: false,
            });
        } else if let Some(cur) = out.last_mut() {
            if let Some(b) = line.strip_prefix("branch ") {
                cur.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
            } else if line == "bare" {
                cur.bare = true;
            } else if line == "locked" || line.starts_with("locked ") {
                cur.locked = Some(line.strip_prefix("locked ").unwrap_or("").to_owned());
            } else if line == "prunable" || line.starts_with("prunable ") {
                cur.prunable = true;
            }
        }
    }
    Ok(out)
}

/// The base a run's branch is judged against: the recorded base branch, else `origin/HEAD`, else the main checkout's
/// branch. The first one that resolves to a commit; `None` when none does.
fn base_ref(main: &Path, branch: &str) -> Option<String> {
    let recorded = config(main, &format!("branch.{branch}.{BASE_KEY}"));
    let default = git(
        main,
        &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"],
    )
    .ok();
    let current = git(main, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
    let candidates = [
        recorded,
        default.map(|d| d.trim().to_owned()),
        current.map(|c| c.trim().to_owned()),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|r| !r.is_empty() && git(main, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).is_ok())
}

/// Decides one worktree. `Err` means a check could not run; the caller keeps the worktree.
fn judge(main: &Path, wt: &Wt, branch: &str, retain_days: u32, now: SystemTime) -> Result<Verdict> {
    if wt.prunable || !wt.path.is_dir() {
        return Ok(Verdict::Keep("folder missing (git worktree prune)".into()));
    }
    let gitdir = PathBuf::from(git(&wt.path, &["rev-parse", "--git-dir"])?.trim());
    let gitdir = wt.path.join(gitdir);
    if gitdir.join("index.lock").exists() {
        return Ok(Verdict::Keep("git index is locked".into()));
    }
    let status = git(&wt.path, &["status", "--porcelain", "--ignored"])?;
    let changes = status.lines().filter(|l| !l.is_empty()).count();
    if changes > 0 {
        return Ok(Verdict::Keep(format!(
            "{changes} uncommitted, untracked or ignored change(s)"
        )));
    }
    let Some(base) = base_ref(main, branch) else {
        return Ok(Verdict::Keep("no base branch to judge against".into()));
    };
    let ahead: u64 = git(main, &["rev-list", "--count", &format!("{base}..refs/heads/{branch}")])?
        .trim()
        .parse()
        .map_err(|e| Error::Git(format!("rev-list count: {e}")))?;
    if ahead > 0 {
        return Ok(Verdict::Keep(format!("{ahead} commit(s) not in {base}")));
    }
    let fork = config(main, &format!("branch.{branch}.{FORK_KEY}"));
    let tip = git(main, &["rev-parse", &format!("refs/heads/{branch}")])?;
    if fork.is_some_and(|f| f != tip.trim()) {
        return Ok(Verdict::Remove(format!("merged into {base}")));
    }
    let idle = now.duration_since(last_activity(&wt.path, &gitdir)).unwrap_or_default();
    if retain_days > 0 && idle >= DAY * retain_days {
        return Ok(Verdict::Remove(format!(
            "clean, nothing outside {base}, idle {} day(s)",
            idle.as_secs() / 86_400
        )));
    }
    Ok(Verdict::Keep(if retain_days == 0 {
        format!("not merged into {base} (age rule off)")
    } else {
        format!("not merged into {base}; younger than {retain_days} day(s)")
    }))
}

/// The newest modification time of the worktree folder and its git index and HEAD.
fn last_activity(path: &Path, gitdir: &Path) -> SystemTime {
    [path.to_path_buf(), gitdir.join("index"), gitdir.join("HEAD")]
        .iter()
        .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// `git worktree remove` (no `--force`), then `git branch -d`. Returns the branch error when only the branch was kept.
fn remove(main: &Path, path: &Path, branch: &str) -> Result<Option<String>> {
    let path_arg = path.to_string_lossy();
    git(main, &["worktree", "remove", &path_arg])?;
    Ok(git(main, &["branch", "-d", branch])
        .err()
        .map(|e| format!("{branch} kept: {e}")))
}
