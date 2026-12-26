//! Which of the folders the Files tab lists are there. A folder can be on a network drive whose host is gone: the system
//! then takes tens of seconds to say so, or never does, and the thread that asked waits as long. So each folder is asked
//! about on a thread of its own, and the screen's thread waits [`GLANCE`] at most: a folder of this machine answers in that
//! time, and one that does not is drawn as still being read until it answers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use spidair_types::startup_steps::behind;

/// How long the screen's thread waits for the answers.
const GLANCE: Duration = Duration::from_millis(50);
/// A folder that has not answered by then is drawn as one that does not. It is still listed when it answers later.
pub(super) const LIMIT: Duration = Duration::from_secs(3);

/// What is known of a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum There {
    /// It is a folder.
    Yes,
    /// Nothing is there, or no folder.
    No,
    /// It was asked and has not answered yet.
    Asked,
    /// It has not answered for [`LIMIT`].
    Silent,
}

/// One folder: its last answer, and since when it is being asked again.
#[derive(Debug, Default)]
struct Known {
    is_dir: Option<bool>,
    asked: Option<Instant>,
    /// It was drawn as one that does not answer.
    silent: bool,
}

/// The folders asked about. See the [module docs](self).
pub(super) struct Folders {
    known: HashMap<PathBuf, Known>,
    is_dir: fn(&Path) -> bool,
    tx: Sender<(PathBuf, bool)>,
    rx: Receiver<(PathBuf, bool)>,
}

impl Default for Folders {
    fn default() -> Self {
        Self::asking(Path::is_dir)
    }
}

impl Folders {
    /// Folders asked about with `is_dir` (a stand-in for the disk in tests).
    pub(super) fn asking(is_dir: fn(&Path) -> bool) -> Self {
        let (tx, rx) = channel();
        Self {
            known: HashMap::new(),
            is_dir,
            tx,
            rx,
        }
    }

    /// Asks about every folder of `paths` again and waits [`GLANCE`] for the answers. One that still owes its last answer is
    /// not asked twice.
    pub(super) fn ask<'a>(&mut self, paths: impl IntoIterator<Item = &'a Path>) {
        let now = Instant::now();
        for path in paths {
            let known = self.known.entry(path.to_path_buf()).or_default();
            if known.asked.is_some() {
                continue;
            }
            known.asked = Some(now);
            let (tx, path, is_dir) = (self.tx.clone(), path.to_path_buf(), self.is_dir);
            let look = move || {
                let step = behind(format!("the folder {} of the Files tab", path.display()));
                let answer = is_dir(&path);
                drop(step);
                tx.send((path, answer)).ok();
            };
            // Without a thread the folder is one that does not answer.
            std::thread::Builder::new()
                .name("spidair-folder".into())
                .spawn(look)
                .ok();
        }
        while self.known.values().any(|known| known.asked == Some(now)) {
            let left = GLANCE.saturating_sub(now.elapsed());
            let Ok((path, answer)) = self.rx.recv_timeout(left) else {
                return;
            };
            self.answered(path, answer);
        }
    }

    /// What is known of `path`, which was asked about.
    pub(super) fn is_there(&self, path: &Path) -> There {
        let Some(known) = self.known.get(path) else {
            return There::Asked;
        };
        match known.is_dir {
            _ if known.silent => There::Silent,
            Some(true) => There::Yes,
            Some(false) => There::No,
            None => There::Asked,
        }
    }

    /// Asks about `path` and waits [`GLANCE`] for the answer: what the screen's thread may ask the disk.
    pub(super) fn look(&mut self, path: &Path) -> There {
        self.ask([path]);
        self.is_there(path)
    }

    /// Takes the answers that arrived; true when what is known changed.
    pub(super) fn pump(&mut self, now: Instant) -> bool {
        let mut changed = false;
        while let Ok((path, answer)) = self.rx.try_recv() {
            changed |= self.answered(path, answer);
        }
        for known in self.known.values_mut() {
            let waited = known
                .asked
                .map_or(Duration::ZERO, |asked| now.saturating_duration_since(asked));
            if waited >= LIMIT && !known.silent {
                known.silent = true;
                changed = true;
            }
        }
        changed
    }

    fn answered(&mut self, path: PathBuf, answer: bool) -> bool {
        let known = self.known.entry(path).or_default();
        let changed = known.silent || known.is_dir != Some(answer);
        *known = Known {
            is_dir: Some(answer),
            asked: None,
            silent: false,
        };
        changed
    }

    /// Whether a folder has yet to answer or to be given up: the view looks again soon.
    pub(super) fn waits(&self) -> bool {
        self.known.values().any(|known| known.asked.is_some() && !known.silent)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// How often [`disk`] was asked about the share.
    static SHARE_ASKS: AtomicUsize = AtomicUsize::new(0);

    /// `/mnt/share` never answers; `/gone` is not there.
    fn disk(path: &Path) -> bool {
        if path.starts_with("/mnt/share") {
            SHARE_ASKS.fetch_add(1, Ordering::SeqCst);
            std::thread::park();
        }
        path != Path::new("/gone")
    }

    #[test]
    fn a_folder_that_never_answers_holds_nobody_and_is_given_up() {
        let mut folders = Folders::asking(disk);
        let share = Path::new("/mnt/share/notes");
        let begun = Instant::now();
        folders.ask([Path::new("/work"), share, Path::new("/gone")]);
        assert!(begun.elapsed() < Duration::from_secs(2), "the screen's thread went on");
        assert_eq!(folders.is_there(share), There::Asked);
        assert!(folders.waits());
        let now = Instant::now();
        while folders.is_there(Path::new("/work")) != There::Yes || folders.is_there(Path::new("/gone")) != There::No {
            assert!(begun.elapsed() < Duration::from_secs(20), "the other folders answer");
            folders.pump(now);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(folders.pump(now + LIMIT));
        assert_eq!(folders.is_there(share), There::Silent);
        assert!(!folders.waits(), "a view at rest does not look for it for ever");
        // Asked again: no second thread waits for the share, and it is still listed as silent.
        while SHARE_ASKS.load(Ordering::SeqCst) == 0 {
            assert!(begun.elapsed() < Duration::from_secs(20), "the share was asked");
            std::thread::sleep(Duration::from_millis(5));
        }
        folders.ask([share]);
        assert_eq!(folders.is_there(share), There::Silent);
        assert_eq!(SHARE_ASKS.load(Ordering::SeqCst), 1, "the share was asked once");
        // The share is back.
        folders.tx.send((share.to_path_buf(), true)).unwrap();
        assert!(folders.pump(now + LIMIT * 2));
        assert_eq!(folders.is_there(share), There::Yes);
    }
}
