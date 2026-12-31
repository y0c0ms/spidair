//! Session commands of the interactive mode: `/fork`, `/clone`, `/rename`, `/reload`, `/session`, `/login`, `/logout`.
//!
//! `/fork` and `/clone` write a new session file (Pi's `createBranchedSession`) and hand it to the caller as a
//! [`Branch`]; the caller moves the conversation onto it (the `/new` reset). `/login` is in `cmd_login`. `/logout` removes
//! the stored credentials of a provider.
//! `/reload` re-reads the agent dir's files and says what changed; the running agent keeps what it started with.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Map, Value};
use spidair::config::{AgentDir, Config, Env};
use spidair_session::{Entry, Session, SessionStats};
use spidair_tui::app::UiRequest;
use spidair_tui::source::history_events;
use spidair_tui::widgets::Level;
use spidair_types::{AgentEvent, ContentBlock, Error, Message, Result, TextContent};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::compact_host::{SharedSession, lock};
use crate::older_history::SessionHistory;

/// Messages of a resumed session sent to the screen per request: enough to fill a screen several times over, so the UI
/// thread draws between two of them rather than after the whole file.
const HISTORY_CHUNK: usize = 64;

/// A resume shows at least this many entries, even right after a compaction that kept nothing.
const SHOWN_MIN: usize = 64;

/// Sends the conversation of the session in `shared` to the screen, so it is shown first (see [`replay`]): from the
/// context's start on. What came before stays in the file; the screen gets a reader of it ([`SessionHistory`]) and reads it
/// when the view scrolls up to it or searches, so a long session does not hold its history in memory.
pub(crate) fn replay_session(shared: &SharedSession, ui: &UnboundedSender<UiRequest>) {
    let (branch, from, older, todo) = {
        let session = lock(shared);
        let shown = session.shown_from(SHOWN_MIN);
        let older = (shown > 0).then(|| SessionHistory::new(session.older_entries(shown)));
        // The todo list is restored from the history shown; its last result may be in the part that is not.
        let todo = older.is_some().then(|| crate::todo::session_state(&session));
        let from = session.context_start().saturating_sub(shown);
        (session.path_reader_from(shown), from, older, todo)
    };
    replay(branch, from, ui);
    if let Some(older) = older {
        ui.send(UiRequest::OlderHistory(Box::new(older))).ok();
    }
    if let Some(state) = todo.filter(|state| !state.items.is_empty()) {
        ui.send(UiRequest::SetTodo(Box::new(state))).ok();
    }
}

/// Sends the conversation of a resumed session to the screen, so it is shown first.
///
/// The active branch is read from the file as it is sent, in chunks: the screen starts filling while the rest of the branch
/// is still being read (see [`App::load_history`](spidair_tui::app::App::load_history) for what history does not do). The
/// entries before `from`, the context start, are not in the model's context any more: their tool output is replaced by a
/// line that says how much was left out, so a compacted session does not hold all of its output on the screen.
pub(crate) fn replay(branch: impl IntoIterator<Item = Entry>, from: usize, ui: &UnboundedSender<UiRequest>) {
    spidair_types::startup_mark("replay_start");
    let mut events: Vec<AgentEvent> = Vec::with_capacity(HISTORY_CHUNK);
    let mut messages = 0;
    for (position, entry) in branch.into_iter().enumerate() {
        let Entry::Message(mut entry) = entry else {
            continue;
        };
        if position < from {
            omit_output(&mut entry.message);
        }
        history_events(entry.message, &mut events);
        messages += 1;
        if messages == HISTORY_CHUNK {
            ui.send(UiRequest::AppendHistory(std::mem::take(&mut events))).ok();
            messages = 0;
        }
    }
    ui.send(UiRequest::AppendHistory(events)).ok();
    spidair_types::startup_mark("replay_sent");
}

/// What a resume keeps of a tool result that is no longer in the model's context: a text line with the bytes of text left
/// out and where they are (a search does not find them), and no details. The todo result is kept whole: a resume restores
/// the todo list from its details.
pub(crate) fn omit_output(message: &mut Message) {
    let Message::ToolResult(result) = message else {
        return;
    };
    if result.tool_name == spidair_todo::TOOL_NAME {
        return;
    }
    let bytes: usize = result
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.len(),
            _ => 0,
        })
        .sum();
    result.content = vec![ContentBlock::Text(TextContent {
        // Short enough for one row of a call's box in a 60 column terminal.
        text: format!("output not loaded: {bytes} bytes in the session file"),
        ..TextContent::default()
    })];
    result.details = None;
}

/// Notice of the session commands when this run keeps no session file (`--no-session`).
const NO_FILE: &str = "Not available: this run has no session file (--no-session).";
/// Files `/reload` re-reads, in the agent dir.
const RELOADED: &[&str] = &["settings.json", "auth.json", "keybindings.json"];
/// Length of a user message in the `/fork` list.
const PREVIEW_CHARS: usize = 80;

/// Digests of the reloaded files at the last `/reload` (`None`: the file was missing).
static LAST_READ: Mutex<Option<Vec<Option<u64>>>> = Mutex::new(None);

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// Shows a select of `items`; `then` gets the index of the chosen one, when one is chosen.
fn pick(ui: &UnboundedSender<UiRequest>, title: &str, items: Vec<String>, then: impl FnOnce(usize) + Send + 'static) {
    let (reply, chosen) = oneshot::channel();
    let request = UiRequest::Select {
        title: title.to_owned(),
        items,
        reply,
    };
    if ui.send(request).is_err() {
        return;
    }
    tokio::spawn(async move {
        if let Ok(Some(index)) = chosen.await {
            then(index);
        }
    });
}

/// A session `/fork` or `/clone` made, for the caller to go on with: `editor` is the text to put back in the editor
/// (the chosen message, for `/fork`), `notice` says where the file is.
pub(crate) struct Branch {
    pub(crate) session: Session,
    pub(crate) editor: Option<String>,
    pub(crate) notice: String,
}

/// `/fork`: pick a user message; the fork is the session up to the message before it, in a new file. `on_branch`
/// gets the fork with the chosen message's text.
pub(crate) fn fork(
    ui: &UnboundedSender<UiRequest>,
    session: Option<&SharedSession>,
    on_branch: impl FnOnce(Branch) + Send + 'static,
) {
    let Some(shared) = session else {
        return notify(ui, NO_FILE, Level::Error);
    };
    let users: Vec<(Option<String>, String)> = match lock(shared).entries() {
        Ok(entries) => entries
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Message(m) => match &m.message {
                    // Without the voice note and the workspace brief: neither is part of what is forked from.
                    Message::User(u) => Some((
                        m.parent_id.clone(),
                        prompt_text(spidair_types::without_voice_note(&u.content.text())).to_owned(),
                    )),
                    _ => None,
                },
                _ => None,
            })
            .collect(),
        Err(e) => return notify(ui, format!("Fork not started: {e}"), Level::Error),
    };
    if users.is_empty() {
        return notify(ui, "Nothing to fork from: no messages yet.", Level::Info);
    }
    let labels = users.iter().map(|(_, text)| preview(text)).collect();
    let shared = shared.clone();
    let answer = ui.clone();
    pick(ui, "Fork from which message?", labels, move |index| {
        let (parent, text) = &users[index];
        match branch_file(&shared, parent.as_deref()) {
            Ok(session) => on_branch(Branch {
                notice: format!("Forked to {}.", session.path().display()),
                session,
                editor: Some(text.clone()),
            }),
            Err(e) => notify(&answer, format!("Fork not created: {e}"), Level::Error),
        }
    });
}

/// `/clone`: the session at the current position, in a new file, handed to `on_branch`.
pub(crate) fn clone_session(
    ui: &UnboundedSender<UiRequest>,
    session: Option<&SharedSession>,
    on_branch: impl FnOnce(Branch),
) {
    let Some(shared) = session else {
        return notify(ui, NO_FILE, Level::Error);
    };
    let leaf = {
        let session = lock(shared);
        if session.is_empty() {
            return notify(ui, "Nothing to clone yet: no messages.", Level::Info);
        }
        session.leaf_id().map(str::to_owned)
    };
    match branch_file(shared, leaf.as_deref()) {
        Ok(session) => on_branch(Branch {
            notice: format!("Cloned to {}.", session.path().display()),
            session,
            editor: None,
        }),
        Err(e) => notify(ui, format!("Clone not created: {e}"), Level::Error),
    }
}

/// The text of a user prompt without the workspace brief the engine appended to the session's first prompt (see
/// `spidair_brief::add_brief`): the editor gets what the user typed. The cut is the transcript's rule (`brief::split`).
pub(crate) fn prompt_text(stored: &str) -> &str {
    const BRIEF_OPEN: &str = "\n\n<workspace>\n";
    if !stored.trim_end().ends_with("</workspace>") {
        return stored;
    }
    stored.rfind(BRIEF_OPEN).map_or(stored, |at| &stored[..at])
}

/// The path to `leaf` written into a new file next to the session's.
fn branch_file(shared: &SharedSession, leaf: Option<&str>) -> Result<Session> {
    let mut session = lock(shared);
    session.save_unsaved()?;
    let dir = session.path().parent().unwrap_or_else(|| Path::new("."));
    session.branch_to_new_file(dir, leaf)
}

/// The first line of a message, cut to [`PREVIEW_CHARS`] characters.
fn preview(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= PREVIEW_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(PREVIEW_CHARS).collect();
    format!("{cut}…")
}

/// `/rename` (no name: the current one) and `/rename <name>`.
pub(crate) fn name(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>, name: &str) {
    let Some(shared) = session else {
        return notify(ui, NO_FILE, Level::Error);
    };
    let name = name.trim();
    if name.is_empty() {
        return match lock(shared).session_name() {
            Ok(Some(current)) => notify(ui, format!("Session name: {current}"), Level::Info),
            Ok(None) => notify(ui, "Usage: /rename <name>", Level::Warning),
            Err(e) => notify(ui, format!("Session name not read: {e}"), Level::Error),
        };
    }
    match lock(shared).set_session_name(name) {
        Ok(_) => notify(ui, format!("Session name set: {name}"), Level::Info),
        Err(e) => notify(ui, format!("Session name not saved: {e}"), Level::Error),
    }
}

/// `/reload`: re-reads the agent dir's files and reports which changed.
pub(crate) fn reload(ui: &UnboundedSender<UiRequest>) {
    let dir = match AgentDir::locate() {
        Ok(dir) => dir,
        Err(e) => return notify(ui, format!("Reload failed: {e}"), Level::Error),
    };
    reload_in(ui, &dir);
}

fn reload_in(ui: &UnboundedSender<UiRequest>, dir: &AgentDir) {
    // A reload is asked for, so a broken settings.json is reported here; at startup `Config::load` uses the defaults instead.
    let checked = spidair_config::Settings::load(&dir.path().join("settings.json"))
        .and_then(|_| Config::load(dir.clone(), Env::process()));
    if let Err(e) = checked {
        return notify(ui, format!("Reload failed: {e}"), Level::Error);
    }
    let digests: Vec<Option<u64>> = RELOADED
        .iter()
        .map(|file| std::fs::read(dir.path().join(file)).ok().map(|bytes| digest(&bytes)))
        .collect();
    let mut last = LAST_READ.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed: Vec<&str> = match last.as_ref() {
        Some(before) => RELOADED
            .iter()
            .zip(before.iter().zip(&digests))
            .filter(|(_, (a, b))| a != b)
            .map(|(file, _)| *file)
            .collect(),
        None => Vec::new(),
    };
    let first = last.is_none();
    *last = Some(digests);
    drop(last);
    let what = if first {
        "Read settings.json, auth.json and keybindings.json (the first reload has nothing to compare with).".to_owned()
    } else if changed.is_empty() {
        "Re-read settings.json, auth.json and keybindings.json: no changes.".to_owned()
    } else {
        format!("Re-read; changed: {}.", changed.join(", "))
    };
    notify(
        ui,
        format!("{what} The running agent keeps its settings; the model list and credentials apply after a restart."),
        Level::Info,
    );
}

fn digest(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// `/session`: the name, file, id, message counts, token usage and cost of the session.
pub(crate) fn session_info(ui: &UnboundedSender<UiRequest>, session: Option<&SharedSession>) {
    let Some(shared) = session else {
        return notify(ui, NO_FILE, Level::Error);
    };
    let session = lock(shared);
    match (session.stats(), session.session_name()) {
        (Ok(stats), Ok(name)) => {
            let info = SessionLine {
                name,
                file: session.path().display().to_string(),
                id: session.id().to_owned(),
                stats,
            };
            let report = UiRequest::Report {
                title: "This session".to_owned(),
                lines: info.lines(),
            };
            ui.send(report).ok();
        }
        (Err(e), _) | (_, Err(e)) => notify(ui, format!("Session info not read: {e}"), Level::Error),
    }
}

/// What `/session` shows: Pi's sections, one on each line.
struct SessionLine {
    name: Option<String>,
    file: String,
    id: String,
    stats: SessionStats,
}

impl SessionLine {
    fn lines(&self) -> Vec<String> {
        let s = &self.stats;
        // Pi's "Input" is the whole prompt: uncached input plus the cache reads and writes.
        let prompt = s.input + s.cache_read + s.cache_write;
        let name = self.name.as_deref().map(|name| format!("Name      {name}"));
        let rest = [
            format!(
                "Messages  {} (user {}, assistant {}, tool calls {}, tool results {})",
                s.messages, s.user, s.assistant, s.tool_calls, s.tool_results
            ),
            format!(
                "Tokens    input {prompt} (cached {}, written {}), output {}, total {}",
                s.cache_read, s.cache_write, s.output, s.total_tokens
            ),
            format!("Cost      ${:.3}", s.cost),
            format!("ID        {}", self.id),
            format!("File      {}", self.file),
        ];
        name.into_iter().chain(rest).collect()
    }
}

/// `/logout [provider]`: removes the stored credentials of the provider; a list of the stored ones when none is given.
pub(crate) fn logout(ui: &UnboundedSender<UiRequest>, provider: &str) {
    let dir = match AgentDir::locate() {
        Ok(dir) => dir,
        Err(e) => return notify(ui, format!("Logout failed: {e}"), Level::Error),
    };
    logout_in(ui, &dir, provider);
}

fn logout_in(ui: &UnboundedSender<UiRequest>, dir: &AgentDir, provider: &str) {
    if spidair_provider::external::get(provider).is_some() {
        return notify(
            ui,
            format!("{provider} keeps its own sign-in: log out in the provider"),
            Level::Info,
        );
    }
    let path = dir.path().join("auth.json");
    let stored = match read_auth(&path) {
        Ok(map) => map,
        Err(e) => return notify(ui, format!("Logout failed: {e}"), Level::Error),
    };
    if !provider.is_empty() {
        return remove_stored(ui, &path, provider);
    }
    let names: Vec<String> = stored.keys().cloned().collect();
    if names.is_empty() {
        return notify(ui, "No stored credentials to remove.", Level::Info);
    }
    let answer = ui.clone();
    let chosen = names.clone();
    pick(ui, "Logout from which provider?", names, move |index| {
        remove_stored(&answer, &path, &chosen[index]);
    });
}

/// Removes `provider`'s entry under the `auth.json` lock (Pi's); the file is only written when there was an entry.
fn remove_stored(ui: &UnboundedSender<UiRequest>, path: &Path, provider: &str) {
    if read_auth(path).is_ok_and(|map| !map.contains_key(provider)) {
        return notify(ui, format!("No stored credentials for {provider}."), Level::Info);
    }
    match crate::oauth::update_store(path, |map| Ok(map.remove(provider).is_some())) {
        Ok(true) => notify(
            ui,
            format!("Logged out of {provider}: stored credentials removed. Restart spidair to apply."),
            Level::Info,
        ),
        Ok(false) => notify(ui, format!("No stored credentials for {provider}."), Level::Info),
        Err(e) => notify(ui, format!("Logout failed: {e}"), Level::Error),
    }
}

/// `auth.json` as an object; a missing file is empty. Errors name the file, never a value.
fn read_auth(path: &Path) -> Result<Map<String, Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(Error::Config("auth.json: expected an object".into())),
        Err(e) => Err(Error::Config(format!("auth.json: invalid JSON at line {}", e.line()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_session::Session;
    use spidair_types::{AssistantMessage, Cost, Message, StopReason, ToolCall, ToolResultMessage, Usage, UserMessage};
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::mpsc::unbounded_channel;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Cell;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use spidair_tui::app::App;
    use spidair_tui::theme::Theme;
    use spidair_tui::transcript::OlderHistory;

    fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> Vec<(String, Level)> {
        let mut out = Vec::new();
        while let Ok(req) = rx.try_recv() {
            if let UiRequest::Notify { text, level } = req {
                out.push((text, level));
            }
        }
        out
    }

    fn shared_with(dir: &Path, texts: &[&str]) -> SharedSession {
        let mut session = Session::create(dir, dir).unwrap();
        for t in texts {
            session.append_message(Message::User(UserMessage::new(*t))).unwrap();
        }
        Arc::new(Mutex::new(session))
    }

    #[tokio::test]
    async fn a_fork_of_the_first_prompt_leaves_the_workspace_brief_out_of_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let typed = "read notes.md\n\nand sum it up";
        let shared = shared_with(
            dir.path(),
            &[&format!("{typed}\n\n<workspace>\nnotes.md:\nthe notes\n</workspace>")],
        );
        let (ui, mut rx) = unbounded_channel();
        let (given, mut got) = unbounded_channel();
        fork(&ui, Some(&shared), move |b| given.send(b).unwrap());
        let Some(UiRequest::Select { reply, .. }) = rx.recv().await else {
            panic!("the message list");
        };
        reply.send(Some(0)).unwrap();
        let branch = got.recv().await.expect("the fork is handed over");
        assert_eq!(branch.editor.as_deref(), Some(typed));
    }

    #[test]
    fn name_without_argument_shows_the_name_or_the_usage() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with(dir.path(), &["hi"]);
        let (ui, mut rx) = unbounded_channel();
        name(&ui, Some(&shared), "");
        assert_eq!(drain(&mut rx), [("Usage: /rename <name>".to_owned(), Level::Warning)]);
        name(&ui, Some(&shared), "  refactor auth ");
        name(&ui, Some(&shared), "");
        assert_eq!(
            drain(&mut rx),
            [
                ("Session name set: refactor auth".to_owned(), Level::Info),
                ("Session name: refactor auth".to_owned(), Level::Info),
            ]
        );
    }

    #[test]
    fn no_session_file_is_a_notice() {
        let (ui, mut rx) = unbounded_channel();
        name(&ui, None, "x");
        fork(&ui, None, |_| panic!("no branch without a session"));
        clone_session(&ui, None, |_| panic!("no branch without a session"));
        session_info(&ui, None);
        let notice = (
            "Not available: this run has no session file (--no-session).".to_owned(),
            Level::Error,
        );
        assert_eq!(drain(&mut rx), vec![notice; 4]);
    }

    #[test]
    fn clone_writes_a_linked_file_and_hands_it_over() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with(dir.path(), &["one", "two"]);
        let (ui, mut rx) = unbounded_channel();
        let (given, got) = std::sync::mpsc::channel();
        clone_session(&ui, Some(&shared), move |b| given.send(b).unwrap());
        assert!(
            drain(&mut rx).is_empty(),
            "the caller says what it did, not this function"
        );
        let branch = got.try_recv().expect("the clone is handed over");
        assert!(branch.notice.starts_with("Cloned to "), "{}", branch.notice);
        assert_eq!(branch.editor, None, "/clone puts no text in the editor");
        assert_eq!(branch.session.user_messages().unwrap().len(), 2);
        // Session files only: each open session also keeps its `.lock` sidecar in the folder.
        let sessions = dir.path().read_dir().unwrap().filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        });
        assert_eq!(sessions.count(), 2);
    }

    #[test]
    fn clone_of_an_empty_session_is_a_notice_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with(dir.path(), &[]);
        let (ui, mut rx) = unbounded_channel();
        clone_session(&ui, Some(&shared), |_| panic!("an empty session has no clone"));
        assert_eq!(
            drain(&mut rx),
            [("Nothing to clone yet: no messages.".to_owned(), Level::Info)]
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn session_info_reports_counts_and_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with(dir.path(), &["one"]);
        let answer = AssistantMessage {
            usage: Usage {
                input: 10,
                output: 40_000,
                cache_read: 200,
                cache_write: 3_000,
                total_tokens: 43_210,
                cost: Cost {
                    total: 0.125,
                    ..Cost::default()
                },
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        lock(&shared).append_message(Message::Assistant(answer)).unwrap();
        let (ui, mut rx) = unbounded_channel();
        session_info(&ui, Some(&shared));
        let Ok(UiRequest::Report { lines, .. }) = rx.try_recv() else {
            panic!("a report");
        };
        let text = lines.join("\n");
        assert!(text.contains("Messages  2 (user 1, assistant 1"), "{text}");
        // Pi's input is the whole prompt: 10 uncached, 200 read from the cache and 3000 written to it.
        assert!(
            text.contains(
                "Tokens    input 3210 (cached 200, written 3000), output 40000, total 43210\nCost      $0.125\n"
            ),
            "{text}"
        );
        assert!(!text.contains("Name"), "no name is set: {text}");
    }

    #[test]
    fn reload_reports_changes_between_reads() {
        let dir = tempfile::tempdir().unwrap();
        let agent = AgentDir::new(dir.path());
        let (ui, mut rx) = unbounded_channel();
        reload_in(&ui, &agent);
        std::fs::write(dir.path().join("settings.json"), r#"{"defaultThinkingLevel":"low"}"#).unwrap();
        reload_in(&ui, &agent);
        let notes = drain(&mut rx);
        assert!(notes[0].0.contains("first reload"), "{notes:?}");
        assert!(notes[1].0.contains("changed: settings.json."), "{notes:?}");
        assert!(
            notes[1].0.contains("restart"),
            "the model list needs a restart: {notes:?}"
        );
    }

    #[test]
    fn reload_of_an_invalid_settings_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), "{ not json").unwrap();
        let (ui, mut rx) = unbounded_channel();
        reload_in(&ui, &AgentDir::new(dir.path()));
        assert_eq!(drain(&mut rx)[0].1, Level::Error);
    }

    #[tokio::test]
    async fn fork_hands_over_the_session_up_to_the_chosen_message_and_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with(dir.path(), &["one", "two"]);
        let (ui, mut rx) = unbounded_channel();
        let (given, mut got) = unbounded_channel();
        fork(&ui, Some(&shared), move |b| given.send(b).unwrap());
        let Some(UiRequest::Select { reply, items, .. }) = rx.recv().await else {
            panic!("the message list");
        };
        assert_eq!(items, ["one", "two"]);
        reply.send(Some(1)).unwrap();
        let branch = got.recv().await.expect("the fork is handed over");
        assert_eq!(
            branch.editor.as_deref(),
            Some("two"),
            "/fork puts the chosen text in the editor"
        );
        assert_eq!(
            branch.session.user_messages().unwrap().len(),
            1,
            "the session up to the message before it"
        );
        assert!(branch.notice.starts_with("Forked to "), "{}", branch.notice);
    }

    #[test]
    fn logout_removes_only_the_named_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"openai":{"type":"api_key","key":"sk-test"},"groq":{"type":"api_key","key":"gk"}}"#,
        )
        .unwrap();
        let agent = AgentDir::new(dir.path());
        let (ui, mut rx) = unbounded_channel();
        logout_in(&ui, &agent, "openai");
        let left: Map<String, Value> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(left.keys().collect::<Vec<_>>(), ["groq"]);
        logout_in(&ui, &agent, "openai");
        let notes = drain(&mut rx);
        assert!(notes[0].0.starts_with("Logged out of openai"), "{notes:?}");
        assert_eq!(notes[1].0, "No stored credentials for openai.");
        assert!(!notes.iter().any(|n| n.0.contains("sk-test")), "no key is ever shown");
    }

    #[test]
    fn logging_out_of_an_external_provider_points_to_the_provider() {
        let name = "fake-logout-external";
        spidair_provider::external::register(spidair_provider::external::ExternalProvider::new(
            spidair_provider::external::ExternalSpec::new(name, "node"),
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let before = r#"{"openai":{"type":"api_key","key":"sk-test"}}"#;
        std::fs::write(&path, before).unwrap();
        let (ui, mut rx) = unbounded_channel();
        logout_in(&ui, &AgentDir::new(dir.path()), name);
        assert_eq!(
            drain(&mut rx),
            [(
                format!("{name} keeps its own sign-in: log out in the provider"),
                Level::Info
            )]
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn logout_without_a_file_has_nothing_to_remove() {
        let dir = tempfile::tempdir().unwrap();
        let (ui, mut rx) = unbounded_channel();
        logout_in(&ui, &AgentDir::new(dir.path()), "openai");
        assert_eq!(
            drain(&mut rx),
            [("No stored credentials for openai.".to_owned(), Level::Info)]
        );
        assert!(!dir.path().join("auth.json").exists());
    }

    #[test]
    fn preview_is_the_first_line_cut_to_length() {
        assert_eq!(preview("  first\nsecond "), "first");
        let long = "x".repeat(PREVIEW_CHARS + 5);
        assert_eq!(preview(&long).chars().count(), PREVIEW_CHARS + 1);
    }

    /// Rounds of the big-session fixture: a prompt, a bash call and its output of about [`OUTPUT_BYTES`].
    const ROUNDS: usize = 300;
    const OUTPUT_BYTES: usize = 100_000;

    /// The output of round `round` of the fixture: whole lines of [`OUTPUT_BYTES`] or a little less.
    fn round_output(round: usize) -> String {
        let line = format!("round {round:04}: build output that fills a screen of log lines\n");
        line.repeat(OUTPUT_BYTES / line.len())
    }

    /// A session of `rounds` tool rounds (see [`round_output`]). With `compaction` = `(after, kept)`, a compaction follows
    /// round `after` and keeps the context from round `kept` on: the rounds before it are not in the model's context.
    fn session_of(dir: &Path, rounds: usize, compaction: Option<(usize, usize)>) -> SharedSession {
        let mut session = Session::create(dir, dir).unwrap();
        let mut prompts: Vec<String> = Vec::new();
        for round in 0..rounds {
            if let Some((_, kept)) = compaction.filter(|&(after, _)| after == round) {
                session
                    .append_compaction(spidair_session::NewCompaction {
                        summary: "the rounds before, summarised".into(),
                        first_kept_entry_id: Some(prompts[kept].clone()),
                        tokens_before: 1,
                        ..Default::default()
                    })
                    .unwrap();
            }
            prompts.push(
                session
                    .append_message(Message::User(UserMessage::new(format!("prompt {round}"))))
                    .unwrap(),
            );
            let call = ToolCall::new(
                format!("call-{round}"),
                "bash",
                serde_json::json!({"command": "cat build.log"}),
            );
            session
                .append_message(Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::ToolCall(call)],
                    stop_reason: StopReason::ToolUse,
                    ..Default::default()
                }))
                .unwrap();
            session
                .append_message(Message::ToolResult(ToolResultMessage {
                    tool_call_id: format!("call-{round}"),
                    tool_name: "bash".into(),
                    content: vec![ContentBlock::Text(TextContent {
                        text: round_output(round),
                        ..Default::default()
                    })],
                    timestamp: 1_700_000_000_000 + round as u64,
                    ..Default::default()
                }))
                .unwrap();
        }
        Arc::new(Mutex::new(session))
    }

    /// The text of the tool results the events a replay sent carry: the omitted ones, and the output kept in full.
    fn replayed_results(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(req) = rx.try_recv() {
            if let UiRequest::AppendHistory(events) = req {
                texts.extend(events.into_iter().flat_map(result_texts));
            }
        }
        texts
    }

    /// The text blocks of the tool result an event ends, if it ends one.
    fn result_texts(event: AgentEvent) -> Vec<String> {
        let AgentEvent::MessageEnd { message } = event else {
            return Vec::new();
        };
        let Message::ToolResult(result) = *message else {
            return Vec::new();
        };
        result
            .content
            .into_iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect()
    }

    /// A resume reads the branch as it sends it: the first chunk of history is sent before the reader has read the
    /// whole branch, so a long session does not hold a `Vec` of all its entries.
    #[test]
    fn a_resume_sends_the_branch_as_it_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let total = lock(&shared).path_reader().count();
        let (tx, rx) = unbounded_channel();
        // The channel is drained as the reader goes: each arrival is noted with the number of entries read so far.
        let rx = std::cell::RefCell::new(rx);
        let read = std::cell::Cell::new(0);
        let arrivals = std::cell::RefCell::new(Vec::new());
        let branch = lock(&shared).path_reader().inspect(|_| {
            read.set(read.get() + 1);
            while rx.borrow_mut().try_recv().is_ok() {
                arrivals.borrow_mut().push(read.get());
            }
        });
        let from = lock(&shared).context_start();
        replay(branch, from, &tx);
        while rx.borrow_mut().try_recv().is_ok() {
            arrivals.borrow_mut().push(read.get());
        }
        let arrivals = arrivals.into_inner();
        assert!(arrivals.len() > 1, "the history comes in chunks: {arrivals:?}");
        assert!(
            arrivals[0] <= HISTORY_CHUNK + 1,
            "the first chunk is sent after its own messages, not after the branch: {arrivals:?} of {total} entries"
        );
    }

    /// The screen holds the output of the rounds the model still sees, and a line for each round before them that it
    /// reads from the store: a compacted 30 MB session holds 3 MB of tool output, not 30 MB.
    #[test]
    fn the_output_of_a_compacted_session_is_not_held_by_the_screen() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let (tx, mut rx) = unbounded_channel();
        replay_session(&shared, &tx);
        drop(tx);
        let (shown, older) = resumed(&mut rx);
        let texts: Vec<String> = [older, shown].concat().into_iter().flat_map(result_texts).collect();
        let kept: Vec<&String> = texts.iter().filter(|t| t.starts_with("round ")).collect();
        let omitted = texts.iter().filter(|t| t.starts_with("output not loaded: ")).count();
        let held: usize = kept.iter().map(|t| t.len()).sum();
        assert_eq!(kept.len(), ROUNDS - 270, "the rounds of the context, in full");
        assert_eq!(held, (ROUNDS - 270) * round_output(0).len(), "bytes held on the screen");
        assert_eq!(omitted, 270, "one line for each round before the context");
        assert_eq!(*kept.last().unwrap(), &round_output(ROUNDS - 1));
        assert!(
            texts
                .iter()
                .any(|t| t == &format!("output not loaded: {} bytes in the session file", round_output(0).len()))
        );
    }

    /// Every event of a stored history, oldest first.
    fn read_all(mut store: Box<dyn OlderHistory>) -> Vec<AgentEvent> {
        let mut all = Vec::new();
        let mut end = store.end();
        while end > 0 {
            let piece = store.read_before(end);
            assert_eq!(piece.missing, 0);
            all.splice(0..0, piece.events);
            end = piece.start;
        }
        all
    }

    /// What a resume sends the screen: the events shown at once, and every event of the stored history, oldest first.
    fn resumed(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> (Vec<AgentEvent>, Vec<AgentEvent>) {
        let mut shown = Vec::new();
        let mut older = Vec::new();
        while let Ok(req) = rx.try_recv() {
            match req {
                UiRequest::AppendHistory(events) => shown.extend(events),
                UiRequest::OlderHistory(store) => older = read_all(store),
                _ => {}
            }
        }
        (shown, older)
    }

    /// A resume parses the context and not the history before it: what it reads does not grow with the file. The rest is
    /// there for the screen to read, and the two together are the events the whole branch gives, in order.
    #[test]
    fn a_resume_reads_from_the_context_and_the_stored_history_holds_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let file = std::fs::metadata(lock(&shared).path()).unwrap().len();
        let (tx, mut rx) = unbounded_channel();
        let (read, ()) = bytes_read(|| replay_session(&shared, &tx));
        // 30 of the 300 rounds are in the context, and the shown part reaches back to an answer before them.
        assert!(read < file / 8, "{read} of {file} bytes read by the resume");
        let (shown, older) = resumed(&mut rx);
        assert!(!older.is_empty(), "the history before the context is stored");
        let (tx, mut rx) = unbounded_channel();
        let branch = lock(&shared).path_reader();
        let from = lock(&shared).context_start();
        replay(branch, from, &tx);
        let (whole, _) = resumed(&mut rx);
        // Not `assert_eq`: a failure would print 30 MB twice.
        assert!([older, shown].concat() == whole, "the two parts are the whole history");
    }

    /// The todo list comes back though its last result is before the last compaction, where the screen loads nothing.
    #[test]
    fn a_resume_restores_the_todo_list_from_before_the_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), 0, None);
        let state = serde_json::json!({"items": [{"id": 1, "text": "ship it", "status": "pending"}], "nextId": 2});
        lock(&shared)
            .append_message(Message::ToolResult(ToolResultMessage {
                tool_call_id: "todo-1".into(),
                tool_name: spidair_todo::TOOL_NAME.into(),
                details: Some(serde_json::json!({"action": "set", "state": state})),
                ..Default::default()
            }))
            .unwrap();
        for n in 0..100 {
            let mut session = lock(&shared);
            session
                .append_message(Message::User(UserMessage::new(format!("prompt {n}"))))
                .unwrap();
            session
                .append_message(Message::Assistant(AssistantMessage::default()))
                .unwrap();
        }
        lock(&shared)
            .append_compaction(spidair_session::NewCompaction {
                summary: "nothing kept".into(),
                ..Default::default()
            })
            .unwrap();
        let (tx, mut rx) = unbounded_channel();
        replay_session(&shared, &tx);
        let todo = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|req| match req {
            UiRequest::SetTodo(state) => Some(state),
            _ => None,
        });
        assert_eq!(todo.expect("the list is sent").items[0].text, "ship it");
    }

    /// The bytes of session files this thread reads while `f` runs.
    fn bytes_read<T>(f: impl FnOnce() -> T) -> (u64, T) {
        let read = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = std::rc::Rc::clone(&read);
        let result =
            spidair_session::with_load_progress(std::rc::Rc::new(move |bytes| counter.set(counter.get() + bytes)), f);
        (read.get(), result)
    }

    /// The app a resume of `shared` gives, drawn once at 100x30.
    fn resumed_app(shared: &SharedSession) -> App {
        let (tx, mut rx) = unbounded_channel();
        replay_session(shared, &tx);
        let mut app = App::new(Theme::default());
        while let Ok(req) = rx.try_recv() {
            app.handle_ui(req, Instant::now());
        }
        screen(&mut app);
        app
    }

    /// The app's screen at 100x30.
    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        term.draw(|frame| app.draw(frame)).unwrap();
        let cells = term.backend().buffer().content().iter();
        cells.map(Cell::symbol).collect()
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    }

    /// Paging up on a resumed session goes past the last compaction to the first entry of the file.
    #[test]
    fn scrolling_a_resumed_session_up_goes_past_the_compaction_to_the_first_entry() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let file = std::fs::metadata(lock(&shared).path()).unwrap().len();
        let (read, mut app) = bytes_read(|| resumed_app(&shared));
        assert!(read < file / 8, "{read} of {file} bytes read by the resume");
        assert!(!screen(&mut app).contains("prompt 0 "));
        let (read, found) = bytes_read(|| {
            (0..2000).any(|_| {
                press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
                screen(&mut app).contains("prompt 0 ")
            })
        });
        assert!(found, "paging up never reached the first entry:\n{}", screen(&mut app));
        assert!(
            read > file / 2,
            "the history was read on the way up: {read} of {file} bytes"
        );
    }

    /// A search finds a prompt that only the stored history holds.
    #[test]
    fn a_search_on_a_resumed_session_finds_an_entry_before_the_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let file = std::fs::metadata(lock(&shared).path()).unwrap().len();
        let (read, mut app) = bytes_read(|| resumed_app(&shared));
        assert!(read < file / 8, "{read} of {file} bytes read by the resume");
        press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
        for c in "prompt 7".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        // The history is read from the file after a frame has said so.
        let shown = screen(&mut app);
        assert!(shown.contains("reading history"), "{shown}");
        let (read, ()) = bytes_read(|| app.tick(Instant::now()));
        assert!(read > file / 2, "the search read the history: {read} of {file} bytes");
        // "prompt 7" and "prompt 70" to "prompt 79": the first is the oldest, before the compaction.
        let shown = screen(&mut app);
        assert!(shown.contains("prompt 7 "), "{shown}");
        assert!(shown.contains("1/11"), "{shown}");
    }

    /// The session file is replaced or cut after the resume: scrolling up says that the older history cannot be read, once,
    /// and what the resume loaded stays.
    #[test]
    fn a_session_file_replaced_after_the_resume_is_told_when_scrolling_up() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), ROUNDS, Some((280, 270)));
        let mut app = resumed_app(&shared);
        let path = lock(&shared).path().to_owned();
        let older = lock(&shared).shown_from(SHOWN_MIN);
        drop(shared);
        std::fs::write(&path, "another file\n").unwrap();
        let told = format!("{older} older entries could not be read from the session file");
        let found = (0..2000).any(|_| {
            press(&mut app, KeyCode::PageUp, KeyModifiers::NONE);
            screen(&mut app).contains(&told)
        });
        assert!(found, "paging up never said it:\n{}", screen(&mut app));
        assert_eq!(screen(&mut app).matches("could not be read").count(), 1);
        // Back at the bottom, the last prompt the resume loaded is still there.
        let kept = (0..2000).any(|_| {
            press(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
            screen(&mut app).contains("prompt 299")
        });
        assert!(kept, "what the resume loaded is gone:\n{}", screen(&mut app));
    }

    /// A session without a compaction keeps every output in full, as a short session always did.
    #[test]
    fn a_session_without_a_compaction_keeps_all_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let shared = session_of(dir.path(), 3, None);
        let (tx, mut rx) = unbounded_channel();
        replay_session(&shared, &tx);
        drop(tx);
        let texts = replayed_results(&mut rx);
        assert_eq!(texts, (0..3).map(round_output).collect::<Vec<_>>());
    }

    /// The todo list a resume restores is read from the details of the last `todo` result, so those stay whatever the
    /// context start is.
    #[test]
    fn a_todo_result_before_the_context_keeps_its_details() {
        let details = serde_json::json!({"state": {"items": []}});
        let mut message = Message::ToolResult(ToolResultMessage {
            tool_name: spidair_todo::TOOL_NAME.into(),
            content: Vec::new(),
            details: Some(details.clone()),
            ..Default::default()
        });
        omit_output(&mut message);
        let Message::ToolResult(result) = message else {
            panic!("still a tool result");
        };
        assert_eq!(result.details, Some(details));
    }
}
