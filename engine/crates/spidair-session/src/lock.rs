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
use std::thread;
use std::time::{Duration, Instant};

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

/// How long [`hold`] waits while the exclusive lock is taken, and the pause between two tries.
const HOLD_WAIT: Duration = Duration::from_millis(300);
const HOLD_PAUSE: Duration = Duration::from_millis(10);
/// How long an open waits for a rewrite of the file to end (see [`hold_for_open`]): a session of a hundred megabytes is written and
/// synced in a few seconds, on a slow disk too.
const OPEN_WAIT: Duration = Duration::from_secs(15);

/// Takes the shared hold of the session file `path`. The exclusive lock may be another spidair's check whether the file is
/// open elsewhere (see [`held_by_another_process`]), which lasts a moment: the hold waits for that. One that stays is a
/// delete or a rewrite, and the hold is refused.
pub(crate) fn hold(path: &Path) -> Result<Hold> {
    hold_within(path, HOLD_WAIT)
}

/// [`hold`] for a session that is being opened: another spidair may be migrating the file or bringing an import up to date, and
/// the open waits for the end of that.
pub(crate) fn hold_for_open(path: &Path) -> Result<Hold> {
    hold_within(path, OPEN_WAIT)
}

fn hold_within(path: &Path, wait: Duration) -> Result<Hold> {
    let until = Instant::now() + wait;
    loop {
        if let Some(hold) = try_hold(path)? {
            return Ok(hold);
        }
        if Instant::now() >= until {
            return Err(Error::Session(format!(
                "{} is being deleted or rewritten by another spidair",
                path.display()
            )));
        }
        thread::sleep(HOLD_PAUSE);
    }
}

/// One try of [`hold`]: `None` while the exclusive lock is taken. The lock file is opened again each time, since a delete
/// removes it.
fn try_hold(path: &Path) -> Result<Option<Hold>> {
    let file = open_lock_file(path)?;
    let mut held = held_here();
    match file.try_lock_shared() {
        Ok(()) => {
            *held.entry(path.to_path_buf()).or_insert(0) += 1;
            Ok(Some(Hold {
                file,
                path: path.to_path_buf(),
            }))
        }
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// The exclusive claim on the session file `path`, held while it is deleted or rewritten. `Ok(None)` when a session has
/// it open (in this process or another): the file must then not be touched.
pub fn claim(path: &Path) -> Result<Option<Claim>> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Claim { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// An exclusive claim on a session file, released when dropped.
#[derive(Debug)]
pub struct Claim {
    /// The lock file, open while the claim lasts.
    file: File,
}

impl Drop for Claim {
    /// Unlocks, not only closes: a child process that is being started holds a copy of the handle until it runs its own
    /// program, and the lock would last as long as that copy.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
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
        // The other session still holds it, and it is this process's own hold.
        drop(first);
        assert!(claim(&path).expect("claim").is_none());
        assert!(!held_by_another_process(&path).expect("checked"));
        drop(second);
        assert!(claim(&path).expect("claim").is_some());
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
            thread::spawn(move || churn_holds(&path, &stop))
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

    /// A child process that is being started holds a copy of every handle until it runs its own program.
    #[test]
    fn a_dropped_claim_is_over_although_a_copy_of_its_handle_is_open() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        let taken = claim(&path).expect("claim").expect("nobody has it");
        let copy = taken.file.try_clone().expect("a copy of the handle");
        assert!(claim(&path).expect("claim").is_none(), "it is taken");
        drop(taken);
        assert!(claim(&path).expect("claim").is_some(), "it is free");
        drop(copy);
    }

    /// The variable that makes [`two_processes_that_open_one_session_at_once_both_open_it`] a child of itself.
    const CHILD: &str = "SPIDAIR_TEST_LOCK_CHILD";

    /// What [`crate::Session::open`] does with the lock, 5,000 times; the errors it met.
    fn open_and_close_many(path: &Path) -> Vec<String> {
        (0..5_000)
            .filter_map(|_| {
                held_by_another_process(path)
                    .and_then(|_| hold(path))
                    .err()
                    .map(|e| e.to_string())
            })
            .collect()
    }

    /// Two panes start on one session at once. The check whether it is open elsewhere takes the exclusive lock for a moment;
    /// the other pane's open must not fail on it. Two processes, since one process's holds and checks exclude each other.
    #[test]
    fn two_processes_that_open_one_session_at_once_both_open_it() {
        if let Some(path) = std::env::var_os(CHILD) {
            let errors = open_and_close_many(Path::new(&path));
            assert!(
                errors.is_empty(),
                "{} of 5000 opens failed: {}",
                errors.len(),
                errors[0]
            );
            return;
        }
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("s_1.jsonl");
        let child = || {
            std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args([
                    "--exact",
                    "lock::tests::two_processes_that_open_one_session_at_once_both_open_it",
                ])
                .env(CHILD, &path)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("a child")
        };
        for child in [child(), child()] {
            let out = child.wait_with_output().expect("the child's end");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        }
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
