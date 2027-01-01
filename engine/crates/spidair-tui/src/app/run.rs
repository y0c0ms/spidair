//! The UI thread: [`App::run`] starts one OS thread that owns the terminal and the [`App`]. It is not a tokio worker,
//! so a busy agent or provider cannot hold a keystroke or a frame back. The async side only forwards the agent's
//! events and the UI requests into the thread's channel. The thread sleeps in [`inbox`]: on unix in one poll over the
//! terminal input and the channel, elsewhere with a thread that reads the terminal input (parked while an external
//! editor runs).

#[cfg(any(not(unix), test))]
mod burst;
mod inbox;
pub(super) mod trace;

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event};
use crossterm::terminal;
use ratatui::Frame;
use spidair_anim::{FRAME_CAP, FRAME_SLACK};
use spidair_types::{AgentEvent, Message, StopReason};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

use super::opening::{Look, Opening, Stage, animates, new_show};
use super::plan::PlanRequest;
use super::term::Term;
use super::{App, AppCommand, UiRequest};
use crate::boot::player::Surface;
use crate::highlight;
use crate::widgets::Level;
use crate::{clipboard, external_editor};
use inbox::{Inbox, InputGate, Outbox};

/// Everything the UI thread reacts to, from the terminal input or the forwarding tasks.
pub(super) enum Msg {
    Term(Event),
    Agent(AgentEvent),
    Ui(UiRequest),
    /// A plan the agent proposed, waiting for the user's answer (see [`App::attach_plan`]).
    Plan(PlanRequest),
    /// The agent's event channel closed: nothing more comes from it.
    AgentDone,
    /// The UI request channel closed.
    UiDone,
    /// The agent's browser connection has news: the next tick takes it.
    BrowserNews,
    /// Reading the terminal failed (the input thread, where there is one).
    #[cfg(not(unix))]
    Input(io::Error),
}

/// Frame pacing: a keystroke draws at once, everything else at most once per [`FRAME_CAP`] (less the
/// [`FRAME_SLACK`] that timer rounding needs).
#[derive(Default)]
struct Pacer {
    last: Option<Instant>,
}

impl Pacer {
    /// When the next frame may be drawn; `None` when at once.
    fn slot(&self) -> Option<Instant> {
        self.last.map(|t| t + FRAME_CAP.saturating_sub(FRAME_SLACK))
    }

    fn due(&self, now: Instant) -> bool {
        self.slot().is_none_or(|t| t <= now)
    }

    fn drawn(&mut self, now: Instant) {
        self.last = Some(now);
    }
}

/// What the UI thread starts with: the opening that has the terminal, and what the host sent while it loaded.
struct Start {
    opening: Option<Arc<Opening>>,
    sent: Vec<Msg>,
}

/// Forwards the plan requests into the UI thread's channel until the approver is gone or the UI thread is. A plain
/// thread, not a task: the UI thread has no tokio runtime, and `blocking_recv` must not run inside one.
fn forward_plans(mut rx: UnboundedReceiver<PlanRequest>, tx: Outbox) {
    thread::Builder::new()
        .name("spidair-plan".into())
        .spawn(move || {
            while let Some(req) = rx.blocking_recv() {
                if !tx.send(Msg::Plan(req)) {
                    return;
                }
            }
        })
        .ok();
}

/// Keeps the text `/copy` copies: the last assistant message that ended normally or has text, as Pi picks it. An
/// empty text is kept too, so a copy then says there is nothing to copy.
fn track_reply(reply: &mut Option<String>, ev: &AgentEvent) {
    if let AgentEvent::MessageEnd { message } = ev
        && let Message::Assistant(assistant) = message.as_ref()
    {
        let text = assistant.text();
        if assistant.stop_reason == StopReason::Stop || !text.trim().is_empty() {
            *reply = Some(text);
        }
    }
}

/// Keeps the `/copy` reply of the messages a batch carries: a session's history carries the same `message_end` as a
/// run, so the last assistant answer on screen is the one `/copy` copies after a resume too.
fn note_replies(reply: &mut Option<String>, msg: &Msg) {
    let events = match msg {
        // Another conversation is on screen: the answer of the one before is no longer the last.
        Msg::Ui(UiRequest::ReplaceTranscript(events)) => {
            *reply = None;
            events
        }
        Msg::Ui(UiRequest::AppendHistory(events)) => events,
        _ => return,
    };
    for ev in events {
        track_reply(reply, ev);
    }
}

/// Forwards one async channel into the UI thread's channel until it closes, then sends `done`.
fn forward<T: Send + 'static>(mut rx: UnboundedReceiver<T>, tx: Outbox, wrap: fn(T) -> Msg, done: Msg) {
    tokio::spawn(async move {
        while let Some(item) = rx.recv().await {
            if !tx.send(wrap(item)) {
                return;
            }
        }
        tx.send(done);
    });
}

impl App {
    /// Runs the UI on the terminal until the user quits (after sending [`AppCommand::Quit`] on `out`) or terminal
    /// input ends. `events` are the agent's events, `ui` the extensions' requests; either may close without
    /// ending the UI. The terminal is restored on return, on error and on panic.
    ///
    /// The UI runs on its own thread (see the [module docs](self)); this future waits for it. `build` makes the
    /// [`App`] on that thread: an `App` holds extension state that is not `Send`, so it is never moved across.
    ///
    /// # Errors
    /// Terminal setup, input or output failed.
    pub async fn run(
        build: impl FnOnce() -> App + Send + 'static,
        events: UnboundedReceiver<AgentEvent>,
        ui: UnboundedReceiver<UiRequest>,
        out: UnboundedSender<AppCommand>,
    ) -> io::Result<()> {
        Self::run_after(None, build, events, ui, out).await
    }

    /// [`App::run`] for a start whose loading `opening` shows: it plays on until the app is built and has applied what the
    /// host sent so far, and the app's first frame follows it on the same terminal.
    ///
    /// # Errors
    /// Terminal setup, input or output failed.
    pub async fn run_after(
        opening: Option<Arc<Opening>>,
        build: impl FnOnce() -> App + Send + 'static,
        events: UnboundedReceiver<AgentEvent>,
        mut ui: UnboundedReceiver<UiRequest>,
        out: UnboundedSender<AppCommand>,
    ) -> io::Result<()> {
        let (tx, mut inbox) = inbox::channel_pair()?;
        // What the host sent while it loaded (a resumed conversation, the footer) comes before anything else.
        let sent: Vec<Msg> = std::iter::from_fn(|| ui.try_recv().ok()).map(Msg::Ui).collect();
        forward(events, tx.clone(), Msg::Agent, Msg::AgentDone);
        forward(ui, tx.clone(), Msg::Ui, Msg::UiDone);
        // The syntax sets load in parallel with the UI start, not at the first code block on the UI thread. A
        // failed spawn only means that load happens later.
        thread::Builder::new()
            .name("spidair-syntax".into())
            .spawn(highlight::warm)
            .ok();
        let (done_tx, done_rx) = oneshot::channel();
        thread::Builder::new().name("spidair-ui".into()).spawn(move || {
            let mut app = build();
            app.set_wayland_copy();
            let start = Start { opening, sent };
            let ended = app.run_thread(start, &mut inbox, &tx, &out);
            crate::git_child::stop_reads();
            done_tx.send(ended).ok();
        })?;
        done_rx
            .await
            .unwrap_or_else(|_| Err(io::Error::other("the UI thread stopped")))
    }

    /// The UI thread's loop: apply everything that arrived, then draw once; sleep until input, an event or the next
    /// deadline (an animation, an expiry or the next frame slot). A key, paste or resize draws at once.
    fn run_thread(
        &mut self,
        start: Start,
        inbox: &mut Inbox,
        tx: &Outbox,
        out: &UnboundedSender<AppCommand>,
    ) -> io::Result<()> {
        // The last reply `/copy` copies, kept as the agent's events come in.
        let mut reply: Option<String> = None;
        // Set when the user asked for the external editor (see the loop).
        let mut edit = false;
        self.apply_queued(start.sent, out, &mut reply, &mut edit);
        spidair_types::startup_mark("history_shown");
        let (mut term, typed) = self.take_terminal(start.opening, inbox, out, &mut reply, &mut edit)?;
        // What was typed while the app loaded goes to the loop first.
        let mut urgent = false;
        for ev in typed {
            urgent |= self.apply(Msg::Term(ev), out, &mut reply, &mut edit);
        }
        let input = inbox::start_input(tx)?;
        forward_plans(self.attach_plan(), tx.clone());
        let news = tx.clone();
        self.wake_for_browser(Arc::new(move || {
            news.send(Msg::BrowserNews);
        }));
        self.prefill_restart_draft();
        let mut pacer = Pacer::default();
        let mut first_drawn = false;
        if std::mem::take(&mut edit) {
            self.edit_externally(&mut term, &input)?;
            urgent = true;
        }
        loop {
            let now = Instant::now();
            self.tick(now);
            for cmd in self.take_outbox() {
                out.send(cmd).ok();
            }
            // Input that is already waiting is applied before the frame: a burst of resizes or keys costs one draw, at
            // the last size, and a frame never goes out ahead of input the terminal has already delivered (a draw can
            // take seconds on a long transcript, and the input behind it would wait for it).
            for msg in inbox.wait(Some(Duration::ZERO))? {
                urgent |= self.apply(msg, out, &mut reply, &mut edit);
            }
            self.apply_input_pause(&input);
            if std::mem::take(&mut edit) {
                self.edit_externally(&mut term, &input)?;
                urgent = true;
            }
            if self.needs_draw() && (urgent || pacer.due(now)) {
                let started = Instant::now();
                term.draw(self)?;
                let drawn = started.elapsed();
                self.busy += drawn;
                note_first_draw(&mut first_drawn);
                trace::line(|| format!("draw {}us", drawn.as_micros()));
                pacer.drawn(now);
            }
            urgent = false;
            // Measured after the draw: a slow draw must not leave the wait sleeping past its frame slot.
            let (timeout, source) = wait_timeout(self, &pacer, Instant::now());
            // Apply everything that arrived; the next pass draws it all at once. `edit` is set when the user asked for
            // the external editor: the loop runs it, since only the loop owns the terminal.
            let waited = Instant::now();
            let batch = inbox.wait(timeout)?;
            trace::line(|| {
                format!(
                    "wait {}us returned {} messages until {source}",
                    waited.elapsed().as_micros(),
                    batch.len()
                )
            });
            for msg in batch {
                let started = Instant::now();
                let label = trace::enabled().then(|| trace::label(&msg));
                let applied = self.apply(msg, out, &mut reply, &mut edit);
                urgent |= applied;
                let took = started.elapsed().as_micros();
                trace::line(|| format!("apply {} {took}us", label.as_deref().unwrap_or("-")));
            }
            self.apply_input_pause(&input);
            // The engine asked to hand the session over to another build: only this thread owns the terminal, so the
            // restore and the exec happen here, between frames. A hand-over that cannot start returns and the app
            // keeps running with the terminal taken back.
            if self.hand_over(&mut term, &input, inbox, out, &mut reply, &mut edit) {
                return Ok(());
            }
            if self.should_quit() {
                return Ok(());
            }
        }
    }

    /// The terminal, and what was typed so far. The start's opening ends over the app's first screen; without one the boot
    /// animation is played here, when the host and the terminal allow it. Either owns the terminal until the first UI
    /// frame, which the loop then draws on the same buffer.
    fn take_terminal(
        &mut self,
        opening: Option<Arc<Opening>>,
        inbox: &mut Inbox,
        out: &UnboundedSender<AppCommand>,
        reply: &mut Option<String>,
        edit: &mut bool,
    ) -> io::Result<(Term, Vec<Event>)> {
        let stage = if let Some(stage) = opening.and_then(|opening| opening.take()) {
            stage?
        } else {
            let term = Term::enter()?;
            let look = Look {
                theme: self.theme.clone(),
                tier: self.glyph_tier,
            };
            let show = animates(self.boot.unwrap_or(true), self.glyph_tier).then(|| new_show(look));
            Stage {
                term,
                show,
                typed: Vec::new(),
            }
        };
        let Stage { mut term, show, typed } = stage;
        let Some(mut show) = show else {
            return Ok((term, typed));
        };
        // The base is drawn with the state the UI has at that moment: the requests that arrived meanwhile (the agent's
        // answers) are applied first, so the last boot frame is the first UI frame.
        let mut base = |frame: &mut Frame<'_>| {
            self.apply_queued(inbox.queued(), out, reply, edit);
            self.draw(frame);
        };
        let typed = show.end(&mut term, &mut base)?;
        Ok((term, typed))
    }

    /// Applies the pause a restart check asked for (see [`UiRequest::RestartCheck`]) before the next read of the terminal:
    /// the keys typed while the check runs are not read here, so they reach the engine that starts next.
    fn apply_input_pause(&mut self, input: &InputGate) {
        match self.input_pause.take() {
            Some(true) => input.park(),
            Some(false) => input.resume(),
            None => {}
        }
    }

    /// Runs a hand-over the engine asked for between frames: `true` when the terminal and the process went to the new
    /// build. The host has stopped this engine's work before it sends the hand-over (see `restart::hand_over`), so a launch
    /// that fails leaves nothing to go on with: the terminal is taken back (the term does), the error is shown, and the app
    /// quits (its exit prints the session's resume hint); the host is told too, and away's report records the failure.
    ///
    /// The terminal input is parked first: on Windows the new build runs on this console while this process waits for
    /// it, and a reader left running here would take keys from the new build. Parked, nothing reads the console until
    /// the hand-over has failed (then it resumes). The keys the reader took before the park are still queued: they were
    /// typed before the restart, so they are applied to the prompt first, and the draft the new build starts with holds
    /// them.
    #[expect(
        clippy::too_many_arguments,
        reason = "the drain applies the queued keys with the loop's reply and external-editor state, as the loop does"
    )]
    fn hand_over(
        &mut self,
        term: &mut Term,
        input: &InputGate,
        inbox: &mut Inbox,
        out: &UnboundedSender<AppCommand>,
        reply: &mut Option<String>,
        edit: &mut bool,
    ) -> bool {
        let Some(handover) = self.handover.take() else {
            return false;
        };
        input.park();
        // The Jobs tab's shell is a child of this process: it ends before the new build takes the console.
        self.stop_shell();
        // A git that never ends would hold this process, and so the start of the new build.
        crate::git_child::stop_reads();
        self.apply_queued(inbox.queued(), out, reply, edit);
        let handover = self.carry_draft(handover);
        // The draft's file, when it travels in one.
        let draft_file = handover
            .env
            .iter()
            .find(|(name, _)| name == super::restart_draft::RESTART_DRAFT_FILE_ENV)
            .and_then(|(_, file)| file.as_ref())
            .map(std::path::PathBuf::from);
        spidair_types::log_line(&format!(
            "hand-over: console reader parked: no key is read from here on; the draft in the prompt is {} chars with its pastes, carried in {}",
            self.editor.expanded_text().chars().count(),
            if draft_file.is_some() {
                "a file"
            } else {
                "the environment"
            }
        ));
        match term.hand_over(&handover) {
            Ok(()) => true,
            Err(e) => {
                // No build will read the file: it is the only copy of the draft, so it stays, and the error names it.
                let why = match draft_file.filter(|file| file.exists()) {
                    Some(file) => format!("{e} (your draft is kept in {})", file.display()),
                    None => e.to_string(),
                };
                self.widgets.notify(
                    format!("restart failed: {why}; the engine had stopped for the restart, so it ends here"),
                    Level::Error,
                    Instant::now(),
                );
                out.send(AppCommand::RestartFailed(why)).ok();
                self.quit = true;
                false
            }
        }
    }

    /// Handles a command the terminal input produced: the UI's own commands here, the rest to the host.
    fn dispatch(&mut self, cmd: AppCommand, out: &UnboundedSender<AppCommand>, reply: Option<&str>) {
        match cmd {
            AppCommand::Copy => self.copy_reply(reply, Instant::now()),
            // A host that stopped listening does not stop the UI; it still quits on Quit.
            cmd => {
                out.send(cmd).ok();
            }
        }
    }

    /// `/copy`: the last agent reply goes to the clipboard, with a notice of the outcome (Pi's messages).
    fn copy_reply(&mut self, reply: Option<&str>, now: Instant) {
        match reply.filter(|t| !t.trim().is_empty()) {
            None => self.widgets.notify("No agent messages to copy yet.", Level::Error, now),
            Some(text) => match clipboard::copy(text) {
                Ok(()) => self
                    .widgets
                    .notify("Copied last agent message to clipboard", Level::Info, now),
                Err(e) => self.widgets.notify(e.to_string(), Level::Error, now),
            },
        }
    }

    /// Ctrl+G, or the edit pane's `e`: the editor's text (or the pane's file, at its line) goes to the external editor
    /// and what it saves comes back. The terminal input is parked and the terminal handed over for the editor's run; a
    /// failing editor keeps the text and says so. The notices are stamped after the editor returns, so they last their
    /// full time on screen. The terminal is taken back even when the editor failed; only a failure to take it back is an
    /// error.
    fn edit_externally(&mut self, term: &mut Term, input: &InputGate) -> io::Result<()> {
        if let Some((path, line)) = self.edit_handoff.take().or_else(|| self.edit.take_external()) {
            return self.edit_file_externally(term, input, &path, line);
        }
        let choice = external_editor::choose_from_env();
        let text = self.editor.text();
        input.park();
        Term::suspend();
        let edited = external_editor::edit_with(&choice.command, &text);
        let resumed = term.resume();
        input.resume();
        resumed?;
        self.resend_pictures();
        let now = Instant::now();
        if choice.fallback {
            self.widgets.notify(external_editor::FALLBACK_NOTICE, Level::Info, now);
        }
        match edited {
            Ok(Some(saved)) => self.editor.set_text(&saved),
            Ok(None) => {}
            Err(e) => self.widgets.notify(e.to_string(), Level::Error, now),
        }
        Ok(())
    }

    /// The edit pane's `e`: the external editor opens `path` at `line` (1-based) and the pane re-reads the file when it
    /// returns, since the editor, not the pane's buffer, holds the newest text. A launch that failed, or an editor that
    /// exited on an error, re-reads nothing: the file on disk is the one the buffer already has, and reading it would
    /// revert whatever had been typed.
    fn edit_file_externally(&mut self, term: &mut Term, input: &InputGate, path: &Path, line: u32) -> io::Result<()> {
        let choice = external_editor::choose_from_env();
        input.park();
        Term::suspend();
        let edited = external_editor::edit_file_with(&choice.command, path, line);
        let resumed = term.resume();
        input.resume();
        resumed?;
        self.resend_pictures();
        let now = Instant::now();
        if choice.fallback {
            self.widgets.notify(external_editor::FALLBACK_NOTICE, Level::Info, now);
        }
        if editor_ran(&edited) {
            self.edit.reload();
        }
        if let Err(e) = edited {
            self.widgets.notify(e.to_string(), Level::Error, now);
        }
        self.dirty = true;
        Ok(())
    }

    /// Applies messages queued before the first UI frame, in order (the boot draws the base with them applied).
    fn apply_queued(
        &mut self,
        msgs: Vec<Msg>,
        out: &UnboundedSender<AppCommand>,
        reply: &mut Option<String>,
        edit: &mut bool,
    ) {
        for msg in msgs {
            self.apply(msg, out, reply, edit);
        }
    }

    /// Applies one message; true when it is input the user expects to see at once. What the app queued for the host
    /// (see [`App::send_command`]) goes out after it.
    fn apply(
        &mut self,
        msg: Msg,
        out: &UnboundedSender<AppCommand>,
        reply: &mut Option<String>,
        edit: &mut bool,
    ) -> bool {
        let urgent = self.apply_message(msg, out, reply, edit);
        for cmd in self.take_outbox() {
            out.send(cmd).ok();
        }
        urgent
    }

    /// The handling of one message (see [`Self::apply`]).
    fn apply_message(
        &mut self,
        msg: Msg,
        out: &UnboundedSender<AppCommand>,
        reply: &mut Option<String>,
        edit: &mut bool,
    ) -> bool {
        self.sync_selection();
        note_replies(reply, &msg);
        match msg {
            Msg::Term(ev) => {
                let urgent = matches!(ev, Event::Key(_) | Event::Paste(_) | Event::Resize(..));
                match self.handle_terminal(ev, Instant::now()) {
                    Some(AppCommand::ExternalEditor) => *edit = true,
                    Some(cmd) => self.dispatch(cmd, out, reply.as_deref()),
                    None => {}
                }
                urgent
            }
            Msg::Agent(ev) => {
                track_reply(reply, &ev);
                self.handle_agent(&ev, Instant::now());
                false
            }
            Msg::Ui(req) => {
                self.handle_ui(req, Instant::now());
                false
            }
            Msg::Plan(req) => {
                self.handle_plan(req, Instant::now());
                false
            }
            // The browser's news is taken by the tick before the next draw.
            Msg::AgentDone | Msg::UiDone | Msg::BrowserNews => false,
            // `Inbox::wait` returns a read failure as its error; it never reaches here.
            #[cfg(not(unix))]
            Msg::Input(_) => false,
        }
    }
}

/// Ends the start with the first frame: the watchdog stops, and the trace has its last line.
fn note_first_draw(done: &mut bool) {
    if !*done {
        spidair_types::startup_steps::started();
    }
    spidair_types::startup_mark_first("first_draw", done);
}

impl Surface for Term {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn size(&self) -> io::Result<(u16, u16)> {
        terminal::size()
    }

    fn render(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()> {
        self.draw_with(show_cursor, render)
    }

    fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        if event::poll(timeout)? {
            event::read().map(Some)
        } else {
            Ok(None)
        }
    }

    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        super::term::write_escapes(bytes)
    }

    fn cell_px(&self) -> (u16, u16) {
        // TIOCGWINSZ reports the whole window's pixel size; one cell is that over the grid.
        terminal::window_size().map_or((0, 0), |w| {
            let per = |px: u16, cells: u16| px.checked_div(cells).unwrap_or(0);
            (per(w.width, w.columns), per(w.height, w.rows))
        })
    }
}

/// How long the UI thread may sleep at `now`: until the next frame slot, when a frame is wanted, or the next
/// deadline, whichever is first. `None`: no deadline, wait for input. The source names what ends the wait (for the
/// trace): `frame-slot`, a deadline's source (see [`App::next_wake`]) or `input`.
fn wait_timeout(app: &App, pacer: &Pacer, now: Instant) -> (Option<Duration>, &'static str) {
    let slot = app.needs_draw().then(|| pacer.slot()).flatten();
    let (wake, source) = match (slot, app.next_wake(now)) {
        (Some(slot), Some((at, _))) if slot <= at => (Some(slot), "frame-slot"),
        (Some(slot), None) => (Some(slot), "frame-slot"),
        (_, Some((at, source))) => (Some(at), source),
        (None, None) => (None, "input"),
    };
    (wake.map(|t| t.saturating_duration_since(now)), source)
}

/// Whether the edit pane re-reads the file after `$VISUAL`/`$EDITOR` is gone: only when the editor ran. A launch that
/// failed, or an editor that exited on an error, leaves the disk as it was, so a read would revert the buffer.
fn editor_ran(edited: &io::Result<()>) -> bool {
    edited.is_ok()
}

#[cfg(test)]
mod tests {
    /// `/copy` copies the last answer of the conversation on screen, not one of a conversation that was replaced.
    #[test]
    fn a_replaced_conversation_takes_its_copy_reply_with_it() {
        let answer = |text: &str| AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text(text)],
                ..AssistantMessage::default()
            })),
        };
        let mut reply = Some("of the session before".to_owned());
        note_replies(&mut reply, &Msg::Ui(UiRequest::ReplaceTranscript(Vec::new())));
        assert_eq!(reply, None);
        note_replies(
            &mut reply,
            &Msg::Ui(UiRequest::ReplaceTranscript(vec![answer("forked")])),
        );
        assert_eq!(reply.as_deref(), Some("forked"));
        note_replies(&mut reply, &Msg::Ui(UiRequest::AppendHistory(vec![answer("older")])));
        assert_eq!(reply.as_deref(), Some("older"));
    }

    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_types::{AssistantMessage, ContentBlock, Message};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::Theme;

    /// A hand-over that cannot start: the engine had stopped for it, so the app ends and the host is told.
    #[cfg(unix)]
    #[test]
    fn a_restart_that_cannot_start_ends_the_app_and_tells_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut inbox) = inbox::quiet_pair().unwrap();
        let input = inbox::start_input(&tx).unwrap();
        let (out, mut commands) = unbounded_channel();
        let mut app = App::new(Theme::default());
        let mut term = Term::unentered().unwrap();
        let mut hand_over = |app: &mut App| app.hand_over(&mut term, &input, &mut inbox, &out, &mut None, &mut false);
        assert!(!hand_over(&mut app), "there is nothing to hand over to");
        assert!(!app.quit);
        app.handover = Some(crate::app::Handover {
            program: dir.path().join("missing"),
            args: Vec::new(),
            env: Vec::new(),
            launcher_file: None,
        });
        assert!(!hand_over(&mut app));
        assert!(app.quit);
        assert!(matches!(commands.try_recv(), Ok(AppCommand::RestartFailed(_))));
    }

    /// A draft with a paste is in a file by the time the restart fails: the error names it, and it is still there.
    #[cfg(unix)]
    #[test]
    fn a_restart_that_cannot_start_says_where_the_draft_is() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut inbox) = inbox::quiet_pair().unwrap();
        let input = inbox::start_input(&tx).unwrap();
        let (out, mut commands) = unbounded_channel();
        let mut app = App::new(Theme::default()).with_paste_file(
            crate::paste_file::PasteFileConfig::default(),
            Some(dir.path().to_path_buf()),
        );
        app.handle_terminal(Event::Paste("a draft".into()), Instant::now());
        app.handover = Some(crate::app::Handover {
            program: dir.path().join("missing"),
            args: Vec::new(),
            env: Vec::new(),
            launcher_file: None,
        });
        let mut term = Term::unentered().unwrap();
        assert!(!app.hand_over(&mut term, &input, &mut inbox, &out, &mut None, &mut false));
        let Ok(AppCommand::RestartFailed(why)) = commands.try_recv() else {
            panic!("the host is told");
        };
        let file = dir.path().join(format!("restart-draft-{}.json", std::process::id()));
        assert!(
            why.contains(&format!("your draft is kept in {}", file.display())),
            "{why}"
        );
        assert!(file.exists());
    }

    /// Applies `msg` as the UI loop does, with no `/copy` reply yet and no editor request.
    fn apply(app: &mut App, msg: Msg, out: &UnboundedSender<AppCommand>) -> bool {
        app.apply(msg, out, &mut None, &mut false)
    }

    /// A failed launch (`EDITOR=/nonexistent`) or an editor that exited on an error leaves the file on disk as it was,
    /// so the pane must not read it back over the buffer; a run that ended well re-reads what the editor wrote.
    #[test]
    fn the_pane_reads_the_file_back_only_when_the_external_editor_ran() {
        assert!(editor_ran(&Ok(())), "the editor wrote, so the newest text is on disk");
        assert!(
            !editor_ran(&Err(io::Error::other(
                "failed to launch the external editor /nonexistent: No such file or directory"
            ))),
            "a launch that failed keeps the buffer"
        );
        assert!(
            !editor_ran(&Err(io::Error::other("external editor false exited with code 1"))),
            "an editor that failed keeps it too"
        );
    }

    /// Keys, paste and resize ask for a draw at once; agent, request and close messages wait for the next frame.
    #[test]
    fn only_input_is_urgent() {
        let mut app = App::new(Theme::default());
        let (out, _rx) = unbounded_channel();
        assert!(apply(
            &mut app,
            Msg::Term(Event::Key(KeyEvent::from(KeyCode::Char('a')))),
            &out
        ));
        assert!(apply(&mut app, Msg::Term(Event::Paste("x".into())), &out));
        assert!(apply(&mut app, Msg::Term(Event::Resize(80, 24)), &out));
        assert!(!apply(&mut app, Msg::Term(Event::FocusGained), &out));
        assert!(!apply(&mut app, Msg::AgentDone, &out));
        assert!(!apply(&mut app, Msg::UiDone, &out));
    }

    /// The wait ends at the frame slot, counted from the time it starts. A draw that ran past the slot leaves no
    /// sleep at all; the loop used to count from before the draw and slept the draw's length too long.
    #[test]
    fn wait_ends_at_the_frame_slot_from_the_time_it_starts() {
        let mut app = App::new(Theme::default());
        let (out, _rx) = unbounded_channel();
        let t0 = Instant::now();
        assert!(apply(
            &mut app,
            Msg::Term(Event::Key(KeyEvent::from(KeyCode::Char('a')))),
            &out
        ));
        let mut pacer = Pacer::default();
        pacer.drawn(t0);
        let slot = t0 + FRAME_CAP.saturating_sub(FRAME_SLACK);

        let early = t0 + Duration::from_millis(1);
        assert_eq!(wait_timeout(&app, &pacer, early).0, Some(slot - early));

        let overrun = slot + Duration::from_millis(5);
        assert_eq!(wait_timeout(&app, &pacer, overrun).0, Some(Duration::ZERO));
    }

    fn finished(text: &str, stop_reason: StopReason) -> AgentEvent {
        let message = AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason,
            ..AssistantMessage::default()
        };
        AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message)),
        }
    }

    #[test]
    fn the_reply_is_the_last_assistant_message_that_ended_or_has_text() {
        let mut reply = None;
        track_reply(&mut reply, &finished("first", StopReason::Stop));
        assert_eq!(reply.as_deref(), Some("first"));
        // An aborted turn without text does not replace the reply (Pi skips it).
        track_reply(&mut reply, &finished("  ", StopReason::Aborted));
        assert_eq!(reply.as_deref(), Some("first"));
        // A turn with text counts even when it did not end normally.
        track_reply(&mut reply, &finished("partial", StopReason::Length));
        assert_eq!(reply.as_deref(), Some("partial"));
        // Other events do not change it.
        track_reply(&mut reply, &AgentEvent::AgentStart);
        assert_eq!(reply.as_deref(), Some("partial"));
    }

    #[test]
    fn copy_without_a_reply_says_so() {
        // An app for each input: notices stack, so one app would still show the notice of the input before.
        for reply in [None, Some("  ")] {
            let mut app = App::new(Theme::default());
            app.copy_reply(reply, Instant::now());
            let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let buf = term.backend().buffer();
            let screen: String = (0..12)
                .flat_map(|y| (0..80).map(move |x| (x, y)))
                .map(|(x, y)| buf[(x, y)].symbol().to_owned())
                .collect();
            assert!(screen.contains("No agent messages to copy yet."), "{reply:?}: {screen}");
        }
    }
}
