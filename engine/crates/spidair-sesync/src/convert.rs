//! Converting what sesync indexes into spidair's session file, so an imported session resumes like any other.
//!
//! sesync's journal is Pi's session shape: a `session` header line and one tree entry per line. The pi-shaped tools
//! (`spidair`, `pi`, `omp`) write that shape too; `omp` adds a `title` line before the header and `claude` writes its
//! own transcript. [`convert`] normalises any of them into what [`spidair_session`] opens: the header first, then the
//! entries with the ids, parent ids and timestamps every message needs (a journal's messages may carry less than a
//! spidair file does — no `usage`, no `stopReason`, no message timestamp). Every message is validated against
//! [`spidair_types::Message`] before it is written, so a foreign file that cannot be resumed says which line.
//!
//! Nothing here reads or writes a file: [`convert`] takes the text and gives back the body and the header facts; the
//! host writes it into the store (see `resume_host` in the `spidair` crate).

use serde_json::{Map, Value};
use spidair_types::Message;
use spidair_types::ids::parse_iso_timestamp;

/// Entry types the Pi-shaped tools write that pass through as they are (they carry their own fields).
const PASS_THROUGH: [&str; 8] = [
    "model_change",
    "thinking_level_change",
    "session_info",
    "compaction",
    "context_edit",
    "branch_summary",
    "custom",
    "custom_message",
];

/// A converted session, ready for spidair's store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The session id (the journal's, so a second import of the same session is recognised).
    pub id: String,
    /// The session's start, ISO 8601 (the header's).
    pub timestamp: String,
    /// The folder the session ran in (empty when the file does not say).
    pub cwd: String,
    /// The session file's text: the header line, then one JSON entry per line.
    pub body: String,
    /// Message entries in the body.
    pub messages: usize,
}

/// The tools whose session files [`convert`] reads: Pi-shaped ones and Claude Code's transcript. Others (`opencode`, a
/// database; `antigravity`, a `.db` file) cannot be brought over.
pub const TOOLS: &[&str] = &["spidair", "pi", "omp", "journal", "claude"];

/// Converts the session `text` of `tool` into spidair's format. `tool` is sesync's `fmt`: `spidair`, `pi`, `omp` and
/// `journal` are Pi-shaped; `claude` is `Claude Code`'s transcript. `OpenCode` keeps its sessions in a database, so its
/// rows have no file to convert.
pub fn convert(tool: &str, text: &str) -> Result<Imported, String> {
    match tool {
        "claude" => from_claude(text),
        "opencode" => Err(
            "OpenCode keeps this session in its database, not in a file sesync can hand over: \
                           pick it from OpenCode with /import instead"
                .to_owned(),
        ),
        _ => from_pi(text),
    }
}

/// A Pi-shaped session (`spidair`, `pi`, `omp`, a sesync journal): the header, then the entries with what spidair
/// needs filled in.
fn from_pi(text: &str) -> Result<Imported, String> {
    let header = pi_header(text).ok_or_else(|| "not a session: no `session` header line".to_owned())?;
    let mut entries: Vec<Value> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let Some(value) = parse(line) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message" => entries.push(message_entry(&value, i + 1)?),
            kind if PASS_THROUGH.contains(&kind) && value.get("id").is_some() => entries.push(value),
            _ => {}
        }
    }
    finish(header, entries)
}

/// The first `session` line of a Pi-shaped file, as an object.
fn pi_header(text: &str) -> Option<Map<String, Value>> {
    text.lines()
        .filter_map(parse)
        .find(|v| v.get("type").and_then(Value::as_str) == Some("session"))
        .and_then(|v| v.as_object().cloned())
}

/// A Claude Code transcript: `type` `user`/`assistant` lines with an Anthropic `message`. Only the main chain is
/// kept (a sidechain is a subagent's turn), and only text and image blocks: a tool call has no result here.
fn from_claude(text: &str) -> Result<Imported, String> {
    let mut header: Option<Map<String, Value>> = None;
    let mut entries: Vec<Value> = Vec::new();
    let mut next = 0_usize;
    for line in text.lines() {
        let Some(value) = parse(line) else {
            continue;
        };
        let Some(object) = value.as_object() else {
            continue;
        };
        if object.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if object.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if header.is_none() {
            header = object.get("sessionId").and_then(Value::as_str).map(|id| {
                let mut header = Map::new();
                header.insert("type".into(), "session".into());
                header.insert("version".into(), 3.into());
                header.insert("id".into(), id.into());
                header.insert(
                    "timestamp".into(),
                    object
                        .get("timestamp")
                        .cloned()
                        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into()),
                );
                header.insert(
                    "cwd".into(),
                    object.get("cwd").cloned().unwrap_or_else(|| String::new().into()),
                );
                header
            });
        }
        let role = object
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
        let kept = role.and_then(|role| claude_message(object, role));
        if let Some(message) = kept {
            entries.push(assistant_or_user(object, message, &mut next));
        }
    }
    let header = header.ok_or_else(|| "not a Claude transcript: no `sessionId` line".to_owned())?;
    finish(header, entries)
}

/// The `message` of one Claude line, reduced to what spidair's messages hold: text and image blocks (and a plain
/// string). `None` when nothing is left.
fn claude_message(object: &Map<String, Value>, role: &str) -> Option<Map<String, Value>> {
    let message = object.get("message")?.as_object()?;
    let content = message.get("content")?;
    let mut out = Map::new();
    out.insert("role".into(), role.into());
    if let Some(text) = content.as_str() {
        out.insert("content".into(), vec![text_block(text)].into());
        return Some(out);
    }
    let blocks: Vec<Value> = content.as_array()?.iter().filter_map(text_or_image).collect();
    if blocks.is_empty() && role == "user" {
        return None;
    }
    out.insert("content".into(), blocks.into());
    if let Some(model) = message.get("model").cloned() {
        out.insert("model".into(), model);
    }
    Some(out)
}

/// A text or image block of a Claude message, as spidair holds it. Tool calls and thinking are dropped.
fn text_or_image(block: &Value) -> Option<Value> {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => block.get("text").and_then(Value::as_str).map(text_block),
        Some("image") => {
            let source = block.get("source")?;
            let data = source.get("data")?.as_str()?;
            let mime = source.get("media_type").and_then(Value::as_str).unwrap_or("image/png");
            Some(serde_json::json!({"type": "image", "data": data, "mimeType": mime}))
        }
        _ => None,
    }
}

/// A text block.
fn text_block(text: &str) -> Value {
    serde_json::json!({"type": "text", "text": text})
}

/// One Claude message as a session entry, with the timestamp its `message` needs.
fn assistant_or_user(object: &Map<String, Value>, mut message: Map<String, Value>, index: &mut usize) -> Value {
    let stamp = object.get("timestamp").and_then(Value::as_str);
    let ms = stamp.and_then(parse_iso_timestamp);
    if let Some(ms) = ms {
        message.entry("timestamp").or_insert_with(|| ms.into());
    }
    let id = object
        .get("uuid")
        .and_then(Value::as_str)
        .map_or_else(|| format!("c{index:04}"), str::to_owned);
    *index += 1;
    let mut entry = Map::new();
    entry.insert("type".into(), "message".into());
    entry.insert("id".into(), id.into());
    entry.insert(
        "timestamp".into(),
        stamp.unwrap_or("1970-01-01T00:00:00.000Z").to_owned().into(),
    );
    entry.insert("message".into(), Value::Object(message));
    Value::Object(entry)
}

/// A `message` line: its message filled in for spidair and linked to the entry before it.
fn message_entry(value: &Value, line: usize) -> Result<Value, String> {
    let mut entry = value.as_object().cloned().unwrap_or_default();
    let missing = || format!("line {line}: a message with no `message` object");
    if entry.get("message").and_then(Value::as_object).is_none() {
        return Err(missing());
    }
    entry.entry("id").or_insert_with(|| format!("m{line:04}").into());
    let ts = entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_iso_timestamp);
    let message = entry
        .get_mut("message")
        .and_then(Value::as_object_mut)
        .ok_or_else(missing)?;
    fill_message(message, ts);
    validate(message, line)?;
    Ok(Value::Object(entry))
}

/// The `customType` of an omp `developer` message once imported (see [`fill_message`]).
pub const DEVELOPER_TYPE: &str = "omp_developer";

/// Fills in what a journal message may leave out and a spidair message needs, by role.
fn fill_message(message: &mut Map<String, Value>, ts: Option<u64>) {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    match role.as_str() {
        "assistant" => {
            for key in ["api", "provider", "model"] {
                message.entry(key).or_insert_with(|| String::new().into());
            }
            message.entry("stopReason").or_insert_with(|| "stop".into());
            if let Some(usage) = message.get_mut("usage").and_then(Value::as_object_mut) {
                fill_usage(usage);
            }
        }
        "toolResult" => {
            message.entry("toolCallId").or_insert_with(|| String::new().into());
            message.entry("toolName").or_insert_with(|| String::new().into());
            message.entry("content").or_insert_with(|| Value::Array(Vec::new()));
        }
        // omp's mid-conversation reminders (`<system-reminder>`, a todo nudge, a continue notice). spidair has no
        // `developer` role; a `custom` message reaches the model as a user turn in the same place, as omp sends it. A
        // `system` message would be folded into the system prompt instead, out of order.
        "developer" => {
            message.insert("role".into(), "custom".into());
            message.insert("customType".into(), DEVELOPER_TYPE.into());
            message.entry("display").or_insert(false.into());
            message.entry("content").or_insert_with(|| Value::Array(Vec::new()));
        }
        _ => {}
    }
    // Every message spidair holds carries a timestamp; a journal line may have none (unix time 0 then).
    message.entry("timestamp").or_insert_with(|| ts.unwrap_or(0).into());
}

/// The token counts a usage object must have (a journal's may hold only `input` and `output`).
fn fill_usage(usage: &mut Map<String, Value>) {
    for key in ["input", "output", "cacheRead", "cacheWrite"] {
        usage.entry(key).or_insert_with(|| 0.into());
    }
    if !usage.contains_key("totalTokens") {
        let sum: u64 = ["input", "output", "cacheRead", "cacheWrite"]
            .iter()
            .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
            .sum();
        usage.insert("totalTokens".into(), sum.into());
    }
}

/// Checks the message against spidair's own type, so a resume reads it.
fn validate(message: &Map<String, Value>, line: usize) -> Result<(), String> {
    let value = Value::Object(message.clone());
    match serde_json::from_value::<Message>(value) {
        Ok(Message::Other(_)) => Err(format!("line {line}: a message spidair cannot hold (which role?)")),
        Ok(_) => Ok(()),
        Err(e) => Err(format!(
            "line {line}: {}",
            e.to_string().lines().next().unwrap_or_default()
        )),
    }
}

/// Parses one line; blank and broken lines are skipped (a journal may hold a comment line).
fn parse(line: &str) -> Option<Value> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str(line).ok()
}

/// The converted file: the header (id, version, timestamp, cwd) and the linked entries.
fn finish(mut header: Map<String, Value>, mut entries: Vec<Value>) -> Result<Imported, String> {
    let id = header
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "not a session: the header has no id".to_owned())?
        .to_owned();
    let timestamp = header
        .get("timestamp")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .unwrap_or("1970-01-01T00:00:00.000Z")
        .to_owned();
    let cwd = header.get("cwd").and_then(Value::as_str).unwrap_or_default().to_owned();
    header.insert("type".into(), "session".into());
    header.insert("version".into(), 3.into());
    header.insert("id".into(), id.clone().into());
    header.insert("timestamp".into(), timestamp.clone().into());
    header.insert("cwd".into(), cwd.clone().into());
    link(&mut entries);
    let mut body = String::new();
    body.push_str(&Value::Object(header).to_string());
    body.push('\n');
    for entry in &entries {
        body.push_str(&entry.to_string());
        body.push('\n');
    }
    Ok(Imported {
        id,
        timestamp,
        cwd,
        messages: entries
            .iter()
            .filter(|e| e.get("type").and_then(Value::as_str) == Some("message"))
            .count(),
        body,
    })
}

/// Gives every entry a parent (the one before it) when it has none, so the file is one chain from its root.
fn link(entries: &mut [Value]) {
    let mut previous: Option<String> = None;
    for entry in entries.iter_mut() {
        let Some(object) = entry.as_object_mut() else {
            continue;
        };
        if object.get("id").is_none() {
            continue;
        }
        let id = object.get("id").and_then(Value::as_str).map(str::to_owned);
        if object.get("parentId").is_none() {
            object.insert("parentId".into(), previous.clone().map_or(Value::Null, Value::String));
        }
        previous = id;
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// A sesync journal fixture, made by `sesync-conv from-claude` from `claude-transcript.jsonl`.
    const JOURNAL: &str = include_str!("../tests/fixtures/sesync-journal.jsonl");
    /// The Claude Code transcript the journal was made from.
    const CLAUDE: &str = include_str!("../tests/fixtures/claude-transcript.jsonl");

    /// The text of one message of the context.
    fn text(message: &Message) -> String {
        match message {
            Message::User(user) => user.content.text(),
            Message::Assistant(assistant) => assistant.text(),
            _ => String::new(),
        }
    }

    /// Writes `imported` into `dir` and opens it with the crate spidair resumes with.
    fn resume(imported: &Imported, dir: &Path) -> spidair_session::Session {
        use std::io::Write;
        let path = dir.join(format!("{}.jsonl", imported.id));
        let mut file = std::fs::File::create(&path).expect("create");
        file.write_all(imported.body.as_bytes()).expect("write");
        file.sync_all().expect("sync");
        spidair_session::Session::open(&path).expect("a session spidair opens")
    }

    #[test]
    fn a_sesync_journal_becomes_a_session_spidair_resumes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("spidair", JOURNAL).expect("converted");
        assert_eq!(imported.id, "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
        assert_eq!(imported.cwd, "/home/me/proj");
        assert_eq!(imported.timestamp, "2026-11-20T10:00:00.000Z");
        assert_eq!(imported.messages, 4);
        let session = resume(&imported, dir.path());
        let context = session.build_context().expect("a context");
        assert_eq!(context.messages.len(), 4, "{:?}", context.messages);
        assert_eq!(text(&context.messages[0]), "fix the parser please");
        assert_eq!(text(&context.messages[3]), "All green.");
        let model = context.model.as_ref().expect("the journal's model");
        assert_eq!(
            (model.model_id.as_str(), model.provider.as_str()),
            ("claude-sonnet-4-20250514", "")
        );
    }

    #[test]
    fn a_claude_transcript_becomes_the_same_conversation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("claude", CLAUDE).expect("converted");
        assert_eq!(imported.id, "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee");
        assert_eq!(imported.messages, 4);
        let context = resume(&imported, dir.path()).build_context().expect("a context");
        assert_eq!(context.messages.len(), 4);
        assert_eq!(context.messages.first().map(text), Some("fix the parser please".into()));
    }

    #[test]
    fn the_entry_ids_and_parents_form_one_chain() {
        let imported = convert("spidair", JOURNAL).expect("converted");
        let entries: Vec<Value> = imported
            .body
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str(l).expect("an object"))
            .collect();
        let ids: Vec<&str> = entries
            .iter()
            .filter_map(|e| e.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(ids.len(), 4);
        let parents: Vec<Value> = entries
            .iter()
            .map(|e| e.get("parentId").cloned().unwrap_or(Value::Null))
            .collect();
        assert_eq!(parents[0], Value::Null);
        for (i, parent) in parents.iter().enumerate().skip(1) {
            assert_eq!(parent.as_str(), Some(ids[i - 1]), "entry {i}");
        }
    }

    #[test]
    fn an_omp_title_line_before_the_header_is_dropped() {
        let omp = format!("{{\"type\":\"title\",\"v\":1,\"title\":\"Recover history\"}}\n{JOURNAL}");
        let imported = convert("omp", &omp).expect("converted");
        assert_eq!(imported.messages, 4);
        assert_eq!(imported.body.lines().count(), 5);
        assert!(
            imported
                .body
                .lines()
                .nth(1)
                .is_some_and(|l| l.contains("\"type\":\"message\""))
        );
    }

    #[test]
    fn a_missing_usage_is_left_out_and_a_partial_one_filled() {
        let text = concat!(
            "{\"type\":\"session\",\"id\":\"s1\",\"cwd\":\"/w\"}\n",
            "{\"type\":\"message\",\"id\":\"a\",\"message\":{\"role\":\"assistant\",\"content\":[],\"usage\":{\"input\":7,\"output\":3}}}\n"
        );
        let imported = convert("journal", text).expect("converted");
        let line: Value = serde_json::from_str(imported.body.lines().nth(1).expect("a line")).expect("json");
        assert_eq!(line["message"]["usage"]["totalTokens"], 10);
        assert_eq!(line["message"]["stopReason"], "stop");
    }

    #[test]
    fn an_omp_developer_message_comes_over_as_a_custom_message_the_model_reads_in_place() {
        let text = concat!(
            "{\"type\":\"session\",\"id\":\"s1\",\"cwd\":\"/w\"}\n",
            "{\"type\":\"message\",\"id\":\"u\",\"timestamp\":\"2026-10-13T13:25:03.049Z\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
            "{\"type\":\"message\",\"id\":\"d\",\"parentId\":\"u\",\"timestamp\":\"2026-10-13T13:25:04.049Z\",\"message\":{\"role\":\"developer\",\"content\":[{\"type\":\"text\",\"text\":\"<system-reminder>todo left</system-reminder>\"}],\"attribution\":\"agent\",\"synthetic\":true,\"timestamp\":1792000000000}}\n"
        );
        let imported = convert("omp", text).expect("an omp session with a developer message converts");
        let line: Value =
            serde_json::from_str(imported.body.lines().nth(2).expect("the developer line")).expect("json");
        let message: Message = serde_json::from_value(line["message"].clone()).expect("a spidair message");
        let Message::Custom(custom) = &message else {
            panic!("a custom message: {message:?}");
        };
        assert_eq!(custom.custom_type, DEVELOPER_TYPE);
        assert!(!custom.display);
        let llm = message.to_llm().expect("sent to the model");
        let Message::User(user) = &llm else {
            panic!("it reaches the model as a user turn, where omp put it: {llm:?}");
        };
        assert!(user.content.text().contains("todo left"));
    }

    #[test]
    fn what_cannot_be_imported_says_why() {
        assert!(
            convert("opencode", "")
                .expect_err("opencode has no file")
                .contains("database")
        );
        assert_eq!(
            convert("spidair", "{\"type\":\"message\",\"id\":\"a\"}\n").expect_err("no header"),
            "not a session: no `session` header line"
        );
        let bad = "{\"type\":\"session\",\"id\":\"s1\"}\n{\"type\":\"message\",\"id\":\"a\",\"message\":{\"role\":\"user\"}}\n";
        let error = convert("spidair", bad).expect_err("no content");
        assert!(error.starts_with("line 2: "), "{error}");
    }

    #[test]
    fn a_session_with_no_id_is_refused() {
        let text = "{\"type\":\"session\",\"cwd\":\"/w\"}\n";
        assert_eq!(
            convert("pi", text).expect_err("no id"),
            "not a session: the header has no id"
        );
    }
}
