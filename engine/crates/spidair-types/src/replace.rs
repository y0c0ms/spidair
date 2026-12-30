//! Replacing a side file (a session's `.idx`, a checkpoint, a config) by a rename. On Windows a rename over a file that another
//! handle has open fails with access denied or a sharing violation, now and then: the helper retries those for about a second
//! with a jittered backoff. Any other error, or the last failed try, is returned and the old file stays as it was.
//!
//! A reader of such a file opens it with [`open_shared`], which shares delete too: a reader that holds the file open does not
//! refuse the rename. A writer of a file that several processes write takes [`lock_for_write`] around its write and rename,
//! so two processes never rename onto one target at once.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Tries of a rename that fails with a busy file, the first included.
const TRIES: usize = 8;
/// The pause before each retry: `BACKOFF[i]` after try `i` (before the jitter of [`jittered`]), 860 ms in all. A reader that
/// has the target open holds it for a few milliseconds, and eight writers of one file in two processes outlasted the first
/// 0.6 s (the `llama_swap` and models.json stress runs of 2026-12-20: 9 of 360 runs still failed).
const BACKOFF: [Duration; TRIES - 1] = [
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(120),
    Duration::from_millis(160),
    Duration::from_millis(200),
    Duration::from_millis(240),
];

/// Renames `tmp` over `dst`. On Windows a busy `dst` (see the module doc) is retried; elsewhere the rename is tried once.
/// A failure names both paths: `rename <tmp> -> <dst>: <os error>`.
pub fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    let renamed = if cfg!(windows) {
        replace_file_with(tmp, dst, |from, to| fs::rename(from, to), thread::sleep)
    } else {
        fs::rename(tmp, dst)
    };
    renamed.map_err(|e| io::Error::new(e.kind(), format!("rename {} -> {}: {e}", tmp.display(), dst.display())))
}

/// [`replace_file`] with the rename and the pause injected: the retry rules are tested on any platform.
fn replace_file_with(
    tmp: &Path,
    dst: &Path,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
    mut pause: impl FnMut(Duration),
) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match rename(tmp, dst) {
            Ok(()) => return Ok(()),
            Err(e) if is_busy(&e) && tries + 1 < TRIES => {
                pause(jittered(BACKOFF[tries]));
                tries += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// `base` scaled to 75 to 125 per cent by the clock's nanoseconds: writers that retry together do not retry in step.
fn jittered(base: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    base * (75 + nanos % 51) / 100
}

/// Opens `path` to read it. Use it for every reader of a file that a writer replaces by [`replace_file`]. On Windows the
/// handle shares read, write and delete (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`); the std default lacks
/// delete, and then the replacing rename is refused while the reader holds the file. Elsewhere this is `File::open`.
pub fn open_shared(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, SHARE_READ_WRITE_DELETE);
    options.open(path)
}

/// `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`: what [`open_shared`] asks Windows for.
#[cfg(windows)]
const SHARE_READ_WRITE_DELETE: u32 = 0x1 | 0x2 | 0x4;

/// Writes made in this process, for [`temp_beside`]'s names.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The exclusive cross-process lock of a shared file, held by [`lock_for_write`] until it drops. It is released by the OS when
/// the process exits.
#[derive(Debug)]
pub struct WriteLock {
    _file: File,
}

/// Takes the write lock of `path`: `<path>.wlock` beside it (not `.lock`: the auth store and the models file already use a
/// `<path>.lock` directory, the Node proper-lockfile convention), locked exclusively, waiting for the writer that holds it. The
/// writer holds it from before its temp file is written until after the rename; readers do not take it. The lock file is
/// never renamed, so it can be held across the rename.
pub fn lock_for_write(path: &Path) -> io::Result<WriteLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(write_lock_path(path))?;
    file.lock()?;
    Ok(WriteLock { _file: file })
}

/// [`lock_for_write`] without waiting: `None` while another writer holds the lock.
pub fn try_lock_for_write(path: &Path) -> io::Result<Option<WriteLock>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(write_lock_path(path))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(WriteLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// The lock file of `path` (see [`lock_for_write`]).
pub(crate) fn write_lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".wlock");
    PathBuf::from(name)
}

/// A temp file name beside `path` that no other write uses: the process id and a counter. Two writers of one file (two
/// threads, or two processes) then never write one temp file, and a rename never moves the other's half-written one into
/// place.
pub fn temp_beside(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// Creates `tmp`, the new file that [`replace_file`] is to put in the place of a file, with the permissions `like` has: the file
/// that is replaced, or the one whose content the new file repeats. A rename leaves the new file's permissions, so a file that
/// was the owner's alone would be readable for others after it. With no file at `like`, `tmp` gets the usual permissions.
///
/// # Errors
/// `tmp` is there already, or cannot be created.
pub fn create_like(tmp: &Path, like: &Path) -> io::Result<File> {
    // Windows has only the read-only bit, and a rename over a read-only file fails there anyway.
    let keep = fs::metadata(like).ok().filter(|_| cfg!(unix));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // The owner's alone until it has the permissions of `like`.
    #[cfg(unix)]
    if keep.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    let file = options.open(tmp)?;
    if let Some(keep) = keep {
        file.set_permissions(keep.permissions())?;
    }
    Ok(file)
}

/// `ERROR_ACCESS_DENIED` (5) and `ERROR_SHARING_VIOLATION` (32): what a rename over a file another handle holds returns.
fn is_busy(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The new file is what others may read of the old one, no more and no less, and never replaces a file that is there.
    #[cfg(unix)]
    #[test]
    fn a_file_made_like_another_has_its_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let (old, tmp) = (dir.path().join("old"), dir.path().join("tmp"));
        fs::write(&old, "old").unwrap();
        for bits in [0o600, 0o640, 0o664] {
            set_mode(&old, bits);
            drop(create_like(&tmp, &old).unwrap());
            assert_eq!(mode(&tmp), bits);
            assert!(create_like(&tmp, &old).is_err(), "it is there already");
            fs::remove_file(&tmp).unwrap();
        }
        drop(create_like(&tmp, &dir.path().join("none")).unwrap());
        fs::write(dir.path().join("usual"), "").unwrap();
        assert_eq!(
            mode(&tmp),
            mode(&dir.path().join("usual")),
            "a new file gets the usual permissions"
        );
    }

    #[test]
    fn each_temp_name_beside_a_file_is_its_own() {
        let path = Path::new("/work/state.json");
        let first = temp_beside(path);
        let second = temp_beside(path);
        assert_ne!(first, second, "two writes of one file get two temp names");
        assert_eq!(
            first.parent(),
            path.parent(),
            "the temp file is in the file's directory"
        );
    }

    fn busy() -> io::Error {
        io::Error::from_raw_os_error(5)
    }

    fn sharing() -> io::Error {
        io::Error::from_raw_os_error(32)
    }

    /// Renames that fail with `errors` in turn, then succeed.
    fn scripted(errors: Vec<io::Error>) -> impl FnMut(&Path, &Path) -> io::Result<()> {
        let mut errors = errors.into_iter();
        move |_: &Path, _: &Path| errors.next().map_or(Ok(()), Err)
    }

    /// Whether `pause` is `base` within the jitter of [`jittered`] (75 to 125 per cent).
    fn within_jitter(pause: Duration, base: Duration) -> bool {
        pause >= base * 75 / 100 && pause <= base * 125 / 100
    }

    #[test]
    fn a_busy_rename_that_fails_twice_then_succeeds_is_retried() {
        let rename = scripted(vec![busy(), sharing()]);
        let pauses = RefCell::new(Vec::new());
        let result = replace_file_with(Path::new("a.tmp"), Path::new("a"), rename, |d| {
            pauses.borrow_mut().push(d);
        });
        assert!(result.is_ok(), "{result:?}");
        let pauses = pauses.borrow();
        assert_eq!(pauses.len(), 2, "one pause per failed try");
        assert!(
            pauses.iter().zip(BACKOFF).all(|(p, base)| within_jitter(*p, base)),
            "{pauses:?}"
        );
    }

    #[test]
    fn the_retry_budget_is_about_a_second() {
        let total: Duration = BACKOFF.iter().sum();
        assert!(
            total >= Duration::from_millis(800) && total <= Duration::from_millis(1000),
            "{total:?}"
        );
    }

    #[test]
    fn a_rename_that_fails_with_another_error_is_not_retried() {
        let not_found = io::Error::from_raw_os_error(2);
        let rename = scripted(vec![not_found, busy()]);
        let pauses = RefCell::new(Vec::new());
        let err = replace_file_with(Path::new("a.tmp"), Path::new("a"), rename, |d| {
            pauses.borrow_mut().push(d);
        })
        .expect_err("a missing source is not retried");
        assert_eq!(err.raw_os_error(), Some(2));
        assert!(pauses.borrow().is_empty());
    }

    #[test]
    fn an_exhausted_retry_returns_the_last_error_after_all_tries() {
        let renames = RefCell::new(0);
        let pauses = RefCell::new(Vec::new());
        let rename = |_: &Path, _: &Path| {
            *renames.borrow_mut() += 1;
            Err(busy())
        };
        let err = replace_file_with(Path::new("a.tmp"), Path::new("a"), rename, |d| {
            pauses.borrow_mut().push(d);
        })
        .expect_err("still busy");
        assert_eq!(err.raw_os_error(), Some(5));
        assert_eq!(*renames.borrow(), TRIES, "every try is made");
        let pauses = pauses.borrow();
        assert_eq!(pauses.len(), TRIES - 1, "no pause after the last try");
        assert!(
            pauses.iter().zip(BACKOFF).all(|(p, base)| within_jitter(*p, base)),
            "{pauses:?}"
        );
    }

    #[test]
    fn an_exhausted_replace_keeps_the_old_file() {
        let dir = tempfile::tempdir().expect("dir");
        let dst: PathBuf = dir.path().join("s.jsonl.idx");
        let tmp: PathBuf = dir.path().join("s.jsonl.idx.tmp");
        fs::write(&dst, "old").expect("old");
        fs::write(&tmp, "new").expect("new");
        let rename = |_: &Path, _: &Path| Err(busy());
        replace_file_with(&tmp, &dst, rename, |_| {}).expect_err("busy every try");
        assert_eq!(fs::read_to_string(&dst).expect("old file"), "old");
    }

    // Unix renames over an open file whatever the reader asked for.
    #[cfg(windows)]
    #[test]
    fn a_reader_that_holds_the_target_open_does_not_refuse_the_rename() {
        let dir = tempfile::tempdir().expect("dir");
        let dst = dir.path().join("config.json");
        let tmp = dir.path().join("config.json.tmp");
        fs::write(&dst, "old").expect("old");
        fs::write(&tmp, "new").expect("new");
        let reader = open_shared(&dst).expect("a reader opens the target");
        replace_file(&tmp, &dst).expect("the rename is not refused while the reader holds the target");
        drop(reader);
        assert_eq!(fs::read_to_string(&dst).expect("new file"), "new");
    }

    #[test]
    fn replace_file_renames_the_temp_file_over_the_target() {
        let dir = tempfile::tempdir().expect("dir");
        let dst = dir.path().join("s.jsonl.idx");
        let tmp = dir.path().join("s.jsonl.idx.tmp");
        fs::write(&dst, "old").expect("old");
        fs::write(&tmp, "new").expect("new");
        replace_file(&tmp, &dst).expect("replaced");
        assert_eq!(fs::read_to_string(&dst).expect("new file"), "new");
        assert!(!tmp.exists());
    }
    #[test]
    fn a_taken_write_lock_is_refused_once_and_free_after() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.bin");
        let held = lock_for_write(&path).expect("lock");
        assert!(
            try_lock_for_write(&path).ok().flatten().is_none(),
            "another writer holds it"
        );
        drop(held);
        assert!(try_lock_for_write(&path).expect("try").is_some(), "free again");
    }
}
