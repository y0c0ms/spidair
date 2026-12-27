//! The one way to change a settings file (`settings.json`, `models.json`, `mcp.json`, `trust.json`, the notes file of a PDF, …).
//!
//! A session and a command, or two sessions, change one file at the same time. Each writer that reads the file, changes what it
//! read and writes that back loses what the other wrote in between. So every writer goes through [`change_text`] or
//! [`change_object`]: take the lock of the file, read it again, change it, write a temp file beside it, rename that over it.
//! A symlink stays a symlink: the file it points to is locked and replaced.
//!
//! The change is a function of what the file holds now. Set the one key that the user changed; do not write back a value that
//! was read before the call. The function must not change a second settings file whose writer may hold this one.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::replace::{replace_file, temp_beside, write_lock_path};

/// How long a writer waits for the one that holds the lock. A write takes a few milliseconds, so a longer wait means that
/// the holder is stopped, and the user is told instead of a session that hangs.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The pause between two tries to take the lock.
const LOCK_POLL: Duration = Duration::from_millis(5);
/// Symlinks followed from a settings file to the file that is written; more is a loop.
const MAX_LINKS: usize = 40;

/// Who may read the file, and what may stay beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// The user's settings: the file keeps its permissions, a new one is the owner's alone (a setting may be a token). Its
    /// lock file, `<file>.wlock`, stays beside it, as that of a [`Secret`](Self::Secret) does.
    Settings,
    /// Keys and logins: the owner's alone at every write, whatever the permissions were.
    Secret,
    /// A file beside the user's documents: it keeps its permissions, a new one has the usual ones. No lock file stays beside
    /// it (on Windows one does).
    Document,
}

/// Why a settings file was not changed. The file is as it was.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    /// The file is there and cannot be read.
    #[error("cannot read {}: {error}", path.display())]
    Read {
        /// The file, as the caller named it.
        path: PathBuf,
        /// What the system said.
        error: io::Error,
    },
    /// The file is not JSON, or not an object.
    #[error("{} is not a JSON object{}; nothing was changed", path.display(), at.map(|line| format!(" (line {line})")).unwrap_or_default())]
    NotAnObject {
        /// The file, as the caller named it.
        path: PathBuf,
        /// The line where it stops being JSON; `None` for JSON that is not an object.
        at: Option<usize>,
    },
    /// Another process has held the lock for the whole wait.
    #[error("{} is in use by another process; nothing was changed", path.display())]
    Busy {
        /// The file, as the caller named it.
        path: PathBuf,
    },
    /// The file cannot be written.
    #[error("cannot write {}: {error}", path.display())]
    Write {
        /// The file, as the caller named it.
        path: PathBuf,
        /// What the system said.
        error: io::Error,
    },
}

impl From<ChangeError> for String {
    fn from(e: ChangeError) -> Self {
        e.to_string()
    }
}

impl From<ChangeError> for crate::Error {
    fn from(e: ChangeError) -> Self {
        Self::Config(e.to_string())
    }
}

/// Changes the text of the file at `path` under its lock. `change` gets the text as it is now (`None`: there is no file) and
/// returns the new text, or `None` to leave the file alone, with the result of the call. An error leaves the file alone too.
pub fn change_text<R, E: From<ChangeError>>(
    path: &Path,
    kind: FileKind,
    change: impl FnOnce(Option<&str>) -> Result<(Option<String>, R), E>,
) -> Result<R, E> {
    change_text_within(path, kind, LOCK_WAIT, change)
}

fn change_text_within<R, E: From<ChangeError>>(
    path: &Path,
    kind: FileKind,
    wait: Duration,
    change: impl FnOnce(Option<&str>) -> Result<(Option<String>, R), E>,
) -> Result<R, E> {
    let write_error = |error| ChangeError::Write {
        path: path.to_owned(),
        error,
    };
    let target = link_target(path).map_err(write_error)?;
    if let Some(dir) = parent_of(&target) {
        fs::create_dir_all(dir).map_err(write_error)?;
    }
    let lock = Lock::take(&target, kind, wait)
        .map_err(write_error)?
        .ok_or_else(|| ChangeError::Busy { path: path.to_owned() })?;
    let now = match crate::open_shared(&target).and_then(io::read_to_string) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(ChangeError::Read {
                path: path.to_owned(),
                error,
            }
            .into());
        }
    };
    let (new, result) = change(now.as_deref())?;
    if let Some(text) = new.filter(|text| Some(text) != now.as_ref()) {
        write_over(&target, &text, kind).map_err(write_error)?;
    }
    drop(lock);
    Ok(result)
}

/// Changes the JSON object in the file at `path` under its lock. `change` gets the object as the file has it now (an empty one
/// when there is no file). The file is written only when `change` changed something and returned `Ok`. A file that is not a
/// JSON object is an error and stays as it is. The byte order mark and the line ends stay; the keys come out sorted.
pub fn change_object<R, E: From<ChangeError>>(
    path: &Path,
    kind: FileKind,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<R, E>,
) -> Result<R, E> {
    change_text(path, kind, |text| {
        let before = parse_object(path, text)?;
        let mut object = before.clone();
        let result = change(&mut object)?;
        let new = (object != before).then(|| object_text(&object, text));
        Ok((new, result))
    })
}

/// The JSON object in the file at `path`, by the rules of [`change_object`]: a missing file is an empty object.
pub fn read_object(path: &Path) -> Result<Map<String, Value>, ChangeError> {
    match crate::open_shared(path).and_then(io::read_to_string) {
        Ok(text) => parse_object(path, Some(&text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(ChangeError::Read {
            path: path.to_owned(),
            error,
        }),
    }
}

/// Sets `object[path[0]][path[1]]...` to `new`. What is on the way and is not an object becomes one; the other keys stay.
pub fn set_path<K: AsRef<str>>(object: &mut Map<String, Value>, path: &[K], new: Value) {
    match path {
        [] => {}
        [last] => {
            object.insert(last.as_ref().to_owned(), new);
        }
        [key, rest @ ..] => set_path(object_at(object, key.as_ref()), rest, new),
    }
}

/// The object at `key`, made there when `key` is missing or holds something else.
pub fn object_at<'a>(object: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let slot = object.entry(key).or_insert(Value::Null);
    if !slot.is_object() {
        *slot = Value::Object(Map::new());
    }
    match slot {
        Value::Object(inner) => inner,
        _ => unreachable!("made an object above"),
    }
}

/// Replaces the file at `path` by `text`: a temp file beside it, then a rename; a symlink is followed. It takes no lock and reads
/// nothing, so it is only for a writer that holds a lock of its own around its read and this write (`auth.json`, whose lock
/// other programs know), or that owns the file alone.
pub fn write_whole(path: &Path, text: &str, kind: FileKind) -> io::Result<()> {
    let target = link_target(path)?;
    if let Some(dir) = parent_of(&target) {
        fs::create_dir_all(dir)?;
    }
    write_over(&target, text, kind)
}

fn parse_object(path: &Path, text: Option<&str>) -> Result<Map<String, Value>, ChangeError> {
    let Some(text) = text else {
        return Ok(Map::new());
    };
    let not_an_object = |at| ChangeError::NotAnObject {
        path: path.to_owned(),
        at,
    };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(not_an_object(None)),
        Err(e) => Err(not_an_object(Some(e.line()))),
    }
}

/// `object` as the file holds it: indented, a line end at the end, with the byte order mark and the line ends of `old`.
fn object_text(object: &Map<String, Value>, old: Option<&str>) -> String {
    let old = old.unwrap_or_default();
    // The alternate form of a JSON value is the indented one, and it cannot fail.
    let mut text = format!("{:#}\n", Value::Object(object.clone()));
    if old.contains("\r\n") {
        text = text.replace('\n', "\r\n");
    }
    if old.starts_with('\u{feff}') {
        text.insert(0, '\u{feff}');
    }
    text
}

/// The file that a write to `path` changes: `path` itself, or where its symlinks lead (which may not be there yet).
fn link_target(path: &Path) -> io::Result<PathBuf> {
    let mut at = path.to_owned();
    for _ in 0..MAX_LINKS {
        let Ok(to) = fs::read_link(&at) else {
            return Ok(at);
        };
        at = match at.parent() {
            Some(dir) => dir.join(to),
            None => to,
        };
    }
    Err(io::Error::other("too many symbolic links"))
}

fn parent_of(path: &Path) -> Option<&Path> {
    path.parent().filter(|dir| !dir.as_os_str().is_empty())
}

/// Writes `text` to a temp file beside `target` and renames it over `target`. A failure removes the temp file.
fn write_over(target: &Path, text: &str, kind: FileKind) -> io::Result<()> {
    let tmp = temp_beside(target);
    let old = fs::metadata(target).ok().map(|meta| meta.permissions());
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // A file that takes the old one's permissions is the owner's alone until it has them.
    #[cfg(unix)]
    if kind != FileKind::Document || old.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    let written = options.open(&tmp).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        if let Some(old) = old.filter(|_| kind != FileKind::Secret) {
            file.set_permissions(old)?;
        }
        file.sync_all()?;
        drop(file);
        replace_file(&tmp, target)
    });
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// The lock of one file, held from before it is read until after it was replaced: `<file>.wlock`, as
/// [`lock_for_write`](crate::lock_for_write) names it.
struct Lock {
    /// The open lock file: closing it gives the lock back, also when the process dies.
    file: Option<File>,
    /// The lock file, when it goes away with the lock.
    remove: Option<PathBuf>,
}

impl Lock {
    /// Takes the lock of `target`. `None`: another holder did not give it back within `wait`.
    fn take(target: &Path, kind: FileKind, wait: Duration) -> io::Result<Option<Self>> {
        let path = write_lock_path(target);
        let since = Instant::now();
        loop {
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)?;
            if locks(&file, &path)? {
                return Ok(Some(Self {
                    file: Some(file),
                    remove: (cfg!(unix) && kind == FileKind::Document).then_some(path),
                }));
            }
            if since.elapsed() >= wait {
                return Ok(None);
            }
            thread::sleep(LOCK_POLL);
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Removed while it is held: a writer that waits on this file finds after its turn that the path has another one, and takes that.
        if let Some(path) = self.remove.take() {
            let _ = fs::remove_file(path);
        }
        self.file.take();
    }
}

/// Locks the open `file` when nobody holds it and it is still the lock file at `path`. When the holder before removed it, the next
/// try opens the one that is there now.
fn locks(file: &File, path: &Path) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(is_file_at(file, path)),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Whether `path` still names the open `file`. The holder before may have removed it between the open and the lock.
#[cfg(unix)]
fn is_file_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let ids = |meta: fs::Metadata| (meta.dev(), meta.ino());
    match (file.metadata(), fs::metadata(path)) {
        (Ok(open), Ok(there)) => ids(open) == ids(there),
        _ => false,
    }
}

/// Lock files are not removed here, so the path always names the open one.
#[cfg(not(unix))]
fn is_file_at(_file: &File, _path: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_writer_that_never_ends_is_an_error_and_not_a_hang() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, "{}").unwrap();
        let held = crate::lock_for_write(&file).unwrap();
        let change = |_: Option<&str>| Ok::<_, ChangeError>((Some("lost".to_owned()), ()));
        let refused = change_text_within(&file, FileKind::Settings, Duration::from_millis(30), change).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!("{} is in use by another process; nothing was changed", file.display())
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
        drop(held);
        change_text_within(&file, FileKind::Settings, Duration::from_millis(30), change).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "lost");
    }

    /// The holder removes the lock file of a document while another writer has it open: that writer must not go on with it.
    #[cfg(unix)]
    #[test]
    fn a_lock_file_that_was_removed_is_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wlock");
        let first = File::create(&path).unwrap();
        assert!(is_file_at(&first, &path));
        fs::remove_file(&path).unwrap();
        assert!(!is_file_at(&first, &path), "nothing is there");
        let _second = File::create(&path).unwrap();
        assert!(!is_file_at(&first, &path), "another file is there");
    }

    /// Adds `key` to the file, holding its lock for `hold`; false when the save was refused.
    fn add(file: &Path, key: &str, hold: Duration, wait: Duration) -> bool {
        let saved = change_text_within(file, FileKind::Settings, wait, |old| {
            thread::sleep(hold);
            Ok::<_, ChangeError>((Some(format!("{}{key}\n", old.unwrap_or_default())), ()))
        });
        match saved {
            Ok(()) => true,
            Err(ChangeError::Busy { .. }) => false,
            Err(e) => panic!("{e}"),
        }
    }

    /// Sessions that save without a pause leave the lock free for a moment between two saves. Whoever waits has its turn then, and
    /// is not refused because others came first again and again.
    #[test]
    fn a_waiting_writer_has_its_turn_while_others_save_without_a_pause() {
        let dir = tempfile::tempdir().unwrap();
        let file = &dir.path().join("settings.json");
        let ended = &std::sync::atomic::AtomicBool::new(false);
        let hold = Duration::from_millis(10);
        let refused = thread::scope(|scope| {
            for writer in 0..2 {
                scope.spawn(move || {
                    while !ended.load(std::sync::atomic::Ordering::SeqCst) {
                        add(file, &format!("busy-{writer}"), hold, LOCK_WAIT);
                    }
                });
            }
            thread::sleep(hold);
            let refused = (0..10).filter(|n| !add(file, &format!("turn-{n}"), Duration::ZERO, Duration::from_secs(1)));
            let refused = refused.count();
            ended.store(true, std::sync::atomic::Ordering::SeqCst);
            refused
        });
        assert_eq!(refused, 0, "of 10 saves");
    }

    /// Under more writers than the wait allows for, each save is in the file or its writer was told that it is not.
    #[test]
    fn a_save_is_in_the_file_or_its_writer_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let file = &dir.path().join("settings.json");
        let hold = Duration::from_millis(5);
        let told: Vec<(String, bool)> = thread::scope(|scope| {
            let writers: Vec<_> = (0..6)
                .map(|writer| {
                    let save = move |n: usize| {
                        let key = format!("{writer}-{n}");
                        let saved = add(file, &key, hold, Duration::from_millis(15));
                        (key, saved)
                    };
                    scope.spawn(move || (0..25).map(save).collect::<Vec<_>>())
                })
                .collect();
            writers.into_iter().flat_map(|writer| writer.join().unwrap()).collect()
        });
        let text = fs::read_to_string(file).unwrap();
        let mut there: Vec<&str> = text.lines().collect();
        let mut saved: Vec<&str> = told
            .iter()
            .filter(|(_, saved)| *saved)
            .map(|(key, _)| key.as_str())
            .collect();
        there.sort_unstable();
        saved.sort_unstable();
        assert_eq!(there, saved);
        assert!(saved.len() < told.len(), "control: some saves were refused");
        assert!(
            add(file, "after", hold, LOCK_WAIT),
            "a writer that gave up holds nothing"
        );
    }
}
