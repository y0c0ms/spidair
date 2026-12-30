//! Git branch and changed-file counts of the working directory, for the prompt frame.
//!
//! Mirrors the Node status line (`extensions/status-line`, `refreshGit`): `git rev-parse --abbrev-ref HEAD`, then
//! `git --no-optional-locks status --porcelain` on success. Each git call has a 2 s timeout; any failure reads as
//! "no branch, nothing changed". The same `status` output gives the three counts of the prompt frame: changed (`~`,
//! modified, renamed or conflicted), added (`+`, untracked or staged-new) and deleted (`-`). Each file counts once.
//! [`GitWatch`] runs the reads on a background thread, so the UI thread never runs git. [`RepoStamp`] reads the files a
//! commit or a branch change moves, so the prompt starts git only when one of them changed (see `app/prompt.rs`).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use spidair_types::startup_steps::behind;

use crate::git_child;

/// Upper bound for each git call.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How often a running child is checked for exit.
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// The name of the git program on this platform.
const GIT_NAME: &str = if cfg!(windows) { "git.exe" } else { "git" };

/// The git program, found once on PATH. A spawn by bare name probes every PATH folder before the one with git, and each
/// probe that misses is a failed exec (90 a minute on an idle session before this, 2026-12-20); the full path is kept.
/// Falls back to the bare name when no folder has git, so the spawn reports the error as before.
fn git_program() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(|| find_on_path(GIT_NAME).unwrap_or_else(|| PathBuf::from(GIT_NAME)))
}

/// The first file called `name` in a PATH folder.
fn find_on_path(name: &str) -> Option<PathBuf> {
    spidair_types::path_dirs()
        .iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Branch and counts of changed, added and deleted paths of a working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    /// Branch name, `HEAD` when detached; `None` outside a repository or when git failed.
    pub branch: Option<String>,
    /// Files changed against `HEAD` or the index: modified, renamed, copied or conflicted (`~`).
    pub changed: usize,
    /// New files: untracked or staged-new (`+`).
    pub added: usize,
    /// Files gone from the worktree or the index (`-`).
    pub deleted: usize,
}

/// How the entries of `git status --porcelain` split by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GitCounts {
    /// Modified, renamed, copied or conflicted files (`~`).
    pub changed: usize,
    /// Untracked or staged-new files (`+`).
    pub added: usize,
    /// Deleted files (`-`).
    pub deleted: usize,
}

impl GitCounts {
    /// All entries counted once.
    #[must_use]
    pub fn total(self) -> usize {
        self.changed + self.added + self.deleted
    }
}

/// The modification times of the files a read of the status depends on on a repository: `HEAD`, the index, the packed
/// refs and the file of the branch `HEAD` names. A commit, a branch change, a stage or an unstage moves one of them.
/// Edits to working files do not move any (the changed counts of such an edit come at the prompt's fallback read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStamp(Vec<(PathBuf, Option<SystemTime>)>);

impl RepoStamp {
    /// The stamp of the repository `cwd` is in, read from the files on disk (no process starts). `None` outside a
    /// repository.
    #[must_use]
    pub fn of(cwd: &Path) -> Option<Self> {
        let git_dir = find_git_dir(cwd)?;
        let common = common_dir(&git_dir);
        let head_path = git_dir.join("HEAD");
        let head = fs::read_to_string(&head_path).unwrap_or_default();
        let mut paths = vec![head_path, git_dir.join("index"), common.join("packed-refs")];
        if let Some(branch) = head.trim().strip_prefix("ref: ") {
            paths.push(common.join(branch));
        }
        Some(Self(
            paths
                .into_iter()
                .map(|path| {
                    let modified = fs::metadata(&path).and_then(|meta| meta.modified()).ok();
                    (path, modified)
                })
                .collect(),
        ))
    }
}

/// How long the screen's thread waits for a stamp. A repository on this machine answers in that time.
const GLANCE: Duration = Duration::from_millis(50);

/// The stamps the screen's thread asks for, read on a thread. The files of a repository can be on a network drive that is not
/// connected (the folder of a worktree is here, its repository there), and a read of them then never ends.
#[derive(Debug, Default)]
pub struct StampWatch {
    /// The read that has not answered, and the folder it is for.
    owed: Option<(PathBuf, Receiver<Option<RepoStamp>>)>,
}

impl StampWatch {
    /// The stamp of the repository `cwd` is in (see [`RepoStamp::of`]). Pending while it has not answered: the read goes on, and
    /// the next call takes its answer without waiting for it.
    pub fn look(&mut self, cwd: &Path) -> Poll<Option<RepoStamp>> {
        self.look_with(cwd, RepoStamp::of)
    }

    fn look_with(&mut self, cwd: &Path, read: fn(&Path) -> Option<RepoStamp>) -> Poll<Option<RepoStamp>> {
        let owed = self.owed.take().filter(|(of, _)| of == cwd);
        let wait = if owed.is_some() { Duration::ZERO } else { GLANCE };
        let (cwd, answer) = owed.unwrap_or_else(|| {
            let (tx, rx) = mpsc::channel();
            let (cwd, folder) = (cwd.to_path_buf(), cwd.to_path_buf());
            let look = move || {
                let _step = behind(format!("the git repository of {}", folder.display()));
                tx.send(read(&folder)).ok();
            };
            // Without a thread there is no answer now, and the next look asks again.
            thread::Builder::new().name("spidair-git-stamp".into()).spawn(look).ok();
            (cwd, rx)
        });
        match answer.recv_timeout(wait) {
            Ok(stamp) => Poll::Ready(stamp),
            Err(RecvTimeoutError::Timeout) => {
                self.owed = Some((cwd, answer));
                Poll::Pending
            }
            Err(RecvTimeoutError::Disconnected) => Poll::Pending,
        }
    }
}

/// The `.git` directory of the repository `cwd` is in: a folder, or a file that names one (a worktree or a submodule,
/// `gitdir: <path>`), searched from `cwd` up.
fn find_git_dir(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        let text = fs::read_to_string(&dot_git).ok()?;
        let target = text.lines().find_map(|line| line.strip_prefix("gitdir: "))?.trim();
        Some(dir.join(target))
    })
}

/// The directory of the shared refs and packed refs: the `commondir` a worktree names, else the git directory itself.
fn common_dir(git_dir: &Path) -> PathBuf {
    fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map_or_else(|| git_dir.to_path_buf(), |relative| git_dir.join(relative.trim()))
}

/// Reads the git status of `cwd`. Blocks for up to two git calls (2 s each).
#[must_use]
pub fn read(cwd: &Path) -> GitStatus {
    let Some(head) = run(git_program(), &["rev-parse", "--abbrev-ref", "HEAD"], cwd, TIMEOUT) else {
        return GitStatus::default();
    };
    // --no-optional-locks: a read-only status must not take .git/index.lock.
    let counts = run(
        git_program(),
        &["--no-optional-locks", "status", "--porcelain"],
        cwd,
        TIMEOUT,
    )
    .map_or_else(GitCounts::default, |out| parse_counts(&out));
    GitStatus {
        branch: parse_branch(&head),
        changed: counts.changed,
        added: counts.added,
        deleted: counts.deleted,
    }
}

/// The branch from `git rev-parse --abbrev-ref HEAD` output; `None` when empty.
#[must_use]
pub fn parse_branch(stdout: &str) -> Option<String> {
    let branch = stdout.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

/// Number of non-empty lines of `git status --porcelain` output (all files, changed, added and deleted together).
#[must_use]
pub fn count_dirty(porcelain: &str) -> usize {
    parse_counts(porcelain).total()
}

/// Counts the entries of `git status --porcelain` by kind.
///
/// Each non-empty line is one file (`XY path`, a rename on one line), so a file that is both staged and changed again
/// counts once. `??` is added; a staged-new `A` or copy `C` is added; a staged delete `D` or worktree delete is
/// deleted; a rename `R` and a merge conflict (`UU`, `AA`, `DD`, `AU`, `UA`, `DU`, `UD`) count as changed.
#[must_use]
pub fn parse_counts(porcelain: &str) -> GitCounts {
    let mut counts = GitCounts::default();
    for line in porcelain.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let [x, y, ..] = line.as_bytes() else {
            continue;
        };
        match kind_of(*x, *y) {
            CountKind::Changed => counts.changed += 1,
            CountKind::Added => counts.added += 1,
            CountKind::Deleted => counts.deleted += 1,
        }
    }
    counts
}

/// The kind a porcelain `XY` pair counts as.
enum CountKind {
    Changed,
    Added,
    Deleted,
}

/// Classifies one porcelain `XY` pair. Conflicts count as changed (`~`): the file is not new and not gone, it holds
/// a conflict to resolve. A rename counts as changed; a delete wins over a staged add that was deleted again (`AD`).
fn kind_of(x: u8, y: u8) -> CountKind {
    if x == b'?' && y == b'?' {
        CountKind::Added
    } else if is_conflict(x, y) {
        CountKind::Changed
    } else if x == b'D' || y == b'D' {
        CountKind::Deleted
    } else if x == b'A' || y == b'A' || x == b'C' || y == b'C' {
        CountKind::Added
    } else {
        // Modified and renamed files fall here.
        CountKind::Changed
    }
}

/// An unmerged pair: `U` on either side, both added or both deleted.
fn is_conflict(x: u8, y: u8) -> bool {
    x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D')
}

/// Runs git reads on background threads and hands out the results without blocking.
pub struct GitWatch {
    results_tx: Sender<GitStatus>,
    results_rx: Receiver<GitStatus>,
    in_flight: bool,
    pending: Option<PathBuf>,
}

impl Default for GitWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl GitWatch {
    /// A watcher with no read in flight.
    #[must_use]
    pub fn new() -> Self {
        let (results_tx, results_rx) = mpsc::channel();
        Self {
            results_tx,
            results_rx,
            in_flight: false,
            pending: None,
        }
    }

    /// Asks for a status of `cwd`. Starts a read now, or, while one is in flight, runs the newest `cwd` after it.
    pub fn request(&mut self, cwd: PathBuf) {
        if self.in_flight {
            self.pending = Some(cwd);
        } else {
            self.start(cwd);
        }
    }

    /// True while a read is in flight: the owner should poll again soon.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.in_flight
    }

    /// The latest status that finished since the last poll, if any. Starts the queued read, if one waits.
    pub fn poll(&mut self) -> Option<GitStatus> {
        let mut latest = None;
        while let Ok(status) = self.results_rx.try_recv() {
            self.in_flight = false;
            latest = Some(status);
        }
        if latest.is_some()
            && let Some(cwd) = self.pending.take()
        {
            self.start(cwd);
        }
        latest
    }

    fn start(&mut self, cwd: PathBuf) {
        self.in_flight = true;
        let tx = self.results_tx.clone();
        thread::spawn(move || {
            // The receiver lives in the watcher; if it is gone, nobody wants the result.
            let _ = tx.send(read(&cwd));
        });
    }
}

/// Runs `program args` in `cwd` and returns its stdout when it exits 0 within `timeout`.
/// On timeout the child is killed and waited for; no other process is touched.
fn run(program: &Path, args: &[&str], cwd: &Path, timeout: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let child = git_child::spawn(&mut command).ok()?;
    let mut stdout = git_child::lock(&child).stdout.take()?;
    // Drain stdout on its own thread so a large output cannot fill the pipe and stall the child.
    let (out_tx, out_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = out_tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        let looked = git_child::lock(&child).try_wait();
        match looked {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                let buf = out_rx.recv_timeout(remaining).ok()?;
                return Some(String::from_utf8_lossy(&buf).into_owned());
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            _ => {
                git_child::end(&child);
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn runner_kills_a_child_that_outlives_the_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let started = Instant::now();
        // The child leaves its process id, then becomes the sleep that outlives the timeout.
        let script = "echo $$ > pid; exec sleep 5";
        let out = run(Path::new("sh"), &["-c", script], dir.path(), Duration::from_millis(500));
        assert_eq!(out, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        // `run` reaps what it kills, so the process is gone when it returns.
        let pid = fs::read_to_string(dir.path().join("pid")).expect("the child's pid");
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .expect("kill runs");
        assert!(!alive.success(), "the child {} still runs", pid.trim());
    }

    #[test]
    fn runner_returns_stdout_of_a_successful_child() {
        let out = run(git_program(), &["--version"], Path::new("."), TIMEOUT);
        assert!(out.is_some_and(|s| s.starts_with("git version")));
    }

    #[test]
    fn runner_returns_none_for_a_failing_child() {
        assert_eq!(
            run(git_program(), &["no-such-subcommand-xyz"], Path::new("."), TIMEOUT),
            None
        );
    }

    /// A read that never ends holds nobody: one thread waits for it, however often the stamp is asked for.
    #[test]
    fn a_repository_that_does_not_answer_is_asked_once_and_holds_nobody() {
        static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dead = |cwd: &Path| {
            READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while cwd.starts_with("/mnt/share") {
                thread::park();
            }
            None
        };
        let mut watch = StampWatch::default();
        let begun = Instant::now();
        for _ in 0..100 {
            assert_eq!(
                watch.look_with(Path::new("/mnt/share"), dead),
                Poll::Pending,
                "no answer yet"
            );
        }
        assert!(begun.elapsed() < Duration::from_secs(2), "{:?}", begun.elapsed());
        assert_eq!(READS.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Another folder is another question.
        let deadline = begun + Duration::from_secs(10);
        while watch.look_with(Path::new("/work"), dead) != Poll::Ready(None) {
            assert!(Instant::now() < deadline, "the other folder answers");
        }
    }

    /// A repository with one commit, in a fresh folder that lives while the returned directory does.
    fn repo_with_commit() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init", "-q"]);
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "first"]);
        dir
    }

    fn git(cwd: &Path, args: &[&str]) {
        let status = Command::new(git_program())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn an_unchanged_repository_has_the_same_stamp() {
        let dir = repo_with_commit();
        let before = RepoStamp::of(dir.path());
        assert!(before.is_some(), "a repository has a stamp");
        assert_eq!(RepoStamp::of(dir.path()), before);
    }

    #[test]
    fn a_commit_changes_the_stamp() {
        let dir = repo_with_commit();
        let before = RepoStamp::of(dir.path());
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "second"]);
        assert_ne!(RepoStamp::of(dir.path()), before);
    }

    #[test]
    fn a_subfolder_has_the_stamp_of_the_repository_above_it() {
        let dir = repo_with_commit();
        let sub = dir.path().join("src");
        fs::create_dir_all(&sub).expect("mkdir");
        assert_eq!(RepoStamp::of(&sub), RepoStamp::of(dir.path()));
    }

    #[test]
    fn a_folder_outside_any_repository_has_no_stamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(RepoStamp::of(dir.path()), None);
    }

    #[test]
    fn git_is_resolved_once_to_a_full_path_when_it_is_on_path() {
        let found = git_program();
        // These tests run git, so it is on PATH.
        assert!(found.is_absolute(), "{found:?}");
    }
}
