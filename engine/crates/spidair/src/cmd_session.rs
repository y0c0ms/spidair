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
use spidair_types::{AgentEvent, Error, Message, Result};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::compact_host::{SharedSession, lock};

/// Messages of a resumed session sent to the screen per request: enough to fill a screen several times over, so the UI
/// thread draws between two of them rather than after the whole file.
const HISTORY_CHUNK: usize = 64;

/// Sends the conversation of a resumed session to the screen, so it is shown first.
///
/// The active branch is the one the resume read (see `Built::branch`), and it is sent in chunks: the screen starts filling
/// while the rest of the branch is still being turned into events (see [`App::load_history`](spidair_tui::app::App::load_history)
/// for what history does not do).
pub(crate) fn replay(branch: Vec<Entry>, resumed: bool, ui: &UnboundedSender<UiRequest>) {
    if !resumed {
        return;
    }
    spidair_types::startup_mark("replay_start");
    let mut events: Vec<AgentEvent> = Vec::with_capacity(HISTORY_CHUNK);
    let mut messages = 0;
    for entry in branch {
        let Entry::Message(entry) = entry else {
            continue;
        };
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
                    Message::User(u) => Some((m.parent_id.clone(), u.content.text())),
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

/// The path to `leaf` written into a new file next to the session's.
fn branch_file(shared: &SharedSession, leaf: Option<&str>) -> Result<Session> {
    let session = lock(shared);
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
            notify(ui, info.text(), Level::Info);
        }
        (Err(e), _) | (_, Err(e)) => notify(ui, format!("Session info not read: {e}"), Level::Error),
    }
}

/// The `/session` text, one line (notices are one line): Pi's sections as `|`-separated fields.
struct SessionLine {
    name: Option<String>,
    file: String,
    id: String,
    stats: SessionStats,
}

impl SessionLine {
    fn text(&self) -> String {
        let s = &self.stats;
        // Pi's "Input" is the whole prompt: uncached input plus the cache reads and writes.
        let prompt = s.input + s.cache_read + s.cache_write;
        let name = self
            .name
            .as_deref()
            .map(|n| format!("Name: {n} | "))
            .unwrap_or_default();
        format!(
            "Session info: {name}File: {} | ID: {} | Messages: {} (user {}, assistant {}, tool calls {}, tool results {}) | Tokens: input {prompt} (cached {}, written {}), output {}, total {} | Cost: ${:.3}",
            self.file,
            self.id,
            s.messages,
            s.user,
            s.assistant,
            s.tool_calls,
            s.tool_results,
            s.cache_read,
            s.cache_write,
            s.output,
            s.total_tokens,
            s.cost,
        )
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
    use spidair_types::{Message, UserMessage};
    use std::sync::Arc;
    use tokio::sync::mpsc::unbounded_channel;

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
        assert_eq!(drain(&mut rx).len(), 4);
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
        let (ui, mut rx) = unbounded_channel();
        session_info(&ui, Some(&shared));
        let text = &drain(&mut rx)[0].0;
        assert!(text.contains("Messages: 1 (user 1, assistant 0"), "{text}");
        assert!(text.contains("Tokens: input 0"), "{text}");
        assert!(!text.contains("Name:"), "no name is set: {text}");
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
}
