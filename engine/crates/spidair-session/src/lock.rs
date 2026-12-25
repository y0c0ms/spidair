//! The lock that says a session file is open, so that no spidair deletes or rewrites it under that session.
//!
//! A file deleted while another handle has it open stays in the "delete pending" state on Windows: every later open for
//! write fails with access denied, and the file is gone when the last handle closes. So the owner of an open session
//! holds a shared lock on the session's `<file>.lock` sidecar for as long as it is open, and whoever deletes or
//! rewrites the file first takes the exclusive lock, which is refused while any session holds it (in this process or
//! another). The lock is a sidecar, not the session file itself: appends lock the session file on a handle of their
//! own, which must not wait for the open session's hold.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use spidair_types::{Error, Result};

/// The session files this process holds open, with the number of holds on each. A refused claim on one of them is this
/// process's own session, not another spidair's (see [`held_by_another_process`]).
static HELD_HERE: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());

/// The lock file of the session file `path`: `<path>.lock`.
fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn open_lock_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(path))?)
}

/// The shared hold of an open session file, kept by the session for as long as it is open. A claim on the file by
/// another spidair is refused meanwhile, and a claim that is taking the file refuses this hold. Dropping it ends the hold.
#[derive(Debug)]
pub(crate) struct Hold {
    /// The lock file, open while the hold lasts; its shared lock is released by `drop`, under the map's mutex.
    file: File,
    path: PathBuf,
}

/// The map of this process's holds. Its mutex is also held while a hold's OS lock is taken or released, so a check that
/// reads the map and then the OS lock sees a hold of this process in one of the two, never in neither.
fn held_here() -> MutexGuard<'static, BTreeMap<PathBuf, usize>> {
    HELD_HERE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut held = held_here();
        let _ = self.file.unlock();
        if let Some(holds) = held.get_mut(&self.path) {
            *holds -= 1;
            if *holds == 0 {
                held.remove(&self.path);
            }
        }
    }
}

/// Whether another process holds the session file `path` open: a claim on it is refused, and this process has no session
/// open on it (its own holds are not another spidair's).
pub(crate) fn held_by_another_process(path: &Path) -> Result<bool> {
    let held = held_here();
    if held.contains_key(path) {
        return Ok(false);
    }
    Ok(claim(path)?.is_none())
}

pub(crate) fn hold(path: &Path) -> Result<Hold> {
    let file = open_lock_file(path)?;
    let mut held = held_here();
    match file.try_lock_shared() {
        Ok(()) => {
            *held.entry(path.to_path_buf()).or_insert(0) += 1;
            Ok(Hold {
                file,
                path: path.to_path_buf(),
            })
        }
        Err(TryLockError::WouldBlock) => Err(Error::Session(format!(
            "{} is being deleted or rewritten by another spidair",
            path.display()
        ))),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The exclusive claim on the session file `path`, held while it is deleted or rewritten. `Ok(None)` when a session has
/// it open (in this process or another): the file must then not be touched.
pub fn claim(path: &Path) -> Result<Option<Claim>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Claim { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// An exclusive claim on a session file, released when dropped.
#[derive(Debug)]
pub struct Claim {
    /// Kept open: the lock lives as long as the handle.
    _file: File,
}

/// Removes the lock file of the session file `path` once that file is gone. Best effort: a lock file left behind is
/// harmless, the next claim or hold makes it again.
pub fn remove_lock_file(path: &Path) {
    let _ = fs::remove_file(lock_path(path));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn an_open_session_refuses_a_claim_until_it_is_closed() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        let hold = hold(&path).expect("hold");
        assert!(claim(&path).expect("claim").is_none(), "open: not claimable");
        drop(hold);
        assert!(claim(&path).expect("claim").is_some(), "closed: claimable");
    }

    #[test]
    fn a_claim_refuses_a_session_that_opens_meanwhile() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        let claim = claim(&path).expect("claim").expect("first claim");
        let refused = hold(&path).expect_err("a claim being taken refuses the hold");
        assert!(refused.to_string().contains("deleted or rewritten"), "{refused}");
        drop(claim);
        hold(&path).expect("hold after the claim");
    }

    #[test]
    fn two_sessions_hold_one_file_together() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        let first = hold(&path).expect("first");
        let second = hold(&path).expect("second");
        assert!(claim(&path).expect("claim").is_none());
        drop((first, second));
    }

    /// A hold of this process changes while another thread asks whether another process holds the file. The answer is
    /// never "another process": between a hold's OS lock and its map entry, or between the map removal and the unlock, the
    /// file is held by this process only and must still read as this process's own.
    /// Takes and drops holds of `path` until `stop` is set. A claim of the checker may be taking the file for a moment, so
    /// a hold that is refused is not an error here.
    fn churn_holds(path: &Path, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            drop(hold(path));
        }
    }

    #[test]
    fn a_hold_of_this_process_is_never_read_as_another_process_while_it_changes() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        fs::write(&path, "x").expect("session file");
        let stop = Arc::new(AtomicBool::new(false));
        let churn = {
            let (path, stop) = (path.clone(), Arc::clone(&stop));
            std::thread::spawn(move || churn_holds(&path, &stop))
        };
        for _ in 0..20_000 {
            assert!(
                !held_by_another_process(&path).expect("the check"),
                "this process's own hold read as another process's"
            );
        }
        stop.store(true, Ordering::Relaxed);
        churn.join().expect("the churn thread");
    }

    #[test]
    fn removing_the_lock_file_leaves_the_session_file_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        fs::write(&path, "x").expect("session file");
        drop(hold(&path).expect("hold"));
        remove_lock_file(&path);
        assert!(!lock_path(&path).exists());
        assert!(path.exists());
    }
}
