//! The store: turns, their manifests and blobs, the diff, restore and prune.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use similar::TextDiff;
use spidair_types::ids::now_iso;

use crate::blob;
use crate::error::{Error, Result};

/// Turns kept; older turns are pruned together with the blobs only they reference.
pub const KEEP_TURNS: usize = 50;

/// The prompt recorded for a turn that a tool call opened without one (no run began it).
const IMPLICIT_PROMPT: &str = "(tool edit outside a prompt)";

/// The after-state of a path that could not be read when its turn ended: no hash equals it.
const NOT_A_FILE: &str = "not-a-file";

/// What one file looked like around one turn. `None` is "no such file".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The content before the turn's first touch.
    pub before: Option<String>,
    /// The content after the turn finished: the agent's last write, for the conflict check.
    pub after: Option<String>,
    /// The file's permission bits before the turn, for a restore of a file that was deleted meanwhile (Unix only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

/// One turn: a run that edited files. Files are keyed by their path (relative to the workspace when under it).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Turn {
    pub id: u64,
    pub prompt: String,
    pub started_at: String,
    pub finished: bool,
    pub files: BTreeMap<String, Entry>,
    /// The session entry of the prompt's user message, once the run saved it (see [`Checkpoints::tag_open_turn`]).
    /// Absent in manifests written before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

/// A turn as `/rewind` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnInfo {
    /// The turn id, for [`Checkpoints::restore`] and [`Checkpoints::diff`].
    pub id: u64,
    /// The prompt that started the turn (a preview is the caller's job).
    pub prompt: String,
    /// When the turn began (ISO 8601, UTC).
    pub started_at: String,
    /// The files the turn touched, as keys.
    pub files: Vec<String>,
    /// The session entry of the turn's prompt, when the run recorded it (see [`Checkpoints::tag_open_turn`]).
    pub entry: Option<String>,
}

/// What a restore did. Nothing is written when `conflicts` is not empty and the restore was not forced.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Files put back to their state before the turn (or deleted, when the agent created them).
    pub restored: Vec<String>,
    /// Files changed since the agent's last write to them: someone else edited them.
    pub conflicts: Vec<String>,
    /// Files that could not be written; the turns are then kept.
    pub errors: Vec<String>,
}

/// The checkpoint store of one session.
#[derive(Debug)]
pub struct Checkpoints {
    dir: PathBuf,
    cwd: PathBuf,
    /// Oldest first, as last read: another spidair on the same session writes to the store too.
    turns: Vec<Turn>,
    /// The id of the turn this store has open. Memory holds its latest state; every other turn is as on disk.
    open: Option<u64>,
}

/// Held while the store is read and changed: two panes on one session number their turns one after the other, and neither
/// prunes a blob the other is about to name. Released when dropped.
struct StoreLock {
    /// Kept open: the lock lives as long as the handle.
    _file: File,
}

impl Checkpoints {
    /// Opens the store under `session_dir` for the workspace `cwd`. A turn left open by a crash is finished here,
    /// with the files' current content as its after-state.
    pub fn open(session_dir: &Path, cwd: &Path) -> Result<Self> {
        let dir = session_dir.join("checkpoints");
        let turns = load_turns(&dir.join("turns"))?;
        let mut store = Self {
            dir,
            cwd: lexical(cwd),
            turns,
            open: None,
        };
        if store.turns.last().is_some_and(|t| !t.finished) {
            // It may be another spidair's, at work: read again under the lock, so that what it wrote meanwhile is not put back.
            let _lock = store.lock()?;
            store.refresh()?;
            store.open = store.turns.last().filter(|t| !t.finished).map(|t| t.id);
            store.finish_open()?;
        }
        Ok(store)
    }

    /// Starts a turn for `prompt`, finishing the open one first. Returns its id.
    pub fn begin_turn(&mut self, prompt: &str) -> Result<u64> {
        self.finish_turn()?;
        let _lock = self.lock()?;
        self.refresh()?;
        let id = self.turns.last().map_or(1, |t| t.id + 1);
        self.turns.push(Turn {
            id,
            prompt: prompt.to_owned(),
            started_at: now_iso(),
            finished: false,
            files: BTreeMap::new(),
            entry: None,
        });
        self.open = Some(id);
        self.save_open()?;
        Ok(id)
    }

    /// Records the session entry of the open turn's prompt: its first user message. Later user messages of the same run
    /// (steers) keep the first. A no-op when no turn is open.
    pub fn tag_open_turn(&mut self, entry: &str) -> Result<()> {
        let Some(idx) = self.open_index() else {
            return Ok(());
        };
        if self.turns[idx].entry.is_none() {
            self.turns[idx].entry = Some(entry.to_owned());
            self.save_open()?;
        }
        Ok(())
    }

    /// Keeps the content of `path` before the open turn's first touch of it. Later touches in the same turn change
    /// nothing. Opens an implicit turn when none is open.
    pub fn snapshot(&mut self, path: &Path) -> Result<()> {
        if self.open_index().is_none() {
            self.begin_turn(IMPLICIT_PROMPT)?;
        }
        let Some(idx) = self.open_index() else {
            return Ok(());
        };
        let abs = real_file(&self.absolute(path));
        let key = self.key(&abs);
        if self.turns[idx].files.contains_key(&key) {
            return Ok(());
        }
        let _lock = self.lock()?;
        let before = self.store_current(&abs)?;
        let entry = Entry {
            before,
            after: None,
            mode: blob::mode(&abs),
        };
        self.turns[idx].files.insert(key, entry);
        self.save_open()
    }

    /// Ends the open turn: records each touched file's current content as its after-state, then prunes. A no-op
    /// when no turn is open.
    pub fn finish_turn(&mut self) -> Result<()> {
        if self.open_index().is_none() {
            return Ok(());
        }
        let _lock = self.lock()?;
        self.finish_open()
    }

    /// [`Self::finish_turn`], with the store locked.
    fn finish_open(&mut self) -> Result<()> {
        let Some(idx) = self.open_index() else {
            return Ok(());
        };
        let keys: Vec<String> = self.turns[idx].files.keys().cloned().collect();
        for key in keys {
            // A path that is a folder now (or cannot be read) ends its own entry, not every later rewind.
            let after = blob::hash_file(&self.abs(&key)).unwrap_or_else(|_| Some(NOT_A_FILE.to_owned()));
            if let Some(entry) = self.turns[idx].files.get_mut(&key) {
                entry.after = after;
            }
        }
        self.turns[idx].finished = true;
        self.save_open()?;
        self.open = None;
        self.refresh()?;
        self.prune()
    }

    /// The turns, newest first, those of another spidair on the session too.
    pub fn list(&mut self) -> Vec<TurnInfo> {
        // A store that cannot be read now still lists what it knew; a restore says what is wrong.
        let _ = self.refresh();
        self.turns
            .iter()
            .rev()
            .map(|t| TurnInfo {
                id: t.id,
                prompt: t.prompt.clone(),
                started_at: t.started_at.clone(),
                files: t.files.keys().cloned().collect(),
                entry: t.entry.clone(),
            })
            .collect()
    }

    /// A unified diff of `file` from its content before turn `id` to its content now.
    pub fn diff(&self, id: u64, file: &str) -> Result<String> {
        let turn = self.turn(id)?;
        let entry = turn
            .files
            .get(file)
            .ok_or_else(|| Error::NotInTurn(file.to_owned(), id))?;
        let old = self.read_before(entry.before.as_deref())?;
        let new = match fs::read(self.abs(file)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let (Ok(old), Ok(new)) = (std::str::from_utf8(&old), std::str::from_utf8(&new)) else {
            return Ok(format!("Binary files differ: {file}\n"));
        };
        Ok(TextDiff::from_lines(old, new)
            .unified_diff()
            .header(&format!("before {file}"), &format!("now {file}"))
            .to_string())
    }

    /// The files that [`Checkpoints::restore`] of turn `id` puts back, those of the later turns too, each with the turn that
    /// touched it first (for [`Checkpoints::diff`]).
    pub fn plan(&self, id: u64) -> Result<Vec<(String, u64)>> {
        let touches = self.first_touches(self.position(id)?);
        Ok(touches
            .into_iter()
            .map(|(key, (turn, _))| (key.to_owned(), turn))
            .collect())
    }

    fn position(&self, id: u64) -> Result<usize> {
        self.turns.iter().position(|t| t.id == id).ok_or(Error::NoTurn(id))
    }

    /// Each file touched from the turn at `from` on: the first turn that touched it, and what that turn saw.
    fn first_touches(&self, from: usize) -> BTreeMap<&str, (u64, &Entry)> {
        let mut touches = BTreeMap::new();
        for turn in &self.turns[from..] {
            for (key, entry) in &turn.files {
                touches.entry(key.as_str()).or_insert((turn.id, entry));
            }
        }
        touches
    }

    /// Rewinds the files to their state before turn `id`, and drops turn `id` and every later turn. A file is
    /// restored to the content its earliest later touch saw. A file changed since the agent's last write is a
    /// conflict: unless `force`, nothing is written and the conflicts are reported.
    pub fn restore(&mut self, id: u64, force: bool) -> Result<RestoreReport> {
        if self.open_index().is_some() {
            return Err(Error::TurnOpen);
        }
        let _lock = self.lock()?;
        self.refresh()?;
        let from = self.position(id)?;
        let targets: BTreeMap<String, (Option<String>, Option<u32>)> = self
            .first_touches(from)
            .into_iter()
            .map(|(key, (_, entry))| (key.to_owned(), (entry.before.clone(), entry.mode)))
            .collect();
        let mut report = RestoreReport::default();
        for (key, (target, _)) in &targets {
            // A file already at its target was put there by a restore that was cut short: it is not a conflict.
            if self.changed_outside(key) && !self.at_target(key, target.as_deref()) {
                report.conflicts.push(key.clone());
            }
        }
        if !report.conflicts.is_empty() && !force {
            return Ok(report);
        }
        for (key, (target, mode)) in &targets {
            match self.write_target(key, target.as_deref(), *mode) {
                Ok(()) => report.restored.push(key.clone()),
                Err(e) => report.errors.push(format!("{key}: {e}")),
            }
        }
        if report.errors.is_empty() {
            for turn in self.turns.drain(from..) {
                remove_manifest(&self.dir.join("turns"), turn.id)?;
            }
            self.prune_blobs()?;
        }
        Ok(report)
    }

    /// Whether `key` holds `target` (a blob hash, or `None` for a missing file) already.
    fn at_target(&self, key: &str, target: Option<&str>) -> bool {
        blob::hash_file(&self.abs(key)).is_ok_and(|now| now.as_deref() == target)
    }

    /// Whether `key` changed since the last turn that touched it finished (someone else edited it).
    fn changed_outside(&self, key: &str) -> bool {
        let expected = self
            .turns
            .iter()
            .rev()
            .find_map(|t| t.files.get(key))
            .and_then(|e| e.after.clone());
        // What cannot be read now is someone else's doing: nothing is written over it unasked.
        blob::hash_file(&self.abs(key)).map_or(true, |now| now != expected)
    }

    /// Puts `file` back to `target` (a blob), or deletes it when `target` is `None`.
    fn write_target(&self, key: &str, target: Option<&str>, mode: Option<u32>) -> Result<()> {
        let path = self.abs(key);
        match target {
            Some(hash) => {
                let bytes = fs::read(self.blob_path(hash))?;
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                // A file that is still there keeps the mode it has now.
                let gone = !path.exists();
                blob::write_atomic(&path, &bytes)?;
                if gone && let Some(mode) = mode {
                    blob::set_mode(&path, mode)?;
                }
            }
            None => match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            },
        }
        Ok(())
    }

    /// Keeps the newest [`KEEP_TURNS`] turns and removes the blobs nothing references any more.
    fn prune(&mut self) -> Result<()> {
        if self.turns.len() <= KEEP_TURNS {
            return Ok(());
        }
        let dropped = self.turns.len() - KEEP_TURNS;
        for turn in self.turns.drain(..dropped) {
            remove_manifest(&self.dir.join("turns"), turn.id)?;
        }
        self.prune_blobs()
    }

    fn prune_blobs(&self) -> Result<()> {
        let referenced: BTreeSet<&str> = self
            .turns
            .iter()
            .flat_map(|t| t.files.values())
            .flat_map(|e| [e.before.as_deref(), e.after.as_deref()])
            .flatten()
            .collect();
        for item in read_dir_or_none(&self.dir.join("blobs"))? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && !referenced.contains(name.as_ref()) {
                fs::remove_file(item.path())?;
            }
        }
        Ok(())
    }

    /// Stores the current content of `abs` as a blob; `None` when there is no such file.
    fn store_current(&self, abs: &Path) -> Result<Option<String>> {
        match fs::read(abs) {
            Ok(bytes) => {
                let hash = blob::hash(&bytes);
                let path = self.blob_path(&hash);
                if !path.exists() {
                    fs::create_dir_all(self.dir.join("blobs"))?;
                    blob::write_atomic(&path, &bytes)?;
                }
                Ok(Some(hash))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn read_before(&self, hash: Option<&str>) -> Result<Vec<u8>> {
        match hash {
            Some(hash) => Ok(fs::read(self.blob_path(hash))?),
            None => Ok(Vec::new()),
        }
    }

    fn turn(&self, id: u64) -> Result<&Turn> {
        self.turns.iter().find(|t| t.id == id).ok_or(Error::NoTurn(id))
    }

    fn open_index(&self) -> Option<usize> {
        self.turns.iter().rposition(|t| Some(t.id) == self.open)
    }

    /// Waits until no other spidair is changing the store.
    fn lock(&self) -> Result<StoreLock> {
        fs::create_dir_all(&self.dir)?;
        let file = File::create(self.dir.join("lock"))?;
        // A file system without locks: the store works as for one spidair.
        let _ = file.lock();
        Ok(StoreLock { _file: file })
    }

    /// Reads the turns from disk again; the turn this store has open stays as memory holds it.
    fn refresh(&mut self) -> Result<()> {
        let mut turns = load_turns(&self.dir.join("turns"))?;
        if let Some(open) = self.open_index().map(|i| self.turns.swap_remove(i)) {
            turns.retain(|t| t.id != open.id);
            turns.push(open);
            turns.sort_by_key(|t| t.id);
        }
        self.turns = turns;
        Ok(())
    }

    /// Writes the manifest of the open turn.
    fn save_open(&self) -> Result<()> {
        let Some(turn) = self.open_index().map(|i| &self.turns[i]) else {
            return Ok(());
        };
        let json = serde_json::to_vec_pretty(turn)?;
        let turns = self.dir.join("turns");
        fs::create_dir_all(&turns)?;
        blob::write_atomic(&turns.join(format!("{}.json", turn.id)), &json)?;
        Ok(())
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(hash)
    }

    /// `path` as an absolute, lexically normalized path (relative paths are under the workspace).
    fn absolute(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            lexical(path)
        } else {
            lexical(&self.cwd.join(path))
        }
    }

    /// The key of an absolute path: relative to the workspace when under it, else absolute.
    fn key(&self, abs: &Path) -> String {
        // A followed link has the real folder's name, which the workspace's may not be (`/home` can be a link).
        let real_cwd = fs::canonicalize(&self.cwd).unwrap_or_default();
        let rel = abs
            .strip_prefix(&self.cwd)
            .or_else(|_| abs.strip_prefix(&real_cwd))
            .unwrap_or(abs);
        rel.to_string_lossy().into_owned()
    }

    /// The absolute path of a key.
    fn abs(&self, key: &str) -> PathBuf {
        let path = Path::new(key);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }
}

/// Reads the manifests in `dir`, oldest first; an unfinished one is finished by the caller.
/// The turns of the manifests in `dir`. A manifest that does not parse (a power cut left it empty or torn) is a turn lost:
/// the others are still listed and restorable, and the lost turn's file is replaced when a turn with its id is written.
fn load_turns(dir: &Path) -> Result<Vec<Turn>> {
    let mut turns = Vec::new();
    for item in read_dir_or_none(dir)? {
        let path = item?.path();
        if path.extension().is_some_and(|e| e == "json")
            && let Ok(turn) = serde_json::from_slice::<Turn>(&fs::read(&path)?)
        {
            turns.push(turn);
        }
    }
    turns.sort_by_key(|t| t.id);
    Ok(turns)
}

/// The entries of `dir`, none when it does not exist yet: the store makes its directories when it first writes.
fn read_dir_or_none(dir: &Path) -> Result<Vec<io::Result<fs::DirEntry>>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(entries.collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

fn remove_manifest(dir: &Path, id: u64) -> Result<()> {
    match fs::remove_file(dir.join(format!("{id}.json"))) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The file a write to `path` changes: a link is followed, also one whose file does not exist yet. A restore would else put a
/// plain file in the link's place and leave the file behind it changed.
fn real_file(path: &Path) -> PathBuf {
    let mut file = path.to_path_buf();
    // As many links in a row as Linux follows.
    for _ in 0..40 {
        let Ok(target) = fs::read_link(&file) else { break };
        let folder = file
            .parent()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        file = lexical(&folder.unwrap_or_default().join(target));
    }
    file
}

/// Removes `.` and resolves `..` lexically (no file system access, no symlink resolution).
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
