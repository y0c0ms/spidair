//! The welcome's background reads: the newest earlier sessions of this folder (the Resume list and the Todo list of
//! the newest), the extension and context-file counts, and the usage cache. They run on a thread of their own and go to
//! the UI as [`UiRequest::SetRecent`]. The TUI reads none of these (it does not depend on `spidair-session`,
//! `spidair-extmgr` or `spidair-usage`); this is the caller's side, as Node's `readRecentSessions`, `welcomeInfo` and
//! `readWelcomeUsage` are for its welcome.
//!
//! Per session file, as Node reads it (`extensions/status-line/welcome-data.ts`): the first [`HEAD_BYTES`] for the
//! header title, the first user message, any `session_info` name, `model_change` and todo state seen there; then, when
//! the file is longer, a backward scan of at most [`TAIL_BUDGET`] bytes for the newest name, model and todo state. Entry
//! bodies are never kept, and a line is decoded only when it is a candidate. Session contents are never printed or
//! logged.
//!
//! Sessions of other folders are left out: the folder is the session's header `cwd`, the same key the session
//! directory is derived from (`Config::sessions_dir`, Pi's `default_session_dir`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::UNIX_EPOCH;

use serde_json::Value;
use spidair_extmgr::{ExtConfig, ExtState, builtin_manifests, discover_user, resolve};
use spidair_session::{Session, SessionInfo};
use spidair_todo::{TOOL_NAME, TodoState, TodoStatus};
use spidair_tui::app::UiRequest;
use spidair_tui::boot::welcome_data::{
    self, RESUME_SLOTS, Recent, UsageSlot, WelcomeInfo, WelcomeProvider, WelcomeSession, WelcomeTodo, WelcomeUsage,
};
use spidair_types::Model;
use spidair_types::ids::parse_iso_timestamp;
use spidair_types::settings_file;
use spidair_usage::{ProviderUsage, connected, load_auth, read_cache};
use tokio::sync::mpsc::UnboundedSender;

use crate::ext_cli::{extensions_dir, host_version, scanned_id};
use crate::prompt::load_context_files;

/// Bytes read from the head of a session file (Node's `HEAD_BYTES`).
pub const HEAD_BYTES: u64 = 64 * 1024;
/// Most bytes read backwards from the end of a session file (Node's `TAIL_BUDGET`, 8 MB).
pub const TAIL_BUDGET: u64 = 8 * 1024 * 1024;
/// Bytes per backward read.
const CHUNK: u64 = 256 * 1024;

/// The welcome header's facts: this binary's version (`spidair --version`) and the model id (Node's `ctx.model.id`).
/// The extension and context-file counts come from the background read ([`read_all`]).
pub(crate) fn welcome_info(model: &Model) -> WelcomeInfo {
    WelcomeInfo {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        model: Some(model.id.clone()),
        extensions: 0,
        context_files: 0,
    }
}

/// What the background reads look at: this folder's sessions, and the agent dir (settings, auth, usage cache, context
/// files).
#[derive(Debug, Clone)]
pub struct Reads {
    /// The session directory of `cwd` (`Config::sessions_dir`).
    pub dir: PathBuf,
    /// The folder the session runs in: only sessions started here are listed.
    pub cwd: PathBuf,
    /// The session this run writes: left out of the list.
    pub current: Option<PathBuf>,
    /// The agent dir: `settings.json`, `auth.json`, `usage-cache.json` and the global `AGENTS.md`.
    pub agent_dir: PathBuf,
    /// `--no-context-files`: the project context files are not in the prompt.
    pub no_context_files: bool,
    /// `--append-system-prompt` was given. Node counts that launcher file as a context file too.
    pub append_system_prompt: bool,
}

impl Reads {
    /// These reads with `current` as the session this run writes (it changes with a session switch).
    pub(crate) fn with_current(mut self, current: Option<PathBuf>) -> Self {
        self.current = current;
        self
    }
}

/// Reads everything of [`Reads`] on a thread of its own and sends it to `ui` as [`UiRequest::SetRecent`]. Nothing
/// waits for the reads: the UI draws its placeholder until the values arrive.
pub fn spawn(reads: Reads, ui: UnboundedSender<UiRequest>) {
    thread::Builder::new()
        .name("spidair-welcome".into())
        .spawn(move || {
            let recent = read_all(&reads);
            ui.send(UiRequest::SetRecent(Box::new(recent))).ok();
        })
        .ok();
}

/// Everything the welcome shows from the disk and the environment, read now on the calling thread.
pub fn read_all(reads: &Reads) -> Recent {
    let mut recent = read_recent(&reads.dir, &reads.cwd, reads.current.as_deref());
    let ext_dir = extensions_dir().unwrap_or_default();
    recent.extensions = extension_count(&reads.agent_dir, &ext_dir);
    recent.context_files = context_count(
        &reads.cwd,
        &reads.agent_dir,
        reads.no_context_files,
        reads.append_system_prompt,
    );
    let env: BTreeMap<String, String> = std::env::vars().collect();
    recent.usage = usage(&reads.agent_dir, &env);
    recent
}

/// The newest [`RESUME_SLOTS`] sessions of `dir` started in `cwd` that have a conversation or a name, newest first,
/// without `current`. The todo list is the newest one's open items. The counts and the usage are left empty here.
pub fn read_recent(dir: &Path, cwd: &Path, current: Option<&Path>) -> Recent {
    let current = current.map(canonical);
    let folder = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut found: Vec<Summary> = Vec::new();
    for info in Session::list(dir).unwrap_or_default() {
        if found.len() == RESUME_SLOTS {
            break;
        }
        if Path::new(&info.header.cwd) != folder {
            continue;
        }
        let path = canonical(&info.path);
        if current.as_deref() == Some(path.as_path()) {
            continue;
        }
        if let Ok(Some(summary)) = summarize(&info) {
            found.push(summary);
        }
    }
    let todo = found.first().and_then(|s| s.todo.as_ref()).and_then(todo_summary);
    Recent {
        sessions: found.into_iter().map(|s| s.session).collect(),
        todo,
        extensions: 0,
        context_files: 0,
        usage: WelcomeUsage::empty(),
    }
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// The extensions enabled and valid under `agent_dir/settings.json`: the built-ins and the user extensions of
/// `ext_dir`, resolved as `spidair ext list` resolves them (active or validated; disabled and refused ones are not
/// counted). Node counts the extensions the launcher loads with `-e`.
pub fn extension_count(agent_dir: &Path, ext_dir: &Path) -> usize {
    let root = settings_file::read_object(&agent_dir.join("settings.json")).unwrap_or_default();
    let config = ExtConfig::from_settings_value(&Value::Object(root)).unwrap_or_default();
    let builtin = builtin_manifests();
    let user = discover_user(ext_dir).unwrap_or_default();
    let compiled: Vec<&str> = builtin.iter().map(scanned_id).collect();
    resolve(&builtin, &user, &config, &host_version(), &compiled)
        .iter()
        .filter(|e| matches!(e.state, ExtState::Active | ExtState::Validated))
        .count()
}

/// The context files of the prompt: the global one and those of `cwd` and its ancestors (Pi's rules, as the system
/// prompt loads them), none with `no_context_files`; plus the `--append-system-prompt` file when it was given.
pub fn context_count(cwd: &Path, agent_dir: &Path, no_context_files: bool, append_system_prompt: bool) -> usize {
    let files = if no_context_files {
        0
    } else {
        load_context_files(cwd, agent_dir).len()
    };
    files + usize::from(append_system_prompt)
}

/// The usage of the providers as `/usage` last cached it (`welcome-data.ts` `readWelcomeUsage`): the connected
/// providers of `agent_dir/auth.json` (with none connected, whatever the cache holds), each with its cached windows.
/// No network. An empty cache is "no cache": [`WelcomeUsage::empty`].
pub fn usage(agent_dir: &Path, env: &BTreeMap<String, String>) -> WelcomeUsage {
    let cache = read_cache(&agent_dir.join("usage-cache.json"));
    if cache.is_empty() {
        return WelcomeUsage::empty();
    }
    let connected = connected(&load_auth(&agent_dir.join("auth.json")), env);
    let ids: Vec<(String, Option<String>)> = if connected.is_empty() {
        cache.keys().map(|id| (id.clone(), None)).collect()
    } else {
        connected
            .iter()
            .map(|c| (c.id.as_str().to_owned(), Some(c.id.label().to_owned())))
            .collect()
    };
    let mut fetched_at_ms: Option<u64> = None;
    let mut providers = Vec::with_capacity(ids.len());
    for (id, label) in ids {
        let entry = cache.get(&id);
        if let Some(e) = entry {
            fetched_at_ms = Some(fetched_at_ms.map_or(e.fetched_at, |t| t.max(e.fetched_at)));
        }
        let label = label
            .or_else(|| entry.map(|e| e.result.label.clone()))
            .unwrap_or_else(|| id.clone());
        providers.push(match entry {
            None => WelcomeProvider {
                label,
                slots: [None, None, None],
                note: Some("no data · /usage".to_owned()),
            },
            Some(e) => WelcomeProvider {
                label,
                slots: slots_of(&e.result),
                note: note_of(&e.result),
            },
        });
    }
    WelcomeUsage {
        fetched_at_ms,
        providers,
    }
}

/// The 5h, week and month windows of a provider (matched by label, the first one of each kind).
fn slots_of(result: &ProviderUsage) -> [Option<UsageSlot>; 3] {
    let pick = |wanted: fn(&str) -> bool| {
        result
            .windows
            .iter()
            .find(|w| wanted(&w.label.to_lowercase()))
            .map(|w| UsageSlot {
                pct: f64::from(w.utilization_pct),
                resets_at_ms: w.resets_at.as_deref().and_then(parse_iso_timestamp),
                limited: w.detail.as_deref().is_some_and(rate_limited),
            })
    };
    [
        pick(|l| l.starts_with("5h")),
        pick(|l| l.contains("7d") || l.contains("week")),
        pick(|l| l.contains("month") || l.contains("30d")),
    ]
}

/// Node's `/rate.?limit/i`: "rate limit", "ratelimit", "rate-limited" and the like.
fn rate_limited(detail: &str) -> bool {
    let d = detail.to_lowercase();
    d.match_indices("rate").any(|(i, _)| {
        let rest = &d[i + 4..];
        rest.starts_with("limit")
            || rest
                .char_indices()
                .nth(1)
                .is_some_and(|(j, _)| rest[j..].starts_with("limit"))
    })
}

/// The line under a provider without windows: its balance, else its note, else its window percentages.
fn note_of(result: &ProviderUsage) -> Option<String> {
    let note = result
        .balance
        .clone()
        .or_else(|| result.note.clone())
        .unwrap_or_else(|| {
            result
                .windows
                .iter()
                .map(|w| format!("{} {}%", w.label, w.utilization_pct))
                .collect::<Vec<_>>()
                .join(" · ")
        });
    (!note.is_empty()).then_some(note)
}

/// Node's `todoSummary`: the open items of a list (blocked counts as pending); `None` when the list is empty or all
/// of it is done.
fn todo_summary(state: &TodoState) -> Option<WelcomeTodo> {
    if state.items.is_empty() {
        return None;
    }
    let open: Vec<welcome_data::TodoItem> = state
        .open_items()
        .map(|t| welcome_data::TodoItem {
            text: t.text.clone(),
            in_progress: t.status == TodoStatus::InProgress,
        })
        .collect();
    if open.is_empty() {
        return None;
    }
    Some(WelcomeTodo {
        done: state.items.len() - open.len(),
        total: state.items.len(),
        open,
    })
}

/// The custom entry that clears the todo list (Node's `CLEAR_ENTRY`).
const CLEAR_ENTRY: &str = "spidair-todo-clear";
/// The byte marker of a todo tool result in a line (compact JSON, as Node searches for it): `TOOL_NAME` as a field.
const TODO_MARK: &str = "\"toolName\":\"todo\"";

/// What one session file gives the list: the summary, and its todo state (`None`: no list).
struct Summary {
    session: WelcomeSession,
    todo: Option<TodoState>,
}

/// What the head and the tail of one session file say. Newer wins for the name, the model and the todo state.
#[derive(Default)]
struct Facts {
    name: Option<String>,
    model: Option<String>,
    first_user: Option<String>,
    /// The todo state folded from the head's marks; `None` when the head has none.
    todo: Option<TodoState>,
}

impl Facts {
    /// Takes one head line: the last name and model win, the first user message is kept, the todo marks fold.
    fn head_line(&mut self, line: &[u8]) {
        let Some(value) = parse_object(line) else { return };
        if let Some(name) = session_name(&value) {
            self.name = Some(name);
        }
        if let Some(model) = model_id(&value) {
            self.model = Some(model);
        }
        if self.first_user.is_none() && is_user_message(&value) {
            self.first_user = message_text(&value).filter(|t| !t.is_empty());
        }
        if is_todo_mark(&value) {
            let state = self.todo.get_or_insert_with(TodoState::default);
            if let Some(set) = mark_state(&value) {
                *state = set;
            }
        }
    }
}

/// The summary of one session file for the list; `Ok(None)` when it has neither a name nor a user message.
fn summarize(info: &SessionInfo) -> io::Result<Option<Summary>> {
    let mut file = File::open(&info.path)?;
    let size = file.metadata()?.len();
    let head_len = size.min(HEAD_BYTES);
    let mut head = vec![0; usize::try_from(head_len).unwrap_or(0)];
    file.read_exact(&mut head)?;
    let whole = head_len == size;
    // A cut last line of a partial head is left to the tail scan.
    let head_end = if whole {
        head.len()
    } else {
        head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
    };
    let mut facts = Facts::default();
    for line in head[..head_end].split(|&b| b == b'\n') {
        facts.head_line(line);
    }
    let mut todo = facts.todo.take();
    if !whole {
        let from = u64::try_from(head_end).unwrap_or(0);
        let (mut name, mut model, mut tail_todo) = (None, None, None);
        scan_back(&mut file, size, from, |line| {
            if name.is_none() && contains(line, b"\"session_info\"") {
                name = parse_object(line).and_then(|v| session_name(&v));
            }
            if model.is_none() && contains(line, b"\"model_change\"") {
                model = parse_object(line).and_then(|v| model_id(&v));
            }
            if tail_todo.is_none() && (contains(line, CLEAR_ENTRY.as_bytes()) || contains(line, TODO_MARK.as_bytes())) {
                tail_todo = parse_object(line).and_then(|v| mark_state(&v));
            }
            name.is_some() && model.is_some() && tail_todo.is_some()
        })?;
        facts.name = name.or(facts.name);
        facts.model = model.or(facts.model);
        // The head's marks are only trusted when the scan covered everything after the head: otherwise the list may
        // have changed in the unread middle.
        let covered = size - from <= TAIL_BUDGET;
        todo = tail_todo.or(if covered { todo } else { None });
    }
    let header_title = info
        .header
        .extra
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let name = facts.name.or(header_title);
    let Some(title) = name.clone().or(facts.first_user) else {
        return Ok(None);
    };
    Ok(Some(Summary {
        session: WelcomeSession {
            id: info.header.id.clone(),
            title,
            named: name.is_some(),
            model: facts.model,
            mtime_ms: millis(info),
        },
        todo,
    }))
}

/// Calls `visit` on the complete lines of `file[from..size]`, newest first, reading backwards in [`CHUNK`]s and at
/// most [`TAIL_BUDGET`] bytes, until `visit` returns true. Only lines that are not cut at either end are passed.
pub(crate) fn scan_back(file: &mut File, size: u64, from: u64, mut visit: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    let mut pos = size;
    let mut read = 0;
    // The bytes of the previous (later) chunk up to its first newline: the end of a line that starts earlier.
    let mut carry: Vec<u8> = Vec::new();
    while pos > from && read < TAIL_BUDGET {
        let len = (pos - from).min(CHUNK).min(TAIL_BUDGET - read);
        pos -= len;
        read += len;
        let mut all = vec![0; usize::try_from(len).unwrap_or(0)];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut all)?;
        all.extend_from_slice(&carry);
        let first_nl = if pos > from {
            let Some(i) = all.iter().position(|&b| b == b'\n') else {
                carry = all;
                continue;
            };
            Some(i)
        } else {
            None
        };
        let body = first_nl.map_or(0, |i| i + 1);
        for line in all[body..].rsplit(|&b| b == b'\n') {
            if visit(line) {
                return Ok(());
            }
        }
        carry = first_nl.map_or_else(Vec::new, |i| all[..=i].to_vec());
    }
    Ok(())
}

pub(crate) fn contains(line: &[u8], needle: &[u8]) -> bool {
    line.windows(needle.len()).any(|w| w == needle)
}

fn parse_object(line: &[u8]) -> Option<Value> {
    let value: Value = serde_json::from_slice(line).ok()?;
    value.is_object().then_some(value)
}

fn entry_type(v: &Value) -> Option<&str> {
    v.get("type")?.as_str()
}

/// The trimmed name of a `session_info` entry, if it has a non-empty one.
fn session_name(v: &Value) -> Option<String> {
    if entry_type(v)? != "session_info" {
        return None;
    }
    let name = v.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The model id of a `model_change` entry.
fn model_id(v: &Value) -> Option<String> {
    if entry_type(v)? != "model_change" {
        return None;
    }
    v.get("modelId")?.as_str().map(str::to_owned)
}

fn is_user_message(v: &Value) -> bool {
    entry_type(v) == Some("message") && v.pointer("/message/role").and_then(Value::as_str) == Some("user")
}

/// The text of a user message: a string, or the text blocks joined by spaces; whitespace runs collapsed.
fn message_text(v: &Value) -> Option<String> {
    let content = v.pointer("/message/content")?;
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let shown = spidair_types::without_voice_note(&raw);
    Some(shown.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// A todo mark: the clear entry, or a `todo` tool result (`toolResult` role, with or without a list).
fn is_todo_mark(v: &Value) -> bool {
    is_clear(v) || is_todo_result(v)
}

fn is_clear(v: &Value) -> bool {
    entry_type(v) == Some("custom") && v.get("customType").and_then(Value::as_str) == Some(CLEAR_ENTRY)
}

fn is_todo_result(v: &Value) -> bool {
    entry_type(v) == Some("message")
        && v.pointer("/message/role").and_then(Value::as_str) == Some("toolResult")
        && v.pointer("/message/toolName").and_then(Value::as_str) == Some(TOOL_NAME)
}

/// The list a todo mark sets: a clear empties it; a tool result sets the list in its `details` (none when the call
/// failed or carries no list). Other entries set nothing.
fn mark_state(v: &Value) -> Option<TodoState> {
    if is_clear(v) {
        return Some(TodoState::default());
    }
    if is_todo_result(v) {
        return v.pointer("/message/details").and_then(TodoState::from_details);
    }
    None
}

fn millis(info: &SessionInfo) -> u64 {
    info.modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
