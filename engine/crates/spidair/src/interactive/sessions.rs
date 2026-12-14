//! The conversation the interactive run shows, as the operator moves it: a new session, a branch, a resumed or opened
//! file, a switch between sessions (the agent's history, the screen and the footer follow), the settings a session
//! restores, and the `/tree` menu and its jumps.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use spidair_session::{Context, DETACHED_MESSAGE, Session, save_history};
use spidair_todo::TodoState;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::commands::preview;
use spidair_tui::source::replay_messages;
use spidair_tui::widgets::Level;

use spidair_types::{AgentEvent, Error, Message, Result, ThinkingLevel};
use tokio::sync::oneshot;

use super::{Controls, NO_FILE, lock_state};
use crate::cmd_session::Branch;
use crate::compact_host::lock;
use crate::footer_data;
use crate::restart;
use crate::resume_host;
use crate::session_folder::{Folder, folder_for, gone_notice};
use crate::session_lookup;

impl Controls {
    /// A new session file for this directory, started on the agent's model and thinking level.
    pub(super) fn fresh_session(&self) -> Result<Session> {
        let dir = self
            .sessions_dir
            .as_ref()
            .ok_or_else(|| Error::Session("the session directory is unknown".into()))?;
        let cfg = self.agent.config();
        Session::start(dir, &self.cwd, &cfg.model, cfg.thinking)
    }

    /// Shows `events` as the transcript, and the footer's totals of `messages` (the conversation the agent now has).
    pub(super) fn show_conversation(&self, messages: &[Message], events: Vec<AgentEvent>) {
        self.adopt_session_mode();
        self.ui.send(UiRequest::ReplaceTranscript(events)).ok();
        let cfg = self.agent.config();
        let data = footer_data::startup(&self.cwd, &cfg.model, cfg.thinking, messages);
        lock_state(&self.state).footer = data.clone();
        self.ui.send(UiRequest::SetFooterData(Box::new(data))).ok();
        self.refresh_commands();
    }

    /// The one notice of a session switch (`/new`, `/resume`, the Resume row, `/fork`, `/clone`, `/tree`). The parts that
    /// hold a copy of the session's identity or state point at the session now in place: the checkpoints, the agent's
    /// session id, the `todo` list and the extensions (herdr's pane file). The transcript writer, recall and compaction
    /// read the shared session at each use, so they need no notice.
    pub(super) fn session_switched(&self) {
        crate::cmd_rewind::follow_session(self);
        self.agent
            .set_session_id(self.session.as_ref().map(|s| lock(s).id().to_owned()));
        let state = self
            .session
            .as_ref()
            .map_or_else(TodoState::default, |s| crate::todo::session_state(&lock(s)));
        self.todo.replace(state);
        self.ext.session_switched(&self.agent, self.session.as_ref());
    }

    /// Takes the swarm mode of the session now in place.
    pub(super) fn adopt_session_mode(&self) {
        let leads = self.session.as_ref().is_some_and(|s| lock(s).leads_mode());
        lock_state(&self.state).leads = leads;
    }

    /// The reset `/new`, `/fork` and `/clone` share: `session` (when there is one) becomes the session the conversation
    /// is saved to and sent with, and `messages` with `events` are the conversation shown.
    pub(super) fn reset_conversation(&self, session: Option<Session>, messages: &[Message], events: Vec<AgentEvent>) {
        if let (Some(shared), Some(session)) = (&self.session, session) {
            *lock(shared) = session;
        }
        self.session_switched();
        self.agent.replace_messages(messages.to_vec());
        self.conversation_replaced();
        self.show_conversation(messages, events);
    }

    /// `/new`: a fresh session for this directory, the conversation cleared. Pi ends the answer in progress first.
    pub(super) async fn new_session(&self) {
        self.settle().await;
        let fresh = match self.session.is_some().then(|| self.fresh_session()).transpose() {
            Ok(fresh) => fresh,
            Err(e) => return self.notify(format!("New session not started: {e}"), Level::Error),
        };
        self.approver.clear_grants();
        self.reset_conversation(fresh, &[], Vec::new());
        let saved = if self.session.is_some() {
            "New session started."
        } else {
            "New session started (not saved: this run has no session file)."
        };
        self.notify(saved.into(), Level::Info);
    }

    /// The failed save of the session: logged with its path and operation (`spidair.log`), then said once, in plain
    /// words, with the way to keep the conversation. The session is detached after this: nothing more is written to it.
    pub(super) fn session_lost(&self, error: &Error) {
        crate::ext_host::log_line(&format!("session not saved: {error}"));
        self.notify(
            format!("{DETACHED_MESSAGE}. Run /clone to save this conversation to a new session file."),
            Level::Error,
        );
    }

    /// `/clone` of a session that is no longer saved: the conversation the agent holds goes to a new session file, which
    /// then takes the saves. The lost file cannot be branched from, so the copy is written from memory.
    pub(super) async fn save_copy(&self) {
        self.settle().await;
        let messages = self.agent.messages();
        if messages.is_empty() {
            return self.notify("Nothing to clone yet: no messages.".into(), Level::Info);
        }
        let mut fresh = match self.fresh_session() {
            Ok(fresh) => fresh,
            Err(e) => return self.notify(format!("Clone not created: {e}"), Level::Error),
        };
        if let Err(e) = save_history(&mut fresh, &messages) {
            return self.notify(format!("Clone not created: {e}"), Level::Error);
        }
        let notice = format!("Cloned to {}.", fresh.path().display());
        self.reset_conversation(Some(fresh), &messages, replay_messages(messages.clone()));
        self.notify(notice, Level::Info);
    }

    /// `/fork` and `/clone`: the branch's session is the one now in place, its conversation shown, the chosen
    /// message's text back in the editor for `/fork`. The model stays as it is.
    pub(super) async fn take_branch(&self, branch: Branch) {
        self.settle().await;
        let context = match branch.session.build_context() {
            Ok(context) => context,
            Err(e) => return self.notify(format!("Branch not opened: {e}"), Level::Error),
        };
        let events = replay_messages(context.messages.clone());
        self.reset_conversation(Some(branch.session), &context.messages, events);
        if let Some(text) = branch.editor {
            self.ui.send(UiRequest::PrefillEditor(text)).ok();
        }
        self.notify(branch.notice, Level::Info);
    }

    /// `/resume`: the session `id` of any folder under the store replaces the conversation, as Pi's `switchSession`. Its
    /// model and thinking level come back with it. A session recorded in another folder moves the engine there (see
    /// [`Controls::switch_to`]).
    pub(super) async fn resume(&self, id: &str) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        if lock(shared).id() == id {
            return self.notify("Already in this session.".into(), Level::Info);
        }
        match self.find_session(id) {
            Ok(path) => self.switch_to(&path).await,
            Err(e) => self.notify(format!("Session not opened: {e}"), Level::Error),
        }
    }

    /// The file of the session `id`: this folder's sessions first, then every folder's (the start's own search).
    fn find_session(&self, id: &str) -> Result<PathBuf> {
        let dir = self
            .sessions_dir
            .as_deref()
            .ok_or_else(|| Error::Session("the session directory is unknown".into()))?;
        session_lookup::find(dir, &self.agent_dir.join("sessions"), id)
    }

    /// The session file at `path` replaces the conversation, as `/resume` does (a sesync session imported from the
    /// `/resume` panel's sesync tab is opened this way).
    pub(super) async fn open_session(&self, path: &Path) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        if !path.exists() {
            return self.notify(format!("No session file at {}.", path.display()), Level::Error);
        }
        if lock(shared).path() == path {
            return self.notify("Already in this session.".into(), Level::Info);
        }
        self.switch_to(path).await;
    }

    /// Opens the session file at `path` and makes it the current session: its conversation is shown, its model and
    /// thinking level come back, and the agent follows it. A session that records another folder which exists is not
    /// opened here: the engine hands over to itself in that folder (see `Controls::hand_over_to`). One whose recorded
    /// folder is gone opens here, and the one notice says so.
    pub(super) async fn switch_to(&self, path: &Path) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        let session = match Session::open(path) {
            Ok(session) => session,
            Err(e) => return self.notify(format!("Session not opened: {e}"), Level::Error),
        };
        self.settle().await;
        let gone = match folder_for(session.cwd(), &self.cwd) {
            Folder::Here => None,
            Folder::Enter(folder) => return self.hand_over_to(path, &folder),
            Folder::Gone(folder) => Some(folder),
        };
        let context = match session.build_context() {
            Ok(context) => context,
            Err(e) => return self.notify(format!("Session not opened: {e}"), Level::Error),
        };
        *lock(shared) = session;
        self.approver.clear_grants();
        self.session_switched();
        self.restore_settings(&context);
        self.agent.replace_messages(context.messages.clone());
        self.conversation_replaced();
        // The empty replacement clears the screen; the branch is then read from the file in chunks, as a resume does
        // (see `cmd_session::replay`), so switching to the operator's session does not build it all first either.
        self.show_conversation(&context.messages, Vec::new());
        let branch = lock(shared).path_entries().unwrap_or_default();
        crate::cmd_session::replay(branch, true, &self.ui);
        match gone {
            Some(folder) => self.notify(gone_notice(&folder), Level::Info),
            None => self.notify("Resumed session.".into(), Level::Info),
        }
    }

    /// Hands over to this engine started in `folder` with the session at `path` (see `restart::folder_handover`): the
    /// session the engine is in is saved first, then the terminal is handed over. Refused, with the reason, when that
    /// cannot be done here.
    fn hand_over_to(&self, path: &Path, folder: &Path) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        let handover = match restart::folder_handover(&self.restart, path, folder, &self.approver) {
            Ok(handover) => handover,
            Err(text) => return self.notify(text, Level::Error),
        };
        if let Err(e) = lock(shared).flush_pending() {
            return self.notify(
                format!("Session not opened: the session could not be saved: {e}"),
                Level::Error,
            );
        }
        self.ui.send(UiRequest::Handover(handover)).ok();
    }

    /// Model and thinking level of a resumed conversation (Pi restores them with the session). A model that cannot
    /// be used is said and the current one kept.
    pub(super) fn restore_settings(&self, context: &Context) {
        if let Some(model) = &context.model {
            let current = self.agent.config().model;
            let same = model.provider == current.provider && model.model_id == current.id;
            if !same
                && let Err(message) =
                    spidair_rpc::switch_model(&self.agent, self.host.as_ref(), &model.provider, &model.model_id)
            {
                self.notify(message, Level::Error);
            }
        }
        if let Some(level) = context
            .thinking_level
            .as_deref()
            .and_then(|l| l.parse::<ThinkingLevel>().ok())
        {
            spidair_rpc::set_thinking(&self.agent, level);
        }
    }

    /// `/tree`: the user messages of the branch, newest first, are offered; the choice comes back as `TreeTo`.
    pub(super) fn tree_menu(&self) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        let users = match lock(shared).user_messages() {
            Ok(users) => users,
            Err(e) => return self.notify(format!("Tree not opened: {e}"), Level::Error),
        };
        if users.is_empty() {
            return self.notify("No user messages to go back to.".into(), Level::Info);
        }
        let items = users.iter().map(|u| preview(&u.text)).collect();
        let (reply, chosen) = oneshot::channel();
        self.ui
            .send(UiRequest::Select {
                title: "Go back to a message".into(),
                items,
                reply,
            })
            .ok();
        let ids: Vec<String> = users.into_iter().map(|u| u.id).collect();
        let commands = self.commands.clone();
        tokio::spawn(async move {
            if let (Ok(Some(i)), Some(tx)) = (chosen.await, commands.upgrade())
                && let Some(id) = ids.get(i)
            {
                tx.send(AppCommand::TreeTo(id.clone())).ok();
            }
        });
    }

    /// `TreeTo`: the branch continues from just before the chosen user message, whose text goes back in the editor.
    pub(super) async fn tree_to(&self, id: &str) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        self.settle().await;
        let navigated = {
            let mut session = lock(shared);
            session
                .rewind_to_user(id)
                .and_then(|text| Ok((text, session.build_context()?)))
        };
        let (text, context) = match navigated {
            Ok(navigated) => navigated,
            Err(e) => return self.notify(format!("Navigation failed: {e}"), Level::Error),
        };
        self.session_switched();
        self.agent.replace_messages(context.messages.clone());
        self.conversation_replaced();
        self.show_conversation(&context.messages, replay_messages(context.messages.clone()));
        self.ui.send(UiRequest::PrefillEditor(text)).ok();
        self.notify("Navigated to selected point.".into(), Level::Info);
    }
}

/// What the `/resume` panel's read needs: the agent directory, this folder and the clock (sesync's state is read when
/// it is on this machine).
pub(super) fn resume_reads(controls: &Controls) -> resume_host::Reads {
    resume_host::Reads {
        agent_dir: controls.agent_dir.clone(),
        cwd: controls.cwd.clone(),
        sesync: true,
        now: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    }
}

/// The Resume panel's delete of a sesync session: through sesync's own store, then the panel learns the outcome.
pub(super) fn delete_sesync_session(controls: &Controls, path: PathBuf) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let result = match resume_host::sesync_source(now) {
        Some(source) => resume_host::delete_sesync(&source, &path),
        None => Err("sesync was not found on this machine".to_owned()),
    };
    controls.ui.send(UiRequest::ResumeDeleted { path, result }).ok();
}
