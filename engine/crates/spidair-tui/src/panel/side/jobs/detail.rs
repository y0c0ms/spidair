//! The Jobs tab's detail pane: the selected row's full command or task, its live state and files, and the reader that
//! fetches them off the UI thread.
//!
//! A bash job's log tail and a subagent run's task (`task.md`), events (`events.jsonl`: the current tool and last
//! assistant text) and `output.md` are read on a short-lived thread from the run's own directory, `runs_dir/<run id>`
//! (the directory the engine writes them to). [`Watch`] takes the reply on a later tick. The pane's text is laid out
//! wrapped to its width here and cached, so a frame only re-wraps when the row, the width, the theme or the files change.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::panel::fmt_elapsed;
use crate::text;
use crate::theme::{Theme, Token};

use super::{Kind, Row, State};

/// How often the selected live row's files are read again while the tab is shown.
pub(super) const POLL: Duration = Duration::from_millis(500);
/// How soon the view wakes while a read is in flight, to take its reply.
const REPLY_WAIT: Duration = Duration::from_millis(25);
/// How long a read may take before it is abandoned (its thread may finish later; the reply is dropped).
pub(super) const READ_LIMIT: Duration = Duration::from_secs(5);
/// Bytes read from the end of a job's log.
const LOG_BYTES: u64 = 128 * 1024;
/// Lines kept of a job's log tail.
const LOG_LINES: usize = 500;
/// Bytes read of a run's `task.md`.
const TASK_BYTES: u64 = 256 * 1024;
/// Bytes read of a run's `output.md`.
const OUTPUT_BYTES: u64 = 128 * 1024;
/// Bytes read from the end of a run's `events.jsonl`.
const EVENTS_BYTES: u64 = 512 * 1024;

/// The file contents the detail pane shows beyond the row's own fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Files {
    /// A run's full task (`task.md`).
    pub task: Option<String>,
    /// The tail of a bash job's log.
    pub log_tail: Option<String>,
    /// The tool a run is running now, its name and arguments.
    pub current_tool: Option<String>,
    /// A run's last assistant text.
    pub last_assistant: Option<String>,
    /// A finished run's `output.md`.
    pub output: Option<String>,
    /// The run's `events.jsonl` is missing or unreadable, so the current tool is not known.
    pub events_unavailable: bool,
}

/// What one background read asks for.
enum Request {
    /// A bash job's log tail.
    Job { log: Option<PathBuf> },
    /// A run's task, events and (when finished) output, in its own directory.
    Run {
        state: State,
        task: Option<PathBuf>,
        events: Option<PathBuf>,
        output: Option<PathBuf>,
    },
}

impl Request {
    /// The request for `row`. A run's files are in `runs_dir/<id>` (the engine's layout); without a runs directory
    /// they are not read at all.
    fn for_row(row: &Row, runs_dir: Option<&Path>) -> Self {
        match row.kind {
            Kind::Job => Self::Job {
                log: row.output.clone(),
            },
            Kind::Run => {
                let dir = runs_dir.map(|dir| dir.join(&row.id));
                Self::Run {
                    state: row.state,
                    task: dir.as_ref().map(|dir| dir.join("task.md")),
                    events: dir.as_ref().map(|dir| dir.join("events.jsonl")),
                    output: dir.map(|dir| dir.join("output.md")),
                }
            }
        }
    }
}

/// A read on its own thread: its reply comes on `rx`, and the row it is for.
struct Reading {
    id: String,
    state: State,
    started: Instant,
    rx: Receiver<Files>,
}

/// The wrapped body of the pane and what it was wrapped from: a change to any of them wraps it again.
struct Wrapped {
    id: String,
    kind: Kind,
    state: State,
    title: String,
    command: String,
    width: usize,
    generation: u64,
    theme: Theme,
    lines: Vec<Line<'static>>,
    /// The lines at the top that stay while the rest scrolls (see [`laid_out`]).
    pinned: usize,
}

/// The detail pane's background reader: one read in flight at a time, its reply applied to the selected row.
pub(super) struct Watch {
    /// The directory the runs keep their files in (`runs_dir/<id>`), as the engine lays them out.
    runs_dir: Option<PathBuf>,
    reading: Option<Reading>,
    last_id: Option<String>,
    last_started: Option<Instant>,
    loaded_id: Option<String>,
    loaded_state: Option<State>,
    files: Files,
    error: Option<String>,
    /// Counts the changes to what the pane shows (a reply, a failure); the wrapped body is kept per generation.
    generation: u64,
    wrapped: Option<Wrapped>,
    /// How many times the body was wrapped (tests check that a frame does not wrap it again).
    #[cfg(test)]
    wraps: usize,
}

impl Watch {
    pub(super) fn new() -> Self {
        Self {
            runs_dir: None,
            reading: None,
            last_id: None,
            last_started: None,
            loaded_id: None,
            loaded_state: None,
            files: Files::default(),
            error: None,
            generation: 0,
            wrapped: None,
            #[cfg(test)]
            wraps: 0,
        }
    }

    /// Sets the directory the runs keep their files in. The shown run files are read again.
    pub(super) fn set_runs_dir(&mut self, dir: PathBuf) {
        self.runs_dir = Some(dir);
        self.last_id = None;
        self.loaded_id = None;
        self.generation += 1;
    }

    /// Shows `files` as the read of row `id` would (the view's tests draw a pane without a reader thread).
    #[cfg(test)]
    pub(super) fn show(&mut self, id: &str, state: State, files: Files) {
        self.land(id.to_owned(), state, Some(id), Ok(files));
    }

    /// Marks the shown read of `id` as the latest one started, so a finished row asks for no more.
    #[cfg(test)]
    pub(super) fn settle(&mut self, id: &str) {
        self.last_id = Some(id.to_owned());
    }

    /// The loaded files, when they belong to `row`.
    pub(super) fn files(&self, row: &Row) -> Option<&Files> {
        (self.loaded_id.as_deref() == Some(row.id.as_str())).then_some(&self.files)
    }

    /// Why the last read of `row` could not start or read, if it failed.
    pub(super) fn error(&self, row: &Row) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|_| self.loaded_id.as_deref() == Some(row.id.as_str()))
    }

    /// Takes any reply and starts a read for `row` when one is due (`shown` false: nothing starts and no redraw is
    /// asked for). True when a reply changed what the pane shows.
    pub(super) fn sync(&mut self, now: Instant, shown: bool, row: Option<&Row>) -> bool {
        let applied = self.drain(now, row.map(|r| r.id.as_str()));
        if !shown {
            return false;
        }
        let Some(row) = row else {
            return applied;
        };
        if self.reading.is_none() && self.due(now, row) {
            self.start(row, now);
        }
        applied
    }

    /// Whether `row`'s files should be read now.
    fn due(&self, now: Instant, row: &Row) -> bool {
        let same_row = self.last_id.as_deref() == Some(row.id.as_str());
        if !same_row {
            return true;
        }
        if self.loaded_id.as_deref() != Some(row.id.as_str()) || self.loaded_state != Some(row.state) {
            return true;
        }
        let since = now.saturating_duration_since(self.last_started.unwrap_or(now));
        if self.error.is_some() {
            return since >= POLL;
        }
        if row.state.finished() {
            return false;
        }
        since >= POLL
    }

    /// Applies the reply of the read in flight when it is ready. A read still running past [`READ_LIMIT`] is
    /// abandoned, and a read whose thread ended without a reply (it panicked) is a failed read: either way the slot is
    /// free again. The reply replaces the shown files only when it is for the selected row.
    fn drain(&mut self, now: Instant, selected: Option<&str>) -> bool {
        let Some(reading) = self.reading.take() else {
            return false;
        };
        let outcome = match reading.rx.try_recv() {
            Ok(files) => Ok(files),
            Err(TryRecvError::Empty) if now.saturating_duration_since(reading.started) < READ_LIMIT => {
                self.reading = Some(reading);
                return false;
            }
            Err(TryRecvError::Empty) => Err("detail read timed out"),
            Err(TryRecvError::Disconnected) => Err("detail read failed"),
        };
        self.land(reading.id, reading.state, selected, outcome)
    }

    /// Shows the outcome of the read of row `id` when that row is the selected one. True when it changed the pane.
    fn land(&mut self, id: String, state: State, selected: Option<&str>, outcome: Result<Files, &str>) -> bool {
        if selected != Some(id.as_str()) {
            return false;
        }
        self.loaded_id = Some(id);
        self.loaded_state = Some(state);
        match outcome {
            Ok(files) => {
                self.files = files;
                self.error = None;
            }
            Err(message) => {
                self.files = Files::default();
                self.error = Some(message.to_owned());
            }
        }
        self.generation += 1;
        true
    }

    /// Starts the read for `row` on its own thread.
    fn start(&mut self, row: &Row, now: Instant) {
        let request = Request::for_row(row, self.runs_dir.as_deref());
        self.last_id = Some(row.id.clone());
        self.last_started = Some(now);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("jobs-detail".to_owned())
            .spawn(move || {
                let _ = tx.send(read(&request));
            });
        match spawned {
            Ok(_) => {
                self.reading = Some(Reading {
                    id: row.id.clone(),
                    state: row.state,
                    started: now,
                    rx,
                });
            }
            Err(_) => {
                self.land(
                    row.id.clone(),
                    row.state,
                    Some(row.id.as_str()),
                    Err("detail read could not start"),
                );
            }
        }
    }

    /// When the view next needs [`Watch::sync`] while shown: at once for a new selection or state, shortly while a read
    /// is in flight, every [`POLL`] for a live row, and never for a finished row already read.
    pub(super) fn deadline(&self, now: Instant, shown: bool, row: Option<&Row>) -> Option<Instant> {
        if !shown {
            return None;
        }
        let row = row?;
        if self.reading.is_some() {
            return Some(now + REPLY_WAIT);
        }
        let fresh = self.last_id.as_deref() == Some(row.id.as_str())
            && self.loaded_id.as_deref() == Some(row.id.as_str())
            && self.loaded_state == Some(row.state);
        if !fresh {
            return Some(now);
        }
        if row.state.finished() && self.error.is_none() {
            return None;
        }
        let next = self.last_started.map_or(now, |at| at + POLL);
        Some(next.max(now))
    }

    /// The wrapped body of `row` at `width` columns: wrapped again only when the row, the width, the theme or the
    /// shown files changed. With it, how many of its first lines stay while the rest scrolls (see [`laid_out`]).
    pub(super) fn body(&mut self, row: &Row, width: usize, theme: &Theme) -> (&[Line<'static>], usize) {
        let fresh = self.wrapped.as_ref().is_some_and(|w| {
            w.id == row.id
                && w.kind == row.kind
                && w.state == row.state
                && w.title == row.title
                && w.command == row.command
                && w.width == width
                && w.generation == self.generation
                && w.theme == *theme
        });
        if !fresh {
            let (lines, pinned) = laid_out(row, self.files(row), self.error(row), width, theme);
            self.wrapped = Some(Wrapped {
                id: row.id.clone(),
                kind: row.kind,
                state: row.state,
                title: row.title.clone(),
                command: row.command.clone(),
                width,
                generation: self.generation,
                theme: theme.clone(),
                lines,
                pinned,
            });
            #[cfg(test)]
            {
                self.wraps += 1;
            }
        }
        match &self.wrapped {
            Some(wrapped) => (&wrapped.lines, wrapped.pinned),
            None => (&[], 0),
        }
    }
}

/// Reads a request's files on the reader thread.
fn read(request: &Request) -> Files {
    match request {
        Request::Job { log } => Files {
            log_tail: log.as_deref().and_then(read_log_tail),
            ..Files::default()
        },
        Request::Run {
            state,
            task,
            events,
            output,
        } => {
            let events = events.as_deref().and_then(read_events);
            let (current_tool, last_assistant) = events.clone().unwrap_or_default();
            Files {
                task: task.as_deref().and_then(|path| read_prefix(path, TASK_BYTES)),
                log_tail: None,
                current_tool,
                last_assistant,
                output: state
                    .finished()
                    .then(|| output.as_deref().and_then(|path| read_prefix(path, OUTPUT_BYTES)))
                    .flatten(),
                events_unavailable: events.is_none(),
            }
        }
    }
}

/// The last [`LOG_LINES`] lines of a log, from its last [`LOG_BYTES`] bytes.
fn read_log_tail(path: &Path) -> Option<String> {
    let text = read_tail(path, LOG_BYTES)?;
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(LOG_LINES);
    Some(lines.iter().skip(skip).copied().collect::<Vec<_>>().join("\n"))
}

/// Up to `max` bytes from the start of `path`; a longer file ends with a truncation mark.
fn read_prefix(path: &Path, max: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let truncated = file.metadata().is_ok_and(|meta| meta.len() > max);
    let mut bytes = Vec::new();
    let mut reader = file.take(max);
    reader.read_to_end(&mut bytes).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str("\n… (truncated)");
    }
    Some(text)
}

/// The last `max` bytes of `path`. When the read starts mid-file, its partial first line is dropped; when the bytes
/// hold no line break at all, they are kept as one partial line (a long line is still the newest output).
fn read_tail(path: &Path, max: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    let mut reader = file.take(max);
    reader.read_to_end(&mut bytes).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0
        && let Some(at) = text.find('\n')
    {
        text.drain(..=at);
    }
    Some(text)
}

/// A run's current tool and last assistant text, from the tail of its `events.jsonl`; `None` when the file cannot be
/// read.
fn read_events(path: &Path) -> Option<(Option<String>, Option<String>)> {
    let text = read_tail(path, EVENTS_BYTES)?;
    let mut active: Vec<(String, String)> = Vec::new();
    let mut last_assistant = None;
    for line in text.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event["type"].as_str().unwrap_or_default() {
            "tool_execution_start" => {
                let call = event["toolCallId"].as_str().unwrap_or_default().to_owned();
                let name = event["toolName"].as_str().unwrap_or("tool");
                active.push((call, tool_label(name, &event["args"])));
            }
            "tool_execution_end" => {
                let call = event["toolCallId"].as_str().unwrap_or_default();
                if call.is_empty() {
                    active.pop();
                } else {
                    active.retain(|(id, _)| id != call);
                }
            }
            "message_end" if event["message"]["role"] == "assistant" => {
                let text = assistant_text(&event["message"]);
                if !text.trim().is_empty() {
                    last_assistant = Some(text);
                }
            }
            "agent_end" if event["willRetry"] != true => {
                if let Some(text) = last_assistant_of(&event["messages"]) {
                    last_assistant = Some(text);
                }
            }
            _ => {}
        }
    }
    Some((active.last().map(|(_, tool)| tool.clone()), last_assistant))
}

/// The last non-empty assistant text in an `agent_end`'s messages.
fn last_assistant_of(messages: &Value) -> Option<String> {
    let messages = messages.as_array()?;
    messages
        .iter()
        .rev()
        .filter(|message| message["role"] == "assistant")
        .map(assistant_text)
        .find(|text| !text.trim().is_empty())
}

/// The text blocks of an assistant message, joined by newlines.
fn assistant_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                Value::String(text) => Some(text.as_str()),
                _ if block["type"] == "text" => block["text"].as_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool call as one line: its name and its arguments as compact JSON.
fn tool_label(name: &str, args: &Value) -> String {
    let args = match args {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    if args.trim().is_empty() {
        name.to_owned()
    } else {
        format!("{name} {args}")
    }
}

/// The detail pane's top lines for `row` at `width` columns, rebuilt every frame: the heading, the state and the short
/// fields. `elapsed_ms` is the row's age, `stale` whether a live row has gone quiet, `error` the last read's failure.
pub(super) fn head_lines(
    row: &Row,
    error: Option<&str>,
    elapsed_ms: u64,
    stale: bool,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut out = Vec::new();
    match row.kind {
        Kind::Job => {
            heading(&mut out, &format!("job {}", row.id), width, theme.fg(Token::Accent));
            let status = state_word(row, stale);
            let mut meta = format!("{status} · elapsed {}", fmt_elapsed(elapsed_ms));
            if row.state.finished() {
                let _ = write!(meta, " · exit {}", exit_code(row));
            } else if let Some(pid) = row.pid {
                let _ = write!(meta, " · pid {pid}");
            }
            field(&mut out, "state", &meta, width, theme);
        }
        Kind::Run => {
            let header = if row.agent.is_empty() {
                format!("run {}", row.id)
            } else {
                format!("run {} · {}", row.id, row.agent)
            };
            heading(&mut out, &header, width, theme.fg(Token::Accent));
            let model = if row.model.is_empty() {
                "inherited"
            } else {
                row.model.as_str()
            };
            let thinking = if row.thinking.is_empty() {
                "default"
            } else {
                row.thinking.as_str()
            };
            field(
                &mut out,
                "model",
                &format!("{model} · thinking {thinking}"),
                width,
                theme,
            );
            let budget = if row.budget.is_empty() {
                "no cap"
            } else {
                row.budget.as_str()
            };
            field(&mut out, "budget", budget, width, theme);
            field(
                &mut out,
                "state",
                &format!("{} · elapsed {}", state_word(row, false), fmt_elapsed(elapsed_ms)),
                width,
                theme,
            );
            if !row.question.trim().is_empty() {
                field(&mut out, "question", &row.question, width, theme);
            }
            if let Some(message) = error {
                field(&mut out, "error", message, width, theme);
            }
        }
    }
    out
}

/// The lines of [`laid_out`] alone.
#[cfg(test)]
pub(super) fn body_lines(
    row: &Row,
    files: Option<&Files>,
    error: Option<&str>,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    laid_out(row, files, error, width, theme).0
}

/// The detail pane's wrapped body for `row` at `width` columns, from the last read (none before its first answer): a
/// job's full command and log tail; a run's task, its current tool while it works, its last assistant text and, when
/// finished, `output.md`. Nothing is cut. With it, how many of the first lines stay on screen while the rest scrolls: a
/// job's command and the `log tail` heading, so the tail can be followed without the command leaving the pane. A run
/// scrolls whole.
fn laid_out(
    row: &Row,
    files: Option<&Files>,
    error: Option<&str>,
    width: usize,
    theme: &Theme,
) -> (Vec<Line<'static>>, usize) {
    let width = width.max(1);
    let mut out = Vec::new();
    let pinned = match row.kind {
        Kind::Job => job_body(&mut out, row, files, error, width, theme),
        Kind::Run => {
            run_body(&mut out, row, files, width, theme);
            0
        }
    };
    (out, pinned)
}

/// A bash job's body: its full command, then its log tail (or the error that replaces it). Returns the lines down to
/// the `log tail` heading.
fn job_body(
    out: &mut Vec<Line<'static>>,
    row: &Row,
    files: Option<&Files>,
    error: Option<&str>,
    width: usize,
    theme: &Theme,
) -> usize {
    // Only a bash call has a command; another job (a subagent's) shows what it answered when it started.
    let (label, command) = if row.command.trim().is_empty() {
        ("summary", row.title.as_str())
    } else {
        ("command", row.command.as_str())
    };
    section(out, label, width, theme);
    paragraph(out, command, width, theme.fg(Token::Text), true);
    section(out, "log tail", width, theme);
    if let Some(path) = &row.output {
        paragraph(out, &path.display().to_string(), width, theme.fg(Token::Dim), true);
    }
    let pinned = out.len();
    // A subagent's job logs to its session record, lines of JSON nobody reads in a narrow pane.
    let record = row.command.trim().is_empty()
        && row
            .output
            .as_deref()
            .is_some_and(|path| path.extension().is_some_and(|ext| ext == "jsonl"));
    if record {
        let note = "(a session record: o opens it; the run's own row shows its task and what it does now)";
        paragraph(out, note, width, theme.fg(Token::Dim), true);
        return pinned;
    }
    match error {
        Some(message) => field(out, "error", message, width, theme),
        None => match files {
            None => paragraph(out, "reading log…", width, theme.fg(Token::Dim), true),
            Some(files) => match files.log_tail.as_deref() {
                Some("") => paragraph(out, "(no output yet)", width, theme.fg(Token::Dim), true),
                Some(text) => paragraph(out, text, width, theme.fg(Token::Text), true),
                None => paragraph(out, "(no log file)", width, theme.fg(Token::Dim), true),
            },
        },
    }
    pinned
}

/// A subagent run's body: its task, its current tool while it works, its last assistant text and, when finished, its
/// `output.md`.
fn run_body(out: &mut Vec<Line<'static>>, row: &Row, files: Option<&Files>, width: usize, theme: &Theme) {
    section(out, "task", width, theme);
    let task = files.and_then(|f| f.task.as_deref()).unwrap_or(row.title.as_str());
    paragraph(out, task, width, theme.fg(Token::Text), true);
    if !row.state.finished() {
        let tool = match files {
            None => "reading…".to_owned(),
            Some(files) if files.events_unavailable => "unavailable (no events.jsonl)".to_owned(),
            Some(files) => files.current_tool.clone().unwrap_or_else(|| "none".to_owned()),
        };
        field(out, "tool now", &tool, width, theme);
    }
    section(out, "last assistant", width, theme);
    match files.and_then(|f| f.last_assistant.as_deref()) {
        Some(text) if !text.trim().is_empty() => paragraph(out, text, width, theme.fg(Token::Text), true),
        None if files.is_none() => paragraph(out, "reading…", width, theme.fg(Token::Dim), true),
        _ => paragraph(out, "(none yet)", width, theme.fg(Token::Dim), true),
    }
    if row.state.finished() {
        section(out, "output.md", width, theme);
        match files {
            None => paragraph(out, "reading…", width, theme.fg(Token::Dim), true),
            Some(files) => match files.output.as_deref() {
                Some(text) if !text.trim().is_empty() => paragraph(out, text, width, theme.fg(Token::Text), true),
                Some(_) => paragraph(out, "(empty)", width, theme.fg(Token::Dim), true),
                None => paragraph(out, "(no output.md)", width, theme.fg(Token::Dim), true),
            },
        }
    }
}

/// The state word the detail pane shows; a waiting run says what it waits for.
fn state_word(row: &Row, stale: bool) -> String {
    let word = match (row.state, row.kind == Kind::Run) {
        (State::Running, _) => "running",
        (State::Waiting, true) => "waiting for an answer",
        (State::Waiting, false) => "waiting",
        (State::Done, _) => "done",
        (State::Failed, _) => "failed",
        (State::Cancelled, _) => "cancelled",
    };
    if stale {
        format!("{word} (stale)")
    } else {
        word.to_owned()
    }
}

/// A finished job's exit code, or `—` when it has none.
fn exit_code(row: &Row) -> String {
    row.exit_code.map_or_else(|| "—".to_owned(), |code| code.to_string())
}

/// A dim section heading inside the pane.
fn section(out: &mut Vec<Line<'static>>, label: &str, width: usize, theme: &Theme) {
    heading(out, label, width, theme.fg(Token::Muted));
}

/// A heading or label wrapped to `width` columns (one span, so its line breaks are kept).
fn heading(out: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style) {
    let line = Line::from(vec![Span::styled(clean(text), style)]);
    out.extend(text::wrap(&line, width.max(1)));
}

/// Wraps `text` to `width` columns, indented two spaces when it fits, with no line cut. One span holds the
/// text so its newlines start new lines (a multi-span `Line::styled` drops them between spans).
fn paragraph(out: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style, indent: bool) {
    let cleaned = clean(text);
    let pad = if indent && width >= 4 { "  " } else { "" };
    let room = width.saturating_sub(pad.len()).max(1);
    let line = Line::from(vec![Span::styled(cleaned, style)]);
    for line in text::wrap(&line, room) {
        if pad.is_empty() {
            out.push(line);
        } else {
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::raw(pad.to_owned()));
            spans.extend(line.spans);
            out.push(Line::from(spans));
        }
    }
}

fn field(out: &mut Vec<Line<'static>>, label: &str, value: &str, width: usize, theme: &Theme) {
    let line = Line::from(vec![
        Span::styled(format!("{label}: "), theme.fg(Token::Muted)),
        Span::styled(clean(value), theme.fg(Token::Text)),
    ]);
    out.extend(text::wrap(&line, width.max(1)));
}

/// Text as it can be drawn: line breaks kept for wrapping, other control characters and tabs turned to spaces.
fn clean(text: &str) -> String {
    // A program's colour and cursor sequences are dropped whole: turning only their escape byte into a space would
    // leave `[32m` in the log tail.
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|line| {
            if line.contains('\x1b') {
                Cow::Owned(
                    text::ansi_line(line)
                        .spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect(),
                )
            } else {
                Cow::Borrowed(line)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(|c| if c == '\n' || !c.is_control() { c } else { ' ' })
        .collect()
}

#[cfg(test)]
#[path = "detail_tests.rs"]
mod tests;
