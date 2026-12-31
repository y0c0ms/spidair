//! Serialises mutations of the same file; different files still change in parallel (Pi's `file-mutation-queue.js`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

type Locks = Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>;

fn locks() -> &'static Locks {
    static LOCKS: std::sync::OnceLock<Locks> = std::sync::OnceLock::new();
    LOCKS.get_or_init(Locks::default)
}

/// Held while a tool changes a file; dropping it lets the next mutation of the file run.
pub(crate) struct FileLock {
    key: PathBuf,
    guard: Option<OwnedMutexGuard<()>>,
}

/// Waits until no other tool is changing `path` (symlinks resolved when the file exists), then locks it.
pub(crate) async fn lock_file(path: &Path) -> FileLock {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mutex = {
        let mut map = locks().lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(map.entry(key.clone()).or_default())
    };
    FileLock {
        key,
        guard: Some(mutex.lock_owned().await),
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let mut map = locks().lock().unwrap_or_else(PoisonError::into_inner);
        self.guard.take();
        // Only the map holds the mutex: nobody waits for this file, so forget it.
        if map.get(&self.key).is_some_and(|m| Arc::strong_count(m) == 1) {
            map.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    async fn lock_owned(path: PathBuf) -> FileLock {
        lock_file(&path).await
    }

    #[tokio::test]
    async fn same_file_waits_other_file_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let first = lock_file(&a).await;
        let other = tokio::time::timeout(Duration::from_millis(50), lock_file(&dir.path().join("b"))).await;
        assert!(other.is_ok());
        let waiter = tokio::spawn(lock_owned(a.clone()));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        drop(first);
        drop(waiter.await.unwrap());
        assert!(!locks().lock().unwrap().contains_key(&a));
    }
}
