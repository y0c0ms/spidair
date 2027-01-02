//! Terminal app shell: the event loop over terminal input, agent events, UI requests and animation deadlines, and
//! the screen layout.
//!
//! [`App`] is plain state: [`App::handle_terminal`], [`App::handle_agent`] and [`App::handle_ui`] change it,
//! [`App::draw`] paints it into any ratatui `Frame` (a `TestBackend` in tests), [`App::needs_draw`] says whether
//! anything changed since the last draw and [`App::next_deadline`] when an animation wants the next tick. [`App::run`]
//! owns the real terminal and loops over those on its own thread: input is read on a thread of its own, and the
//! agent's events arrive over a channel, so the UI never waits on the agent's tasks.

mod answer_guard;
#[cfg(test)]
mod answer_guard_tests;
mod approval;
mod bar;
#[cfg(test)]
mod browser_tab_tests;
mod comment_quote;
mod dialogs;
#[cfg(test)]
mod draft_tests;
mod draw;
mod edit;
#[cfg(test)]
mod files_search_tests;
mod find;
mod focus;
#[cfg(test)]
mod git_tab_tests;
#[cfg(test)]
mod glyph_tier_tests;
mod hold;
mod inbox;
mod input;
mod jobs;
#[cfg(test)]
mod jobs_detail_tests;
#[cfg(test)]
mod jobs_shell_tests;
#[cfg(test)]
mod keyboard_tests;
mod live_browser;
mod main_views;
#[cfg(test)]
mod mcp_tests;
mod messages;
#[cfg(test)]
mod narrow_open_tests;
mod opening;
mod overlay;
mod paste;
mod plan;
mod plan_tab;
mod presence;
#[cfg(test)]
mod presence_tests;
mod prompt;
mod queue;
#[cfg(test)]
mod refused_prompt_tests;
mod reminders;
mod resize;
mod restart_draft;
mod run;
#[cfg(test)]
mod run_line_tests;
mod run_tab;
mod selection;
#[cfg(test)]
mod settings_tests;
mod side;
mod slash;
mod term;
mod unsaved;
#[cfg(test)]
mod unsaved_tests;
#[cfg(test)]
mod usage_popup_tests;
mod user_shell;
#[cfg(test)]
mod user_shell_tests;
#[cfg(test)]
mod view_keys_tests;
pub mod view_names;
#[cfg(test)]
mod view_names_tests;
mod voice;
#[cfg(test)]
mod welcome_tests;
#[cfg(test)]
mod wiring_tests;

use run::trace;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use serde_json::Value;
use spidair_plan::PlanMode;
use spidair_todo::{TOOL_NAME, TodoState};
use spidair_types::{AgentEvent, Message, REFUSED_PROMPT_KEY};
use tokio::sync::mpsc::UnboundedReceiver;

pub use self::approval::{ApprovalId, approval_bridge};
use self::dialogs::Reply;
pub use self::messages::{
    AppCommand, HANDOVER_EXIT_CODE, Handover, LAUNCHER_HANDOVER_ENV, RESTART_DRAFT_ENV, UiRequest, ready_marker,
};
pub use self::opening::{LoadStep, Look, Opening, StepTimes, animates, follow_marks};
use self::plan::PlanRequest;
pub use self::plan::{PlanLink, plan_link};
use self::plan_tab::PlanView;
pub use self::presence::{Presence, is_program_notice};
use self::prompt::Stats;
pub use self::restart_draft::RESTART_DRAFT_FILE_ENV;
use self::restart_draft::RestartDraft;
use self::side::SideMouse;
pub use self::term::{GiveBackOnPanic, set_panic_log, terminal_taken};
pub use self::user_shell::{SHELL_BUSY, ShellUpdate};
use crate::boot::first_frame::FirstFrame;
use crate::boot::glyph::GlyphTier;
use crate::boot::welcome_data::{self, WelcomeInfo};
use crate::clipboard_paste::{ClipboardReader, SystemClipboardReader};
use crate::commands::CommandData;
use crate::commands::complete::Completion;
use crate::dialog::Dialog;
use crate::editor::{Editor, EditorDraft};
use crate::footer::{Footer, FooterData};
use crate::keyboard::Keyboard;
use crate::keys::Keymap;
use crate::mention::Mentions;
use crate::panel::browser_feed::{BrowserFeed, Wake};
use crate::panel::cell;
use crate::panel::changes_local;
use crate::panel::edit::EditViews;
use crate::panel::image::{Caps, ImageMode, detect};
use crate::panel::settings::PanelSettings;
use crate::panel::side::SidePanel;
use crate::panel::side::agents::AgentsView;
use crate::panel::side::diagrams::DiagramsView;
use crate::panel::side::files::FilesView;
use crate::panel::side::jobs::JobsView;
use crate::panel::side::live_browser::LiveBrowser;
use crate::panel::tabs;
use crate::panel::viewer::ViewerConfig;
use crate::paste_file::PasteFileConfig;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};
use crate::transcript::Transcript;
use crate::widgets::{Level, Widgets};
use run_tab::RunTranscript;

/// Working message shown while the agent runs, unless an extension set another.
/// Ctrl+C twice within this on an empty editor quits; the prompt frame shows its hint for as long.
const QUIT_WINDOW: Duration = Duration::from_secs(2);
/// Esc twice within this on an idle app with an empty editor opens `/tree` (Pi's double-escape window).
const DOUBLE_ESCAPE: Duration = Duration::from_millis(500);
/// Esc twice within this at the prompt, empty, while a run goes on, stops the run; the frame shows the hint after the first.
const STOP_WINDOW: Duration = Duration::from_secs(1);

/// The interactive UI: transcript, editor, dialogs, widgets and footer. See the [module docs](self).
pub struct App {
    /// Who has the keys: the prompt, the file on show or the side column, which hold the same value (see [`Keyboard`]).
    keyboard: Keyboard,
    theme: Theme,
    /// The folder of the user's themes (`*.json`), which the Settings tab's Theme row chooses from. `None`: the built-in
    /// themes only.
    themes_dir: Option<PathBuf>,
    transcript: Transcript,
    /// The transcripts of the run tabs, by run id (see the `run_tab` module).
    run_transcripts: HashMap<String, RunTranscript>,
    /// The plan tab's content, while the tab is open (see the `plan_tab` module).
    plan_view: Option<PlanView>,
    /// The prompt's text kept aside while a plan's feedback box is typed into (see [`App::begin_feedback`]).
    plan_draft: EditorDraft,
    first_frame: FirstFrame,
    /// The host's decision on the boot animation (see [`App::with_boot_animation`]); `None` leaves it to the terminal.
    boot: Option<bool>,
    /// The glyph tier the welcome and the boot animation draw with: the icon mode's (see [`App::set_icon_mode`]).
    glyph_tier: GlyphTier,
    editor: Editor,
    /// The text of the last prompt the run took: a refused prompt goes back to the editor (see `App::handle_agent`).
    submitted_prompt: Option<String>,
    /// The user's own command (`!command`) that runs now, by its [`ShellUpdate`] id.
    user_shell: Option<u64>,
    widgets: Widgets,
    footer: Footer,
    /// The prompt frame's values: run timer, tokens, timing, git status (see [`prompt`]).
    prompt: Stats,
    /// The instant frames are painted at when a test fixes it; `None` is the wall clock.
    draw_clock: Option<Instant>,
    dialogs: VecDeque<(Dialog, Reply)>,
    /// The approval whose dialog went because its call stopped waiting (see [`App::drop_abandoned`]).
    gone_approval: Option<(ApprovalId, bool)>,
    /// The approval whose dialog is in front on screen, and since when it was drawn there (see [`App::sync_front`]).
    front_approval: Option<(ApprovalId, Instant)>,
    /// Commands the app itself raised outside a key press: the run loop sends them.
    outbox: Vec<AppCommand>,
    /// The overlay panel over the chat, while one is open (see [`crate::overlay`]).
    overlay: Option<crate::overlay::Overlay>,
    /// The `/usage` popup while a question or another panel is in front of it (see [`App::place_usage`]).
    usage_waiting: Option<crate::overlay::UsagePanel>,
    /// The voice panel above the prompt: its strip, controls and focus (see [`voice`]).
    voice: voice::VoiceUi,
    comment_quote: comment_quote::CommentQuote,
    /// The open fade of the overlay, and low motion (see [`overlay::OverlayFade`]).
    overlay_fade: overlay::OverlayFade,
    ctrl_wheel: crate::panel::zoom::CtrlWheelNotch,
    running: bool,
    working: Option<String>,
    toggles: Toggles,
    keymap: Keymap,
    /// When the last Ctrl+C was pressed, and the time the UI had spent drawing by then (see `clear_key`).
    last_ctrl_c: Option<(Instant, Duration)>,
    /// The time the UI thread has spent drawing: a quit window does not run while the screen is being drawn.
    busy: Duration,
    /// The last Esc the prompt got, and whether a run went on then: an Esc counts toward a stop only after one of the same
    /// kind.
    last_escape: Option<(Instant, bool)>,
    /// When the last key went into the prompt's text; `None` once it was sent (see [`App::typed_ahead`]).
    last_typed: Option<Instant>,
    /// The key that answered the last dialog and when (`None` for the key: an approval expired), see [`answer_guard`].
    last_answer: Option<(Option<KeyCode>, Instant)>,
    /// When the operator was last seen at this terminal, shared with the host (see [`App::with_presence`]).
    presence: Presence,
    /// A `/` the side column holds while the word after it decides between its filter and the prompt (see [`slash`]).
    slash: Option<slash::SlashWord>,
    /// Width of the last drawn prompt frame (0 before the first draw): decides where the quit hint goes.
    frame_width: u16,
    /// The queued messages the agent reported, laid out for the transcript's column (see [`queue`]).
    queue: queue::QueueView,
    quit: bool,
    dirty: bool,
    /// A resize event came since the last frame (see [`App::take_resized`]).
    resized_to: Option<(u16, u16)>,
    commands: CommandData,
    /// The generation of the model list `commands` and an open `/model` panel hold: an answer from an older refresh
    /// read is dropped, since two of them may land in either order.
    models_generation: u64,
    completion: Completion,
    /// The `@` list above the editor.
    mentions: Mentions,
    /// The side panel: the Agents, Diagrams, Files, Git and Todo views, one shown at a time (see
    /// [`side`]).
    side: SidePanel,
    /// The edit pane: a changed file's diff or a file's own contents in the main area, edited in place (see
    /// [`panel::edit`](crate::panel::edit)). One pane per open file tab, the one on show current; the transcript keeps its scroll under it.
    edit: EditViews,
    /// The agent's open proposals as the side views were last told.
    proposed: Vec<(PathBuf, String)>,
    /// The main area's views and the tab strip above them: the Agent, the edit pane's files and a run's transcript (see
    /// [`panel::tabs`](crate::panel::tabs)). The transcript is the Agent's tab and the default.
    tabs: tabs::Tabs,
    /// Where the tab strip was drawn last (empty while it is hidden or the screen has no room): its clicks.
    tabs_area: Rect,
    /// The edit pane's `e`: the file and the 1-based line `$VISUAL`/`$EDITOR` must open. Only the UI loop owns the
    /// terminal, so it runs the editor (see [`App::edit_externally`]) once the key that left this here is handled.
    edit_handoff: Option<(PathBuf, u32)>,
    /// Where the side column was drawn last (empty while it is not drawn): its divider column, header row and body.
    side_area: Rect,
    /// The side panel's divider drag (its release sends [`AppCommand::SetPanelWidth`]).
    side_drag: side::DividerDrag,
    /// The things said about the column at most once a session (the rail's reason, the tab order).
    notices: side::SideNotices,
    /// The scrollbar's thumb is held: the cells between its top and the pointer (see `app/bar.rs`).
    bar_grab: Option<u16>,
    /// The hook that keeps the side panel's collapsed state and tab (see [`App::with_side_layout`]).
    layout_save: side::LayoutSave,
    /// The session's folder, once [`App::with_session_cwd`] set it (the Files tab reads it).
    session_cwd: Option<PathBuf>,
    /// The content before each edit, for the Files tab outside a git repository (see [`App::with_edit_baselines`]).
    edit_baselines: changes_local::EditBaselines,
    /// Where the transcript was drawn last (clicks on diagram placeholders).
    transcript_area: Rect,
    /// Where the editor (or the dialog in front) was last drawn: a click on the frame's hint jumps to the end.
    input_area: Rect,
    panel: PanelSettings,
    browser_feed: Option<BrowserFeed>,
    /// How a feed wakes the UI thread; `None` until that thread runs (see [`App::wake_for_browser`]).
    browser_wake: Option<Wake>,
    /// The terminal capabilities the host sets with [`App::with_browser_caps`]; `None` probes the terminal instead.
    browser_caps: Option<Caps>,
    /// Plan mode shared with the agent's gate and `propose_plan`; `None` when the app has no plan mode.
    plan: Option<PlanMode>,
    /// Plans from the agent's approver, taken by [`App::run`].
    plan_requests: Option<UnboundedReceiver<PlanRequest>>,
    /// The `paste-file` settings: big pastes in a prompt are offered as files (see [`App::with_paste_file`]).
    paste_file: PasteFileConfig,
    /// The session's attachments folder the pastes are saved to; `None` when the session has no folder.
    attachments: Option<PathBuf>,
    /// Set by [`App::run`]: the approver asks only while the UI loop runs.
    plan_live: Arc<AtomicBool>,
    /// The mouse selection in progress or shown (see [`selection`]).
    selection: Option<selection::Selection>,
    /// The side panel as it was drawn last: the text a selection in it copies.
    panel_text: selection::PanelText,
    /// The clipboard of the selection's copies (see [`selection::Clipboard`]).
    clipboard: selection::Clipboard,
    /// Reads what Ctrl+V pastes from the clipboard: files, an image or text (see [`ClipboardReader`]).
    clipboard_reader: Box<dyn ClipboardReader>,
    /// The run panel's width and the drag in progress (see [`resize`]).
    rail: resize::RailWidth,
    /// The find bar, while one is open (see [`find`]), and where it was drawn last (its buttons' clicks).
    find: Option<find::Find>,
    find_area: Rect,
    /// The engine's request to hand over to another build (see [`Handover`]): the UI loop restores the terminal and
    /// starts it before the next frame.
    handover: Option<Handover>,
    /// Set by a restart check (see [`UiRequest::RestartCheck`]) and taken by the UI loop: `true` stops reading the
    /// terminal keys, `false` reads them again.
    input_pause: Option<bool>,
    /// The prompt's draft the restart that started this build carried (see [`RESTART_DRAFT_ENV`]), shown once at the start.
    restart_draft: Option<RestartDraft>,
}

impl App {
    /// An empty, idle app drawn with `theme`.
    #[expect(clippy::too_many_lines, reason = "one line for each field of the app")]
    pub fn new(theme: Theme) -> Self {
        let keyboard = Keyboard::default();
        let first_frame = FirstFrame::new(welcome_data::placeholder()).with_light(theme.light);
        Self {
            keyboard: keyboard.clone(),
            widgets: Widgets::new(&theme),
            theme,
            themes_dir: None,
            transcript: Transcript::new(),
            run_transcripts: HashMap::new(),
            plan_view: None,
            plan_draft: EditorDraft::default(),
            first_frame,
            boot: None,
            glyph_tier: GlyphTier::Nerd,
            editor: Editor::new(),
            submitted_prompt: None,
            user_shell: None,
            footer: Footer::new(FooterData::default()),
            prompt: Stats::new(Instant::now()),
            draw_clock: None,
            dialogs: VecDeque::new(),
            gone_approval: None,
            front_approval: None,
            outbox: Vec::new(),
            overlay: None,
            usage_waiting: None,
            voice: voice::VoiceUi::default(),
            comment_quote: comment_quote::CommentQuote::default(),
            overlay_fade: overlay::OverlayFade::default(),
            ctrl_wheel: crate::panel::zoom::CtrlWheelNotch::default(),
            running: false,
            working: None,
            toggles: Toggles {
                show_thinking: false,
                tools_expanded: false,
            },
            keymap: Keymap::defaults(),
            last_ctrl_c: None,
            busy: Duration::ZERO,
            last_escape: None,
            last_typed: None,
            last_answer: None,
            presence: Presence::default(),
            slash: None,
            frame_width: 0,
            queue: queue::QueueView::default(),
            quit: false,
            dirty: true,
            resized_to: None,
            commands: CommandData::default(),
            models_generation: 0,
            completion: Completion::default(),
            mentions: Mentions::default(),
            side: side::side_panel(keyboard.clone()),
            edit: EditViews::sharing(keyboard),
            proposed: Vec::new(),
            tabs: tabs::Tabs::new(),
            tabs_area: Rect::default(),
            edit_handoff: None,
            side_area: Rect::default(),
            side_drag: side::DividerDrag::Idle,
            notices: side::SideNotices::default(),
            bar_grab: None,
            layout_save: side::LayoutSave::default(),
            session_cwd: None,
            edit_baselines: changes_local::EditBaselines::default(),
            transcript_area: Rect::default(),
            input_area: Rect::default(),
            panel: PanelSettings::default(),
            browser_feed: None,
            browser_wake: None,
            browser_caps: None,
            plan: None,
            plan_requests: None,
            plan_live: Arc::new(AtomicBool::new(false)),
            selection: None,
            panel_text: selection::PanelText::default(),
            clipboard: selection::Clipboard::default(),
            clipboard_reader: Box::new(SystemClipboardReader),
            paste_file: PasteFileConfig::default(),
            attachments: None,
            rail: resize::RailWidth::default(),
            find: None,
            find_area: Rect::default(),
            handover: None,
            input_pause: None,
            restart_draft: None,
        }
    }

    /// Keeps the time of the operator's last input in `presence`, which the host reads.
    #[must_use]
    pub fn with_presence(mut self, presence: Presence) -> Self {
        self.presence = presence;
        self
    }

    /// Mounts the browser view feed: a stream's `hello` opens the Browser tab in the side panel (see [`BrowserFeed::connect`]).
    #[must_use]
    pub fn with_browser_feed(mut self, feed: BrowserFeed) -> Self {
        self.browser_feed = Some(feed);
        self
    }

    /// Reads the clipboard with `reader` instead of the system's (Ctrl+V and an empty paste use it).
    #[must_use]
    pub fn with_clipboard_reader(mut self, reader: Box<dyn ClipboardReader>) -> Self {
        self.clipboard_reader = reader;
        self
    }

    /// Sets the browser column's terminal capabilities to `caps` instead of probing the terminal for them. The image
    /// mode of the `panel` settings still applies on top (`images: off` draws text, `on` and `auto` draw what `caps`
    /// has).
    #[must_use]
    pub fn with_browser_caps(mut self, caps: Caps) -> Self {
        self.browser_caps = Some(caps);
        self.set_image_caps(caps);
        self
    }

    /// Applies the `panel` settings: the diagram cap, the side panel's width and motion, the browser's image mode and
    /// its auto-open.
    #[must_use]
    pub fn with_panel_settings(mut self, settings: PanelSettings) -> Self {
        if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            let (_, caps) = diagrams.images();
            *diagrams = DiagramsView::with_config(ViewerConfig::from(&settings));
            diagrams.set_images(settings.images, caps);
        }
        // The Browser tab is an opt-in side view: it is registered (after the built-in tabs) only when its setting is on.
        if settings.browser_tab && self.side.view::<LiveBrowser>().is_none() {
            self.side.register(Box::new(LiveBrowser::default()));
        }
        self.side.set_width_pct(settings.width_pct);
        self.side.set_low_motion(settings.low_motion);
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.set_low_motion(settings.low_motion);
        }
        self.transcript.set_low_motion(settings.low_motion);
        self.side.set_wheel(settings.wheel);
        self.panel = settings;
        self
    }

    /// Gives the app plan mode `mode`: the `/plan` command toggles it, the footer shows `PLAN` while it is on, and a plan
    /// proposed by the agent is shown in a Confirm dialog. `link` is the UI end of [`plan_link`], whose approver is
    /// the one `spidair_plan::ProposePlan` was built with.
    #[must_use]
    pub fn with_plan_mode(mut self, mode: PlanMode, link: PlanLink) -> Self {
        self.footer.set_plan(mode.enabled());
        self.plan = Some(mode);
        self.plan_requests = Some(link.requests);
        self.plan_live = link.live;
        self
    }

    /// Gives the app the `paste-file` settings `cfg` and the session's attachments folder `attachments` (`None`: a save
    /// fails and the prompt is sent inline).
    #[must_use]
    pub fn with_paste_file(mut self, cfg: PasteFileConfig, attachments: Option<PathBuf>) -> Self {
        self.editor.set_collapse_lines(cfg.min_lines);
        self.paste_file = cfg;
        self.attachments = attachments;
        self
    }

    /// Fixes the instant frames are painted at, or returns them to the wall clock (`None`). The streamed-frame tests
    /// draw one state twice and compare: both draws must see the same time, or a label of the side panel that shows the
    /// age of something changes between them. Hidden: the integration tests (a separate crate) fix the clock too.
    #[doc(hidden)]
    pub fn fix_draw_clock(&mut self, at: Option<Instant>) {
        self.draw_clock = at;
    }

    /// Whether the boot animation runs: the host's decision (its setting and `SPIDAIR_BOOT`), on top of the terminal's
    /// own checks. Without this call the animation is left to the terminal checks.
    #[must_use]
    pub fn with_boot_animation(mut self, on: bool) -> Self {
        self.boot = Some(on);
        self
    }

    /// The welcome's startup facts (version, model): the caller knows them, the placeholder does not.
    #[must_use]
    pub fn with_welcome_info(mut self, info: WelcomeInfo) -> Self {
        self.first_frame.set_info(info);
        self
    }

    /// The terminal environment the welcome's spider picks its glyph set and colour depth from (a test pins the
    /// terminal it draws for, so its snapshot is the same on every OS). Without this call the process's own
    /// environment is read.
    #[must_use]
    pub fn with_welcome_env(mut self, env: fn(&str) -> Option<String>) -> Self {
        self.first_frame.set_env(env);
        self
    }

    /// The prompt editor (to load or save its history).
    pub fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    /// The folder the user's themes are in: the Settings tab's Theme row lists and previews them from there.
    #[must_use]
    pub fn with_themes_dir(mut self, dir: PathBuf) -> Self {
        self.themes_dir = Some(dir);
        self
    }

    /// Whether the voice endpoints are set. With them, the mic shows on a prompt line of at least
    /// `OFF_BUTTON_MIN_WIDTH` columns while voice is off; without them, nothing of voice shows with voice off.
    #[must_use]
    pub fn with_voice_configured(mut self, configured: bool) -> Self {
        self.voice.configured = configured;
        self
    }

    /// Draws the whole screen with `theme` from now on; the widgets that keep colours of their own take it too.
    pub fn set_theme(&mut self, theme: Theme) {
        self.widgets.set_theme(&theme);
        self.first_frame.set_light(theme.light);
        self.theme = theme;
        self.dirty = true;
    }

    /// The glyph set of the prompt frame: [`IconMode::Ascii`] draws the frame with plain ASCII. The welcome's marks follow
    /// the same mode. The welcome's spider and the boot animation are nerd only: unicode and ascii show no mascot.
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.glyph_tier = match mode {
            IconMode::Nerd => GlyphTier::Nerd,
            IconMode::Unicode => GlyphTier::Unicode,
            IconMode::Ascii => GlyphTier::Ascii,
        };
        self.first_frame.set_glyphs(self.glyph_tier);
        self.prompt.set_icons(mode);
        self.footer.set_icon_mode(mode);
        self.transcript.set_icon_mode(mode);
        self.set_run_icon_mode(mode);
        if let Some(plan) = self.plan_view.as_mut() {
            plan.transcript.set_icon_mode(mode);
        }
        self.side.set_icon_mode(mode);
        if let Some(agents) = self.side.view_mut::<AgentsView>() {
            agents.set_icon_mode(mode);
        }
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.set_icon_mode(mode);
        }
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.set_icon_mode(mode);
        }
        self.dirty = true;
    }

    /// True between `agent_start` and `agent_end`.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// True once the user asked to quit.
    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// True when something changed since the last [`draw`](Self::draw).
    pub fn needs_draw(&self) -> bool {
        self.dirty
    }

    /// Whether a resize came since the last frame: the terminal may have cut its picture even when the size is the last
    /// frame's again (a shrink and a grow that arrive together), so nothing on it can be taken as still there.
    pub(crate) fn take_resized(&mut self) -> bool {
        self.resized_to.take().is_some()
    }

    /// Dialogs waiting, the shown one included.
    pub fn dialogs(&self) -> usize {
        self.dialogs.len()
    }

    /// Replaces the key bindings (Pi's defaults with the user's `keybindings.json`). The file's notices show at `now`.
    pub fn set_keybindings(&mut self, keymap: Keymap, now: Instant) {
        for notice in keymap.notices() {
            self.widgets.notify(notice.clone(), Level::Warning, now);
        }
        self.keymap = keymap;
        self.dirty = true;
    }

    /// Applies an agent event that arrived at `now`.
    pub fn handle_agent(&mut self, ev: &AgentEvent, now: Instant) {
        self.prompt.on_agent(ev, now);
        self.track_jobs(ev, now);
        match ev {
            AgentEvent::QueueUpdate { steering, follow_up } => self.show_queue(steering, follow_up),
            AgentEvent::AgentStart => {
                self.running = true;
                // The prompt frame's bottom row already shows the spinner and the time (Node's status-line hides
                // Pi's "Working..." row for that reason): only an extension's own message gets the row.
                self.widgets.set_working(self.working.clone(), now);
            }
            AgentEvent::AgentEnd { .. } => {
                self.running = false;
                self.widgets.set_working(None, now);
                // A run may have changed files: the Files view re-reads them (see `App::refresh_files`).
                self.refresh_files();
            }
            AgentEvent::JobStarted { .. } => self.footer.data.jobs += 1,
            AgentEvent::JobFinished { .. } => self.footer.data.jobs = self.footer.data.jobs.saturating_sub(1),
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => self.tool_started(tool_call_id, tool_name, args),
            AgentEvent::ToolExecutionEnd { tool_name, result, .. } if tool_name == TOOL_NAME => {
                self.todo_widget(result.details.as_ref());
            }
            // A bash call that ended: any file may have changed (see `App::bash_ended`).
            AgentEvent::ToolExecutionEnd { tool_name, .. } if tool_name == "bash" => self.bash_ended(),
            // An edit or write that ended: the Files view re-reads the file (see `App::tool_ended`).
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => self.tool_ended(tool_call_id),
            _ => {}
        }
        if let AgentEvent::MessageEnd { message } = ev {
            match message.as_ref() {
                Message::Assistant(msg) => {
                    self.open_newest_diagram(&msg.text());
                    self.show_images(&msg.content);
                }
                Message::ToolResult(result) => self.show_images(&result.content),
                _ => {}
            }
        }
        match ev {
            AgentEvent::MessageEnd { message } => {
                if let Message::User(user) = message.as_ref() {
                    self.submitted_prompt = Some(spidair_types::without_voice_note(&user.content.text()).to_owned());
                }
            }
            // A refused new prompt ends its turn with the refusal (its response was streamed with the provider's message).
            AgentEvent::TurnEnd { message, .. } => {
                if let Message::Assistant(msg) = message.as_ref()
                    && msg.extra.contains_key(REFUSED_PROMPT_KEY)
                {
                    self.restore_refused_prompt(msg.error_message.as_deref().unwrap_or_default(), now);
                }
            }
            _ => {}
        }
        self.transcript.push(ev, now);
        self.show_drawing();
        self.dirty = true;
    }

    /// The provider refused the new prompt and nothing was changed: the refusal is shown, and the prompt goes back to the
    /// editor as a draft, before any text the user has typed since, so no text is lost.
    fn restore_refused_prompt(&mut self, refusal: &str, now: Instant) {
        self.transcript.push_note(refusal, Token::Muted, now);
        let Some(prompt) = self.submitted_prompt.take() else {
            return;
        };
        let typed = self.editor.text();
        let draft = if typed.is_empty() {
            prompt
        } else {
            format!("{prompt}\n\n{typed}")
        };
        self.editor.set_text(&draft);
    }

    /// Applies the events of a session's history that the host read from its file (a resume, an opened session).
    ///
    /// The conversation is shown as it was; nothing that a live run does around a call happens for it. Those are the
    /// expensive parts of history: every replayed `bash` call re-read the working directory for the Files tab and ran
    /// `git status` for the Git tab, every assistant message rendered its newest diagram and decoded its images for the
    /// side panel, so opening the operator's session spent 53 s and 1.2 GB before the first frame on tab refreshes of
    /// a run that ended months ago. The one thing history still needs is the todo list: it is read from the last `todo`
    /// result, as in a live run.
    pub fn load_history(&mut self, events: Vec<AgentEvent>, now: Instant) {
        for ev in &events {
            // The prompt frame's token counters follow the conversation as a live run's do (its `message_end`
            // carries the usage); nothing else of a live run is history's business.
            self.prompt.on_agent(ev, now);
            if let AgentEvent::ToolExecutionEnd { tool_name, result, .. } = ev
                && tool_name == TOOL_NAME
            {
                self.todo_widget(result.details.as_ref());
            }
        }
        self.transcript.load_history(events, now);
        self.dirty = true;
    }

    /// Hands the list in a todo result's `details` to the side panel's Todo tab, the one place it is shown (a copy
    /// above the editor repeated it and took prompt rows). A result without a list leaves the tab as it was.
    fn todo_widget(&mut self, details: Option<&Value>) {
        let Some(state) = details.and_then(TodoState::from_details) else {
            return;
        };
        self.show_todo(state);
    }

    /// The host's footer data; the jobs, statuses, plan badge and git branch the app keeps itself stay.
    fn set_footer_data(&mut self, data: FooterData, now: Instant) {
        let old = std::mem::replace(&mut self.footer.data, data);
        self.footer.data.jobs = old.jobs;
        self.footer.data.statuses = old.statuses;
        self.footer.data.plan = old.plan;
        // The branch is read by the prompt frame's git watch, not sent by the host.
        self.footer.data.git_branch = old.git_branch;
        self.prompt.on_footer(&self.footer.data, now);
    }

    /// The `/resume` panel learns what its delete did (nothing when another panel is open).
    fn resume_deleted(&mut self, path: &std::path::Path, result: Result<(), String>) {
        if let Some(crate::overlay::Overlay::Resume(panel)) = self.overlay.as_mut() {
            panel.set_deleted(path, result);
        }
        self.resume_requests();
    }

    /// The `/resume` panel learns what its rename did (nothing when another panel is open).
    fn resume_renamed(&mut self, path: &std::path::Path, name: &str, result: Result<(), String>) {
        if let Some(crate::overlay::Overlay::Resume(panel)) = self.overlay.as_mut() {
            panel.set_renamed(path, name, result);
        }
        self.resume_requests();
    }

    /// The `/resume` panel learns the read of its highlighted row's preview (nothing when another panel is open).
    fn resume_preview(
        &mut self,
        path: &std::path::Path,
        result: Result<crate::overlay::resume_preview::PreviewBody, String>,
    ) {
        if let Some(crate::overlay::Overlay::Resume(panel)) = self.overlay.as_mut() {
            panel.set_preview(path, result);
        }
    }

    /// The `/resume` panel's own requests (a preview it now needs after its rows changed) go to the host with the next
    /// command. The panel asks for the highlighted row only; the answer comes back as [`UiRequest::SetResumePreview`].
    fn resume_requests(&mut self) {
        let Some(crate::overlay::Overlay::Resume(panel)) = self.overlay.as_mut() else {
            return;
        };
        panel.request_preview();
        while let Some(outcome) = self.overlay.as_mut().and_then(crate::overlay::Panel::take_outcome) {
            if let crate::overlay::PanelOutcome::Send(command) = outcome {
                self.outbox.push(command);
            }
        }
    }

    /// Notes `ev` as the operator's when it is something they did (a key, a paste, a press or the wheel).
    fn note_presence(&self, ev: &Event, now: Instant) {
        let enter = match ev {
            Event::Key(key) if key.kind != KeyEventKind::Release => key.code == KeyCode::Enter,
            Event::Paste(_) => false,
            Event::Mouse(m) if !matches!(m.kind, MouseEventKind::Moved | MouseEventKind::Up(_)) => false,
            _ => return,
        };
        let starts_line = match self.dialogs.front() {
            Some((Dialog::Select(select), _)) => select.filter().is_empty(),
            _ => self.editor.is_empty(),
        };
        self.presence.input(now, starts_line, enter);
    }

    /// Applies a terminal event at `now`; returns what to send to the agent, if anything.
    pub fn handle_terminal(&mut self, ev: Event, now: Instant) -> Option<AppCommand> {
        self.note_presence(&ev, now);
        if let Some(command) = self.hold_event(&ev, now) {
            return command;
        }
        let out = match ev {
            // The browser in the Browser tab has every key while it is used: its own find bar, copy and tab keys. Nothing of
            // the app changes then, and a draw of it would hold back the browser's answer.
            Event::Key(key) if key.kind != KeyEventKind::Release && self.live_browser_key(key, now) => {
                return self.live_browser_wants();
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.dirty = true;
                self.first_frame.input_seen();
                let key = self.typed_key(key);
                if self.is_foreign_chord(key) {
                    None
                } else {
                    self.handle_key(key, now)
                }
            }
            Event::Paste(text) => {
                self.dirty = true;
                self.first_frame.input_seen();
                self.paste(&text, now)
            }
            Event::Mouse(m) => {
                let m = pixel_mouse_to_cells(m);
                self.mouse(m, now)
            }
            Event::Resize(cols, rows) => {
                self.resized_to = Some((cols, rows));
                self.dirty = true;
                None
            }
            _ => None,
        };
        // The command list and the command highlight follow the editor text: refresh them after every event that may
        // have changed the text.
        let text = self.editor.text();
        let cursor = self.editor.cursor_offset();
        // A `!command` is the shell's text: a `/` is a path in it, and an `@` whatever the program takes it for.
        let shell = self.editor.is_shell_line();
        self.completion
            .set_text(if shell { "" } else { &text }, if shell { 0 } else { cursor });
        let folder = self.session_cwd.as_deref().filter(|_| !shell);
        self.mentions.set_text(&text, cursor, folder);
        // A command brought back from the history opens no list: it would take the Up and Down that browse on.
        if self.editor.is_browsing() {
            self.completion.hide();
            self.mentions.hide();
        }
        let mark = crate::commands::runnable_range(&text).filter(|_| !shell);
        self.editor.set_command_mark(mark);
        out
    }

    /// A mouse event, in this order: the overlay panel over the chat takes all of it; a dialog in front takes what it
    /// uses (a click on its row, the wheel over its list); a side view's box takes a press; one on the frame's hint
    /// jumps to the end; the main area's tab strip takes a click on a tab; the browser view takes what is in its
    /// picture; the side panel takes what is on its column (its divider, header and body); the edit pane takes the
    /// wheel and its title's chips; otherwise a left click opens a diagram or starts a text selection, and the wheel
    /// scrolls the transcript.
    fn mouse(&mut self, m: MouseEvent, now: Instant) -> Option<AppCommand> {
        if self.ctrl_wheel.repeats(m, now) {
            return None;
        }
        // Every left press ends the selection, whoever takes the press: its release must not copy the old one again.
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            self.bar_grab = None;
            if self.selection.take().is_some() {
                self.dirty = true;
            }
        }
        if let Some(command) = self.hold_mouse(m, now) {
            return command;
        }
        if self.overlay_open() {
            return self.overlay_mouse(m);
        }
        if let Ok(command) = self.dialog_mouse(m, now) {
            return command;
        }
        if self.voice_mouse(m, now) {
            self.dirty = true;
            return self.take_voice_command().map(AppCommand::Voice);
        }
        if self.side_box_mouse(m) || self.hint_click(m) {
            self.dirty = true;
            return None;
        }
        // The find bar's row, above the main area's view: its `^`, `v` and `Done`, and nothing else there.
        if self.find_mouse(m) {
            return None;
        }
        // The main area's tab strip: a click shows a tab, its `×` (or a middle click) closes one.
        if self.tabs_mouse(m) {
            return None;
        }
        if self.live_browser_mouse(m, now) {
            return self.live_browser_wants();
        }
        if self.scrollbar_mouse(m) || self.news_click(m) {
            self.dirty = true;
            return None;
        }
        match self.side_mouse(m, now) {
            SideMouse::Ignored => {}
            SideMouse::Used => {
                self.dirty = true;
                return None;
            }
            SideMouse::Ended(command) => {
                self.dirty = true;
                return Some(command);
            }
        }
        // The edit pane under the transcript's rect: the wheel scrolls it and a click on its title's chips swaps the
        // diff and the file. A press only takes the pane's keys and falls through.
        if self.edit_mouse(m) {
            return None;
        }
        let lines = match m.kind {
            MouseEventKind::ScrollUp => -i32::from(self.panel.wheel.lines),
            MouseEventKind::ScrollDown => i32::from(self.panel.wheel.lines),
            // A press opens a diagram placeholder, else starts a selection in the pane under it. With the edit pane up
            // the transcript is not on screen: a press there opens nothing and selects nothing.
            MouseEventKind::Down(MouseButton::Left) => {
                if self.edit.is_open() || !self.click(m.column, m.row) {
                    self.select_press(m);
                }
                self.dirty = true;
                return None;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.select_drag(m);
                self.dirty = true;
                return None;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.select_release(now);
                self.dirty = true;
                return None;
            }
            _ => return None,
        };
        self.shown_transcript_mut().scroll_by(lines);
        self.dirty = true;
        None
    }

    /// A left press on the frame's "scrolled up · ctrl+end" hint jumps to the end of the transcript (as ctrl+end). True
    /// when it did.
    fn hint_click(&mut self, m: MouseEvent) -> bool {
        let pos = Position::new(m.column, m.row);
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            || !self.dialogs.is_empty()
            || !self.editor.frame_hint_at(self.input_area, pos)
        {
            return false;
        }
        self.shown_transcript_mut().scroll_to_bottom();
        true
    }

    /// Whether a side view has a box open and keeps every key (the Git tab's commit box).
    pub(super) fn side_modal(&self) -> bool {
        self.side.modal()
    }

    /// A left click on a diagram placeholder of the transcript shows that diagram in the Diagrams view. True when it
    /// did.
    fn click(&mut self, column: u16, row: u16) -> bool {
        let pos = Position::new(column, row);
        if !self.transcript_area.contains(pos) {
            return false;
        }
        match self.shown_transcript().diagram_at(row - self.transcript_area.y) {
            Some(id) => {
                self.show_diagram(id);
                true
            }
            None => false,
        }
    }

    /// When the next animation frame or expiry is due; `None` when nothing moves.
    pub fn next_deadline(&self, now: Instant) -> Option<Instant> {
        self.next_wake(now).map(|(at, _)| at)
    }

    /// The next deadline and the source that set it (the trace names the source of each wait).
    pub(super) fn next_wake(&self, now: Instant) -> Option<(Instant, &'static str)> {
        let side = self.side_deadlines(now);
        let sources = [
            ("transcript", self.transcript.next_deadline(now)),
            ("run-view", self.run_view_deadline(now)),
            ("widgets", self.widgets.next_deadline(now)),
            ("edit", self.edit.next_deadline(now)),
            ("prompt", self.prompt.next_deadline(now)),
            ("overlay-fade", self.overlay_fade.next_deadline()),
            ("first-frame", self.first_frame.next_deadline()),
            ("voice", self.voice_deadline(now)),
            ("hold", self.voice.hold.deadline()),
            ("typing-hold", self.typing_held_until(now)),
            ("mentions", self.mentions.next_deadline(now)),
            ("find-read", self.find_read_due().then_some(now)),
            ("approval", self.countdown_deadline()),
        ]
        .into_iter()
        .chain(side)
        .filter_map(|(name, at)| at.map(|at| (at, name)));
        sources.min_by_key(|(at, _)| *at)
    }

    /// Advances animations to `now`; marks the app for drawing when something moved. While the agent runs the frame's
    /// spinner and timer move, so every tick draws; git reads that finished update the branch.
    pub fn tick(&mut self, now: Instant) {
        self.sync_plan();
        self.sync_spoken_quote();
        let transcript = self.transcript.tick(now) | self.tick_run_view(now);
        let edit = self.edit.tick(now);
        let drained = self.drain_edit(now);
        let armed = self.prompt.quit_armed();
        let stopping = self.prompt.stop_armed();
        let branch = match self.prompt.tick(now) {
            Some(status) => {
                self.footer.data.git_branch = status.branch;
                true
            }
            None => false,
        };
        let side = self.tick_side(now);
        let fade = self.overlay_fade.tick(now);
        let recent = self.first_frame.tick(now);
        let browser = self.poll_browser();
        self.find_image_caps();
        let widgets = self.widgets.tick(now);
        let held = self.end_typing_hold(now);
        self.tick_hold(now);
        let abandoned = self.drop_abandoned(now);
        let counted = self.count_down(now);
        let found = self.read_for_find(now);
        let mentions = self.mentions.tick(now);
        let woke = [
            ("transcript", transcript),
            ("edit", edit),
            ("edit-drain", drained),
            ("prompt-git", branch),
            ("quit-hint", armed != self.prompt.quit_armed()),
            ("stop-hint", stopping != self.prompt.stop_armed()),
            ("overlay-fade", fade),
            ("first-frame", recent),
            ("browser", browser),
            ("widgets", widgets),
            ("typing-hold", held),
            ("abandoned", abandoned),
            ("approval", counted),
            ("find-read", found),
            ("mentions", mentions),
            ("running", self.running),
            ("voice", self.voice_moved(now)),
        ]
        .into_iter()
        .chain(side);
        let mut names = woke.filter(|(_, on)| *on).map(|(name, _)| name).peekable();
        if names.peek().is_some() {
            self.dirty = true;
            trace::line(|| format!("redraw {}", names.collect::<Vec<_>>().join(",")));
        }
    }

    /// Asks the terminal once which pictures it shows, for the tabs that draw some (see [`detect`]), and tells them. The
    /// question goes out when such a tab is shown, so a start without one does not ask.
    fn find_image_caps(&mut self) {
        if self.panel.images == ImageMode::Off || !(self.view_shown("git") || self.view_shown("browser")) {
            return;
        }
        let caps = self.browser_caps.unwrap_or_else(detect);
        self.set_image_caps(caps);
        if let Some(view) = self.side.view_mut::<LiveBrowser>() {
            view.set_carrier(crate::panel::image::carrier());
        }
    }

    /// Whether a picture (kitty or sixel) is on the terminal's screen: its rows must not be scrolled then.
    pub(crate) fn shows_picture(&mut self) -> bool {
        self.side.views_mut().any(|view| view.shows_picture())
    }

    /// The kitty escapes the side tabs queued while drawing: write them to the terminal after the frame is
    /// flushed. `None` when nothing is queued.
    pub fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        out.extend(self.diagram_kitty_write().unwrap_or_default());
        out.extend(self.git_graph_write().unwrap_or_default());
        for view in self.side.views_mut() {
            out.extend(view.take_kitty_write().unwrap_or_default());
        }
        (!out.is_empty()).then_some(out)
    }
}

/// The Ctrl+T and Ctrl+O view switches.
#[derive(Debug, Clone, Copy)]
struct Toggles {
    show_thinking: bool,
    tools_expanded: bool,
}

/// With pixel mouse reporting on (mode 1016) a mouse event's column and row are pixels: the event is turned back into the
/// cell under the pointer, and the fractional position is kept for the views that want the exact point (the PDF pen).
#[expect(
    clippy::cast_sign_loss,
    reason = "a pen stroke: a pixel position is a float that is clamped and floored first, and the handler follows the event kinds"
)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a pen stroke: a pixel position is a float that is clamped and floored first, and the handler follows the event kinds"
)]
fn pixel_mouse_to_cells(mut m: MouseEvent) -> MouseEvent {
    if !cell::pixel_mouse_on() {
        return m;
    }
    let Some(cell_size) = cell::cell_px_known() else {
        return m;
    };
    let (col, row) = cell::cells_of_pixel((m.column, m.row), cell_size);
    cell::remember_mouse_cells((col, row));
    trace_pixel_mouse(m, cell_size, (col, row));
    m.column = col.floor().max(0.0) as u16;
    m.row = row.floor().max(0.0) as u16;
    m
}

/// `SPIDAIR_MOUSE_TRACE=<file>`: appends each pixel mouse event (raw numbers, the cell size used, the fractional cell) to the
/// file, to find out what a terminal or a multiplexer really sends. Off unless the variable is set.
fn trace_pixel_mouse(m: MouseEvent, cell_size: (u16, u16), cells: (f32, f32)) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("SPIDAIR_MOUSE_TRACE")?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()
            .map(std::sync::Mutex::new)
    });
    if let Some(file) = file
        && let Ok(mut file) = file.lock()
    {
        let _ = writeln!(
            file,
            "{:?} raw=({},{}) cell={:?} at=({:.2},{:.2})",
            m.kind, m.column, m.row, cell_size, cells.0, cells.1
        );
    }
}
