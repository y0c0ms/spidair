//! Changed files of the session, for the side panel's Files tab: each path with its change kind and `+added -removed`
//! counts, and the diff of one of them.
//!
//! Decision: the changed files of a session are the paths that are changed against `HEAD` now and differ from their
//! state at session start. [`capture`] records a content fingerprint of every path already changed in the working
//! tree when the session starts; [`scan`] lists the changed paths whose fingerprint differs from that record, or that
//! were clean at capture. So a file that was dirty before the session and was left as it was is not a change of the
//! session, and a file that was dirty before and changed again during the session is.
//!
//! Git is only read, never written: every call runs with `GIT_PAGER=cat`, `-c color.ui=never`, `--no-color` where the
//! command takes it and `-c core.quotepath=off`, and `status` with `--no-optional-locks`. All git calls run in the
//! repository's top directory, so paths are repo-relative in slash form. Nothing here depends on ratatui.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use super::changes_local;
use crate::git_child;

/// Most changes [`scan`] returns. The list is sorted by path before it is cut, so the first 2000 paths are kept.
const MAX_CHANGES: usize = 2000;

/// Largest file whose bytes are read to tell whether it changed, or to show an untracked one's content: 4 MiB. A larger one is told by its length and its
/// modified time, so an untracked model file or disk image is not read whole at each start and after each tool call.
const MAX_HASHED: u64 = 4 * 1024 * 1024;

/// How a changed file differs from `HEAD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// New in the index or the working tree, not in `HEAD`.
    Added,
    /// Content differs from `HEAD`.
    Modified,
    /// Gone from the working tree.
    Deleted,
    /// Moved or renamed; the path is the new name.
    Renamed,
    /// Not tracked by git.
    Untracked,
    /// Unmerged: a merge left conflict markers.
    Conflicted,
}

impl ChangeKind {
    /// Short lowercase word for the kind, as the Files tab shows it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Untracked => "untracked",
            Self::Conflicted => "conflicted",
        }
    }
}

/// One file changed during the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Repo-relative path in slash form.
    pub path: String,
    /// How the file differs from `HEAD`.
    pub kind: ChangeKind,
    /// Lines added against `HEAD`; `None` for binary files and untracked files.
    pub added: Option<u32>,
    /// Lines removed against `HEAD`; `None` for binary files and untracked files.
    pub removed: Option<u32>,
}

/// Content state of one path: a hash of its bytes, the length and modified time of a file over [`MAX_HASHED`], or the
/// marker that there is no file to read (gone, or a folder, a pipe or a device now).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fingerprint {
    Content(u64),
    Large { len: u64, mtime: Option<SystemTime> },
    Deleted,
}

/// The paths already changed when a session starts, with their state then.
///
/// Hashes come from [`DefaultHasher`], so a baseline is only meaningful within the process that captured it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    files: HashMap<String, Fingerprint>,
}

/// Records the paths already changed in the working tree of `cwd`, with their current content.
///
/// Errors when `cwd` is not inside a git repository, or when git fails.
pub fn capture(cwd: &Path) -> Result<Baseline, String> {
    let repo = Repo::open(cwd)?;
    let files = parse_status(&repo.status()?)
        .into_iter()
        .map(|entry| {
            let fingerprint = fingerprint(&repo.top, &entry.path);
            (entry.path, fingerprint)
        })
        .collect();
    Ok(Baseline { files })
}

/// Lists the files of the session in the repository of `cwd`: changed against `HEAD` now, and not identical to their
/// state in `baseline`. Sorted by path; at most 2000 entries (the rest of the sorted list is dropped).
///
/// Errors when `cwd` is not inside a git repository, or when git fails.
pub fn scan(cwd: &Path, baseline: &Baseline) -> Result<Vec<Change>, String> {
    let repo = Repo::open(cwd)?;
    // `git diff` stops at the first file it cannot read (no permission, a pipe where a tracked file was) and prints
    // nothing: the changes are listed without counts then, instead of none of them.
    let counts = repo.numstat().unwrap_or_default();
    let mut changes = Vec::new();
    for entry in parse_status(&repo.status()?) {
        let now = fingerprint(&repo.top, &entry.path);
        if baseline.files.get(&entry.path) == Some(&now) {
            continue;
        }
        let (added, removed) = counts.get(&entry.path).copied().unwrap_or((None, None));
        changes.push(Change {
            path: entry.path,
            kind: entry.kind,
            added,
            removed,
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes.truncate(MAX_CHANGES);
    Ok(changes)
}

/// The repo-relative slash path of `path`, as a tool names it (absolute, or relative to `cwd`). `None` when the file is
/// outside the repository of `cwd` or git fails.
#[must_use]
pub fn repo_path(cwd: &Path, path: &str) -> Option<String> {
    let repo = Repo::open(cwd).ok()?;
    // Both sides in one form: on Windows `canonicalize` gives `\\?\C:\..` while git prints `C:/..`, and a short 8.3
    // name of a folder is the same folder as its long one.
    let (abs, top) = (
        changes_local::real_path(&changes_local::resolve(cwd, path)),
        changes_local::real_path(&repo.top),
    );
    let rel = abs.strip_prefix(&top).ok()?.to_str()?;
    Some(if cfg!(windows) {
        rel.replace('\\', "/")
    } else {
        rel.to_owned()
    })
}

/// The diff of one change against `HEAD` (`git diff HEAD -- path`), at most `max_lines` lines.
///
/// An untracked file shows its whole content as added lines; a binary one, one over 4 MiB and one that is no regular file
/// (a link to a device) show a single line instead, and the last two are not read. When lines
/// are cut, the last line says how many. A failure becomes one explanatory line, so the result is never empty.
#[must_use]
pub fn diff(cwd: &Path, change: &Change, max_lines: usize) -> Vec<String> {
    let lines = match diff_lines(cwd, change) {
        Ok(lines) => lines,
        Err(err) => return vec![format!("could not show the diff of {}: {err}", change.path)],
    };
    let total = lines.len();
    let mut shown: Vec<String> = lines.into_iter().take(max_lines).collect();
    if total > max_lines {
        shown.push(format!("... {} more lines not shown", total - max_lines));
    }
    shown
}

fn diff_lines(cwd: &Path, change: &Change) -> Result<Vec<String>, String> {
    let repo = Repo::open(cwd)?;
    if change.kind == ChangeKind::Untracked {
        let path = repo.top.join(&change.path);
        let meta = fs::metadata(&path).map_err(|err| err.to_string())?;
        if !meta.is_file() {
            return Ok(vec![format!("{}: not a regular file, not shown", change.path)]);
        }
        if meta.len() > MAX_HASHED {
            return Ok(vec![format!("{}: too large to diff", change.path)]);
        }
        let bytes = fs::read(path).map_err(|err| err.to_string())?;
        if bytes.contains(&0) {
            return Ok(vec![format!("binary file {}, not shown", change.path)]);
        }
        return Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| format!("+{line}"))
            .collect());
    }
    let out = git(
        &repo.top,
        &["diff", "--no-color", "--no-ext-diff", &repo.base, "--", &change.path],
    )?;
    Ok(out.lines().map(str::to_owned).collect())
}

/// The repository a call works in: its top directory and the revision the diffs compare to.
struct Repo {
    top: PathBuf,
    /// `HEAD`, or the empty tree in a repository without commits.
    base: String,
}

impl Repo {
    fn open(cwd: &Path) -> Result<Self, String> {
        let top = git(cwd, &["rev-parse", "--show-toplevel"])?;
        let top = PathBuf::from(top.trim_end_matches('\n'));
        let base = if git(&top, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok() {
            "HEAD".to_owned()
        } else {
            // No commit yet: compare against the empty tree (stdin is empty, so this hashes nothing).
            git(&top, &["hash-object", "-t", "tree", "--stdin"])?.trim().to_owned()
        };
        Ok(Self { top, base })
    }

    fn status(&self) -> Result<String, String> {
        git(
            &self.top,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
            ],
        )
    }

    /// Per path: added and removed line counts against the base; `None` for binary files.
    fn numstat(&self) -> Result<Counts, String> {
        let out = git(
            &self.top,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-renames",
                "--numstat",
                "-z",
                &self.base,
            ],
        )?;
        let mut counts = HashMap::new();
        for record in out.split('\0').filter(|r| !r.is_empty()) {
            let mut parts = record.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            counts.insert(path.to_owned(), (added.parse().ok(), removed.parse().ok()));
        }
        Ok(counts)
    }
}

/// Line counts per path: `(added, removed)`, `None` for binary files.
type Counts = HashMap<String, (Option<u32>, Option<u32>)>;

/// One path of `git status --porcelain=v1 -z`, classified.
struct Entry {
    path: String,
    kind: ChangeKind,
}

/// Parses `git status --porcelain=v1 -z`: records `XY path`, NUL-terminated; a rename or copy is followed by its
/// original path as a record of its own, which is skipped.
fn parse_status(out: &str) -> Vec<Entry> {
    let mut fields = out.split('\0');
    let mut entries = Vec::new();
    while let Some(record) = fields.next() {
        let bytes = record.as_bytes();
        if bytes.len() < 4 {
            continue;
        }
        let (x, y) = (bytes[0], bytes[1]);
        let Some(path) = record.get(3..) else {
            continue;
        };
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            fields.next();
        }
        entries.push(Entry {
            path: path.to_owned(),
            kind: kind_of(x, y),
        });
    }
    entries
}

/// The kind of an `XY` status pair. Unmerged and both-added/both-deleted pairs are conflicts; `??` is untracked.
fn kind_of(x: u8, y: u8) -> ChangeKind {
    match (x, y) {
        (b'?', b'?') => ChangeKind::Untracked,
        (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => ChangeKind::Conflicted,
        _ if x == b'D' || y == b'D' => ChangeKind::Deleted,
        _ if x == b'R' || y == b'R' => ChangeKind::Renamed,
        _ if x == b'A' || y == b'A' || x == b'C' || y == b'C' => ChangeKind::Added,
        _ => ChangeKind::Modified,
    }
}

/// The state of the file at `path` now. Only a regular file is opened: git lists a tracked file that became a pipe as
/// modified, and a read of the pipe would wait for a writer for ever, on the thread that draws the screen.
fn fingerprint(top: &Path, path: &str) -> Fingerprint {
    let file = top.join(path);
    let Some(meta) = fs::metadata(&file).ok().filter(fs::Metadata::is_file) else {
        return Fingerprint::Deleted;
    };
    if meta.len() > MAX_HASHED {
        return Fingerprint::Large {
            len: meta.len(),
            mtime: meta.modified().ok(),
        };
    }
    match fs::read(file) {
        Ok(bytes) => {
            let mut hasher = DefaultHasher::new();
            bytes.hash(&mut hasher);
            Fingerprint::Content(hasher.finish())
        }
        Err(_) => Fingerprint::Deleted,
    }
}

/// Runs `git args` in `dir` and returns its stdout; a non-zero exit is an error with git's message.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    if args.contains(&"--") {
        // The path after `--` is a file, not a pattern: the diff of `[id].tsx` is not also the one of `i.tsx`.
        command.env("GIT_LITERAL_PATHSPECS", "1");
    }
    command
        .current_dir(dir)
        .env("GIT_PAGER", "cat")
        // A hook's environment must not point git at another repository.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never"])
        .args(args);
    let out = git_child::output(&mut command).map_err(|err| format!("cannot run git: {err}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = stderr.trim();
        return Err(if message.is_empty() {
            format!("git {} failed", args.first().unwrap_or(&""))
        } else {
            message.to_owned()
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    /// Makes a named pipe at `path` that nothing writes to: a read of it never returns.
    #[cfg(unix)]
    pub(crate) fn mkfifo(path: &Path) {
        let status = Command::new("mkfifo").arg(path).status().expect("mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
    }

    /// What `job` returns, `None` when it has not after ten seconds (it hangs; its thread is left behind).
    #[cfg(unix)]
    pub(crate) fn within_seconds<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).ok()
    }

    /// A repository with one committed file `a.txt` ("a", "b", "c").
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_test(dir.path(), &["init", "-q"]);
        write(dir.path(), "a.txt", "a\nb\nc\n");
        git_test(dir.path(), &["add", "a.txt"]);
        git_test(dir.path(), &["commit", "-q", "-m", "init"]);
        dir
    }

    fn git_test(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn write(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, body).expect("write");
    }

    #[test]
    fn clean_repo_has_no_changes() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        assert_eq!(scan(dir.path(), &baseline), Ok(vec![]));
    }

    #[test]
    fn modified_tracked_file_reports_counts() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "a.txt", "a\nB\nc\nd\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(
            changes,
            vec![Change {
                path: "a.txt".into(),
                kind: ChangeKind::Modified,
                added: Some(2),
                removed: Some(1),
            }]
        );
        assert_eq!(changes[0].kind.label(), "modified");
    }

    /// A tracked file replaced by a pipe is a modified one for git. The baseline is taken before the first frame, so a read of
    /// the pipe left a blank terminal that never started.
    #[cfg(unix)]
    #[test]
    fn a_tracked_file_that_became_a_pipe_is_listed_and_never_read() {
        let dir = repo();
        let before = capture(dir.path()).expect("capture");
        fs::remove_file(dir.path().join("a.txt")).expect("rm");
        mkfifo(&dir.path().join("a.txt"));
        let cwd = dir.path().to_path_buf();
        let read = within_seconds(move || (scan(&cwd, &before), capture(&cwd).and_then(|now| scan(&cwd, &now))))
            .expect("the scan and the capture return");
        let kinds: Vec<ChangeKind> = read.0.expect("scan").iter().map(|change| change.kind).collect();
        assert_eq!(kinds, [ChangeKind::Modified]);
        assert_eq!(
            read.1,
            Ok(vec![]),
            "a session that starts with the pipe has not changed it"
        );
    }

    /// One tracked file `git diff` cannot read (here a pipe; a file without read permission is the same) does not hide
    /// the changes of the others.
    #[cfg(unix)]
    #[test]
    fn a_file_git_cannot_read_leaves_the_other_changes_listed() {
        let dir = repo();
        write(dir.path(), "b.txt", "b\n");
        git_test(dir.path(), &["add", "b.txt"]);
        git_test(dir.path(), &["commit", "-q", "-m", "b"]);
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "b.txt", "changed\n");
        fs::remove_file(dir.path().join("a.txt")).expect("rm");
        mkfifo(&dir.path().join("a.txt"));
        let changes = scan(dir.path(), &baseline).expect("scan");
        let listed: Vec<(&str, ChangeKind)> = changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            listed,
            [("a.txt", ChangeKind::Modified), ("b.txt", ChangeKind::Modified)]
        );
    }

    /// A file too large to hash is told by its length and modified time. It is sparse, and longer than the memory of the
    /// machine: a read of it fails or kills the test.
    #[test]
    fn a_file_too_large_to_read_is_compared_by_its_length_and_time() {
        let dir = repo();
        let big = fs::File::create(dir.path().join("weights.bin")).expect("create");
        // A file system without files this long (an overlay in CI) still proves the comparison with a shorter one.
        if big.set_len(1 << 42).is_err() {
            big.set_len(MAX_HASHED + 1).expect("set_len");
        }
        let baseline = capture(dir.path()).expect("capture");
        assert!(
            matches!(baseline.files.get("weights.bin"), Some(Fingerprint::Large { .. })),
            "the file is not hashed: {baseline:?}"
        );
        assert_eq!(scan(dir.path(), &baseline), Ok(vec![]), "untouched");
        big.set_len(MAX_HASHED + 2).expect("set_len");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes.len(), 1, "changed since: {changes:?}");
        assert_eq!(changes[0].path, "weights.bin");
        // The same length with another modified time is a change too.
        let baseline = capture(dir.path()).expect("capture");
        big.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .expect("set_modified");
        let changes = scan(dir.path(), &baseline).expect("scan");
        let listed: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
        assert_eq!(listed, ["weights.bin"], "written since, at the same length");
    }

    /// `enter` on a huge file the session made reads its diff too: one line says why there is none. The file is sparse, and
    /// longer than the memory of the machine: a read of it fails or kills the test.
    #[test]
    fn an_untracked_file_too_large_to_diff_says_so_and_is_not_read() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        let big = fs::File::create(dir.path().join("weights.bin")).expect("create");
        // As above: a file system without files this long still proves the limit with a shorter one.
        if big.set_len(1 << 42).is_err() {
            big.set_len(MAX_HASHED + 1).expect("set_len");
        }
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(diff(dir.path(), &changes[0], 100), ["weights.bin: too large to diff"]);
        // At the limit the content is still read: these are zero bytes, so a binary file.
        big.set_len(MAX_HASHED).expect("set_len");
        assert_eq!(
            diff(dir.path(), &changes[0], 100),
            ["binary file weights.bin, not shown"]
        );
    }

    /// An untracked link to a device has no end to read.
    #[cfg(unix)]
    #[test]
    fn an_untracked_link_to_a_device_is_not_read() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        std::os::unix::fs::symlink("/dev/zero", dir.path().join("zero")).expect("symlink");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert_eq!(
            diff(dir.path(), &changes[0], 100),
            ["zero: not a regular file, not shown"]
        );
    }

    #[test]
    fn the_diff_of_a_file_named_like_a_pattern_is_its_own() {
        let dir = repo();
        write(dir.path(), "[ab].txt", "x\n");
        git_test(dir.path(), &["add", "-A"]);
        git_test(dir.path(), &["commit", "-q", "-m", "pattern"]);
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "a.txt", "the other file\n");
        write(dir.path(), "[ab].txt", "changed\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes[0].path, "[ab].txt");
        let lines = diff(dir.path(), &changes[0], 100);
        assert!(lines.contains(&"+changed".to_owned()), "{lines:?}");
        assert!(!lines.contains(&"+the other file".to_owned()), "{lines:?}");
    }

    #[test]
    fn untracked_file_is_untracked_without_counts() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "new.txt", "x\ny\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(
            changes,
            vec![Change {
                path: "new.txt".into(),
                kind: ChangeKind::Untracked,
                added: None,
                removed: None,
            }]
        );
    }

    #[test]
    fn dirty_before_capture_and_unchanged_is_excluded() {
        let dir = repo();
        write(dir.path(), "a.txt", "changed before\n");
        write(dir.path(), "old.txt", "untracked before\n");
        let baseline = capture(dir.path()).expect("capture");
        assert_eq!(scan(dir.path(), &baseline), Ok(vec![]));
    }

    #[test]
    fn changed_again_after_capture_is_included() {
        let dir = repo();
        write(dir.path(), "a.txt", "first\n");
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "a.txt", "second\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "a.txt");
        assert_eq!(changes[0].kind, ChangeKind::Modified);
    }

    #[test]
    fn deleted_file_is_deleted_with_removed_count() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        fs::remove_file(dir.path().join("a.txt")).expect("remove");
        assert_eq!(
            scan(dir.path(), &baseline),
            Ok(vec![Change {
                path: "a.txt".into(),
                kind: ChangeKind::Deleted,
                added: Some(0),
                removed: Some(3),
            }])
        );
    }

    #[test]
    fn binary_change_has_no_counts() {
        let dir = repo();
        write(dir.path(), "bin.dat", "x");
        git_test(dir.path(), &["add", "bin.dat"]);
        git_test(dir.path(), &["commit", "-q", "-m", "bin"]);
        let baseline = capture(dir.path()).expect("capture");
        fs::write(dir.path().join("bin.dat"), [0u8, 1, 2, 3]).expect("write");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(changes[0].kind, ChangeKind::Modified);
        assert_eq!((changes[0].added, changes[0].removed), (None, None));
    }

    #[test]
    fn subdirectory_scan_reports_repo_relative_paths() {
        let dir = repo();
        write(dir.path(), "sub/x.txt", "x\n");
        let baseline = capture(&dir.path().join("sub")).expect("capture");
        write(dir.path(), "sub/x.txt", "y\n");
        let changes = scan(&dir.path().join("sub"), &baseline).expect("scan");
        assert_eq!(
            changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["sub/x.txt"]
        );
    }

    #[test]
    fn non_git_dir_is_an_error() {
        // A `.git` file pointing nowhere makes git stop here instead of walking up: a plain temp dir is not enough,
        // because $TMPDIR may sit inside some repository.
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), ".git", "gitdir: /nonexistent/not-a-repo\n");
        assert!(capture(dir.path()).is_err());
        assert!(scan(dir.path(), &Baseline::default()).is_err());
        let change = Change {
            path: "a".into(),
            kind: ChangeKind::Modified,
            added: None,
            removed: None,
        };
        let lines = diff(dir.path(), &change, 10);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("could not show the diff of a"));
    }

    #[test]
    fn diff_has_added_and_removed_lines() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "a.txt", "a\nB\nc\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        let lines = diff(dir.path(), &changes[0], 100);
        assert!(
            lines.iter().any(|l| l.starts_with('+') && !l.starts_with("+++")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with('-') && !l.starts_with("---")),
            "{lines:?}"
        );
    }

    #[test]
    fn untracked_diff_is_all_added_lines() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        write(dir.path(), "new.txt", "x\ny\n");
        let changes = scan(dir.path(), &baseline).expect("scan");
        assert_eq!(diff(dir.path(), &changes[0], 10), ["+x", "+y"]);
    }

    #[test]
    fn repo_path_resolves_relative_and_absolute_names() {
        let dir = repo();
        write(dir.path(), "sub/x.txt", "x\n");
        let sub = dir.path().join("sub");
        assert_eq!(repo_path(&sub, "x.txt").as_deref(), Some("sub/x.txt"));
        assert_eq!(repo_path(&sub, "../a.txt").as_deref(), Some("a.txt"));
        let absolute = dir.path().join("a.txt");
        assert_eq!(
            repo_path(&sub, absolute.to_str().expect("utf8")).as_deref(),
            Some("a.txt")
        );
        let outside = tempfile::tempdir().expect("tempdir");
        let elsewhere = outside.path().join("b.txt");
        assert_eq!(repo_path(dir.path(), elsewhere.to_str().expect("utf8")), None);
    }

    #[test]
    fn repo_path_rejects_a_sibling_sharing_a_name_prefix() {
        let dir = repo();
        let sibling = format!("{}-sibling/a.txt", dir.path().display());
        assert_eq!(repo_path(dir.path(), &sibling), None);
        let inside = dir.path().join("a.txt");
        assert_eq!(
            repo_path(dir.path(), inside.to_str().expect("utf8")).as_deref(),
            Some("a.txt")
        );
    }

    #[test]
    fn diff_truncation_says_how_many_lines_were_cut() {
        let dir = repo();
        let baseline = capture(dir.path()).expect("capture");
        let body: String = (0..200).map(|i| format!("line {i}\n")).collect::<Vec<_>>().concat();
        write(dir.path(), "big.txt", &body);
        let changes = scan(dir.path(), &baseline).expect("scan");
        let lines = diff(dir.path(), &changes[0], 5);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[5], "... 195 more lines not shown");
    }
}
