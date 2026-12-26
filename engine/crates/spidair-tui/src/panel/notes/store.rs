//! The notes folder on disk: `<cwd>/.spidair/notes/`, one markdown file per note, read off the UI thread and written by
//! the operations the tab asks for. [`super::format`] is the markup of one file.
//!
//! **Nothing blocks the caller.** Every read, scan, create, rename and delete runs on a `std::thread::spawn` and
//! answers over the store's own `std::sync::mpsc` channel, which [`Store::tick`] drains without waiting. A reply
//! carries the id of the job that asked for it, so a scan that lands after the operator pointed the store at another
//! folder, or after another job started, is dropped instead of overwriting the newer state. One job runs at a time:
//! [`Store::busy`] keeps a keypress from racing the write before it.
//!
//! **The scan.** A scan lists the folder's `*.md` files (never `.trash/`, never a dot file), reads each one for its
//! title and the list's hint, and sorts them by modified time, newest first — the list the operator sees. The folder
//! is rescanned once a second ([`POLL`]), so a file the operator edits in `$EDITOR`, or the edit pane's own `ctrl+s`,
//! shows in the tab without a key. A folder that is not there is not created by a scan.
//!
//! **The legacy file.** The Notes tab used to be one file, `<cwd>/.spidair/notes.md`, a markdown task list. When the
//! folder is not there and that file is, a scan imports it once as ONE note called after its first heading (or its
//! first open item), keeps the file itself exactly where it was, and says so ([`Store::take_notice`]) so the view can
//! tell the operator once. From then on the folder exists and the legacy file is never read again.
//!
//! **Delete never unlinks.** `d` moves the note's file into `<cwd>/.spidair/notes/.trash/`, which is created by that
//! move and nothing else; a mistake stays recoverable by hand. Every write goes to a temp file beside its target and a
//! rename puts it in place, so a reader sees the old file or the new one and never half of either.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use super::format;

/// The session's own directory, under the folder the app was started in.
pub const DIR: &str = ".spidair";
/// The notes folder, under [`DIR`].
pub const NOTES: &str = "notes";
/// The name the tab used before it held many notes; imported once, never removed.
pub const LEGACY: &str = "notes.md";
/// The subfolder deleted notes are moved to.
pub const TRASH: &str = ".trash";
/// How often the folder is rescanned while the tab has one.
const POLL: Duration = Duration::from_secs(1);
/// How soon a tick asks again while a job is in flight.
const BUSY_POLL: Duration = Duration::from_millis(25);
/// The extension a note file has.
const EXT: &str = "md";

/// The notes folder of a session folder: `<cwd>/.spidair/notes`.
pub fn notes_dir(cwd: &Path) -> PathBuf {
    cwd.join(DIR).join(NOTES)
}

/// The legacy notes file beside that folder: `<cwd>/.spidair/notes.md`.
pub fn legacy_path(dir: &Path) -> Option<PathBuf> {
    Some(dir.parent()?.join(LEGACY))
}

/// One note: its file, the title on its heading, the list's hint and how old its last write is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// The markdown file under the notes folder.
    pub path: PathBuf,
    /// The note's title (a heading, else the file's name).
    pub title: String,
    /// The first open item, one line; `None` when every item is done or the note has no list.
    pub hint: Option<String>,
    /// Checked boxes in the note's task list (`- [x]`).
    pub done: usize,
    /// Boxes in the note's task list, checked and open; `0` for a note with no list.
    pub total: usize,
    /// When the file was last written.
    pub modified: SystemTime,
    /// How old that write was at the scan.
    pub age: Duration,
}

/// What a note's age reads as on its row: `now` under a minute, then minutes, hours and days. The label moves on the
/// minute, so the list is drawn again when a label changes, not for every second an age moves.
pub fn age_label(age: Duration) -> String {
    let secs = age.as_secs();
    match secs {
        0..60 => "now".to_owned(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// Whether two scans show the same list: the same notes in the same order, each with the title, hint, counts and the
/// age label it shows.
pub(crate) fn same_shown(old: &[Note], new: &[Note]) -> bool {
    old.len() == new.len()
        && old.iter().zip(new).all(|(a, b)| {
            a.path == b.path
                && a.title == b.title
                && a.hint == b.hint
                && a.done == b.done
                && a.total == b.total
                && age_label(a.age) == age_label(b.age)
        })
}

/// What a background job answers, with the id of the job that asked.
#[derive(Debug)]
enum Reply {
    /// The folder as it is now, with whether a legacy file was just imported, whether this scan followed a change, and the
    /// note that change wrote.
    Scanned {
        job: u64,
        notes: Vec<Note>,
        imported: bool,
        changed: bool,
        written: Option<PathBuf>,
    },
    /// The folder could not be read or the operation failed; `changed` says which.
    Failed { job: u64, changed: bool, error: String },
}

/// What a job does before it scans: one change to the folder, `None` for a plain read.
#[derive(Debug)]
enum Op {
    /// Write a new note whose heading is this title.
    Create(String),
    /// Retitle the note at this path, renaming its file when the slug moves.
    Rename(PathBuf, String),
    /// Move the note at this path into `.trash/`.
    Delete(PathBuf),
}

/// The notes folder and the list it holds. See the [module docs](self).
#[derive(Debug)]
pub struct Store {
    /// The notes folder; `None` until the session folder is known (nothing is read or written then).
    dir: Option<PathBuf>,
    /// `<cwd>/.spidair/notes.md`, the single file the tab used before the folder; `None` without a folder.
    legacy: Option<PathBuf>,
    /// The notes, newest first.
    notes: Vec<Note>,
    /// Id of the current job: a reply that names another one is stale and dropped.
    job: u64,
    /// A job is in flight (a scan or a change).
    busy: bool,
    /// The last change failed and its error is still to be read.
    op_failed: bool,
    /// The note the last create or rename wrote, until the view has taken it.
    written: Option<PathBuf>,
    /// A legacy file was imported and the view has not said so yet.
    notice: Option<String>,
    /// The last error, for the view to show. A failed read is cleared by the next good scan; a failed change stays
    /// until a change succeeds, so the operator can read it after the scan that follows the failure.
    error: Option<String>,
    /// When the folder is scanned again.
    next_check: Option<Instant>,
    /// The background jobs' channel: the replies come here.
    jobs: Receiver<Reply>,
    /// The sending end, cloned into every job thread.
    tx: Sender<Reply>,
}

impl Default for Store {
    /// A store with no folder: nothing is read or written.
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    /// A store with no folder: nothing is read or written until [`Store::set_dir`].
    pub fn new() -> Self {
        let (tx, jobs) = mpsc::channel();
        Self {
            dir: None,
            legacy: None,
            notes: Vec::new(),
            job: 0,
            busy: false,
            written: None,
            notice: None,
            error: None,
            op_failed: false,
            next_check: None,
            jobs,
            tx,
        }
    }

    /// Points the store at `dir` (the notes folder itself), forgetting the notes of the old one; [`Store::load`]
    /// reads it. The legacy file is taken from the folder's parent, `<cwd>/.spidair/notes.md`.
    pub fn set_dir(&mut self, dir: PathBuf) {
        if self.dir.as_deref() == Some(dir.as_path()) {
            return;
        }
        self.legacy = legacy_path(&dir);
        self.dir = Some(dir);
        self.notes.clear();
        self.busy = false;
        self.written = None;
        self.notice = None;
        self.error = None;
        self.op_failed = false;
        self.next_check = None;
        // A reply still in flight belongs to the old folder: the id keeps it out.
        self.job = self.job.wrapping_add(1);
    }

    /// The notes folder, `None` before [`Store::set_dir`].
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The notes as the tab shows them, newest first.
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    /// How many notes there are.
    pub fn count(&self) -> usize {
        self.notes.len()
    }

    /// The last error, if any (the view shows it; the next good scan clears it).
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The one-time legacy import message, taken once: the view says it and forgets it.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// Reads the folder on a background thread ([`Store::tick`] applies the answer).
    pub fn load(&mut self) {
        self.start(None);
    }

    /// The note the last create or rename wrote, once: the view selects it.
    pub fn take_written(&mut self) -> Option<PathBuf> {
        self.written.take()
    }

    /// Creates a note whose heading is `title`; false when there is nothing to write, no folder, or a job is in
    /// flight (the view settles first).
    pub fn create(&mut self, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        self.start(Some(Op::Create(title.to_owned())))
    }

    /// Retitles the note at `path` and renames its file when the slug moves.
    pub fn rename(&mut self, path: PathBuf, title: &str) -> bool {
        let title = title.trim();
        if title.is_empty() {
            return false;
        }
        self.start(Some(Op::Rename(path, title.to_owned())))
    }

    /// Moves the note at `path` into `.trash/`; never unlinks it.
    pub fn delete(&mut self, path: PathBuf) -> bool {
        self.start(Some(Op::Delete(path)))
    }

    /// Advances the store to `now`: applies the replies that arrived and, while the tab is shown (`shown`), rescans the
    /// folder when it is due. A hidden store reads no folder; its next scan is due at once when it is shown again. True
    /// when the list changed and the screen must be drawn again.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        let redraw = self.drain();
        if self.dir.is_none() {
            return redraw;
        }
        let due = self.next_check.unwrap_or(now);
        if shown && now >= due && !self.busy {
            self.next_check = Some(now + POLL);
            self.start(None);
        }
        redraw
    }

    /// When the store next needs a tick at `now`: the next scan, or the next look at the channel while a job is in
    /// flight. `None` without a folder, and while the tab is hidden (no scan is due then).
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        self.dir.as_ref()?;
        if !shown {
            return None;
        }
        if self.busy {
            return Some(now + BUSY_POLL);
        }
        Some(self.next_check.unwrap_or(now + POLL))
    }

    /// Starts the job for `op` (a scan alone when `None`) on a background thread, always followed by a scan of the
    /// folder. False when a job is already in flight or there is no folder.
    fn start(&mut self, op: Option<Op>) -> bool {
        let (Some(dir), Some(legacy)) = (self.dir.clone(), self.legacy.clone()) else {
            return false;
        };
        if self.busy {
            return false;
        }
        self.job = self.job.wrapping_add(1);
        let job = self.job;
        let tx = self.tx.clone();
        let changed = op.is_some();
        self.busy = true;
        let spawned = std::thread::Builder::new().name("notes-job".to_owned()).spawn(move || {
            let outcome = match op {
                Some(op) => perform(&dir, op).and_then(|written| Ok((scan(&dir, &legacy)?, written))),
                None => scan(&dir, &legacy).map(|scanned| (scanned, None)),
            };
            let reply = match outcome {
                Ok(((notes, imported), written)) => Reply::Scanned {
                    job,
                    notes,
                    imported,
                    changed,
                    written,
                },
                Err(error) => Reply::Failed {
                    job,
                    changed,
                    error: error.to_string(),
                },
            };
            let _ = tx.send(reply);
        });
        if spawned.is_err() {
            self.busy = false;
            self.error = Some("could not start the notes thread".to_owned());
            false
        } else {
            true
        }
    }

    /// Applies every reply that arrived, without waiting. True when the list changed.
    fn drain(&mut self) -> bool {
        let mut redraw = false;
        while let Ok(reply) = self.jobs.try_recv() {
            match reply {
                Reply::Scanned {
                    job,
                    notes,
                    imported,
                    changed,
                    written,
                } if job == self.job => {
                    self.written = written.or(self.written.take());
                    redraw |= self.apply_scan(notes, imported, changed);
                }
                Reply::Failed { job, changed, error } if job == self.job => {
                    self.busy = false;
                    self.op_failed = changed;
                    self.error = Some(error);
                    redraw = true;
                }
                Reply::Scanned { .. } | Reply::Failed { .. } => self.busy = false,
            }
        }
        redraw
    }

    /// Applies a good scan: the new list, and the import message when this one imported the legacy file. A failed
    /// change keeps its error until a change succeeds; a failed read does not. True when what the tab shows changed:
    /// a scan that found the same notes and cleared nothing changes nothing.
    fn apply_scan(&mut self, notes: Vec<Note>, imported: bool, changed: bool) -> bool {
        self.busy = false;
        let list_changed = !same_shown(&self.notes, &notes);
        self.notes = notes;
        let had_error = self.error.is_some();
        if changed || !self.op_failed {
            self.error = None;
            self.op_failed = false;
        }
        if imported {
            self.notice = Some(format!("imported {LEGACY} as one note"));
        }
        list_changed || imported || (had_error && self.error.is_none())
    }
}

/// Reads the notes folder; when it is not there and the legacy file is, imports that file first as one note. True in
/// the second half of the pair when an import happened.
fn scan(dir: &Path, legacy: &Path) -> io::Result<(Vec<Note>, bool)> {
    let mut imported = false;
    if !dir.is_dir() {
        if legacy.is_file() {
            import(dir, legacy)?;
            imported = true;
        } else {
            return Ok((Vec::new(), false));
        }
    }
    let mut notes = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !is_note(&path) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let text = fs::read_to_string(&path).unwrap_or_default();
        let title = format::title(&text).unwrap_or_else(|| format::stem_title(&path));
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let (done, total) = format::counts(&text);
        notes.push(Note {
            path,
            title,
            hint: format::hint(&text),
            done,
            total,
            modified,
            age: age_of(modified),
        });
    }
    notes.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.title.cmp(&b.title)));
    Ok((notes, imported))
}

/// Whether `path` is a note file: a `.md` file that is not a dot file (the trash is a folder, temp files are dots).
fn is_note(path: &Path) -> bool {
    if path.extension().is_none_or(|ext| ext != EXT) {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| !name.starts_with('.'))
}

/// Writes the legacy file as one note into `dir`, leaving the legacy file alone. The note is named after the file's
/// first heading, else its first open item, else "imported notes".
fn import(dir: &Path, legacy: &Path) -> io::Result<()> {
    import_with(dir, legacy, write_atomic)
}

/// [`import`], with the write of the note as a parameter: a test fails it.
fn import_with(dir: &Path, legacy: &Path, write: impl FnOnce(&Path, &str) -> io::Result<()>) -> io::Result<()> {
    let text = String::from_utf8_lossy(&fs::read(legacy)?).into_owned();
    fs::create_dir_all(dir)?;
    let title = format::title(&text)
        .or_else(|| format::hint(&text))
        .unwrap_or_else(|| "imported notes".to_owned());
    let body = if format::title(&text).is_some() {
        text
    } else {
        format::with_title(&text, &title)
    };
    let written = unique_path(dir, &format::slug(&title), None).and_then(|path| write(&path, &body));
    // The folder's being there says the import is done: a failed one takes its empty folder back.
    written.inspect_err(|_| {
        fs::remove_dir(dir).ok();
    })
}

/// Does one change to the folder. Every branch leaves a readable file behind or fails whole. Returns the note it wrote.
fn perform(dir: &Path, op: Op) -> io::Result<Option<PathBuf>> {
    match op {
        Op::Create(title) => {
            fs::create_dir_all(dir)?;
            let path = unique_path(dir, &format::slug(&title), None)?;
            write_atomic(&path, &format::heading(&title))?;
            Ok(Some(path))
        }
        Op::Rename(path, title) => {
            // A note that is not UTF-8 (or is gone) is not a note to write over: the read fails and the rename fails
            // with it, leaving the bytes on disk as they are instead of replacing them with the bare heading.
            let text = fs::read_to_string(&path)?;
            let text = format::with_title(&text, &title);
            let target = unique_path(dir, &format::slug(&title), Some(&path))?;
            if target != path {
                fs::rename(&path, &target)?;
            }
            write_atomic(&target, &text)?;
            Ok(Some(target))
        }
        Op::Delete(path) => {
            let trash = dir.join(TRASH);
            fs::create_dir_all(&trash)?;
            let name = path
                .file_name()
                .map_or_else(|| "note.md".to_owned(), |name| name.to_string_lossy().into_owned());
            let target = unique_named(&trash, &name)?;
            fs::rename(&path, target)?;
            Ok(None)
        }
    }
}

/// The first free `<slug>.md`, `<slug>-2.md`, … in `dir`, never returning `keep` itself (the file being renamed).
fn unique_path(dir: &Path, slug: &str, keep: Option<&Path>) -> io::Result<PathBuf> {
    for n in 1..=u32::MAX {
        let name = if n == 1 {
            format!("{slug}.{EXT}")
        } else {
            format!("{slug}-{n}.{EXT}")
        };
        let path = dir.join(name);
        if keep.is_some_and(|keep| keep == path) || !path.exists() {
            return Ok(path);
        }
    }
    Err(io::Error::other("no free file name"))
}

/// The first free `name` (or `stem-2.ext`, …) in `dir`: what the trash keeps a deleted note under.
fn unique_named(dir: &Path, name: &str) -> io::Result<PathBuf> {
    let stem = Path::new(name)
        .file_stem()
        .map_or_else(|| "note".to_owned(), |stem| stem.to_string_lossy().into_owned());
    for n in 1..=u32::MAX {
        let candidate = if n == 1 {
            name.to_owned()
        } else {
            format!("{stem}-{n}.{EXT}")
        };
        let path = dir.join(candidate);
        if !path.exists() {
            return Ok(path);
        }
    }
    Err(io::Error::other("no free file name"))
}

/// Writes `text` to `path` atomically: the text goes to a temp file beside the file and a rename puts it in place, so
/// a reader sees either the old file or the new one and never half of either.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map_or_else(|| format!("note.{EXT}"), |name| name.to_string_lossy().into_owned());
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = dir.join(format!(".{name}.spidair-{}-{nanos}", std::process::id()));
    fs::write(&temp, text.as_bytes())?;
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&temp);
            Err(err)
        }
    }
}

/// How old `modified` is now (nothing in the future: a clock jump reads as new).
fn age_of(modified: SystemTime) -> Duration {
    SystemTime::now().duration_since(modified).unwrap_or_default()
}

#[cfg(test)]
impl Store {
    /// Marks a job in flight, as a scan does, or done with it: a change asked while the store is busy is refused.
    #[cfg(test)]
    pub(crate) fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
    }

    /// A store of `notes` at `dir` with nothing on disk yet: what a render test shows without touching a file.
    pub(crate) fn seeded(dir: PathBuf, notes: Vec<Note>) -> Self {
        let mut store = Self::new();
        store.legacy = legacy_path(&dir);
        store.dir = Some(dir);
        store.notes = notes;
        store
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;

    /// A write that fails (a full disk) must not leave the folder behind: the folder's being there means "imported".
    #[test]
    fn a_failed_import_is_tried_again_at_the_next_scan() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("notes");
        let legacy = temp.path().join("notes.md");
        fs::write(&legacy, "- [ ] ship it\n").expect("legacy");
        let failed = import_with(&dir, &legacy, |_, _| Err(io::Error::other("disk full")));
        assert!(failed.is_err());
        assert!(!dir.exists());
        let (notes, imported) = scan(&dir, &legacy).expect("scan");
        assert!(imported);
        assert_eq!(notes.len(), 1);
    }
}
