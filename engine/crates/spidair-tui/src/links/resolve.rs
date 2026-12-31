//! What the paths on the screen lead to, looked up on threads of its own: the screen's thread only reads the answers that
//! are there.
//!
//! - **The disk** is asked by up to [`WORKERS`] threads, at most [`PER_PLACE`] of them for one place (the folder of the
//!   conversation, a drive, a mount). A drive whose host is gone holds the threads that asked it and nothing else: its paths
//!   stay plain text until it answers.
//! - **A part of a path** (`app/draw.rs`) is looked for among the files below the folder, which one more thread reads with
//!   the walk of the prompt's `@` ([`Walk`]). They are read once, again when files changed meanwhile, and freed when no part
//!   was looked for in [`UNUSED`].
//!
//! Nothing here opens a file, and a share of another machine is asked about only when the conversation's folder is on it:
//! Windows signs in to a share that is asked, so an answer could name one to get the user's password hash.

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::scan::{Ask, Look, like_a_path, location};
use crate::panel::browser_feed::Wake;
use crate::panel::changes_local;
use crate::panel::files::index::{Index, Walk};
use crate::panel::files::render::home_dir;

/// The most threads that ask the disk, and how many of them one place may hold.
const WORKERS: usize = 8;
const PER_PLACE: usize = 2;
/// A thread without work ends after this long.
const IDLE: Duration = Duration::from_secs(5);
/// How many links one path is followed through, as the kernel does.
const MOST_LINKS: usize = 40;
/// The files of the folder are freed when no part of a path was looked for in this time (rule R3 of
/// docs/engine/design/lazy-quiet.md).
const UNUSED: Duration = Duration::from_mins(10);
/// How long the files of the folder are read, and how many are kept. Past either, a part of a path that is found may be
/// there once more: the link leads to the search.
const WALK_LONGEST: Duration = Duration::from_secs(10);
const WALK_MOST: usize = 300_000;
/// How long a folder that was not read to its end (it is huge, or does not answer) counts as having taken: it is not tried
/// again soon.
const GIVEN_UP: Duration = Duration::from_mins(1);
/// Files read this long ago are not read again, whatever changed; ten times as long as the reading took, if that is more.
const FRESH: Duration = Duration::from_secs(2);
/// The answers kept. Past it, those of texts that are no longer on the screen are dropped.
const KEPT: usize = 2_000;

/// Asks the disk what is at a path: a folder (`true`), a file, or neither.
type Disk = fn(&Path) -> Option<bool>;

/// What a link leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A file, and the line named behind it.
    File { path: PathBuf, line: Option<u32> },
    /// A folder.
    Folder(PathBuf),
    /// The end of several paths below the folder: the text to search them with.
    Several(String),
}

impl Target {
    fn at(path: PathBuf, folder: bool, line: Option<u32>) -> Self {
        if folder {
            Self::Folder(path)
        } else {
            Self::File { path, line }
        }
    }
}

/// What is known of an [`Ask`].
#[derive(Debug)]
struct Known {
    found: Option<Target>,
    /// The round it was asked in last, and whether that answer is still out.
    round: u64,
    waits: bool,
    /// It was on the screen since the last clean-up.
    seen: bool,
}

/// One question on its way to the disk.
#[derive(Debug, Clone)]
struct Job {
    ask: Ask,
    base: Arc<PathBuf>,
    round: u64,
    place: PathBuf,
}

/// The answers, on the screen's thread. See the [module docs](self).
pub(crate) struct Resolver {
    base: Arc<PathBuf>,
    known: HashMap<Ask, Known>,
    round: u64,
    crew: Arc<Crew>,
    answers: Receiver<(Job, Option<Target>)>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self::asking(look_at)
    }
}

impl Resolver {
    /// A resolver that asks `disk` (a stand-in for the disk in tests).
    pub(crate) fn asking(disk: Disk) -> Self {
        let (tx, answers) = channel();
        Self {
            base: Arc::default(),
            known: HashMap::new(),
            round: 0,
            crew: Arc::new(Crew {
                queue: Mutex::default(),
                work: Condvar::new(),
                parts: Condvar::new(),
                disk,
                tx,
                seed: Mutex::default(),
            }),
            answers,
        }
    }

    /// Files for the reader to look through, as if it had read them (a stand-in for the disk in a test).
    #[cfg(test)]
    pub(crate) fn seed_names(&self, index: Index) {
        *self.crew.seed.lock().unwrap_or_else(PoisonError::into_inner) = Some(index);
    }

    /// Calls `wake` when an answer is there.
    pub(crate) fn wake_with(&self, wake: Wake) {
        self.crew.lock().wake = Some(wake);
    }

    /// The folder relative paths begin at. The answers for another one are forgotten.
    pub(crate) fn set_base(&mut self, base: &Path) {
        if self.base.as_path() != base {
            self.base = Arc::new(base.to_path_buf());
            self.known.clear();
            self.crew.lock().forget();
        }
    }

    /// Files may have come or gone: what is on the screen is asked about again. Until then the old answer holds, so a link
    /// does not blink.
    pub(crate) fn files_changed(&mut self) {
        self.round += 1;
    }

    /// What `ask` leads to, as far as it is known. It is asked about when it was not yet, or not since files changed.
    pub(crate) fn look(&mut self, ask: &Ask) -> Option<Target> {
        let round = self.round;
        let ask_disk = match self.known.get(ask) {
            Some(known) => known.round != round && !known.waits,
            None => true,
        };
        if ask_disk {
            let job = Job {
                place: place_of(&self.base, ask),
                ask: ask.clone(),
                base: Arc::clone(&self.base),
                round,
            };
            self.crew.ask(job);
            let known = self.known.entry(ask.clone()).or_insert(Known {
                found: None,
                round,
                waits: true,
                seen: true,
            });
            (known.round, known.waits) = (round, true);
        }
        let known = self.known.get_mut(ask)?;
        known.seen = true;
        known.found.clone()
    }

    /// Takes the answers that arrived. True when a link came or went.
    pub(crate) fn pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok((job, found)) = self.answers.try_recv() {
            if job.base != self.base {
                continue;
            }
            if let Some(known) = self.known.get_mut(&job.ask) {
                known.waits = false;
                changed |= known.found != found;
                known.found = found;
            }
        }
        if self.known.len() > KEPT {
            self.known
                .retain(|_, known| known.waits || std::mem::take(&mut known.seen));
        }
        changed
    }

    /// Whether answers are still out.
    pub(crate) fn waits(&self) -> bool {
        self.known.values().any(|known| known.waits)
    }
}

impl Drop for Resolver {
    fn drop(&mut self) {
        let mut queue = self.crew.lock();
        queue.forget();
        queue.closed = true;
        drop(queue);
        self.crew.work.notify_all();
        self.crew.parts.notify_all();
    }
}

/// What the threads share.
struct Crew {
    queue: Mutex<Queue>,
    /// A question for the disk came in; a part of a path did.
    work: Condvar,
    parts: Condvar,
    disk: Disk,
    tx: Sender<(Job, Option<Target>)>,
    /// Files a test puts in the reader's place of reading them (none in daily use).
    seed: Mutex<Option<Index>>,
}

#[derive(Default)]
struct Queue {
    /// The questions for the disk, and those it knew nothing of: a part of a path, maybe.
    jobs: VecDeque<Job>,
    parts: Vec<Job>,
    /// The threads there are, and how many of them wait for work.
    workers: usize,
    idle: usize,
    /// How many threads ask about each place now.
    busy: HashMap<PathBuf, usize>,
    /// The thread that reads the files of the folder is there.
    reader: bool,
    /// The resolver is gone.
    closed: bool,
    wake: Option<Wake>,
}

impl Queue {
    fn forget(&mut self) {
        self.jobs.clear();
        self.parts.clear();
    }

    /// Whether one more thread is needed for the questions there are, and allowed.
    fn wants_worker(&self) -> bool {
        self.idle < self.jobs.len() && self.workers < WORKERS
    }

    /// The first question whose place has a thread to spare.
    fn next(&mut self) -> Option<Job> {
        let free = |job: &Job| self.busy.get(&job.place).is_none_or(|busy| *busy < PER_PLACE);
        let at = self.jobs.iter().position(free)?;
        let job = self.jobs.remove(at)?;
        *self.busy.entry(job.place.clone()).or_default() += 1;
        Some(job)
    }

    fn done(&mut self, place: &Path) {
        if let Some(busy) = self.busy.get_mut(place) {
            *busy -= 1;
            if *busy == 0 {
                self.busy.remove(place);
            }
        }
    }
}

impl Crew {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hands `job` to a thread, a new one when none waits for work.
    fn ask(self: &Arc<Self>, job: Job) {
        let mut queue = self.lock();
        queue.jobs.push_back(job);
        if queue.wants_worker() {
            let crew = Arc::clone(self);
            let started = std::thread::Builder::new()
                .name("spidair-links".into())
                .spawn(move || crew.work());
            // Without a thread the text stays plain.
            queue.workers += usize::from(started.is_ok());
        }
        drop(queue);
        self.work.notify_one();
    }

    /// A thread that asks the disk, until there was nothing to ask for [`IDLE`].
    fn work(self: Arc<Self>) {
        while let Some(job) = self.next() {
            let found = direct(&job, self.disk);
            self.lock().done(&job.place);
            if found.is_some() || part_of(&job).is_none() {
                self.answer(job, found);
            } else {
                self.ask_part(job);
            }
        }
    }

    fn next(&self) -> Option<Job> {
        let mut queue = self.lock();
        let until = Instant::now() + IDLE;
        loop {
            if let Some(job) = queue.next() {
                return Some(job);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || queue.closed {
                queue.workers -= 1;
                return None;
            }
            queue.idle += 1;
            queue = self
                .work
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            queue.idle -= 1;
        }
    }

    fn answer(&self, job: Job, found: Option<Target>) {
        self.tx.send((job, found)).ok();
        let wake = self.lock().wake.clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Hands `job` to the thread that knows the files of the folder.
    fn ask_part(self: &Arc<Self>, job: Job) {
        let mut queue = self.lock();
        queue.parts.push(job);
        if !queue.reader {
            let crew = Arc::clone(self);
            let started = std::thread::Builder::new()
                .name("spidair-link-names".into())
                .spawn(move || crew.read());
            queue.reader = started.is_ok();
        }
        drop(queue);
        self.parts.notify_one();
    }

    /// The thread that looks for parts of paths, until none was asked about for [`UNUSED`].
    fn read(self: Arc<Self>) {
        let seed = self.seed.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut names = Names {
            index: seed.unwrap_or_default(),
            round: 0,
        };
        while let Some(jobs) = self.next_parts() {
            let Some(newest) = jobs.iter().max_by_key(|job| job.round) else {
                continue;
            };
            names.read(newest);
            for (job, found) in names.find(jobs, self.disk) {
                self.answer(job, found);
            }
        }
    }

    fn next_parts(&self) -> Option<Vec<Job>> {
        let queue = self.lock();
        let (mut queue, _) = self
            .parts
            .wait_timeout_while(queue, UNUSED, |queue| queue.parts.is_empty() && !queue.closed)
            .unwrap_or_else(PoisonError::into_inner);
        queue.reader = !queue.parts.is_empty();
        queue.reader.then(|| std::mem::take(&mut queue.parts))
    }
}

/// The files below the folder, for the parts of their paths.
#[derive(Default)]
struct Names {
    index: Index,
    /// The round they were read in.
    round: u64,
}

impl Names {
    /// Reads the files below the folder of `job`, unless those that are there will do.
    fn read(&mut self, job: &Job) {
        let same = self.index.root == *job.base;
        let keep = FRESH.max(self.index.took * 10);
        let left = self.index.read_at.map(|at| keep.saturating_sub(at.elapsed()));
        let fresh = left.is_some_and(|left| !left.is_zero());
        if same && (fresh || self.round == job.round) {
            return;
        }
        self.round = job.round;
        self.index = Index::of(job.base.to_path_buf());
        let started = Instant::now();
        let until = started + WALK_LONGEST;
        let walk = Walk::start(job.base.to_path_buf());
        while !walk.drain(&mut self.index, until) {
            if gives_up(Instant::now() >= until, self.index.entries.len()) {
                self.index.truncated = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.index.took = if self.index.truncated {
            GIVEN_UP
        } else {
            started.elapsed()
        };
        self.index.read_at = Some(Instant::now());
    }

    /// Looks for `parts` in one pass over the files: how many paths end with each, and the first of them.
    fn count(&self, parts: &[(usize, Part)], fold: bool) -> Vec<(usize, Option<usize>)> {
        let mut hits = vec![(0, None); parts.len()];
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, (_, part)) in parts.iter().enumerate() {
            by_name.entry(last_name(&part.path, fold)).or_default().push(at);
        }
        for (at, entry) in self.index.entries.iter().enumerate() {
            let name = entry.rel.rsplit('/').next().unwrap_or_default();
            let same = if fold {
                by_name.get(&name.to_lowercase())
            } else {
                by_name.get(name)
            };
            let ending = same.into_iter().flatten();
            for &part in ending.filter(|&&part| parts[part].1.ends(&entry.rel, entry.dir, fold)) {
                hits[part].0 += 1;
                hits[part].1.get_or_insert(at);
            }
        }
        hits
    }

    /// Looks for the parts of `jobs`. The one file found is asked about: it may be gone since the files were read.
    fn find(&self, jobs: Vec<Job>, disk: Disk) -> Vec<(Job, Option<Target>)> {
        let mut parts = Vec::new();
        for (which, job) in jobs.iter().enumerate() {
            if let Some(part) = part_of(job) {
                parts.push((which, part));
            }
        }
        let hits = self.count(&parts, cfg!(windows));
        let mut found: Vec<Option<Target>> = vec![None; jobs.len()];
        for ((which, part), (count, first)) in parts.iter().zip(hits) {
            let Some(entry) = first.and_then(|at| self.index.entries.get(at)) else {
                continue;
            };
            if found[*which].is_some() {
                continue;
            }
            let path = self.index.root.join(&entry.rel);
            found[*which] = if count > 1 || self.index.truncated {
                Some(Target::Several(part.path.clone()))
            } else {
                ask_disk(&self.index.root, &path, disk).map(|folder| Target::at(path, folder, part.line))
            };
        }
        jobs.into_iter().zip(found).collect()
    }
}

/// Whether a walk that found `paths` so far ends before its last folder: its time is `over`, or they are too many.
fn gives_up(over: bool, paths: usize) -> bool {
    over || paths > WALK_MOST
}

/// A text that may be the end of a path below the folder.
struct Part {
    /// With `/` between its names, and none at its end.
    path: String,
    line: Option<u32>,
    /// It ends in a separator: only a folder is meant.
    folder: bool,
}

impl Part {
    /// Whether the path `rel` is this one or ends with it.
    fn ends(&self, rel: &str, dir: bool, fold: bool) -> bool {
        if self.folder && !dir {
            return false;
        }
        let Some(head) = rel.len().checked_sub(self.path.len()) else {
            return false;
        };
        let same = |tail: &str| {
            if fold {
                tail.to_lowercase() == self.path.to_lowercase()
            } else {
                tail == self.path
            }
        };
        rel.get(head..).is_some_and(same) && (head == 0 || rel.get(head - 1..head) == Some("/"))
    }
}

/// The last name of `path`, as it is compared: without its case where the disk has none (`fold`).
fn last_name(path: &str, fold: bool) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    if fold { name.to_lowercase() } else { name.to_owned() }
}

/// The part of a path that `job` may name: none for what starts at a root, and what a tool was given is that path only.
fn part_of(job: &Job) -> Option<Part> {
    if job.ask.look == Look::Exact {
        return None;
    }
    let (path, line) = location(&job.ask.text);
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let path = path.strip_prefix("./").unwrap_or(&path);
    let from_a_root = path.starts_with(['/', '~']) || path.starts_with("../") || path.contains(':');
    (like_a_path(path) && !from_a_root).then(|| Part {
        path: path.trim_end_matches('/').to_owned(),
        line,
        folder: path.ends_with('/'),
    })
}

/// What is right where `job` says.
fn direct(job: &Job, disk: Disk) -> Option<Target> {
    let (path, line) = location(&job.ask.text);
    let there = on_disk(&job.base, path)?;
    let folder = ask_disk(&job.base, &there, disk)?;
    // `name/` is a folder, not the file of that name.
    if !folder && path.ends_with(['/', '\\']) {
        return None;
    }
    Some(Target::at(there, folder, line))
}

/// Asks the disk (see [`Disk`]). A device or a pipe is neither a file nor a folder.
fn look_at(path: &Path) -> Option<bool> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_dir() || meta.is_file()).then(|| meta.is_dir())
}

/// The path on this machine that `text` names, seen from the folder `base`. `None` for one that is not asked about.
fn on_disk(base: &Path, text: &str) -> Option<PathBuf> {
    let text = if cfg!(windows) {
        windows_form(text, &base.to_string_lossy())?
    } else {
        text.to_owned()
    };
    match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            let home = home_dir()?;
            Some(changes_local::resolve(&home, rest.trim_start_matches(['/', '\\'])))
        }
        _ => Some(changes_local::resolve(base, &text)),
    }
}

/// [`Disk`], unless `path` leads to another host below `/net`: the automounter mounts whatever host is named there, so
/// such a path is refused before the disk hears of it. Only the host of `base` is asked.
fn ask_disk(base: &Path, path: &Path, disk: Disk) -> Option<bool> {
    // There is no automounter on Windows; its shares are refused by their spelling (`windows_form`).
    if !cfg!(windows) && leads_to_another_host(base, path) {
        return None;
    }
    disk(path)
}

/// Follows `path` one name at a time, the links on the way too (`docs -> /net`, `/proc/self/root`), and says whether it
/// comes below `/net` on another host than `base`. Nothing on that host is touched: a name is checked before it is read.
fn leads_to_another_host(base: &Path, path: &Path) -> bool {
    let mut real = PathBuf::new();
    let mut ahead: VecDeque<OsString> = path.iter().map(OsStr::to_owned).collect();
    let mut links = 0;
    while let Some(name) = ahead.pop_front() {
        if name == "." {
            continue;
        }
        if name == ".." {
            real.pop();
            continue;
        }
        real.push(&name);
        if net_host(&real).is_some_and(|host| net_host(base) != Some(host)) {
            return true;
        }
        // What is no link, or is not there, is left to the disk.
        let Ok(to) = std::fs::read_link(&real) else {
            continue;
        };
        links += 1;
        if links > MOST_LINKS {
            return true;
        }
        // From the folder of the link; an absolute target starts over, as `push` does with its root.
        real.pop();
        for name in to.iter().rev() {
            ahead.push_front(name.to_owned());
        }
    }
    false
}

/// The host a path below `/net` is on. macOS has the folder under `/System/Volumes/Data` too, and takes `/NET` for it.
fn net_host(path: &Path) -> Option<&OsStr> {
    let below = path
        .strip_prefix("/System/Volumes/Data")
        .or_else(|_| path.strip_prefix("/"))
        .ok()?;
    let mut names = below.iter();
    if !names.next()?.eq_ignore_ascii_case("net") {
        return None;
    }
    names.next()
}

/// `text` as Windows writes the path: `/c/Users` (Git Bash) and `C:/Users` are `C:\Users`. `None` for what must not be
/// asked about: a device, a share that `base` is not on, and what is no path there (`a:b`).
fn windows_form(text: &str, base: &str) -> Option<String> {
    // `\\?\UNC\srv\share` is `\\srv\share`: both are compared in that spelling.
    let plain_share = |path: String| match path.get(..8) {
        Some(head) if head.eq_ignore_ascii_case(r"\\?\UNC\") => format!(r"\\{}", path.get(8..).unwrap_or_default()),
        _ => path,
    };
    let text = plain_share(text.replace('/', "\\"));
    if text.starts_with("\\\\") {
        let base = plain_share(base.to_owned());
        let share = |path: &str| -> Vec<String> {
            let names = path.trim_start_matches('\\').split('\\').take(2);
            names.map(str::to_lowercase).collect()
        };
        return (base.starts_with("\\\\") && share(&text) == share(&base)).then_some(text);
    }
    let mut chars = text.chars();
    let begin = [chars.next(), chars.next(), chars.next()];
    match begin {
        [Some('\\'), Some(drive), None | Some('\\')] if drive.is_ascii_alphabetic() => {
            let rest = text.get(3..).unwrap_or_default();
            (!rest.contains(':')).then(|| format!("{}:\\{rest}", drive.to_ascii_uppercase()))
        }
        [Some(drive), Some(':'), Some('\\')] if drive.is_ascii_alphabetic() => {
            let rest = text.get(3..).unwrap_or_default();
            (!rest.contains(':')).then_some(text)
        }
        _ => (!text.contains(':')).then_some(text),
    }
}

/// The part of the machine that answers for `ask`: the folder of the conversation, else the drive or the first two folders
/// of the path, where a mount is.
fn place_of(base: &Path, ask: &Ask) -> PathBuf {
    let path = on_disk(base, location(&ask.text).0);
    match path {
        Some(path) if !path.starts_with(base) => path
            .components()
            .filter(|part| !matches!(part, Component::RootDir))
            .take(2)
            .collect(),
        _ => base.to_path_buf(),
    }
}

#[cfg(test)]
mod tests;
