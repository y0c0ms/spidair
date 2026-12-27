//! A session file: Pi's `SessionManager` (append-only JSONL tree, leaf pointer, branches, resume).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use spidair_types::ids::{iso_timestamp, new_entry_id_unique, now_iso, now_ms};
use spidair_types::{
    BranchSummaryMessage, CompactionSummaryMessage, ContentBlock, Error, Extra, IMPORTED_FROM, Message, Model, Result,
    ThinkingLevel, UserContent, log_line, without_voice_note,
};

use crate::context::{AfterReply, Context, ModelRef, current_system_message, iso_ms, project, project_sourced};
use crate::entry::{
    BranchSummaryEntry, CURRENT_VERSION, CompactionEntry, ContextEditEntry, CustomEntry, CustomMessageEntry, Entry,
    MessageEntry, ModelChangeEntry, RepairEntry, SessionHeader, SessionInfoEntry, ThinkingLevelChangeEntry,
};
use crate::inbox::InboxTracker;
use crate::index::{self, Kind, Line, Record};
use crate::lock;
use crate::migrate::migrate_file;
use crate::older::OlderEntries;
use crate::saver::append_message_entry;
use crate::session_id::{new_session_id, session_file_name};

/// What a host says when the session it opened is held by another spidair process (another pane). Both write to it, so
/// their turns can interleave; nothing is refused. `/clone` makes a copy of the session that is one handle's own.
pub const OPEN_ELSEWHERE_MESSAGE: &str = "This session is open in another pane or spidair: both write to it, so their turns can interleave. /clone makes a copy of it that is yours alone.";

/// What a host says once when a session stops being saved (see [`Session::is_detached`]). The detail of the failure is
/// logged with it.
pub const DETACHED_MESSAGE: &str =
    "another program deleted, locked or made the session file first; this session is no longer being saved";

/// The error of a write after the session was handed over to a new build (see [`Session::release_hold`]).
const HANDED_OVER_MESSAGE: &str = "the session was handed over to a new engine; this one writes nothing more to it";

/// The entries [`Session::load`] has parsed on the calling thread so far. A test reads the difference over one
/// operation: the entries that operation reads from the file.
pub fn entries_loaded_on_this_thread() -> u64 {
    ENTRIES_LOADED.with(std::cell::Cell::get)
}

thread_local! {
    static ENTRIES_LOADED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static LOAD_OBSERVER: std::cell::RefCell<Option<LoadObserver>> = const { std::cell::RefCell::new(None) };
}

/// Told the bytes of a session file each read of this thread takes (see [`with_load_progress`]).
pub type LoadObserver = std::rc::Rc<dyn Fn(u64)>;

/// Runs `f` with `observer` told each chunk of session bytes this thread reads: each line the scan of a file reads and
/// each entry the loads and the path reader parse. The observer is removed when `f` returns (or panics), so the caller
/// can draw progress while the load runs on its thread.
pub fn with_load_progress<T>(observer: LoadObserver, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<LoadObserver>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            LOAD_OBSERVER.with(|o| *o.borrow_mut() = previous);
        }
    }
    let _restore = Restore(LOAD_OBSERVER.with(|o| o.replace(Some(observer))));
    f()
}

/// Reports `bytes` read from a session file to the observer of this thread, if one is set.
pub(crate) fn report_load(bytes: u64) {
    let observer = LOAD_OBSERVER.with(|o| o.borrow().clone());
    if let Some(observer) = observer {
        observer(bytes);
    }
}

/// A compaction to append (see [`Session::append_compaction`]).
#[derive(Debug, Clone, Default)]
pub struct NewCompaction {
    /// The summary text.
    pub summary: String,
    /// First entry kept after the summary; `None` keeps nothing.
    pub first_kept_entry_id: Option<String>,
    /// Context tokens before compaction.
    pub tokens_before: u64,
    /// Compactor specific data.
    pub details: Option<Value>,
    /// Usage of the summary request.
    pub usage: Option<Value>,
    /// True when an extension made the summary.
    pub from_hook: Option<bool>,
}

/// The entries of a session's active path, read one at a time from its file (see [`Session::path_reader`]). Lines
/// that are not entries are skipped, as on open: a resumed screen shows the conversation it can read.
#[derive(Debug)]
pub struct PathReader {
    path: PathBuf,
    /// Opened at the first entry that is on disk.
    file: Option<File>,
    /// Lines written here and not saved yet, for a session created in this run.
    pending: Vec<u8>,
    disk_len: u64,
    /// Where each entry's line starts and how long it is, root first, and the one being read.
    spans: Vec<(u64, u64)>,
    next: usize,
}

impl PathReader {
    /// The length of the line of entry `index` (0 past the end).
    pub(crate) fn span_len(&self, index: usize) -> u64 {
        self.spans.get(index).map_or(0, |&(_, len)| len)
    }

    /// A reader of its own over the entries `range` of this one's, with its own file handle.
    pub(crate) fn slice(&self, range: std::ops::Range<usize>) -> Self {
        Self {
            path: self.path.clone(),
            file: None,
            pending: self.pending.clone(),
            disk_len: self.disk_len,
            spans: self.spans.get(range).map(<[_]>::to_vec).unwrap_or_default(),
            next: 0,
        }
    }
}

impl Iterator for PathReader {
    type Item = Entry;

    fn next(&mut self) -> Option<Entry> {
        while let Some(&(off, len)) = self.spans.get(self.next) {
            self.next += 1;
            let start = usize::try_from(off.saturating_sub(self.disk_len)).ok()?;
            let bytes = if off >= self.disk_len {
                let end = start.checked_add(usize::try_from(len).ok()?)?;
                self.pending.get(start..end)?.to_vec()
            } else {
                let file = match &mut self.file {
                    Some(file) => file,
                    None => self.file.insert(File::open(&self.path).ok()?),
                };
                match index::read_shared(file, |file| index::read_at(file, off, len)) {
                    Ok(bytes) => bytes,
                    Err(_) => return None,
                }
            };
            if let Ok(entry) = Entry::read(&bytes) {
                report_load(len);
                return Some(entry);
            }
            report_load(len);
        }
        None
    }
}

/// A session file found by [`Session::list`].
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    /// The file.
    pub path: PathBuf,
    /// The header of the file.
    pub header: SessionHeader,
    /// Last modification of the file.
    pub modified: SystemTime,
}

/// An open session: the header and a light index of the entries; entry bodies stay in the file until read.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the handle's file state: each flag is read on its own"
)]
pub struct Session {
    path: PathBuf,
    header: SessionHeader,
    records: Vec<Record>,
    by_id: HashMap<String, usize>,
    pub(crate) leaf: Option<usize>,
    /// Length of the file as written by us; lines at offsets past it are still in `pending`.
    disk_len: u64,
    /// Lines of a new session not written yet: Pi creates the file at the first user or assistant message.
    pending: Vec<u8>,
    on_disk: bool,
    /// The file ends without a newline: the next append starts one.
    needs_newline: bool,
    /// Lines of the file that are not JSON (garbage, a torn write). Skipped; the file stays writable.
    garbage: usize,
    /// Lines that are JSON but not readable entries, and earlier entries with a repeated id. Skipped; while any, the
    /// file is read-only (a newer spidair may have written it).
    unknown: usize,
    /// What the inbox capture remembers between the events of a run (see `inbox`).
    pub(crate) inbox: InboxTracker,
    /// The shared hold on the file while the session is open (see `lock`). `None` until the file exists.
    hold: Option<lock::Hold>,
    /// A write to the file failed for good (it was deleted or locked by another program, see [`is_lost`]): nothing more is
    /// written to it.
    detached: bool,
    /// The finished messages that the file could not take for now (a full disk), oldest first. They are written before the
    /// next append (see [`Session::save_unsaved`]), so the file gets every message once, in order.
    unsaved: Vec<Message>,
    /// The hand-over of a restart gave the file to the new build (see `release_hold`): this handle writes nothing more.
    handed_over: bool,
    /// Another process held the file when this one opened it (see `is_open_elsewhere`).
    open_elsewhere: bool,
    /// The identity of the file this handle indexed (see `same_file`). An append that finds another identity under the name
    /// means the file was replaced, and the file is indexed again from its start. The handle is held for as long as the
    /// session is open, so it is also what another program's replace or delete of the file meets.
    file_id: Option<same_file::Handle>,
}

/// The identity of the file at `path` (`None` when it cannot be read).
fn file_id_of(path: &Path) -> Option<same_file::Handle> {
    same_file::Handle::from_path(path).ok()
}

/// The identity of the file `file` is open on (`file` itself is not consumed: the handle is made from a duplicate).
fn file_id_of_open(file: &File) -> std::io::Result<same_file::Handle> {
    same_file::Handle::from_file(file.try_clone()?)
}

/// Pi's directory for the sessions of `cwd`: `<agent_dir>/sessions/--<cwd with / \ : as ->--`.
pub fn default_session_dir(agent_dir: &Path, cwd: &Path) -> PathBuf {
    let cwd = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let cwd = cwd.to_string_lossy();
    let trimmed = cwd.strip_prefix(['/', '\\']).unwrap_or(&cwd);
    let safe: String = trimmed
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c })
        .collect();
    agent_dir.join("sessions").join(format!("--{safe}--"))
}

/// The header of a session file: its first parsed line, which must be a `session` line. Garbage before it is
/// skipped, as Pi does.
fn read_header(path: &Path) -> Result<SessionHeader> {
    index::read_session(path, |file| {
        for line in BufReader::new(file).split(b'\n') {
            match index::parse_line(&line?, 0) {
                Some(Line::Header(h)) => return Ok(*h),
                Some(Line::Entry(_) | Line::SecondHeader) => break,
                Some(Line::Garbage | Line::Unknown) | None => {}
            }
        }
        Err(Error::Session(format!("not a session file: {}", path.display())))
    })
}

/// The tool that the session line `line` says it was imported from: the header, or an answer. Only a line that names the mark is
/// parsed.
fn import_mark(line: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(line);
    if !text.contains(IMPORTED_FROM) {
        return None;
    }
    let value: Value = serde_json::from_str(&text).ok()?;
    let holder = if value["type"] == "session" {
        &value
    } else {
        &value["message"]
    };
    let tool = holder.get(IMPORTED_FROM)?;
    Some(tool.as_str().unwrap_or("another tool").to_owned())
}

/// The bytes read from the end of a session file by [`check_opens`]: the last entries that the check parses.
const OPEN_CHECK_TAIL_BYTES: u64 = 64 << 10;

/// Checks that the session file at `path` opens, reading only its header line and its last [`OPEN_CHECK_TAIL_BYTES`]:
/// the time does not grow with the file, which is what a restart's preflight needs. Garbage lines are skipped, as on
/// open. Writes nothing and takes no claim on the file.
///
/// # Errors
/// The file cannot be read, or it has no session header.
pub fn check_opens(path: &Path) -> Result<SessionHeader> {
    check_opens_with_tail(path, OPEN_CHECK_TAIL_BYTES).map(|(header, _)| header)
}

/// [`check_opens`] with the tail length given, and the bytes of the tail it read (at most `tail`).
fn check_opens_with_tail(path: &Path, tail: u64) -> Result<(SessionHeader, u64)> {
    let header = read_header(path)?;
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(tail);
    let read = index::read_shared(&mut file, |file| {
        file.seek(SeekFrom::Start(start))?;
        let mut lines = BufReader::new(file).split(b'\n');
        if start > 0 {
            // The line the tail starts in is cut: the entry before it is not read.
            lines.next();
        }
        for line in lines {
            index::parse_line(&line?, 0);
        }
        Ok(len - start)
    })?;
    Ok((header, read))
}

/// The text of the first user message of the session file `file`, read from its start (see `Session::first_user_text`).
fn first_user_text_of(file: &mut File) -> Result<Option<String>> {
    // A line that is not UTF-8 (a write cut inside a character) is garbage, as any line that is not JSON: it is skipped.
    for line in BufReader::new(file).split(b'\n') {
        let Ok(Entry::Message(entry)) = Entry::read(&line?) else {
            continue;
        };
        if let Message::User(user) = entry.message {
            return Ok(Some(without_voice_note(&user.content.text()).to_owned()));
        }
    }
    Ok(None)
}

/// Pi's name cleanup: every run of CR/LF becomes one space, then the ends are trimmed.
pub(crate) fn sanitise_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut in_break = false;
    for c in name.chars() {
        if matches!(c, '\r' | '\n') {
            if !in_break {
                out.push(' ');
            }
            in_break = true;
        } else {
            in_break = false;
            out.push(c);
        }
    }
    out.trim().to_owned()
}

/// The header of a new session for `cwd`, with a fresh id and the current time.
fn new_header(cwd: &Path, parent_session: Option<String>) -> Result<SessionHeader> {
    let cwd = std::path::absolute(cwd)?;
    Ok(SessionHeader {
        kind: "session".into(),
        version: Some(CURRENT_VERSION),
        id: new_session_id(),
        timestamp: now_iso(),
        cwd: cwd.to_string_lossy().into_owned(),
        parent_session,
        extra: Extra::new(),
    })
}

/// The index record of the line `line` (with its newline) written at `off`: one rule for the file and the pending
/// lines, as on open.
fn indexed(line: &[u8], off: u64) -> Result<Record> {
    match index::parse_line(&line[..line.len() - 1], off) {
        Some(Line::Entry(record)) => Ok(record),
        _ => Err(Error::Session("a written entry does not read back as an entry".into())),
    }
}

/// Keeps the last record of each id (Pi's `byId` is last-wins); the kept records keep their order, so the last
/// line stays the leaf. Returns the records and how many were dropped.
fn dedupe(records: Vec<Record>) -> (Vec<Record>, usize) {
    let mut last: HashMap<String, usize> = HashMap::with_capacity(records.len());
    for (i, r) in records.iter().enumerate() {
        last.insert(r.id.clone(), i);
    }
    let before = records.len();
    let kept: Vec<Record> = records
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| (last[&r.id] == i).then_some(r))
        .collect();
    let dropped = before - kept.len();
    (kept, dropped)
}

/// Whether the session file at `path` is in a format of an earlier version.
fn is_old_format(path: &Path) -> Result<bool> {
    Ok(read_header(path)?.version.unwrap_or(1) < CURRENT_VERSION)
}

/// Migrates the session file at `path` to the current format. The rewrite replaces the file, so no session may have it open; another
/// spidair that migrates it right now is waited for, and has then done the work.
fn migrate_alone(path: &Path) -> Result<()> {
    let claim = if let Some(claim) = lock::claim(path)? {
        Some(claim)
    } else {
        drop(lock::hold_for_open(path)?);
        if !is_old_format(path)? {
            return Ok(());
        }
        lock::claim(path)?
    };
    let claim = claim.ok_or_else(|| {
        Error::Session(format!(
            "this session is open in a running spidair; not changed ({})",
            path.display()
        ))
    })?;
    if is_old_format(path)? {
        migrate_file(path, read_header(path)?.version.unwrap_or(1))?;
        let _ = fs::remove_file(index::index_path(path));
    }
    drop(claim);
    Ok(())
}

fn not_found(id: &str) -> Error {
    Error::Session(format!("entry {id} not found"))
}

impl Session {
    /// Starts a new session for `cwd` in `dir`. The file `<time>_<id>.jsonl` is written at the first user or
    /// assistant message, like Pi.
    pub fn create(dir: &Path, cwd: &Path) -> Result<Self> {
        Self::create_with(dir, cwd, None)
    }

    /// [`Session::create`] with the header's `parentSession` set (a fork's link to its source file).
    pub(crate) fn create_with(dir: &Path, cwd: &Path, parent_session: Option<String>) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let header = new_header(cwd, parent_session)?;
        let name = session_file_name(&header.timestamp, &header.id);
        Self::with_header(dir.join(name), header)
    }

    /// Writes into the header of this session, which has no file yet, that it was brought over from `tool` (see
    /// [`Session::imported_from`]).
    pub(crate) fn mark_imported(&mut self, tool: &str) -> Result<()> {
        self.header.extra.insert(IMPORTED_FROM.to_owned(), tool.into());
        self.pending = serde_json::to_vec(&self.header)?;
        self.pending.push(b'\n');
        Ok(())
    }

    /// Starts a new session for `cwd` in the file `path` (`--session <path>` of a file that does not exist yet). The
    /// file is written at the first user or assistant message, like [`Session::create`]; its parent directory is
    /// made if missing.
    pub fn create_at(path: &Path, cwd: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        Self::with_header(path.to_path_buf(), new_header(cwd, None)?)
    }

    /// An unsaved session at `path` whose only pending line is `header`.
    fn with_header(path: PathBuf, header: SessionHeader) -> Result<Self> {
        let mut pending = serde_json::to_vec(&header)?;
        pending.push(b'\n');
        Ok(Self {
            path,
            header,
            records: Vec::new(),
            by_id: HashMap::new(),
            leaf: None,
            disk_len: 0,
            pending,
            on_disk: false,
            needs_newline: false,
            garbage: 0,
            unknown: 0,
            inbox: InboxTracker::default(),
            hold: None,
            detached: false,
            unsaved: Vec::new(),
            handed_over: false,
            open_elsewhere: false,
            file_id: None,
        })
    }

    /// Opens an existing session file; the leaf is its last entry. Old format versions are migrated in place.
    pub fn open(path: &Path) -> Result<Self> {
        if is_old_format(path)? {
            migrate_alone(path)?;
        }
        // A rewrite that is under way is waited for first: who has the file after it has the session open.
        drop(lock::hold_for_open(path)?);
        // Checked before this handle takes its own hold: another process holding the file is a claim refused by it.
        let open_elsewhere = lock::held_by_another_process(path)?;
        let hold = lock::hold_for_open(path)?;
        // Taken before the file is read: a replacement after this point is seen at the next append.
        let file_id = file_id_of(path);
        let loaded = index::load(path);
        let exact = loaded.as_ref().is_some_and(|(_, exact)| *exact);
        let (mut header, mut records, mut garbage, mut unknown, from) = match loaded {
            Some((idx, _)) => (Some(idx.header), idx.records, idx.garbage, idx.unknown, idx.covered),
            None => (None, Vec::new(), 0, 0, 0),
        };
        let tail = index::scan(path, from)?;
        if from == 0 {
            header = tail.header;
        }
        let header = header.ok_or_else(|| Error::Session(format!("not a session file: {}", path.display())))?;
        records.extend(tail.records);
        garbage += tail.garbage;
        unknown += tail.unknown;
        // The index keeps the raw records and the counts, so duplicates are found again on every open.
        if !exact {
            // A side file: when it cannot be written the next open scans the session again, and the open is not failed.
            if let Err(e) = index::save(path, &header, &records, tail.covered, garbage, unknown) {
                log_line(&format!("session index of {} not saved: {e}", path.display()));
            }
        }
        let (records, duplicates) = dedupe(records);
        let garbage = usize::try_from(garbage).unwrap_or(usize::MAX);
        let unknown = usize::try_from(unknown)
            .unwrap_or(usize::MAX)
            .saturating_add(duplicates);
        let by_id = records.iter().enumerate().map(|(i, r)| (r.id.clone(), i)).collect();
        let session = Self {
            path: path.to_path_buf(),
            header,
            leaf: records.len().checked_sub(1),
            records,
            by_id,
            // The bytes the records cover, not the file size now: another writer may append between the scan and a stat,
            // and those lines would then look read when they were never indexed (catch_up would skip them).
            disk_len: tail.covered,
            pending: Vec::new(),
            on_disk: true,
            needs_newline: tail.partial,
            garbage,
            unknown,
            inbox: InboxTracker::default(),
            hold: Some(hold),
            detached: false,
            unsaved: Vec::new(),
            handed_over: false,
            open_elsewhere,
            file_id,
        };
        if let Some(leaf) = session.leaf_id().filter(|_| !session.leaf_reaches_root()) {
            log_line(&format!(
                "session {}: the chain of its last entry {leaf} does not reach the root; it resumes on that branch",
                path.display()
            ));
        }
        Ok(session)
    }

    /// Session files in `dir` with a valid header, most recently modified first.
    pub fn list(dir: &Path) -> Result<Vec<SessionInfo>> {
        let mut out = Vec::new();
        for item in fs::read_dir(dir)? {
            let path = item?.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let (Ok(header), Ok(meta)) = (read_header(&path), fs::metadata(&path)) else {
                continue;
            };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push(SessionInfo { path, header, modified });
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.modified));
        Ok(out)
    }

    /// A new session for `cwd` in `dir` that starts on `model` at `thinking` (Pi records both at the start of every
    /// session): the model and thinking level entries are written with the first message, like the rest.
    pub fn start(dir: &Path, cwd: &Path, model: &Model, thinking: ThinkingLevel) -> Result<Self> {
        let mut session = Self::create(dir, cwd)?;
        session.append_model_change(&model.provider, &model.id)?;
        session.append_thinking_level_change(thinking)?;
        Ok(session)
    }

    /// The session file in `dir` whose id is `id`.
    pub fn find(dir: &Path, id: &str) -> Result<Option<PathBuf>> {
        Ok(Self::list(dir)?
            .into_iter()
            .find(|info| info.header.id == id)
            .map(|info| info.path))
    }

    /// The text of the first user message of the session file at `path` (the label of a session list); `None`
    /// when it has none. Only the lines up to that message are read.
    pub fn first_user_text(path: &Path) -> Result<Option<String>> {
        index::read_session(path, first_user_text_of)
    }

    /// Opens the most recent session in `dir`, or starts a new one for `cwd` when there is none.
    pub fn continue_recent(dir: &Path, cwd: &Path) -> Result<Self> {
        match Self::most_recent(dir)? {
            Some(path) => Self::open(&path),
            None => Self::create(dir, cwd),
        }
    }

    /// The most recently modified session file in `dir`; `None` when there is none (or `dir` does not exist).
    pub fn most_recent(dir: &Path) -> Result<Option<PathBuf>> {
        if !dir.is_dir() {
            return Ok(None);
        }
        Ok(Self::list(dir)?.into_iter().next().map(|info| info.path))
    }

    /// The folder the session file at `path` records in its header (`cwd`; empty when the header names none), read
    /// without opening the session.
    pub fn recorded_cwd(path: &Path) -> Result<String> {
        Ok(read_header(path)?.cwd)
    }

    /// The tool the session at `path` was brought over from: its header names it ([`IMPORTED_FROM`]), or, in a file an older
    /// build imported, one of its answers does. `None` for a session of spidair's own. The lines are read one at a time, all
    /// of them and not only the active path: a `/tree` back to the first prompt does not make the session spidair's own.
    ///
    /// # Errors
    /// The file cannot be read.
    pub fn imported_from(path: &Path) -> Result<Option<String>> {
        index::read_session(path, |file| {
            let mut lines = BufReader::new(file).split(b'\n');
            let mark = lines.find_map(|line| line.map(|line| import_mark(&line)).transpose());
            Ok(mark.transpose()?)
        })
    }

    /// The tool this session was brought over from (see [`Session::imported_from`]). The file is read only when it is this session's:
    /// a new session has none before its first message, and after a detach another session's can be there. An import is a file
    /// from the start, so without one the header says all there is.
    pub(crate) fn import_mark(&self) -> Result<Option<String>> {
        if let Some(tool) = self.header.extra.get(IMPORTED_FROM) {
            return Ok(Some(tool.as_str().unwrap_or("another tool").to_owned()));
        }
        if !self.on_disk || self.detached {
            return Ok(None);
        }
        Self::imported_from(&self.path)
    }

    /// The session file (it may not exist yet, see [`Session::create`]).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The session id.
    pub fn id(&self) -> &str {
        &self.header.id
    }

    /// The working directory recorded in the header.
    pub fn cwd(&self) -> &str {
        &self.header.cwd
    }

    /// The header line.
    pub fn header(&self) -> &SessionHeader {
        &self.header
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// True when the session has no entries.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The id of the current leaf (the parent of the next entry).
    pub fn leaf_id(&self) -> Option<&str> {
        self.leaf.map(|i| self.records[i].id.as_str())
    }

    /// False when the leaf's chain breaks before the root: a parent id the file does not hold (an import that dropped
    /// the entry, a torn write). Such a branch is shown as it is (Pi does the same); the open logs it. No leaf: true.
    pub fn leaf_reaches_root(&self) -> bool {
        match self.path_indices().first() {
            None => true,
            Some(&top) => self.records[top].parent.is_none(),
        }
    }

    /// Entries of the file that are not on the leaf's path: the ones a broken chain leaves out of the conversation.
    pub fn entries_off_path(&self) -> usize {
        self.records.len().saturating_sub(self.path_indices().len())
    }

    /// Lines that are not JSON (garbage, a torn write), counted when the file was read. They are never rewritten, and
    /// they do not make the file read-only.
    pub fn garbage_lines(&self) -> usize {
        self.garbage
    }

    /// Lines that are JSON but not readable entries (an unknown kind, a known kind without its fields, an entry without
    /// an id), and earlier entries with a repeated id. They are never rewritten.
    pub fn unknown_lines(&self) -> usize {
        self.unknown
    }

    /// True when the file has unknown lines: every write fails (moving the leaf still works).
    pub fn is_read_only(&self) -> bool {
        self.unknown > 0
    }

    /// Fails while the file has unknown lines, so that appending never changes what is in it.
    fn ensure_writable(&self) -> Result<()> {
        if self.unknown == 0 {
            return Ok(());
        }
        Err(Error::Session(format!(
            "read-only: {} unknown line(s) in {}; they are kept as they are",
            self.unknown,
            self.path.display()
        )))
    }

    /// Moves the leaf to `id`: the next entry starts a branch there. Messages that are still unsaved belong to the branch
    /// left behind: they are written first, and the leaf stays when they cannot be.
    pub fn branch(&mut self, id: &str) -> Result<()> {
        self.save_unsaved()?;
        self.leaf = Some(*self.by_id.get(id).ok_or_else(|| not_found(id))?);
        Ok(())
    }

    /// Moves the leaf to `from` (`None`: before the first entry) and appends a summary of the branch left
    /// behind (Pi's `branchWithSummary`). Returns the summary entry id.
    pub fn branch_with_summary(&mut self, from: Option<&str>, summary: &str, details: Option<Value>) -> Result<String> {
        self.ensure_writable()?;
        let target = from
            .map(|id| self.by_id.get(id).copied().ok_or_else(|| not_found(id)))
            .transpose()?;
        let from_id = self.leaf_id().unwrap_or("root").to_owned();
        self.leaf = target;
        self.append(|id, parent_id, timestamp| {
            Entry::BranchSummary(BranchSummaryEntry {
                id,
                parent_id,
                timestamp,
                from_id: Some(from_id),
                summary: summary.to_owned(),
                details,
                usage: None,
                from_hook: None,
                extra: Extra::new(),
            })
        })
    }

    /// Id, parent (the leaf) and timestamp of the next entry.
    fn ids(&self) -> (String, Option<String>, String) {
        let id = new_entry_id_unique(|id| self.by_id.contains_key(id));
        (id, self.leaf_id().map(str::to_owned), now_iso())
    }

    /// Appends a message as a child of the leaf; returns its id.
    pub fn append_message(&mut self, message: Message) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::Message(MessageEntry {
                id,
                parent_id,
                timestamp,
                message,
                extra: Extra::new(),
            })
        })
    }

    /// Records a model switch.
    pub fn append_model_change(&mut self, provider: &str, model_id: &str) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::ModelChange(ModelChangeEntry {
                id,
                parent_id,
                timestamp,
                provider: provider.to_owned(),
                model_id: model_id.to_owned(),
                extra: Extra::new(),
            })
        })
    }

    /// Records a thinking level switch.
    pub fn append_thinking_level_change(&mut self, level: ThinkingLevel) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::ThinkingLevelChange(ThinkingLevelChangeEntry {
                id,
                parent_id,
                timestamp,
                thinking_level: Some(level.as_str().to_owned()),
                extra: Extra::new(),
            })
        })
    }

    /// Records the session's name (Pi's `appendSessionInfo`): line breaks become spaces, runs of them one space, and
    /// the ends are trimmed. Returns the entry id.
    pub fn append_session_info(&mut self, name: &str) -> Result<String> {
        let name = sanitise_name(name);
        self.append(|id, parent_id, timestamp| {
            Entry::SessionInfo(SessionInfoEntry {
                id,
                parent_id,
                timestamp,
                name: Some(name),
                extra: Extra::new(),
            })
        })
    }

    /// A new empty session in the same directory, for the same working directory (Pi's `newSession`). Like any new
    /// session, its file is written with its first message.
    pub fn next_session(&self) -> Result<Self> {
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        Self::create(dir, Path::new(&self.header.cwd))
    }

    /// Appends a compaction. Like Pi, it stores the current system prompt state so the compacted context still
    /// starts with it.
    pub fn append_compaction(&mut self, c: NewCompaction) -> Result<String> {
        let system = current_system_message(&self.build_context()?.messages);
        self.append(move |id, parent_id, timestamp| {
            let system_message = system.map(|mut s| {
                s.timestamp = iso_ms(&timestamp);
                Message::System(s)
            });
            Entry::Compaction(CompactionEntry {
                first_kept_entry_id: c.first_kept_entry_id.unwrap_or_else(|| id.clone()),
                id,
                parent_id,
                timestamp,
                summary: c.summary,
                tokens_before: c.tokens_before,
                details: c.details,
                usage: c.usage,
                from_hook: c.from_hook,
                system_message,
                extra: Extra::new(),
            })
        })
    }

    /// Appends `summary` as a compaction that keeps nothing before it, at its own time.
    pub(crate) fn append_kept_summary(
        &mut self,
        summary: &CompactionSummaryMessage,
        system_message: Option<Message>,
    ) -> Result<String> {
        self.append(|id, parent_id, _| {
            Entry::Compaction(CompactionEntry {
                first_kept_entry_id: id.clone(),
                id,
                parent_id,
                timestamp: iso_timestamp(summary.timestamp),
                summary: summary.summary.clone(),
                tokens_before: summary.tokens_before,
                details: None,
                usage: None,
                from_hook: None,
                system_message,
                extra: Extra::new(),
            })
        })
    }

    /// Appends the summary of a branch the conversation left, at its own time.
    pub(crate) fn append_branch_summary(&mut self, summary: &BranchSummaryMessage) -> Result<String> {
        self.append(|id, parent_id, _| {
            Entry::BranchSummary(BranchSummaryEntry {
                id,
                parent_id,
                timestamp: iso_timestamp(summary.timestamp),
                from_id: summary.from_id.clone(),
                summary: summary.summary.clone(),
                details: None,
                usage: None,
                from_hook: None,
                extra: Extra::new(),
            })
        })
    }

    /// Appends extension state that the model never sees (Pi's `appendCustomEntry`).
    pub fn append_custom(&mut self, custom_type: &str, data: Option<Value>) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::Custom(CustomEntry {
                custom_type: custom_type.to_owned(),
                data,
                id,
                parent_id,
                timestamp,
                extra: Extra::new(),
            })
        })
    }

    /// Appends an extension message that the model sees (Pi's `appendCustomMessageEntry`).
    pub fn append_custom_message(
        &mut self,
        custom_type: &str,
        content: UserContent,
        display: bool,
        details: Option<Value>,
    ) -> Result<String> {
        self.append_custom_message_at(custom_type, content, display, details, now_ms())
    }

    /// [`Session::append_custom_message`] with the entry's timestamp `at_ms` (Unix ms) instead of the time of the
    /// write. A live custom message keeps its own timestamp, so the context rebuilt from the session has the same
    /// messages as the agent (compaction compares them). The timestamp is written with the millisecond precision of
    /// [`iso_timestamp`], so it reads back as `at_ms`.
    pub fn append_custom_message_at(
        &mut self,
        custom_type: &str,
        content: UserContent,
        display: bool,
        details: Option<Value>,
        at_ms: u64,
    ) -> Result<String> {
        self.append(|id, parent_id, _| {
            Entry::CustomMessage(CustomMessageEntry {
                custom_type: custom_type.to_owned(),
                content: Some(content),
                display: Some(display),
                details,
                id,
                parent_id,
                timestamp: iso_timestamp(at_ms),
                extra: Extra::new(),
            })
        })
    }

    /// Appends the entry `make` builds from its id, its parent (the leaf) and its timestamp, and makes it the leaf.
    /// On a file the exclusive lock of the file is held from the catch-up to the append and its rescan, so handles on
    /// one session (two panes) take turns: each parents its entry on what the other appended before it.
    pub(crate) fn append(&mut self, make: impl FnOnce(String, Option<String>, String) -> Entry) -> Result<String> {
        self.ensure_writable()?;
        if self.detached {
            return Err(Error::Session(DETACHED_MESSAGE.into()));
        }
        if self.handed_over {
            return Err(Error::Session(HANDED_OVER_MESSAGE.into()));
        }
        self.save_unsaved()?;
        if !self.on_disk {
            let (id, parent_id, timestamp) = self.ids();
            return self.write_pending(&make(id, parent_id, timestamp));
        }
        self.append_to_file(make).map_err(|e| {
            let error = Error::Session(format!("append to {}: {e}", self.path.display()));
            if is_lost(&e) {
                self.detached = true;
                // Logged here, not by the caller: a caller that drops the error must not make the loss a silent one.
                log_line(&format!("session not saved: {error}"));
            }
            error
        })
    }

    /// Keeps `message`, whose append failed, to be written before the next append. Not for a session that takes no writes at
    /// all (lost, handed over, read-only): the message would wait for ever.
    pub(crate) fn hold_unsaved(&mut self, message: &Message) {
        if !self.is_detached() && !self.is_read_only() {
            self.unsaved.push(message.clone());
        }
    }

    /// How many finished messages the file could not take yet (see [`Session::save_unsaved`]).
    pub fn unsaved(&self) -> usize {
        self.unsaved.len()
    }

    /// Writes the messages the file could not take before, in order. Every append does this first; a host does it before it
    /// leaves the session (another session, a restart, the exit).
    ///
    /// # Errors
    /// The file still takes no write: the messages that are not written stay held.
    pub fn save_unsaved(&mut self) -> Result<()> {
        // Taken out first: the appends below come back here and must find nothing to write.
        let mut held = std::mem::take(&mut self.unsaved).into_iter();
        while let Some(message) = held.next() {
            if let Err(e) = append_message_entry(self, &message) {
                let kept = std::iter::once(message).chain(held).filter(|_| !self.is_detached());
                self.unsaved = kept.collect();
                return Err(e);
            }
        }
        Ok(())
    }

    /// The append to the file of an existing session, under the file's exclusive lock. The catch-up and the rescan read
    /// through the locked handle: on Windows a locked byte range cannot be read through another handle.
    fn append_to_file(&mut self, make: impl FnOnce(String, Option<String>, String) -> Entry) -> Result<String> {
        let mut file = open_session_file(&self.path)?;
        file.lock()?;
        let written = self
            .rescan_if_replaced(&mut file)
            .and_then(|()| self.catch_up(&mut file))
            .and_then(|()| {
                let (id, parent_id, timestamp) = self.ids();
                // The entry may keep an id of its own (a branch copies entries): its id is the one to find in the file.
                let entry = make(id, parent_id, timestamp);
                let id = entry.id().to_owned();
                let mut line = serde_json::to_vec(&entry)?;
                line.push(b'\n');
                self.write_to_file(&mut file, &id, &line, is_conversation(&entry))
            });
        let unlocked = file.unlock();
        let id = written?;
        unlocked?;
        Ok(id)
    }

    /// Whether the saving of this session has ended: a failed write (its file was deleted or locked by another program),
    /// or a hand-over gave the file to the new build (see [`Session::release_hold`]). Nothing more is written to it; the
    /// conversation it holds is still in memory.
    pub fn is_detached(&self) -> bool {
        self.detached || self.handed_over
    }

    /// Whether the conversation is in the file: nothing is held (see [`Session::unsaved`]), and the file takes what comes.
    /// False for a lost or a read-only session. A session handed over to a new build is saved.
    pub fn takes_messages(&self) -> bool {
        !self.detached && !self.is_read_only() && self.unsaved.is_empty()
    }

    /// Whether a failed write ended the saving of this session (see [`Session::is_detached`]; a hand-over is not a loss).
    pub fn is_lost(&self) -> bool {
        self.detached
    }

    /// True when another spidair process held the file when this one opened it. Both write to it; a host says so once
    /// (see [`OPEN_ELSEWHERE_MESSAGE`]). Handles of this process on the same file do not count.
    pub fn is_open_elsewhere(&self) -> bool {
        self.open_elsewhere
    }

    /// Hands the file over to the new build: this handle gives up the shared hold (another spidair's open of it is then not
    /// open elsewhere, and a claim on it is granted) and writes nothing more, so no append of this process can land after
    /// the new build's. A hand-over does this once the old engine has stopped its work and before the new build starts (it
    /// opens the file itself).
    pub fn release_hold(&mut self) {
        self.hold = None;
        self.handed_over = true;
    }

    /// Keeps `entry` pending (its file is created with the first user or assistant message) and makes it the leaf.
    fn write_pending(&mut self, entry: &Entry) -> Result<String> {
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        let id = entry.id().to_owned();
        let off = self.disk_len + self.pending.len() as u64;
        let record = indexed(&line, off)?;
        self.pending.extend_from_slice(&line);
        let flushed = if is_conversation(entry) { self.flush() } else { Ok(()) };
        if let Err(e) = flushed {
            self.pending.truncate(self.pending.len() - line.len());
            return Err(e);
        }
        self.by_id.insert(id.clone(), self.records.len());
        self.leaf = Some(self.records.len());
        self.records.push(record);
        Ok(id)
    }

    /// Appends `line` (one entry with its newline) through the locked `file`, then reads back what is there from before
    /// the write: a torn last line is sealed by a newline first, and the entry's own record comes from the file. A write or a
    /// `sync` that fails (a full disk) is taken back, so the entry can be written again without being in the file twice.
    fn write_to_file(&mut self, file: &mut File, id: &str, line: &[u8], sync: bool) -> Result<String> {
        let before = self.disk_len;
        let end = file.seek(SeekFrom::End(0))?;
        let seal: &[u8] = if self.needs_newline { b"\n" } else { b"" };
        let written = file
            .write_all(seal)
            .and_then(|()| write_line(file, line))
            .and_then(|()| if sync { sync_appended(file) } else { Ok(()) });
        if let Err(e) = written {
            // Best effort: what stays is a torn line, which the next append seals. A Windows append handle cannot cut its
            // file, so a handle of its own does it there.
            let _ = file
                .set_len(end)
                .or_else(|_| OpenOptions::new().write(true).open(&self.path)?.set_len(end));
            return Err(e.into());
        }
        let tail = index::scan_file(file, before)?;
        self.leaf = self.absorb(tail, Some(id))?;
        Ok(id.to_owned())
    }

    /// Indexes the file again from its start when it is not the file this handle indexed: another program replaced it (a
    /// rename over the name, a copy made again). The leaf stays on the entry it was on when that entry is in the file, and
    /// otherwise moves to the file's last entry.
    fn rescan_if_replaced(&mut self, file: &mut File) -> Result<()> {
        let now = file_id_of_open(file)?;
        if self.file_id.as_ref() == Some(&now) {
            return Ok(());
        }
        let scan = index::scan_file(file, 0)?;
        let leaf = self.leaf_id().map(str::to_owned);
        self.records.clear();
        self.by_id.clear();
        self.leaf = None;
        self.disk_len = 0;
        self.garbage = 0;
        self.unknown = 0;
        self.absorb(scan, None)?;
        self.leaf = leaf
            .and_then(|id| self.by_id.get(&id).copied())
            .or(self.records.len().checked_sub(1));
        self.file_id = Some(now);
        Ok(())
    }

    /// Reads what other handles appended to the file since this one last read it. The leaf moves to the new last entry
    /// only when it was at the end and that entry goes on from it: a branch of this handle stays where it is, and another
    /// pane's branch (it went back to an earlier message) does not take this one's next prompt.
    fn catch_up(&mut self, file: &mut File) -> Result<()> {
        if !self.on_disk || file.metadata()?.len() <= self.disk_len {
            return Ok(());
        }
        let at_end = self.leaf == self.records.len().checked_sub(1);
        let tail = index::scan_file(file, self.disk_len)?;
        self.absorb(tail, None)?;
        let last = self.records.len().checked_sub(1);
        if at_end && self.leaf.is_none_or(|leaf| self.path_to(last).contains(&leaf)) {
            self.leaf = last;
        }
        Ok(())
    }

    /// Adds the entries `tail` read from the file to the index, in file order. Returns the index of `own` (the entry
    /// this handle wrote), which must be among them.
    fn absorb(&mut self, tail: index::Scan, own: Option<&str>) -> Result<Option<usize>> {
        let mut found = None;
        for rec in tail.records {
            if own == Some(rec.id.as_str()) {
                found = Some(self.records.len());
            }
            self.by_id.insert(rec.id.clone(), self.records.len());
            self.records.push(rec);
        }
        self.garbage += usize::try_from(tail.garbage).unwrap_or(usize::MAX);
        self.unknown += usize::try_from(tail.unknown).unwrap_or(usize::MAX);
        self.disk_len = tail.covered;
        self.needs_newline = tail.partial;
        match own {
            Some(id) if found.is_none() => Err(Error::Session(format!("entry {id} is not in {}", self.path.display()))),
            _ => Ok(found),
        }
    }

    /// Creates the file with the pending lines.
    pub(crate) fn flush(&mut self) -> Result<()> {
        if self.handed_over {
            return Err(Error::Session(HANDED_OVER_MESSAGE.into()));
        }
        // A sessions folder that was removed meanwhile is made again: nothing else would ever write this session.
        if let Some(dir) = self.path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let hold = lock::hold(&self.path)?;
        write_new_file(&self.path, &self.pending).map_err(|e| {
            let error = Error::Session(format!(
                "the session file {} could not be created: {e}",
                self.path.display()
            ));
            // Another session made a file of this name: no retry will pass. The session is lost, not waiting, so the
            // host says so and `/clone` copies the conversation from memory.
            if e.kind() == std::io::ErrorKind::AlreadyExists && self.path.is_file() {
                self.detached = true;
                log_line(&format!("session not saved: {error}"));
            }
            error
        })?;
        self.file_id = file_id_of(&self.path);
        self.disk_len += self.pending.len() as u64;
        self.pending.clear();
        self.on_disk = true;
        self.hold = Some(hold);
        Ok(())
    }

    /// Writes the lines of a new session that are still pending, so the file holds everything appended so far (Pi
    /// creates the file at the first user or assistant message). A no-op once the file exists: every later append
    /// opens the file itself, so there is no buffer left to flush, except the messages the file did not take (see
    /// [`Session::save_unsaved`]). Called before a restart hands the session over.
    pub fn flush_pending(&mut self) -> Result<()> {
        self.save_unsaved()?;
        if self.on_disk || self.pending.is_empty() {
            return Ok(());
        }
        self.flush()
    }

    /// Record indices from the root to the leaf (Pi's `getBranch`).
    pub(crate) fn path_indices(&self) -> Vec<usize> {
        self.path_to(self.leaf)
    }

    /// The index's record at `i`.
    pub(crate) fn record(&self, i: usize) -> &Record {
        &self.records[i]
    }

    /// The record index of entry `id`.
    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.by_id.get(id).copied()
    }

    /// Writes the lines still pending as a new file, unless the file exists.
    pub(crate) fn save_new(&mut self) -> Result<()> {
        if self.on_disk {
            return Ok(());
        }
        self.flush()
    }

    /// Record indices from the root to `leaf` (Pi's `getBranch` of that entry).
    pub(crate) fn path_to(&self, leaf: Option<usize>) -> Vec<usize> {
        let mut out = Vec::new();
        let mut cur = leaf;
        while let Some(i) = cur {
            if out.len() > self.records.len() {
                break; // a parent cycle in a hand-edited file
            }
            out.push(i);
            cur = self.records[i].parent.as_ref().and_then(|p| self.by_id.get(p)).copied();
        }
        out.reverse();
        out
    }

    /// Reads and parses the entries at `indices`.
    pub(crate) fn load(&self, indices: &[usize]) -> Result<Vec<Entry>> {
        let mut file = None;
        indices
            .iter()
            .map(|&i| {
                let r = &self.records[i];
                let bytes = if r.off >= self.disk_len {
                    let start = usize::try_from(r.off - self.disk_len).unwrap_or(usize::MAX);
                    let end = start.saturating_add(usize::try_from(r.len).unwrap_or(usize::MAX));
                    self.pending.get(start..end).ok_or_else(|| not_found(&r.id))?.to_vec()
                } else {
                    let f = match &mut file {
                        Some(f) => f,
                        None => file.insert(File::open(&self.path)?),
                    };
                    index::read_shared(f, |file| index::read_at(file, r.off, r.len))?
                };
                ENTRIES_LOADED.with(|n| n.set(n.get() + 1));
                report_load(r.len);
                Ok(Entry::read(&bytes)?)
            })
            .collect()
    }

    /// The entry with `id`.
    pub fn entry(&self, id: &str) -> Result<Entry> {
        let i = *self.by_id.get(id).ok_or_else(|| not_found(id))?;
        Ok(self.load(&[i])?.remove(0))
    }

    /// Every entry of the file in order (Pi's `getEntries`): not only the active path.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let all: Vec<usize> = (0..self.records.len()).collect();
        self.load(&all)
    }

    /// Record indices of the entries of `kind`, in file order.
    pub(crate) fn indices_of(&self, kind: &Kind) -> Vec<usize> {
        (0..self.records.len())
            .filter(|&i| self.records[i].kind == *kind)
            .collect()
    }

    /// The entries from the root to the leaf.
    pub fn path_entries(&self) -> Result<Vec<Entry>> {
        self.load(&self.path_indices())
    }

    /// The entries of the active path that a resume reads by name, in path order: the tool results of `tools`, the custom
    /// entries of `customs`, and the compactions when `compactions`. The index picks them, so the other lines of the file
    /// are never parsed (a 64 MB branch of tool output costs the same as its few named lines).
    pub fn path_named(&self, tools: &[&str], customs: &[&str], compactions: bool) -> Result<Vec<Entry>> {
        let named: Vec<usize> = self
            .path_indices()
            .into_iter()
            .filter(|&i| match &self.records[i].kind {
                Kind::ToolResult { tool } => tools.contains(&tool.as_str()),
                Kind::Custom { custom_type } => customs.contains(&custom_type.as_str()),
                Kind::Compaction { .. } => compactions,
                _ => false,
            })
            .collect();
        self.load(&named)
    }

    /// The entries from the root to the leaf, read one at a time (see [`PathReader`]): what a resume shows and
    /// restores from a session reads them as it goes, so a file of 64 MB is never a `Vec` of every parsed entry.
    pub fn path_reader(&self) -> PathReader {
        self.path_reader_from(0)
    }

    /// [`Session::path_reader`] from path position `from` on.
    pub fn path_reader_from(&self, from: usize) -> PathReader {
        let path = self.path_indices();
        self.reader_of(&path[from.min(path.len())..])
    }

    /// A reader of the entries at `indices`.
    fn reader_of(&self, indices: &[usize]) -> PathReader {
        PathReader {
            path: self.path.clone(),
            file: None,
            pending: self.pending.clone(),
            disk_len: self.disk_len,
            spans: indices
                .iter()
                .map(|&i| (self.records[i].off, self.records[i].len))
                .collect(),
            next: 0,
        }
    }

    /// The path position a resume shows the conversation from: [`Session::context_start`], moved back so that at least
    /// `min` entries are shown, to an assistant message or a compaction. A call's results follow its assistant message,
    /// so none of them is shown without its call. The entries before it stay in the file (see [`Session::older_entries`]).
    pub fn shown_from(&self, min: usize) -> usize {
        let path = self.path_indices();
        let start = self.last_compaction(&path).map_or(0, |(c, kept)| kept.unwrap_or(c));
        let at = start.min(path.len().saturating_sub(min));
        (0..=at)
            .rev()
            .find(|&p| path.get(p).is_some_and(|&i| self.starts_a_piece(i)))
            .unwrap_or(0)
    }

    /// The entries of the active path before path position `upto`, to be read a piece at a time. Reads the index only.
    pub fn older_entries(&self, upto: usize) -> OlderEntries {
        let path = self.path_indices();
        let before = &path[..upto.min(path.len())];
        let starts = before.iter().map(|&i| self.starts_a_piece(i)).collect();
        OlderEntries::new(self.reader_of(before), starts)
    }

    /// Whether a piece of history may start at record `i` (see [`Session::shown_from`]).
    fn starts_a_piece(&self, i: usize) -> bool {
        matches!(self.records[i].kind, Kind::Assistant { .. } | Kind::Compaction { .. })
    }

    /// True when a context edit or a compaction follows the last usable assistant usage on the active path (the
    /// `context_edit` and `compaction` entries that invalidate it, Pi's `estimateProjectedContextTokens`). Then Pi
    /// estimates the whole context instead of counting from that usage. Reads the in-memory index only.
    pub fn context_edit_follows_usage(&self) -> bool {
        let mut last_usable = None;
        let mut last_invalidating = None;
        for (pos, &i) in self.path_indices().iter().enumerate() {
            match &self.records[i].kind {
                Kind::Assistant { usable: true, .. } => last_usable = Some(pos),
                Kind::ContextEdit | Kind::Compaction { .. } => last_invalidating = Some(pos),
                _ => {}
            }
        }
        last_invalidating.is_some_and(|c| last_usable.is_none_or(|u| c > u))
    }

    /// What the active path did after its last assistant message (see [`AfterReply`]). Reads the in-memory index only.
    pub fn after_last_reply(&self) -> AfterReply {
        let mut after = AfterReply::default();
        for &i in self.path_indices().iter().rev() {
            match &self.records[i].kind {
                Kind::Assistant { .. } => break,
                Kind::Compaction { .. } => after.compacted = true,
                Kind::Thinking { .. } => after.level_changed = true,
                _ => {}
            }
        }
        after
    }

    /// The path position of the last compaction, and of its first kept entry when that entry is on the path before it.
    fn last_compaction(&self, path: &[usize]) -> Option<(usize, Option<usize>)> {
        path.iter()
            .enumerate()
            .rev()
            .find_map(|(pos, &i)| match &self.records[i].kind {
                Kind::Compaction { first_kept } => {
                    let kept = path[..pos].iter().position(|&j| self.records[j].id == *first_kept);
                    Some((pos, kept))
                }
                _ => None,
            })
    }

    /// The path position where the context starts: the first kept entry of the last compaction, else the compaction
    /// itself, else the root. Index only: nothing is parsed.
    pub fn context_start(&self) -> usize {
        let path = self.path_indices();
        self.last_compaction(&path).map_or(0, |(c, kept)| kept.unwrap_or(c))
    }

    /// The entries of the active path from path position `from` on (see [`Session::context_start`]): what
    /// [`Session::context_of`] needs, so the entries before a compaction are not parsed.
    pub fn path_from(&self, from: usize) -> Result<Vec<Entry>> {
        let path = self.path_indices();
        self.load(&path[from.min(path.len())..])
    }

    /// The `#N` ref of each entry of the active path from path position `from` on, in path order: the entry's place
    /// among the file's counted message entries (see [`Record::counted`]), counted over the whole file, so abandoned
    /// branches keep their numbers. `None` for an entry that is not counted. Index only: nothing is parsed or read.
    pub fn path_refs_from(&self, from: usize) -> Vec<Option<u64>> {
        let mut refs = Vec::with_capacity(self.records.len());
        let mut next = 0;
        for record in &self.records {
            refs.push(record.counted.then(|| {
                next += 1;
                next - 1
            }));
        }
        let path = self.path_indices();
        path[from.min(path.len())..].iter().map(|&i| refs[i]).collect()
    }

    /// What the agent resumes with (Pi's `buildSessionContext`): the messages of the active path from the last
    /// compaction on (its summary, then the kept entries), plus the model and thinking level of the path.
    pub fn build_context(&self) -> Result<Context> {
        let from = self.context_start();
        let branch = self.path_from(from)?;
        self.context_of(&branch, from)
    }

    /// The context of `branch`: the active path's entries from path position `from` on, as [`Session::path_from`]
    /// reads them. A caller that needs the whole branch too (the transcript replay) reads it once from 0 and passes
    /// it here, so the file is parsed once for both.
    pub fn context_of(&self, branch: &[Entry], from: usize) -> Result<Context> {
        let path = self.path_indices();
        debug_assert_eq!(
            branch.len(),
            path.len() - from,
            "the branch is the active path from `from`"
        );
        let mut thinking_level = Some("off".to_owned());
        let mut model = None;
        for &i in &path {
            match &self.records[i].kind {
                Kind::Thinking { level } => thinking_level.clone_from(level),
                Kind::Model { provider, model: m } | Kind::Assistant { provider, model: m, .. } => {
                    model = Some(ModelRef {
                        provider: provider.clone(),
                        model_id: m.clone(),
                    });
                }
                _ => {}
            }
        }
        let entries = self.context_entries(branch, from);
        Ok(Context {
            messages: project(&entries),
            thinking_level,
            model,
        })
    }

    /// The messages of [`Session::context_of`], each with the id of the entry that gives it. Both come from one projection, so
    /// an entry a `context_edit` drops from the context (a refused prompt) gives neither a message nor an id.
    pub fn sourced_messages(&self, branch: &[Entry], from: usize) -> Vec<(String, Message)> {
        project_sourced(&self.context_entries(branch, from))
            .into_iter()
            .map(|(id, _, message)| (id.to_owned(), message))
            .collect()
    }

    /// The entries of the context of `branch` (the active path from path position `from`, see [`Session::context_of`]):
    /// the messages from the last compaction on, the kept entries before it, and the rest. A kept system turn is not
    /// context.
    fn context_entries<'a>(&self, branch: &'a [Entry], from: usize) -> Vec<&'a Entry> {
        let path = self.path_indices();
        // The positions on the path of the entries in the context: all of them, or from the last compaction on (the
        // compaction, then the kept entries before it, then the rest).
        let (positions, kept_before): (Vec<usize>, usize) = match self.last_compaction(&path) {
            None => ((0..path.len()).collect(), 0),
            Some((c, start)) => {
                let kept: Vec<usize> = start.map_or_else(Vec::new, |s| (s..c).collect());
                let positions = std::iter::once(c)
                    .chain(kept.iter().copied())
                    .chain(c + 1..path.len())
                    .collect();
                (positions, kept.len())
            }
        };
        let mut entries: Vec<&Entry> = positions
            .iter()
            .filter_map(|&p| p.checked_sub(from).and_then(|k| branch.get(k)))
            .collect();
        let mut i = 0;
        entries.retain(|e| {
            i += 1;
            let in_kept = (2..=kept_before + 1).contains(&i);
            !(in_kept && matches!(e, Entry::Message(m) if matches!(m.message, Message::System(_))))
        });
        entries
    }

    /// The entries that hold the messages at `indices` of the context, for the repairs and the compaction the agent records:
    /// the entry of each message when it is a message entry or a custom message (one message each). `None` for any other
    /// message, or an index past the context. The context is projected once for all of them.
    pub fn repair_targets(&self, indices: &[usize]) -> Result<Vec<Option<String>>> {
        let from = self.context_start();
        let branch = self.path_from(from)?;
        let entries = self.context_entries(&branch, from);
        let holders: HashMap<&str, &Entry> = entries.iter().map(|e| (e.id(), *e)).collect();
        let sourced = project_sourced(&entries);
        Ok(indices
            .iter()
            .map(|&index| {
                let (id, at, _) = sourced.get(index)?;
                let holder = holders.get(id)?;
                (*at == 0 && matches!(holder, Entry::Message(_) | Entry::CustomMessage(_))).then(|| (*id).to_owned())
            })
            .collect())
    }

    /// The entries that hold the messages of the context from index `from` on, for a drop (see [`Session::append_context_drop`]).
    /// Each such message must be the whole of its entry (a message or a custom message); an error otherwise, or when no
    /// message is at `from`, and then nothing is dropped.
    pub fn holders_from(&self, from: usize) -> Result<Vec<String>> {
        let context_from = self.context_start();
        let branch = self.path_from(context_from)?;
        let entries = self.context_entries(&branch, context_from);
        let holders: HashMap<&str, &Entry> = entries.iter().map(|e| (e.id(), *e)).collect();
        let sourced = project_sourced(&entries);
        if from >= sourced.len() {
            return Err(Error::Session(format!("no session entry holds message {from} to drop")));
        }
        sourced[from..]
            .iter()
            .map(|(id, at, _)| match holders.get(id) {
                Some(Entry::Message(_) | Entry::CustomMessage(_)) if *at == 0 => Ok((*id).to_owned()),
                _ => Err(Error::Session(format!(
                    "message {from} or after is not a whole entry: it cannot be dropped"
                ))),
            })
            .collect()
    }

    /// Drops the entry `target_id` from the context of every later build: a `context_edit` with no replacement (see
    /// [`ContextEditEntry`]). The entry stays in the file. Returns the edit's id.
    pub fn append_context_drop(&mut self, target_id: &str) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::ContextEdit(ContextEditEntry {
                id,
                parent_id,
                timestamp,
                target_id: target_id.to_owned(),
                replacement: None,
                extra: Extra::new(),
            })
        })
    }

    /// Records that block `block` of the message of `target_id` was refused and is `replacement` from now on (see
    /// [`RepairEntry`]). Returns the entry's id.
    pub fn append_repair(
        &mut self,
        target_id: &str,
        block: Option<usize>,
        replacement: ContentBlock,
        reason: &str,
    ) -> Result<String> {
        self.append(|id, parent_id, timestamp| {
            Entry::Repair(RepairEntry {
                id,
                parent_id,
                timestamp,
                target_id: target_id.to_owned(),
                block,
                replacement,
                reason: reason.to_owned(),
                extra: Extra::new(),
            })
        })
    }
}

/// Creates the file `path` holding `bytes`, for a session's first write and an import. The bytes go to a temp file first,
/// are synced, and are then hard-linked to `path`: a cut before the link leaves no file under the name, never an empty or
/// torn one. Where the file system refuses hard links (FAT, some network mounts), the file is created under its name and
/// synced instead, which a cut can leave torn: that is the fallback only. A file already at `path` is an error.
pub fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // Each writer has its own temp name: a shared one let a writer hard-link another's bytes under the name and return Ok.
    let temp = spidair_types::temp_beside(path);
    let _ = fs::remove_file(&temp);
    // Only a refused link takes the fallback: a temp file that cannot be written (Windows refuses a directory in its way
    // with access denied) is an error, never a file made under the name.
    if let Err(e) = create_new(&temp).and_then(|file| write_synced(file, bytes)) {
        let _ = fs::remove_file(&temp);
        return Err(e);
    }
    let linked = hard_link(&temp, path);
    let _ = fs::remove_file(&temp);
    let created = match linked {
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            create_in_place(path, bytes)
        }
        other => other,
    };
    created?;
    // The name is not known to be durable until its directory is synced: if that fails, the name is taken back.
    if let Err(e) = sync_parent_dir(path) {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Replaces the session file `path` with `bytes`. `claim` is the exclusive claim on `path` (see [`crate::claim`]): no
/// session has the file open while it is replaced. The new bytes go to a temp file, which is synced and then renamed over
/// `path`. The index of `path` is removed first, so no index describes the old bytes after the rename.
pub fn replace_session_file(_claim: &lock::Claim, path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = temp_path(path);
    let _ = fs::remove_file(&temp);
    let _ = fs::remove_file(index::index_path(path));
    let written = spidair_types::create_like(&temp, path).and_then(|file| write_synced(file, bytes));
    let replaced = written.and_then(|()| spidair_types::replace_file(&temp, path));
    if replaced.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(replaced?)
}

fn temp_path(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.tmp", path.display()))
}

/// The new file at `path`.
fn create_new(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Writes `bytes` to the new `file`, synced before it is closed.
fn write_synced(mut file: File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes)?;
    // Durable before it gets a name: after a power cut a name must never point at data that was not written.
    file.sync_all()
}

/// The fallback of [`write_new_file`]: the file is created under `path` and synced. A write that fails midway leaves no
/// partial file behind.
fn create_in_place(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if written.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    written
}

/// `fs::hard_link`, refused when the test seam says so (see `LINKS_REFUSED`).
fn hard_link(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(kind) = LINKS_REFUSED.with(std::cell::Cell::get) {
        return Err(kind.into());
    }
    fs::hard_link(from, to)
}

#[cfg(test)]
thread_local! {
    /// When set, [`hard_link`] fails with this kind: `Unsupported` is what a file system without hard links says.
    static LINKS_REFUSED: std::cell::Cell<Option<std::io::ErrorKind>> = const { std::cell::Cell::new(None) };
}

/// Opens the session file for an append: read and append, so the handle that holds the lock can also read the file's
/// tail (see `append_to_file`). The one open of the append path.
fn open_session_file(path: &Path) -> std::io::Result<File> {
    #[cfg(test)]
    OPENS.with(|n| n.set(n.get() + 1));
    OpenOptions::new().read(true).append(true).open(path)
}

/// `write_all`, cut short by a full disk when the test seam says so (see `DISK_FULL`).
fn write_line(file: &mut File, line: &[u8]) -> std::io::Result<()> {
    #[cfg(test)]
    if DISK_FULL.with(std::cell::Cell::get) {
        file.write_all(&line[..line.len() / 2])?;
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
    }
    file.write_all(line)
}

/// Whether a failed append ends the saving of the session: the file is gone from its name, or the system refuses it (on
/// Windows a deleted file that another program holds is refused with access denied). Any other I/O error (a full disk, a
/// quota, too many open files) can pass, and the session goes on trying.
fn is_lost(error: &Error) -> bool {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    !matches!(error, Error::Io(e) if !matches!(e.kind(), NotFound | PermissionDenied))
}

/// Whether an entry is a user or assistant message: the messages an append syncs before it returns (see `sync_appended`).
fn is_conversation(entry: &Entry) -> bool {
    matches!(entry, Entry::Message(m) if matches!(m.message, Message::User(_) | Message::Assistant(_)))
}

/// Syncs the data of an append. A user or assistant message is synced before its append returns, so a power cut keeps
/// it; the entries after it (tool results, notes) are written by then and ride on the next sync.
fn sync_appended(file: &File) -> std::io::Result<()> {
    #[cfg(test)]
    SYNCS.with(|n| n.set(n.get() + 1));
    file.sync_data()
}

/// Syncs the directory of the session file, so the name the first write linked into it survives a power cut (unix; a
/// Windows link is durable with the file's own sync).
#[cfg_attr(
    not(unix),
    expect(
        clippy::unnecessary_wraps,
        reason = "the unix build returns the directory sync's error; Windows has none"
    )
)]
fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        #[cfg(test)]
        DIR_SYNCS.with(|n| n.set(n.get() + 1));
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Opens of session files by the append path on this thread (see `open_session_file`).
    static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// When set, an append writes half its line and fails as a full disk does (the seam of the full-disk tests).
    static DISK_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Data syncs of appends on this thread (see `sync_appended`).
    static SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Directory syncs on this thread (see `sync_parent_dir`).
    static DIR_SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;
    use spidair_types::{AssistantMessage, ContentBlock, CustomMessage, ToolResultMessage, UserMessage};

    use super::*;

    #[test]
    fn the_recorded_folder_and_the_most_recent_file_come_from_the_header_and_the_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("elsewhere");
        fs::create_dir_all(&folder).unwrap();
        let mut session = Session::create(dir.path(), &folder).unwrap();
        session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        let path = session.path().to_path_buf();
        assert_eq!(Session::recorded_cwd(&path).unwrap(), folder.display().to_string());
        let mut older = Session::create(dir.path(), &folder).unwrap();
        older.append_message(Message::User(UserMessage::new("older"))).unwrap();
        let written = fs::metadata(&path).unwrap().modified().unwrap();
        let file = OpenOptions::new().write(true).open(older.path()).unwrap();
        file.set_modified(written - std::time::Duration::from_secs(3600))
            .unwrap();
        drop(file);
        assert_eq!(Session::most_recent(dir.path()).unwrap(), Some(path));
        assert_eq!(Session::most_recent(&dir.path().join("missing")).unwrap(), None);
    }

    #[test]
    fn a_custom_message_appended_with_its_timestamp_rebuilds_with_that_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let at = 1_731_000_000_123;
        session
            .append_custom_message_at("note", "live".into(), false, None, at)
            .unwrap();
        let context = session.build_context().unwrap();
        let [Message::Custom(CustomMessage { timestamp, .. })] = context.messages.as_slice() else {
            panic!("one custom message: {:?}", context.messages);
        };
        assert_eq!(
            *timestamp, at,
            "the rebuilt timestamp is the live one, to the millisecond"
        );
        let live = Message::Custom(CustomMessage {
            custom_type: "note".into(),
            content: "live".into(),
            display: false,
            details: None,
            timestamp: at,
            extra: Extra::new(),
        });
        assert_eq!(
            context.messages,
            vec![live],
            "the rebuilt context equals the live messages"
        );
    }

    #[test]
    fn create_at_writes_the_given_path_on_first_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/run/session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        assert_eq!(session.path(), path);
        assert!(!path.exists(), "nothing is written before the first message");
        session
            .append_message(Message::User(UserMessage::new("hello")))
            .unwrap();
        assert!(path.exists());
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.id(), session.id());
        assert_eq!(reopened.len(), 1);
    }

    #[test]
    fn the_context_of_a_branch_read_once_is_the_context_build_context_reads() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_model_change("p", "m").unwrap();
        let kept = session
            .append_message(Message::User(UserMessage::new("the kept prompt")))
            .unwrap();
        session
            .append_message(Message::Assistant(AssistantMessage::default()))
            .unwrap();
        session
            .append_compaction(NewCompaction {
                summary: "the summary".into(),
                first_kept_entry_id: Some(kept),
                ..NewCompaction::default()
            })
            .unwrap();
        session
            .append_message(Message::User(UserMessage::new("after the compaction")))
            .unwrap();
        let branch = session.path_entries().unwrap();
        let once = session.context_of(&branch, 0).unwrap();
        assert_eq!(once.messages, session.build_context().unwrap().messages);
        assert_eq!(
            once.messages.len(),
            4,
            "the summary, the kept prompt and answer, the newer prompt"
        );
    }

    #[test]
    fn the_context_from_the_partial_read_is_the_context_of_the_whole_path_across_compactions() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let mut kept = Vec::new();
        for round in 0..3 {
            for turn in 0..4 {
                let id = session
                    .append_message(Message::User(UserMessage::new(format!("round {round} prompt {turn}"))))
                    .unwrap();
                session
                    .append_message(Message::Assistant(AssistantMessage::default()))
                    .unwrap();
                kept.push(id);
            }
            // The compaction keeps the round's last prompt and its answer.
            session
                .append_compaction(NewCompaction {
                    summary: format!("summary {round}"),
                    first_kept_entry_id: kept.last().cloned(),
                    ..NewCompaction::default()
                })
                .unwrap();
            session
                .append_message(Message::User(UserMessage::new(format!("after compaction {round}"))))
                .unwrap();
            let whole = session.path_entries().unwrap();
            let from = session.context_start();
            let partial = session.path_from(from).unwrap();
            assert!(from > 0 && partial.len() < whole.len(), "the read is partial");
            let via_partial = session.context_of(&partial, from).unwrap();
            let via_whole = session.context_of(&whole, 0).unwrap();
            assert_eq!(via_partial, via_whole, "after {} compactions", round + 1);
            assert_eq!(via_partial.messages, session.build_context().unwrap().messages);
        }
    }

    #[test]
    fn first_user_text_is_the_first_user_message_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_model_change("p", "m").unwrap();
        session
            .append_message(Message::User(UserMessage::new("hello there")))
            .unwrap();
        session
            .append_message(Message::Assistant(AssistantMessage::default()))
            .unwrap();
        session
            .append_message(Message::User(UserMessage::new("later")))
            .unwrap();
        assert_eq!(
            Session::first_user_text(session.path()).unwrap().as_deref(),
            Some("hello there")
        );
    }

    #[test]
    fn first_user_text_is_none_without_a_user_message() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_model_change("p", "m").unwrap();
        session.append_custom("note", None).unwrap();
        // The file is written at the first user or assistant message: write one assistant message to get a file.
        session
            .append_message(Message::Assistant(AssistantMessage::default()))
            .unwrap();
        assert_eq!(Session::first_user_text(session.path()).unwrap(), None);
    }

    /// An index whose record lengths were damaged (size and mtime still match the file) must not make reading the
    /// entries panic or abort: the length is checked against the file before anything is allocated.
    #[test]
    fn an_index_with_a_damaged_length_is_an_error_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("x".repeat(1_200_000))))
            .unwrap();
        session
            .append_message(Message::User(UserMessage::new("small")))
            .unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        // The first open writes the index (the file is over the index threshold).
        drop(Session::open(&path).unwrap());
        let idx_path = index::index_path(&path);
        let mut idx: Value = serde_json::from_slice(&fs::read(&idx_path).unwrap()).unwrap();
        idx["records"][0]["len"] = serde_json::json!(u64::MAX / 2);
        fs::write(&idx_path, serde_json::to_vec(&idx).unwrap()).unwrap();
        let reopened = Session::open(&path).unwrap();
        assert!(
            reopened.entries().is_err(),
            "a length past the end of the file is an error"
        );
        assert!(reopened.path_entries().is_err(), "the path reads the same entry");
    }

    /// A session file cut in the middle of its last line (a crash while writing): the complete entries open, and the
    /// torn line is skipped, not read as an entry.
    #[test]
    fn a_file_truncated_mid_line_opens_with_its_complete_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        session
            .append_message(Message::User(UserMessage::new("three")))
            .unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - 12)
            .unwrap();
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.len(), 2, "the torn third entry is not an entry");
        let texts: Vec<String> = reopened
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["one", "two"]);
    }

    /// Two handles on one session file (two panes resuming it): the second writer's entries go after the first's on
    /// the path, not beside them. Before its write, a handle catches up with what the other handle appended.
    #[test]
    fn two_handles_on_one_session_keep_each_others_entries_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        first.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let path = first.path().to_path_buf();
        let mut second = Session::open(&path).unwrap();
        first.append_message(Message::User(UserMessage::new("a1"))).unwrap();
        second.append_message(Message::User(UserMessage::new("b1"))).unwrap();
        let reopened = Session::open(&path).unwrap();
        let texts: Vec<String> = reopened
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["one", "a1", "b1"],
            "the first pane's entry is on the path before the second's"
        );
    }

    /// Appends 40 user messages `who 0` .. `who 39` through a handle of its own.
    fn append_numbered(path: &Path, who: &str) {
        let mut handle = Session::open(path).unwrap();
        for n in 0..40 {
            handle
                .append_message(Message::User(UserMessage::new(format!("{who} {n}"))))
                .unwrap();
        }
    }

    /// Two threads, each with its own handle on one session file, append at once. The file lock taken for each append
    /// makes them take turns: every entry is in the file exactly once, and the path reads back as one line, each entry
    /// parented on the one before it.
    #[test]
    fn two_writers_at_once_keep_one_linear_path_of_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("start")))
            .unwrap();
        let path = session.path().to_path_buf();
        let writers: Vec<_> = ["left", "right"]
            .into_iter()
            .map(|who| {
                let path = path.clone();
                std::thread::spawn(move || append_numbered(&path, who))
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.len(), 81);
        let path_entries = reopened.path_entries().unwrap();
        assert_eq!(path_entries.len(), 81, "the path holds every entry");
        for pair in path_entries.windows(2) {
            assert_eq!(pair[1].parent_id(), Some(pair[0].id()), "the path is one line");
        }
        let mut texts: Vec<String> = path_entries
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        texts.sort();
        let mut expected: Vec<String> = ["left", "right"]
            .iter()
            .flat_map(|who| (0..40).map(move |n| format!("{who} {n}")))
            .chain(std::iter::once("start".to_owned()))
            .collect();
        expected.sort();
        assert_eq!(texts, expected, "each entry once");
    }

    /// Three handles on one session file, each appending its own kind of entry at once: a message, a custom entry and a
    /// compaction (what the compaction and the extensions write). Every entry of every writer is in the file once, every
    /// id is unique, and the path reads back as one line.
    #[test]
    fn three_writers_of_three_kinds_keep_every_entry_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("start")))
            .unwrap();
        let path = session.path().to_path_buf();
        let per_writer: usize = 60;
        let mut messages = session;
        let mut customs = Session::open(&path).unwrap();
        let mut compactions = Session::open(&path).unwrap();
        let writers = [
            std::thread::spawn(move || {
                for i in 0..per_writer {
                    messages
                        .append_message(Message::User(UserMessage::new(format!("msg {i}"))))
                        .unwrap();
                }
            }),
            std::thread::spawn(move || {
                for i in 0..per_writer {
                    customs.append_custom("probe", Some(json!({"n": i}))).unwrap();
                }
            }),
            std::thread::spawn(move || {
                for i in 0..per_writer {
                    compactions
                        .append_compaction(NewCompaction {
                            summary: format!("summary {i}"),
                            first_kept_entry_id: None,
                            tokens_before: i as u64,
                            details: None,
                            usage: None,
                            from_hook: None,
                        })
                        .unwrap();
                }
            }),
        ];
        for writer in writers {
            writer.join().unwrap();
        }
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.len(), 1 + 3 * per_writer);
        assert_eq!(reopened.unknown_lines(), 0, "no line is a duplicate id or unreadable");
        let path_entries = reopened.path_entries().unwrap();
        assert_eq!(path_entries.len(), reopened.len(), "the path holds every entry");
        for pair in path_entries.windows(2) {
            assert_eq!(pair[1].parent_id(), Some(pair[0].id()), "the path is one line");
        }
        let of = |kind: &str| path_entries.iter().filter(|e| e.kind() == kind).count();
        assert_eq!(of("message"), 1 + per_writer, "the messages, and the start");
        assert_eq!(of("custom"), per_writer, "the custom entries");
        assert_eq!(of("compaction"), per_writer, "the compactions");
    }

    /// A crash cut the write of the next entry at every byte of its line, and a second handle (a restart, a second pane)
    /// then appends. Each cut leaves the complete entries readable and the torn bytes as one garbage line; the new entry
    /// parents on the last complete one. A cut that keeps the whole entry but not its newline keeps the entry.
    #[test]
    fn a_torn_append_at_every_byte_hides_no_earlier_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let complete = fs::read(&path).unwrap();
        // The bytes of the next append, taken from a copy of the file: the line `three` makes.
        let scratch = tempfile::tempdir().unwrap();
        let copy = scratch.path().join("copy.jsonl");
        fs::write(&copy, &complete).unwrap();
        Session::open(&copy)
            .unwrap()
            .append_message(Message::User(UserMessage::new("three")))
            .unwrap();
        let line = fs::read(&copy).unwrap()[complete.len()..].to_vec();
        let texts = |session: &Session| -> Vec<String> {
            session
                .path_entries()
                .unwrap()
                .into_iter()
                .filter_map(|e| match e {
                    Entry::Message(MessageEntry {
                        message: Message::User(user),
                        ..
                    }) => Some(user.content.text()),
                    _ => None,
                })
                .collect()
        };
        for cut in 1..line.len() {
            let mut bytes = complete.clone();
            bytes.extend_from_slice(&line[..cut]);
            fs::write(&path, &bytes).unwrap();
            let whole = cut == line.len() - 1;
            let before = if whole {
                vec!["one", "two", "three"]
            } else {
                vec!["one", "two"]
            };
            let mut second = Session::open(&path).unwrap_or_else(|e| panic!("cut at {cut}: {e}"));
            assert_eq!(texts(&second), before, "cut at {cut}: the complete entries read back");
            second
                .append_message(Message::User(UserMessage::new("four")))
                .unwrap_or_else(|e| panic!("cut at {cut}: the append: {e}"));
            let reopened = Session::open(&path).unwrap();
            let mut expected: Vec<&str> = before.clone();
            expected.push("four");
            assert_eq!(
                texts(&reopened),
                expected,
                "cut at {cut}: the append lands after the last complete entry"
            );
            assert!(!reopened.is_read_only(), "cut at {cut}: the file stays writable");
            let after = fs::read(&path).unwrap();
            assert!(
                after.starts_with(&bytes),
                "cut at {cut}: no byte of the file is removed"
            );
        }
    }

    /// A crash cut the last line. The session still opens and takes appends: the next append seals the torn bytes with
    /// a newline, so they stay in the file as one skipped line and the new entry starts clean. Nothing is truncated.
    #[test]
    fn a_torn_last_line_is_sealed_by_the_next_append_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - 12)
            .unwrap();
        let torn = fs::read(&path).unwrap();
        let mut reopened = Session::open(&path).unwrap();
        assert!(
            !reopened.is_read_only(),
            "a torn last line does not make the session read-only"
        );
        reopened
            .append_message(Message::User(UserMessage::new("three")))
            .unwrap();
        let after = fs::read(&path).unwrap();
        assert!(
            after.starts_with(&torn),
            "the torn bytes are still in the file, not truncated"
        );
        assert_eq!(
            after[torn.len()],
            b'\n',
            "the torn line is sealed by a newline before the new entry"
        );
        let reopened = Session::open(&path).unwrap();
        let texts: Vec<String> = reopened
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["one", "three"],
            "the complete entry and the new one read back; \"two\" is the torn line"
        );
        let mut again = Session::open(&path).unwrap();
        assert!(
            !again.is_read_only(),
            "the sealed torn line is garbage: the file stays writable"
        );
        assert_eq!(again.garbage_lines(), 1, "the sealed line is counted as garbage");
        again.append_message(Message::User(UserMessage::new("four"))).unwrap();
        let texts: Vec<String> = Session::open(&path)
            .unwrap()
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["one", "three", "four"],
            "a reopen after the seal reads every entry and takes new ones"
        );
    }

    /// An 80 MB session: opening it reads the whole file once (or the index that follows it), and the active path is
    /// read one entry at a time, so the entries are never all in memory at once.
    #[test]
    fn an_80_mb_session_opens_and_reads_its_path_entry_by_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let chunk = "y".repeat(800_000);
        for _ in 0..100 {
            session
                .append_message(Message::User(UserMessage::new(chunk.clone())))
                .unwrap();
        }
        let path = session.path().to_path_buf();
        drop(session);
        assert!(fs::metadata(&path).unwrap().len() > 80_000_000);
        let started = std::time::Instant::now();
        let reopened = Session::open(&path).unwrap();
        let opened = started.elapsed();
        assert_eq!(reopened.len(), 100);
        let loaded = entries_loaded_on_this_thread();
        let started = std::time::Instant::now();
        assert_eq!(reopened.path_reader().count(), 100);
        assert_eq!(
            entries_loaded_on_this_thread(),
            loaded,
            "the path reader never loads the entries together"
        );
        eprintln!("80 MB session: open {opened:?}, path read {:?}", started.elapsed());
        assert!(opened.as_secs() < 30, "opening an 80 MB session took {opened:?}");
    }

    /// A line that is not JSON (garbage) is skipped and counted; the file stays writable.
    #[test]
    fn a_garbage_line_is_skipped_and_the_file_stays_writable() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"not json at all\n").unwrap();
        drop(file);
        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.garbage_lines(), 1);
        assert_eq!(reopened.unknown_lines(), 0);
        assert!(!reopened.is_read_only(), "garbage does not make the file read-only");
        reopened.append_message(Message::User(UserMessage::new("two"))).unwrap();
        assert_eq!(Session::open(&path).unwrap().len(), 2);
    }

    /// A kind this engine does not know, with an id and a parent, is a tree node: it keeps its place in the path, and
    /// the file stays writable (forward-compatible with Pi, which ignores unknown types).
    #[test]
    fn an_unknown_kind_is_a_tree_node_and_the_file_stays_writable() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let path = session.path().to_path_buf();
        let leaf = session.leaf_id().unwrap().to_owned();
        drop(session);
        let future = format!(r#"{{"type":"future_kind","id":"zz1","parentId":"{leaf}","payload":[1,2]}}"#);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(format!("{future}\n").as_bytes()).unwrap();
        drop(file);
        let mut reopened = Session::open(&path).unwrap();
        assert!(
            !reopened.is_read_only(),
            "an unknown kind does not make the file read-only"
        );
        assert_eq!(reopened.unknown_lines(), 0);
        assert_eq!(reopened.len(), 2, "the unknown kind is a tree node");
        assert_eq!(reopened.leaf_id(), Some("zz1"));
        reopened.append_message(Message::User(UserMessage::new("two"))).unwrap();
    }

    /// JSON that is not a readable entry (a message without its id, an array) is counted as unknown and makes the file
    /// read-only, as it always did: none of them becomes an entry, and a write fails.
    #[test]
    fn a_message_without_an_id_or_a_non_object_line_makes_the_file_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"type\":\"message\"}\n[1,2]\n").unwrap();
        drop(file);
        let mut reopened = Session::open(&path).unwrap();
        assert_eq!((reopened.garbage_lines(), reopened.unknown_lines()), (0, 2));
        assert!(reopened.is_read_only());
        assert_eq!(reopened.len(), 1, "no unreadable line is an entry");
        assert!(reopened.append_message(Message::User(UserMessage::new("two"))).is_err());
    }

    /// Garbage and unknown lines together: both are counted separately, and the file is read-only.
    #[test]
    fn garbage_plus_unknown_is_read_only_with_both_counts() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"not json\n[1,2]\n").unwrap();
        drop(file);
        let reopened = Session::open(&path).unwrap();
        assert_eq!((reopened.garbage_lines(), reopened.unknown_lines()), (1, 1));
        assert!(reopened.is_read_only());
    }

    /// An empty file is not a session: opening it is an error, and listing the directory skips it.
    #[test]
    fn an_empty_file_is_an_error_and_is_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-01-01T00-00-00_empty.jsonl");
        fs::write(&path, b"").unwrap();
        assert!(Session::open(&path).is_err());
        assert_eq!(Session::list(dir.path()).unwrap().len(), 0);
    }

    /// The reader gives the branch's entries in order, one line at a time, and the same ones `path_entries` gives;
    /// entries of an abandoned branch are not in it.
    #[test]
    fn the_path_reader_gives_the_branch_entries_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_model_change("p", "m").unwrap();
        let first = session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        // A branch from the first message: its entry is the last line, and the branch is the first message alone.
        session.branch(&first).unwrap();
        session
            .append_message(Message::User(UserMessage::new("three")))
            .unwrap();
        let reopened = Session::open(session.path()).unwrap();
        let on_path: Vec<String> = reopened.path_reader().map(|e| e.id().to_owned()).collect();
        let expected: Vec<String> = reopened
            .path_entries()
            .unwrap()
            .into_iter()
            .map(|e| e.id().to_owned())
            .collect();
        assert_eq!(on_path, expected, "the same branch, in the same order");
        assert!(!on_path.contains(&String::new()), "every entry has its id: {on_path:?}");
        assert_eq!(
            on_path.len(),
            3,
            "the model change, the first message and the branch's: {on_path:?}"
        );
        // The abandoned message is in the file, not on the branch.
        let texts: Vec<String> = reopened
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["one", "three"]);
    }

    /// A session created in this run keeps its lines in memory until the first message is written: the reader reads
    /// them too, as `path_entries` does.
    #[test]
    fn the_path_reader_reads_the_lines_not_on_disk_yet() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_model_change("p", "m").unwrap();
        session.append_thinking_level_change(ThinkingLevel::High).unwrap();
        assert!(!session.path().exists(), "nothing written before a message");
        assert_eq!(session.path_reader().count(), session.path_entries().unwrap().len());
        assert_eq!(session.path_reader().count(), 2);
    }

    #[test]
    fn an_unflushed_entry_is_indexed_as_its_line_without_the_newline() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_custom("note", None).unwrap();
        session.flush_pending().unwrap();
        let scanned = index::scan(session.path(), 0).unwrap();
        assert_eq!(session.records.last(), scanned.records.last());
    }

    #[test]
    fn catching_up_a_session_that_was_never_flushed_reads_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_custom("note", None).unwrap();
        let mut other = tempfile::tempfile().unwrap();
        other.write_all(b"not json\n").unwrap();
        session.catch_up(&mut other).unwrap();
        assert_eq!(
            session.garbage_lines(),
            0,
            "a line of another file is not read into an unflushed session"
        );
        assert!(!session.path().exists(), "nothing written by a catch-up");
    }

    #[test]
    fn absorb_errors_when_the_own_entry_is_missing_from_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let empty = || index::Scan {
            header: None,
            records: Vec::new(),
            covered: 0,
            partial: false,
            garbage: 0,
            unknown: 0,
        };
        assert_eq!(
            session.absorb(empty(), None).unwrap(),
            None,
            "no own entry, nothing to find"
        );
        assert!(
            session.absorb(empty(), Some("not-written")).is_err(),
            "a write whose own entry is not in the file is an error"
        );
    }

    #[test]
    fn flush_pending_writes_nothing_for_a_session_with_no_pending_lines() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        assert!(
            !session.path().exists(),
            "the header is pending until the first message"
        );
        session.flush_pending().unwrap();
        assert!(session.path().exists(), "the pending header is written");
        let written = fs::read_to_string(session.path()).unwrap();
        session.flush_pending().unwrap();
        assert_eq!(
            fs::read_to_string(session.path()).unwrap(),
            written,
            "a second flush is a no-op"
        );
    }

    #[test]
    fn append_custom_message_returns_the_id_of_the_entry_it_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let id = session.append_custom_message("note", "hi".into(), false, None).unwrap();
        assert_ne!(id, "", "the returned id is not empty");
        assert_eq!(session.leaf_id(), Some(id.as_str()), "the returned id is the new leaf");
    }

    #[test]
    fn an_open_session_keeps_its_file_from_a_claim_until_it_is_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("hello")))
            .unwrap();
        assert!(lock::claim(&path).unwrap().is_none(), "open: a claim is refused");
        drop(session);
        assert!(lock::claim(&path).unwrap().is_some(), "closed: a claim is granted");
    }

    #[test]
    fn a_session_held_by_another_spidair_process_is_open_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        drop(session);
        // Another process holds the file: its shared hold on the lock file, taken on a handle of its own.
        let other = OpenOptions::new()
            .create(true)
            .write(true)
            .open(format!("{}.lock", path.display()))
            .unwrap();
        other.try_lock_shared().unwrap();
        assert!(Session::open(&path).unwrap().is_open_elsewhere());
        drop(other);
        assert!(
            !Session::open(&path).unwrap().is_open_elsewhere(),
            "the other process is gone"
        );
    }

    /// The hand-over's cut-over (#33): after `release_hold` no append of this handle reaches the file, the file is
    /// claimable, and the session counts as no longer saved.
    #[test]
    fn a_handed_over_session_writes_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("before")))
            .unwrap();
        let before = fs::read_to_string(&path).unwrap();
        session.release_hold();
        assert!(session.is_detached(), "a handed-over session is no longer saved");
        assert!(
            session
                .append_message(Message::User(UserMessage::new("after")))
                .is_err()
        );
        assert!(session.append_custom("engine_restart", None).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            before,
            "the file is the same after the cut-over"
        );
        assert!(lock::claim(&path).unwrap().is_some(), "released: a claim is granted");
    }

    #[test]
    fn a_second_handle_of_this_process_is_not_open_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("own.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        let first = Session::open(&path).unwrap();
        let second = Session::open(&path).unwrap();
        assert!(
            !second.is_open_elsewhere(),
            "this process holds it, not another spidair"
        );
        drop((first, second));
    }

    #[test]
    fn a_session_file_another_spidair_has_open_is_not_migrated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.jsonl");
        let old = concat!(
            "{\"type\":\"session\",\"version\":1,\"id\":\"old\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/w\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":1}}\n"
        );
        fs::write(&path, old).unwrap();
        let open_elsewhere = lock::hold(&path).unwrap();
        let refused = Session::open(&path).unwrap_err();
        assert!(refused.to_string().contains("not changed"), "{refused}");
        assert_eq!(fs::read_to_string(&path).unwrap(), old, "the file is as it was");
        drop(open_elsewhere);
        Session::open(&path).expect("migrated once nothing has it open");
        assert!(fs::read_to_string(&path).unwrap().contains("\"version\":3"));
    }

    #[test]
    fn a_session_whose_file_is_deleted_is_detached_and_writes_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        fs::remove_file(&path).unwrap();
        let lost = session
            .append_message(Message::User(UserMessage::new("second")))
            .unwrap_err();
        assert!(lost.to_string().contains("append to"), "{lost}");
        assert!(session.is_detached());
        let again = session
            .append_message(Message::User(UserMessage::new("third")))
            .unwrap_err();
        assert_eq!(again.to_string(), format!("session: {DETACHED_MESSAGE}"));
        assert!(!path.exists(), "nothing is written to the deleted file");
    }

    /// The user texts of the active path of the session file at `path`, read from the file.
    fn user_texts(path: &Path) -> Vec<String> {
        Session::open(path)
            .unwrap()
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(MessageEntry {
                    message: Message::User(user),
                    ..
                }) => Some(user.content.text()),
                _ => None,
            })
            .collect()
    }

    /// A session over the index threshold whose last newline was cut off (a power cut). The first open indexes the whole
    /// last entry; the second open reads that index, and must still know that the next append starts a line.
    #[test]
    fn a_cut_last_newline_is_still_known_when_the_session_opens_from_its_index() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        for text in ["x".repeat(1_200_000), "last before the cut".into()] {
            session.append_message(Message::User(UserMessage::new(text))).unwrap();
        }
        let path = session.path().to_path_buf();
        drop(session);
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - 1)
            .unwrap();
        drop(Session::open(&path).unwrap());
        assert!(index::index_path(&path).exists(), "the first open wrote the index");

        let mut resumed = Session::open(&path).unwrap();
        resumed
            .append_message(Message::User(UserMessage::new("after the resume")))
            .unwrap();
        drop(resumed);
        let texts = user_texts(&path);
        assert_eq!(texts.len(), 3, "no entry is joined to another on one line");
        assert_eq!(texts[1..], ["last before the cut", "after the resume"]);
    }

    /// Saves `text` as a finished user message, as the savers do.
    fn save_user(session: &mut Session, text: &str) -> Result<()> {
        let message = Box::new(Message::User(UserMessage::new(text)));
        crate::save_event(session, &spidair_types::AgentEvent::MessageEnd { message })
    }

    /// The user texts of the active path of the session file at `path`, read from the file.
    fn saved_texts(path: &Path) -> Vec<String> {
        let mut users = Session::open(path).unwrap().user_messages().unwrap();
        users.reverse();
        users.into_iter().map(|user| user.text).collect()
    }

    #[test]
    fn messages_of_a_full_disk_are_held_and_written_once_in_order_when_it_has_room() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        save_user(&mut session, "one").unwrap();
        let before = fs::read(&path).unwrap();

        DISK_FULL.with(|full| full.set(true));
        save_user(&mut session, "two").unwrap_err();
        save_user(&mut session, "three").unwrap_err();
        assert!(!session.is_detached(), "a full disk can pass");
        assert_eq!(session.unsaved(), 2);
        assert_eq!(fs::read(&path).unwrap(), before, "no part of a line stays in the file");
        session.append_custom("note", None).unwrap_err();
        let first = session.path_entries().unwrap()[0].id().to_owned();
        session
            .branch(&first)
            .expect_err("the held messages belong to the branch being left");

        DISK_FULL.with(|full| full.set(false));
        // Any append writes them first, whoever makes it.
        session.append_custom("note", None).unwrap();
        assert_eq!(session.unsaved(), 0);
        save_user(&mut session, "four").unwrap();
        assert_eq!(saved_texts(&path), ["one", "two", "three", "four"]);
        let reopened = Session::open(&path).unwrap();
        assert_eq!((reopened.garbage_lines(), reopened.is_read_only()), (0, false));
    }

    /// The footer warns while the conversation is not in the file.
    #[test]
    fn a_session_takes_messages_unless_it_is_full_lost_or_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        save_user(&mut session, "one").unwrap();
        assert!(session.takes_messages());
        DISK_FULL.set(true);
        save_user(&mut session, "two").unwrap_err();
        assert!(!session.takes_messages(), "a message is held");
        DISK_FULL.set(false);
        save_user(&mut session, "three").unwrap();
        assert!(session.takes_messages(), "the disk has room again");

        let odd = dir.path().join("odd.jsonl");
        fs::write(&odd, [fs::read(&path).unwrap().as_slice(), b"[1]\n"].concat()).unwrap();
        assert!(!Session::open(&odd).unwrap().takes_messages(), "read-only");

        let mut handed_over = Session::open(&path).unwrap();
        handed_over.release_hold();
        assert!(handed_over.takes_messages(), "the new engine saves it");

        fs::remove_file(&path).unwrap();
        save_user(&mut session, "four").unwrap_err();
        assert!(!session.takes_messages(), "the file is gone");
    }

    /// A large session opens from its index, which covers the whole file: nothing is torn, so the append is its line only.
    #[test]
    fn an_append_to_a_session_opened_from_its_index_adds_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = large_session_file(dir.path(), 2 << 20);
        drop(Session::open(&path).unwrap());
        assert!(index::index_path(&path).exists(), "the first open wrote the index");
        let before = fs::read(&path).unwrap();
        let mut session = Session::open(&path).unwrap();
        save_user(&mut session, "next").unwrap();
        let after = fs::read(&path).unwrap();
        let added = after.strip_prefix(before.as_slice()).unwrap();
        assert_eq!(added.first(), Some(&b'{'), "no empty line before it");
        let lines: Vec<&[u8]> = added.split(|b| *b == b'\n').collect();
        assert!(matches!(lines.as_slice(), [_, []]), "one line and its end");
    }

    #[test]
    fn a_hand_over_writes_the_held_messages_or_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        save_user(&mut session, "one").unwrap();
        DISK_FULL.with(|full| full.set(true));
        save_user(&mut session, "two").unwrap_err();
        session
            .flush_pending()
            .expect_err("a restart must not leave a message behind");
        DISK_FULL.with(|full| full.set(false));
        session.flush_pending().unwrap();
        assert_eq!(saved_texts(&path), ["one", "two"]);
    }

    #[test]
    fn a_first_message_whose_file_could_not_be_made_is_held_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        fs::create_dir(&path).unwrap();
        save_user(&mut session, "one").unwrap_err();
        fs::remove_dir(&path).unwrap();
        save_user(&mut session, "two").unwrap();
        assert_eq!(saved_texts(&path), ["one", "two"]);
    }

    #[test]
    fn a_save_watch_says_each_state_of_the_file_once() {
        use crate::{SaveNotice, SaveWatch};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        let mut watch = SaveWatch::default();
        let mut save = |session: &mut Session, text: &str| {
            let message = Box::new(Message::User(UserMessage::new(text)));
            watch.save(session, &spidair_types::AgentEvent::MessageEnd { message })
        };
        assert_eq!(save(&mut session, "one"), None);
        DISK_FULL.with(|full| full.set(true));
        assert!(matches!(save(&mut session, "two"), Some(SaveNotice::Waiting(why)) if why.contains("append to")));
        assert_eq!(save(&mut session, "three"), None, "said already");
        DISK_FULL.with(|full| full.set(false));
        assert_eq!(save(&mut session, "four"), Some(SaveNotice::SavedAgain));
        assert_eq!(save(&mut session, "five"), None);

        // Another part of the process makes the write that fails, and drops its error.
        fs::remove_file(&path).unwrap();
        let _ = session.append_custom("a hook's entry", None);
        assert_eq!(save(&mut session, "six"), Some(SaveNotice::Lost));
        assert_eq!(save(&mut session, "seven"), None, "said already");
    }

    #[test]
    fn save_history_copies_the_messages_into_a_new_file_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copy.jsonl");
        let mut copy = Session::create_at(&path, dir.path()).unwrap();
        let messages = [
            Message::User(UserMessage::new("one")),
            Message::User(UserMessage::new("two")),
        ];
        crate::save_history(&mut copy, &messages).unwrap();
        let reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.len(), 2);
        assert_eq!(reopened.leaf_id(), Some(reopened.path_entries().unwrap()[1].id()));
    }

    /// `/clone` of a session that is no longer saved: the summary was left out without a word, and with it all that was
    /// compacted.
    #[test]
    fn save_history_keeps_the_summaries_and_every_message() {
        let summary = |text: &str| {
            Message::CompactionSummary(CompactionSummaryMessage {
                summary: text.into(),
                tokens_before: 1234,
                timestamp: 1_797_760_801_000,
                ..CompactionSummaryMessage::default()
            })
        };
        let user = |text: &str| Message::User(UserMessage::new(text));
        let system = Message::System(spidair_types::SystemMessage {
            timestamp: 1_797_760_801_000,
            ..spidair_types::SystemMessage::default()
        });
        let branch = Message::BranchSummary(BranchSummaryMessage {
            summary: "the other branch".into(),
            from_id: Some("a1".into()),
            timestamp: 1_797_760_802_000,
            extra: Extra::new(),
        });
        for messages in [
            vec![summary("all that came before"), user("one"), branch, user("two")],
            vec![system, summary("with its system message"), user("one")],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("copy.jsonl");
            let mut copy = Session::create_at(&path, dir.path()).unwrap();
            crate::save_history(&mut copy, &messages).unwrap();
            let reopened = Session::open(&path).unwrap();
            assert_eq!(reopened.build_context().unwrap().messages, messages);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_long_answer_with_a_fenced_block_and_a_table_is_appended_to_the_same_file() {
        use std::os::unix::fs::MetadataExt;

        use spidair_types::ContentBlock;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("show a block and a table")))
            .unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        let answer = format!(
            "```bash\n{}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
            "echo long line ".repeat(4000)
        );
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(answer)],
                ..AssistantMessage::default()
            }))
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().ino(),
            inode,
            "the live file is appended to, never replaced"
        );
        assert!(!session.is_detached());
        assert_eq!(Session::open(&path).unwrap().len(), 2);
    }

    #[test]
    fn an_append_opens_the_session_file_once_and_catches_up_through_that_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("once.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        // Another handle writes first: the append's catch-up reads that entry under the lock.
        let mut other = Session::open(&path).unwrap();
        other
            .append_message(Message::User(UserMessage::new("from another handle")))
            .unwrap();
        let before = OPENS.with(std::cell::Cell::get);
        session
            .append_message(Message::User(UserMessage::new("second")))
            .unwrap();
        assert_eq!(
            OPENS.with(std::cell::Cell::get) - before,
            1,
            "one locked handle, no second open"
        );
        assert_eq!(Session::open(&path).unwrap().len(), 3);
    }

    #[test]
    fn an_appended_user_or_assistant_message_is_synced_before_the_append_returns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synced.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        let before = SYNCS.with(std::cell::Cell::get);
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("answer")],
                ..AssistantMessage::default()
            }))
            .unwrap();
        assert_eq!(
            SYNCS.with(std::cell::Cell::get) - before,
            1,
            "an assistant message is synced"
        );
        session
            .append_message(Message::ToolResult(ToolResultMessage {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::text("ok")],
                ..ToolResultMessage::default()
            }))
            .unwrap();
        assert_eq!(
            SYNCS.with(std::cell::Cell::get) - before,
            1,
            "a tool result is not synced: the next message's sync covers it"
        );
        session.append_message(Message::User(UserMessage::new("next"))).unwrap();
        assert_eq!(SYNCS.with(std::cell::Cell::get) - before, 2, "a user message is synced");
        assert_eq!(Session::open(&path).unwrap().len(), 4);
    }

    #[cfg(unix)]
    #[test]
    fn the_first_write_syncs_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        let before = DIR_SYNCS.with(std::cell::Cell::get);
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        assert_eq!(
            DIR_SYNCS.with(std::cell::Cell::get) - before,
            1,
            "the name is synced once, with the first write"
        );
        session
            .append_message(Message::User(UserMessage::new("second")))
            .unwrap();
        assert_eq!(
            DIR_SYNCS.with(std::cell::Cell::get) - before,
            1,
            "a later append leaves the name alone"
        );
    }

    /// A thread takes the exclusive lock of the session file at `path` as an append does, reports once it holds it, and
    /// keeps it for 300 ms. Returns the thread to join and a flag that is set just before the lock is released.
    fn hold_exclusive_lock_for_a_moment(path: &Path) -> (std::thread::JoinHandle<()>, std::sync::Arc<AtomicBool>) {
        let path = path.to_path_buf();
        let released = std::sync::Arc::new(AtomicBool::new(false));
        let releasing = std::sync::Arc::clone(&released);
        let (locked, held) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let file = OpenOptions::new().read(true).append(true).open(&path).unwrap();
            file.lock().unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            releasing.store(true, Ordering::SeqCst);
            file.unlock().unwrap();
        });
        held.recv().unwrap();
        (handle, released)
    }

    /// A session of the current format is not rewritten by an open: the bytes stay, also while another handle has it open.
    #[test]
    fn a_session_of_the_current_format_is_opened_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        first.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let before = fs::read(first.path()).unwrap();
        let file = file_id_of(first.path());
        assert_eq!(Session::open(first.path()).unwrap().len(), 1);
        let path = first.path().to_path_buf();
        drop(first);
        drop(Session::open(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(file_id_of(&path), file, "the same file, not a new one in its place");
    }

    /// Replaces the session at `path` by `new` under `claim`, after more than a second.
    fn rewrite_slowly(claim: lock::Claim, path: PathBuf, new: String) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            replace_session_file(&claim, &path, new.as_bytes()).unwrap();
        })
    }

    /// Another spidair rewrites the file (a migration, an import brought up to date) for longer than a check whether it is open
    /// lasts: the open waits, reads the new file, and does not call the session open elsewhere.
    #[test]
    fn an_open_waits_for_a_rewrite_that_takes_long() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let line = |value: Value| format!("{value}\n");
        let entry = |id: &str, parent: Option<&str>, text: &str| {
            line(
                serde_json::json!({"type": "message", "id": id, "parentId": parent, "timestamp": "2026-12-20T10:00:00.000Z",
                "message": {"role": "user", "content": text, "timestamp": 1}}),
            )
        };
        let header = |version: u64| {
            line(
                serde_json::json!({"type": "session", "version": version, "id": "s", "timestamp": "2026-12-20T10:00:00.000Z",
                "cwd": dir.path()}),
            )
        };
        let new = format!(
            "{}{}{}",
            header(CURRENT_VERSION),
            entry("a", None, "one"),
            entry("b", Some("a"), "two")
        );
        // An old format is migrated by whoever comes first; a current one is only replaced.
        for old in [header(2), header(CURRENT_VERSION)] {
            fs::write(&path, format!("{old}{}", entry("a", None, "one"))).unwrap();
            let claim = lock::claim(&path).unwrap().expect("nobody has it open");
            let rewriting = rewrite_slowly(claim, path.clone(), new.clone());
            let session = Session::open(&path).expect("the open waits for the rewrite");
            rewriting.join().unwrap();
            assert_eq!(session.len(), 2, "the new file is what is open");
            assert!(!session.is_open_elsewhere());
        }
    }

    /// On Windows a read of a locked range fails, so an open made while a save holds the file must wait for the save.
    #[test]
    fn an_open_waits_for_a_save_that_holds_the_session_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let (saving, released) = hold_exclusive_lock_for_a_moment(&path);
        let reopened = Session::open(&path).expect("the open waits for the save, it does not fail");
        assert!(
            released.load(Ordering::SeqCst),
            "the open returned while the save held the file"
        );
        saving.join().unwrap();
        assert_eq!(reopened.len(), 1);
    }

    /// The entries of an open session are read from the file on demand: a read made while another handle holds the
    /// file for a save waits for it.
    #[test]
    fn the_entries_of_an_open_session_are_read_while_another_handle_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        let reader = Session::open(&path).unwrap();
        let (saving, released) = hold_exclusive_lock_for_a_moment(&path);
        let entries = reader.entries().expect("the entries are read once the save is done");
        assert!(
            released.load(Ordering::SeqCst),
            "the entries were read while the save held the file"
        );
        saving.join().unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_long_answer_is_appended_and_read_back_under_the_append_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("windows.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("show a block and a table")))
            .unwrap();
        let mut other = Session::open(&path).unwrap();
        other
            .append_message(Message::User(UserMessage::new("from another handle")))
            .unwrap();
        let answer = format!(
            "```bash\n{}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
            "echo long line ".repeat(4000)
        );
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(answer)],
                ..AssistantMessage::default()
            }))
            .unwrap();
        assert!(!session.is_detached(), "the append under the lock succeeded");
        assert_eq!(Session::open(&path).unwrap().len(), 3);
    }

    #[test]
    fn a_failed_first_write_removes_only_its_own_pending_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session.append_custom("note", None).unwrap();
        let pending = session.pending.clone();
        // A directory where the file goes makes the first flush fail whoever runs the test (root writes read-only dirs).
        fs::create_dir(&path).unwrap();
        assert!(session.append_message(Message::User(UserMessage::new("lost"))).is_err());
        assert_eq!(
            session.pending, pending,
            "the failed line is dropped, the kept one stays"
        );
    }

    #[test]
    fn a_failed_first_write_says_the_session_file_could_not_be_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        // A directory under the name: the link fails as the name is taken, and the session is kept (not detached).
        fs::create_dir(&path).unwrap();
        let error = session
            .append_message(Message::User(UserMessage::new("lost")))
            .unwrap_err();
        assert!(error.to_string().contains("could not be created"), "{error}");
        assert!(
            !session.is_detached(),
            "a failed first write is tried again, not detached"
        );
    }

    #[test]
    fn a_first_write_where_links_are_refused_still_creates_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        LINKS_REFUSED.set(Some(std::io::ErrorKind::Unsupported));
        let written = session.append_message(Message::User(UserMessage::new("first")));
        LINKS_REFUSED.set(None);
        written.unwrap();
        assert!(!session.is_detached());
        assert_eq!(
            Session::open(&path).unwrap().len(),
            1,
            "the file holds the first message"
        );
        assert!(!dir.path().join("session.jsonl.tmp").exists(), "no temp file is left");
    }

    /// The file is made under its name only where links cannot be made at all: after any other failure a write in place could
    /// leave a torn session under the name.
    #[test]
    fn a_first_write_whose_link_fails_on_a_full_disk_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        LINKS_REFUSED.set(Some(std::io::ErrorKind::StorageFull));
        let written = write_new_file(&path, b"{}\n");
        LINKS_REFUSED.set(None);
        assert_eq!(written.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "no file and no temp file");
    }

    /// `--session notes.jsonl` names a file in the current directory without a folder part. The current directory belongs to
    /// the whole process, so the write runs in a child process that starts there.
    #[test]
    fn a_session_named_without_a_folder_is_written_in_the_current_directory() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "session::tests::bare_name_child"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(saved_texts(&dir.path().join("notes.jsonl")), ["hello"]);
    }

    #[test]
    #[ignore = "run by a_session_named_without_a_folder_is_written_in_the_current_directory"]
    fn bare_name_child() {
        let mut session = Session::create_at(Path::new("notes.jsonl"), Path::new(".")).unwrap();
        session
            .append_message(Message::User(UserMessage::new("hello")))
            .unwrap();
    }

    // Unix only: a replace over the name is refused by Windows while this session holds the file's identity open.
    #[cfg(unix)]
    #[test]
    fn an_append_after_the_file_was_replaced_rescans_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        // Another program writes a session of its own and renames it over this one's name.
        let other_path = dir.path().join("other.jsonl");
        let mut other = Session::create_at(&other_path, dir.path()).unwrap();
        other
            .append_message(Message::User(UserMessage::new("replaced")))
            .unwrap();
        other
            .append_message(Message::User(UserMessage::new("replaced too")))
            .unwrap();
        drop(other);
        fs::rename(&other_path, &path).unwrap();

        session
            .append_message(Message::User(UserMessage::new("after")))
            .unwrap();
        assert_eq!(session.len(), 3, "the handle indexes the file that is there now");
        let texts: Vec<String> = session
            .build_context()
            .unwrap()
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(u) => Some(u.content.text()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["replaced", "replaced too", "after"]);
    }

    #[test]
    fn path_named_returns_only_the_named_tool_results_customs_and_compactions() {
        use spidair_types::ToolResultMessage;
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("go"))).unwrap();
        let result = |tool: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "c".into(),
                tool_name: tool.into(),
                content: Vec::new(),
                details: None,
                is_error: false,
                timestamp: 1,
                duration_ms: None,
                extra: Extra::new(),
            })
        };
        session.append_message(result("read")).unwrap();
        session.append_message(result("bash")).unwrap();
        session.append_custom("note", None).unwrap();
        session.append_custom("other", None).unwrap();
        session
            .append_compaction(NewCompaction {
                summary: "earlier".into(),
                ..Default::default()
            })
            .unwrap();
        let named = session.path_named(&["read"], &["note"], true).unwrap();
        let [read, note, compaction] = named.as_slice() else {
            panic!("the read result, the note and the compaction, in path order");
        };
        assert!(
            matches!(read, Entry::Message(m) if matches!(&m.message, Message::ToolResult(t) if t.tool_name == "read"))
        );
        assert!(matches!(note, Entry::Custom(_)));
        assert!(matches!(compaction, Entry::Compaction(_)));
        assert_eq!(session.path_named(&[], &[], false).unwrap().len(), 0);
    }

    #[test]
    fn a_parent_cycle_in_a_hand_edited_file_ends_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let a = session.append_message(Message::User(UserMessage::new("a"))).unwrap();
        let b = session.append_message(Message::User(UserMessage::new("b"))).unwrap();
        let (ia, ib) = (session.index_of(&a).unwrap(), session.index_of(&b).unwrap());
        session.records[ia].parent = Some(b);
        session.records[ib].parent = Some(a);
        // The walk stops one lap past the records: n + 1 steps from the leaf.
        assert_eq!(session.path_to(Some(ib)).len(), session.records.len() + 1);
    }

    #[test]
    fn the_context_starts_at_the_first_kept_entry_of_the_last_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        let second = session
            .append_message(Message::User(UserMessage::new("second")))
            .unwrap();
        session
            .append_compaction(NewCompaction {
                summary: "summary".into(),
                first_kept_entry_id: Some(second),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(session.context_start(), 1, "the kept entry, after the first entry");
        session
            .append_compaction(NewCompaction {
                summary: "again".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(session.context_start(), 3, "no kept entry: the compaction itself");
    }

    #[test]
    fn path_refs_from_numbers_the_file_s_message_entries_with_abandoned_branches() {
        // `#N` counts the message entries of the whole file: an abandoned branch takes its numbers, a model change none.
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let model = session.append_model_change("anth", "claude-test").unwrap();
        session.append_message(Message::User(UserMessage::new("a"))).unwrap();
        let second = session.append_message(Message::User(UserMessage::new("b"))).unwrap();
        session.branch(&model).unwrap();
        session
            .append_message(Message::User(UserMessage::new("abandoned")))
            .unwrap();
        session.branch(&second).unwrap();
        session.append_message(Message::User(UserMessage::new("c"))).unwrap();
        assert_eq!(session.path_refs_from(0), vec![None, Some(0), Some(1), Some(3)]);
        assert_eq!(session.path_refs_from(1), vec![Some(0), Some(1), Some(3)]);
        assert_eq!(session.path_refs_from(4), Vec::<Option<u64>>::new());
    }

    #[test]
    fn a_compacted_context_has_each_entry_once_and_drops_a_kept_system_message() {
        use spidair_types::SystemMessage;
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let first = session
            .append_message(Message::User(UserMessage::new("first")))
            .unwrap();
        session
            .append_message(Message::User(UserMessage::new("second")))
            .unwrap();
        session
            .append_message(Message::System(SystemMessage {
                content: "sys".into(),
                timestamp: 1,
                extra: Extra::new(),
            }))
            .unwrap();
        session
            .append_compaction(NewCompaction {
                summary: "summary".into(),
                first_kept_entry_id: Some(first),
                ..Default::default()
            })
            .unwrap();
        let context = session.build_context().unwrap();
        let systems = context
            .messages
            .iter()
            .filter(|m| matches!(m, Message::System(_)))
            .count();
        assert_eq!(
            systems, 1,
            "the compaction's own copy only: the kept system message is dropped"
        );
        assert_eq!(
            context.messages.len(),
            4,
            "that copy, the summary, then the two kept user messages"
        );
    }

    /// A session file of about `bytes` bytes: a header and custom entries of `pad` bytes each, chained by their parent.
    fn large_session_file(dir: &Path, bytes: usize) -> PathBuf {
        use std::fmt::Write as _;
        let path = dir.join("large.jsonl");
        let pad = "x".repeat(1000);
        let mut text = String::from(
            "{\"type\":\"session\",\"version\":3,\"id\":\"large\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"cwd\":\"/work\"}\n",
        );
        let mut parent = String::new();
        let mut i = 0;
        while text.len() < bytes {
            let id = format!("e{i}");
            let parent_field = if parent.is_empty() {
                String::new()
            } else {
                format!("\"parentId\":\"{parent}\",")
            };
            writeln!(
                text,
                "{{\"type\":\"custom\",\"id\":\"{id}\",{parent_field}\"timestamp\":\"2026-01-01T00:00:00Z\",\"customType\":\"fixture\",\"data\":{{\"pad\":\"{pad}\"}}}}"
            )
            .unwrap();
            parent = id;
            i += 1;
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn the_open_check_reads_only_the_tail_of_a_large_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = large_session_file(dir.path(), 20 << 20);
        let (header, read) = check_opens_with_tail(&path, OPEN_CHECK_TAIL_BYTES).unwrap();
        assert_eq!(header.id, "large");
        assert!(
            read <= OPEN_CHECK_TAIL_BYTES,
            "the check reads the tail only: {read} bytes of a {} byte file",
            fs::metadata(&path).unwrap().len()
        );
        assert!(read > 2_000, "the last entries (1.1 KB each) are read: {read} bytes");
        // The kernel's count of what this thread read: the file is 20 MiB, the header and the tail are under 1 MiB.
        #[cfg(target_os = "linux")]
        {
            let rchar = || {
                let io = fs::read_to_string("/proc/thread-self/io").unwrap();
                let line = io.lines().find_map(|l| l.strip_prefix("rchar: ")).unwrap();
                line.parse::<u64>().unwrap()
            };
            let before = rchar();
            assert_eq!(check_opens(&path).unwrap().id, "large");
            let taken = rchar() - before;
            assert!(taken < 1 << 20, "the check read {taken} bytes from the file");
        }
        assert_eq!(check_opens(&path).unwrap().id, "large");
    }

    #[test]
    fn the_open_check_passes_a_session_shorter_than_its_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = large_session_file(dir.path(), 3_000);
        assert_eq!(check_opens(&path).unwrap().id, "large");
    }

    #[test]
    fn the_open_check_refuses_a_file_without_a_session_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.jsonl");
        fs::write(&path, "not json\n{\"type\":\"custom\",\"id\":\"a\"}\n").unwrap();
        let error = check_opens(&path).unwrap_err();
        assert!(error.to_string().contains("not a session file"), "{error}");
    }

    #[test]
    fn the_load_observer_is_told_each_line_of_a_scan_and_is_removed_after() {
        let dir = tempfile::tempdir().unwrap();
        let path = large_session_file(dir.path(), 4 << 20);
        let size = fs::metadata(&path).unwrap().len();
        let seen = std::rc::Rc::new(std::cell::RefCell::new((0_u64, 0_u64)));
        let sink = std::rc::Rc::clone(&seen);
        let observer: LoadObserver = std::rc::Rc::new(move |bytes: u64| {
            let mut seen = sink.borrow_mut();
            seen.0 += 1;
            seen.1 += bytes;
        });
        let session = with_load_progress(observer, || Session::open(&path).unwrap());
        let (calls, bytes) = *seen.borrow();
        assert!(calls > 1000, "the observer is told each line: {calls} calls");
        assert_eq!(bytes, size, "every byte of the file is reported once");
        assert_eq!(session.len(), session.entries().unwrap().len());
        let before = calls;
        report_load(1);
        assert_eq!(seen.borrow().0, before, "no observer is set after the call");
    }

    /// `write_new_file` for `first_writes_race`: the real code has no pause, so the seam is not waited on.
    fn write_new_file_without_seam(path: &Path, bytes: &[u8], _seam: &std::sync::Barrier) -> std::io::Result<()> {
        write_new_file(path, bytes)
    }

    #[cfg(unix)]
    /// Writes `bytes` to a new `path` with the unlocked shape: one temp name for every writer, removed and rewritten by each.
    /// It waits at `seam` after its write, so the writers all write before any of them links. It waits a second time before
    /// its link: the last writer to arrive at the first wait would otherwise be released first and link its own bytes.
    fn unlocked_write_new_file(path: &Path, bytes: &[u8], seam: &std::sync::Barrier) -> std::io::Result<()> {
        let temp = temp_path(path);
        let _ = fs::remove_file(&temp);
        let written = fs::write(&temp, bytes);
        seam.wait();
        seam.wait();
        written?;
        let linked = fs::hard_link(&temp, path);
        let _ = fs::remove_file(&temp);
        linked
    }

    /// One of the racing writers of `first_writes_race`: its own bytes, written after the barrier.
    fn write_as_writer(
        write: fn(&Path, &[u8], &std::sync::Barrier) -> std::io::Result<()>,
        path: &Path,
        i: usize,
        barrier: &std::sync::Barrier,
        seam: &std::sync::Barrier,
    ) -> (usize, std::io::Result<()>) {
        let bytes = format!("writer {i}\n").into_bytes();
        barrier.wait();
        (i, write(path, &bytes, seam))
    }

    /// The four writers of one `first_writes_race` round, started together on `path`.
    fn spawn_first_writers(
        write: fn(&Path, &[u8], &std::sync::Barrier) -> std::io::Result<()>,
        path: &Path,
    ) -> Vec<std::thread::JoinHandle<(usize, std::io::Result<()>)>> {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let seam = std::sync::Arc::new(std::sync::Barrier::new(4));
        (0..4)
            .map(|i| {
                let (path, barrier, seam) = (path.to_path_buf(), barrier.clone(), seam.clone());
                std::thread::spawn(move || write_as_writer(write, &path, i, &barrier, &seam))
            })
            .collect()
    }

    /// Four threads create one new file at once, each with its own bytes, `rounds` times. Every round must have one Ok
    /// writer, and the file must hold exactly the bytes of that writer. The writers share a `seam` barrier, which a shape
    /// may wait on between its write and its link. Returns the first round that breaks that.
    fn first_writes_race(
        write: fn(&Path, &[u8], &std::sync::Barrier) -> std::io::Result<()>,
        rounds: usize,
    ) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..rounds {
            let path = dir.path().join(format!("round{round}.jsonl"));
            let results: Vec<_> = spawn_first_writers(write, &path)
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect();
            let winners: Vec<_> = results.iter().filter(|(_, r)| r.is_ok()).map(|(i, _)| *i).collect();
            let held = fs::read_to_string(&path).unwrap_or_default();
            if winners.len() != 1 || held != format!("writer {}\n", winners[0]) {
                return Some(format!("round {round}: winners {winners:?}, file holds {held:?}"));
            }
        }
        None
    }

    /// Four threads that create one new session file at once: one of them creates it, the others are refused, and the
    /// file holds the bytes of the one that was created.
    #[test]
    fn four_first_writes_of_one_session_path_keep_the_winners_bytes() {
        assert_eq!(first_writes_race(write_new_file_without_seam, 200), None);
    }

    /// The unlocked shape (one temp name for every writer) is found by the same race: a writer returns Ok with another
    /// writer's bytes under its name.
    // The naive shape fails by ENOENT on the second rename, a Unix behaviour; Windows renames differently, so the proof runs on Unix only (the real-code race test runs everywhere).
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "the race found the unlocked shape")]
    fn the_unlocked_temp_name_of_first_writes_is_found_by_the_race() {
        let found = first_writes_race(unlocked_write_new_file, 200);
        assert!(
            found.is_none(),
            "the race found the unlocked shape: {}",
            found.unwrap_or_default()
        );
    }
}
