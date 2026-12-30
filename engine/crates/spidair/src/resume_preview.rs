//! The `/resume` panel's preview read: the newest messages of the highlighted session, read from the tail of its file (a
//! sesync row: from its converted copy) on a thread of its own, so typing never waits for it.
//!
//! The tail is read with the welcome screen's reader ([`scan_back`]), within its budget and only until [`SHOWN`]
//! messages are found. A fast run through the list asks for many rows: each read waits [`DEBOUNCE`] and runs only when
//! its row is still the newest one asked for, so the rows the cursor passed are not read.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;
use spidair_tui::app::UiRequest;
use spidair_tui::overlay::resume_preview::{PreviewBody, PreviewEntry};
use spidair_types::ids::iso_timestamp;
use tokio::sync::mpsc::UnboundedSender;

use crate::welcome_recent::{contains, scan_back};

/// The newest row the panel asked for: the one read that still runs.
static NEWEST: Mutex<Option<PathBuf>> = Mutex::new(None);

/// How long the cursor must rest on a row before the row is read.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// The messages a preview keeps (its lines, as the panel draws them).
const SHOWN: usize = 40;

/// The line marker of a message entry.
const MESSAGE: &[u8] = b"\"type\":\"message\"";

/// Asks for the preview of `path` (`tool` for a sesync row) and answers `ui` with [`UiRequest::SetResumePreview`]. The
/// request becomes the newest one at once, so the read it starts runs only if the cursor is still on its row then.
pub(crate) fn spawn(path: PathBuf, tool: Option<String>, ui: UnboundedSender<UiRequest>) {
    if let Ok(mut newest) = NEWEST.lock() {
        *newest = Some(path.clone());
    }
    thread::Builder::new()
        .name("spidair-resume-preview".into())
        .spawn(move || {
            thread::sleep(DEBOUNCE);
            if !is_newest(&path) {
                return;
            }
            let result = match &tool {
                Some(tool) => read_sesync(&path, tool),
                None => read_session(&path),
            };
            ui.send(UiRequest::SetResumePreview { path, result }).ok();
        })
        .ok();
}

/// Whether `path` is the newest request (a poisoned lock counts as not).
fn is_newest(path: &Path) -> bool {
    NEWEST.lock().is_ok_and(|newest| newest.as_deref() == Some(path))
}

/// The preview of a session of this store: the newest messages from the tail of its file, its start (the header's) and
/// the file's last change.
pub(crate) fn read_session(path: &Path) -> Result<PreviewBody, String> {
    let describe = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = File::open(path).map_err(describe)?;
    let size = file.metadata().map_err(describe)?.len();
    let mut tail = Tail::default();
    scan_back(&mut file, size, 0, |line| {
        tail.line(line);
        tail.full()
    })
    .map_err(describe)?;
    let created = first_line_timestamp(path).map_err(describe)?;
    Ok(tail.into_body(created, changed_stamp(path), None))
}

/// The preview of a sesync row: its file converted in memory, the newest messages of the converted copy, which also
/// counts its messages.
pub(crate) fn read_sesync(path: &Path, tool: &str) -> Result<PreviewBody, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let imported = spidair_sesync::convert::convert_session(tool, &text, path)?;
    let mut tail = Tail::default();
    for line in imported.body.as_bytes().rsplit(|b| *b == b'\n') {
        tail.line(line);
        if tail.full() {
            break;
        }
    }
    let messages = u64::try_from(imported.messages).unwrap_or(u64::MAX);
    Ok(tail.into_body(stamp(&imported.timestamp), changed_stamp(path), Some(messages)))
}

/// The newest messages seen so far (newest first, each message's lines reversed so the whole list reads back to front),
/// and the model of the newest answer.
#[derive(Default)]
struct Tail {
    newest_first: Vec<PreviewEntry>,
    model: Option<String>,
}

impl Tail {
    /// One line of a session file, newest first.
    fn line(&mut self, line: &[u8]) {
        if !contains(line, MESSAGE) {
            return;
        }
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let role = value.pointer("/message/role").and_then(Value::as_str);
        if self.model.is_none() && role == Some("assistant") {
            let model = value
                .pointer("/message/model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.model = Some(model.to_owned());
        }
        for entry in message_entries(&value, role).into_iter().rev() {
            self.newest_first.push(entry);
        }
    }

    /// Whether the tail holds as many messages as the preview keeps.
    fn full(&self) -> bool {
        self.newest_first.len() >= SHOWN
    }

    /// The preview: the newest [`SHOWN`] lines, oldest first.
    fn into_body(mut self, created: String, updated: String, messages: Option<u64>) -> PreviewBody {
        self.newest_first.truncate(SHOWN);
        self.newest_first.reverse();
        PreviewBody {
            model: self.model.unwrap_or_default(),
            created,
            updated,
            messages,
            lines: self.newest_first,
        }
    }
}

/// The lines of one message, in the order they were written: the user's text, or the assistant's text and its tool
/// calls, one line each.
fn message_entries(value: &Value, role: Option<&str>) -> Vec<PreviewEntry> {
    let Some(content) = value.pointer("/message/content") else {
        return Vec::new();
    };
    match role {
        Some("user") => text_of(content).map(PreviewEntry::User).into_iter().collect(),
        Some("assistant") => match content {
            Value::String(_) => text_of(content).map(PreviewEntry::Assistant).into_iter().collect(),
            Value::Array(blocks) => blocks.iter().filter_map(assistant_block).collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// One assistant block as a preview line: its text, or a tool call as its name and what it was called with.
fn assistant_block(block: &Value) -> Option<PreviewEntry> {
    match block.get("type").and_then(Value::as_str)? {
        "text" => collapse(block.get("text").and_then(Value::as_str)?).map(PreviewEntry::Assistant),
        "toolCall" => Some(PreviewEntry::Tool {
            name: block.get("name").and_then(Value::as_str).unwrap_or("tool").to_owned(),
            summary: tool_summary(block.get("arguments")),
        }),
        _ => None,
    }
}

/// The text of a message's content: a string, or its text blocks joined by spaces.
fn text_of(content: &Value) -> Option<String> {
    let raw = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    // The files the engine put behind the first prompt, and the voice note in front of spoken words, are not what was said.
    let brief_off = spidair_compact::without_brief(&raw);
    collapse(spidair_types::without_voice_note(&brief_off))
}

/// What a tool call was called with: its command or path, else the first string argument.
fn tool_summary(arguments: Option<&Value>) -> String {
    const SAYS_WHAT: [&str; 6] = ["command", "path", "file_path", "pattern", "query", "url"];
    let Some(arguments) = arguments else {
        return String::new();
    };
    let text = SAYS_WHAT
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str))
        .or_else(|| arguments.as_object().and_then(|o| o.values().find_map(Value::as_str)));
    text.and_then(collapse).unwrap_or_default()
}

/// The text with its whitespace runs made single spaces, or `None` when nothing is left.
fn collapse(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// The session header's `timestamp`, as `YYYY-MM-DD HH:MM`.
fn first_line_timestamp(path: &Path) -> std::io::Result<String> {
    let mut line = Vec::new();
    BufReader::new(File::open(path)?).read_until(b'\n', &mut line)?;
    let timestamp = serde_json::from_slice::<Value>(&line)
        .ok()
        .and_then(|v| v.get("timestamp").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    Ok(stamp(&timestamp))
}

/// When the file last changed, as `YYYY-MM-DD HH:MM` (empty when the system cannot say).
fn changed_stamp(path: &Path) -> String {
    let changed = fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| u64::try_from(since.as_millis()).ok());
    changed.map_or_else(String::new, |ms| stamp(&iso_timestamp(ms)))
}

/// An ISO 8601 timestamp as `YYYY-MM-DD HH:MM` (the first sixteen characters, the `T` made a space).
fn stamp(iso: &str) -> String {
    iso.get(..16).map(|s| s.replace('T', " ")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session file: its header, then the messages in `lines` (each one entry's JSON, without the newline).
    fn session_file(dir: &Path, lines: &[String]) -> PathBuf {
        fs::create_dir_all(dir).expect("dir");
        let mut text = String::from(
            "{\"type\":\"session\",\"version\":3,\"id\":\"s-1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/work/proj\"}\n",
        );
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        let path = dir.join("2026-11-20T10-00-00-000Z_s-1.jsonl");
        fs::write(&path, text).expect("session file");
        path
    }

    fn user(id: &str, text: &str) -> String {
        format!(
            "{{\"type\":\"message\",\"id\":\"{id}\",\"parentId\":null,\"timestamp\":\"2026-11-20T10:00:00.000Z\",\
             \"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}],\"timestamp\":1}}}}"
        )
    }

    #[test]
    fn the_tail_reads_the_newest_messages_oldest_first_with_each_tool_call_on_a_line() {
        let dir = tempfile::tempdir().expect("dir");
        let path = session_file(
            dir.path(),
            &[
                user("u1", "first   question"),
                "{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"timestamp\":\"2026-11-20T10:00:05.000Z\",\
                 \"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"looking\"},\
                 {\"type\":\"toolCall\",\"id\":\"t1\",\"name\":\"bash\",\"arguments\":{\"command\":\"cargo test -p x\"}}],\
                 \"api\":\"a\",\"provider\":\"anthropic\",\"model\":\"claude-sonnet-4\",\"stopReason\":\"toolUse\",\"timestamp\":2}}"
                    .to_owned(),
                user("u2", "second"),
                "{\"type\":\"message\",\"id\":\"a2\",\"parentId\":\"u2\",\"timestamp\":\"2026-11-20T10:01:00.000Z\",\
                 \"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}],\
                 \"api\":\"a\",\"provider\":\"anthropic\",\"model\":\"claude-opus-4\",\"stopReason\":\"stop\",\"timestamp\":3}}"
                    .to_owned(),
            ],
        );
        let body = read_session(&path).expect("read");
        assert_eq!(
            body.lines,
            vec![
                PreviewEntry::User("first question".into()),
                PreviewEntry::Assistant("looking".into()),
                PreviewEntry::Tool {
                    name: "bash".into(),
                    summary: "cargo test -p x".into(),
                },
                PreviewEntry::User("second".into()),
                PreviewEntry::Assistant("done".into()),
            ]
        );
        assert_eq!(body.model, "claude-opus-4", "the newest answer's model");
        assert_eq!(body.created, "2026-11-20 10:00");
        assert!(!body.updated.is_empty(), "the file's last change");
        assert_eq!(body.messages, None, "the row's own count stands for this store");
    }

    #[test]
    fn the_files_sent_with_a_message_are_not_in_its_preview() {
        let content = serde_json::json!([{"type": "text", "text": "fix the pool\n\n<workspace>\nREADME.md: hello\n</workspace>"}]);
        assert_eq!(text_of(&content).as_deref(), Some("fix the pool"));
    }

    #[test]
    fn the_preview_keeps_only_the_newest_messages() {
        let dir = tempfile::tempdir().expect("dir");
        let lines: Vec<String> = (0..60).map(|i| user(&format!("u{i}"), &format!("m{i}"))).collect();
        let path = session_file(dir.path(), &lines);
        let body = read_session(&path).expect("read");
        assert_eq!(body.lines.len(), SHOWN);
        assert_eq!(body.lines.first(), Some(&PreviewEntry::User("m20".into())));
        assert_eq!(body.lines.last(), Some(&PreviewEntry::User("m59".into())));
    }

    #[test]
    fn only_the_newest_request_is_read_once_the_cursor_rests() {
        let dir = tempfile::tempdir().expect("dir");
        let header = "{\"type\":\"session\",\"version\":3,\"id\":\"s\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/w\"}\n";
        let first = dir.path().join("first.jsonl");
        let second = dir.path().join("second.jsonl");
        fs::write(&first, header).expect("first");
        fs::write(&second, header).expect("second");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        spawn(first, None, tx.clone());
        spawn(second.clone(), None, tx);
        // The newest row's read answers once its debounce has run; a loaded runner (CI's Windows partitions) can take
        // longer than a fixed sleep, so wait for the answer up to a deadline, then give the skipped row its debounce.
        let answers = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>| -> Vec<PathBuf> {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|answer| match answer {
                    UiRequest::SetResumePreview { path, .. } => Some(path),
                    _ => None,
                })
                .collect()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut answered = Vec::new();
        while answered.is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(DEBOUNCE);
            answered.extend(answers(&mut rx));
        }
        thread::sleep(DEBOUNCE * 4);
        answered.extend(answers(&mut rx));
        assert_eq!(answered, vec![second]);
    }

    #[test]
    fn a_missing_file_is_an_error_the_panel_shows() {
        let dir = tempfile::tempdir().expect("dir");
        let err = read_session(&dir.path().join("gone.jsonl")).expect_err("missing");
        assert!(err.contains("gone.jsonl"), "{err}");
    }

    #[test]
    fn a_spoken_message_shows_its_words_without_the_voice_note() {
        let note = format!("{}\n\n[voice] check the pods", spidair_types::VOICE_NOTE);
        let value = serde_json::json!({"message": {"role": "user", "content": [{"type": "text", "text": note}]}});
        let entries = message_entries(&value, Some("user"));
        assert_eq!(entries, vec![PreviewEntry::User("[voice] check the pods".to_owned())]);
    }
}
