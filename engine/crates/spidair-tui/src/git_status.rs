//! Git branch and dirty count of the working directory, for the prompt frame.
//!
//! Mirrors the Node status line (`extensions/status-line`, `refreshGit`): `git rev-parse --abbrev-ref HEAD`, then
//! `git --no-optional-locks status --porcelain` on success. Each git call has a 2 s timeout; any failure reads as
//! "no branch, nothing dirty". [`GitWatch`] runs the reads on a background thread, so the UI thread never runs git.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// Upper bound for each git call.
const TIMEOUT: Duration = Duration::from_secs(2);
/// How often a running child is checked for exit.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Branch and number of changed paths of a working directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    /// Branch name, `HEAD` when detached; `None` outside a repository or when git failed.
    pub branch: Option<String>,
    /// Number of entries in `git status --porcelain`.
    pub dirty: usize,
}

/// Reads the git status of `cwd`. Blocks for up to two git calls (2 s each).
#[must_use]
pub fn read(cwd: &Path) -> GitStatus {
    let Some(head) = run("git", &["rev-parse", "--abbrev-ref", "HEAD"], cwd, TIMEOUT) else {
        return GitStatus::default();
    };
    // --no-optional-locks: a read-only status must not take .git/index.lock.
    let dirty =
        run("git", &["--no-optional-locks", "status", "--porcelain"], cwd, TIMEOUT).map_or(0, |out| count_dirty(&out));
    GitStatus {
        branch: parse_branch(&head),
        dirty,
    }
}

/// The branch from `git rev-parse --abbrev-ref HEAD` output; `None` when empty.
#[must_use]
pub fn parse_branch(stdout: &str) -> Option<String> {
    let branch = stdout.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

/// Number of non-empty lines of `git status --porcelain` output.
#[must_use]
pub fn count_dirty(porcelain: &str) -> usize {
    porcelain.lines().filter(|line| !line.trim().is_empty()).count()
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
fn run(program: &str, args: &[&str], cwd: &Path, timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Drain stdout on its own thread so a large output cannot fill the pipe and stall the child.
    let (out_tx, out_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = out_tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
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
                let _ = child.kill();
                let _ = child.wait();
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
        let started = Instant::now();
        let out = run("sleep", &["5"], Path::new("."), Duration::from_millis(100));
        assert_eq!(out, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn runner_returns_stdout_of_a_successful_child() {
        let out = run("git", &["--version"], Path::new("."), TIMEOUT);
        assert!(out.is_some_and(|s| s.starts_with("git version")));
    }

    #[test]
    fn runner_returns_none_for_a_failing_child() {
        assert_eq!(run("git", &["no-such-subcommand-xyz"], Path::new("."), TIMEOUT), None);
    }
}
