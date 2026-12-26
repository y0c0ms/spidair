//! The paths the Files tab's name search looks through: a walk of the folder shown and everything below it, on threads of
//! its own, sent in batches as they are found.
//!
//! The walk goes **shallow first**: a folder's own entries before the ones of its subfolders, so what is near the folder
//! shown is found at once. The folders that hold a machine's files and not a person's ([`HEAVY`]: `AppData`,
//! `node_modules`, `target`, the caches) come after everything else. Dot files are included, `.git` is left out, and the
//! `.gitignore`, `.ignore` and `.rgignore` files are honoured as ripgrep honours them. A walk stops at [`INDEX_CAP`] paths
//! and says so ([`Index::truncated`]).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

/// Paths one index keeps: past this the walk stops and the index says it was cut short. About 150 MB of
/// paths (measured in a home folder with long ones).
pub const INDEX_CAP: usize = 1_000_000;
/// Threads that read folders during a walk.
const WORKERS: usize = 4;
/// Paths a worker collects before it sends them, and the longest it holds fewer.
const BATCH: usize = 1024;
const BATCH_WAIT: Duration = Duration::from_millis(30);

/// Folders walked after all the others (lowercase): what programs keep there is seldom what a person looks for.
const HEAVY: &[&str] = &[
    "$recycle.bin",
    ".cache",
    ".cargo",
    ".gradle",
    ".m2",
    ".npm",
    ".nuget",
    ".rustup",
    ".venv",
    "__pycache__",
    "appdata",
    "cache",
    "caches",
    "node_modules",
    "site-packages",
    "target",
    "venv",
];

/// One path under the folder searched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path relative to the folder, with `/` separators.
    pub rel: String,
    /// Whether the path is a folder.
    pub dir: bool,
}

impl Entry {
    /// The entry of the path `rel` (relative, with `/` separators); `dir` says whether it is a folder.
    #[must_use]
    pub fn new(rel: String, dir: bool) -> Self {
        Self { rel, dir }
    }
}

/// The paths under a folder, as the name search reads them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Index {
    /// The folder the walk started from: the paths are relative to it, and the search is only for this folder.
    pub root: PathBuf,
    /// The paths, in the order the walk found them.
    pub entries: Vec<Entry>,
    /// Whether the walk stopped at [`INDEX_CAP`] (some paths are not searched).
    pub truncated: bool,
    /// When the walk ended, `None` while it runs or when it was stopped before its end.
    pub read_at: Option<Instant>,
    /// How long the walk took.
    pub took: Duration,
}

impl Index {
    /// An index of `root` with nothing in it yet.
    #[must_use]
    pub fn of(root: PathBuf) -> Self {
        Self {
            root,
            ..Self::default()
        }
    }

    /// Whether the index is still trusted: for 30 seconds, and longer the longer its walk took (ten times as long, up to ten
    /// minutes), so a folder that takes a minute to read is not read again at every search.
    #[must_use]
    pub fn fresh(&self) -> bool {
        let keep = (self.took * 10).clamp(Duration::from_secs(30), Duration::from_mins(10));
        self.read_at.is_some_and(|at| at.elapsed() < keep)
    }
}

/// What a walk sends: the paths it found since the last batch, then how it ended.
enum Msg {
    Found(Vec<Entry>),
    End {
        truncated: bool,
        read_at: Instant,
        took: Duration,
    },
}

/// A walk on its threads. Dropping it stops them.
pub struct Walk {
    /// The folder being walked.
    pub root: PathBuf,
    rx: Receiver<Msg>,
    stop: Arc<AtomicBool>,
}

impl Drop for Walk {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Walk {
    /// Starts walking `root`.
    #[must_use]
    pub fn start(root: PathBuf) -> Self {
        Self::spawn(root, read_disk)
    }

    /// Takes the paths of `root` out of `parent`, the whole index of a folder above it: no disk is read. A folder the parent
    /// does not list (an ignored one the operator went into) is walked.
    #[must_use]
    pub fn within(parent: Arc<Index>, root: PathBuf) -> Self {
        Self::spawn(root, move |root, stop, tx| {
            let below = root.strip_prefix(&parent.root).map(slashed).unwrap_or_default();
            if !parent.entries.iter().any(|entry| entry.dir && entry.rel == below) {
                return read_disk(root, stop, tx);
            }
            let prefix = format!("{below}/");
            let sent = parent.entries.chunks(BATCH * 16).all(|chunk| {
                let found = chunk
                    .iter()
                    .filter_map(|entry| Some(Entry::new(entry.rel.strip_prefix(&prefix)?.to_owned(), entry.dir)))
                    .collect();
                !stop.load(Ordering::Relaxed) && tx.send(Msg::Found(found)).is_ok()
            });
            if !sent {
                return;
            }
            let _ = tx.send(Msg::End {
                truncated: false,
                read_at: parent.read_at.unwrap_or_else(Instant::now),
                took: parent.took,
            });
        })
    }

    /// A walk of `root` whose thread runs `work`.
    fn spawn(root: PathBuf, work: impl FnOnce(&Path, &AtomicBool, &Sender<Msg>) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let walk = Self {
            root: root.clone(),
            rx,
            stop: Arc::clone(&stop),
        };
        std::thread::spawn(move || work(&root, &stop, &tx));
        walk
    }

    /// Adds what the walk found since the last call to `index`, until `until`. True when the walk has ended (the index is
    /// whole then, or `truncated`).
    pub fn drain(&self, index: &mut Index, until: Instant) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Found(mut found)) => index.entries.append(&mut found),
                Ok(Msg::End {
                    truncated,
                    read_at,
                    took,
                }) => {
                    index.truncated = truncated;
                    index.read_at = Some(read_at);
                    index.took = took;
                    return true;
                }
                Err(TryRecvError::Empty) => return false,
                // The thread is gone without an end (it panicked): what it found is all there is.
                Err(TryRecvError::Disconnected) => return true,
            }
            if Instant::now() >= until {
                return false;
            }
        }
    }
}

/// The work of a walk's thread: reads `root` from the disk and sends what it finds.
fn read_disk(root: &Path, stop: &AtomicBool, tx: &Sender<Msg>) {
    let started = Instant::now();
    let truncated = walk(root, WORKERS, stop, &|found| tx.send(Msg::Found(found)).is_ok());
    // The view that asked may be gone (a session switch): nobody is left to take the index, which is fine.
    let _ = tx.send(Msg::End {
        truncated,
        read_at: Instant::now(),
        took: started.elapsed(),
    });
}

/// The other end of a walk a test drives by hand.
#[cfg(test)]
pub(crate) struct Stub(Sender<Msg>);

#[cfg(test)]
impl Stub {
    /// The walk found the files `rels`. False when the walk was dropped.
    pub(crate) fn found(&self, rels: &[&str]) -> bool {
        self.entries(rels.iter().map(|rel| Entry::new((*rel).to_owned(), false)).collect())
    }

    /// The walk found `entries`. False when the walk was dropped.
    pub(crate) fn entries(&self, entries: Vec<Entry>) -> bool {
        self.0.send(Msg::Found(entries)).is_ok()
    }

    /// The walk ended.
    pub(crate) fn end(&self, truncated: bool) {
        let _ = self.0.send(Msg::End {
            truncated,
            read_at: Instant::now(),
            took: Duration::ZERO,
        });
    }
}

#[cfg(test)]
impl Walk {
    /// A walk of `root` that finds what the test says.
    pub(crate) fn stub(root: PathBuf) -> (Self, Stub) {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        (Self { root, rx, stop }, Stub(tx))
    }
}

/// Walks `root` into an index, here and now.
#[must_use]
pub fn build(root: &Path) -> Index {
    let found = Mutex::new(Vec::new());
    let started = Instant::now();
    let truncated = walk(root, 1, &AtomicBool::new(false), &|mut batch| {
        found.lock().unwrap_or_else(PoisonError::into_inner).append(&mut batch);
        true
    });
    Index {
        root: root.to_path_buf(),
        entries: found.into_inner().unwrap_or_else(PoisonError::into_inner),
        truncated,
        read_at: Some(Instant::now()),
        took: started.elapsed(),
    }
}

/// `path` as text with `/` separators.
fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// A folder waiting to be read. The order of the fields is the order of the walk: the heavy folders last, then the
/// shallow ones first, then the first found.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Folder {
    heavy: bool,
    depth: usize,
    /// The folder's path relative to the root, with a `/` at its end (empty for the root).
    prefix: String,
    path: PathBuf,
    rules: Rules,
}

/// The folders waiting, and how many workers are reading one (which may add more).
#[derive(Default)]
struct Queue {
    waiting: BinaryHeap<Reverse<Folder>>,
    reading: usize,
}

/// What the workers of one walk share.
struct Shared<'a> {
    queue: Mutex<Queue>,
    changed: Condvar,
    /// The walk's owner is gone.
    stop: &'a AtomicBool,
    /// The paths found, and whether there were more than [`INDEX_CAP`].
    count: AtomicUsize,
    full: AtomicBool,
    global: Gitignore,
    send: &'a (dyn Fn(Vec<Entry>) -> bool + Sync),
}

/// Walks `root` on `workers` threads and hands the paths to `send`, which says whether to go on. True when the walk stopped
/// at [`INDEX_CAP`].
fn walk(root: &Path, workers: usize, stop: &AtomicBool, send: &(dyn Fn(Vec<Entry>) -> bool + Sync)) -> bool {
    let shared = Shared {
        queue: Mutex::new(Queue::default()),
        changed: Condvar::new(),
        stop,
        count: AtomicUsize::new(0),
        full: AtomicBool::new(false),
        global: Gitignore::global().0,
        send,
    };
    shared.lock().waiting.push(Reverse(Folder {
        heavy: false,
        depth: 0,
        prefix: String::new(),
        path: root.to_path_buf(),
        rules: Rules::above(root),
    }));
    if workers == 1 {
        shared.work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| shared.work());
            }
        });
    }
    shared.full.load(Ordering::Relaxed)
}

impl Shared<'_> {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the walk is to end before its last folder.
    fn over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.full.load(Ordering::Relaxed)
    }

    /// Reads folders until none is left, and sends what it found.
    fn work(&self) {
        let mut batch = Vec::new();
        let mut sent = Instant::now();
        while let Some(folder) = self.next(&mut batch) {
            let below = if self.over() {
                Vec::new()
            } else {
                self.read(&folder, &mut batch)
            };
            // A folder's own path goes out before anything below it can be read: the better match is there first.
            if !below.is_empty() || batch.len() >= BATCH || sent.elapsed() >= BATCH_WAIT {
                self.flush(&mut batch);
                sent = Instant::now();
            }
            let mut queue = self.lock();
            queue.reading -= 1;
            queue.waiting.extend(below.into_iter().map(Reverse));
            drop(queue);
            self.changed.notify_all();
        }
        self.flush(&mut batch);
    }

    /// Sends the paths collected. A receiver that is gone ends the walk.
    fn flush(&self, batch: &mut Vec<Entry>) {
        if !batch.is_empty() && !(self.send)(std::mem::take(batch)) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// The next folder to read, `None` when the walk is over. A worker that has to wait for one sends what it has first.
    fn next(&self, batch: &mut Vec<Entry>) -> Option<Folder> {
        let mut queue = self.lock();
        loop {
            if self.over() {
                self.changed.notify_all();
                return None;
            }
            if let Some(Reverse(folder)) = queue.waiting.pop() {
                queue.reading += 1;
                return Some(folder);
            }
            if queue.reading == 0 {
                self.changed.notify_all();
                return None;
            }
            if batch.is_empty() {
                queue = self.changed.wait(queue).unwrap_or_else(PoisonError::into_inner);
            } else {
                drop(queue);
                self.flush(batch);
                queue = self.lock();
            }
        }
    }

    /// Reads one folder: its entries go to `batch`, and its subfolders are returned. A folder that cannot be read is empty.
    fn read(&self, folder: &Folder, batch: &mut Vec<Entry>) -> Vec<Folder> {
        let mut children: Vec<(String, PathBuf, bool)> = fs::read_dir(&folder.path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                let dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
                (entry.file_name().to_string_lossy().into_owned(), entry.path(), dir)
            })
            .collect();
        // The order of a raw directory is the file system's: by name the walk is the same on every machine.
        children.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let rules = folder.rules.with(&folder.path, |name| {
            children.binary_search_by(|child| child.0.as_str().cmp(name)).is_ok()
        });
        let mut below = Vec::new();
        for (name, path, dir) in children {
            if name == ".git" || rules.ignored(&path, dir, &self.global) {
                continue;
            }
            if self.count.fetch_add(1, Ordering::Relaxed) >= INDEX_CAP {
                self.full.store(true, Ordering::Relaxed);
                break;
            }
            // Exactly as long as it is: there can be a million of them.
            let mut rel = String::with_capacity(folder.prefix.len() + name.len());
            rel.push_str(&folder.prefix);
            rel.push_str(&name);
            if dir {
                below.push(Folder {
                    heavy: folder.heavy || HEAVY.contains(&name.to_lowercase().as_str()),
                    depth: folder.depth + 1,
                    prefix: format!("{rel}/"),
                    path,
                    rules: rules.clone(),
                });
            }
            batch.push(Entry::new(rel, dir));
        }
        below
    }
}

/// The ignore files that hold for a folder: its own, then the ones of the folders above it.
#[derive(Clone, Default)]
struct Rules(Option<Arc<Level>>);

/// The ignore files of one folder that has some.
struct Level {
    /// `.rgignore`, `.ignore`, `.gitignore` and `.git/info/exclude`: the earlier decides before the later.
    files: [Option<Gitignore>; 4],
    above: Rules,
}

// The rules of a folder do not order it: they are equal for the walk's order.
impl PartialEq for Rules {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Rules {}

impl PartialOrd for Rules {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rules {
    fn cmp(&self, _: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

impl Rules {
    /// The rules of the folders above `root`.
    fn above(root: &Path) -> Self {
        let mut above: Vec<&Path> = root.ancestors().skip(1).collect();
        above.reverse();
        above.into_iter().fold(Self::default(), |rules, dir| {
            rules.with(dir, |name| dir.join(name).exists())
        })
    }

    /// These rules, and the ignore files in `dir`; `has` says which names are there.
    fn with(&self, dir: &Path, has: impl Fn(&str) -> bool) -> Self {
        let read = |name: &str| {
            let mut builder = GitignoreBuilder::new(dir);
            // A line that is no pattern is left out, as ripgrep does.
            let _ = builder.add(dir.join(name));
            builder.build().ok()
        };
        let own = |name: &str| if has(name) { read(name) } else { None };
        let files = [
            own(".rgignore"),
            own(".ignore"),
            own(".gitignore"),
            if has(".git") { read(".git/info/exclude") } else { None },
        ];
        if files.iter().all(Option::is_none) {
            return self.clone();
        }
        Self(Some(Arc::new(Level {
            files,
            above: self.clone(),
        })))
    }

    /// Whether `path` is ignored: the nearest folder's file with a pattern for it decides, `.rgignore` before `.ignore`
    /// before `.gitignore`, then the repository's `info/exclude`, then git's global file.
    fn ignored(&self, path: &Path, dir: bool, global: &Gitignore) -> bool {
        for kind in 0..4 {
            let levels = std::iter::successors(self.0.as_deref(), |level| level.above.0.as_deref());
            let decided = levels
                .filter_map(|level| level.files.get(kind)?.as_ref())
                .map(|rules| rules.matched(path, dir))
                .find(|found| !found.is_none());
            if let Some(found) = decided {
                return found.is_ignore();
            }
        }
        global.matched(path, dir).is_ignore()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp folder with `files` (path, content) in it.
    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, content) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            fs::write(path, content).expect("write");
        }
        dir
    }

    fn rels(index: &Index) -> Vec<&str> {
        index.entries.iter().map(|e| e.rel.as_str()).collect()
    }

    /// Takes everything `walk` sends.
    fn all(walk: &Walk) -> Index {
        let mut index = Index::of(walk.root.clone());
        let until = Instant::now() + Duration::from_secs(20);
        while !walk.drain(&mut index, until) {
            assert!(Instant::now() < until, "the walk never ended");
            std::thread::sleep(Duration::from_millis(1));
        }
        index
    }

    #[test]
    fn build_lists_the_tree_relative_and_leaves_out_git() {
        let dir = tree(&[
            ("src/main.rs", ""),
            (".env.example", ""),
            (".git/HEAD", ""),
            (".ignore", "ignored.log\n"),
            ("ignored.log", ""),
        ]);
        let index = build(dir.path());
        let rels = rels(&index);
        assert!(rels.contains(&"src/main.rs"), "{rels:?}");
        assert!(rels.contains(&"src"), "folders are searched too");
        assert!(rels.contains(&".env.example"), "dot files are kept");
        assert!(
            !rels.iter().any(|rel| rel.starts_with(".git")),
            "git is left out: {rels:?}"
        );
        assert!(!rels.contains(&"ignored.log"), "the .ignore file is honoured: {rels:?}");
        assert!(!index.truncated);
        assert!(index.entries.iter().any(|e| e.rel == "src" && e.dir));
    }

    #[test]
    fn the_walk_goes_shallow_first_and_leaves_the_heavy_folders_for_the_end() {
        let dir = tree(&[
            ("a/b/c/deep.pdf", ""),
            ("AppData/x.pdf", ""),
            ("web/node_modules/lib/y.pdf", ""),
            ("z.pdf", ""),
        ]);
        assert_eq!(
            rels(&build(dir.path())),
            [
                "AppData",
                "a",
                "web",
                "z.pdf",
                "a/b",
                "web/node_modules",
                "a/b/c",
                "a/b/c/deep.pdf",
                "AppData/x.pdf",
                "web/node_modules/lib",
                "web/node_modules/lib/y.pdf",
            ]
        );
    }

    /// The paths are the ones the `ignore` crate's own walk lists: nested files, a negation, a repository inside another
    /// one, and an ignore file above the folder searched.
    #[test]
    fn the_ignore_files_decide_as_ripgrep_decides() {
        let dir = tree(&[
            (".gitignore", "*.log\n/build/\nouter.txt\n"),
            ("top.log", ""),
            ("build/out.bin", ""),
            ("sub/build/kept.bin", ""),
            ("sub/.gitignore", "!keep.log\n*.tmp\n"),
            ("sub/keep.log", ""),
            ("sub/drop.log", ""),
            ("sub/a.tmp", ""),
            ("sub/deep/b.tmp", ""),
            ("sub/deep/.ignore", "!b.tmp\nsecret\n"),
            ("sub/deep/secret/c.txt", ""),
            ("sub/deep/.rgignore", "!secret\n"),
            ("inner/.git/info/exclude", "excluded.txt\n"),
            ("inner/excluded.txt", ""),
            ("inner/outer.txt", ""),
            ("inner/x.log", ""),
        ]);
        for root in [
            dir.path().to_path_buf(),
            dir.path().join("sub"),
            dir.path().join("inner"),
        ] {
            let mut expected: Vec<String> = ignore::WalkBuilder::new(&root)
                .hidden(false)
                .require_git(false)
                .add_custom_ignore_filename(".rgignore")
                .filter_entry(|entry| entry.file_name().to_str() != Some(".git"))
                .build()
                .flatten()
                .filter(|entry| entry.depth() > 0)
                .map(|entry| slashed(entry.path().strip_prefix(&root).expect("below the root")))
                .collect();
            expected.sort();
            let index = build(&root);
            let mut found = rels(&index);
            found.sort_unstable();
            assert_eq!(found, expected, "{}", root.display());
        }
    }

    #[test]
    fn a_walk_on_its_threads_finds_what_build_finds_and_a_parents_index_serves_a_child() {
        let files: Vec<String> = (0..3000).map(|i| format!("d{}/e{}/f{i}.txt", i % 7, i % 31)).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|path| (path.as_str(), "")).collect();
        let dir = tree(&files);
        let walked = all(&Walk::start(dir.path().to_path_buf()));
        assert!(walked.fresh() && !walked.truncated);
        let built = build(dir.path());
        let sorted = |index: &Index| {
            let mut rels: Vec<String> = index.entries.iter().map(|e| e.rel.clone()).collect();
            rels.sort_unstable();
            rels
        };
        assert_eq!(sorted(&walked), sorted(&built));

        // The disk is gone: the child's paths come from the parent's index.
        let child = dir.path().join("d3");
        let expected = sorted(&build(&child));
        dir.close().expect("remove the tree");
        let within = all(&Walk::within(Arc::new(walked), child));
        assert_eq!(sorted(&within), expected);
        assert!(within.fresh());
    }

    #[test]
    fn a_folder_the_parent_ignores_is_walked() {
        let dir = tree(&[(".gitignore", "target\n"), ("target/debug/app.pdf", ""), ("a.txt", "")]);
        let parent = Arc::new(build(dir.path()));
        assert_eq!(rels(&parent), [".gitignore", "a.txt"]);
        let within = all(&Walk::within(parent, dir.path().join("target")));
        assert!(rels(&within).contains(&"debug/app.pdf"), "{:?}", rels(&within));
    }

    #[test]
    fn a_walk_that_is_dropped_stops() {
        let stop = AtomicBool::new(false);
        let dir = tree(&[("a/b/c.txt", ""), ("d/e.txt", "")]);
        let seen = AtomicUsize::new(0);
        // The receiver is gone at the first batch: nothing more is read.
        walk(dir.path(), 1, &stop, &|batch| {
            seen.fetch_add(batch.len(), Ordering::Relaxed);
            false
        });
        assert!(seen.load(Ordering::Relaxed) > 0);
        let walk = Walk::start(dir.path().to_path_buf());
        let flag = Arc::clone(&walk.stop);
        drop(walk);
        assert!(flag.load(Ordering::Relaxed), "its threads are told to stop");
    }
}
