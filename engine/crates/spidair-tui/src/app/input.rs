//! The keys that change the app's state beyond the editor's own: the keymap's actions, the dialogs' answers, the
//! slash commands the editor submits, and the double presses (Ctrl+C to quit, Esc to `/tree`). The routing is
//! [`App::handle_key`]; the transcript's views and the plan toggle are in the app shell.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

use super::plan::PlanRequest;
use super::plan_tab::{self, PlanKey};
use super::{App, AppCommand, QUIT_WINDOW, Reply, is_program_notice};
use crate::commands::complete::Accept;
use crate::commands::{self, CommandOutcome};
use crate::component::{Component, Handled};
use crate::dialog::{Dialog, DialogOutcome, PlanChoice, Select, SelectItem};
use crate::keys::{self, Action, PanelAction, PanelContext};
use crate::panel::browser::BrowserView;
use crate::text::slice_or_empty;
use crate::theme::Token;
use crate::widgets::Level;
use tokio::sync::mpsc::UnboundedReceiver;

/// How long the typing must pause before a question of the agent's takes the typed keys (see [`App::typed_ahead`]).
const TYPING_PAUSE: Duration = Duration::from_secs(1);

impl App {
    /// The key as the text it types: on Windows a character that `AltGr` made (reported as Ctrl+Alt) is the character,
    /// unless its chord is bound (see [`keys::altgr_text_key`]). Elsewhere the key is unchanged.
    pub(super) fn typed_key(&self, key: KeyEvent) -> KeyEvent {
        let bound = self.keymap.action(key).is_some() || keys::panel_bound(key);
        keys::altgr_text_key(key, cfg!(windows), bound)
    }

    /// Whether `key` is a character with Super, Hyper or Meta held that nothing is bound to. A terminal with kitty's
    /// keyboard protocol passes such chords on (Cmd+C, Super+V): they type no letter, wherever the keys are. The browser
    /// view keeps them, since its page has shortcuts of its own.
    pub(super) fn is_foreign_chord(&self, key: KeyEvent) -> bool {
        let foreign = KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META;
        matches!(key.code, KeyCode::Char(_))
            && key.modifiers.intersects(foreign)
            && self.keymap.action(key).is_none()
            && !self.browser_takes_keys()
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent, now: Instant) -> Option<AppCommand> {
        self.widgets.key_pressed(now);
        // With voice off the only voice text on screen is a failure notice, and it lasts for one key.
        if !self.voice.strip.is_on() {
            self.voice.strip.clear_notice();
        }
        // Ctrl+C keeps its double press in front of a panel: the way out of the app must not depend on what is open. A
        // focused terminal keeps its Ctrl+C: its shell gets it (the foreground job's interrupt), and no press quits from it.
        // With a question in front the shell does not have the keys, and Ctrl+C is the app's again.
        let shell_keeps_quit = self.side.takes_quit_keys() && self.dialogs.is_empty();
        if self.keymap.action(key) == Some(Action::Clear) && !shell_keeps_quit {
            return self.clear_key(now);
        }
        // Whether the prompt has the keys before this press: an Esc another box or panel had is theirs, and the press
        // that moves the keys back to the prompt is consumed (see [`App::escape`]).
        let prompt_owns = !self.keys_elsewhere();
        if !self.side.focused() {
            self.settle_slash();
        }
        // An overlay panel in front takes every key: the dialogs, the editor and the app's bindings wait.
        if self.overlay.is_some() {
            return self.overlay_key(key);
        }
        // The welcome screen's alt+1 to alt+3 resume the recent sessions it lists, when that row exists. Taken before the
        // side panel, so they do not open its tabs there; a slot with no session falls through to the side panel's tab key.
        if let Some(id) = self.welcome_resume(key) {
            return Some(AppCommand::Resume(id));
        }
        // The find bar, while it has the keys, takes every key: typed ones edit the query, Up/Down/Enter step and Esc
        // closes. Ctrl+C above keeps its double press, and a dialog in front keeps its own keys below.
        if self.find_takes_keys() && self.find_key(key, now) {
            return None;
        }
        if self.toggle_focus_key(key) {
            return None;
        }
        // The voice panel's keys (its chords and its picker) come before the app's bindings (VM-95).
        if self.voice_key(key, now) {
            return self.take_voice_command().map(AppCommand::Voice);
        }
        self.handle_app_key(key, now, prompt_owns)
    }

    /// The session an alt+1 to alt+3 key resumes from the welcome's Resume rows (0 is the newest), while the welcome
    /// screen has the keys: no conversation yet, no dialog in front, and the side column not focused (its keys are its
    /// tabs'). `None` otherwise, and when the row does not exist, so the key goes on to the side panel's tab.
    fn welcome_resume(&self, key: KeyEvent) -> Option<String> {
        if key.modifiers != KeyModifiers::ALT
            || !self.dialogs.is_empty()
            || self.side.focused()
            || !self.welcome_shows()
        {
            return None;
        }
        let slot = match key.code {
            KeyCode::Char('1') => 0,
            KeyCode::Char('2') => 1,
            KeyCode::Char('3') => 2,
            _ => return None,
        };
        self.first_frame.session_id(slot).map(str::to_owned)
    }

    /// Tab between the side column and the open file view: true when it moved the focus. The buffer being edited
    /// keeps Tab (it is text), so the toggle waits for the view's Nav stage, and a dialog in front keeps the key.
    fn toggle_focus_key(&mut self, key: KeyEvent) -> bool {
        let tab = key.code == KeyCode::Tab && key.modifiers == KeyModifiers::NONE;
        if !tab
            || !self.edit.is_open()
            || self.edit.stage() == crate::panel::edit::Stage::Edit
            || !self.dialogs.is_empty()
        {
            return false;
        }
        if self.edit.is_focused() {
            self.edit.blur();
            self.side.set_focused(true);
        } else {
            self.edit.focus();
            self.side.set_focused(false);
        }
        self.dirty = true;
        true
    }

    /// The keys the app's bindings and the prompt take. `prompt_owns`: the prompt had the keys before the press (see
    /// [`App::handle_key`]); only then does Esc reach the prompt's stop.
    fn handle_app_key(&mut self, key: KeyEvent, now: Instant, prompt_owns: bool) -> Option<AppCommand> {
        if self.app_key(key, now) {
            return self.after_app_key();
        }
        // Shift+Tab cycles the thinking level (Pi) only while the prompt has the keys. A dialog's Confirm toggle, a
        // focused side tab (its Shift+Tab moves its panes, or does nothing) and the other panes keep the key: a level
        // change the operator did not mean rewrites the cache.
        if key.code == KeyCode::BackTab && prompt_owns {
            return self.cycle_thinking(now);
        }
        // Tab moves the focus between the side column and the main area's file view, with the view's rule as the
        // marker. A buffer being edited keeps Tab (it is text), so the toggle waits for the view's Nav stage.
        let action = self.keymap.action(key);
        if let Some(view) = self.view_action(action) {
            self.view(view, now);
            return None;
        }
        let editing = match self.dialog_key(key, now) {
            Ok(open) => self.prompt_sees(key, open),
            Err(sent) => return sent,
        };
        if editing && self.completion.handle_key(key) == Handled::Consumed {
            return self.accept_completion(now);
        }
        let handled = match action {
            Some(key @ (Action::Dequeue | Action::PasteImage)) if editing => Some(self.prompt_key(key, now)),
            Some(Action::Exit) if editing && self.editor.is_empty() => Some(self.quit_request()),
            Some(Action::CycleForward) if editing => Some(self.cycle_model(true, now)),
            Some(Action::CycleBackward) if editing => Some(self.cycle_model(false, now)),
            Some(Action::SelectModel) if editing => Some(self.run_command("/model", now)),
            Some(Action::EditorExternal) if editing => Some(Some(AppCommand::ExternalEditor)),
            Some(Action::FollowUp) if editing && self.running => Some(self.queue_follow_up(now)),
            _ => None,
        };
        if let Some(out) = handled {
            return out;
        }
        if self.end_of_chat(key, editing) || !editing {
            return None;
        }
        if self.editor.handle_key(key) == Handled::Consumed {
            self.last_typed = (!self.editor.is_empty()).then_some(now);
            return self.submitted(now);
        }
        match action {
            Some(Action::Interrupt) if prompt_owns => self.escape(now),
            _ => None,
        }
    }

    /// End is the prompt's while it moves the cursor to the end of the line. When the cursor is there already, or a dialog
    /// that does not use the key is in front (not `editing`), the chat on show goes to its end and follows again. True when
    /// the chat took the key.
    fn end_of_chat(&mut self, key: KeyEvent, editing: bool) -> bool {
        let plain = key.code == KeyCode::End && key.modifiers.is_empty();
        if !plain || !self.chat_on_show() {
            return false;
        }
        let caret = self.editor.cursor_offset();
        if editing {
            self.editor.handle_key(key);
        }
        if self.editor.cursor_offset() == caret {
            self.shown_transcript_mut().scroll_to_bottom();
        }
        true
    }

    /// Whether the editor sees `key`, with no dialog `open`. Enter in the side column never sends the prompt's draft: a
    /// view with nothing to open leaves the key unused.
    fn prompt_sees(&self, key: KeyEvent, open: bool) -> bool {
        open && !(key.code == KeyCode::Enter && self.side.focused())
    }

    /// The transcript's view `action` asks for, unless the question in front wants the key: Page Up and Page Down are its
    /// own when it has more to show than fits.
    fn view_action(&self, action: Option<Action>) -> Option<Action> {
        let paged = self.dialogs.front().is_some_and(|(dialog, _)| dialog.is_cut());
        action.filter(|a| a.is_view() && !(paged && matches!(a, Action::PageUp | Action::PageDown)))
    }

    /// A question the user did not open (an approval, a plan, a questionnaire, a host's or tool's yes/no) that comes while
    /// they are typing does not take the words meant for the prompt as its answer: the `y` of a word would allow a command
    /// nobody read. Until the typing pauses for [`TYPING_PAUSE`], a typed character, Backspace and the prompt's editing
    /// chords go on into the prompt and Enter does nothing (it does not make the pause longer: whoever presses it is done
    /// typing). The other keys (Esc, the arrows) are the question's at once. The dialog says so meanwhile
    /// ([`App::typing_held_until`]). True when the key was typing.
    fn typed_ahead(&mut self, key: KeyEvent, now: Instant) -> bool {
        if self.typing_held_until(now).is_none() {
            return false;
        }
        match key.code {
            // The prompt's own chords too (Ctrl+A, Ctrl+Y, Alt+B): the user is still editing.
            KeyCode::Char(_) | KeyCode::Backspace
                if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() || self.keymap.action(key).is_none() =>
            {
                self.editor.handle_key(key);
                self.last_typed = Some(now);
            }
            KeyCode::Enter => {}
            _ => return false,
        }
        true
    }

    /// While the typed keys go to the prompt although a question is in front (see [`App::typed_ahead`]): when that ends if
    /// nothing more is typed.
    pub(super) fn typing_held_until(&self, now: Instant) -> Option<Instant> {
        let asked = self.dialogs.front().is_some_and(|(dialog, reply)| match dialog {
            Dialog::Approval(_) | Dialog::Ask(_) | Dialog::Plan(_) => !dialog.uses_editor(),
            // The confirms the app itself asks (an unsaved buffer, a job to stop) follow a key of the user's.
            Dialog::Confirm(_) => matches!(reply, Reply::Confirm(_)),
            // The host's list: a program's message can raise the cache question while the user types.
            Dialog::Select(_) => matches!(reply, Reply::Select(_)),
            _ => false,
        });
        let until = self.last_typed? + TYPING_PAUSE;
        (asked && now < until).then_some(until)
    }

    /// The typing has paused at `now`: the question in front takes the keys from here on. True when the dialog must be drawn
    /// again without the line that said otherwise.
    pub(super) fn end_typing_hold(&mut self, now: Instant) -> bool {
        let over = self.last_typed.is_some_and(|at| now >= at + TYPING_PAUSE);
        if over {
            self.last_typed = None;
        }
        over && !self.dialogs.is_empty()
    }

    /// `?` on an empty prompt names the frame's glyphs in the notice line instead of being typed.
    fn legend_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let question = key.code == KeyCode::Char('?') && key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        if !question || !self.dialogs.is_empty() || !self.editor.is_empty() {
            return false;
        }
        let legend = crate::prompt_frame::legend(self.prompt.glyphs());
        self.widgets.notify(legend, Level::Info, now);
        true
    }

    /// The front dialog takes the key first: `Err` when it used it (with what it sent) or the key was still typing for the
    /// prompt (see [`App::typed_ahead`]), else `Ok` with whether the editor
    /// and its list may see the key (no dialog is open).
    fn dialog_key(&mut self, key: KeyEvent, now: Instant) -> Result<bool, Option<AppCommand>> {
        if self.typed_ahead(key, now) || self.answer_repeats(key, now) {
            return Err(None);
        }
        let open = self.dialogs.len();
        let used = self.front_dialog_key(key, now);
        if self.dialogs.len() < open {
            self.last_answer = Some((Some(key.code), now));
        }
        used
    }

    /// [`App::dialog_key`] once the key is known to be the front dialog's.
    fn front_dialog_key(&mut self, key: KeyEvent, now: Instant) -> Result<bool, Option<AppCommand>> {
        if let PlanKey::Used(sent) = self.plan_decision_key(key, now) {
            return Err(sent);
        }
        let Some((dialog, _)) = self.dialogs.front_mut() else {
            return Ok(true);
        };
        let handled = dialog.handle_key(key);
        let sent = self.line_from_dialog().or_else(|| self.finish_dialog(now));
        if handled == Handled::Consumed {
            Err(sent)
        } else {
            Ok(false)
        }
    }

    /// A line typed or pasted into the front list that is none of its choices: it was meant for the prompt, so it goes there,
    /// behind what the prompt holds. A program's line goes to the host as its message: nobody is there to send it.
    pub(super) fn line_from_dialog(&mut self) -> Option<AppCommand> {
        let Some((Dialog::Select(select), _)) = self.dialogs.front_mut() else {
            return None;
        };
        let line = select.take_line()?;
        if is_program_notice(&line) {
            select.line_went_to_agent();
            return Some(self.programs_line(&line));
        }
        let held = self.editor.text();
        let text = if held.trim().is_empty() {
            line
        } else {
            format!("{held}\n{line}")
        };
        self.editor.set_text(&text);
        None
    }

    /// The command of a line a program typed: not the operator's message, and no sign of them (see [`Presence`](super::Presence)).
    fn programs_line(&self, line: &str) -> AppCommand {
        self.presence.line_was_a_programs();
        AppCommand::FromProgram(line.trim().to_owned())
    }

    /// The prompt's keys that do not change the run: Alt+Up takes the queue back (the host answers), Ctrl+V pastes the
    /// clipboard into the prompt.
    fn prompt_key(&mut self, action: Action, now: Instant) -> Option<AppCommand> {
        if action == Action::PasteImage {
            self.paste_clipboard(now);
            None
        } else {
            Some(AppCommand::Dequeue)
        }
    }

    /// Alt+Enter while the agent runs: the prompt's text is queued as a follow-up for after the run.
    fn queue_follow_up(&mut self, now: Instant) -> Option<AppCommand> {
        if self.run_tab_read_only(now) {
            return None;
        }
        self.editor
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let pastes = self.editor.take_submitted_pastes();
        self.editor
            .take_submit()
            .and_then(|text| self.run_line(&text, &pastes, true, now))
    }

    /// A run's tab is read-only: a prompt typed there is not sent (it is the Agent's), and a notice says so. True when the
    /// tab is a run's, so the caller must not send.
    fn run_tab_read_only(&mut self, now: Instant) -> bool {
        if !matches!(self.tabs.current(), crate::panel::tabs::Current::Run(_)) {
            return false;
        }
        self.widgets.notify(
            "This run's tab is read-only: switch to the Agent's tab to send a prompt",
            Level::Info,
            now,
        );
        true
    }

    /// What a key the app used leaves for the run loop: the edit pane's `e` ($VISUAL/$EDITOR, which only the loop can
    /// run), else the URL bar's request to open a browser when there is none.
    fn after_app_key(&mut self) -> Option<AppCommand> {
        if self.edit_handoff.is_some() {
            return Some(AppCommand::ExternalEditor);
        }
        self.browser_mut()
            .and_then(BrowserView::take_open_request)
            .map(AppCommand::OpenBrowser)
    }

    /// Pasted text: the edit pane while it edits (its `i`), else the overlay in front, else the focused browser view, else
    /// the front dialog or the editor (a big paste is then offered as a file).
    pub(super) fn paste(&mut self, text: &str, now: Instant) -> Option<AppCommand> {
        if self.edit.on_paste(text) {
            return None;
        }
        // An empty paste is the terminal's paste of something it cannot send as text (an image): the clipboard is read
        // instead, into the prompt. Nothing else is open to take it.
        if text.is_empty() && self.overlay.is_none() && self.dialogs.is_empty() {
            self.paste_clipboard(now);
            return None;
        }
        self.replay_slash(now);
        if (self.side_modal() || self.side.takes_text()) && self.side.paste(text) {
            return None;
        }
        if self.overlay_open() {
            return self.overlay_paste(text);
        }
        if self.browser_paste(text, now) {
            return None;
        }
        self.paste_text(text, now)
    }

    /// The prompt the editor just submitted: a slash command runs here, anything else goes to the agent.
    pub(super) fn submitted(&mut self, now: Instant) -> Option<AppCommand> {
        // Taken first, so a command leaves no pastes behind.
        let pastes = self.editor.take_submitted_pastes();
        let text = self.editor.take_submit()?;
        self.run_line(&text, &pastes, false, now)
    }

    /// A line the operator submitted, from Enter or from Alt+Enter (`follow_up`): its command runs, else it is sent as
    /// a prompt. A `/plan` with text turns plan mode on and sends the text in it, as typing `/plan` and then the text
    /// would. An inline command that was pasted is text (see [`commands::inline_from_paste`]).
    fn run_line(&mut self, text: &str, pastes: &[String], follow_up: bool, now: Instant) -> Option<AppCommand> {
        // The typing is over, also for a name the command list completed: a question the line opens takes the next key.
        self.last_typed = None;
        if is_program_notice(text) {
            return Some(self.programs_line(text));
        }
        let from_paste = commands::inline_from_paste(text, pastes)
            || commands::inline_from_paste(text, self.editor.submitted_inline_pastes());
        if let Some(prompt) = commands::plan_prompt(text).filter(|_| !from_paste) {
            if self.run_tab_read_only(now) || !self.plan_on(now) {
                // The text stays in the editor: it is the operator's to send. A request for a plan never goes out as
                // one that may write.
                self.editor.set_text(text);
                return None;
            }
            return self.submit_prompt(commands::unescape(&prompt), pastes, follow_up, now);
        }
        let typed_single_line = pastes.is_empty() && !text.contains('\n');
        if let Some(outcome) =
            commands::dispatch_submitted(text, &self.commands, typed_single_line).filter(|_| !from_paste)
        {
            self.show_the_end_for_a_sentence(text);
            return self.run_outcome(outcome, now);
        }
        if self.run_tab_read_only(now) {
            // The text stays in the editor: it is the operator's, to send from the Agent's tab.
            self.editor.set_text(text);
            return None;
        }
        self.submit_prompt(commands::unescape(text), pastes, follow_up, now)
    }

    /// A line with a command inside it (`fix the tests /afk`) is a message the operator typed, so the chat goes to its end
    /// as for any other; a line that starts with `/` is a command and leaves the chat where it is.
    fn show_the_end_for_a_sentence(&mut self, line: &str) {
        if !line.trim_start().starts_with('/') {
            self.transcript.scroll_to_bottom();
        }
    }

    /// Tab or Enter on the command list: the editor takes the name (Enter then submits it, as Pi does).
    pub(super) fn accept_completion(&mut self, now: Instant) -> Option<AppCommand> {
        match self.completion.take_accept()? {
            Accept::Fill { name, token } => {
                // A space follows the name, unless the text has whitespace there already.
                let text = self.editor.text();
                let space = if slice_or_empty(&text, token.end..).starts_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                self.editor.replace_range(token, &format!("/{name}{space}"));
            }
            Accept::Submit { name, token } => {
                self.editor.replace_range(token, &format!("/{name}"));
                self.editor
                    .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                return self.submitted(now);
            }
        }
        None
    }

    /// Runs what a slash command answered: sends it, shows its notice, or opens its pick. Crate-visible for the tests.
    pub(crate) fn run_outcome(&mut self, outcome: CommandOutcome, now: Instant) -> Option<AppCommand> {
        match outcome {
            // `/edit`: the pane is the app's own, so the command never leaves for the host.
            CommandOutcome::Send(AppCommand::OpenEditView { path, line }) => {
                self.open_edit_view(path, line, now);
                None
            }
            // `/settings`: the Settings tab is the app's own side tab.
            CommandOutcome::Send(AppCommand::OpenSettingsTab) => {
                self.open_settings_tab();
                None
            }
            CommandOutcome::Send(AppCommand::Quit) => self.quit_request(),
            CommandOutcome::Send(command) => Some(self.sent(command)),
            CommandOutcome::Overlay(overlay) => {
                self.open_overlay(*overlay);
                // A panel may ask the host for something as it opens (`/import-providers` detects).
                self.overlay_outcome()
            }
            // A multi-line notice is a list (`/hotkeys`): its first line is the title, the rest read-only items.
            CommandOutcome::Notice(text) if text.contains('\n') => {
                let mut lines = text.lines();
                let title = lines.next().unwrap_or_default();
                let items = lines.map(|line| SelectItem {
                    label: line.to_owned(),
                    description: None,
                });
                let select = Select::new(title, items);
                self.dialogs
                    .push_back((Dialog::Select(select), Reply::Pick(Vec::new())));
                None
            }
            CommandOutcome::Notice(text) => {
                self.widgets.notify(text, Level::Info, now);
                None
            }
            CommandOutcome::TogglePlan => {
                self.toggle_plan(now);
                None
            }
            CommandOutcome::Pick { title, items } => {
                let choices = items.iter().map(|item| SelectItem {
                    label: item.label.clone(),
                    description: item.detail.clone(),
                });
                let select = Select::new(title, choices);
                let commands = items.into_iter().map(|item| item.command).collect();
                self.dialogs.push_back((Dialog::Select(select), Reply::Pick(commands)));
                None
            }
        }
    }

    /// Notes a command leaving for the host; `/quit` ends the app.
    pub(super) fn sent(&mut self, command: AppCommand) -> AppCommand {
        match command {
            AppCommand::Quit => self.quit = true,
            AppCommand::SetThinking(level) => self.show_thinking_level(level),
            _ => {}
        }
        command
    }

    /// Shows the chosen thinking level on the key press, before the host has set it. The host answers with the level in
    /// force: the same one, or the old one when it refuses the change or asks first. A level the model does not list is
    /// left to the host, which clamps it.
    fn show_thinking_level(&mut self, level: spidair_types::ThinkingLevel) {
        if !self.commands.thinking_levels.contains(&level) {
            return;
        }
        let name = Some(level.as_str().to_owned());
        self.commands.thinking.clone_from(&name);
        if self.footer.data.thinking_level.is_some() {
            self.footer.data.thinking_level = name;
        }
        self.dirty = true;
    }

    /// Takes the answer of the front dialog once it is done; its reply may be a command for the host. A plan's answer
    /// is also noted in the transcript.
    pub(super) fn finish_dialog(&mut self, now: Instant) -> Option<AppCommand> {
        let outcome = self.dialogs.front()?.0.outcome()?;
        let (dialog, reply) = self.dialogs.pop_front()?;
        if let Reply::Ask(tx) = reply {
            tx.send(dialog.into_answers()).ok();
            return None;
        }
        if let Reply::Plan(_) = reply {
            let note = match outcome {
                DialogOutcome::Confirmed(true) => "Plan approved; plan mode is off.",
                DialogOutcome::Confirmed(false) => "Plan rejected; the model will revise it.",
                DialogOutcome::Submitted(_) => "Revision requested; the model will revise the plan.",
                _ => "Plan dismissed.",
            };
            self.transcript.push_note(note, Token::Muted, now);
            self.decide_plan(plan_tab::decision_of(&outcome));
        }
        if let Reply::AttachPaste(text) = reply {
            self.answer_paste(&text, &outcome, now);
            return None;
        }
        if let Reply::Attach(offer) = reply {
            let command = self.answer_attach(offer, &outcome, now);
            return Some(self.sent(command));
        }
        if let Reply::Quit = reply {
            return (outcome == DialogOutcome::Confirmed(true)).then(|| self.sent(AppCommand::Quit));
        }
        if let Reply::SaveConflict(path) = reply {
            self.answer_save_conflict(&path, &outcome, now);
            return None;
        }
        if let Reply::OpenNote { path, title, discard } = reply {
            // The answer to "Discard the changes to <file> and open <note>?": a yes opens the note, anything else
            // (no, Esc) keeps the buffer as it is.
            if outcome == DialogOutcome::Confirmed(true) {
                self.open_note_discarding(path, title, &discard, now);
            }
            return None;
        }
        if let Reply::OpenEditView { open, discard } = reply {
            // The answer to "Discard the changes to <file> and open <file>?": a yes opens the file as the clean path
            // would, anything else keeps the buffer.
            if outcome == DialogOutcome::Confirmed(true) {
                self.open_edit_view_discarding(open, &discard, now);
            }
            return None;
        }
        if let Reply::CloseTab(path) = reply {
            // The answer to "Discard the changes to <file> and close it?": a yes drops the tab and its buffer, anything
            // else keeps both (the tab stays, dirty, as it was).
            if outcome == DialogOutcome::Confirmed(true) {
                let slots = self.tabs.items(&self.edit);
                let next = slots
                    .iter()
                    .position(|slot| slot.view == crate::panel::tabs::Current::File(path.clone()))
                    .map_or(crate::panel::tabs::Current::Agent, |i| self.tabs.neighbour(&slots, i));
                self.close_file_tab(&path, next);
            }
            return None;
        }
        if matches!(reply, Reply::StopJob(_) | Reply::StopRun(_) | Reply::RunMessage(_)) {
            return Self::answer_run_box(reply, outcome);
        }
        if let Reply::SwitchEdit { path, discard } = reply {
            // The same question from the edit pane's own `[`/`]`: a yes opens the file in the pane, anything else
            // keeps the buffer.
            if outcome == DialogOutcome::Confirmed(true) {
                self.switch_edit_discarding(path, &discard);
            }
            return None;
        }
        let command = reply.send(outcome)?;
        Some(self.sent(command))
    }

    /// A plan from the agent: the plan tab shows it in full, and the prompt area asks for the decision.
    pub(super) fn handle_plan(&mut self, req: PlanRequest, now: Instant) {
        self.show_plan(&req.plan, now);
        self.dialogs
            .push_back((Dialog::Plan(PlanChoice::new()), Reply::Plan(req.reply)));
        self.dirty = true;
    }

    /// Keeps the footer's `PLAN` badge equal to the shared plan mode (the agent's `propose_plan` may turn it off).
    pub(super) fn sync_plan(&mut self) {
        if let Some(mode) = &self.plan {
            let on = mode.enabled();
            if self.footer.data.plan != on {
                self.footer.set_plan(on);
                self.dirty = true;
            }
        }
    }

    /// Marks the UI loop as live for the approver and takes the plan requests (none without plan mode).
    pub(super) fn attach_plan(&mut self) -> UnboundedReceiver<PlanRequest> {
        self.plan_live.store(true, Ordering::Release);
        self.plan_requests
            .take()
            .unwrap_or_else(|| tokio::sync::mpsc::unbounded_channel().1)
    }

    /// Shift+Tab: the next thinking level the model supports, wrapping after the highest (Pi's cycleThinkingLevel).
    fn cycle_thinking(&mut self, now: Instant) -> Option<AppCommand> {
        let levels = &self.commands.thinking_levels;
        if levels.len() < 2 {
            self.widgets
                .notify("Current model does not support thinking", Level::Info, now);
            return None;
        }
        let current = self.commands.thinking.as_deref();
        let at = levels.iter().position(|l| Some(l.as_str()) == current);
        let next = levels[at.map_or(0, |i| (i + 1) % levels.len())];
        self.widgets
            .notify(format!("Thinking level: {}", next.as_str()), Level::Info, now);
        Some(self.sent(AppCommand::SetThinking(next)))
    }

    /// `/plan`: toggles plan mode, the footer badge follows.
    pub(super) fn toggle_plan(&mut self, now: Instant) {
        let on = self.plan.as_ref().is_some_and(|plan| !plan.enabled());
        self.set_plan(on, now);
    }

    /// Turns plan mode on for a `/plan` with text; false, with a notice, when this session has no plan mode.
    fn plan_on(&mut self, now: Instant) -> bool {
        self.set_plan(true, now);
        self.plan.is_some()
    }

    fn set_plan(&mut self, on: bool, now: Instant) {
        let Some(plan) = self.plan.as_ref() else {
            self.widgets
                .notify("Plan mode is not available in this session", Level::Info, now);
            return;
        };
        plan.set(on);
        self.footer.set_plan(on);
        let text = if on {
            "Plan mode on: read-only until the plan is approved"
        } else {
            "Plan mode off"
        };
        self.widgets.notify(text, Level::Info, now);
    }

    /// alt+8 has no tab while the strip has fewer than eight views: the strip's trailing chevron is the collapse button,
    /// not an eighth tab, so the key does what the chevron does.
    fn chevron_key(&self, key: KeyEvent) -> bool {
        key.modifiers == KeyModifiers::ALT && key.code == KeyCode::Char('8') && self.side.view_ids().len() < 8
    }

    /// Bindings that win over the editor, the dialogs and the keymap, in this order: the edit pane's toggle (ctrl+alt+e
    /// and F7), a side view that has a box open (every key is the panel's), the side panel's width keys (Alt+<, Alt+-, Alt+> and Alt+=),
    /// the edit pane while it has the keys, the side panel's keys (its view switch, width, focus and the focused view's
    /// keys), the browser's keys (Ctrl+X stops or resumes the agent, F6 focuses the URL line, and with the view or the URL
    /// line focused every key but Ctrl+C and Ctrl+L, which stay the app's), and the run panel's keys. Three exceptions:
    /// with the browser view focused, Alt+Left and Alt+Right are its history (back, forward) and not the side panel's tab
    /// steps; the edit pane only takes keys without Alt, so alt+5 still shows the Git tab while a file is being edited;
    /// and `enter` on the Notes tab is the note's to open even while the pane has the keys, because the pane's own
    /// `enter` would enter Edit on the file it shows instead of opening the note the operator asked for. True when `key`
    /// was one.
    pub(super) fn app_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        // A focused shell keeps every key: Ctrl+P is its previous command and Ctrl+F its cursor's way right.
        if self.side.takes_quit_keys() && self.dialogs.is_empty() {
            self.side_key(key, now);
            return true;
        }
        // Ctrl+F and Ctrl+Shift+F open the find bar wherever the keys are: the edit pane's buffer would otherwise take
        // the key, and the emacs binding it used to have in the prompt is gone.
        if self.keymap.action(key) == Some(Action::Find) {
            self.open_find();
            return true;
        }
        // The edit pane's toggle is the app's first: the panel, the browser and the editor never see it.
        if self.keymap.action(key) == Some(Action::ToggleEditView) {
            self.toggle_edit_view(now);
            return true;
        }
        // The main area's next view is the app's too, wherever the keys are: alt+0 is the Settings tab's key, so the
        // main views cycle on alt+m.
        if self.keymap.action(key) == Some(Action::CycleMainView) {
            self.cycle_main_view();
            return true;
        }
        // Alt+Shift+B is the Board's, wherever the keys are: Alt+B stays the editor's word back (operator, 2026-12-20).
        if self.keymap.action(key) == Some(Action::OpenBoard) {
            self.open_board();
            return true;
        }
        // Ctrl+P opens the Files tab's search field from anywhere, the prompt and the edit pane included, unless a dialog
        // is in front (a dialog keeps every key).
        if key.code == KeyCode::Char('p') && key.modifiers == KeyModifiers::CONTROL && self.dialogs.is_empty() {
            self.open_files_search();
            return true;
        }
        // A side view with a box open (the Git tab's commit box) keeps every key, Esc and alt+0 included; the panel
        // only does its own thing with a key the view did not use, and nothing reaches the prompt.
        // A question takes the keys from the box: nobody could answer it behind a search field or an input row.
        if self.side_modal() && self.dialogs.is_empty() {
            self.side_key(key, now);
            return true;
        }
        // Collapse or expand wins over everything below: the browser view and the panel never see this key.
        if self.keymap.action(key) == Some(Action::ToggleSidePanel) {
            self.toggle_side(now);
            return true;
        }
        if self.chevron_key(key) {
            self.toggle_side(now);
            return true;
        }
        // `?` on an empty prompt is the frame's legend, once the edit pane and the side panel have passed it on.
        if self.legend_key(key, now) {
            return true;
        }
        // Ctrl+N starts a note from anywhere: the prompt never types it. The edit pane keeps its own keys (a focused
        // buffer owns every key it understands, and a file being edited must not lose a character to the tab).
        if key.code == KeyCode::Char('n') && key.modifiers == KeyModifiers::CONTROL && !self.edit.is_focused() {
            self.new_note(now);
            return true;
        }
        if self.browser_takes_keys()
            && key.modifiers == KeyModifiers::ALT
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            return self.browser_key(key, now);
        }
        // The edit pane in the main area, while it has the keys. Alt-prefixed keys are the app's (and the panel's), so
        // alt+5 and alt+0 keep working with the pane focused. A dialog in front keeps them instead: the pane must not
        // type the `y` or `n` of its answer into the buffer (an unsaved buffer is exactly when one is asked).
        if self.edit.is_focused() && self.dialogs.is_empty() && !key.modifiers.contains(KeyModifiers::ALT) {
            // `enter` on the Notes tab opens the note, whether or not the pane has a file open: the tab was chosen (its
            // keys are the panel's) and the pane's own `enter` (enter Edit) would otherwise take the key. Files, Git
            // and the rest keep the pane's keys, as they always have.
            if key.code == KeyCode::Enter && self.side.current_id() == Some("notes") && self.side_key(key, now) {
                return true;
            }
            if self.edit_key(key, now) {
                return true;
            }
            // The pane did not use the key: the side column (a click on its tab hands it the keys, see
            // `App::side_mouse`) and the browser view come before the prompt, so a file open in the main area never
            // swallows the keys the operator means for the column. When neither takes it (no tab was chosen, no URL
            // line is live) it still reaches the prompt, as it always has.
            return self.side_key(key, now) || self.browser_key(key, now) || self.run_key(key);
        }
        self.rail_key(key) || self.side_key(key, now) || self.browser_key(key, now) || self.run_key(key)
    }

    /// The edit pane's keys, while it has them (see [`App::app_key`]). True when the pane used `key`.
    ///
    /// `e` hands the file to `$VISUAL`/`$EDITOR`: the request is taken here into [`App::edit_handoff`], for the run loop,
    /// which is the only one that owns the terminal. Esc the pane did not use (it does use it in Edit, to go back to
    /// Nav) puts the cursor back in the prompt and leaves the pane open: the run is not aborted and `/tree` (the double
    /// Esc) is not reached.
    fn edit_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if self.edit.on_key(key, now) {
            if let Some(handoff) = self.edit.take_external() {
                self.edit_handoff = Some(handoff);
            }
            if let Some(path) = self.edit.take_switch() {
                self.switch_edit_view(path);
            }
            return true;
        }
        if key.code != KeyCode::Esc {
            return false;
        }
        self.edit.blur();
        self.last_escape = None;
        true
    }

    /// Whether the browser view takes the keys: the Browser tab is drawn, no dialog is open, and its view or URL line has
    /// the focus; or the URL line has it (it works without a stream, see [`App::url_bar_live`]).
    pub(super) fn browser_takes_keys(&self) -> bool {
        (self.browser_drawn() && self.dialogs.is_empty() && self.browser().is_some_and(BrowserView::has_focus))
            || self.url_bar_focused()
    }

    /// Whether the browser's URL bar is live: the Browser tab is current in a drawn column. Unlike
    /// [`App::browser_drawn`] it does not need a stream: the operator can type a URL with no browser running.
    pub(super) fn url_bar_live(&self) -> bool {
        // Collapsed, the column is the rail: it still has a width, but the browser is not drawn, and the picture
        // rectangle of its last frame lies over the rail's icons (a click on them went to the page instead).
        self.side_area.width > 0 && !self.side.collapsed() && self.side.current_id() == Some("browser")
    }

    /// Whether the URL line has the keys: the bar is live, no dialog is open, and the line is focused.
    fn url_bar_focused(&self) -> bool {
        self.dialogs.is_empty()
            && self.side.current_id() == Some("browser")
            && self.browser().is_some_and(BrowserView::url_focused)
    }

    /// The browser's keys. Ctrl+X stops the agent while it drives and resumes it while it is paused (also with the tab
    /// hidden: a paused stream stays resumable). F6 focuses the URL line while the Browser tab is current, with or without
    /// a stream; so does Ctrl+L, but only while the page view or the URL line has the keys (otherwise it stays `/model`;
    /// in the URL line it does nothing). With the view or the URL line focused, every key goes to it except Ctrl+C,
    /// which keeps its app meaning (quit); the URL line takes every key, so none reaches the page or the prompt. Esc
    /// with pick mode on cancels it, whichever part has the focus. Alt+\ is never taken here (it is the side panel's
    /// toggle). True when the browser took `key`.
    pub(super) fn browser_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.code == KeyCode::Char('\\') && key.modifiers.contains(KeyModifiers::ALT) {
            return false;
        }
        if key.code == KeyCode::Esc
            && self.dialogs.is_empty()
            && self.browser_drawn()
            && self.browser().is_some_and(BrowserView::picking)
        {
            if let Some(view) = self.browser_mut() {
                view.cancel_pick();
            }
            self.send_browser(None);
            return true;
        }
        let paused = self.browser().is_some_and(|b| b.pause_reason().is_some());
        match keys::panel_action(key, PanelContext::Browser) {
            Some(PanelAction::StopBrowser) if self.browser_drawn() || paused => {
                self.stop_browser();
                return true;
            }
            Some(PanelAction::FocusUrl)
                if self.url_bar_live()
                    && self.dialogs.is_empty()
                    && (key.code == KeyCode::F(6) || self.browser_takes_keys()) =>
            {
                if let Some(view) = self.browser_mut() {
                    view.focus_url();
                }
                return true;
            }
            // F6 with the Browser tab hidden or its column not drawn: show the tab and focus the URL line. The column
            // appears on the next draw; the URL line takes keys before it (see `url_bar_focused`).
            Some(PanelAction::FocusUrl)
                if key.code == KeyCode::F(6) && self.dialogs.is_empty() && !self.url_bar_focused() =>
            {
                self.select_view("browser");
                if let Some(view) = self.browser_mut() {
                    view.focus_url();
                }
                self.dirty = true;
                return true;
            }
            _ => {}
        }
        let app_key = matches!(self.keymap.action(key), Some(Action::Clear));
        if !self.browser_takes_keys() || app_key {
            return false;
        }
        let sent = self.browser_mut().and_then(|view| view.key(key, now));
        self.send_browser(sent);
        true
    }

    /// A mouse event over the browser column (not under a dialog): the view takes it when the pointer is on its header (the
    /// buttons and the URL field work without a stream), in its picture, or when it releases or drags a press it began
    /// in the picture. The pointer's moves update the header's hover and never count as taken. True when the view took
    /// it.
    pub(super) fn browser_mouse(&mut self, m: MouseEvent, now: Instant) -> bool {
        let moved = m.kind == MouseEventKind::Moved;
        if matches!(m.kind, MouseEventKind::Down(_)) {
            let sent = self.browser_mut().and_then(|view| view.release_lost_press(now));
            self.send_browser(sent);
        }
        let over = self.url_bar_live() && self.browser().is_some_and(|view| view.takes_mouse(m.column, m.row));
        if !over {
            if moved && let Some(view) = self.browser_mut() {
                view.clear_hover();
                self.dirty |= view.take_redraw();
            }
            return false;
        }
        let wheel = self.panel.wheel;
        let Some(view) = self.browser_mut() else {
            return false;
        };
        let sent = view.mouse(m, now, wheel);
        self.dirty |= self.browser_mut().is_some_and(BrowserView::take_redraw);
        self.send_browser(sent);
        !moved
    }

    /// Pasted text while the browser column has the focus: to the page, or into the URL line. True when it took the text.
    pub(super) fn browser_paste(&mut self, text: &str, now: Instant) -> bool {
        if !self.browser_takes_keys() {
            return false;
        }
        let sent = self.browser_mut().and_then(|view| view.paste(text, now));
        self.send_browser(sent);
        true
    }

    /// The transcript views: tool output and thinking blocks (each with Pi's status line), and scrolling.
    pub(super) fn view(&mut self, action: Action, now: Instant) {
        match action {
            Action::ToolsExpand => {
                self.toggles.tools_expanded ^= true;
                self.transcript.set_tools_expanded(self.toggles.tools_expanded);
                self.toggle_run_views();
                let state = if self.toggles.tools_expanded {
                    "expanded"
                } else {
                    "collapsed"
                };
                self.widgets.notify(format!("Tool output: {state}"), Level::Info, now);
            }
            Action::ThinkingToggle => {
                self.toggles.show_thinking ^= true;
                self.transcript.set_show_thinking(self.toggles.show_thinking);
                self.toggle_run_views();
                let state = if self.toggles.show_thinking {
                    "visible"
                } else {
                    "hidden"
                };
                self.widgets
                    .notify(format!("Thinking blocks: {state}"), Level::Info, now);
            }
            Action::PageUp => self.shown_transcript_mut().page_up(),
            Action::PageDown => self.shown_transcript_mut().page_down(),
            Action::ScrollLineUp => self.shown_transcript_mut().scroll_by(-1),
            Action::ScrollLineDown => self.shown_transcript_mut().scroll_by(1),
            Action::ScrollEnd => self.shown_transcript_mut().scroll_to_bottom(),
            _ => {}
        }
    }

    /// Ctrl+C: the first press keeps the text and asks for a second; a second within [`QUIT_WINDOW`] quits (see
    /// [`App::quit_request`]). It does
    /// not abort a running agent (Esc does).
    pub(super) fn clear_key(&mut self, now: Instant) -> Option<AppCommand> {
        // The window counts the time the UI was free between the presses: a draw in between (a long transcript after a
        // resize) delays the processing of the second press, not the user's second press.
        let free = |(then, busy_then): (Instant, Duration), busy: Duration| {
            now.duration_since(then).saturating_sub(busy.saturating_sub(busy_then))
        };
        if self
            .last_ctrl_c
            .is_some_and(|since| free(since, self.busy) < QUIT_WINDOW)
        {
            return self.quit_request();
        }
        self.last_ctrl_c = Some((now, self.busy));
        // The prompt frame shows its quit hint for the same window the second press is counted in.
        self.prompt.arm_quit(now);
        // The notice is the fallback when the frame cannot carry the hint (too narrow, or a dialog replaces the editor
        // and its frame); never both.
        if !self.dialogs.is_empty() || self.overlay.is_some() || !crate::prompt_frame::quit_hint_fits(self.frame_width)
        {
            self.widgets.notify("press ctrl+c again to quit", Level::Info, now);
        }
        None
    }

    /// Runs a slash command line for a key (`/model`, `/tree`); a line that is not a command says so.
    pub(super) fn run_command(&mut self, line: &str, now: Instant) -> Option<AppCommand> {
        if let Some(outcome) = commands::dispatch(line, &self.commands) {
            return self.run_outcome(outcome, now);
        }
        self.widgets
            .notify(format!("{line} is not available."), Level::Info, now);
        None
    }

    /// Ctrl+P (`forward`) and Shift+Ctrl+P: the next or previous model of the host's list, switched to as `/model`
    /// switches. Starts from the model in use; without one, from the first (forward) or last (backward).
    pub(super) fn cycle_model(&mut self, forward: bool, now: Instant) -> Option<AppCommand> {
        // Ctrl+P walks the session's SCOPE, not the whole catalogue: `/model` lists everything signed in, while the
        // quick cycle is the shortcut list the operator set.
        let models = if self.commands.cycle_models.is_empty() {
            &self.commands.models
        } else {
            &self.commands.cycle_models
        };
        if models.len() < 2 {
            self.widgets.notify("Only one model available", Level::Info, now);
            return None;
        }
        let n = models.len();
        let current = self
            .commands
            .current_model
            .as_ref()
            .and_then(|c| models.iter().position(|m| m.provider == c.provider && m.id == c.id));
        let next = match current {
            Some(i) if forward => (i + 1) % n,
            Some(i) => (i + n - 1) % n,
            None if forward => 0,
            None => n - 1,
        };
        let model = &models[next];
        Some(AppCommand::SetModel {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
        })
    }
}
