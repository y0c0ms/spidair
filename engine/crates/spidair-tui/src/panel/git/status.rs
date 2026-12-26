//! The Git tab's reads: the branch, its upstream and ahead/behind, the staged, changed and untracked files with their
//! line counts, the last commit and the commits a push or a pull would move.
//!
//! Nothing here writes: every call is a `git` read in the repository's top directory with the conventions
//! `panel/changes.rs` keeps — `GIT_PAGER=cat`, `-c color.ui=never` and `--no-color` where the command takes it,
//! `-c core.quotepath=off`, `--no-optional-locks` on `status`, and `GIT_DIR`/`GIT_WORK_TREE`/`GIT_INDEX_FILE` dropped
//! from the environment so a hook's variables cannot point git at another repository. Each call gives up after
//! [`TIMEOUT`]: a read never blocks the caller (the view runs these on a thread) and never hangs it.
//!
//! Git's two letters are read XY: the index letter is what the STAGED group lists, the worktree letter what CHANGES
//! lists, and an untracked file sits only under UNTRACKED, with the letter `U`.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::git_child;

/// Upper bound for one read.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);
/// How often a running child is checked for exit.
const POLL: Duration = Duration::from_millis(5);
/// Grace for draining a finished child's pipes (the child is gone; the reads are all but done).
const DRAIN: Duration = Duration::from_millis(500);

/// One file row of a group: the status letter, the repo-relative path in slash form and the line counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The status letter shown before the path: `M`, `A`, `D`, `R` or `U`.
    pub(crate) letter: char,
    /// The repo-relative path, as `git status` prints it.
    pub(crate) path: String,
    /// The path the file had before, for a rename: a write on the row takes both, or half of the rename stays behind.
    pub(crate) from: Option<String>,
    /// Lines added against the other side; `None` for binary files and for untracked files.
    pub(crate) added: Option<u32>,
    /// Lines removed against the other side; `None` for binary files and for untracked files.
    pub(crate) removed: Option<u32>,
}

/// The working tree as the tab shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// The repository's top directory: where the reads and the writes run.
    pub(crate) repo: PathBuf,
    /// The branch `HEAD` names (`HEAD` itself when detached).
    pub(crate) branch: String,
    /// The upstream (`origin/main`), when the branch has one.
    pub(crate) upstream: Option<String>,
    /// Commits the branch has that its upstream does not.
    pub(crate) ahead: u32,
    /// Commits the upstream has that the branch does not.
    pub(crate) behind: u32,
    /// The index side of the status: what a commit would take.
    pub(crate) staged: Vec<Entry>,
    /// The worktree side: files that differ from the index.
    pub(crate) changed: Vec<Entry>,
    /// Files git does not track.
    pub(crate) untracked: Vec<Entry>,
}

impl Status {
    /// How many paths are changed in all, counted once each (a file staged *and* modified again is one file).
    pub(crate) fn changed_files(&self) -> usize {
        let paths: BTreeSet<&str> = self
            .staged
            .iter()
            .chain(&self.changed)
            .chain(&self.untracked)
            .map(|entry| entry.path.as_str())
            .collect();
        paths.len()
    }
}

/// A commit as the tab names it: the short hash and its subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Commit {
    /// The abbreviated hash (`a1b2c3d`).
    pub(crate) hash: String,
    /// The subject line.
    pub(crate) subject: String,
}

/// Which way a push or a pull moves the commits of [`summary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toward {
    /// The commits the upstream does not have (`@{upstream}..HEAD`).
    Push,
    /// The commits the branch does not have (`HEAD..@{upstream}`).
    Pull,
}

/// What a push (or a pull) moves: the counts and the newest subjects the box shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    /// Commits moved.
    pub(crate) commits: usize,
    /// Files they touch.
    pub(crate) files: usize,
    /// Lines added.
    pub(crate) added: u32,
    /// Lines removed.
    pub(crate) removed: u32,
    /// The newest subjects, up to three, newest first.
    pub(crate) subjects: Vec<Commit>,
}

/// git's own words for a folder outside a repository, and the way out: `not a git repository · git init in <cwd> to
/// start one`. Raw stderr stays as it is for everything else (a failed write's message is genuinely diagnostic).
fn no_repo(cwd: &Path, err: &str) -> String {
    if err.contains("not a git repository") {
        format!("not a git repository · git init in {} to start one", cwd.display())
    } else {
        err.to_owned()
    }
}

/// The top directory of the repository `dir` sits in; `None` outside any repository.
///
/// # Errors
///
/// git's own message for everything else (another user's repository, a timeout, no git at all): none of those means
/// "not a repository", and offering `git init` for them would be wrong.
pub(crate) fn toplevel(dir: &Path) -> Result<Option<PathBuf>, String> {
    // In English whatever the operator's language is: the words below are matched.
    match run_git(
        dir,
        &["rev-parse", "--show-toplevel"],
        None,
        &[("LC_ALL", "C")],
        TIMEOUT,
    ) {
        Ok(output) => {
            let top = String::from_utf8_lossy(&output.stdout);
            Ok(Some(PathBuf::from(top.trim_end_matches(['\n', '\r']))))
        }
        Err(error) if outside_work_tree(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether git says the folder has no working tree: outside every repository, or inside a `.git` folder or a bare one.
fn outside_work_tree(error: &str) -> bool {
    error.contains("not a git repository") || error.contains("must be run in a work tree")
}

/// Reads the status of the repository `cwd` sits in.
///
/// # Errors
///
/// When `cwd` is not inside a git repository (reported in the operator's words, with the way out), or when git fails or
/// times out.
pub(crate) fn read(cwd: &Path) -> Result<Status, String> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"], TIMEOUT).map_err(|err| no_repo(cwd, &err))?;
    let repo = PathBuf::from(top.trim_end_matches(['\n', '\r']).to_owned());
    // The full name, shortened here: `--abbrev-ref` answers `heads/x` when a tag is called `x` too. `symbolic-ref` knows
    // the name of a branch without a commit, where `rev-parse` fails; a detached HEAD has none.
    let branch = git(&repo, &["symbolic-ref", "-q", "HEAD"], TIMEOUT).map_or_else(
        |_| "HEAD".to_owned(),
        |out| {
            let name = out.trim();
            name.strip_prefix("refs/heads/").unwrap_or(name).to_owned()
        },
    );
    let upstream = upstream(&repo);
    let porcelain = git(
        &repo,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ],
        TIMEOUT,
    )?;
    let mut parsed = parse_porcelain(&porcelain);
    let staged_counts = numstat(
        &repo,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--cached",
            "--no-renames",
            "--numstat",
            "-z",
        ],
    );
    let worktree_counts = numstat(
        &repo,
        &["diff", "--no-color", "--no-ext-diff", "--no-renames", "--numstat", "-z"],
    );
    apply(&mut parsed.staged, &staged_counts);
    apply(&mut parsed.changed, &worktree_counts);
    let (behind, ahead) = ahead_behind(&repo);
    Ok(Status {
        repo,
        branch,
        upstream,
        ahead,
        behind,
        staged: parsed.staged,
        changed: parsed.changed,
        untracked: parsed.untracked,
    })
}

/// The upstream of the checked-out branch, when it has one.
fn upstream(repo: &Path) -> Option<String> {
    let out = git(
        repo,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
        TIMEOUT,
    )
    .ok()?;
    let name = out.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// `(behind, ahead)` of the checked-out branch against its upstream; `(0, 0)` without one.
fn ahead_behind(repo: &Path) -> (u32, u32) {
    let Ok(out) = git(
        repo,
        &["rev-list", "--count", "--left-right", "@{upstream}...HEAD"],
        TIMEOUT,
    ) else {
        return (0, 0);
    };
    let mut fields = out.split_whitespace();
    let behind = fields.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let ahead = fields.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    (behind, ahead)
}

/// The per-path line counts of a `--numstat -z` call; a path without a usable count is absent.
fn numstat(repo: &Path, args: &[&str]) -> HashMap<String, (Option<u32>, Option<u32>)> {
    git(repo, args, TIMEOUT).map_or_else(|_| HashMap::new(), |out| parse_numstat(&out))
}

/// Sets the line counts of `entries` from `counts`, by path.
fn apply(entries: &mut [Entry], counts: &HashMap<String, (Option<u32>, Option<u32>)>) {
    for entry in entries {
        if let Some(&(added, removed)) = counts.get(&entry.path) {
            entry.added = added;
            entry.removed = removed;
        }
    }
}

/// The three groups of `git status --porcelain=v1 -z`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Porcelain {
    /// The index side rows.
    pub(crate) staged: Vec<Entry>,
    /// The worktree side rows.
    pub(crate) changed: Vec<Entry>,
    /// The untracked rows.
    pub(crate) untracked: Vec<Entry>,
}

/// Parses `git status --porcelain=v1 -z` into the three groups.
///
/// Each record is `XY path`, NUL-terminated; a rename or a copy is followed by a record holding the original path,
/// which the row keeps for a rename. `XY` with a `?` is an untracked file (shown with the letter `U` under UNTRACKED only), an
/// unmerged pair is one conflict row under CHANGES, and every other record yields an index row when `X` is set and a
/// worktree row when `Y` is set — so a file staged and modified again is in both groups, with its own counts.
pub(crate) fn parse_porcelain(out: &str) -> Porcelain {
    let mut groups = Porcelain::default();
    let mut fields = out.split('\0');
    while let Some(record) = fields.next() {
        let Some((x, y, path)) = record_pair(record) else {
            continue;
        };
        // The record after a rename or a copy is the name the file had before. A copy's source is a file of its own.
        let before = if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            fields.next()
        } else {
            None
        };
        let from = |letter: char| before.filter(|_| letter == 'R').map(str::to_owned);
        if x == '?' || y == '?' {
            groups.untracked.push(entry('U', path));
        } else if is_conflict(x, y) {
            groups.changed.push(entry('U', path));
        } else {
            if x != ' ' {
                groups.staged.push(Entry {
                    from: from(x),
                    ..entry(x, path)
                });
            }
            if y != ' ' {
                groups.changed.push(Entry {
                    from: from(y),
                    ..entry(y, path)
                });
            }
        }
    }
    groups
}

/// The `(X, Y, path)` of one porcelain record; `None` for a short or malformed one.
fn record_pair(record: &str) -> Option<(char, char, &str)> {
    if record.len() < 4 {
        return None;
    }
    let mut chars = record.chars();
    let x = chars.next()?;
    let y = chars.next()?;
    record.get(3..).map(|path| (x, y, path))
}

/// Whether an `XY` pair is an unmerged conflict (`UU`, `AA`, `DD`, `AU`, …).
fn is_conflict(x: char, y: char) -> bool {
    x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D')
}

/// One untracked-style entry: no line counts.
fn entry(letter: char, path: impl Into<String>) -> Entry {
    Entry {
        letter,
        path: path.into(),
        from: None,
        added: None,
        removed: None,
    }
}

/// Parses the `--numstat -z` output: `added\tremoved\tpath`, NUL-terminated, `-` for a binary file.
pub(crate) fn parse_numstat(out: &str) -> HashMap<String, (Option<u32>, Option<u32>)> {
    let mut counts = HashMap::new();
    for record in out.split('\0').filter(|record| !record.is_empty()) {
        let mut parts = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        counts.insert(path.to_owned(), (added.parse().ok(), removed.parse().ok()));
    }
    counts
}

/// The last commit of `repo`, `None` in a repository without commits.
pub(crate) fn last_commit(repo: &Path) -> Option<Commit> {
    let out = git(repo, &["log", "-1", "--no-color", "--format=%h%x09%s"], TIMEOUT).ok()?;
    parse_commits(&out).into_iter().next()
}

/// Parses `--format=%h%x09%s` output into commits.
pub(crate) fn parse_commits(out: &str) -> Vec<Commit> {
    out.lines()
        .filter_map(|line| {
            let (hash, subject) = line.split_once('\t')?;
            Some(Commit {
                hash: hash.trim().to_owned(),
                subject: subject.trim().to_owned(),
            })
        })
        .collect()
}

/// What a push (or a pull) would move, for the box: the counts and the three newest subjects.
///
/// # Errors
///
/// When the branch has no upstream, or when git fails or times out.
pub(crate) fn summary(repo: &Path, toward: Toward, upstream: Option<&str>) -> Result<Summary, String> {
    let Some(upstream) = upstream.filter(|name| !name.is_empty()) else {
        return Err("this branch has no upstream to push to or pull from".to_owned());
    };
    let (from, to) = match toward {
        Toward::Push => (upstream, "HEAD"),
        Toward::Pull => ("HEAD", upstream),
    };
    let range = format!("{from}..{to}");
    // From where the two parted: the other side's own commits are not part of what moves.
    let changes = format!("{from}...{to}");
    let count = git(repo, &["rev-list", "--count", &range], TIMEOUT)?;
    let commits = count.trim().parse().unwrap_or(0);
    let subjects = git(
        repo,
        &["log", "-n", "3", "--no-color", "--format=%h%x09%s", &range],
        TIMEOUT,
    )
    .map(|out| parse_commits(&out))
    .unwrap_or_default();
    let (files, added, removed) = git(
        repo,
        &["diff", "--numstat", "-z", "--no-renames", "--no-color", &changes],
        TIMEOUT,
    )
    .map_or((0, 0, 0), |out| totals(&out));
    Ok(Summary {
        commits,
        files,
        added,
        removed,
        subjects,
    })
}

/// `(files, added, removed)` of a `--numstat -z` output.
fn totals(out: &str) -> (usize, u32, u32) {
    let counts = parse_numstat(out);
    let added = counts.values().filter_map(|(added, _)| *added).sum();
    let removed = counts.values().filter_map(|(_, removed)| *removed).sum();
    (counts.len(), added, removed)
}

/// Runs `git args` in `dir` and returns its stdout when it exits 0 within `timeout`.
///
/// On a non-zero exit the error is git's own message (stderr, else stdout); on a timeout the child is killed and
/// waited for, and no other process is touched.
pub(crate) fn git(dir: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    git_output(dir, args, timeout).map(|output| output.stdout)
}

/// [`git`] that returns stdout as git wrote it: a patch must reach `git apply` with the file's own bytes.
///
/// # Errors
///
/// The same as [`git`].
pub(crate) fn git_bytes(dir: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
    run_git(dir, args, None, &[], timeout).map(|output| output.stdout)
}

/// What a git call that exited 0 printed: its stdout, and its stderr as warnings (a CRLF notice from `git add` is one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Output {
    /// git's stdout.
    pub(crate) stdout: String,
    /// git's stderr, trimmed; empty when git printed nothing there.
    pub(crate) warnings: String,
}

/// [`git`] that keeps the warnings of a successful call: a non-zero exit is still the error, a zero exit never is.
///
/// # Errors
///
/// The same as [`git`].
pub(crate) fn git_output(dir: &Path, args: &[&str], timeout: Duration) -> Result<Output, String> {
    run_git(dir, args, None, &[], timeout).map(Raw::text)
}

/// [`git`] with `input` on its stdin: what `git apply` reads a patch from.
pub(crate) fn git_input(dir: &Path, args: &[&str], input: &[u8], timeout: Duration) -> Result<String, String> {
    run_git(dir, args, Some(input), &[], timeout).map(|output| output.text().stdout)
}

/// What a git call that exited 0 printed, before its stdout is read as text.
struct Raw {
    stdout: Vec<u8>,
    warnings: String,
}

impl Raw {
    fn text(self) -> Output {
        Output {
            stdout: String::from_utf8_lossy(&self.stdout).into_owned(),
            warnings: self.warnings,
        }
    }
}

fn run_git(
    dir: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    env: &[(&str, &str)],
    timeout: Duration,
) -> Result<Raw, String> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_PAGER", "cat")
        // A hook's environment must not point git at another repository.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // git asks for a password on the terminal the app is drawn on, and would take the operator's keys.
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never"])
        .args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if args.contains(&"--") {
        // The names after `--` are paths git or the disk listed, not patterns: `[id].tsx` is also `i.tsx` as one, and a
        // discard of the first took the changes of the second with it.
        command.env("GIT_LITERAL_PATHSPECS", "1");
    }
    // A read ends with the app; a write is left to finish (see `git_child`).
    let started = if git_child::is_read(&verb(args)) {
        git_child::spawn(&mut command)
    } else {
        command.spawn().map(|child| Arc::new(Mutex::new(child)))
    };
    let child = started.map_err(|err| format!("cannot run git: {err}"))?;
    let stdin = git_child::lock(&child).stdin.take();
    if let (Some(bytes), Some(mut stdin)) = (input, stdin) {
        // A write that fails here means git stopped reading: its exit status reports the failure.
        let _ = stdin.write_all(bytes);
    }
    let stdout = Drain::of(git_child::lock(&child).stdout.take());
    let stderr = Drain::of(git_child::lock(&child).stderr.take());
    let deadline = Instant::now() + timeout;
    loop {
        let looked = git_child::lock(&child).try_wait();
        match looked {
            Ok(Some(status)) => {
                return finish(status.success(), stdout.rest(deadline), &stderr.rest(deadline), args);
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            _ => {
                git_child::end_tree(&child);
                return Err(format!("`git {}` timed out after {} s", verb(args), timeout.as_secs()));
            }
        }
    }
}

/// A child's stream, read on its own thread as it comes, so a large output cannot fill the pipe and stall the child.
struct Drain {
    /// What was read so far.
    read: Arc<Mutex<Vec<u8>>>,
    /// Closed when the stream ended.
    ended: mpsc::Receiver<()>,
}

impl Drain {
    fn of<R: Read + Send + 'static>(stream: Option<R>) -> Self {
        let read = Arc::new(Mutex::new(Vec::new()));
        let (open, ended) = mpsc::channel::<()>();
        if let Some(mut stream) = stream {
            let into = Arc::clone(&read);
            thread::spawn(move || {
                pump(&mut stream, &into);
                drop(open);
            });
        }
        Self { read, ended }
    }

    /// The output of a child that exited. A process a hook left running holds the stream open for as long as it lives:
    /// once nothing has come for [`DRAIN`], or `deadline` has passed, what was read is the output.
    fn rest(&self, deadline: Instant) -> Vec<u8> {
        let mut seen = 0;
        while self.ended.recv_timeout(DRAIN) == Err(mpsc::RecvTimeoutError::Timeout) {
            let count = self.read.lock().unwrap_or_else(PoisonError::into_inner).len();
            if count == seen || Instant::now() >= deadline {
                break;
            }
            seen = count;
        }
        std::mem::take(&mut *self.read.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Reads `stream` to its end into `into`, chunk by chunk.
fn pump(stream: &mut impl Read, into: &Mutex<Vec<u8>>) {
    let mut chunk = [0; 16_384];
    while let Ok(count @ 1..) = stream.read(&mut chunk) {
        into.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(chunk.iter().take(count));
    }
}

/// The result of a finished child: its stdout and warnings when it exited 0, else git's message as the error.
fn finish(ok: bool, stdout: Vec<u8>, stderr: &[u8], args: &[&str]) -> Result<Raw, String> {
    if ok {
        return Ok(Raw {
            stdout,
            warnings: String::from_utf8_lossy(stderr).trim().to_owned(),
        });
    }
    let error = String::from_utf8_lossy(stderr);
    let message = error.trim();
    if !message.is_empty() {
        return Err(message.to_owned());
    }
    let out = String::from_utf8_lossy(&stdout);
    let out = out.trim();
    Err(if out.is_empty() {
        format!("`git {}` failed", verb(args))
    } else {
        out.to_owned()
    })
}

/// The subcommand of `args`: the first argument that is not an option.
fn verb(args: &[&str]) -> String {
    args.iter()
        .find(|arg| !arg.starts_with('-'))
        .map_or_else(String::new, |arg| (*arg).to_owned())
}

/// The current time in whole seconds since the Unix epoch, the clock the commit and stash lists age their rows by.
pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
}

/// How long ago `when` (Unix seconds) was, as the rows say it: `now`, `12m`, `3h`, `2d`, `5w`.
pub(crate) fn age_label(when: i64, now: i64) -> String {
    let secs = now.saturating_sub(when).max(0);
    match secs {
        0..=59 => "now".to_owned(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=604_799 => format!("{}d", secs / 86_400),
        _ => format!("{}w", secs / 604_800),
    }
}

#[cfg(test)]
mod drain_tests {
    use std::io::Read;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::Drain;

    /// A stream that gives each chunk after its pause and then stays open, as the pipe a hook's child holds does.
    struct Held(Vec<(u64, &'static str)>);

    impl Read for Held {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                thread::sleep(Duration::from_secs(20));
                return Ok(0);
            }
            let (pause, chunk) = self.0.remove(0);
            thread::sleep(Duration::from_millis(pause));
            buf[..chunk.len()].copy_from_slice(chunk.as_bytes());
            Ok(chunk.len())
        }
    }

    #[test]
    fn a_held_stream_is_read_until_nothing_new_comes() {
        let drain = Drain::of(Some(Held(vec![(0, "a"), (700, "b")])));
        assert_eq!(drain.rest(Instant::now() + Duration::from_secs(10)), b"ab");
    }

    #[test]
    fn a_stream_that_never_stops_is_cut_at_the_deadline() {
        let drain = Drain::of(Some(Held(vec![(100, "x"); 100])));
        let started = Instant::now();
        let read = drain.rest(started + Duration::from_secs(1));
        assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
        assert!(read.contains(&b'x'), "what came is kept");
    }
}
