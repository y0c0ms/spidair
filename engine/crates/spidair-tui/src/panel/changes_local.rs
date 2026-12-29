//! The Files tab outside a git repository: the files an `edit` or `write` call changed, listed against their content
//! before the first change of the session, which [`EditBaselines`] keeps in memory.
//!
//! A tool hook calls [`EditBaselines::record`] before each edit or write; only the first call for a file stores
//! anything. [`EditBaselines::scan`] lists the recorded files whose content now differs, and [`EditBaselines::diff`]
//! shows one as a unified diff. A file over 4 MiB, or one that would take the kept bytes over 64 MiB, keeps only a
//! hash: it is listed when it changed, with the one-line diff "too large to diff". Binary files are listed without
//! counts. Nothing here depends on ratatui or git.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use similar::{ChangeTag, TextDiff};

use super::changes::{Change, ChangeKind};

/// Largest file whose old content is kept (and diffed): 4 MiB.
const MAX_FILE: usize = 4 * 1024 * 1024;
/// Most old content kept in all: 64 MiB.
const MAX_TOTAL: usize = 64 * 1024 * 1024;
/// Most rows [`EditBaselines::scan`] returns, after sorting.
const MAX_CHANGES: usize = 2000;
/// The line a file too large to diff shows.
const TOO_LARGE: &str = "too large to diff";

/// A file as it was before the session first changed it.
#[derive(Debug)]
enum Before {
    /// The file did not exist.
    Absent,
    /// Its bytes.
    Bytes(Vec<u8>),
    /// Too large to keep: a hash of its bytes.
    Hash(u64),
}

#[derive(Debug, Default)]
struct Store {
    files: HashMap<PathBuf, Before>,
    kept: usize,
}

/// The content of the files before their first edit or write, shared by clones (the host's tool hook records, the
/// Files view reads).
#[derive(Clone, Debug, Default)]
pub struct EditBaselines(Arc<Mutex<Store>>);

fn hash_of(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// The bytes of `path`, `None` when it is not there, not readable or not a regular file. A pipe or a device is never
/// opened: a read of one waits for a writer that may never come, or never ends, and the caller is the screen's thread.
fn read(path: &Path) -> Option<Vec<u8>> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    fs::read(path).ok()
}

impl EditBaselines {
    /// Keeps the content of `path` (absolute, or relative to `cwd`) before its first edit; later calls for the same
    /// file do nothing. Call it before the edit or write runs.
    pub fn record(&self, cwd: &Path, path: &str) {
        let key = resolve(cwd, path);
        let mut store = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if store.files.contains_key(&key) {
            return;
        }
        let before = match read(&key) {
            None => Before::Absent,
            Some(bytes) if bytes.len() > MAX_FILE || store.kept + bytes.len() > MAX_TOTAL => {
                Before::Hash(hash_of(&bytes))
            }
            Some(bytes) => {
                store.kept += bytes.len();
                Before::Bytes(bytes)
            }
        };
        store.files.insert(key, before);
    }

    /// Forgets every recorded file: the session moved to another folder.
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Store::default();
    }

    /// The recorded files that differ from their recorded content now, sorted by display path (see [`display_path`]),
    /// at most 2000.
    #[must_use]
    pub fn scan(&self, cwd: &Path) -> Vec<Change> {
        let store = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changes: Vec<Change> = store
            .files
            .iter()
            .filter_map(|(key, before)| {
                let now = read(key);
                let kind = kind_of(before, now.as_deref())?;
                let (added, removed) = counts(before, now.as_deref());
                Some(Change {
                    path: display_of(cwd, key),
                    kind,
                    added,
                    removed,
                })
            })
            .collect();
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes.truncate(MAX_CHANGES);
        changes
    }

    /// The unified diff of `change` (a row of [`EditBaselines::scan`]), before to now, at most `max_lines` lines. A
    /// binary or too large file gives one line.
    #[must_use]
    pub fn diff(&self, cwd: &Path, change: &Change, max_lines: usize) -> Vec<String> {
        let store = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((key, before)) = store.files.iter().find(|(key, _)| display_of(cwd, key) == change.path) else {
            return vec![format!("could not show the diff of {}: not recorded", change.path)];
        };
        let now = read(key);
        let lines = match (before, now.as_deref()) {
            (Before::Hash(_), _) => vec![format!("{}: {TOO_LARGE}", change.path)],
            (_, Some(now)) if now.len() > MAX_FILE => vec![format!("{}: {TOO_LARGE}", change.path)],
            (Before::Bytes(b), _) if b.contains(&0) => vec![format!("binary file {}, not shown", change.path)],
            (_, Some(now)) if now.contains(&0) => vec![format!("binary file {}, not shown", change.path)],
            (before, now) => unified(&change.path, before, now),
        };
        let total = lines.len();
        let mut shown: Vec<String> = lines.into_iter().take(max_lines).collect();
        if total > max_lines {
            shown.push(format!("... {} more lines not shown", total - max_lines));
        }
        shown
    }
}

/// How the file went from `before` to `now`; `None` when it did not change.
fn kind_of(before: &Before, now: Option<&[u8]>) -> Option<ChangeKind> {
    match (before, now) {
        (Before::Absent, None) => None,
        (Before::Absent, Some(_)) => Some(ChangeKind::Added),
        (_, None) => Some(ChangeKind::Deleted),
        (Before::Bytes(b), Some(now)) => (b.as_slice() != now).then_some(ChangeKind::Modified),
        (Before::Hash(h), Some(now)) => (*h != hash_of(now)).then_some(ChangeKind::Modified),
    }
}

/// The `(added, removed)` line counts, `None` for a binary or too large file.
fn counts(before: &Before, now: Option<&[u8]>) -> (Option<u32>, Option<u32>) {
    let old: &[u8] = match before {
        Before::Absent => &[],
        Before::Bytes(b) => b,
        Before::Hash(_) => return (None, None),
    };
    let new = now.unwrap_or(&[]);
    if new.len() > MAX_FILE || old.contains(&0) || new.contains(&0) {
        return (None, None);
    }
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let (mut added, mut removed) = (0_u32, 0_u32);
    for change in TextDiff::from_lines(old.as_ref(), new.as_ref()).iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added = added.saturating_add(1),
            ChangeTag::Delete => removed = removed.saturating_add(1),
            ChangeTag::Equal => {}
        }
    }
    (Some(added), Some(removed))
}

/// The unified diff lines from `before` to `now` (both text).
fn unified(path: &str, before: &Before, now: Option<&[u8]>) -> Vec<String> {
    let old = match before {
        Before::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    };
    let new = now.map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
    let from = if matches!(before, Before::Absent) {
        "/dev/null".to_owned()
    } else {
        format!("a/{path}")
    };
    let to = if now.is_none() {
        "/dev/null".to_owned()
    } else {
        format!("b/{path}")
    };
    TextDiff::from_lines(&old, &new)
        .unified_diff()
        .context_radius(3)
        .header(&from, &to)
        .to_string()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// `path` without a Windows verbatim prefix: `\\?\C:\x` is `C:\x`, `\\?\UNC\h\s` is `\\h\s`.
#[must_use]
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

/// The real path of `path` in one spelling for comparing two paths: `canonicalize` resolves 8.3 short names and
/// symlinks, and on Windows its `\\?\` prefix goes. The longest part that exists is resolved and the rest is kept as
/// given, so a deleted file sits in the same spelling as its folder.
#[must_use]
pub fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = fs::canonicalize(at) {
            let mut out = if cfg!(windows) {
                PathBuf::from(strip_verbatim(&real.to_string_lossy()))
            } else {
                real
            };
            out.extend(rest.iter().rev());
            return out;
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The absolute path a tool's `path` names: as given when absolute, else under `cwd`; `/tmp` and `/c/x` on Windows as in Git
/// Bash. Lexical: `.` and `..` are folded and nothing is read from the disk; a `\\?\` prefix is stripped.
#[must_use]
pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let given = PathBuf::from(spidair_types::path::shell_path(&strip_verbatim(path)));
    let joined = if given.is_absolute() {
        given
    } else {
        PathBuf::from(strip_verbatim(&cwd.to_string_lossy())).join(given)
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir | Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// How the Files tab names `path` (as a tool gave it, absolute or relative to `cwd`): relative to `cwd` in slash form
/// when it is inside it, else the absolute path as given.
#[must_use]
pub fn display_of(cwd: &Path, path: &Path) -> String {
    display_path(&cwd.to_string_lossy(), &path.to_string_lossy(), cfg!(windows))
}

/// The display name of the tool path `path` for a session in `cwd`. Inside `cwd` it is the relative path with `/`;
/// outside it is the absolute path as given (a `\\?\` prefix stripped). With `windows` both separators count, the
/// drive letter and the names compare without case, and the output uses `/`.
#[must_use]
pub fn display_path(cwd: &str, path: &str, windows: bool) -> String {
    let path = if windows { strip_verbatim(path) } else { path.to_owned() };
    let cwd = if windows { strip_verbatim(cwd) } else { cwd.to_owned() };
    let segments = |s: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for seg in s.split(|c| c == '/' || (windows && c == '\\')) {
            match seg {
                "" | "." => {}
                ".." => {
                    out.pop();
                }
                seg => out.push(seg.to_owned()),
            }
        }
        out
    };
    let absolute = if windows {
        path.starts_with(['/', '\\']) || path.as_bytes().get(1) == Some(&b':')
    } else {
        path.starts_with('/')
    };
    let own = segments(&path);
    if !absolute {
        return own.join("/");
    }
    let base = segments(&cwd);
    let same = |a: &String, b: &String| {
        if windows {
            a.to_lowercase() == b.to_lowercase()
        } else {
            a == b
        }
    };
    if own.len() > base.len() && base.iter().zip(&own).all(|(a, b)| same(a, b)) {
        own[base.len()..].join("/")
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_path_keeps_a_deleted_file_in_its_folders_spelling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gone = dir.path().join("gone.txt");
        assert_eq!(real_path(&gone), real_path(dir.path()).join("gone.txt"));
        assert_eq!(real_path(Path::new("rel/x")), PathBuf::from("rel/x"));
        // Through a linked folder the spellings differ, so this fails when nothing is resolved.
        #[cfg(unix)]
        {
            let target = dir.path().join("target");
            let link = dir.path().join("link");
            fs::create_dir(&target).expect("mkdir");
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            let through = link.join("gone.txt");
            assert_eq!(real_path(&through), real_path(&target).join("gone.txt"));
            assert_ne!(real_path(&through), through);
        }
    }

    #[test]
    fn windows_paths_relative_to_the_cwd() {
        let cwd = r"C:\Users\m\Projetos";
        assert_eq!(
            display_path(cwd, r"C:\Users\m\Projetos\repo\src\a.rs", true),
            "repo/src/a.rs"
        );
        assert_eq!(display_path(cwd, "c:/users/m/projetos/x.txt", true), "x.txt");
        assert_eq!(display_path(cwd, r"D:\o\y.txt", true), r"D:\o\y.txt");
        assert_eq!(display_path(cwd, r"repo\src\a.rs", true), "repo/src/a.rs");
        assert_eq!(
            display_path(cwd, r"\\?\C:\Users\m\Projetos\a.rs", true),
            "a.rs",
            "the verbatim prefix goes"
        );
        assert_eq!(display_path("/w", "/w/a/b.rs", false), "a/b.rs");
        assert_eq!(display_path("/w", "/o/b.rs", false), "/o/b.rs");
    }

    #[test]
    fn strip_verbatim_cases() {
        assert_eq!(strip_verbatim(r"\\?\C:\a\b"), r"C:\a\b");
        assert_eq!(strip_verbatim(r"\\?\UNC\server\share\x"), r"\\server\share\x");
        assert_eq!(strip_verbatim(r"C:\a\b"), r"C:\a\b");
        assert_eq!(strip_verbatim("/usr/lib"), "/usr/lib");
        assert_eq!(strip_verbatim("rel/x"), "rel/x");
    }

    #[test]
    fn display_path_windows_edge_cases() {
        let cwd = r"C:\Users\m\Projetos";
        // Drive letter case, both ways.
        assert_eq!(
            display_path(r"c:\Users\m\Projetos", r"C:\Users\m\Projetos\a.txt", true),
            "a.txt"
        );
        assert_eq!(display_path(cwd, r"c:\users\m\projetos\a.txt", true), "a.txt");
        // Mixed separators.
        assert_eq!(display_path(cwd, r"C:/Users/m\Projetos\a.txt", true), "a.txt");
        assert_eq!(
            display_path("C:/Users/m/Projetos", r"C:\Users\m\Projetos\d\a.txt", true),
            "d/a.txt"
        );
        // Verbatim path under a plain cwd, and the reverse.
        assert_eq!(display_path(cwd, r"\\?\C:\Users\m\Projetos\d\a.txt", true), "d/a.txt");
        assert_eq!(
            display_path(r"\\?\C:\Users\m\Projetos", r"C:\Users\m\Projetos\d\a.txt", true),
            "d/a.txt"
        );
        assert_eq!(
            display_path(r"\\?\C:\Users\m\Projetos", r"\\?\C:\Users\m\Projetos\a.txt", true),
            "a.txt"
        );
        // Trailing separator on the cwd.
        assert_eq!(
            display_path(r"C:\Users\m\Projetos\", r"C:\Users\m\Projetos\a.txt", true),
            "a.txt"
        );
        assert_eq!(
            display_path("C:/Users/m/Projetos/", r"C:\Users\m\Projetos\a.txt", true),
            "a.txt"
        );
        // The cwd itself is not "inside" it: it stays absolute.
        assert_eq!(display_path(cwd, cwd, true), cwd);
        // A sibling sharing a string prefix is outside.
        assert_eq!(display_path(r"C:\proj", r"C:\project\a.rs", true), r"C:\project\a.rs");
        assert_eq!(display_path(r"C:\proj", r"C:\proj\a.rs", true), "a.rs");
        // Another drive.
        assert_eq!(display_path(r"C:\proj", r"D:\proj\a.rs", true), r"D:\proj\a.rs");
    }

    #[test]
    fn display_path_without_windows_keeps_backslashes_as_characters() {
        // One segment named `a\b.rs`, not a directory `a` holding `b.rs`.
        assert_eq!(display_path("/w", r"/w/a\b.rs", false), r"a\b.rs");
        // A backslash path is relative here and stays one segment.
        assert_eq!(display_path("/w", r"C:\w\a.rs", false), r"C:\w\a.rs");
        // Case matters, and no verbatim stripping.
        assert_eq!(display_path("/W", "/w/a.rs", false), "/w/a.rs");
        assert_eq!(display_path("/w", r"\\?\C:\x", false), r"\\?\C:\x");
        // A sibling with a common string prefix.
        assert_eq!(display_path("/proj", "/project/a.rs", false), "/project/a.rs");
        assert_eq!(display_path("/w/", "/w/a.rs", false), "a.rs");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_folds_dots_and_keeps_absolute_paths() {
        assert_eq!(resolve(Path::new("/w"), "a/./b/../c.rs"), PathBuf::from("/w/a/c.rs"));
        assert_eq!(resolve(Path::new("/w"), "/o/../p.rs"), PathBuf::from("/p.rs"));
        assert_eq!(resolve(Path::new("/w"), "../../x"), PathBuf::from("/x"));
    }

    #[test]
    fn only_the_first_record_counts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.txt");
        fs::write(&file, "one\n").expect("write");
        let baselines = EditBaselines::default();
        baselines.record(dir.path(), "a.txt");
        fs::write(&file, "two\n").expect("write");
        baselines.record(dir.path(), "a.txt");
        let changes = baselines.scan(dir.path());
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].added, changes[0].removed), (Some(1), Some(1)));
    }

    #[test]
    fn large_files_keep_a_hash_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("big.txt");
        fs::write(&file, vec![b'a'; MAX_FILE + 1]).expect("write");
        let baselines = EditBaselines::default();
        baselines.record(dir.path(), "big.txt");
        {
            let store = baselines.0.lock().expect("store");
            assert_eq!(store.kept, 0, "no bytes of the file are kept");
            assert!(matches!(store.files.values().next(), Some(Before::Hash(_))));
        }
        assert!(baselines.scan(dir.path()).is_empty(), "unchanged");
        fs::write(&file, vec![b'b'; MAX_FILE + 1]).expect("write");
        let changes = baselines.scan(dir.path());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].added, None);
        let lines = baselines.diff(dir.path(), &changes[0], 100);
        assert_eq!(lines, vec!["big.txt: too large to diff".to_owned()]);
    }

    /// A `write` to a pipe (or a device) must not hang the hook that records the file before the call, nor the scan.
    #[cfg(unix)]
    #[test]
    fn a_pipe_is_recorded_and_scanned_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("tempdir");
        crate::panel::changes::tests::mkfifo(&dir.path().join("pipe"));
        let cwd = dir.path().to_path_buf();
        let changes = crate::panel::changes::tests::within_seconds(move || {
            let baselines = EditBaselines::default();
            baselines.record(&cwd, "pipe");
            baselines.scan(&cwd)
        });
        assert_eq!(changes, Some(vec![]), "a pipe has no content to compare");
    }

    #[test]
    fn deleted_and_binary_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("gone.txt"), "x\n").expect("write");
        fs::write(dir.path().join("bin.dat"), [0_u8, 1]).expect("write");
        let baselines = EditBaselines::default();
        baselines.record(dir.path(), "gone.txt");
        baselines.record(dir.path(), "bin.dat");
        fs::remove_file(dir.path().join("gone.txt")).expect("rm");
        fs::write(dir.path().join("bin.dat"), [0_u8, 2]).expect("write");
        let changes = baselines.scan(dir.path());
        assert_eq!(changes[0].path, "bin.dat");
        assert_eq!(changes[0].added, None);
        assert_eq!(changes[1].kind, ChangeKind::Deleted);
        assert_eq!(changes[1].removed, Some(1));
        assert_eq!(baselines.diff(dir.path(), &changes[0], 10).len(), 1);
    }
}
