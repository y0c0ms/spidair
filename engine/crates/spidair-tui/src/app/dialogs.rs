//! The dialog queue: what a queued dialog's answer means ([`Reply`]) and the extension UI requests that fill it.
//!
//! A dialog is queued as a `(Dialog, Reply)` pair; [`Reply::send`] turns the dialog's outcome into the answer the
//! requester waits for (an `Option`, a `bool`, a plan's whole outcome, a pick's command), and
//! [`App::handle_ui`] is where a host's or an extension's [`UiRequest`] becomes one — the select, input, confirm and
//! ask dialogs, the tool call's approval, and the widget, status and footer requests. [`App::approve_expired`] takes an
//! approval's dialog down when its deadline passed, and [`App::drop_abandoned`] drops the inputs and lists whose requester
//! stopped waiting. The dialogs the app itself asks (the edit pane's discard confirms, `/plan`'s approval, the pastes)
//! queue through the parent's own paths and only take their `Reply` variant from here.

use std::path::PathBuf;
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use spidair_ask::{Answers, AskRequest};
use spidair_types::AgentEvent;

use super::edit::EditOpen;
use super::paste::Offer;
use super::{App, AppCommand, ApprovalId, UiRequest, approval};
use crate::commands::CommandData;
use crate::dialog::{ApprovalDialog, AskDialog, Confirm, Dialog, DialogOutcome, Input, Report, Select};
use crate::panel::side::settings::SettingsSide;
use crate::theme::Token;
use crate::widgets::Level;
use tokio::sync::oneshot;

/// The footer key of the restart check's status line (see [`UiRequest::RestartCheck`]).
const RESTART_CHECK_KEY: &str = "restart";

/// Where a dialog's answer goes. (`pub(super)`: the app and its other modules queue and read one.)
#[derive(Debug)]
pub(super) enum Reply {
    Select(oneshot::Sender<Option<usize>>),
    /// A report read to its end: nothing is answered.
    Report,
    Input(oneshot::Sender<Option<String>>),
    Confirm(oneshot::Sender<bool>),
    /// A plan's approval: the whole outcome, so Esc (dismiss) is told apart from No.
    Plan(SyncSender<DialogOutcome>),
    /// A slash command's pick: the command of each item, in order.
    Pick(Vec<AppCommand>),
    /// The questionnaire's answers, taken from the dialog when it finishes (see [`App::finish_dialog`]).
    Ask(oneshot::Sender<Option<Answers>>),
    /// A tool call's approval: its id (its expiry looks the dialog up by it), the answer, whether the session choice
    /// was offered (see [`approval::answer`]), and the sender that tells the call whether the dialog is in front.
    Approve(
        ApprovalId,
        oneshot::Sender<spidair_approve::Answer>,
        bool,
        tokio::sync::watch::Sender<bool>,
    ),
    /// A prompt with big pastes: the attach dialog's answer attaches them or sends the prompt inline (see
    /// [`App::answer_attach`]).
    Attach(Offer),
    /// A big paste just pasted, not inserted yet: the answer inserts it (Attach saves it and inserts its reference line,
    /// Send inline inserts it) or, on Esc, nothing (see [`App::answer_paste`]).
    AttachPaste(String),
    /// A file asked for while the pane's buffer had unsaved edits ([`App::open_edit_view`](App)): a yes opens it as the
    /// clean path would, anything else keeps the buffer.
    OpenEditView {
        open: EditOpen,
        /// The file the question named.
        discard: PathBuf,
    },
    /// The edit pane's own `[`/`]`, asked about because the buffer had unsaved edits
    /// ([`App::switch_edit_view`](App)): a yes opens the file in the pane, anything else keeps the buffer.
    SwitchEdit {
        path: PathBuf,
        /// The file the question named.
        discard: PathBuf,
    },
    /// A file's tab closed with unsaved edits (its `×`, or a middle click): a yes drops the buffer with the tab,
    /// anything else keeps both ([`App::close_file_tab`](App)).
    CloseTab(PathBuf),
    /// Quitting with unsaved file buffers: a yes quits ([`App::quit_request`](App)).
    Quit,
    /// A save held back because the file changed on disk ([`App::ask_save_conflict`](App)).
    SaveConflict(PathBuf),
    /// The Jobs tab's `x` on background job `id`: a yes cancels it (see [`App::finish_dialog`]).
    StopJob(String),
    /// The Jobs tab's `x` on subagent run `id`: a yes stops it for good (see [`App::finish_dialog`]).
    StopRun(String),
    /// The Jobs tab's `r` on subagent run `id`: the text answered goes to the run (see [`App::finish_dialog`]).
    RunMessage(String),
}

impl Reply {
    /// Sends `outcome`; a requester that stopped waiting is not an error. A pick returns the chosen item's command.
    pub(super) fn send(self, outcome: DialogOutcome) -> Option<AppCommand> {
        match (self, outcome) {
            (Self::Select(tx), DialogOutcome::Selected(i)) => {
                tx.send(Some(i)).ok();
            }
            (Self::Select(tx), _) => {
                tx.send(None).ok();
            }
            (Self::Input(tx), DialogOutcome::Submitted(s)) => {
                tx.send(Some(s)).ok();
            }
            (Self::Input(tx), _) => {
                tx.send(None).ok();
            }
            (Self::Confirm(tx), o) => {
                tx.send(o == DialogOutcome::Confirmed(true)).ok();
            }
            (Self::Plan(tx), o) => {
                tx.send(o).ok();
            }
            (Self::Pick(commands), DialogOutcome::Selected(i)) => return commands.into_iter().nth(i),
            (Self::Approve(_, tx, session, _), o) => drop(tx.send(approval::answer(&o, session))),
            // A questionnaire, a prompt offer and the files behind the edit pane's discard confirms are answered by
            // `App::finish_dialog`, which has their data and the clock.
            (
                Self::Pick(_)
                | Self::Report
                | Self::Ask(_)
                | Self::Attach(_)
                | Self::AttachPaste(..)
                | Self::OpenEditView { .. }
                | Self::SwitchEdit { .. }
                | Self::CloseTab(_)
                | Self::Quit
                | Self::SaveConflict(_)
                | Self::StopJob(_)
                | Self::StopRun(_)
                | Self::RunMessage(_),
                _,
            ) => {}
        }
        None
    }
}

impl Reply {
    /// Whether the requester stopped waiting for the answer of this dialog.
    fn is_gone(&self) -> bool {
        match self {
            Self::Input(tx) => tx.is_closed(),
            Self::Select(tx) => tx.is_closed(),
            Self::Confirm(tx) => tx.is_closed(),
            Self::Ask(tx) => tx.is_closed(),
            Self::Approve(_, tx, ..) => tx.is_closed(),
            _ => false,
        }
    }
}

impl App {
    /// Queues a yes/no dialog; its answer goes to `reply`.
    fn push_confirm(&mut self, confirm: Confirm, reply: oneshot::Sender<bool>) {
        self.dialogs
            .push_back((Dialog::Confirm(confirm), Reply::Confirm(reply)));
    }

    /// Queues an approval. Its 60 s run from the question, not from when it shows, so it goes ahead of a report, which
    /// only waits to be read. The keys typed just then are held as for a question that comes while the user types: an Enter
    /// that was to close the report must not allow the call.
    fn push_approval(&mut self, dialog: Dialog, reply: Reply, now: Instant) {
        match self
            .dialogs
            .iter()
            .position(|(_, reply)| matches!(reply, Reply::Report))
        {
            Some(at) => {
                if at == 0 {
                    self.last_typed = Some(now);
                }
                self.dialogs.insert(at, (dialog, reply));
            }
            None => self.dialogs.push_back((dialog, reply)),
        }
    }

    /// A question whose requester stopped waiting (a login the browser finished, a question the host answered by itself
    /// because nobody was there, a tool call that was cancelled) is not asked any more. True when one went. The id of an
    /// approval that went is kept, so that the notice of its expiry, which may come after, is still said.
    pub(super) fn drop_abandoned(&mut self, now: Instant) -> bool {
        let before = self.dialogs.len();
        let front = match self.dialogs.front() {
            Some((_, Reply::Approve(id, ..))) => Some(*id),
            _ => None,
        };
        // The front dialog's asker gave up: a key or click aimed at it answers nothing, nor the approval behind it.
        if self.dialogs.front().is_some_and(|(_, reply)| reply.is_gone()) {
            self.last_answer = Some((None, now));
        }
        let gone = &mut self.gone_approval;
        self.dialogs.retain(|(_, reply)| match reply {
            Reply::Input(tx) => !tx.is_closed(),
            Reply::Select(tx) => !tx.is_closed(),
            Reply::Confirm(tx) => !tx.is_closed(),
            Reply::Ask(tx) => !tx.is_closed(),
            Reply::Approve(id, tx, ..) => {
                let closed = tx.is_closed();
                if closed {
                    *gone = Some((*id, front == Some(*id)));
                }
                !closed
            }
            _ => true,
        });
        self.dialogs.len() != before
    }

    /// Queues `input` with its placeholder, masked for a secret.
    fn push_input(
        &mut self,
        input: Input,
        placeholder: Option<String>,
        masked: bool,
        reply: oneshot::Sender<Option<String>>,
    ) {
        let input = input.with_placeholder(placeholder.unwrap_or_default());
        let input = if masked { input.masked() } else { input };
        self.dialogs.push_back((Dialog::Input(input), Reply::Input(reply)));
    }

    /// The ask dialog a `UiRequest::Ask` pushes; its own method keeps `handle_ui` inside its line budget.
    fn push_ask(&mut self, request: AskRequest) {
        let ask = AskDialog::new(&request.questionnaire);
        self.dialogs.push_back((Dialog::Ask(ask), Reply::Ask(request.reply)));
    }

    /// The restart check's status line in the footer, and whether the UI loop stops reading the terminal keys (see
    /// [`UiRequest::RestartCheck`]). The keys stay in the terminal, so the engine that starts next reads them.
    fn set_restart_check(&mut self, text: Option<String>) {
        if let Some(text) = text {
            self.footer.data.statuses.insert(RESTART_CHECK_KEY.to_owned(), text);
            self.input_pause = Some(true);
        } else {
            self.footer.data.statuses.remove(RESTART_CHECK_KEY);
            self.input_pause = Some(false);
        }
    }

    /// The widget, status and footer requests: what an extension's `ui.setWidget`/`setStatus`/`setWorking` reaches.
    fn handle_widget(&mut self, req: UiRequest, now: Instant) {
        match req {
            UiRequest::SetWidget { key, lines, placement } => self.widgets.set_widget(&key, lines, placement),
            UiRequest::SetRuns(runs) => self.set_runs(&runs, now),
            UiRequest::SetInbox(items) => self.set_inbox(&items),
            UiRequest::SetStatus { key, text: Some(text) } => {
                self.footer.data.statuses.insert(key, text);
            }
            UiRequest::SetStatus { key, text: None } => {
                self.footer.data.statuses.remove(&key);
            }
            UiRequest::SetFooter(lines) => self.footer.set_override(lines),
            UiRequest::SetHeader(lines) => self.widgets.set_header(lines),
            UiRequest::SetWorking(msg) => {
                self.working = msg;
                if self.running {
                    self.widgets.set_working(self.working.clone(), now);
                }
            }
            _ => {}
        }
    }

    /// The approval `id`'s deadline passed: its dialog goes (its buttons are dead), and the operator is told why. The
    /// call itself was already denied by the bridge. Another approval queued behind it keeps its own dialog: the
    /// operator may be reading it, and its own deadline decides its fate.
    fn approve_expired(&mut self, id: ApprovalId, now: Instant) {
        let front = |dialogs: &std::collections::VecDeque<(Dialog, Reply)>| matches!(dialogs.front(), Some((_, Reply::Approve(asked, ..))) if *asked == id);
        // The bridge stops waiting before it says so: the dialog may be gone already.
        let gone = self.gone_approval.take_if(|(gone, _)| *gone == id);
        // A key pressed for the question that just closed must not answer the one behind it.
        if gone.is_some_and(|(_, was_front)| was_front) || front(&self.dialogs) {
            self.last_answer = Some((None, now));
        }
        let mut expired = gone.is_some();
        self.dialogs.retain(|(dialog, reply)| {
            let mine =
                matches!(dialog, Dialog::Approval(_)) && matches!(reply, Reply::Approve(asked, ..) if *asked == id);
            expired |= mine;
            !mine
        });
        // An answer that arrived before the expiry took the dialog already: nothing to take down, nothing to say.
        if expired {
            let wait = approval::APPROVAL_TIMEOUT.as_secs();
            self.widgets.notify(
                format!("Refused: no answer within {wait} s, and the dialog closed. Silence is not consent."),
                Level::Warning,
                now,
            );
        }
    }

    /// The approval `id`'s call stopped waiting before its answer came in (its future was dropped: a voice answer came
    /// first, or the call was cancelled). Its dialog goes at once, and the operator is told nothing: it was not refused.
    /// Another approval queued behind it keeps its own dialog. A click or key aimed at it answers nothing.
    fn approve_withdrawn(&mut self, id: ApprovalId, now: Instant) {
        let gone = self.gone_approval.take_if(|(gone, _)| *gone == id);
        let front = matches!(self.dialogs.front(), Some((_, Reply::Approve(asked, ..))) if *asked == id);
        if front || gone.is_some_and(|(_, was_front)| was_front) {
            self.last_answer = Some((None, now));
        }
        self.dialogs.retain(|(dialog, reply)| {
            !(matches!(dialog, Dialog::Approval(_)) && matches!(reply, Reply::Approve(asked, ..) if *asked == id))
        });
    }

    /// Every queued approval shows the voice hint while the voice panel is on.
    fn sync_approval_voice(&mut self) {
        let on = self.voice.strip.is_on();
        for (dialog, _) in &mut self.dialogs {
            if let Dialog::Approval(question) = dialog {
                question.set_voice(on);
            }
        }
    }

    /// A warning: a toast, and a warning line in the transcript that stays after the toast fades (a prompt-cache bust,
    /// or a notice the host sends once).
    fn warning_notice(&mut self, text: &str, now: Instant) {
        self.widgets.notify(text, Level::Warning, now);
        self.transcript.push_note(text, Token::Warning, now);
    }

    /// Replaces the transcript with `events`, shown as a live run would have shown them.
    fn replace_transcript(&mut self, events: &[AgentEvent], now: Instant) {
        self.transcript = self.transcript.fresh_like();
        self.transcript.set_tools_expanded(self.toggles.tools_expanded);
        self.transcript.set_show_thinking(self.toggles.show_thinking);
        for event in events {
            self.transcript.push(event, now);
        }
        // An open search looks in the new conversation.
        self.find_edit(|_| true, now);
    }

    /// Queues `dialog` with the reply its answer goes to.
    fn push_dialog(&mut self, dialog: Dialog, reply: Reply) {
        self.dialogs.push_back((dialog, reply));
    }

    /// The host's command data: the commands' lists, and the rows the Settings tab shows (it keeps its cursor).
    fn set_command_data(&mut self, data: CommandData) {
        self.commands = data;
        if let Some(crate::overlay::Overlay::Login(panel)) = self.overlay.as_mut() {
            panel.refresh(&self.commands.login_signed_in, &self.commands.login_external);
        }
        let rows = self.commands.settings.clone();
        if let Some(settings) = self.side.view_mut::<SettingsSide>() {
            settings.set_rows(rows);
        }
    }

    /// The newer release the Settings tab offers (`None`: its button checks for one).
    fn set_update(&mut self, version: Option<String>) {
        if let Some(settings) = self.side.view_mut::<SettingsSide>() {
            settings.set_update(version);
        }
    }

    /// Applies an extension UI request that arrived at `now`.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per UI request, each one call; the open_view arm (VM-67) is the newest"
    )]
    pub fn handle_ui(&mut self, req: UiRequest, now: Instant) {
        // Every request changes what is shown (a notice, a dialog): paint it now, not at the next key.
        self.dirty = true;
        self.drop_abandoned(now);
        self.sync_approval_voice();
        match req {
            UiRequest::Notify { text, level } => self.widgets.notify(text, level, now),
            UiRequest::CacheBust { text } | UiRequest::Notice { text } => self.warning_notice(&text, now),
            UiRequest::Select { title, items, reply } => {
                self.push_dialog(Dialog::Select(Select::new(title, items)), Reply::Select(reply));
            }
            UiRequest::Usage(providers) => self.set_usage(providers),
            UiRequest::Report { title, lines } => {
                self.push_dialog(Dialog::Report(Report::new(title, lines)), Reply::Report);
            }
            UiRequest::Input {
                title,
                placeholder,
                masked,
                reply,
            } => self.push_input(Input::new(title), placeholder, masked, reply),
            UiRequest::InputDescribed {
                title,
                description,
                placeholder,
                reply,
            } => self.push_input(
                Input::new(title).with_description(description),
                placeholder,
                false,
                reply,
            ),
            UiRequest::Confirm { title, message, reply } => self.push_confirm(Confirm::new(title, message), reply),
            UiRequest::ConfirmDefaultNo { title, message, reply } => {
                self.push_confirm(Confirm::new_default_no(title, message), reply);
            }
            UiRequest::Ask(request) => self.push_ask(request),
            UiRequest::Approve {
                id,
                request,
                until,
                reply,
                front,
            } => {
                let dialog = Dialog::Approval(
                    ApprovalDialog::new(&request)
                        .with_deadline(until, now)
                        .with_voice(self.voice.strip.is_on()),
                );
                let reply = Reply::Approve(id, reply, request.offers_session, front);
                self.push_approval(dialog, reply, now);
            }
            // The approval's deadline passed: its dialog goes, the call was already denied by the bridge.
            UiRequest::ApproveExpired { id } => self.approve_expired(id, now),
            UiRequest::ApproveWithdrawn { id } => self.approve_withdrawn(id, now),
            UiRequest::RestartCheck { text } => self.set_restart_check(text),
            UiRequest::OpenView {
                name,
                by_operator,
                reply,
            } => {
                let answer = if by_operator {
                    let answer = self.open_view_named(&name);
                    self.side.ask();
                    answer
                } else {
                    self.agent_opens_view(&name)
                };
                let _ = reply.send(answer);
            }
            UiRequest::Document(call) => self.document_call(call),
            // The status and widget side of the request: its own method keeps `handle_ui` inside its line budget.
            widget @ (UiRequest::SetWidget { .. }
            | UiRequest::SetRuns(_)
            | UiRequest::SetInbox(_)
            | UiRequest::SetStatus { .. }
            | UiRequest::SetFooter(_)
            | UiRequest::SetHeader(_)
            | UiRequest::SetWorking(_)) => self.handle_widget(widget, now),
            UiRequest::SetFooterData(data) => self.set_footer_data(*data, now),
            UiRequest::SetIconMode(mode) => self.set_icon_mode(mode),
            UiRequest::SetModelState(state) => self.prompt.set_model_state(state),
            UiRequest::SetThinkingLabel(label) => self.transcript.set_thinking_label(label),
            UiRequest::SetBudget(line) => self.footer.set_budget_line(line),
            UiRequest::Voice(event) => self.voice_event(event, now),
            UiRequest::Hold(report) => self.hold_report(report),
            UiRequest::QuoteSpoken(quote) => self.quote_was_spoken(&quote),
            UiRequest::HoldReady(ready) => self.set_hold_ready(ready),
            UiRequest::VoiceConfigured(configured) => self.voice.configured = configured,
            UiRequest::SetCommandData(data) => self.set_command_data(*data),
            UiRequest::OpenLogin => self.open_overlay(crate::overlay::Overlay::Login(crate::overlay::LoginPanel::new(
                &self.commands.login_signed_in,
                &self.commands.login_external,
            ))),
            UiRequest::SetUpdate(version) => self.set_update(version),
            UiRequest::ModelsRefreshed(refresh) => self.models_refreshed(*refresh),
            UiRequest::SetTodo(state) => self.show_todo(*state), // one arm; the state is computed by the host
            UiRequest::ReplaceTranscript(events) => self.replace_transcript(&events, now),
            UiRequest::SetFolder { cwd, attachments } => self.set_folder(cwd, attachments),
            UiRequest::SetJobsShell(program) => self.set_jobs_shell(program),
            UiRequest::AppendHistory(events) => self.load_history(events, now),
            UiRequest::OlderHistory(source) => self.transcript.set_older(source),
            UiRequest::PrefillEditor(text) => {
                // Ahead of what was typed meanwhile: neither is lost.
                let typed = self.editor.text();
                let draft = if typed.trim().is_empty() {
                    text
                } else {
                    format!("{text}\n\n{typed}")
                };
                self.editor.set_text(&draft);
            }
            UiRequest::UserShell(update) => self.user_shell_update(update, now),
            UiRequest::ReturnPrompt(text) => self.put_back(&[text]),
            UiRequest::Dequeued(texts) => self.restore_queued(&texts, now),
            UiRequest::Stop => self.quit = true,
            UiRequest::SetRecent(recent) => self.first_frame.set_recent(*recent),
            UiRequest::SetActivity(activity) => self.first_frame.set_activity(*activity),
            UiRequest::SetResume(data) => self.set_resume(*data),
            UiRequest::SetSkills(data) => self.set_skills(*data),
            UiRequest::ResumeDeleted { path, result } => self.resume_deleted(&path, result),
            UiRequest::SessionSwitched => self.stop_shell(),
            UiRequest::ResumeRenamed { path, name, result } => self.resume_renamed(&path, &name, result),
            UiRequest::SetResumePreview { path, result } => self.resume_preview(&path, result),
            UiRequest::Browser { request, reply } => _ = reply.send(self.browser_request(request)),
            UiRequest::ImportProviders(update) => self.set_import(update),
            UiRequest::Handover(handover) => self.handover = Some(handover),
            UiRequest::SetMcp(data) => self.set_mcp(*data),
        }
        self.place_usage(now);
        self.dirty = true;
    }
}
