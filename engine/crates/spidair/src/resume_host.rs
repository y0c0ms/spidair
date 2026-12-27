//! The `/resume` panel's host side: read the sessions of the store (this folder's and every folder's), delete one,
//! and import a sesync session into spidair's own format.
//!
//! The panel holds no file access and no sesync path (see `spidair_tui::overlay::resume`): it asks with
//! [`AppCommand::ResumeData`](spidair_tui::app::AppCommand::ResumeData) and gets a [`ResumeData`] back as [`UiRequest::SetResume`]. The sesync rows come from
//! [`spidair_sesync::sessions`], behind its `Source` trait: this module is where that source is registered (it is
//! plugged in when sesync's state directory is present), so nothing in the TUI names a binary or a path. `/import`
//! opens the same panel on its sesync tab.
//!
//! A row's counts come from one pass over its file: the `"type":"message"` lines are counted, the `totalTokens` of the
//! answers are added and the last `model` is kept. That is the cheapest read that gives the panel what it shows; a file that
//! did not change since the last opening is not read again ([`RowCache`]). The files are read on the request's own thread,
//! never on the UI's.

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use spidair_session::{Session, default_session_dir};
use spidair_sesync::sessions::Source;
use spidair_tui::app::UiRequest;
use spidair_tui::commands::preview;
use spidair_tui::overlay::resume::{ResumeData, SessionRow, SesyncRow};

use tokio::sync::mpsc::UnboundedSender;

use crate::resume_rows::{Facts, RowCache};

/// Bytes read for a session's header (the first line, and the title's first message usually).
const HEAD_BYTES: u64 = 64 * 1024;

/// The line marker of a message entry, and the keys the counts read.
const MESSAGE: &[u8] = b"\"type\":\"message\"";
const SESSION_INFO: &[u8] = b"\"type\":\"session_info\"";
const TOKENS: &[u8] = b"\"totalTokens\":";
const MODEL: &[u8] = b"\"model\":\"";

/// What a read needs: where the store is, the folder of this run, whether the sesync tab is on, and the clock.
#[derive(Debug, Clone)]
pub(crate) struct Reads {
    /// The agent directory: `sessions/` under it.
    pub agent_dir: PathBuf,
    /// Where this run keeps its sessions (`Config::sessions_dir`): a folder of the operator's choice when `sessionDir` or
    /// `SPIDAIR_CODING_AGENT_SESSION_DIR` names one, which is not under the agent directory.
    pub own_dir: Option<PathBuf>,
    /// The folder of this run (the first tab).
    pub cwd: PathBuf,
    /// Whether sesync's state is read at all: always on in a session, off in tests so they never read the machine's.
    pub sesync: bool,
    /// Unix seconds "now", so all ages agree.
    pub now: u64,
}

/// Reads the sessions of `reads` on a thread of its own and sends them as [`UiRequest::SetResume`]. Nothing waits: the
/// panel shows "Reading the sessions..." until they arrive.
pub(crate) fn spawn(reads: Reads, ui: UnboundedSender<UiRequest>) {
    thread::Builder::new()
        .name("spidair-resume".into())
        .spawn(move || {
            let data = gather(&reads);
            ui.send(UiRequest::SetResume(Box::new(data))).ok();
        })
        .ok();
}

/// Everything the panel shows, read now on the calling thread.
pub(crate) fn gather(reads: &Reads) -> ResumeData {
    let folder = std::path::absolute(&reads.cwd).unwrap_or_else(|_| reads.cwd.clone());
    let mut found: Vec<(SystemTime, SessionRow)> = Vec::new();
    let mut cache = RowCache::open(&reads.agent_dir);
    for path in session_files(&reads.agent_dir, reads.own_dir.as_deref()) {
        let Ok(meta) = fs::metadata(&path) else { continue };
        if let Some(facts) = cache.facts(&path, &meta, || facts(&path)) {
            let changed = meta.modified().unwrap_or(UNIX_EPOCH);
            found.push((changed, row(facts, path, changed, reads.now)));
        }
    }
    cache.save();
    found.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
    ResumeData {
        folder: folder.display().to_string(),
        sessions: found.into_iter().map(|(_, row)| row).collect(),
        sesync: sesync_rows(reads),
        error: None,
    }
}

/// The sesync tab's rows: `None` when the tab is off or sesync is not on this machine (the panel then hides it).
fn sesync_rows(reads: &Reads) -> Option<Vec<SesyncRow>> {
    if !reads.sesync {
        return None;
    }
    let source = sesync_source(reads.now)?;
    // A state file sesync is writing right now may not parse: the tab is hidden rather than shown broken.
    let rows = source.rows().ok()?;
    Some(rows.into_iter().map(into_row).collect())
}

/// One sesync row, in the panel's shape.
fn into_row(row: spidair_sesync::sessions::Row) -> SesyncRow {
    SesyncRow {
        id: row.id,
        machine: row.machine,
        tool: row.tool,
        title: if row.title.is_empty() {
            "(no title)".to_owned()
        } else {
            preview(&row.title)
        },
        folder: row.folder,
        age_secs: row.age_secs,
        path: row.path,
    }
}

/// Every session file of the store: one directory per folder (`sessions/--<folder>--/`), and the run's own directory `own`
/// when it is not one of them.
fn session_files(agent_dir: &Path, own: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let store = agent_dir.join("sessions");
    let folders = fs::read_dir(&store)
        .into_iter()
        .flatten()
        .flatten()
        .map(|dir| dir.path());
    let own = own
        .filter(|dir| dir.parent() != Some(store.as_path()))
        .map(Path::to_path_buf);
    for dir in folders.chain(own) {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "jsonl") && path.is_file() {
                files.push(path);
            }
        }
    }
    files
}

/// One session's row: the facts of its file at `path`, which last changed at `changed`.
fn row(facts: Facts, path: PathBuf, changed: SystemTime, now: u64) -> SessionRow {
    let changed = changed.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    SessionRow {
        id: facts.id,
        path,
        cwd: facts.cwd,
        title: facts.title,
        age_secs: now.saturating_sub(changed),
        messages: facts.messages,
        tokens: facts.tokens,
        model: facts.model,
    }
}

/// What the file says: its header, its first user message or its name, its message and token counts and its last model.
fn facts(path: &Path) -> Option<Facts> {
    let (id, cwd) = header(path)?;
    let (messages, tokens, model, name) = counts(path).unwrap_or_default();
    let title = name.unwrap_or_else(|| {
        Session::first_user_text(path)
            .ok()
            .flatten()
            .map_or_else(|| "(no messages)".to_owned(), |text| preview(&text))
    });
    Some(Facts {
        id,
        cwd,
        title,
        messages,
        tokens,
        model,
    })
}

/// The session's id and folder, from the first `session` line of its file.
fn header(path: &Path) -> Option<(String, String)> {
    let mut head = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut head)
        .ok()?;
    // Parsed, not matched byte for byte: a header written by another JSON writer (Python's `json.dumps` puts a space
    // after each `:`, as the session ported from omp has) is the same header.
    for line in head.split(|b| *b == b'\n') {
        if find(line, b"session").is_none() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("session") {
            continue;
        }
        let id = value.get("id").and_then(Value::as_str).filter(|id| !id.is_empty())?;
        let cwd = value.get("cwd").and_then(Value::as_str).unwrap_or_default();
        return Some((id.to_owned(), cwd.to_owned()));
    }
    None
}

/// Message entries, summed tokens, the last model and the session's name (its last `session_info`, `None` when it is
/// empty or unset) of a session file: one pass, no whole-file read.
fn counts(path: &Path) -> Option<(u64, u64, String, Option<String>)> {
    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let (mut messages, mut tokens, mut model) = (0_u64, 0_u64, String::new());
    let mut name = None;
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if find(&line, MESSAGE).is_some() {
            messages += 1;
        }
        if find(&line, SESSION_INFO).is_some()
            && let Ok(value) = serde_json::from_slice::<Value>(&line)
            && value.get("type").and_then(Value::as_str) == Some("session_info")
        {
            name = value
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned);
        }
        if let Some(n) = number_after(&line, TOKENS) {
            tokens = tokens.saturating_add(n);
        }
        if let Some(found) = string_after(&line, MODEL) {
            model = found;
        }
    }
    Some((messages, tokens, model, name))
}

/// The first `needle` in `hay` (a first-byte scan, then the whole needle; a line is a few hundred bytes).
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let (first, len) = (*needle.first()?, needle.len());
    if len > hay.len() {
        return None;
    }
    (0..=hay.len() - len).find(|&i| hay[i] == first && &hay[i..i + len] == needle)
}

/// The number right after `key` in `line`.
fn number_after(line: &[u8], key: &[u8]) -> Option<u64> {
    let rest = &line[find(line, key)? + key.len()..];
    let digits: Vec<u8> = rest.iter().copied().take_while(u8::is_ascii_digit).collect();
    std::str::from_utf8(&digits).ok()?.parse().ok()
}

/// The string right after `key` in `line` (its closing `"`, with the escapes of an id or a model name left as they
/// are: neither holds one).
fn string_after(line: &[u8], key: &[u8]) -> Option<String> {
    let rest = &line[find(line, key)? + key.len()..];
    let end = rest.iter().position(|b| *b == b'"')?;
    String::from_utf8(rest[..end].to_vec()).ok()
}

/// Deletes the session `id`, whose transcript is `path`: that file, its checkpoints, its index and its recall index. Every part is
/// attempted; what could not be removed is named with why, so the panel says it instead of failing silently.
///
/// The path is the one the panel's row names, never a search by id: session ids are only unique within the store by
/// accident (a copied or imported file keeps its id), and deleting the first file ending `_<id>.jsonl` under any folder
/// took another folder's session. [`session_file`] refuses a path that is not this store's file for that id.
pub(crate) fn delete(agent_dir: &Path, own: Option<&Path>, id: &str, path: &Path) -> Result<(), String> {
    let path = session_file(agent_dir, own, id, path)?;
    let claim = claim_for_removal(&path)?;
    let mut problems: Vec<String> = Vec::new();
    remove(&path, "the transcript", &mut problems);
    remove(&sidecar(&path), "the index", &mut problems);
    let checkpoints = path.with_extension("").join("checkpoints");
    if checkpoints.exists()
        && let Err(e) = fs::remove_dir_all(&checkpoints)
    {
        problems.push(format!("the checkpoints ({}): {e}", checkpoints.display()));
    }
    // The words of the conversation, kept for `recall`.
    remove(&spidair_compact::index_path(&path), "the recall index", &mut problems);
    // The session's folder, when nothing else is in it (`remove_dir` refuses one that is not empty).
    let _ = fs::remove_dir(path.with_extension(""));
    drop(claim);
    forget_lock(&path);
    if problems.is_empty() {
        return Ok(());
    }
    Err(problems.join("; "))
}

/// Gives the session `id` (its transcript `path`) the name `name`: a `session_info` entry appended to its file, the entry
/// `/name` writes. The path is checked as the delete's is ([`session_file`]). The append takes the file's lock like the
/// live session's own writes, so a session open in another spidair process takes its turn, one whole line at a time.
pub(crate) fn rename(agent_dir: &Path, own: Option<&Path>, id: &str, path: &Path, name: &str) -> Result<(), String> {
    let path = session_file(agent_dir, own, id, path)?;
    let mut session = Session::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    session
        .append_session_info(name)
        .map(|_| ())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Renames the session on a thread of its own (the file is read to open it) and sends the answer as
/// [`UiRequest::ResumeRenamed`].
pub(crate) fn spawn_rename(reads: Reads, id: String, path: PathBuf, name: String, ui: UnboundedSender<UiRequest>) {
    thread::Builder::new()
        .name("spidair-resume-rename".into())
        .spawn(move || {
            let result = rename(&reads.agent_dir, reads.own_dir.as_deref(), &id, &path, &name);
            ui.send(UiRequest::ResumeRenamed { path, name, result }).ok();
        })
        .ok();
}

/// `/resume` sesync tab, Ctrl+D: deletes another tool's session file and the folder of the same name beside it (omp and
/// Claude Code keep a session's subagent runs there). Only a file the rows of `source` list as openable is touched, so
/// a path the panel was handed cannot point anywhere else. sesync drops the row on its next scan. A spidair session
/// (sesync lists those too) is refused while a spidair has it open, as [`delete`] refuses.
pub(crate) fn delete_sesync(source: &dyn Source, path: &Path) -> Result<(), String> {
    let rows = source.rows()?;
    let Some(row) = rows.iter().find(|row| row.path.as_deref() == Some(path)) else {
        return Err(format!("{} is not a session sesync lists here", path.display()));
    };
    let spidair_session = row.tool == "spidair";
    let claim = spidair_session.then(|| claim_for_removal(path)).transpose()?;
    let mut problems: Vec<String> = Vec::new();
    remove(path, "the session file", &mut problems);
    let runs = path.with_extension("");
    if runs.is_dir()
        && let Err(e) = fs::remove_dir_all(&runs)
    {
        problems.push(format!("its folder ({}): {e}", runs.display()));
    }
    drop(claim);
    if spidair_session {
        forget_lock(path);
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(problems.join("; "))
}

/// sesync's state on this machine, as [`sesync_rows`] reads it; `None` without sesync.
pub(crate) fn sesync_source(now: u64) -> Option<spidair_sesync::sessions::StateDir> {
    let get = |key: &str| std::env::var(key).ok();
    let home = spidair_types::home::home_from(&get, cfg!(windows));
    spidair_sesync::sessions::StateDir::detect(&get, home.as_deref(), now)
}

/// Removes one file; a file that is already gone is not a problem.
fn remove(path: &Path, what: &str, problems: &mut Vec<String>) {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        problems.push(format!("{what} ({}): {e}", path.display()));
    }
}

/// The exclusive claim that lets the session file `path` be deleted. Refused, with the reason in the panel's words, while
/// a running spidair has the session open (see `spidair_session::claim`).
fn claim_for_removal(path: &Path) -> Result<spidair_session::Claim, String> {
    match spidair_session::claim(path) {
        Ok(Some(claim)) => Ok(claim),
        Ok(None) => Err(format!(
            "this session is open in a running spidair; not deleted ({})",
            path.display()
        )),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Removes the lock file of a session whose transcript is gone; a transcript that is still there keeps its lock.
fn forget_lock(path: &Path) {
    if !path.exists() {
        spidair_session::remove_lock_file(path);
    }
}

/// A session's index sidecar: its path and `.idx` (`spidair_session`'s name for it).
fn sidecar(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".idx");
    PathBuf::from(name)
}

/// `path` as the transcript of the session `id`, when it is one of this store's files: it sits in a folder directly
/// under `sessions/`, or in the run's own directory `own`, and is named `*_<id>.jsonl`. Anything else is refused, so a wrong
/// or stale row cannot delete a file outside the store.
fn session_file(agent_dir: &Path, own: Option<&Path>, id: &str, path: &Path) -> Result<PathBuf, String> {
    let store = agent_dir.join("sessions");
    let named = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(&format!("_{id}.jsonl")));
    let dir = path.parent();
    let in_store = dir.is_some() && (dir.and_then(Path::parent) == Some(store.as_path()) || dir == own);
    if named && in_store {
        return Ok(path.to_path_buf());
    }
    Err(format!("{} is not a session file of this store", path.display()))
}

/// Copies the sesync session at `source` (written by `tool`) into spidair's store, in spidair's format, and answers the
/// file to open. A session already in the store (same id) is not written twice: its copy is brought up to the source's
/// conversion when no entry spidair wrote is in it (see [`refresh_copy`]); the notice says when it was not.
pub(crate) fn import(agent_dir: &Path, cwd: &Path, source: &Path, tool: &str) -> Result<ImportedSession, String> {
    // A session of this store is opened, not converted: the conversion would be written over it.
    let real = |path: &Path| fs::canonicalize(path).ok();
    if real(source).is_some_and(|file| real(&agent_dir.join("sessions")).is_some_and(|store| file.starts_with(store))) {
        return Ok(ImportedSession {
            path: source.to_path_buf(),
            notice: None,
        });
    }
    let text = fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let imported = spidair_sesync::convert::convert_session(tool, &text, source)?;
    let folder = if imported.cwd.is_empty() {
        cwd.to_path_buf()
    } else {
        PathBuf::from(&imported.cwd)
    };
    let dir = default_session_dir(agent_dir, &folder);
    if let Ok(Some(existing)) = Session::find(&dir, &imported.id) {
        let copy = refresh_copy(&existing, &imported.body, source)?;
        return Ok(ImportedSession {
            notice: copy.notice.or_else(|| left_out_notice(imported.left_out)),
            ..copy
        });
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{}_{}.jsonl", stamp(&imported.timestamp), imported.id));
    // A new file only: an existing one is never overwritten (it may be a session another spidair has open).
    spidair_session::write_new_file(&path, imported.body.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(ImportedSession {
        path,
        notice: left_out_notice(imported.left_out),
    })
}

/// What an import says about the messages it could not bring over; `None` when it brought all of them.
fn left_out_notice(left_out: usize) -> Option<String> {
    let messages = match left_out {
        0 => return None,
        1 => "1 message".to_owned(),
        n => format!("{n} messages"),
    };
    Some(format!(
        "{messages} of a kind spidair does not know stayed out of the copy; the original file has them."
    ))
}

/// The file an import answers, and what the operator should know about it when the import did not write it as the source
/// has it now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ImportedSession {
    /// The session's file in the store.
    pub path: PathBuf,
    /// Why the copy was left as it is (the source has changed since it was made), or how many messages are not in it; `None` when
    /// it is the source's whole conversation.
    pub notice: Option<String>,
}

/// Brings the copy `copy` of an imported session up to `fresh`, the source's conversion, when the copy holds no entry
/// spidair wrote: every entry of the copy is one the conversion has too (a copy made before a conversion fix is one the
/// conversion replaces). A copy with an entry of its own (a message, a rename) is kept, and so is one another spidair has
/// open; the notice names the reason. The copy is read again under the claim, so a session that had it open has written
/// its last entry first.
fn refresh_copy(copy: &Path, fresh: &str, source: &Path) -> Result<ImportedSession, String> {
    let kept = |why: &str| ImportedSession {
        path: copy.to_path_buf(),
        notice: Some(format!(
            "The copy of this session at {} was not brought up to date from {}: {why}. It opens as it is.",
            copy.display(),
            source.display()
        )),
    };
    let read = |path: &Path| fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()));
    if read(copy)? == fresh {
        return Ok(ImportedSession {
            path: copy.to_path_buf(),
            notice: None,
        });
    }
    let claim = match spidair_session::claim(copy) {
        Ok(Some(claim)) => claim,
        Ok(None) => return Ok(kept("it is open in a running spidair")),
        Err(e) => return Err(format!("{}: {e}", copy.display())),
    };
    let current = read(copy)?;
    if current == fresh {
        return Ok(ImportedSession {
            path: copy.to_path_buf(),
            notice: None,
        });
    }
    if !holds_only_entries_of(&current, fresh) {
        return Ok(kept("it has entries spidair wrote after the import"));
    }
    spidair_session::replace_session_file(&claim, copy, fresh.as_bytes())
        .map_err(|e| format!("{}: {e}", copy.display()))?;
    Ok(ImportedSession {
        path: copy.to_path_buf(),
        notice: None,
    })
}

/// Whether every entry line of `copy` has an id that `fresh` has too. A line that is not JSON is a torn write, which an
/// import leaves and spidair never does: it does not count as an entry of spidair's.
fn holds_only_entries_of(copy: &str, fresh: &str) -> bool {
    let fresh_ids: HashSet<String> = entry_ids(fresh).into_iter().flatten().collect();
    entry_ids(copy)
        .into_iter()
        .all(|id| id.is_some_and(|id| fresh_ids.contains(&id)))
}

/// The id of each entry line of a session file's `text` (`None` for an entry without one); the header and the lines that
/// are not JSON are left out.
fn entry_ids(text: &str) -> Vec<Option<String>> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value.get("type").and_then(Value::as_str) != Some("session"))
        .map(|value| value.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// Pi's file-name form of an ISO timestamp: `2026-11-20T10-00-00-000Z` for `2026-11-20T10:00:00.000Z`.
fn stamp(timestamp: &str) -> String {
    timestamp
        .chars()
        .map(|c| if c == ':' || c == '.' { '-' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use spidair_types::{Message, UserMessage};

    use super::*;

    /// A message of a role spidair does not know cannot come along: the import says so, the first time and on a second import.
    #[test]
    fn an_import_says_how_many_messages_it_left_out() {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("pi.jsonl");
        let at = "2026-11-20T10:00:00.000Z";
        let message = |id: &str, parent: Option<&str>, role: &str| {
            serde_json::json!({"type": "message", "id": id, "parentId": parent, "timestamp": at,
                "message": {"role": role, "content": "hi", "timestamp": 1}})
        };
        let lines = [
            serde_json::json!({"type": "session", "version": 3, "id": "odd", "timestamp": at, "cwd": dir.path()}),
            message("a", None, "user"),
            message("b", Some("a"), "hookMessage"),
            message("c", Some("b"), "user"),
        ];
        fs::write(&source, lines.map(|line| line.to_string()).join("\n")).expect("source");
        for _ in 0..2 {
            let imported = import(dir.path(), dir.path(), &source, "pi").expect("imported");
            let notice = imported.notice.expect("it says so");
            assert!(notice.starts_with("1 message of a kind"), "{notice}");
            let session = Session::open(&imported.path).expect("opens");
            assert_eq!(session.user_messages().expect("read").len(), 2);
        }
    }

    /// One session file of the store: a header for `cwd`, a user message, an answer with tokens and a model change.
    fn session_file(dir: &Path, id: &str, cwd: &str, title: &str, tokens: u64) -> PathBuf {
        fs::create_dir_all(dir).expect("sessions dir");
        let text = format!(
            concat!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"{cwd}\"}}\n",
                "{{\"type\":\"model_change\",\"id\":\"m0\",\"parentId\":null,\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
                "\"provider\":\"anthropic\",\"modelId\":\"claude-sonnet-4\"}}\n",
                "{{\"type\":\"message\",\"id\":\"m1\",\"parentId\":\"m0\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
                "\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{title}\"}}],\"timestamp\":1}}}}\n",
                "{{\"type\":\"message\",\"id\":\"m2\",\"parentId\":\"m1\",\"timestamp\":\"2026-11-20T10:00:05.000Z\",",
                "\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"ok\"}}],\"api\":\"a\",",
                "\"provider\":\"anthropic\",\"model\":\"claude-sonnet-4\",\"stopReason\":\"stop\",\"timestamp\":2,",
                "\"usage\":{{\"input\":10,\"output\":5,\"cacheRead\":0,\"cacheWrite\":0,\"totalTokens\":{tokens}}}}}}}\n",
            ),
            id = id,
            cwd = cwd,
            title = title,
            tokens = tokens
        );
        let path = dir.join(format!("2026-11-20T10-00-00-000Z_{id}.jsonl"));
        fs::write(&path, text).expect("session file");
        path
    }

    fn reads(agent_dir: &Path, cwd: &Path, now: u64) -> Reads {
        Reads {
            agent_dir: agent_dir.to_path_buf(),
            own_dir: None,
            cwd: cwd.to_path_buf(),
            sesync: false,
            now,
        }
    }

    #[test]
    fn a_header_written_with_spaces_after_the_colons_is_still_listed() {
        let agent = tempfile::tempdir().expect("agent dir");
        let here = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&here, "s-spaced", "/work/proj", "ported from omp", 10);
        let text = fs::read_to_string(&path).expect("read");
        let (_, rest) = text.split_once('\n').expect("header line");
        let spaced = "{\"note\": \"session\"}\nsession, cut short\n{\"type\": \"session\", \"version\": 3, \"id\": \"s-spaced\", \"cwd\": \"/work/proj\", \"title\": \"Main agent\"}";
        fs::write(&path, format!("{spaced}\n{rest}")).expect("write");
        let data = gather(&reads(agent.path(), Path::new("/work/proj"), 1_800_000_000));
        let row = data
            .sessions
            .iter()
            .find(|r| r.id == "s-spaced")
            .expect("the spaced session is listed");
        assert_eq!(row.cwd, "/work/proj");
        assert_eq!(row.messages, 2);
    }

    #[test]
    fn gather_reads_every_folder_newest_first_with_counts_and_the_model() {
        let agent = tempfile::tempdir().expect("agent dir");
        let here = agent.path().join("sessions").join("--work-proj--");
        let other = agent.path().join("sessions").join("--work-other--");
        session_file(&other, "s-old", "/work/other", "fix the parser", 1_500);
        // In the folder that sorts last by path, so only the mtime puts it first.
        let newest = session_file(&here, "s-new", "/work/proj", "write the docs", 400);
        // The newest file's mtime decides the order, whatever the name says.
        let later = SystemTime::now() + std::time::Duration::from_mins(1);
        fs::File::options()
            .write(true)
            .open(&newest)
            .and_then(|f| f.set_modified(later))
            .expect("touch");

        let data = gather(&reads(agent.path(), Path::new("/work/proj"), 1_900_000_000));
        assert_eq!(data.sessions.len(), 2, "{data:#?}");
        // Compared by components: on Windows the folder is made absolute (`D:\work\proj`).
        assert!(Path::new(&data.folder).ends_with("work/proj"), "{}", data.folder);
        assert_eq!(data.sesync, None, "sesync is off in these reads");
        let first = &data.sessions[0];
        assert_eq!(first.id, "s-new", "newest first");
        assert_eq!(first.cwd, "/work/proj");
        assert_eq!(first.title, "write the docs");
        assert_eq!(first.messages, 2);
        assert_eq!((first.tokens, first.model.as_str()), (400, "claude-sonnet-4"));
        assert!(first.age_secs > 0, "the age comes from the file's mtime");
        assert_eq!(data.sessions[1].title, "fix the parser");
    }

    #[test]
    fn a_session_folder_outside_the_agent_dir_is_listed_and_its_files_can_be_renamed_and_deleted() {
        let agent = tempfile::tempdir().expect("agent dir");
        let own = tempfile::tempdir().expect("own dir");
        session_file(
            &agent.path().join("sessions").join("--w--"),
            "s-store",
            "/w",
            "in the store",
            1,
        );
        let path = session_file(own.path(), "s-own", "/work/proj", "kept elsewhere", 1);
        let reads = Reads {
            own_dir: Some(own.path().to_path_buf()),
            ..reads(agent.path(), Path::new("/work/proj"), 0)
        };
        let ids = |data: ResumeData| data.sessions.into_iter().map(|row| row.id).collect::<HashSet<_>>();
        assert_eq!(
            ids(gather(&reads)),
            HashSet::from(["s-store".to_owned(), "s-own".to_owned()])
        );
        rename(agent.path(), Some(own.path()), "s-own", &path, "named").expect("renamed");
        assert!(
            delete(agent.path(), None, "s-own", &path).is_err(),
            "not a file of that run's folders"
        );
        delete(agent.path(), Some(own.path()), "s-own", &path).expect("deleted");
        assert!(!path.exists());
        // A run whose folder is one of the store's lists each file once.
        let reads = Reads {
            own_dir: Some(agent.path().join("sessions").join("--w--")),
            ..reads
        };
        assert_eq!(gather(&reads).sessions.len(), 1);
    }

    #[test]
    fn gather_skips_what_is_not_a_session_file() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("notes.txt"), "hello").expect("txt");
        fs::write(dir.join("broken.jsonl"), "not json\n").expect("broken");
        let data = gather(&reads(agent.path(), Path::new("/work/proj"), 0));
        assert!(data.sessions.is_empty(), "{data:#?}");
    }

    /// The list read a second time, from the kept rows, is the first one; a file that grew is read again.
    #[test]
    fn a_second_reading_gives_the_same_rows_and_sees_a_file_that_grew() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        session_file(&dir, "s-one", "/work/proj", "one", 10);
        let grows = session_file(&dir, "s-two", "/work/proj", "two", 20);
        let read = || gather(&reads(agent.path(), Path::new("/work/proj"), 1_900_000_000));
        let first = read();
        assert_eq!(read(), first);
        rename(agent.path(), None, "s-two", &grows, "a new name").expect("renamed");
        let after = read();
        let titles: Vec<&str> = after.sessions.iter().map(|s| s.title.as_str()).collect();
        assert!(titles.contains(&"a new name") && titles.contains(&"one"), "{titles:?}");
    }

    #[test]
    fn a_rename_is_a_session_info_entry_the_row_then_shows() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&dir, "s-named", "/work/proj", "fix the parser", 10);
        rename(agent.path(), None, "s-named", &path, "parser work").expect("renamed");
        let session = Session::open(&path).expect("open");
        assert_eq!(session.session_name().expect("name").as_deref(), Some("parser work"));
        let data = gather(&reads(agent.path(), Path::new("/work/proj"), 0));
        assert_eq!(data.sessions[0].title, "parser work", "{data:#?}");
    }

    #[test]
    fn a_rename_refuses_a_file_outside_the_store_and_leaves_it_alone() {
        let agent = tempfile::tempdir().expect("agent dir");
        let outside = agent.path().join("elsewhere");
        let path = session_file(&outside, "s-x", "/work/proj", "keep me", 10);
        let before = fs::read(&path).expect("read");
        assert!(rename(agent.path(), None, "s-x", &path, "renamed").is_err());
        assert_eq!(fs::read(&path).expect("read"), before);
    }

    #[test]
    fn delete_removes_the_transcript_the_index_and_the_checkpoints() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&dir, "s-gone", "/work/proj", "bye", 10);
        fs::write(sidecar(&path), b"{}").expect("index");
        let checkpoints = path.with_extension("").join("checkpoints").join("turns");
        fs::create_dir_all(&checkpoints).expect("checkpoints");
        fs::write(checkpoints.join("1.json"), b"{}").expect("turn");
        fs::write(path.with_extension("jsonl.recall"), b"the words said").expect("recall index");

        assert_eq!(delete(agent.path(), None, "s-gone", &path), Ok(()));
        assert!(!path.exists(), "the transcript");
        let left: Vec<_> = fs::read_dir(&dir)
            .expect("folder")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "nothing of the session is left: {left:?}");
        // A second delete of the same file finds nothing left to remove and is no problem.
        assert_eq!(delete(agent.path(), None, "s-gone", &path), Ok(()));
    }

    #[test]
    fn delete_keeps_other_files_in_the_sessions_folder() {
        let agent = tempfile::tempdir().expect("agent dir");
        let path = session_file(
            &agent.path().join("sessions").join("--work-proj--"),
            "s-gone",
            "/work/proj",
            "bye",
            10,
        );
        let other = path.with_extension("").join("notes");
        fs::create_dir_all(&other).expect("other");
        assert_eq!(delete(agent.path(), None, "s-gone", &path), Ok(()));
        assert!(other.exists());
    }

    #[test]
    fn delete_leaves_a_session_it_was_not_asked_for() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        let kept = session_file(&dir, "s-kept", "/work/proj", "stay", 10);
        let gone = session_file(&dir, "s-gone", "/work/proj", "go", 10);
        assert_eq!(delete(agent.path(), None, "s-gone", &gone), Ok(()));
        assert!(kept.exists());
    }

    /// The same id in two folders (a copied or imported session file): the row names the file it was read from, and
    /// the delete takes that one only. Searching by id alone took the first `*_<id>.jsonl` under any folder.
    #[test]
    fn delete_takes_the_rows_file_when_two_folders_hold_the_same_id() {
        let agent = tempfile::tempdir().expect("agent dir");
        let here = agent.path().join("sessions").join("--work-proj--");
        let other = agent.path().join("sessions").join("--work-other--");
        let mine = session_file(&here, "s-twin", "/work/proj", "mine", 10);
        let twin = session_file(&other, "s-twin", "/work/other", "not mine", 10);
        let data = gather(&reads(agent.path(), Path::new("/work/proj"), 0));
        let rows = data.sessions;
        assert_eq!(rows.len(), 2, "both rows are in the panel: {rows:#?}");
        let row = rows
            .iter()
            .find(|r| r.path == mine)
            .expect("the row of this folder's file");
        assert_eq!(row.id, "s-twin", "the ids are the same");
        assert_eq!(delete(agent.path(), None, &row.id, &row.path), Ok(()));
        assert!(!mine.exists(), "the selected file went");
        assert!(twin.exists(), "the other folder's file with the same id stayed");
    }

    /// A path that is not this store's file for that id is refused: no file outside the store, and not another
    /// session's file either.
    #[test]
    fn delete_refuses_a_path_that_is_not_the_sessions_file_of_this_store() {
        let agent = tempfile::tempdir().expect("agent dir");
        let dir = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&dir, "s-kept", "/work/proj", "stay", 10);
        let outside = agent.path().join("outside_s-kept.jsonl");
        fs::write(&outside, "{}").expect("outside");
        let nested = dir.join("checkpoints").join("2026_x_s-kept.jsonl");
        fs::create_dir_all(nested.parent().expect("parent")).expect("checkpoints");
        fs::write(&nested, "{}").expect("nested");
        for wrong in [outside.as_path(), dir.as_path(), nested.as_path()] {
            let error = delete(agent.path(), None, "s-kept", wrong).expect_err("refused");
            assert!(error.contains("is not a session file of this store"), "{error}");
        }
        // A row whose id does not match its file name is refused too.
        let error = delete(agent.path(), None, "s-other", &path).expect_err("refused");
        assert!(error.contains("is not a session file of this store"), "{error}");
        assert!(path.exists(), "nothing was removed");
        assert!(outside.exists());
    }

    /// sesync's rows, as a test gives them.
    struct Listed(Vec<PathBuf>, &'static str);

    impl Source for Listed {
        fn rows(&self) -> Result<Vec<spidair_sesync::sessions::Row>, String> {
            Ok(self
                .0
                .iter()
                .map(|path| spidair_sesync::sessions::Row {
                    id: "c-1".into(),
                    tool: self.1.into(),
                    machine: "me".into(),
                    title: String::new(),
                    folder: String::new(),
                    age_secs: 0,
                    path: Some(path.clone()),
                })
                .collect())
        }
    }

    #[test]
    fn a_sesync_delete_removes_only_a_listed_file_and_its_runs_folder() {
        let dir = tempfile::tempdir().expect("dir");
        let listed = dir.path().join("2026-11-02T10-00-00-000Z_s1.jsonl");
        fs::write(&listed, "{}").expect("session");
        let runs = dir.path().join("2026-11-02T10-00-00-000Z_s1");
        fs::create_dir_all(runs.join("sub")).expect("runs");
        let other = dir.path().join("not-listed.jsonl");
        fs::write(&other, "{}").expect("other");
        let source = Listed(vec![listed.clone()], "omp");

        let error = delete_sesync(&source, &other).expect_err("refused");
        assert!(error.contains("is not a session sesync lists here"), "{error}");
        assert!(other.exists(), "a file sesync does not list stays");

        delete_sesync(&source, &listed).expect("deleted");
        assert!(!listed.exists() && !runs.exists(), "the file and its runs folder go");
    }

    #[test]
    fn a_spidair_session_is_not_deleted_while_a_spidair_has_it_open() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&folder, "s-open", "/work/proj", "keep me", 10);
        let open = Session::open(&path).expect("open");
        let source = Listed(vec![path.clone()], "spidair");
        let error = delete_sesync(&source, &path).expect_err("refused while open");
        assert!(error.contains("open in a running spidair"), "{error}");
        assert!(path.exists(), "the open session's file stays");
        drop(open);
        delete_sesync(&source, &path).expect("deleted once closed");
        assert!(!path.exists());
    }

    #[test]
    fn a_session_delete_is_refused_while_the_session_is_open_and_its_file_stays() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&folder, "s-open", "/work/proj", "keep me", 10);
        let open = Session::open(&path).expect("open");
        let error = delete(agent.path(), None, "s-open", &path).expect_err("refused while open");
        assert!(error.contains("open in a running spidair"), "{error}");
        assert!(path.exists(), "the open session's file stays");
        drop(open);
        delete(agent.path(), None, "s-open", &path).expect("deleted once closed");
        assert!(!path.exists());
    }

    #[test]
    fn an_import_with_a_pick_keeps_the_open_session_and_it_takes_appends_after_it() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("sessions").join("--work-proj--");
        let current = session_file(&folder, "s-current", "/work/proj", "the open one", 10);
        let mut open = Session::open(&current).expect("open");
        let before = open.len();
        let source = agent.path().join("journal.jsonl");
        let cwd = serde_json::to_string(&agent.path().join("work").display().to_string()).expect("json");
        fs::write(&source, JOURNAL.replace("\"CWD\"", &cwd)).expect("journal");

        let picked = import(agent.path(), &agent.path().join("elsewhere"), &source, "journal")
            .expect("imported")
            .path;
        assert_ne!(picked, current);
        assert!(current.exists(), "an import does not touch the open session's file");
        open.append_message(Message::User(UserMessage::new("still here")))
            .expect("appended after the import");
        assert_eq!(Session::open(&current).expect("reopened").len(), before + 1);
    }

    #[test]
    fn an_import_never_overwrites_a_file_of_its_name() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = agent.path().join("journal.jsonl");
        let cwd = serde_json::to_string(&folder.display().to_string()).expect("json");
        fs::write(&source, JOURNAL.replace("\"CWD\"", &cwd)).expect("journal");
        // A file under the name the import would take, but no session (its header is gone): it stays as it is.
        let dir = default_session_dir(agent.path(), &folder);
        fs::create_dir_all(&dir).expect("sessions dir");
        let target = dir.join("2026-11-20T10-00-00-000Z_c-1.jsonl");
        fs::write(&target, "not a session\n").expect("file");
        let error = import(agent.path(), agent.path(), &source, "journal").expect_err("not overwritten");
        assert!(error.contains("exists"), "{error}");
        assert_eq!(fs::read_to_string(&target).expect("read"), "not a session\n");
    }

    /// On Windows another program may hold the session file open with delete sharing, the state a delete makes pending
    /// for every later open. The session's own hold is not what that program sees, so the guard is what refuses here.
    #[cfg(windows)]
    #[test]
    fn on_windows_a_session_is_not_deleted_under_another_programs_delete_sharing_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        const SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("sessions").join("--work-proj--");
        let path = session_file(&folder, "s-open", "/work/proj", "keep me", 10);
        let open = Session::open(&path).expect("open");
        let other = fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_ALL)
            .open(&path)
            .expect("another program's handle");
        let error = delete(agent.path(), None, "s-open", &path).expect_err("refused");
        assert!(error.contains("open in a running spidair"), "{error}");
        assert!(path.exists(), "the file is not left delete-pending");
        drop(other);
        drop(open);
        delete(agent.path(), None, "s-open", &path).expect("deleted once nothing has it open");
        assert!(!path.exists());
    }

    /// A source that grew after its import: one more user message after the answer.
    const GROWN: &str = concat!(
        "{\"type\":\"message\",\"id\":\"u2\",\"parentId\":\"a1\",\"timestamp\":\"2026-11-20T10:01:00.000Z\",",
        "\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"and then\"}]}}\n"
    );

    /// The journal `body` written as the source of an import into `folder`.
    fn write_journal(agent: &Path, folder: &Path, body: &str) -> PathBuf {
        let cwd = serde_json::to_string(&folder.display().to_string()).expect("json");
        let source = agent.join("journal.jsonl");
        fs::write(&source, body.replace("\"CWD\"", &cwd)).expect("journal");
        source
    }

    #[cfg(unix)]
    #[test]
    fn an_import_cut_short_leaves_no_file_under_the_session_name() {
        use std::os::unix::fs::PermissionsExt;

        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = write_journal(agent.path(), &folder, JOURNAL);
        let dir = default_session_dir(agent.path(), &folder);
        fs::create_dir_all(&dir).expect("sessions dir");
        let target = dir.join("2026-11-20T10-00-00-000Z_c-1.jsonl");
        // The directory refuses new files, so the temp file cannot be made and the write stops before the link: what a cut
        // before the link leaves.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("read-only directory");
        let error = import(agent.path(), agent.path(), &source, "journal").expect_err("cut short");
        assert!(!target.exists(), "no file under the session's name: {error}");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("writable again");
        let imported = import(agent.path(), agent.path(), &source, "journal").expect("imported");
        assert_eq!(imported.path, target);
        assert_eq!(Session::open(&target).expect("opens").len(), 2);
    }

    #[test]
    fn a_second_import_of_a_source_that_grew_brings_the_new_entries() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = write_journal(agent.path(), &folder, JOURNAL);
        let first = import(agent.path(), agent.path(), &source, "journal")
            .expect("imported")
            .path;
        assert_eq!(Session::open(&first).expect("opens").len(), 2);

        write_journal(agent.path(), &folder, &format!("{JOURNAL}{GROWN}"));
        let second = import(agent.path(), agent.path(), &source, "journal").expect("imported again");
        assert_eq!(second.path, first);
        assert_eq!(second.notice, None);
        assert_eq!(
            Session::open(&first).expect("opens").len(),
            3,
            "the source's new entry is in the copy"
        );
    }

    #[test]
    fn a_second_import_replaces_a_copy_made_before_a_conversion_fix() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = write_journal(agent.path(), &folder, JOURNAL);
        let first = import(agent.path(), agent.path(), &source, "journal")
            .expect("imported")
            .path;
        let converted = fs::read_to_string(&first).expect("read");
        // A copy made by an older conversion: the same entries, one of them with other text.
        fs::write(&first, converted.replace("fix the parser", "an older reading")).expect("stale");
        let second = import(agent.path(), agent.path(), &source, "journal").expect("imported again");
        assert_eq!(second.notice, None);
        assert_eq!(
            fs::read_to_string(&first).expect("read"),
            converted,
            "the copy is the conversion again"
        );
    }

    #[test]
    fn a_second_import_keeps_a_copy_spidair_wrote_to_and_says_so() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = write_journal(agent.path(), &folder, JOURNAL);
        let first = import(agent.path(), agent.path(), &source, "journal")
            .expect("imported")
            .path;
        let mut copy = Session::open(&first).expect("opens");
        copy.append_message(Message::User(UserMessage::new("mine")))
            .expect("appended");
        drop(copy);

        write_journal(agent.path(), &folder, &format!("{JOURNAL}{GROWN}"));
        let second = import(agent.path(), agent.path(), &source, "journal").expect("imported again");
        assert_eq!(second.path, first);
        let notice = second.notice.expect("the copy was not brought up to date");
        assert!(notice.contains("spidair wrote"), "{notice}");
        assert_eq!(
            Session::open(&first).expect("opens").len(),
            3,
            "the entry spidair wrote is kept"
        );
    }

    #[test]
    fn a_second_import_of_a_copy_open_in_another_spidair_says_so_and_leaves_it() {
        let agent = tempfile::tempdir().expect("agent dir");
        let folder = agent.path().join("work");
        let source = write_journal(agent.path(), &folder, JOURNAL);
        let first = import(agent.path(), agent.path(), &source, "journal")
            .expect("imported")
            .path;
        let before = fs::read_to_string(&first).expect("read");
        let open = Session::open(&first).expect("opens");

        write_journal(agent.path(), &folder, &format!("{JOURNAL}{GROWN}"));
        let second = import(agent.path(), agent.path(), &source, "journal").expect("imported again");
        let notice = second.notice.expect("said");
        assert!(notice.contains("open in a running spidair"), "{notice}");
        assert_eq!(
            fs::read_to_string(&first).expect("read"),
            before,
            "the copy is as it was"
        );
        drop(open);
    }

    /// A sesync journal: the header and two messages, as `sesync-conv` writes it.
    const JOURNAL: &str = concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"c-1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"CWD\"}\n",
        "{\"type\":\"message\",\"id\":\"u1\",\"parentId\":null,\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
        "\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"fix the parser\"}]}}\n",
        "{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"timestamp\":\"2026-11-20T10:00:05.000Z\",",
        "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}],\"model\":\"m\"}}\n"
    );

    #[test]
    fn import_writes_the_session_in_spidair_format_and_opens_like_any_other() {
        let agent = tempfile::tempdir().expect("agent dir");
        let source = agent.path().join("journal.jsonl");
        let folder = agent.path().join("work");
        // JSON-escaped: a Windows path's backslashes made the header line invalid JSON.
        let cwd = serde_json::to_string(&folder.display().to_string()).expect("json");
        let journal = JOURNAL.replace("\"CWD\"", &cwd);
        fs::write(&source, journal).expect("journal");

        let path = import(agent.path(), &agent.path().join("elsewhere"), &source, "journal")
            .expect("imported")
            .path;
        assert!(path.starts_with(agent.path().join("sessions")), "{}", path.display());
        assert!(
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with("_c-1.jsonl"))
        );
        let session = Session::open(&path).expect("a session spidair opens");
        let context = session.build_context().expect("a context");
        assert_eq!(context.messages.len(), 2);
        assert_eq!(session.id(), "c-1");
        // A second import of the same session is the same file, not a second copy.
        let again = import(agent.path(), &agent.path().join("elsewhere"), &source, "journal")
            .expect("again")
            .path;
        assert_eq!(again, path);
        assert_eq!(session_files(agent.path(), None).len(), 1);
    }

    /// sesync lists spidair's own sessions too: opening one of them there re-wrote the session's file as an imported one.
    #[test]
    fn an_import_of_a_session_of_this_store_opens_it_and_leaves_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let folder = default_session_dir(dir.path(), dir.path());
        let mut own = Session::create(&folder, dir.path()).unwrap();
        own.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        own.append_message(Message::Assistant(spidair_types::AssistantMessage::default()))
            .unwrap();
        let path = own.path().to_owned();
        drop(own);
        let before = fs::read(&path).unwrap();
        let opened = import(dir.path(), dir.path(), &path, "spidair").unwrap();
        assert_eq!((opened.path, opened.notice), (path.clone(), None));
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn import_says_why_a_session_cannot_come_over() {
        let agent = tempfile::tempdir().expect("agent dir");
        let source = agent.path().join("open.json");
        fs::write(&source, "").expect("source");
        let error = import(agent.path(), agent.path(), &source, "opencode").expect_err("opencode");
        assert!(error.contains("database"), "{error}");
        let missing = agent.path().join("nope.jsonl");
        let error = import(agent.path(), agent.path(), &missing, "spidair").expect_err("missing");
        assert!(error.contains("nope.jsonl"), "{error}");
    }

    #[test]
    fn a_file_name_stamp_is_the_iso_time_with_dashes() {
        assert_eq!(stamp("2026-11-20T10:00:00.000Z"), "2026-11-20T10-00-00-000Z");
        assert_eq!(stamp(""), "");
    }
}
