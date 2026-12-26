//! The light in-memory index of a session file (one [`Record`] per entry: where its line is, its tree links and
//! what it changes for the context) and its on-disk copy `<session>.jsonl.idx`.
//!
//! The index file only saves the scan on the next open: it is used when its size and mtime match the session
//! file, extended when the file grew behind it, and rebuilt otherwise. A missing or broken index costs a full
//! scan, never a wrong answer.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spidair_types::{Error, Result, replace_file};

use crate::entry::SessionHeader;

/// Session files smaller than this get no index file: scanning them is as fast as reading one.
pub(crate) const INDEX_MIN_BYTES: u64 = 1 << 20;
const INDEX_VERSION: u32 = 9;

/// What an entry contributes to the context settings and compaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "camelCase")]
pub(crate) enum Kind {
    /// Nothing the index needs.
    #[default]
    Other,
    /// An assistant message: sets the model. `usable`: its usage counts for the context (not aborted or failed, with
    /// tokens; Pi's `getAssistantUsage`).
    Assistant {
        provider: String,
        model: String,
        #[serde(default)]
        usable: bool,
    },
    /// A model change.
    Model { provider: String, model: String },
    /// A thinking level change (`None` for a `null` level).
    Thinking { level: Option<String> },
    /// A compaction.
    Compaction { first_kept: String },
    /// A context edit: like a compaction, it makes the context estimate the full one after the usage before it.
    ContextEdit,
    /// A session name (`None` when the entry has none).
    SessionInfo { name: Option<String> },
    /// An inbox item snapshot (read by the inbox only).
    Inbox,
    /// A tool result, by the tool's name (read by the resume's name lookups: the todo list, the loaded bundles).
    ToolResult { tool: String },
    /// A custom entry, by its type (read by the resume's name lookups: the todo clear, the verify settings).
    Custom { custom_type: String },
}

/// One entry line of the session file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    /// Byte offset of the line.
    pub off: u64,
    /// Length of the line without the newline.
    pub len: u64,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "is_other")]
    pub kind: Kind,
    /// A message entry with a message: the entries `#N` refs count (`spidair_compact::counted_entry`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub counted: bool,
}

fn is_other(k: &Kind) -> bool {
    *k == Kind::Other
}

/// The fields every entry line needs. Read first, for every line: an unknown kind reads nothing else.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stem {
    #[serde(rename = "type", default)]
    kind: String,
    id: Option<String>,
    parent_id: Option<String>,
}

/// The fields a known kind needs (read only for those kinds); everything else is skipped without being built.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Head {
    first_kept_entry_id: Option<String>,
    provider: Option<String>,
    model_id: Option<String>,
    /// Legacy `model_change` carried the whole `provider/model` in one field.
    model: Option<String>,
    thinking_level: Option<String>,
    name: Option<String>,
    message: Option<MessageHead>,
    custom_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageHead {
    role: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    /// Read as a value: a stray type must not make the whole line unreadable.
    stop_reason: Option<Value>,
    usage: Option<Value>,
    tool_name: Option<String>,
}

/// A parsed line: the first header, an entry, or a line that is not an entry (counted on open, see [`Scan`]).
pub(crate) enum Line {
    Header(Box<SessionHeader>),
    Entry(Record),
    /// Not JSON at all: a torn write or garbage. Skipped; it does not make the file read-only.
    Garbage,
    /// Valid JSON this engine cannot read as an entry (an entry without a string id, a `parentId` that is neither a
    /// string nor null, a known kind without its fields, a value that is not an object). Skipped and counted; the file
    /// becomes read-only, as it always did.
    Unknown,
    /// A `session` line after the first header: Pi ignores it, so it is skipped without being counted.
    SecondHeader,
}

/// Classifies one line; `None` for a blank line (ignored).
pub(crate) fn parse_line(bytes: &[u8], off: u64) -> Option<Line> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    // A line that is not an entry is garbage when it is not JSON at all, and unknown when it is.
    let unreadable = || match serde_json::from_slice::<IgnoredAny>(bytes) {
        Ok(_) => Line::Unknown,
        Err(_) => Line::Garbage,
    };
    // Only objects are entries; checking the first byte keeps arrays out of the struct deserializer.
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Some(unreadable());
    }
    let Ok(stem) = serde_json::from_slice::<Stem>(bytes) else {
        return Some(unreadable());
    };
    if stem.kind == "session" {
        return Some(match serde_json::from_slice::<SessionHeader>(bytes) {
            Ok(h) => Line::Header(Box::new(h)),
            Err(_) => Line::SecondHeader,
        });
    }
    let Some(id) = stem.id else {
        return Some(Line::Unknown);
    };
    let mut counted = false;
    let kind = match stem.kind.as_str() {
        "context_edit" | "repair" => Kind::ContextEdit,
        "inbox" => Kind::Inbox,
        "message" | "model_change" | "thinking_level_change" | "compaction" | "session_info" => {
            let Ok(head) = serde_json::from_slice::<Head>(bytes) else {
                return Some(Line::Unknown);
            };
            counted = stem.kind == "message" && head.message.is_some();
            known_kind(&stem.kind, head)
        }
        // A custom entry is never unknown (see `Line::Unknown`): when its fields do not read, it has no name to find.
        "custom" => serde_json::from_slice::<Head>(bytes)
            .ok()
            .and_then(|head| head.custom_type)
            .map_or(Kind::Other, |custom_type| Kind::Custom { custom_type }),
        _ => Kind::Other,
    };
    Some(Line::Entry(Record {
        off,
        len: bytes.len() as u64,
        id,
        parent: stem.parent_id,
        kind,
        counted,
    }))
}

/// True when an assistant message's usage counts for the context (Pi's `getAssistantUsage`): not aborted or failed,
/// and with tokens. Its total is `totalTokens`, or the sum of the parts when that is 0 (`calculateContextTokens`).
fn usage_counts(stop_reason: Option<&Value>, usage: Option<&Value>) -> bool {
    if matches!(stop_reason.and_then(Value::as_str), Some("aborted" | "error")) {
        return false;
    }
    let Some(u) = usage.filter(|u| u.is_object()) else {
        return false;
    };
    let part = |name: &str| u.get(name).and_then(Value::as_u64).unwrap_or(0);
    let total = match part("totalTokens") {
        0 => part("input") + part("output") + part("cacheRead") + part("cacheWrite"),
        total => total,
    };
    total > 0
}

/// What a known kind contributes to the index.
fn known_kind(kind: &str, head: Head) -> Kind {
    match kind {
        "message" => match head.message {
            Some(MessageHead {
                role: Some(role),
                provider,
                model,
                stop_reason,
                usage,
                tool_name,
            }) => match role.as_str() {
                "assistant" => Kind::Assistant {
                    provider: provider.unwrap_or_default(),
                    model: model.unwrap_or_default(),
                    usable: usage_counts(stop_reason.as_ref(), usage.as_ref()),
                },
                "toolResult" => Kind::ToolResult {
                    tool: tool_name.unwrap_or_default(),
                },
                _ => Kind::Other,
            },
            _ => Kind::Other,
        },
        "model_change" => {
            let mut provider = head.provider;
            let mut model = head.model_id;
            // Legacy shape `{"model": "prov/id"}`: split at the first `/`.
            if provider.as_deref().unwrap_or("").is_empty()
                && model.as_deref().unwrap_or("").is_empty()
                && let Some(m) = head.model.as_deref().and_then(|m| m.split_once('/'))
            {
                provider = Some(m.0.to_owned());
                model = Some(m.1.to_owned());
            }
            Kind::Model {
                provider: provider.unwrap_or_default(),
                model: model.unwrap_or_default(),
            }
        }
        "thinking_level_change" => Kind::Thinking {
            level: head.thinking_level,
        },
        "compaction" => Kind::Compaction {
            first_kept: head.first_kept_entry_id.unwrap_or_default(),
        },
        "session_info" => Kind::SessionInfo { name: head.name },
        _ => Kind::Other,
    }
}

/// Result of scanning (part of) a session file.
pub(crate) struct Scan {
    pub header: Option<SessionHeader>,
    pub records: Vec<Record>,
    /// Offset after the last complete line.
    pub covered: u64,
    /// True when the file ends without a newline (the next append must start one).
    pub partial: bool,
    /// Complete lines that are not JSON (see [`Line::Garbage`]).
    pub garbage: u64,
    /// Complete lines that are JSON but not readable entries (see [`Line::Unknown`]).
    pub unknown: u64,
}

/// Scans `path` from byte `from`, streaming line by line.
pub(crate) fn scan(path: &Path, from: u64) -> Result<Scan> {
    read_session(path, |file| scan_file(file, from))
}

/// Scans the open `file` from byte `from`. The append path scans through the handle it holds locked: on Windows a locked
/// byte range cannot be read through another handle. Leaves the position at the end of what was read.
pub(crate) fn scan_file(file: &mut File, from: u64) -> Result<Scan> {
    // What ends at `from` may be a whole entry whose newline was cut off (it is covered, see below). When nothing follows
    // it, the scan reads no line, and the next append must still start one.
    let unterminated = from > 0 && {
        let mut last = [0];
        file.seek(SeekFrom::Start(from - 1))?;
        file.read(&mut last)? == 1 && last != *b"\n"
    };
    file.seek(SeekFrom::Start(from))?;
    let mut reader = BufReader::with_capacity(1 << 20, file.by_ref());
    let mut out = Scan {
        header: None,
        records: Vec::new(),
        covered: from,
        partial: unterminated,
        garbage: 0,
        unknown: 0,
    };
    let mut line = Vec::new();
    let mut off = from;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)? as u64;
        if n == 0 {
            break;
        }
        crate::session::report_load(n);
        let complete = line.last() == Some(&b'\n');
        let body = if complete { &line[..line.len() - 1] } else { &line[..] };
        let mut entry = false;
        match parse_line(body, off) {
            Some(Line::Header(h)) if out.header.is_none() && out.records.is_empty() => out.header = Some(*h),
            Some(Line::Entry(r)) => {
                out.records.push(r);
                entry = true;
            }
            Some(Line::Garbage) if complete => out.garbage += 1,
            Some(Line::Unknown) if complete => out.unknown += 1,
            _ => {}
        }
        off += n;
        // A whole entry whose newline was cut off is complete: it is kept and covered, and the next append seals its
        // line. Anything else unterminated is a torn write, covered by nothing until its newline is written.
        if complete || entry {
            out.covered = off;
        }
        out.partial = !complete;
    }
    Ok(out)
}

/// Reads `len` bytes at `off`. A range past the end of the file is an error, checked before anything is allocated:
/// the lengths come from the index file, which a damaged copy can make any size.
pub(crate) fn read_at(file: &mut File, off: u64, len: u64) -> Result<Vec<u8>> {
    let file_len = file.metadata()?.len();
    if off.checked_add(len).is_none_or(|end| end > file_len) {
        return Err(Error::Session(format!(
            "an entry of {len} bytes at {off} is past the end of the session file ({file_len} bytes)"
        )));
    }
    let mut buf = vec![0; usize::try_from(len).map_err(|_| Error::Session("entry too large".into()))?];
    file.seek(SeekFrom::Start(off))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// Runs `read` on the session `file` under a shared lock, which waits while a writer holds the file's exclusive lock (see
/// `Session::append_to_file`). On Windows a locked range cannot be read through another handle, so a read that takes no
/// lock fails with OS error 33 while a save runs. The lock is released when `read` returns: nothing else may be locked
/// by the caller meanwhile.
pub(crate) fn read_shared<T>(file: &mut File, read: impl FnOnce(&mut File) -> Result<T>) -> Result<T> {
    file.lock_shared()?;
    let value = read(file);
    let unlocked = file.unlock();
    let value = value?;
    unlocked?;
    Ok(value)
}

/// Opens the session file at `path` and runs `read` on it under a shared lock (see [`read_shared`]).
pub(crate) fn read_session<T>(path: &Path, read: impl FnOnce(&mut File) -> Result<T>) -> Result<T> {
    read_shared(&mut File::open(path)?, read)
}

/// The on-disk index.
#[derive(Serialize, Deserialize)]
pub(crate) struct IndexFile {
    pub v: u32,
    /// Session file size and mtime (ns) when the index was written.
    pub size: u64,
    pub mtime: u64,
    /// Offset after the last indexed line.
    pub covered: u64,
    pub header: SessionHeader,
    pub records: Vec<Record>,
    /// Garbage and unknown lines up to `covered` (duplicates are not stored: they are found again on every open).
    #[serde(default)]
    pub garbage: u64,
    #[serde(default)]
    pub unknown: u64,
}

/// `<session>.idx`
pub(crate) fn index_path(session: &Path) -> PathBuf {
    let mut p = session.as_os_str().to_owned();
    p.push(".idx");
    PathBuf::from(p)
}

/// Size and mtime (ns since the epoch) of a file.
pub(crate) fn stamp(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::metadata(path)?;
    let mtime = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Ok((meta.len(), mtime))
}

/// True when `rec` still describes the line at its offset.
fn line_matches(file: &mut File, rec: &Record) -> bool {
    let Ok(bytes) = read_at(file, rec.off, rec.len.saturating_add(1)) else {
        return false;
    };
    bytes.last() == Some(&b'\n')
        && matches!(parse_line(&bytes[..bytes.len() - 1], rec.off), Some(Line::Entry(r)) if r == *rec)
}

/// The index of `path` if it can be trusted, as of its `covered` offset, and whether it matches the file
/// exactly; `None` when it must be rebuilt.
pub(crate) fn load(path: &Path) -> Option<(IndexFile, bool)> {
    let bytes = fs::read(index_path(path)).ok()?;
    let idx: IndexFile = serde_json::from_slice(&bytes).ok()?;
    let (size, mtime) = stamp(path).ok()?;
    if idx.v != INDEX_VERSION || size < idx.covered {
        return None;
    }
    if (idx.size, idx.mtime) == (size, mtime) {
        return Some((idx, true));
    }
    // The file changed: trust the index only if it was appended to (first and last indexed lines unchanged).
    let unchanged = read_session(path, |file| {
        Ok([idx.records.first(), idx.records.last()]
            .into_iter()
            .flatten()
            .all(|r| line_matches(file, r)))
    })
    .ok()?;
    unchanged.then_some((idx, false))
}

/// Writes the index of `path` (atomically: a temp file renamed over it, see `spidair_types::replace_file`). A failure only
/// costs a scan next time.
pub(crate) fn save(
    path: &Path,
    header: &SessionHeader,
    records: &[Record],
    covered: u64,
    garbage: u64,
    unknown: u64,
) -> std::io::Result<()> {
    let Ok((size, mtime)) = stamp(path) else {
        return Ok(());
    };
    if size < INDEX_MIN_BYTES {
        return Ok(());
    }
    let idx = IndexFile {
        v: INDEX_VERSION,
        size,
        mtime,
        covered,
        header: header.clone(),
        records: records.iter().filter(|r| r.off < covered).cloned().collect(),
        garbage,
        unknown,
    };
    let target = index_path(path);
    let tmp = spidair_types::temp_beside(&target);
    let result = serde_json::to_vec(&idx)
        .map_err(std::io::Error::from)
        .and_then(|bytes| std::io::Write::write_all(&mut spidair_types::create_like(&tmp, path)?, &bytes))
        .and_then(|()| replace_file(&tmp, &target));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const HEADER: &str = r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-01-01T00:00:00Z","cwd":"/work"}"#;
    const INBOX: &str = r#"{"type":"inbox","id":"i1"}"#;

    /// Writes the index of `path` as `load` reads it: the session file's size and mtime, the version `v` and `covered`.
    fn write_index(path: &Path, v: u32, covered: u64) {
        let (size, mtime) = stamp(path).unwrap();
        let header: SessionHeader = serde_json::from_value(json!({
            "type": "session", "id": "s1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work"
        }))
        .unwrap();
        let idx = IndexFile {
            v,
            size,
            mtime,
            covered,
            header,
            records: Vec::new(),
            garbage: 0,
            unknown: 0,
        };
        fs::write(index_path(path), serde_json::to_vec(&idx).unwrap()).unwrap();
    }

    #[test]
    fn an_index_of_another_version_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, format!("{HEADER}\n{INBOX}\n")).unwrap();
        let (size, _) = stamp(&path).unwrap();
        write_index(&path, INDEX_VERSION - 1, size);
        assert!(load(&path).is_none(), "an index of another version is rebuilt");
    }

    #[test]
    fn an_index_that_covers_more_than_the_file_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, format!("{HEADER}\n{INBOX}\n")).unwrap();
        let (size, _) = stamp(&path).unwrap();
        write_index(&path, INDEX_VERSION, size + 1);
        assert!(load(&path).is_none(), "an index past the end of the file is rebuilt");
    }

    #[test]
    fn an_index_of_this_file_is_used_as_exact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, format!("{HEADER}\n{INBOX}\n")).unwrap();
        let (size, _) = stamp(&path).unwrap();
        write_index(&path, INDEX_VERSION, size);
        let (_, exact) = load(&path).expect("a matching index is used");
        assert!(exact);
    }

    #[test]
    fn a_usage_without_total_counts_each_of_its_parts() {
        let counts = |usage: Value| usage_counts(Some(&json!("stop")), Some(&usage));
        assert!(counts(
            json!({"input": 3, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0})
        ));
        assert!(counts(
            json!({"input": 0, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0})
        ));
        assert!(counts(
            json!({"input": 0, "output": 0, "cacheRead": 3, "cacheWrite": 0, "totalTokens": 0})
        ));
        assert!(counts(
            json!({"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 3, "totalTokens": 0})
        ));
        assert!(!counts(
            json!({"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0})
        ));
    }

    #[test]
    fn a_torn_last_line_is_neither_counted_nor_covered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let complete = format!("{HEADER}\n{INBOX}\n");
        // A cut-off line is garbage; a whole JSON object that is not an entry is unknown. Neither is counted yet.
        for torn in [r#"{"type":"inbox","id":"i2""#, r#"{"foo":1}"#] {
            fs::write(&path, format!("{complete}{torn}")).unwrap();
            let scan = scan(&path, 0).unwrap();
            assert_eq!((scan.garbage, scan.unknown), (0, 0), "{torn}");
            assert_eq!(scan.records.len(), 1, "{torn}: only the complete entry is indexed");
            assert!(scan.partial, "{torn}");
            assert_eq!(scan.covered, complete.len() as u64, "{torn}");
        }
    }

    #[test]
    fn a_whole_entry_whose_newline_was_cut_off_is_counted_and_covered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let complete = format!("{HEADER}\n{INBOX}\n");
        let text = format!("{complete}{}", r#"{"type":"inbox","id":"i2"}"#);
        fs::write(&path, &text).unwrap();
        let scan = scan(&path, 0).unwrap();
        let [_, last] = scan.records.as_slice() else {
            panic!("two entries: {:?}", scan.records);
        };
        assert_eq!(
            last.off,
            complete.len() as u64,
            "the unterminated entry starts where the complete ones end"
        );
        assert_eq!(
            scan.covered,
            text.len() as u64,
            "its bytes are covered: the index can hold the record"
        );
        assert!(scan.partial, "the next append starts a newline first");
    }

    #[test]
    fn a_complete_line_is_counted_as_garbage_or_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, format!("{HEADER}\nnot json\n{{\"foo\":1}}\n")).unwrap();
        let scan = scan(&path, 0).unwrap();
        assert_eq!((scan.garbage, scan.unknown), (1, 1));
        assert!(!scan.partial);
    }

    #[test]
    fn read_at_reads_up_to_and_including_the_last_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, "abcdef\n").unwrap();
        let mut file = File::open(&path).unwrap();
        assert_eq!(
            read_at(&mut file, 0, 7).unwrap(),
            b"abcdef\n",
            "a read ending at the end of file"
        );
        assert_eq!(read_at(&mut file, 6, 1).unwrap(), b"\n");
        assert!(read_at(&mut file, 6, 2).is_err(), "past the end of file");
    }

    #[test]
    fn an_entry_the_index_does_not_need_has_no_kind_in_its_record() {
        let plain = Record {
            off: 0,
            len: 1,
            id: "i1".into(),
            parent: None,
            kind: Kind::Other,
            counted: false,
        };
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("kind").is_none(), "{json}");
        let back: Record = serde_json::from_value(json).unwrap();
        assert_eq!(back, plain);
    }

    #[test]
    fn a_record_describes_only_the_line_it_was_made_from() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let text = format!("{HEADER}\n{INBOX}\n");
        fs::write(&path, &text).unwrap();
        let rec = scan(&path, 0).unwrap().records.remove(0);
        let mut file = File::open(&path).unwrap();
        assert!(line_matches(&mut file, &rec));
        // The same length with another id: the record is stale.
        fs::write(&path, text.replace("i1", "i2")).unwrap();
        let mut file = File::open(&path).unwrap();
        assert!(!line_matches(&mut file, &rec));
    }

    #[test]
    fn the_saved_index_keeps_only_the_records_before_its_covered_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        File::create(&path).unwrap().set_len(INDEX_MIN_BYTES).unwrap();
        let header: SessionHeader = serde_json::from_value(json!({
            "type": "session", "id": "s1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work"
        }))
        .unwrap();
        let line = |off, id: &str| Record {
            off,
            len: 10,
            id: id.into(),
            parent: None,
            kind: Kind::Other,
            counted: false,
        };
        let covered = 100;
        let kept = line(0, "a");
        save(&path, &header, &[kept.clone(), line(covered, "b")], covered, 0, 0).unwrap();
        let saved: IndexFile = serde_json::from_slice(&fs::read(index_path(&path)).unwrap()).unwrap();
        assert_eq!(
            saved.records,
            vec![kept],
            "a record at the covered offset is a partial line"
        );
    }

    #[test]
    fn a_save_never_writes_the_temp_name_another_writer_may_hold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        File::create(&path).unwrap().set_len(INDEX_MIN_BYTES).unwrap();
        let header: SessionHeader = serde_json::from_value(json!({
            "type": "session", "id": "s1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work"
        }))
        .unwrap();
        // Another engine's save of this session, in progress: its temp file holds bytes the saver must not touch.
        let mut other = index_path(&path).into_os_string();
        other.push(".tmp");
        let other = PathBuf::from(other);
        fs::write(&other, b"another writer's partial index").unwrap();
        save(&path, &header, &[], 0, 0, 0).unwrap();
        assert_eq!(
            fs::read(&other).unwrap(),
            b"another writer's partial index",
            "the other writer's temp file is left as it was"
        );
        let saved: IndexFile = serde_json::from_slice(&fs::read(index_path(&path)).unwrap()).unwrap();
        assert_eq!(saved.covered, 0);
    }

    /// 50 saves of one session's index from one thread (see `concurrent_index_saves_of_one_session_all_succeed`).
    fn save_rounds(path: &Path, header: &SessionHeader, barrier: &std::sync::Barrier) -> std::io::Result<()> {
        let mut first = Ok(());
        for _ in 0..50 {
            barrier.wait();
            let saved = save(path, header, &[], 0, 0, 0);
            if first.is_ok() {
                first = saved;
            }
        }
        first
    }

    #[cfg(unix)]
    /// 50 writes of the index file by the fixed-name shape from writer `i`, each renamed over the index. The shape pauses at
    /// `seam` between its write and its rename, so the four writers all write before any renames.
    fn fixed_temp_saves(
        path: &Path,
        i: usize,
        barrier: &std::sync::Barrier,
        seam: &std::sync::Barrier,
    ) -> std::io::Result<()> {
        let target = index_path(path);
        let mut tmp = target.clone().into_os_string();
        tmp.push(".tmp");
        let mut first = Ok(());
        for round in 0..50 {
            barrier.wait();
            let written = fs::write(&tmp, format!("writer {i} round {round}"));
            seam.wait();
            let saved = written.and_then(|()| replace_file(Path::new(&tmp), &target));
            if first.is_ok() {
                first = saved;
            }
        }
        first
    }

    /// Four threads save the index of one session at once, 50 times each. Every save must succeed: a temp name that two
    /// saves share lets one rename move the other's file away, and the second save then fails.
    #[test]
    fn concurrent_index_saves_of_one_session_all_succeed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        File::create(&path).unwrap().set_len(INDEX_MIN_BYTES).unwrap();
        let header: SessionHeader = serde_json::from_value(json!({
            "type": "session", "id": "s1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work"
        }))
        .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut savers = Vec::new();
        for _ in 0..4 {
            let (path, header, barrier) = (path.clone(), header.clone(), barrier.clone());
            savers.push(std::thread::spawn(move || save_rounds(&path, &header, &barrier)));
        }
        for saver in savers {
            saver.join().unwrap().expect("every save succeeds");
        }
        let saved: IndexFile = serde_json::from_slice(&fs::read(index_path(&path)).unwrap()).unwrap();
        assert_eq!(saved.covered, 0);
    }

    /// The fixed temp name of the index (one name for every saver) is found by the same race: a save fails when another
    /// saver renamed the temp file it was about to rename.
    // The naive shape fails by ENOENT on the second rename, a Unix behaviour; Windows renames differently, so the proof runs on Unix only (the real-code race test runs everywhere).
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "the race found the fixed temp name")]
    fn the_fixed_temp_name_of_the_index_is_found_by_the_race() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        File::create(&path).unwrap().set_len(INDEX_MIN_BYTES).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let seam = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut savers = Vec::new();
        for i in 0..4 {
            let (path, barrier, seam) = (path.clone(), barrier.clone(), seam.clone());
            savers.push(std::thread::spawn(move || fixed_temp_saves(&path, i, &barrier, &seam)));
        }
        let failures = savers
            .into_iter()
            .map(|s| s.join().unwrap())
            .filter(Result::is_err)
            .count();
        assert_eq!(
            failures, 0,
            "the race found the fixed temp name: {failures} saves failed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_index_another_handle_holds_open_is_still_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        File::create(&path).unwrap().set_len(INDEX_MIN_BYTES).unwrap();
        let header: SessionHeader = serde_json::from_value(json!({
            "type": "session", "id": "s1", "timestamp": "2026-01-01T00:00:00Z", "cwd": "/work"
        }))
        .unwrap();
        save(&path, &header, &[], 0, 0, 0).unwrap();
        let _reader = File::open(index_path(&path)).unwrap();
        save(&path, &header, &[], 7, 0, 0).expect("a busy index is retried, then replaced");
        let saved: IndexFile = serde_json::from_slice(&fs::read(index_path(&path)).unwrap()).unwrap();
        assert_eq!(saved.covered, 7);
    }

    #[test]
    fn a_session_info_line_is_read_as_a_session_info_record() {
        let line =
            br#"{"type":"session_info","id":"n1","parentId":null,"timestamp":"2026-01-01T00:00:00Z","name":"work"}"#;
        match parse_line(line, 0) {
            Some(Line::Entry(r)) => assert!(matches!(r.kind, Kind::SessionInfo { .. })),
            _ => panic!("a session_info line is an entry record"),
        }
    }

    #[test]
    fn the_first_header_of_a_file_is_its_header_and_a_later_one_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let second = HEADER.replace("\"s1\"", "\"s2\"");
        fs::write(&path, format!("{HEADER}\n{second}\n")).unwrap();
        let found = scan(&path, 0).unwrap();
        assert_eq!(found.header.unwrap().id, "s1");
    }
}
