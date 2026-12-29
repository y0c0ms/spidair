//! Converting what sesync indexes into spidair's session file, so an imported session resumes like any other.
//!
//! sesync's journal is Pi's session shape: a `session` header line and one tree entry per line. The pi-shaped tools
//! (`spidair`, `pi`, `omp`) write that shape too; `omp` adds a `title` line before the header and `claude` writes its
//! own transcript. [`convert`] normalises any of them into what `spidair_session` opens: the header first, then the
//! entries with the ids, parent ids and timestamps every message needs (a journal's messages may carry less than a
//! spidair file does — no `usage`, no `stopReason`, no message timestamp). Every message is validated against
//! [`spidair_types::Message`] before it is written, so a foreign file that cannot be resumed says which line.
//!
//! Nothing here reads or writes a file: [`convert`] takes the text and gives back the body and the header facts; the
//! host writes it into the store (see `resume_host` in the `spidair` crate).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use spidair_types::ids::parse_iso_timestamp;
use spidair_types::{IMPORTED_FROM, Message, mend_surrogates};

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

/// Message roles spidair can hold (see [`fill_message`] for the ones it converts).
const KNOWN_ROLES: [&str; 10] = [
    "user",
    "assistant",
    "toolResult",
    "system",
    "bashExecution",
    "custom",
    "branchSummary",
    "compactionSummary",
    "developer",
    "fileMention",
];

/// The text that opens a tool result whose call is not in the session (it reads as user text, see [`pair`]).
const ORPHAN_RESULT: &str = "A tool result whose call is not in this session:";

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
    /// Messages of a role spidair does not know: they are not in the body.
    pub left_out: usize,
}

/// The tools whose session files [`convert`] reads: Pi-shaped ones and Claude Code's transcript. Others (`opencode`, a
/// database; `antigravity`, a `.db` file) cannot be brought over.
pub const TOOLS: &[&str] = &["spidair", "pi", "omp", "journal", "claude"];

/// Converts the session `text` of `tool` into spidair's format. `tool` is sesync's `fmt`: `spidair`, `pi`, `omp` and
/// `journal` are Pi-shaped; `claude` is `Claude Code`'s transcript. `OpenCode` keeps its sessions in a database, so its
/// rows have no file to convert. Image blobs are not read: see [`convert_session`].
pub fn convert(tool: &str, text: &str) -> Result<Imported, String> {
    convert_with(tool, text, None)
}

/// [`convert`] for the session file `source`: an omp session's image blobs (`blob:sha256:<hash>`) are read from the
/// blob store of its omp agent folder (see [`omp_blob_dir`]).
pub fn convert_session(tool: &str, text: &str, source: &Path) -> Result<Imported, String> {
    convert_with(tool, text, omp_blob_dir(source).as_deref())
}

fn convert_with(tool: &str, text: &str, blobs: Option<&Path>) -> Result<Imported, String> {
    // A byte order mark (Windows editors, PowerShell) is not JSON: the header line would not parse without this.
    let text = text.trim_start_matches('\u{feff}');
    match tool {
        "claude" => from_claude(text),
        "opencode" => Err(
            "OpenCode keeps this session in its database, not in a file sesync can hand over: \
                           pick it from OpenCode with /import instead"
                .to_owned(),
        ),
        _ => from_pi(tool, text, blobs),
    }
}

/// The blob store of the omp session file `source`: the `blobs` folder beside its `sessions` folder (for
/// `~/.omp/agent/sessions/<folder>/<file>`, `~/.omp/agent/blobs`).
pub fn omp_blob_dir(source: &Path) -> Option<PathBuf> {
    let sessions = source
        .ancestors()
        .find(|dir| dir.file_name().and_then(|name| name.to_str()) == Some("sessions"))?;
    Some(sessions.parent()?.join("blobs"))
}

/// A Pi-shaped session (`spidair`, `pi`, `omp`, a sesync journal): the header, then the entries with what spidair
/// needs filled in. An entry this drops (omp's `model_usage`, `mode_change`, ...) is bypassed: its children hang off
/// its own parent instead (see [`reparent`]).
fn from_pi(tool: &str, text: &str, blobs: Option<&Path>) -> Result<Imported, String> {
    let header = pi_header(text).ok_or_else(|| "not a session: no `session` header line".to_owned())?;
    let mut entries: Vec<Value> = Vec::new();
    let mut dropped: HashMap<String, Option<String>> = HashMap::new();
    let mut left_out = 0;
    for (i, line) in text.lines().enumerate() {
        let Some(value) = parse(line) else {
            continue;
        };
        if let Some(role) = value.pointer("/message/role").and_then(Value::as_str)
            && !KNOWN_ROLES.contains(&role)
        {
            left_out += 1;
            if let Some(id) = value.get("id").and_then(Value::as_str) {
                let parent = value.get("parentId").and_then(Value::as_str).map(str::to_owned);
                dropped.insert(id.to_owned(), parent);
            }
            continue;
        }
        match value.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message" => entries.push(message_entry(&value, i + 1, tool, blobs)?),
            kind if PASS_THROUGH.contains(&kind) && value.get("id").is_some() => entries.push(value),
            _ => {
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    let parent = value.get("parentId").and_then(Value::as_str).map(str::to_owned);
                    dropped.insert(id.to_owned(), parent);
                }
            }
        }
    }
    reparent(&mut entries, &dropped);
    let imported = finish(header, entries, tool)?;
    Ok(Imported { left_out, ..imported })
}

/// Points each kept entry past the entries the import dropped: a parent that was dropped is replaced by that entry's
/// own parent, and so on up to a kept entry or the root. Without this the children of a dropped entry are orphans: a
/// resume walks up from the leaf and stops at the missing id. A parent the source does not hold at all is left as it
/// is.
fn reparent(entries: &mut [Value], dropped: &HashMap<String, Option<String>>) {
    let kept: HashSet<String> = entries
        .iter()
        .filter_map(|e| e.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for entry in entries.iter_mut() {
        let Some(parent) = entry.get("parentId").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let nearest = nearest_kept(&parent, &kept, dropped);
        if let Some(object) = entry.as_object_mut() {
            object.insert("parentId".into(), nearest.map_or(Value::Null, Value::String));
        }
    }
}

/// The nearest entry at or above `parent` that is kept; `None` when the dropped entries above `parent` reach the root
/// (or loop back on themselves).
fn nearest_kept(parent: &str, kept: &HashSet<String>, dropped: &HashMap<String, Option<String>>) -> Option<String> {
    let mut cur = parent.to_owned();
    let mut seen = HashSet::new();
    loop {
        if kept.contains(&cur) {
            return Some(cur);
        }
        let Some(up) = dropped.get(&cur) else {
            return Some(cur);
        };
        if !seen.insert(cur.clone()) {
            return None;
        }
        cur = up.clone()?;
    }
}

/// The first `session` line of a Pi-shaped file, as an object.
fn pi_header(text: &str) -> Option<Map<String, Value>> {
    text.lines()
        .filter_map(parse)
        .find(|v| v.get("type").and_then(Value::as_str) == Some("session"))
        .and_then(|v| v.as_object().cloned())
}

/// A Claude Code transcript: `type` `user`/`assistant` lines with an Anthropic `message`. Only the main chain is kept (a
/// sidechain is a subagent's turn); the blocks of each message are read by [`Transcript`].
fn from_claude(text: &str) -> Result<Imported, String> {
    let mut id: Option<String> = None;
    let mut timestamp: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut transcript = Transcript::default();
    for line in text.lines() {
        let Some(object) = parse(line).and_then(|v| v.as_object().cloned()) else {
            continue;
        };
        if object.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || object.get("isMeta").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        if id.is_none() {
            id = object
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
        }
        if timestamp.is_none() {
            timestamp = object
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
        }
        if cwd.is_none() {
            cwd = object
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
        }
        let role = object
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
        let compact_summary = object.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
        match role {
            Some("assistant") => transcript.assistant(&object),
            Some("user") if compact_summary => transcript.compaction(&object),
            Some("user") => transcript.user(&object),
            _ => {}
        }
    }
    let id = id.ok_or_else(|| "not a Claude transcript: no `sessionId` line".to_owned())?;
    let mut header = Map::new();
    header.insert("type".into(), "session".into());
    header.insert("version".into(), 3.into());
    header.insert("id".into(), id.into());
    header.insert(
        "timestamp".into(),
        timestamp.unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into()).into(),
    );
    header.insert("cwd".into(), cwd.unwrap_or_default().into());
    finish(header, transcript.finish(), "claude")
}

/// The entries of a Claude Code transcript, built line by line. Claude Code writes one response over several lines (one
/// per content block, all with the same API message id), and writes each tool result in a user line after its call. So
/// a response is one assistant message, and a result is paired with its call; a user text that arrives while calls
/// wait for their results goes after the results, where Claude Code put it in the conversation.
#[derive(Default)]
struct Transcript {
    entries: Vec<Value>,
    /// The spidair name of each tool call, by call id.
    names: HashMap<String, String>,
    /// The ids of the last response's calls that have no result yet.
    pending: Vec<String>,
    /// User messages held back until the pending calls are answered.
    held: Vec<Value>,
    /// The last response's API message id and its entry, while its lines are still arriving.
    open_turn: Option<(String, usize)>,
    /// How many lines had no uuid (they are numbered).
    numbered: usize,
}

/// A transcript line's identity: its entry id (the uuid, or a number), its time, and how many entries it has made.
struct Stamp {
    id: String,
    iso: String,
    ms: u64,
    made: usize,
}

impl Stamp {
    fn of(object: &Map<String, Value>, numbered: &mut usize) -> Self {
        let iso = object
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or("1970-01-01T00:00:00.000Z")
            .to_owned();
        let ms = object
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso_timestamp)
            .unwrap_or(0);
        let id = object.get("uuid").and_then(Value::as_str).map_or_else(
            || {
                *numbered += 1;
                format!("c{numbered:04}")
            },
            str::to_owned,
        );
        Self { id, iso, ms, made: 0 }
    }

    /// The id of the next entry this line makes: its uuid for the first, `uuid:n` for the ones after.
    fn next_id(&mut self) -> String {
        let id = if self.made == 0 {
            self.id.clone()
        } else {
            format!("{}:{}", self.id, self.made)
        };
        self.made += 1;
        id
    }
}

impl Transcript {
    /// One assistant line: a new response, or a further block of the response being written.
    fn assistant(&mut self, object: &Map<String, Value>) {
        let Some(message) = object.get("message").and_then(Value::as_object) else {
            return;
        };
        let api_id = message.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let blocks = assistant_blocks(message.get("content"), &mut self.names);
        let merging = self
            .open_turn
            .as_ref()
            .filter(|(id, _)| !api_id.is_empty() && *id == api_id)
            .map(|(_, index)| *index);
        let index = if let Some(index) = merging {
            if let Some(content) = self.entries[index]["message"]["content"].as_array_mut() {
                content.extend(blocks);
            }
            index
        } else {
            self.release();
            let mut stamp = Stamp::of(object, &mut self.numbered);
            let mut turn = Map::new();
            turn.insert("role".into(), "assistant".into());
            turn.insert("content".into(), blocks.into());
            turn.insert("api".into(), "anthropic-messages".into());
            turn.insert("provider".into(), "anthropic".into());
            turn.insert(
                "model".into(),
                message.get("model").cloned().unwrap_or_else(|| String::new().into()),
            );
            turn.insert("timestamp".into(), stamp.ms.into());
            turn.insert(IMPORTED_FROM.into(), "claude".into());
            self.entries.push(entry(&stamp.next_id(), &stamp.iso, &turn));
            let index = self.entries.len() - 1;
            self.open_turn = (!api_id.is_empty()).then_some((api_id, index));
            index
        };
        let calls = call_ids(&self.entries[index]["message"]["content"]);
        self.entries[index]["message"]["stopReason"] = if calls.is_empty() { "stop" } else { "toolUse" }.into();
        self.pending = calls;
    }

    /// A compaction summary line: a `compaction` entry with the summary text, keeping nothing before it.
    fn compaction(&mut self, object: &Map<String, Value>) {
        let Some(message) = object.get("message").and_then(Value::as_object) else {
            return;
        };
        let summary = match message.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        let mut stamp = Stamp::of(object, &mut self.numbered);
        self.release();
        let id = stamp.next_id();
        self.entries.push(serde_json::json!({
            "type": "compaction",
            "id": id,
            "timestamp": stamp.iso,
            "summary": summary,
            "firstKeptEntryId": id,
            "tokensBefore": 0,
        }));
    }

    /// One user line: its tool results (each answers a pending call, or is paired by [`pair`] as an orphan), then its
    /// text and images as a user message.
    fn user(&mut self, object: &Map<String, Value>) {
        let Some(message) = object.get("message").and_then(Value::as_object) else {
            return;
        };
        let mut stamp = Stamp::of(object, &mut self.numbered);
        let mut blocks = Vec::new();
        match message.get("content") {
            Some(Value::String(text)) => blocks.push(text_block(text)),
            Some(Value::Array(items)) => {
                for item in items {
                    self.user_item(&mut stamp, item, &mut blocks);
                }
            }
            _ => {}
        }
        if self.pending.is_empty() {
            self.release();
        }
        if !blocks.is_empty() {
            self.user_message(&mut stamp, blocks);
        }
    }

    /// One block of a user line: a tool result, or the text and images of the user message.
    fn user_item(&mut self, stamp: &mut Stamp, item: &Value, blocks: &mut Vec<Value>) {
        if item.get("type").and_then(Value::as_str) == Some("tool_result") {
            self.result(stamp, item);
        } else if let Some(block) = text_or_image(item) {
            blocks.push(block);
        }
    }

    /// A tool result of this line, as a tool-result message; the call it answers leaves the pending list.
    fn result(&mut self, stamp: &mut Stamp, item: &Value) {
        let id = item
            .get("tool_use_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.pending.retain(|pending| *pending != id);
        let mut message = Map::new();
        message.insert("role".into(), "toolResult".into());
        message.insert(
            "toolName".into(),
            self.names.get(&id).cloned().unwrap_or_default().into(),
        );
        message.insert("toolCallId".into(), id.into());
        message.insert("content".into(), result_blocks(item.get("content")).into());
        message.insert(
            "isError".into(),
            item.get("is_error").and_then(Value::as_bool).unwrap_or(false).into(),
        );
        message.insert("timestamp".into(), stamp.ms.into());
        self.entries.push(entry(&stamp.next_id(), &stamp.iso, &message));
    }

    /// A user message: straight into the transcript, or held while calls still wait for their results.
    fn user_message(&mut self, stamp: &mut Stamp, blocks: Vec<Value>) {
        let mut message = Map::new();
        message.insert("role".into(), "user".into());
        message.insert("content".into(), blocks.into());
        message.insert("timestamp".into(), stamp.ms.into());
        let entry = entry(&stamp.next_id(), &stamp.iso, &message);
        if self.pending.is_empty() {
            self.entries.push(entry);
        } else {
            self.held.push(entry);
        }
    }

    /// Moves the held user messages into the transcript (their calls are answered, or the turn has ended).
    fn release(&mut self) {
        self.entries.append(&mut self.held);
    }

    fn finish(mut self) -> Vec<Value> {
        self.release();
        self.entries
    }
}

/// The blocks of one Claude response line as spidair holds them: text, thinking (its signature kept; a redacted block's
/// encrypted payload is its signature), and tool calls under spidair's names. Other blocks (server tools) are dropped.
fn assistant_blocks(content: Option<&Value>, names: &mut HashMap<String, String>) -> Vec<Value> {
    match content {
        Some(Value::String(text)) => vec![text_block(text)],
        Some(Value::Array(items)) => items.iter().filter_map(|b| assistant_block(b, names)).collect(),
        _ => Vec::new(),
    }
}

/// One block of a Claude response (see [`assistant_blocks`]); `None` when it has nothing to keep.
fn assistant_block(block: &Value, names: &mut HashMap<String, String>) -> Option<Value> {
    let text_of = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    match block.get("type").and_then(Value::as_str)? {
        "text" => block.get("text").and_then(Value::as_str).map(text_block),
        "thinking" => {
            let signature = block.get("signature").cloned().unwrap_or(Value::Null);
            let text = text_of("thinking");
            (!text.is_empty() || !signature.is_null())
                .then(|| serde_json::json!({"type": "thinking", "thinking": text, "thinkingSignature": signature}))
        }
        "redacted_thinking" => {
            let data = text_of("data");
            (!data.is_empty()).then(
                || serde_json::json!({"type": "thinking", "thinking": "", "thinkingSignature": data, "redacted": true}),
            )
        }
        "tool_use" => {
            let id = text_of("id");
            let input = block
                .get("input")
                .filter(|i| i.is_object())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            let (name, arguments) = spidair_call(&text_of("name"), input);
            names.insert(id.clone(), name.clone());
            Some(serde_json::json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments}))
        }
        _ => None,
    }
}

/// The blocks of a tool result's `content`: a string as one text block, or its text and image blocks.
fn result_blocks(content: Option<&Value>) -> Vec<Value> {
    match content {
        Some(Value::String(text)) => vec![text_block(text)],
        Some(Value::Array(items)) => items.iter().filter_map(text_or_image).collect(),
        _ => Vec::new(),
    }
}

/// The spidair name and arguments of a Claude Code tool call. Claude Code's names for tools spidair also has (`Read`,
/// `Bash`, ...) become spidair's, with the argument names spidair's schema uses. Other names and arguments stay as they
/// are: a call spidair does not have reads as a named call in the history.
fn spidair_call(name: &str, mut input: Value) -> (String, Value) {
    let spidair = match name {
        "Read" => "read",
        "Write" => "write",
        "Edit" => "edit",
        "Bash" => "bash",
        "Grep" => "grep",
        "Glob" => "find",
        "WebSearch" => "web_search",
        other => return (other.to_owned(), input),
    };
    if let Some(args) = input.as_object_mut() {
        rename(args, "file_path", "path");
        match spidair {
            "edit" if args.contains_key("old_string") && args.contains_key("new_string") => {
                let old = args.remove("old_string").unwrap_or_default();
                let new = args.remove("new_string").unwrap_or_default();
                args.insert("edits".into(), serde_json::json!([{"oldText": old, "newText": new}]));
            }
            "bash" => {
                if let Some(ms) = args.get("timeout").and_then(Value::as_u64) {
                    args.insert("timeout".into(), ms.div_ceil(1000).into());
                }
            }
            "grep" => {
                rename(args, "-i", "ignoreCase");
                rename(args, "-C", "context");
                rename(args, "head_limit", "limit");
            }
            _ => {}
        }
    }
    (spidair.to_owned(), input)
}

/// Moves `args[from]` to `args[to]`, unless `to` is already there.
fn rename(args: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(value) = args.remove(from) {
        args.entry(to).or_insert(value);
    }
}

/// The ids of the tool calls in a message's `content` blocks, in order.
fn call_ids(content: &Value) -> Vec<String> {
    content.as_array().map_or_else(Vec::new, |blocks| {
        blocks
            .iter()
            .filter(|b| b["type"] == "toolCall")
            .filter_map(|b| b["id"].as_str().map(str::to_owned))
            .collect()
    })
}

/// One message as a session entry, stamped with its line's time.
fn entry(id: &str, stamp: &str, message: &Map<String, Value>) -> Value {
    serde_json::json!({"type": "message", "id": id, "timestamp": stamp, "message": message})
}

/// A text or image block of a Claude message, as spidair holds it.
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

/// A `message` line: its message filled in for spidair and linked to the entry before it.
fn message_entry(value: &Value, line: usize, tool: &str, blobs: Option<&Path>) -> Result<Value, String> {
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
    inline_blobs(message, blobs);
    fill_message(message, ts);
    if message.get("role").and_then(Value::as_str) == Some("assistant") {
        message.insert(IMPORTED_FROM.into(), tool.into());
    }
    validate(message, line)?;
    Ok(Value::Object(entry))
}

/// The prefix of an omp image block's `data` that names a blob by its SHA-256.
const BLOB_PREFIX: &str = "blob:sha256:";

/// Replaces each image block of `message` that names an omp blob with the blob's bytes inline: base64, with the media
/// type its magic bytes give. A blob that is not in the store, does not hash to its name, or is not a PNG, JPEG, GIF or
/// `WebP` becomes a text note instead, so the request never carries a broken image.
fn inline_blobs(message: &mut Map<String, Value>, blobs: Option<&Path>) {
    let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for block in content.iter_mut() {
        let named = match (
            block.get("type").and_then(Value::as_str),
            block.get("data").and_then(Value::as_str),
        ) {
            (Some("image"), Some(data)) => data.strip_prefix(BLOB_PREFIX).map(str::to_owned),
            _ => None,
        };
        if let Some(hash) = named {
            *block = blob_block(&hash, blobs);
        }
    }
}

/// The image block (or text note) for the blob `hash`, read from the store `blobs`.
fn blob_block(hash: &str, blobs: Option<&Path>) -> Value {
    let stored = blobs
        .filter(|_| is_sha256_hex(hash))
        .and_then(|dir| std::fs::read(dir.join(hash)).ok())
        .filter(|bytes| sha256_hex(bytes) == hash);
    let Some(bytes) = stored else {
        return text_block(&format!("[image not found: {hash}]"));
    };
    match media_type(&bytes) {
        Some(mime) => {
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            serde_json::json!({"type": "image", "data": data, "mimeType": mime})
        }
        None => text_block(&format!("[image not supported: {hash}]")),
    }
}

/// True for 64 lowercase hex digits: a blob name, which never holds a path separator.
fn is_sha256_hex(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    let digest = Sha256::digest(bytes);
    for byte in &digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The media type a PNG, JPEG, GIF or `WebP` file starts with (its magic bytes).
fn media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..].starts_with(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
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
        "fileMention" => {
            let paths: Vec<&str> = message
                .get("files")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|f| f.get("path").and_then(Value::as_str))
                .collect();
            let text = if paths.is_empty() {
                "Files mentioned".to_owned()
            } else {
                format!("Files mentioned:\n{}", paths.join("\n"))
            };
            message.insert("role".into(), "custom".into());
            message.insert("customType".into(), "omp_file_mention".into());
            message.entry("display").or_insert(false.into());
            message
                .entry("content")
                .or_insert_with(|| serde_json::json!([{"type": "text", "text": text}]));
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

/// Parses one line; blank and broken lines are skipped (a journal may hold a comment line). The tools that write these
/// files are JavaScript programs: a line with half an emoji in its text is read (see [`mend_surrogates`]), not dropped.
fn parse(line: &str) -> Option<Value> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_slice(&mend_surrogates(line.as_bytes())).ok()
}

/// Makes the tool calls and results of `entries` pair the way a request needs them, as the provider's transform does: a
/// result answers a call of the last turn, before any user turn; a turn that errored or was aborted answers nothing (the
/// provider leaves it out of the request, so its results have no call there). A result that answers no such call becomes
/// user text under [`ORPHAN_RESULT`]: the API refuses a `tool_result` with no `tool_use` before it.
fn pair(entries: &mut [Value]) {
    let mut pending: Vec<String> = Vec::new();
    for entry in entries.iter_mut() {
        let Some(message) = entry.get_mut("message").and_then(Value::as_object_mut) else {
            continue;
        };
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match role.as_str() {
            "assistant" => {
                let failed = matches!(
                    message.get("stopReason").and_then(Value::as_str),
                    Some("error" | "aborted")
                );
                pending = if failed {
                    Vec::new()
                } else {
                    message.get("content").map_or_else(Vec::new, call_ids)
                };
            }
            "toolResult" => {
                let id = message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if let Some(at) = pending.iter().position(|p| *p == id) {
                    pending.remove(at);
                } else {
                    orphan_as_user(message);
                }
            }
            "user" | "custom" | "bashExecution" | "branchSummary" | "compactionSummary" => pending.clear(),
            _ => {}
        }
    }
}

/// A tool result that answers no call, as the user message it reads as: the note, then its text and images.
fn orphan_as_user(message: &mut Map<String, Value>) {
    let mut blocks = vec![text_block(ORPHAN_RESULT)];
    if let Some(Value::Array(items)) = message.remove("content") {
        blocks.extend(items);
    }
    let timestamp = message.remove("timestamp").unwrap_or_else(|| 0.into());
    message.clear();
    message.insert("role".into(), "user".into());
    message.insert("content".into(), blocks.into());
    message.insert("timestamp".into(), timestamp);
}

/// The converted file: the header (id, version, timestamp, cwd, and `tool` as the one the session came from: the folder is that
/// tool's) and the linked entries.
fn finish(mut header: Map<String, Value>, mut entries: Vec<Value>, tool: &str) -> Result<Imported, String> {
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
    header.insert(IMPORTED_FROM.into(), tool.into());
    pair(&mut entries);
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
        left_out: 0,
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

    use spidair_session::Entry;

    use super::*;

    /// A sesync journal fixture, made by `sesync-conv from-claude` from `claude-transcript.jsonl`.
    const JOURNAL: &str = include_str!("../tests/fixtures/sesync-journal.jsonl");
    /// The Claude Code transcript the journal was made from.
    const CLAUDE: &str = include_str!("../tests/fixtures/claude-transcript.jsonl");
    /// An omp session with `model_usage`, `mode_change` and `ttsr_injection` entries between its messages (a real omp
    /// file drops those kinds on import; see `tests/fixtures/omp-session.jsonl`).
    const OMP: &str = include_str!("../tests/fixtures/omp-session.jsonl");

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
    fn messages_of_a_role_nobody_knows_are_counted() {
        let line = |role: &str, id: &str| {
            format!(r#"{{"type":"message","id":"{id}","message":{{"role":"{role}","content":"hi"}}}}"#)
        };
        let header = r#"{"type":"session","id":"s1","cwd":"/w"}"#;
        let text = [
            header.to_owned(),
            line("user", "a"),
            line("hookMessage", "b"),
            line("later", "c"),
        ];
        let imported = convert("pi", &text.join("\n")).unwrap();
        assert_eq!((imported.messages, imported.left_out), (1, 2));
        assert_eq!(convert("pi", &text[..2].join("\n")).unwrap().left_out, 0);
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
    fn an_omp_session_with_dropped_entries_keeps_one_chain_to_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let source_messages = OMP.lines().filter(|l| l.contains("\"type\":\"message\"")).count();
        assert_eq!(source_messages, 4, "the fixture's messages");
        let imported = convert("omp", OMP).expect("converted");
        assert_eq!(imported.messages, source_messages);
        let entries: Vec<Value> = imported
            .body
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str(l).expect("an object"))
            .collect();
        let by_id: HashMap<&str, &Value> = entries.iter().filter_map(|e| Some((e["id"].as_str()?, e))).collect();
        let mut ancestry = Vec::new();
        let mut cur = entries.last().expect("an entry");
        loop {
            ancestry.push(cur["id"].as_str().expect("an id"));
            match cur["parentId"].as_str() {
                Some(parent) => cur = by_id.get(parent).expect("every parent is kept"),
                None => break,
            }
        }
        assert_eq!(ancestry, ["a2", "u2", "a1", "u1", "mc1"], "the leaf reaches the root");
        let session = resume(&imported, dir.path());
        assert_eq!(session.leaf_id(), Some("a2"));
        let path = session.path_entries().expect("the active path");
        assert_eq!(path.len(), ancestry.len(), "the resumed path is the whole chain");
        let messages = path.iter().filter(|e| matches!(e, Entry::Message(_))).count();
        assert_eq!(messages, source_messages, "every source message is on the resumed path");
    }

    #[test]
    fn an_omp_image_blob_comes_over_inline_as_base64_and_a_missing_one_as_a_note() {
        let dir = tempfile::tempdir().expect("tempdir");
        let agent = dir.path().join("agent");
        let source = agent.join("sessions").join("--home-me-proj--").join("s1.jsonl");
        let blobs = agent.join("blobs");
        std::fs::create_dir_all(source.parent().expect("a folder")).expect("sessions");
        std::fs::create_dir_all(&blobs).expect("blobs");
        assert_eq!(omp_blob_dir(&source), Some(blobs.clone()));
        let png = b"\x89PNG\r\n\x1a\npixels".to_vec();
        let png_hash = sha256_hex(&png);
        std::fs::write(blobs.join(&png_hash), &png).expect("the png blob");
        let other = b"not an image".to_vec();
        let other_hash = sha256_hex(&other);
        std::fs::write(blobs.join(&other_hash), other).expect("the other blob");
        // A file named like a blob whose bytes hash to something else is not that blob.
        let zeros = "0".repeat(64);
        std::fs::write(blobs.join(&zeros), &png).expect("a misnamed blob");
        let line = |id: &str, parent: Option<&str>, data: &str| {
            let block = serde_json::json!({"type": "image", "data": data, "mimeType": "image/png"});
            serde_json::json!({"type": "message", "id": id, "parentId": parent, "message": {"role": "user", "content": [block]}})
                .to_string()
        };
        let text = [
            serde_json::json!({"type": "session", "id": "s1", "cwd": "/w"}).to_string(),
            line("u1", None, &format!("blob:sha256:{png_hash}")),
            line("u2", Some("u1"), &format!("blob:sha256:{zeros}")),
            line("u3", Some("u2"), &format!("blob:sha256:{other_hash}")),
            line("u4", Some("u3"), "blob:sha256:../../secret"),
        ]
        .join("\n");
        let imported = convert_session("omp", &text, &source).expect("converted");
        let blocks: Vec<Value> = imported
            .body
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str::<Value>(l).expect("an object")["message"]["content"][0].clone())
            .collect();
        let inline = base64::engine::general_purpose::STANDARD.encode(png);
        assert_eq!(
            blocks[0],
            serde_json::json!({"type": "image", "data": inline, "mimeType": "image/png"}),
            "the blob's bytes, base64, with the media type of its magic bytes"
        );
        assert_eq!(blocks[1], text_block(&format!("[image not found: {zeros}]")));
        assert_eq!(blocks[2], text_block(&format!("[image not supported: {other_hash}]")));
        assert_eq!(blocks[3], text_block("[image not found: ../../secret]"));
    }

    #[test]
    fn a_claude_transcript_with_dropped_lines_stays_one_chain() {
        let text = concat!(
            "{\"type\":\"user\",\"sessionId\":\"s9\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
            "\"cwd\":\"/w\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"s1\",\"isSidechain\":true,\"timestamp\":\"2026-11-20T10:00:01.000Z\",",
            "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"side\"}]}}\n",
            "{\"type\":\"user\",\"uuid\":\"m1\",\"isMeta\":true,\"timestamp\":\"2026-11-20T10:00:02.000Z\",",
            "\"message\":{\"role\":\"user\",\"content\":\"meta\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a2\",\"timestamp\":\"2026-11-20T10:00:03.000Z\",",
            "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
        );
        let imported = convert("claude", text).expect("converted");
        assert_eq!(imported.messages, 2);
        let parents: Vec<Value> = imported
            .body
            .lines()
            .skip(1)
            .map(|l| serde_json::from_str::<Value>(l).expect("an object")["parentId"].clone())
            .collect();
        assert_eq!(parents, [Value::Null, Value::String("u1".into())]);
    }

    #[test]
    fn a_line_with_half_an_emoji_is_converted_not_dropped() {
        let text = concat!(
            "{\"type\":\"user\",\"sessionId\":\"s9\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
            "\"cwd\":\"/w\",\"message\":{\"role\":\"user\",\"content\":\"cut \\ud83d here\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a2\",\"timestamp\":\"2026-11-20T10:00:03.000Z\",",
            "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
        );
        let imported = convert("claude", text).expect("converted");
        assert_eq!(imported.messages, 2);
        assert!(imported.body.contains("cut \u{fffd} here"), "{}", imported.body);
    }

    #[test]
    fn a_byte_order_mark_or_crlf_line_endings_convert_like_plain_lf() {
        let plain = convert("spidair", JOURNAL).expect("converted");
        let bom = convert("spidair", &format!("\u{feff}{JOURNAL}")).expect("converted with a byte order mark");
        let crlf = convert("spidair", &JOURNAL.replace('\n', "\r\n")).expect("converted with CRLF endings");
        assert_eq!(bom, plain, "a BOM is not JSON; the header must still be found");
        assert_eq!(crlf, plain, "CRLF lines are trimmed before they are parsed");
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

    /// A Claude Code transcript with tool calls, results, thinking and the shapes that need care: a response over
    /// several lines, a user text between a call and its result, a redacted block, an orphaned result, sidechain and
    /// meta lines.
    const CLAUDE_TOOLS: &str = include_str!("../tests/fixtures/claude-tools.jsonl");
    /// An omp session: a call with its result, a call that never got one, a result after an errored turn.
    const OMP_TOOLS: &str = include_str!("../tests/fixtures/omp-tools.jsonl");

    /// The `message` of each message entry of a converted body, in order.
    fn messages_of(body: &str) -> Vec<Value> {
        body.lines()
            .skip(1)
            .map(|l| serde_json::from_str::<Value>(l).expect("an entry"))
            .filter(|e| e["type"] == "message")
            .map(|e| e["message"].clone())
            .collect()
    }

    /// The roles of the converted messages, in order.
    fn roles(messages: &[Value]) -> Vec<&str> {
        messages
            .iter()
            .map(|m| m["role"].as_str().unwrap_or_default())
            .collect()
    }

    #[test]
    fn a_claude_tool_call_and_its_result_come_over_paired() {
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(
            roles(&messages),
            [
                "user",
                "assistant",
                "toolResult",
                "toolResult",
                "user",
                "assistant",
                "toolResult",
                "user",
                "assistant",
                "toolResult",
                "user",
                "assistant"
            ],
            "the response over four lines is one assistant message; the held user line follows its result; the stray result is user text"
        );
        assert_eq!(imported.messages, 12);
        let calls: Vec<&str> = messages[1]["content"]
            .as_array()
            .expect("blocks")
            .iter()
            .filter(|b| b["type"] == "toolCall")
            .filter_map(|b| b["id"].as_str())
            .collect();
        assert_eq!(calls, ["toolu_01READ", "toolu_01BASH"]);
        assert_eq!(messages[2]["toolCallId"], "toolu_01READ");
        assert_eq!(messages[2]["toolName"], "read");
        assert_eq!(messages[2]["isError"], false);
        assert_eq!(messages[3]["toolCallId"], "toolu_01BASH");
        assert_eq!(messages[3]["toolName"], "bash");
        assert_eq!(messages[3]["content"][1]["type"], "image");
        assert_eq!(messages[3]["content"][1]["mimeType"], "image/png");
        assert_eq!(messages[6]["toolName"], "edit");
        assert_eq!(messages[9]["toolCallId"], "toolu_03WEB");
        assert_eq!(messages[9]["isError"], true);
    }

    #[test]
    fn claude_names_and_arguments_take_spidairs_where_spidair_has_the_tool() {
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        let call = |m: &Value, i: usize| m["content"][i].clone();
        assert_eq!(call(&messages[1], 2)["name"], "read");
        assert_eq!(
            call(&messages[1], 2)["arguments"],
            serde_json::json!({"path": "src/parser.rs", "offset": 1, "limit": 40})
        );
        assert_eq!(call(&messages[1], 3)["name"], "bash");
        assert_eq!(
            call(&messages[1], 3)["arguments"],
            serde_json::json!({"command": "cargo test -p parser", "timeout": 120})
        );
        assert_eq!(call(&messages[5], 0)["name"], "edit");
        assert_eq!(
            call(&messages[5], 0)["arguments"],
            serde_json::json!({"path": "src/parser.rs", "edits": [{"oldText": "fn parse() {}", "newText": "fn parse() -> u8 { 0 }"}]})
        );
        assert_eq!(
            call(&messages[8], 1)["name"],
            "web_search",
            "WebSearch is spidair's web_search"
        );
        assert_eq!(
            call(&messages[8], 1)["arguments"],
            serde_json::json!({"query": "parser"})
        );
    }

    #[test]
    fn claude_thinking_keeps_its_signature_and_its_turn_is_marked_imported() {
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(
            messages[1]["content"][0],
            serde_json::json!({"type": "thinking", "thinking": "fixture reasoning: read the file first", "thinkingSignature": "fixture-signature-1"})
        );
        assert_eq!(
            messages[8]["content"][0],
            serde_json::json!({"type": "thinking", "thinking": "", "thinkingSignature": "fixture-redacted-1", "redacted": true}),
            "a redacted block keeps its payload as the signature, and is marked redacted"
        );
        for turn in [1, 5, 8, 11] {
            assert_eq!(messages[turn]["importedFrom"], "claude", "message {turn}");
            assert_eq!(messages[turn]["api"], "anthropic-messages");
            assert_eq!(messages[turn]["provider"], "anthropic");
            assert_eq!(messages[turn]["model"], "claude-sonnet-5-5");
        }
        let model_message: Message = serde_json::from_value(messages[1].clone()).expect("a spidair message");
        assert!(matches!(model_message, Message::Assistant(ref a) if a.is_imported()));
    }

    #[test]
    fn a_user_text_between_a_call_and_its_result_follows_the_result() {
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(messages[6]["toolCallId"], "toolu_02EDIT", "the result comes first");
        assert_eq!(messages[7]["content"][0]["text"], "wait, keep the old signature");
    }

    #[test]
    fn an_orphaned_result_is_user_text_and_sidechain_and_meta_lines_stay_out() {
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(messages[10]["role"], "user");
        assert!(
            messages[10]["content"][0]["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("A tool result whose call is not in this session")),
            "{:?}",
            messages[10]
        );
        assert_eq!(messages[10]["content"][1]["text"], "stray output");
        assert!(!imported.body.contains("subagent chatter"));
        assert!(!imported.body.contains("meta note"));
    }

    #[test]
    fn the_claude_tools_resume_as_a_session_spidair_opens() {
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("claude", CLAUDE_TOOLS).expect("converted");
        let context = resume(&imported, dir.path()).build_context().expect("a context");
        assert_eq!(context.messages.len(), 12, "{:?}", context.messages);
        assert!(matches!(context.messages[2], Message::ToolResult(_)));
    }

    #[test]
    fn an_omp_call_keeps_its_result_and_its_thinking_signature() {
        let imported = convert("omp", OMP_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(
            roles(&messages),
            [
                "user",
                "assistant",
                "toolResult",
                "assistant",
                "user",
                "assistant",
                "user"
            ]
        );
        assert_eq!(
            messages[1]["content"]
                .as_array()
                .expect("blocks")
                .iter()
                .map(|b| b["type"].as_str().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["thinking", "text", "toolCall"]
        );
        assert_eq!(messages[1]["content"][0]["thinkingSignature"], "fixture-omp-signature");
        assert_eq!(messages[1]["importedFrom"], "omp");
        assert_eq!(messages[2]["toolCallId"], "toolu_omp_1");
        assert_eq!(messages[2]["toolName"], "bash");
        assert_eq!(
            messages[3]["content"][0]["id"], "toolu_omp_2",
            "a call with no result stays a call"
        );
    }

    #[test]
    fn an_omp_result_after_an_errored_turn_is_user_text() {
        let imported = convert("omp", OMP_TOOLS).expect("converted");
        let messages = messages_of(&imported.body);
        assert_eq!(messages[5]["stopReason"], "error", "the errored turn is kept as it was");
        assert_eq!(messages[6]["role"], "user");
        assert_eq!(messages[6]["content"][1]["text"], "stray output");
    }
    #[test]
    fn a_claude_header_takes_its_cwd_and_time_from_the_first_line_that_has_them() {
        let text = concat!(
            "{\"type\":\"mode\",\"mode\":\"normal\",\"sessionId\":\"s9\"}\n",
            "{\"type\":\"user\",\"sessionId\":\"s9\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
            "\"cwd\":\"/w\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a1\",\"timestamp\":\"2026-11-20T10:00:05.000Z\",",
            "\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n",
        );
        let imported = convert("claude", text).expect("converted");
        assert_eq!(imported.cwd, "/w");
        assert_eq!(imported.timestamp, "2026-11-20T10:00:00.000Z");
        let dir = tempfile::tempdir().expect("tempdir");
        let session = resume(&imported, dir.path());
        assert_eq!(session.build_context().expect("context").messages.len(), 2);
    }

    #[test]
    fn a_claude_compaction_starts_the_context_at_the_summary() {
        let transcript = concat!(
            "{\"type\":\"user\",\"sessionId\":\"s1\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/w\",\"message\":{\"role\":\"user\",\"content\":\"one\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a1\",\"timestamp\":\"2026-11-20T10:00:01.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"two\"}]}}\n",
            "{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"timestamp\":\"2026-11-20T10:00:02.000Z\"}\n",
            "{\"type\":\"user\",\"isCompactSummary\":true,\"uuid\":\"c1\",\"timestamp\":\"2026-11-20T10:00:02.000Z\",\"message\":{\"role\":\"user\",\"content\":\"the summary so far\"}}\n",
            "{\"type\":\"user\",\"uuid\":\"u2\",\"timestamp\":\"2026-11-20T10:00:03.000Z\",\"message\":{\"role\":\"user\",\"content\":\"after\"}}\n",
            "{\"type\":\"assistant\",\"uuid\":\"a2\",\"timestamp\":\"2026-11-20T10:00:04.000Z\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}\n",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("claude", transcript).expect("converted");
        assert!(imported.body.contains("\"type\":\"compaction\""), "{}", imported.body);
        let session = resume(&imported, dir.path());
        let context = session.build_context().expect("context");
        assert_eq!(context.messages.len(), 3, "{:?}", context.messages);
        assert!(
            matches!(&context.messages[0], Message::CompactionSummary(m) if m.summary == "the summary so far"),
            "{:?}",
            context.messages[0]
        );
        assert_eq!(text(&context.messages[1]), "after");
        assert_eq!(text(&context.messages[2]), "done");
    }

    #[test]
    fn a_claude_summary_in_content_blocks_is_kept_whole() {
        let transcript = concat!(
            "{\"type\":\"user\",\"sessionId\":\"s1\",\"uuid\":\"u1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":\"/w\",\"message\":{\"role\":\"user\",\"content\":\"one\"}}\n",
            "{\"type\":\"user\",\"isCompactSummary\":true,\"uuid\":\"c1\",\"timestamp\":\"2026-11-20T10:00:02.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"part one\"},{\"type\":\"text\",\"text\":\"part two\"}]}}\n",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("claude", transcript).expect("converted");
        let context = resume(&imported, dir.path()).build_context().expect("context");
        assert!(
            matches!(&context.messages[0], Message::CompactionSummary(m) if m.summary == "part one\npart two"),
            "{:?}",
            context.messages
        );
    }

    #[test]
    fn an_omp_file_mention_message_becomes_custom_and_between_two_users() {
        let text = concat!(
            "{\"type\":\"session\",\"id\":\"s1\",\"cwd\":\"/w\"}\n",
            "{\"type\":\"message\",\"id\":\"u1\",\"timestamp\":\"2026-10-13T13:25:03.049Z\",\"message\":{\"role\":\"user\",\"content\":\"first\"}}\n",
            "{\"type\":\"message\",\"id\":\"fm\",\"parentId\":\"u1\",\"timestamp\":\"2026-10-13T13:25:04.049Z\",\"message\":{\"role\":\"fileMention\",\"files\":[{\"path\":\"src/lib.rs\"},{\"path\":\"README.md\"}]}}\n",
            "{\"type\":\"message\",\"id\":\"u2\",\"parentId\":\"fm\",\"timestamp\":\"2026-10-13T13:25:05.049Z\",\"message\":{\"role\":\"user\",\"content\":\"second\"}}\n",
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let imported = convert("omp", text).expect("a fileMention does not refuse the session");
        assert_eq!(imported.messages, 3);
        let messages = messages_of(&imported.body);
        assert_eq!(roles(&messages), ["user", "custom", "user"]);
        assert_eq!(messages[1]["customType"], "omp_file_mention");
        let session = resume(&imported, dir.path());
        assert_eq!(session.build_context().expect("context").messages.len(), 3);
    }
}
