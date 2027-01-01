//! The operator's reminders: one list for every project and session, in `<agent dir>/reminders.json`, and the `reminders`
//! tool that gives the model the same list. It is not the model's task list ([`crate::list`]), which belongs to a session.
//!
//! Several sessions and the screen write the one file, so nothing keeps a copy and writes it back: every change is a
//! [`Change`] by item id, applied to the file as it is now, under its write lock ([`RemindersFile::change`]). A file that
//! does not parse is never written over.
//!
//! Nothing of the list goes into a prompt: the model reads it in the tool's results only, so a change to it re-reads no
//! cached text.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, ids};

/// The file's name in the agent directory.
pub const REMINDERS_FILE: &str = "reminders.json";

/// The name the model calls.
pub const REMINDERS_TOOL: &str = "reminders";

/// The longest text of one reminder, in characters.
pub const MAX_TEXT: usize = 2000;

/// The done reminders `list` names; older ones are counted.
const LISTED_DONE: usize = 10;

/// One reminder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reminder {
    /// Stable id: a removed reminder's id is not used again.
    pub id: u64,
    /// What to remember, on one line.
    pub text: String,
    /// Checked off.
    #[serde(default)]
    pub done: bool,
    /// When it was added, unix ms.
    #[serde(default)]
    pub created_at: u64,
    /// When it was checked off, unix ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<u64>,
    /// Fields this build does not know, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The list, as the file holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reminders {
    /// The reminders in the order they were added.
    #[serde(default)]
    pub items: Vec<Reminder>,
    /// The id the next one gets.
    #[serde(default)]
    pub next_id: u64,
    /// Fields this build does not know, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One change to the list. It names a reminder by id, so it can be applied to the list another session has changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A new reminder with this text.
    Add(String),
    /// Check a reminder off, or open it again.
    SetDone {
        /// The reminder.
        id: u64,
        /// Checked off or open.
        done: bool,
    },
    /// Give a reminder another text.
    SetText {
        /// The reminder.
        id: u64,
        /// The new text.
        text: String,
    },
    /// Delete a reminder.
    Remove(u64),
}

/// Why a change was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The text is empty.
    EmptyText,
    /// The text is longer than [`MAX_TEXT`].
    LongText,
    /// No reminder has this id (another session may have deleted it).
    Missing(u64),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyText => write!(f, "a reminder needs a text"),
            Self::LongText => write!(f, "a reminder is at most {MAX_TEXT} characters"),
            Self::Missing(id) => write!(f, "there is no reminder #{id}"),
        }
    }
}

/// `text` as a reminder holds it: one line, trimmed.
fn clean(text: &str) -> std::result::Result<String, Refused> {
    let line: String = text
        .replace("\r\n", " ")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = line.trim();
    if line.is_empty() {
        Err(Refused::EmptyText)
    } else if line.chars().count() > MAX_TEXT {
        Err(Refused::LongText)
    } else {
        Ok(line.to_owned())
    }
}

impl Reminders {
    /// Applies `change` at `now` (unix ms) and returns the id it was about. A refused change leaves the list as it was.
    pub fn apply(&mut self, change: &Change, now: u64) -> std::result::Result<u64, Refused> {
        match change {
            Change::Add(text) => {
                let text = clean(text)?;
                let id = self.free_id();
                self.items.push(Reminder {
                    id,
                    text,
                    done: false,
                    created_at: now,
                    done_at: None,
                    extra: Map::new(),
                });
                self.next_id = id.saturating_add(1);
                Ok(id)
            }
            Change::SetDone { id, done } => {
                let item = self.item_mut(*id)?;
                if item.done != *done {
                    item.done = *done;
                    item.done_at = done.then_some(now);
                }
                Ok(*id)
            }
            Change::SetText { id, text } => {
                let text = clean(text)?;
                self.item_mut(*id)?.text = text;
                Ok(*id)
            }
            Change::Remove(id) => {
                let at = self.position(*id)?;
                // The id stays taken: the next one is past it.
                self.next_id = self.free_id();
                self.items.remove(at);
                Ok(*id)
            }
        }
    }

    /// The reminder `id`.
    pub fn get(&self, id: u64) -> Option<&Reminder> {
        self.items.iter().find(|item| item.id == id)
    }

    /// The reminders as they are shown: the open ones in the order they were added, then the done ones, the last checked
    /// off first.
    pub fn ordered(&self) -> Vec<&Reminder> {
        let mut shown: Vec<&Reminder> = self.items.iter().filter(|item| !item.done).collect();
        let mut done: Vec<&Reminder> = self.items.iter().filter(|item| item.done).collect();
        done.sort_by_key(|item| std::cmp::Reverse((item.done_at, item.id)));
        shown.append(&mut done);
        shown
    }

    /// How many are not done.
    pub fn open(&self) -> usize {
        self.items.iter().filter(|item| !item.done).count()
    }

    fn free_id(&self) -> u64 {
        let past = self.items.iter().map(|item| item.id).max().unwrap_or(0);
        self.next_id.max(past.saturating_add(1))
    }

    fn position(&self, id: u64) -> std::result::Result<usize, Refused> {
        self.items
            .iter()
            .position(|item| item.id == id)
            .ok_or(Refused::Missing(id))
    }

    fn item_mut(&mut self, id: u64) -> std::result::Result<&mut Reminder, Refused> {
        let at = self.position(id)?;
        Ok(&mut self.items[at])
    }
}

/// Why the file could not be read or changed.
#[derive(Debug)]
pub enum FileError {
    /// The change was refused; the file is as it was.
    Refused(Refused),
    /// The file holds something that is not the list. It is left as it is.
    Unreadable {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        why: String,
    },
    /// Reading or writing failed.
    Io {
        /// The file.
        path: PathBuf,
        /// What the system said.
        why: io::Error,
    },
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refused) => write!(f, "{refused}"),
            Self::Unreadable { path, why } => write!(
                f,
                // What happened first: a long path wraps, and a narrow column shows only the first rows.
                "Not a reminders list, so it is left as it is. Fix or move {} ({why})",
                path.display()
            ),
            Self::Io { path, why } => write!(f, "{}: {why}", path.display()),
        }
    }
}

/// The reminders file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemindersFile {
    path: PathBuf,
}

impl RemindersFile {
    /// The list at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The list of the agent directory `dir`.
    pub fn in_dir(dir: &Path) -> Self {
        Self::new(dir.join(REMINDERS_FILE))
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The list as the file holds it now; a missing or empty file is an empty list.
    pub fn load(&self) -> std::result::Result<Reminders, FileError> {
        let text = match spidair_types::open_shared(&self.path).and_then(io::read_to_string) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Reminders::default()),
            Err(e) => return Err(self.io(e)),
        };
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return Ok(Reminders::default());
        }
        serde_json::from_str(text).map_err(|e| FileError::Unreadable {
            path: self.path.clone(),
            why: e.to_string(),
        })
    }

    /// Applies `change` to the file as it is now and returns the list it then holds, with the id the change was about.
    /// The write lock is held from the read to the rename, so no other writer's change is lost.
    pub fn change(&self, change: &Change) -> std::result::Result<(Reminders, u64), FileError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| self.io(e))?;
        }
        let _lock = spidair_types::lock_for_write(&self.path).map_err(|e| self.io(e))?;
        let mut list = self.load()?;
        let id = list.apply(change, ids::now_ms()).map_err(FileError::Refused)?;
        self.write(&list).map_err(|e| self.io(e))?;
        Ok((list, id))
    }

    /// Writes `list` to a temp file beside the file and renames it over it. Only the owner reads it (unix).
    fn write(&self, list: &Reminders) -> io::Result<()> {
        let mut text = serde_json::to_string_pretty(list)?;
        text.push('\n');
        let tmp = spidair_types::temp_beside(&self.path);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options
            .open(&tmp)
            .and_then(|mut file| file.write_all(text.as_bytes()).and_then(|()| file.sync_all()))
            .and_then(|()| spidair_types::replace_file(&tmp, &self.path));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    fn io(&self, why: io::Error) -> FileError {
        FileError::Io {
            path: self.path.clone(),
            why,
        }
    }
}

const DESCRIPTION: &str = "The operator's personal reminders: one list shared by every project and session, shown in the \
Todo tab. It is not your task list (that is `todo`). list: read it. add: put a reminder on it when the operator asks you \
to. done: check one off when you finished what it says or the operator says so (reopen: true opens it again). edit: \
change its text.";

/// The `reminders` tool.
#[derive(Debug, Clone)]
pub struct RemindersTool {
    file: RemindersFile,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ToolAction {
    List,
    Add,
    Done,
    Edit,
}

#[derive(Deserialize)]
struct ToolParams {
    action: ToolAction,
    id: Option<u64>,
    text: Option<String>,
    reopen: Option<bool>,
}

/// The line of `item` as the model reads it: `[x] #3 buy milk`.
fn line(item: &Reminder) -> String {
    format!("[{}] #{} {}", if item.done { "x" } else { " " }, item.id, item.text)
}

/// The list as `list` gives it: the open reminders, then the last done ones.
fn list_text(list: &Reminders) -> String {
    if list.items.is_empty() {
        return "There are no reminders.".to_owned();
    }
    let open = list.open();
    let done = list.items.len() - open;
    let mut lines = vec![format!("Reminders: {open} open, {done} done.")];
    lines.extend(list.ordered().into_iter().take(open + LISTED_DONE).map(line));
    if done > LISTED_DONE {
        lines.push(format!("({} older done ones are not listed)", done - LISTED_DONE));
    }
    lines.join("\n")
}

impl RemindersTool {
    /// The tool on `file`.
    pub fn new(file: RemindersFile) -> Self {
        Self { file }
    }

    fn run(&self, args: Value) -> ToolOutput {
        let params: ToolParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(e) => return ToolOutput::error(format!("Error: invalid reminders arguments: {e}")),
        };
        let change = match (params.action, params.id, params.text) {
            (ToolAction::List, _, _) => {
                return match self.file.load() {
                    Ok(list) => ToolOutput::text(list_text(&list)),
                    Err(e) => ToolOutput::error(format!("Error: {e}")),
                };
            }
            (ToolAction::Add, _, Some(text)) => Change::Add(text),
            (ToolAction::Add, _, None) => return ToolOutput::error("Error: add needs text"),
            (ToolAction::Done, Some(id), _) => Change::SetDone {
                id,
                done: !params.reopen.unwrap_or(false),
            },
            (ToolAction::Done, None, _) => return ToolOutput::error("Error: done needs the id of a reminder"),
            (ToolAction::Edit, Some(id), Some(text)) => Change::SetText { id, text },
            (ToolAction::Edit, _, _) => return ToolOutput::error("Error: edit needs id and text"),
        };
        match self.file.change(&change) {
            Ok((list, id)) => {
                let verb = match change {
                    Change::Add(_) => "Added",
                    Change::SetDone { done: true, .. } => "Checked off",
                    Change::SetDone { done: false, .. } => "Opened again",
                    _ => "Changed",
                };
                let item = list.get(id).map_or_else(String::new, line);
                ToolOutput::text(format!("{verb}: {item}\n{} open.", list.open()))
            }
            Err(e) => ToolOutput::error(format!("Error: {e}")),
        }
    }
}

impl Tool for RemindersTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: REMINDERS_TOOL.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "add", "done", "edit"]},
                    "id": {"type": "number", "description": "The reminder, for done and edit (the number after #)."},
                    "text": {"type": "string", "description": "The reminder's text, for add and edit."},
                    "reopen": {"type": "boolean", "description": "With done: open a checked reminder again."}
                },
                "required": ["action"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(self.run(args)))))
    }
}

#[cfg(test)]
#[path = "reminders_tests.rs"]
mod tests;
