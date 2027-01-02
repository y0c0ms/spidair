//! The conversation the interactive run shows, as the operator moves it: a new session, a branch, a resumed or opened
//! file, a switch between sessions (the agent's history, the screen and the footer follow), the settings a session
//! restores, and the `/tree` menu and its jumps.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use spidair_session::{Context, OPEN_ELSEWHERE_MESSAGE, SaveNotice, Session, save_history};
use spidair_todo::TodoState;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::commands::preview;
use spidair_tui::source::replay_messages;
use spidair_tui::widgets::Level;

use spidair_types::{AgentEvent, Error, Message, Result, ThinkingLevel};
use tokio::sync::oneshot;

use super::{Controls, NO_FILE, deliver_owed, lock_state, loop_host};
use crate::cmd_session::{Branch, prompt_text};
use crate::compact_host::{SharedSession, lock};
use crate::footer_data;
use crate::resume_host;
use crate::resumed_effort::resumed_effort;
use crate::session_folder::{Folder, Move, folder_for, gone_notice, move_for, silent_notice, stay_notice};
use crate::session_lookup;

/// Whether a session that records another folder moves the run there: the run moves, or it stays with the reason said.
enum FolderMove {
    Enter,
    Stay(String),
}

impl Controls {
    /// A new session file for this directory, started on the agent's model and thinking level.
    pub(super) fn fresh_session(&self) -> Result<Session> {
        let dir = self
            .sessions_dir()
            .ok_or_else(|| Error::Session("the session directory is unknown".into()))?;
        let cfg = self.agent.config();
        Session::start(&dir, &self.cwd(), &cfg.model, self.agent.chosen_thinking())
    }

    /// Shows `events` as the transcript, and the footer's totals of `messages` (the conversation the agent now has).
    pub(super) fn show_conversation(&self, messages: &[Message], events: Vec<AgentEvent>) {
        self.adopt_session_mode();
        self.ui.send(UiRequest::ReplaceTranscript(events)).ok();
        let cfg = self.agent.config();
        let data = footer_data::startup(&self.cwd(), &cfg.model, cfg.thinking, messages);
        lock_state(&self.state).footer = data.clone();
        self.ui.send(UiRequest::SetFooterData(Box::new(data))).ok();
        self.refresh_commands();
    }

    /// The one notice of a session switch (`/new`, `/resume`, the Resume row, `/fork`, `/clone`, `/tree`). The parts that
    /// hold a copy of the session's identity or state point at the session now in place: the checkpoints, the agent's
    /// session id, the `todo` list and the extensions (herdr's pane file). The transcript writer, recall and compaction
    /// read the shared session at each use, so they need no notice.
    pub(super) fn session_switched(&self, messages: &[Message]) {
        crate::cmd_rewind::follow_session(self);
        // The id and the conversation in one step: a job that ends now stays with the session it was started in.
        // Without a session file there is still an id: the providers key on it (OpenCode refuses a request without), and
        // a job's result finds its conversation by it.
        let id = self.session.as_ref().map(|s| lock(s).id().to_owned());
        let saved = id.is_some();
        let id = id.unwrap_or_else(spidair_session::new_session_id);
        // The id, the conversation and whether it has a session file in one step: a job of this conversation that ends
        // now is told of it as it is, and stays with the session it was started in.
        self.agent
            .switch_conversation(Some(id.clone()), messages.to_vec(), saved);
        {
            let prompts = self.prompts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(wiring) = &prompts.wiring {
                wiring.session_changed(&id);
            }
            // The welcome's Resume list (and alt+N) is of now, not of when this process started.
            if let Some(reads) = &prompts.welcome {
                let current = self.session.as_ref().map(|s| lock(s).path().to_owned());
                crate::welcome_recent::spawn(reads.clone().with_current(current), self.ui.clone());
            }
        }
        crate::subagents::set_runs_session(self.runner.as_ref(), self.session.as_ref(), Some(&self.ui));
        let state = self
            .session
            .as_ref()
            .map_or_else(TodoState::default, |s| crate::todo::session_state(&lock(s)));
        self.todo.replace(state.clone());
        // The tab follows the tool's results, and a session without one would leave the list of the session before in it.
        self.ui.send(UiRequest::SetTodo(Box::new(state))).ok();
        // So do the questions: one of the session before would be answered into this one. A list that cannot be read is empty.
        let questions = self.session.as_ref().and_then(|s| lock(s).inbox_items(None).ok());
        self.ui.send(UiRequest::SetInbox(questions.unwrap_or_default())).ok();
        self.ext.session_switched(&self.agent, self.session.as_ref());
        self.mail.follow(self);
        // The Jobs tab's shell ran in the session before this one: it ends.
        self.ui.send(UiRequest::SessionSwitched).ok();
    }

    /// Takes the swarm mode of the session now in place.
    pub(super) fn adopt_session_mode(&self) {
        let leads = self.session.as_ref().is_some_and(|s| lock(s).leads_mode());
        lock_state(&self.state).leads = leads;
        // The runs' depth limit is the runner's flag: the screen and the children speak of the same mode.
        if let Some(runner) = &self.runner {
            runner.swarm_leads().store(leads, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Tells the cache stats the conversation now in place: a move back keeps its cached prefix when its messages are
    /// still there (`/revert`, `/tree`, `/fork`, `/rewind`, a dropped prompt).
    pub(crate) fn remember_cache_prefix(&self) {
        self.host.rewind_cache(&self.agent.messages());
    }

    /// The reset `/new`, `/fork` and `/clone` share: `session` (when there is one) becomes the session the conversation
    /// is saved to and sent with, and `messages` with `events` are the conversation shown.
    pub(super) fn reset_conversation(&self, session: Option<Session>, messages: &[Message], events: Vec<AgentEvent>) {
        // `/fork` and `/clone` show a part of the conversation before; `/new` shows none of it.
        let cut_from = self
            .session
            .as_ref()
            .filter(|_| !messages.is_empty())
            .map(|shared| lock(shared).id().to_owned());
        if let (Some(shared), Some(session)) = (&self.session, session) {
            self.save_before_leaving();
            *lock(shared) = session;
        }
        self.session_switched(messages);
        // The cache lifetime is the session's choice, else the setting: the provider was built with the one before.
        self.apply_retention();
        self.conversation_replaced(cut_from);
        self.host.rewind_cache(messages);
        self.show_conversation(messages, events);
    }

    /// `/new`: a fresh session for this directory, the conversation cleared. Pi ends the answer in progress first. Messages
    /// that were queued for the conversation left behind go to the editor: they are not the new one's.
    pub(super) async fn new_session(&self) {
        let queued = self.take_queued();
        self.start_new_session().await;
        self.prefill_editor(None, queued);
    }

    async fn start_new_session(&self) {
        loop_host::leave_session(self);
        self.shell.stop().await;
        let _held = self.settle().await;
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

    /// Says what happened to the saving of the session.
    pub(super) fn save_notice(&self, notice: &SaveNotice) {
        let level = if *notice == SaveNotice::SavedAgain {
            Level::Info
        } else {
            Level::Error
        };
        self.notify(crate::setup::save_notice(notice), level);
    }

    /// Writes the messages the session in place still holds in memory, before another session takes its place.
    fn save_before_leaving(&self) {
        let Some(shared) = &self.session else { return };
        let mut session = lock(shared);
        if let Err(e) = session.save_unsaved() {
            let text = format!(
                "{} message(s) of the session left behind are not saved in {}: {e}",
                session.unsaved(),
                session.path().display()
            );
            drop(session);
            self.notify(text, Level::Error);
        }
    }

    /// Whether the conversation holds what the session's file does not: the session is not saved any more, or it is read-only
    /// and nothing of this run was written. A copy of the file would then lose it.
    pub(super) fn is_ahead_of(&self, session: &SharedSession) -> bool {
        let held = self.agent.messages().len();
        let session = lock(session);
        session.is_detached()
            || (session.is_read_only() && !session.build_context().is_ok_and(|file| file.messages.len() == held))
    }

    /// `/clone` of a session that is no longer saved: the conversation the agent holds goes to a new session file, which
    /// then takes the saves. The lost file cannot be branched from, so the copy is written from memory. Queued messages go to
    /// the editor, as for `/clone`.
    pub(super) async fn save_copy(&self) {
        let queued = self.take_queued();
        self.write_copy().await;
        self.prefill_editor(None, queued);
    }

    async fn write_copy(&self) {
        loop_host::leave_session(self);
        self.shell.stop().await;
        let _held = self.settle().await;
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
    /// message's text back in the editor for `/fork`, and the queued messages below it. The model stays as it is.
    pub(super) async fn take_branch(&self, branch: Branch) {
        let queued = self.take_queued();
        let editor = self.show_branch(branch).await;
        self.prefill_editor(editor.as_deref(), queued);
    }

    /// Puts the branch in place and returns the text it wants in the editor.
    async fn show_branch(&self, branch: Branch) -> Option<String> {
        loop_host::leave_session(self);
        self.shell.stop().await;
        let _held = self.settle().await;
        let context = match branch.session.build_context() {
            Ok(context) => context,
            Err(e) => {
                self.notify(format!("Branch not opened: {e}"), Level::Error);
                return None;
            }
        };
        let events = replay_messages(context.messages.clone());
        self.reset_conversation(Some(branch.session), &context.messages, events);
        self.notify(branch.notice, Level::Info);
        branch.editor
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
            .sessions_dir()
            .ok_or_else(|| Error::Session("the session directory is unknown".into()))?;
        session_lookup::find(&dir, &self.agent_dir.join("sessions"), id)
    }

    /// The session file at `path` replaces the conversation: the file of a `/resume` row, or the copy of a sesync session
    /// imported from the panel's sesync tab.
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
    /// thinking level come back, and the agent follows it. A session that records another folder which exists moves the
    /// run into that folder first (see [`Controls::enter_folder`]), so its tools, prompt and footer are the folder's. One
    /// whose recorded folder is gone opens here, and the one notice says so. Messages queued for the session left behind go to
    /// the editor. What the opened session is owed is delivered last, after the question a costly first request needs.
    pub(super) async fn switch_to(&self, path: &Path) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        let session = match Session::open(path) {
            Ok(session) => session,
            Err(e) => return self.notify(format!("Session not opened: {e}"), Level::Error),
        };
        let queued = self.take_queued();
        let opened = self.put_in_place(shared, session).await;
        self.prefill_editor(None, queued);
        match opened {
            Ok(owed) => {
                deliver_owed(self, owed).await;
                self.resume_runs().await;
            }
            Err(why) => self.notify(format!("Session not opened: {why}"), Level::Error),
        }
    }

    /// Makes `session` the current one (see [`Controls::switch_to`]). Returns the results it is owed: by jobs of this process
    /// that ended while another was open, and by an earlier process.
    async fn put_in_place(&self, shared: &SharedSession, session: Session) -> Result<Vec<Message>> {
        loop_host::leave_session(self);
        self.shell.stop().await;
        let _held = self.settle().await;
        // The context needs nothing from the folder: it is built first, so a failure leaves the run in its folder.
        let context = session.build_context()?;
        let (gone, moved, stayed) = match folder_for(session.cwd(), &self.cwd()) {
            Folder::Here => (None, None, None),
            Folder::Enter(folder) => match self.folder_move(&session, &folder).await {
                FolderMove::Enter => {
                    self.enter_folder(&folder)?;
                    (None, Some(folder), None)
                }
                FolderMove::Stay(why) => (None, None, Some(why)),
            },
            Folder::Gone(folder) => (Some(folder), None, None),
            Folder::Silent(folder) => (None, None, Some(silent_notice(&folder))),
        };
        let cut_off = (!session.leaf_reaches_root()).then(|| (session.entries_off_path(), session.len()));
        let open_elsewhere = session.is_open_elsewhere();
        let warn = cut_off.is_some() || open_elsewhere || stayed.is_some();
        self.save_before_leaving();
        *lock(shared) = session;
        self.approver.clear_grants();
        self.session_switched(&context.messages);
        self.replace_conversation(&context);
        self.conversation_replaced(None);
        self.host.rewind_cache(&[]);
        // The empty replacement clears the screen; the branch is then read from the file in chunks, as a resume does
        // (see `cmd_session::replay`), so switching to the operator's session does not build it all first either.
        self.show_conversation(&context.messages, Vec::new());
        crate::cmd_session::replay_session(shared, &self.ui);
        // Taken while the agent is held: letting go of it would start a run with them, before the question.
        let mut owed = self.agent.take_owed();
        owed.extend(crate::subagents::owed_runs(self.runner.as_ref(), self.session.as_ref()));
        let mut text = match (gone, moved, stayed) {
            (Some(folder), _, _) => gone_notice(&folder),
            (None, Some(folder), _) => format!("Resumed session in {}.", folder.display()),
            (None, None, Some(why)) => why,
            (None, None, None) => "Resumed session.".into(),
        };
        if let Some((off_path, total)) = cut_off {
            text = format!(
                "{text} Its chain does not reach its first entry: its path leaves out {off_path} of {total} entries."
            );
        }
        if open_elsewhere {
            text = format!("{text} {OPEN_ELSEWHERE_MESSAGE}");
        }
        let level = if warn { Level::Warning } else { Level::Info };
        self.notify(text, level);
        Ok(owed)
    }

    /// Whether the run moves into `folder`, the folder `session` records (see [`move_for`]).
    async fn folder_move(&self, session: &Session, folder: &Path) -> FolderMove {
        match move_for(session.path(), folder) {
            Move::Enter => FolderMove::Enter,
            Move::Stay(why) => FolderMove::Stay(why),
            Move::Ask if self.ask_to_move(folder).await => FolderMove::Enter,
            Move::Ask => FolderMove::Stay(stay_notice(folder)),
        }
    }

    /// Asks the operator whether the run moves into `folder`, which an imported session records. "No" is highlighted.
    async fn ask_to_move(&self, folder: &Path) -> bool {
        let message = format!(
            "This session was brought over from another tool. It records another folder:\n{}\nYes: the tools, prompts and approvals of this run work there.\nNo: they stay in {}",
            folder.display(),
            self.cwd().display()
        );
        crate::cmd_rewind::confirm(&self.ui, "Move into the session's folder?", message).await
    }

    /// The question of a start on an imported session that records `folder`: the run moves there on a yes. It is asked before
    /// the first command is taken, so no prompt runs in a folder the operator has not chosen.
    pub(super) async fn ask_start_folder(&self, folder: &Path) {
        if !self.ask_to_move(folder).await {
            return self.notify(stay_notice(folder), Level::Info);
        }
        let _held = self.settle().await;
        if let Err(e) = self.enter_folder(folder) {
            let text = format!("The run stays in this folder; {}: {e}", folder.display());
            return self.notify(text, Level::Error);
        }
        // The session is the same one: only what works in the folder follows, the checkpoints and the Jobs tab's shell.
        crate::cmd_rewind::follow_session(self);
        self.ui.send(UiRequest::SessionSwitched).ok();
        let messages = self.agent.messages();
        let cfg = self.agent.config();
        let mut data = footer_data::startup(&self.cwd(), &cfg.model, cfg.thinking, &messages);
        super::follow_context_edit(&mut data, self.session.as_ref());
        lock_state(&self.state).footer = data.clone();
        self.ui.send(UiRequest::SetFooterData(Box::new(data))).ok();
        self.refresh_commands();
        self.notify(format!("The run moved to {}.", folder.display()), Level::Info);
    }

    /// Replaces the conversation with `context`'s (a resume, a tree or rewind move) and restores its settings: the session's
    /// model first, then the effort its cached requests were sent with on that model (see [`resumed_effort`]), then the
    /// level, which is checked against that effort. `self.session` is the session of `context` by then.
    fn replace_conversation(&self, context: &Context) {
        self.agent.replace_messages(context.messages.clone());
        self.restore_model(context);
        let after = self
            .session
            .as_ref()
            .map(|session| lock(session).after_last_reply())
            .unwrap_or_default();
        let model = self.agent.config().model;
        self.agent.set_request_thinking(resumed_effort(context, after, &model));
        self.restore_level(context);
    }

    /// The model of a resumed conversation (Pi restores it with the session). A model that cannot be used is said and the
    /// current one kept.
    fn restore_model(&self, context: &Context) {
        // The session's own prompt-cache lifetime comes back first, so a model switch below builds with it.
        self.apply_retention();
        if let Some(model) = &context.model {
            let current = self.agent.config().model;
            let same = model.provider == current.provider && model.model_id == current.id;
            if !same {
                match spidair_rpc::switch_model(&self.agent, self.host.as_ref(), &model.provider, &model.model_id) {
                    Ok(_) => self.model_changed(),
                    Err(message) => self.notify(message, Level::Error),
                }
            }
        }
    }

    /// The thinking level of a resumed conversation.
    fn restore_level(&self, context: &Context) {
        let recorded = context.thinking_level.as_deref();
        let Some(level) = recorded.and_then(|l| l.parse::<ThinkingLevel>().ok()) else {
            return;
        };
        // The session's level is the operator's choice, also on a model that sends another for it.
        let sent = spidair_rpc::sent_level(&self.agent.config().model, level);
        match self.agent.request_thinking() {
            // The conversation was sent with thinking off, or on: the requests go on so, and the level says it.
            Some(effort) if spidair_provider::crosses_off(effort, sent) => self.agent.set_thinking(effort),
            _ => {
                spidair_rpc::set_thinking(&self.agent, level);
                self.agent.set_thinking_as(level, sent);
            }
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
        // Taken before the abort: a run's turn boundary would otherwise take a queued message into the conversation.
        let queued = self.take_queued();
        loop_host::leave_session(self);
        let _held = self.settle().await;
        match self.navigate_to(shared, id) {
            Some(text) => {
                self.prefill_editor(Some(prompt_text(&text)), queued);
                self.notify("Navigated to selected point.".into(), Level::Info);
            }
            None => self.prefill_editor(None, queued),
        }
    }

    /// `/revert`: a running turn is aborted first, as Esc aborts it (and a running loop is paused, as Esc pauses it).
    /// The branch then goes back to before the newest user message, whose text goes back in the editor without its
    /// workspace brief. The files the agent changed are not restored; the notice says so when that turn changed some.
    pub(super) async fn revert(&self) {
        let Some(shared) = &self.session else {
            return self.notify(NO_FILE.into(), Level::Error);
        };
        // Taken before the abort: a run's turn boundary would otherwise take a queued message into the conversation.
        let queued = self.take_queued();
        loop_host::leave_session(self);
        let _held = self.settle().await;
        let newest = match lock(shared).user_messages() {
            Ok(users) => users.into_iter().next(),
            Err(e) => {
                self.prefill_editor(None, queued);
                return self.notify(format!("Revert not done: {e}"), Level::Error);
            }
        };
        let Some(user) = newest else {
            self.prefill_editor(None, queued);
            return self.notify("Nothing to revert.".into(), Level::Info);
        };
        let prompt = prompt_text(&user.text);
        let changed_files = self
            .rewind
            .as_ref()
            .is_some_and(|rewind| rewind.entry_changed_files(&user.id));
        if self.navigate_to(shared, &user.id).is_none() {
            return self.prefill_editor(None, queued);
        }
        self.prefill_editor(Some(prompt), queued);
        let mut notice = "Reverted to before your last prompt: its text is in the editor.".to_owned();
        if changed_files {
            notice.push_str(" Files the agent changed are not restored: /rewind does that.");
        }
        self.notify(notice, Level::Info);
    }

    /// Puts `head` (the prompt the command restores, if any) and the queued messages in the editor, a blank line between
    /// them. The queued messages were taken out of the queue, so they are sent only when the operator sends them; a
    /// notice says how many moved.
    fn prefill_editor(&self, head: Option<&str>, queued: Vec<String>) {
        let moved = queued.len();
        let text = head
            .into_iter()
            .map(str::to_owned)
            .chain(queued)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if !text.is_empty() {
            self.ui.send(UiRequest::PrefillEditor(text)).ok();
        }
        match moved {
            0 => {}
            1 => self.notify("1 queued message moved to the editor".into(), Level::Info),
            n => self.notify(format!("{n} queued messages moved to the editor"), Level::Info),
        }
    }

    /// Moves the branch to before user message `id` and shows the conversation there. Returns the message's text as
    /// stored (a workspace brief included); `None` when the move failed, and that is said.
    fn navigate_to(&self, shared: &SharedSession, id: &str) -> Option<String> {
        let navigated = {
            let mut session = lock(shared);
            session
                .rewind_to_user(id)
                .and_then(|text| Ok((text, session.build_context()?)))
        };
        let (text, context) = match navigated {
            Ok(navigated) => navigated,
            Err(e) => {
                self.notify(format!("Navigation failed: {e}"), Level::Error);
                return None;
            }
        };
        self.session_switched(&context.messages);
        self.replace_conversation(&context);
        let cut_from = (!context.messages.is_empty()).then(|| lock(shared).id().to_owned());
        self.conversation_replaced(cut_from);
        self.host.rewind_cache(&context.messages);
        self.show_conversation(&context.messages, replay_messages(context.messages.clone()));
        Some(text)
    }
}

/// What the `/resume` panel's read needs: the agent directory, this folder and the clock (sesync's state is read when
/// it is on this machine).
pub(super) fn resume_reads(controls: &Controls) -> resume_host::Reads {
    resume_host::Reads {
        agent_dir: controls.agent_dir.clone(),
        own_dir: controls.sessions_dir(),
        cwd: controls.cwd(),
        sesync: true,
        now: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
    }
}

/// The Resume panel's rename of a session. The session of this run is named through its own handle, which then knows the
/// name; any other one through its file.
pub(super) fn rename_session(controls: &Controls, id: String, path: PathBuf, name: String) {
    let own = controls.session.as_ref().filter(|shared| lock(shared).path() == path);
    let Some(shared) = own else {
        return resume_host::spawn_rename(resume_reads(controls), id, path, name, controls.ui.clone());
    };
    let result = lock(shared)
        .set_session_name(&name)
        .map(|_| ())
        .map_err(|e| e.to_string());
    controls.ui.send(UiRequest::ResumeRenamed { path, name, result }).ok();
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
