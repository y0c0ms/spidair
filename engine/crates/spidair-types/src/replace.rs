//! Replacing a side file (a session's `.idx`, a checkpoint) by a rename. On Windows a rename over a file that another handle has
//! open fails with access denied or a sharing violation, now and then: the helper retries those a few times with a
//! short backoff. Any other error, or the last failed try, is returned and the old file stays as it was.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// Tries of a rename that fails with a busy file, the first included.
const TRIES: usize = 5;
/// The pause before each retry: `BACKOFF[i]` after try `i`.
const BACKOFF: [Duration; TRIES - 1] = [
    Duration::from_millis(20),
    Duration::from_millis(80),
    Duration::from_millis(160),
    Duration::from_millis(320),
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
                pause(BACKOFF[tries]);
                tries += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Writes made in this process, for [`temp_beside`]'s names.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A temp file name beside `path` that no other write uses: the process id and a counter. Two writers of one file (two
/// threads, or two processes) then never write one temp file, and a rename never moves the other's half-written one into
/// place.
pub fn temp_beside(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// `ERROR_ACCESS_DENIED` (5) and `ERROR_SHARING_VIOLATION` (32): what a rename over a file another handle holds returns.
fn is_busy(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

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

    #[test]
    fn a_busy_rename_that_fails_twice_then_succeeds_is_retried() {
        let rename = scripted(vec![busy(), sharing()]);
        let pauses = RefCell::new(Vec::new());
        let result = replace_file_with(Path::new("a.tmp"), Path::new("a"), rename, |d| {
            pauses.borrow_mut().push(d);
        });
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(*pauses.borrow(), BACKOFF[..2], "one pause per failed try");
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
        assert_eq!(*pauses.borrow(), BACKOFF, "no pause after the last try");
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
}
