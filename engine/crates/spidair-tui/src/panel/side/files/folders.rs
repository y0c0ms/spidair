//! Which of the folders the Files tab lists are there. A folder can be on a network drive whose host is gone: the system
//! then takes tens of seconds to say so, or never does, and the thread that asked waits as long. So each folder is asked
//! about on a thread of its own, and the screen's thread waits [`GLANCE`] at most: a folder of this machine answers in that
//! time, and one that does not is drawn as still being read until it answers.

use std::collections::HashMap;
use std::io;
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

/// Asks the disk whether `path` is a folder. `None` for an error that does not say: a share whose host is gone answers
/// with one, and it is still a folder to keep.
fn look_at(path: &Path) -> Option<bool> {
    match std::fs::metadata(path) {
        Ok(meta) => Some(meta.is_dir()),
        Err(e) => nothing_there(&e).then_some(false),
    }
}

/// Whether the error says there is nothing at the path, rather than that the disk could not be asked.
fn nothing_there(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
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
pub(crate) struct Folders {
    known: HashMap<PathBuf, Known>,
    look: fn(&Path) -> Option<bool>,
    tx: Sender<(PathBuf, Option<bool>)>,
    rx: Receiver<(PathBuf, Option<bool>)>,
    /// In tests: answer in `ask` itself, without a thread or the glance, so a busy machine cannot leave a root unanswered.
    #[cfg(test)]
    instant: bool,
}

impl Default for Folders {
    fn default() -> Self {
        Self::asking(look_at)
    }
}

impl Folders {
    /// Folders asked about with `look` (a stand-in for the disk in tests).
    pub(super) fn asking(look: fn(&Path) -> Option<bool>) -> Self {
        let (tx, rx) = channel();
        Self {
            known: HashMap::new(),
            look,
            tx,
            rx,
            #[cfg(test)]
            instant: false,
        }
    }

    /// Folders answered at once in `ask`, on the caller's thread; for tests whose roots must not depend on how busy the
    /// machine is.
    #[cfg(test)]
    pub(crate) fn instant(look: fn(&Path) -> Option<bool>) -> Self {
        let mut folders = Self::asking(look);
        folders.instant = true;
        folders
    }

    /// Takes `path`'s answer now, unless a question about it is still out.
    #[cfg(test)]
    fn answer_at_once(&mut self, path: &Path) {
        if self.known.get(path).is_some_and(|known| known.asked.is_some()) {
            return;
        }
        let answer = (self.look)(path);
        let silent = answer.is_none();
        self.known.insert(
            path.to_path_buf(),
            Known {
                is_dir: answer,
                asked: None,
                silent,
            },
        );
    }

    /// Asks about every folder of `paths` again and waits [`GLANCE`] for the answers. One that still owes its last answer is
    /// not asked twice.
    pub(super) fn ask<'a>(&mut self, paths: impl IntoIterator<Item = &'a Path>) {
        #[cfg(test)]
        if self.instant {
            for path in paths {
                self.answer_at_once(path);
            }
            return;
        }
        let now = Instant::now();
        for path in paths {
            let known = self.known.entry(path.to_path_buf()).or_default();
            if known.asked.is_some() {
                continue;
            }
            known.asked = Some(now);
            let (tx, path, ask_disk) = (self.tx.clone(), path.to_path_buf(), self.look);
            let look = move || {
                let step = behind(format!("the folder {} of the Files tab", path.display()));
                let answer = ask_disk(&path);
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
    pub(crate) fn look(&mut self, path: &Path) -> There {
        self.ask([path]);
        // A question still out: what the folder answered before is no word on it now. A share that was there and is
        // gone would read as there, and the caller would read it on the screen's thread.
        let owed = self
            .known
            .get(path)
            .is_some_and(|known| known.asked.is_some() && !known.silent);
        if owed { There::Asked } else { self.is_there(path) }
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

    fn answered(&mut self, path: PathBuf, answer: Option<bool>) -> bool {
        let known = self.known.entry(path).or_default();
        // An error that does not say is as good as no answer.
        let silent = answer.is_none();
        let changed = known.silent != silent || known.is_dir != answer;
        *known = Known {
            is_dir: answer,
            asked: None,
            silent,
        };
        changed
    }

    /// An answer that arrives on its own, as a slow disk's does.
    #[cfg(test)]
    pub(super) fn arrives(&self, path: &Path, answer: Option<bool>) {
        self.tx.send((path.to_path_buf(), answer)).ok();
    }

    /// Whether a folder has yet to answer or to be given up: the view looks again soon.
    pub(super) fn waits(&self) -> bool {
        self.known.values().any(|known| known.asked.is_some() && !known.silent)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// How often [`disk`] was asked about the share.
    static SHARE_ASKS: AtomicUsize = AtomicUsize::new(0);

    /// `/mnt/share` never answers; `/gone` is not there.
    fn disk(path: &Path) -> Option<bool> {
        if path.starts_with("/mnt/share") {
            SHARE_ASKS.fetch_add(1, Ordering::SeqCst);
            std::thread::park();
        }
        if path == Path::new("/dead-host") {
            return None;
        }
        Some(path != Path::new("/gone"))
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
        folders.tx.send((share.to_path_buf(), Some(true))).unwrap();
        assert!(folders.pump(now + LIMIT * 2));
        assert_eq!(folders.is_there(share), There::Yes);
    }

    /// Answers the first time it is asked about `/mnt/once`, then never again.
    fn dies(path: &Path) -> Option<bool> {
        static ASKED: AtomicBool = AtomicBool::new(false);
        if ASKED.swap(true, Ordering::SeqCst) {
            std::thread::park();
        }
        path.starts_with("/mnt").then_some(true)
    }

    /// A share that was there and is gone: what it said before is no word on it now.
    #[test]
    fn a_folder_that_stopped_answering_is_not_said_to_be_there() {
        let mut folders = Folders::asking(dies);
        let share = Path::new("/mnt/once");
        let begun = Instant::now();
        while folders.look(share) != There::Yes {
            assert!(begun.elapsed() < Duration::from_secs(20), "it answers the first time");
            folders.pump(Instant::now());
        }
        assert_eq!(folders.look(share), There::Asked);
        assert_eq!(
            folders.is_there(share),
            There::Yes,
            "the roots row goes on with what it knew"
        );
    }

    /// A share whose host is gone answers with an error after a while: it stays a folder that does not answer, so a
    /// pin of it can still be seen and removed.
    #[test]
    fn a_folder_the_disk_cannot_ask_stays_as_one_that_does_not_answer() {
        let mut folders = Folders::asking(disk);
        let host = Path::new("/dead-host");
        folders.ask([host, Path::new("/gone")]);
        let begun = Instant::now();
        while folders.is_there(host) != There::Silent || folders.is_there(Path::new("/gone")) != There::No {
            assert!(begun.elapsed() < Duration::from_secs(20), "both answer");
            folders.pump(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!folders.waits());
        folders.arrives(host, Some(true));
        assert!(folders.pump(Instant::now()), "back");
        assert_eq!(folders.is_there(host), There::Yes);
        folders.arrives(host, Some(false));
        assert!(folders.pump(Instant::now()), "a file took its place");
        assert_eq!(folders.is_there(host), There::No);
        folders.arrives(host, None);
        assert!(folders.pump(Instant::now()), "gone again");
        folders.arrives(host, None);
        assert!(!folders.pump(Instant::now()), "nothing new");
    }

    #[test]
    fn only_a_missing_path_says_that_nothing_is_there() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "").unwrap();
        assert_eq!(look_at(dir.path()), Some(true));
        assert_eq!(look_at(&dir.path().join("f")), Some(false));
        assert_eq!(look_at(&dir.path().join("no")), Some(false));
        assert_eq!(look_at(&dir.path().join("f/below")), Some(false));
        assert!(!nothing_there(&io::Error::from(io::ErrorKind::TimedOut)));
        assert!(!nothing_there(&io::Error::other("the network path was not found")));
    }
}
