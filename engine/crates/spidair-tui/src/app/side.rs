//! The side panel in the app: the five views it holds, what the app feeds them (runs, diagrams, the browser stream,
//! the changed files, the todo list), which view a new diagram, a browser stream or a finished run selects, and the
//! keys and mouse events the column takes. The panel's own rules (layout, keys, slide, badges) are in
//! [`crate::panel::side`]; this file is the app's side of them.
//!
//! The column is drawn when a view has something to show: runs (even an empty Agents view is not drawn), an opened
//! diagram, a browser stream that is shown, or changed files (see [`App::side_wanted`]).

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;
use spidair_subagents::RunNode;
use spidair_todo::TodoState;
use spidair_types::ContentBlock;

use super::{App, AppCommand, slash};
use spidair_browser_view::ViewInput;

use crate::panel::browser::{BrowserBadge, BrowserView, Control, PauseReason, ViewEvent};
use crate::panel::browser_feed::BrowserRequest;
use crate::panel::changes::Baseline;
use crate::panel::changes_local::EditBaselines;
use crate::panel::git::repos;
use crate::panel::image::{Caps, ImageMode, detect};
use crate::panel::settings::PanelSettings;
use crate::panel::side::agents::AgentsView;
use crate::panel::side::board::BoardView;
use crate::panel::side::browser::BrowserSide;
use crate::panel::side::diagrams::DiagramsView;
use crate::panel::side::files::FilesView;
use crate::panel::side::git::GitView;
use crate::panel::side::jobs::JobsView;
use crate::panel::side::notes::NotesView;
use crate::panel::side::settings::SettingsSide;
use crate::panel::side::todo::TodoView;
use crate::panel::side::{MouseOutcome, SidePanel, SideView, SlashRoute};
use crate::panel::viewer::{self, DiagramId, ViewerConfig};
use crate::widgets::Level;

/// A divider drag in progress or not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DividerDrag {
    /// No drag.
    #[default]
    Idle,
    /// The divider was pressed: the width follows the pointer until the button goes up. Holds the width at the press,
    /// so a release that changed nothing saves nothing.
    Dragging(u16),
    /// A press on a view's own divider (the Jobs tab's shell split): its moves and release go to the view.
    Body,
}

/// What the side column did with a mouse event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SideMouse {
    /// Not the column's: the transcript or the body's selection takes it.
    Ignored,
    /// The column used it; nothing for the host.
    Used,
    /// The column used it and ends with this command for the host (a divider drag's width).
    Ended(AppCommand),
}

/// The side panel with its views in the strip's order: Agents (the default), Diagrams, Files, Git, Notes, Todo, Jobs,
/// Board, Settings. The Files, Git and Notes views have no repository or folder until [`App::with_session_cwd`]. Jobs
/// comes before Settings so the `alt+N` numbers of the others stay where they were, and Settings is always the last tab
/// (see [`SideView::stays_last`]). The Browser tab is not here: `panel.browserTab` adds it before Settings (see
/// [`App::with_panel_settings`]).
pub(super) fn side_panel() -> SidePanel {
    let views: Vec<Box<dyn SideView>> = vec![
        Box::new(AgentsView::new()),
        Box::new(DiagramsView::with_config(ViewerConfig::default())),
        Box::new(FilesView::new(PathBuf::new(), Baseline::default())),
        Box::new(GitView::new()),
        Box::new(NotesView::new()),
        Box::new(TodoView::default()),
        Box::new(JobsView::new()),
        Box::new(BoardView::new()),
        Box::new(SettingsSide::new()),
    ];
    let mut panel = SidePanel::new(views, false);
    panel.set_width_pct(PanelSettings::default().width_pct);
    panel
}

/// The things the app says about the column at most once a session: the tab order the first time it expands. It
/// remembers when it was said (`None`: not yet).
#[derive(Debug, Default)]
pub(super) struct SideNotices {
    /// When the tab order was given.
    tabs: Option<Instant>,
}

impl SideNotices {
    /// Whether the tab order still has to be said; marks it said when it does (`true` = say it now).
    pub(super) fn tabs_once(&mut self, now: Instant) -> bool {
        Self::once(&mut self.tabs, now)
    }

    fn once(said: &mut Option<Instant>, now: Instant) -> bool {
        if said.is_some() {
            return false;
        }
        *said = Some(now);
        true
    }
}

/// The host's hook for the side panel's layout: called with `(collapsed, tab id)`.
pub(super) type LayoutHook = Box<dyn Fn(bool, &str)>;

/// Tab ids a saved layout may name that moved: the PDF view is hosted by the Diagrams tab (2026-12-21), and the Board
/// replaced the Inbox tab, so a layout that named either opens its new tab.
const MOVED_TABS: &[(&str, &str)] = &[("pdf", "diagrams"), ("inbox", "board")];

/// The hook that keeps the side panel's layout (collapsed, tab) and the last state it was called with.
#[derive(Default)]
pub(super) struct LayoutSave {
    save: Option<LayoutHook>,
    last: Option<(bool, String)>,
}

impl App {
    /// Restores the side panel's saved layout and keeps it: starts collapsed (the icon rail) or expanded, on view `tab`
    /// (an unknown id is ignored), and `save` gets `(collapsed, tab id)` each time the user changes either.
    #[must_use]
    pub fn with_side_layout(mut self, collapsed: bool, tab: Option<String>, save: LayoutHook) -> Self {
        self.side.set_collapsed(collapsed);
        if let Some(saved) = tab {
            let tab = MOVED_TABS
                .iter()
                .find(|(old, _)| *old == saved)
                .map_or(saved, |(_, new)| (*new).to_owned());
            // A tab that registers later (an extension's, see `with_side_views`) is selected when it does.
            self.side.select_when_registered(&tab);
        }
        // An expanded layout is the operator's choice from last time: the column stays on screen, its tab's empty state
        // included, as after a tab key. Restored on an empty Todo tab, it drew no column and no rail at all.
        self.side.mark_asked();
        self.layout_save.last = Some((self.side.collapsed(), self.side.current_id().unwrap_or("").to_owned()));
        self.layout_save.save = Some(save);
        self
    }

    /// Saves the layout when collapsed or the current tab changed since the last save.
    pub(super) fn save_side_layout(&mut self) {
        let Some(save) = &self.layout_save.save else {
            return;
        };
        let now = (self.side.collapsed(), self.side.current_id().unwrap_or("").to_owned());
        if self.layout_save.last.as_ref() != Some(&now) {
            save(now.0, &now.1);
            self.layout_save.last = Some(now);
        }
    }

    /// Alt+\: collapses the panel to its rail, or expands it. Expanding onto the Browser tab sends the stream its size
    /// again; onto Files it re-reads the changes.
    ///
    /// Both directions say what happened, whichever column was on screen: collapsing is the one key that hides a thing
    /// the operator was just using, so it names the way back (`click an icon or alt+\`), and the first expand of a
    /// session names the tabs (`tabs: 1 Agents · 2 Diagrams · …`) — the header's numbers and the foot's `alt+1-9` mean
    /// nothing until the order has been said once.
    pub(super) fn toggle_side(&mut self, now: Instant) {
        let collapsed = self.side.toggle_collapsed();
        self.dirty = true;
        if collapsed {
            self.rail.focus = super::run_keys::Focus::Prompt;
            self.widgets.notify(
                "Side panel hidden: click an icon or alt+\\ to bring it back",
                Level::Info,
                now,
            );
        } else {
            match self.side.current_id() {
                Some("browser") => self.viewport.force(),
                Some("files") => self.refresh_files(),
                _ => {}
            }
            if self.notices.tabs_once(now) {
                let order = format!("tabs: {}", self.side.tab_order());
                self.widgets.notify(order, Level::Info, now);
            }
        }
        self.save_side_layout();
    }

    /// Opens tab `id` for new content: selects it while the panel shows, else only marks it on the rail (collapsed is
    /// sticky: nothing pops the panel open).
    fn open_tab(&mut self, id: &str) {
        if self.side.shows_rail() {
            self.side.mark_unseen(id);
        } else {
            self.select_view(id);
        }
    }

    /// The session's folder: the Files tab lists the changes made in it since this call (the baseline is captured
    /// here), the Git tab reads the repository it sits in, and the Notes tab its `.spidair/notes/` folder. Outside a git
    /// repository the Files tab lists the files edit and write calls changed (see [`App::with_edit_baselines`]).
    #[must_use]
    pub fn with_session_cwd(self, cwd: PathBuf) -> Self {
        let mut app = self.starting_in(cwd);
        if let Some(files) = app.side.view_mut::<FilesView>() {
            files.settle();
        }
        app
    }

    /// [`App::with_session_cwd`] for a start: git answers for the baseline while the app is on screen already.
    #[must_use]
    pub fn starting_in(mut self, cwd: PathBuf) -> Self {
        self.set_session_cwd(cwd);
        self
    }

    /// The session moved to another folder (see `Controls::enter_folder`): the screen follows it, as [`App::with_session_cwd`]
    /// sets it, and the pasted blocks are saved to `attachments`.
    pub(crate) fn set_folder(&mut self, cwd: PathBuf, attachments: Option<PathBuf>) {
        self.set_session_cwd(cwd);
        self.attachments = attachments;
    }

    /// Ends the Jobs tab's shell and its process group (see [`JobsView::stop_shell`]): on `/restart` and a session switch.
    pub(super) fn stop_shell(&mut self) {
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.stop_shell();
        }
    }

    /// Points the screen's session folder at `cwd` (see [`App::with_session_cwd`]).
    fn set_session_cwd(&mut self, cwd: PathBuf) {
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.set_shell_cwd(cwd.clone());
        }
        let mut view = FilesView::starting(cwd.clone(), self.edit_baselines.clone());
        // The pinned folders are the settings', not the session's: a session switch keeps the list the Files tab has.
        if let Some(pins) = self.side.view::<FilesView>().map(|files| files.pins().to_vec()) {
            view.set_pins(pins);
        }
        // The mode was chosen before this view existed: its glyphs follow the strip's, not their own default.
        let icons = self.side.icon_mode();
        if let Some(files) = self.side.view_mut::<FilesView>() {
            *files = view;
            files.set_icon_mode(icons);
        }
        if let Some(notes) = self.side.view_mut::<NotesView>() {
            notes.set_cwd(cwd.clone());
            notes.set_icon_mode(icons);
        }
        if let Some(board) = self.side.view_mut::<BoardView>() {
            board.set_cwd(cwd.clone());
        }
        self.edit.set_repo(cwd.clone());
        self.session_cwd = Some(cwd);
        self.sync_git_sources();
    }

    /// The folders the Git tab finds its repository from: the folder of the file open in the main view, the Files tab's
    /// folder and the session's (see `panel::git::repos`). `None` before the session has a folder.
    fn git_sources(&self) -> Option<repos::Sources> {
        let session = self.session_cwd.clone()?;
        let main_dir = self
            .edit
            .is_open()
            .then(|| self.edit.path())
            .flatten()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let files_dir = self.side.view::<FilesView>().map(|files| files.dir().to_path_buf());
        Some(repos::Sources {
            file_dir: main_dir,
            files_dir,
            session,
        })
    }

    /// Hands the Git tab the folders it resolves from; a change of the open file or the Files folder re-reads it.
    fn sync_git_sources(&mut self) {
        if let Some(sources) = self.git_sources()
            && let Some(git) = self.side.view_mut::<GitView>()
        {
            git.set_sources(sources);
        }
    }

    /// The content of the files before their edits, which the Files tab lists outside a git repository (the host's tool
    /// hook records into it). Works before or after [`App::with_session_cwd`].
    #[must_use]
    pub fn with_edit_baselines(mut self, baselines: EditBaselines) -> Self {
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.set_baselines(baselines.clone());
        }
        self.edit_baselines = baselines;
        self
    }

    /// Gives the Files tab the folders pinned in the settings (`files.pins`, read at start). Its roots row lists them
    /// after the session's own roots.
    #[must_use]
    pub fn with_file_pins(mut self, pins: Vec<PathBuf>) -> Self {
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.set_pins(pins);
        }
        self
    }

    /// Alt+Shift+B: shows the Board at full width, with the keys. On the Board already, it toggles the full width.
    pub(super) fn open_board(&mut self) {
        let before = self.side.current_id();
        let on_board = before == Some("board");
        let Some(board) = self.side.view_mut::<BoardView>() else {
            return;
        };
        if on_board {
            board.set_full(!board.full());
        } else {
            board.set_full(true);
        }
        if !self.side.focus_view("board") {
            return;
        }
        self.edit.blur();
        self.after_view_change(before);
        self.save_side_layout();
    }

    /// Opens the Files tab's search field from anywhere (`ctrl+p`, the prompt and the edit pane included): the column
    /// shows the tab, takes the keys, and the field has them. The edit pane gives up the keys, as a click on the tab does.
    pub(super) fn open_files_search(&mut self) {
        let before = self.side.current_id();
        // The keys were the prompt's (or the edit pane's) when the column did not have them: its `esc` gives them back.
        let from_prompt = !self.side.focused();
        if !self.side.focus_view("files") {
            return;
        }
        self.edit.blur();
        self.after_view_change(before);
        if let Some(files) = self.side.view_mut::<FilesView>() {
            if from_prompt {
                files.focus_search_from_prompt();
            } else {
                files.focus_search();
            }
        }
        self.save_side_layout();
    }

    /// The side panel: its views, the one shown, the focus and the width.
    pub fn side(&self) -> &SidePanel {
        &self.side
    }

    /// The Diagrams view (the opened diagrams and the shown one), `None` only if the side panel lost it.
    pub fn diagrams(&self) -> Option<&DiagramsView> {
        self.side.view::<DiagramsView>()
    }

    /// The Diagrams view, mutably.
    pub fn diagrams_mut(&mut self) -> Option<&mut DiagramsView> {
        self.side.view_mut::<DiagramsView>()
    }

    /// The browser view (the Browser tab's state), `None` only if the side panel lost its Browser view.
    pub fn browser(&self) -> Option<&BrowserView> {
        self.side.view::<BrowserSide>().map(BrowserSide::view)
    }

    /// The browser view, mutably.
    pub(super) fn browser_mut(&mut self) -> Option<&mut BrowserView> {
        self.side.view_mut::<BrowserSide>().map(BrowserSide::view_mut)
    }

    /// Replaces the browser view (new terminal capabilities or settings).
    pub(super) fn set_browser_view(&mut self, view: BrowserView) {
        if let Some(browser) = self.side.view_mut::<BrowserSide>() {
            *browser.view_mut() = view;
        }
    }

    /// The browser tab is drawn: the column is drawn with the Browser tab current, and the stream is shown.
    pub(super) fn browser_drawn(&self) -> bool {
        self.side_area.width > 0
            && !self.side.shows_rail()
            && self.side.current_id() == Some("browser")
            && self.browser().is_some_and(BrowserView::shown)
    }

    /// Whether the side column has something to show: a run, an opened diagram or a mermaid fence being drawn, a shown
    /// browser stream, a changed file, the Files, Git or Notes tab (content the operator asked for by selecting it), the
    /// panel holding the keys (a click on a tab, `alt+1`..`alt+9`) — a column that takes keys must be on screen, or what
    /// the operator types goes nowhere they can see — or the operator having asked for the column (see
    /// [`SidePanel::asked`]: a tab key or a click keeps it on screen, its empty state included, until it is collapsed).
    pub(super) fn side_wanted(&self) -> bool {
        // Collapsed, the column IS the rail: it shows which tabs exist and must not depend on a view having content.
        if self.side.collapsed() {
            return true;
        }
        let agents = self.side.view::<AgentsView>().is_some_and(|a| !a.is_empty());
        // Only running jobs and runs draw the column: finished rows wait in the tab until it is opened.
        let jobs = self.side.view::<JobsView>().is_some_and(|j| j.running_count() > 0);
        let diagrams = self
            .side
            .view::<DiagramsView>()
            .is_some_and(|d| d.count() > 0 || d.drawing().is_some());
        let browser = self.browser().is_some_and(|b| b.shown() || b.wants_column());
        let files = self.side.view::<FilesView>().is_some_and(|f| f.count() > 0);
        let content_tab = matches!(self.side.current_id(), Some("files" | "git" | "notes"));
        agents || jobs || diagrams || browser || files || content_tab || self.side.focused() || self.side.asked()
    }

    /// Applies the browser tool's request and returns the status line for the model. Open mounts `feed` (a feed already
    /// mounted is replaced) and pins the Browser view, so the column shows whatever the agent does; close unmounts it.
    /// Either way the column follows the stream's `driving` state (see [`BrowserView`]).
    pub fn browser_request(&mut self, request: BrowserRequest) -> String {
        self.dirty = true;
        match request {
            BrowserRequest::Open(feed) => {
                if self.browser_feed.is_some() {
                    self.end_browser();
                }
                self.browser_feed = Some(feed);
                self.viewport.force();
                if let Some(view) = self.browser_mut() {
                    view.pin();
                }
            }
            BrowserRequest::Close => {
                if self.browser_feed.take().is_none() {
                    return "The browser view was not open.".to_owned();
                }
                self.end_browser();
                return "The browser view is closed. The agent and the browser daemon keep running.".to_owned();
            }
            BrowserRequest::OpenFailed(message) => self.browser_mut().map_or((), |view| view.open_failed(message)),
            BrowserRequest::Status => {}
        }
        self.browser_status()
    }

    /// The status line of the browser view: the feed, the stream, the agent's state and the column.
    fn browser_status(&self) -> String {
        let Some(view) = self.browser().filter(|_| self.browser_feed.is_some()) else {
            return "The browser view is not connected.".to_owned();
        };
        if !view.is_active() {
            return "The browser view is connected. It waits for the stream; the column shows when the stream starts."
                .to_owned();
        }
        let state = match (view.is_driving(), view.pause_reason()) {
            (true, _) => "The agent is driving the browser.",
            (false, Some(PauseReason::Stop)) => "The agent is stopped.",
            (false, Some(PauseReason::User)) => "You have control; the agent is paused until you resume it.",
            (false, None) => "The agent is not driving the browser.",
        };
        if view.shown() {
            format!("The browser view is open in the side panel. {state}")
        } else {
            format!("The browser view is connected but its column is not shown. {state}")
        }
    }

    /// The browser stream ended or was closed: its view ends, and the side panel leaves the Browser tab for Agents when
    /// that tab was the shown one.
    fn end_browser(&mut self) {
        let was_current = self.side.current_id() == Some("browser");
        let was_shown = self.browser().is_some_and(BrowserView::shown);
        if let Some(view) = self.browser_mut() {
            view.end();
        }
        if was_current && was_shown {
            self.select_view("agents");
        }
    }

    /// Whether the browser stream is active and whether it is shown, as `(active, shown)`.
    fn browser_state(&self) -> (bool, bool) {
        self.browser().map_or((false, false), |b| (b.is_active(), b.shown()))
    }

    /// Takes what the browser feed received since the last tick and applies it to the Browser view. A stream that
    /// starts selects its tab when the column opens for it, else marks the tab. True when the screen may change: an
    /// event arrived, the stream ended, or the shown tab shows a frame that may still be decoding.
    pub(super) fn poll_browser(&mut self, now: Instant) -> bool {
        let drained = match self.browser_feed.as_mut() {
            Some(feed) => feed.drain(),
            None => return false,
        };
        let (was_active, was_shown) = self.browser_state();
        let mut changed = !drained.events.is_empty();
        // A page arriving marks the tab; a bare hello (a connect with no page yet) does not.
        let frame_arrived = drained.events.iter().any(|e| matches!(e, ViewEvent::Frame(_)));
        for event in drained.events {
            // A (re)connect starts a stream: the daemon has not got the panel's size for it yet.
            if matches!(event, ViewEvent::Hello { .. }) {
                self.viewport.force();
            }
            if let Some(view) = self.browser_mut() {
                view.apply(event);
            }
        }
        // A picked element goes into the prompt; the browser view has left pick mode, and `pick` off follows.
        if let Some(text) = self.browser_mut().and_then(BrowserView::take_picked) {
            self.insert_picked(&text, now);
            changed = true;
        }
        self.send_browser(None);
        // The tab's dot while the agent drives or the operator took over (`BrowserView::badge`): marked on every tick
        // while the tab is not current, so the dot stays until the tab is opened (selecting it clears the mark).
        if matches!(
            self.browser().map(BrowserView::badge),
            Some(BrowserBadge::Driving | BrowserBadge::Takeover)
        ) {
            self.side.mark_unseen("browser");
        }
        if drained.ended {
            self.end_browser();
            self.browser_feed = None;
            changed = true;
        }
        let (active, shown) = self.browser_state();
        if shown && ((active && !was_active) || !was_shown) {
            self.open_tab("browser");
        } else if frame_arrived {
            self.side.mark_unseen("browser");
        }
        changed || (self.browser_drawn() && self.browser().is_some_and(|b| b.decoding_at(now)))
    }

    /// Ctrl+X while the Browser tab shows: the stream's stop while the agent drives (once), its resume while the agent
    /// is paused (see [`BrowserView::control`]).
    pub(super) fn stop_browser(&mut self) {
        let control = self.browser_mut().and_then(BrowserView::control);
        // A resume sends the viewport again (see `ViewportSync::force`).
        if control == Some(Control::Resume) {
            self.viewport.force();
        }
        let Some(feed) = &self.browser_feed else {
            return;
        };
        match control {
            Some(Control::Stop) => feed.stop(),
            Some(Control::Resume) => feed.resume(),
            None => {}
        }
    }

    /// Sends what the browser view produced on the feed: a view input (with its id), and a change of pick mode (`pick`).
    /// A change with no feed mounted is dropped with the feed.
    pub(super) fn send_browser(&mut self, sent: Option<(u64, ViewInput)>) {
        let pick = self.browser_mut().and_then(BrowserView::take_pick_request);
        let queued = self.browser_mut().and_then(BrowserView::take_queued_input);
        let Some(feed) = &self.browser_feed else {
            return;
        };
        for (id, input) in queued.into_iter().chain(sent) {
            feed.send_input(id, input);
        }
        if let Some(on) = pick {
            feed.set_pick(on);
        }
    }

    /// The Browser tab is not drawn: its kitty image must leave the terminal too. Called after the frame, so the
    /// delete goes out with it; a no-op while the tab stays shown.
    pub(super) fn hide_browser_unless_shown(&mut self) {
        if !self.browser_drawn()
            && let Some(view) = self.browser_mut()
        {
            view.hide();
        }
    }

    /// Shows view `id` (nothing for an unknown id). The Files tab is refreshed when it becomes current.
    pub(super) fn select_view(&mut self, id: &str) {
        let before = self.side.current_id();
        self.side.select(id);
        self.after_view_change(before);
    }

    /// `open_view` and the "open \<view\>" voice phrases (VM-67): expands the column and shows the view `name` names, without
    /// taking the keys. The answer is what the model reads; an unknown name changes nothing and lists the names.
    pub(super) fn open_view_named(&mut self, name: &str) -> String {
        let available = self.side.view_ids();
        match super::view_names::resolve_view(name, &available) {
            Ok(id) => {
                self.side.set_collapsed(false);
                self.select_view(id);
                self.dirty = true;
                format!("Opened {}.", super::view_names::display_name(id))
            }
            Err(message) => message,
        }
    }

    /// `/settings`: expands the column, shows the Settings tab and gives it the keys (as Ctrl+N does for Notes).
    pub(super) fn open_settings_tab(&mut self) {
        self.side.set_collapsed(false);
        self.select_view("settings");
        self.side.set_focused(true);
        self.dirty = true;
    }

    /// Runs what a view change needs: the Files tab re-reads the changes and the Git tab its status when either is
    /// shown.
    fn after_view_change(&mut self, before: Option<&'static str>) {
        if self.side.current_id() == before {
            return;
        }
        match self.side.current_id() {
            Some("files") => self.refresh_files(),
            Some("git") => self.refresh_git(),
            // The tab is shown now: its failures are seen (see `JobsView::acknowledge`).
            Some("jobs") => {
                if let Some(jobs) = self.side.view_mut::<JobsView>() {
                    jobs.acknowledge();
                }
            }
            _ => {}
        }
    }

    /// Re-reads the changed files of the session: after each run and when the Files tab is shown. Git runs on a thread (see
    /// [`FilesView::refresh`]).
    pub(super) fn refresh_files(&mut self) {
        if self.session_cwd.is_none() {
            return;
        }
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.refresh();
        }
        self.mark_moved_files();
    }

    /// [`App::refresh_files`] that waits for git (see [`FilesView::refresh_now`]).
    pub(super) fn refresh_files_now(&mut self) {
        if self.session_cwd.is_none() {
            return;
        }
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.refresh_now();
        }
        self.mark_moved_files();
    }

    /// Hands the file panes the Files tab's changed files and where they came from.
    pub(super) fn sync_edit_changes(&mut self) {
        let Some(files) = self.side.view::<FilesView>().filter(|_| self.session_cwd.is_some()) else {
            return;
        };
        let (changes, root) = (files.changes().to_vec(), files.changes_root().to_path_buf());
        let baselines = files.local_baselines().cloned();
        self.edit.set_change_source(root, baselines);
        self.edit.set_changes(changes);
    }

    /// The Files tab gets a dot when its change list changed while it is not current.
    fn mark_moved_files(&mut self) {
        if self.side.view_mut::<FilesView>().is_some_and(FilesView::take_moved) {
            // The open panes' counts, diffs and `[`/`]` follow the list.
            self.sync_edit_changes();
            self.side.mark_unseen("files");
        }
    }

    /// Re-reads the Git tab's status and branches: when the tab is shown, after a bash call and after each of its own
    /// actions (the design's refresh rule; the tab's own 2 s poll runs in [`App::tick_side`]).
    pub(super) fn refresh_git(&mut self) {
        if self.session_cwd.is_none() {
            return;
        }
        self.side.view_mut::<GitView>().map(GitView::refresh);
        self.dirty = true;
    }

    /// The runs the Agents view shows: an empty list is an empty view (the column is not drawn for it). Each run's state
    /// also goes to its tab's dot in the strip.
    pub(super) fn set_runs(&mut self, runs: &[RunNode], now: Instant) {
        for run in runs {
            self.tabs.set_run_state(&run.id, run.status);
        }
        if let Some(agents) = self.side.view_mut::<AgentsView>() {
            agents.set_runs(runs, now);
        }
        // A run that ended since the last snapshot marks the Jobs tab (see `JobsView::set_runs`).
        if self
            .side
            .view_mut::<JobsView>()
            .is_some_and(|jobs| jobs.set_runs(runs, now))
        {
            self.side.mark_unseen("jobs");
        }
    }

    /// A tool call started: an edit or write call's path is kept for its end (see [`FilesView::tool_started`]), and a
    /// bash call's command is kept for the job it may become (see [`JobsView::tool_started`]).
    pub(super) fn tool_started(&mut self, call_id: &str, tool_name: &str, args: &serde_json::Value) {
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.tool_started(call_id, tool_name, args);
        }
        if let Some(jobs) = self.side.view_mut::<JobsView>() {
            jobs.tool_started(call_id, tool_name, args);
        }
    }

    /// A tool call ended. When it was an edit or write, the Files view re-reads the changes and re-diffs the open file
    /// if that is the file the call named; the tab gets a dot when the list changed while it is not current.
    pub(super) fn tool_ended(&mut self, call_id: &str) {
        if self.session_cwd.is_none() {
            return;
        }
        let Some(files) = self.side.view_mut::<FilesView>() else {
            return;
        };
        if files.take_edited_path(call_id).is_none() {
            return;
        }
        files.files_written();
        self.mark_moved_files();
    }

    /// A bash call ended: a command can write any file, so the Files view re-reads the changes and re-diffs the open
    /// file whatever it is (see [`FilesView::files_written`]); the tab gets a dot when the list changed while it is not
    /// current. A command can also stage, commit or move the branch, so the Git tab re-reads its status too.
    pub(super) fn bash_ended(&mut self) {
        if self.session_cwd.is_none() {
            return;
        }
        self.refresh_git();
        if let Some(files) = self.side.view_mut::<FilesView>() {
            files.files_written();
        }
        self.mark_moved_files();
    }

    /// The todo list the Todo view shows; the tab gets a dot when it is not current.
    pub(super) fn show_todo(&mut self, state: TodoState) {
        if let Some(todo) = self.side.view_mut::<TodoView>() {
            todo.set_state(state);
        }
        self.side.mark_unseen("todo");
    }

    /// A finished assistant message's newest mermaid fence opens in the Diagrams view (when it can be drawn); the tab
    /// is shown when that changed the diagram on show.
    pub(super) fn open_newest_diagram(&mut self, text: &str) {
        let cap = self.transcript.diagram_cap();
        let Some(diagrams) = self.side.view_mut::<DiagramsView>() else {
            return;
        };
        let before = diagrams.shown();
        diagrams.open_newest(text, cap);
        if diagrams.shown() != before {
            self.open_tab("diagrams");
        }
    }

    /// The Diagrams view shows the lines received so far of the mermaid fence the streamed answer is drawing. The tab
    /// opens when a fence starts, as it does for a finished diagram.
    pub(super) fn show_drawing(&mut self) {
        let lines = self.transcript.drawing_lines();
        let started = self
            .side
            .view_mut::<DiagramsView>()
            .is_some_and(|diagrams| diagrams.set_drawing(lines));
        if started {
            self.open_tab("diagrams");
        }
    }

    /// The images of a finished message's `content` (a tool result's or an assistant message's) are listed in the
    /// Diagrams view; the newest one opens it, as a diagram does. A user prompt's images are not listed.
    pub(super) fn show_images(&mut self, content: &[ContentBlock]) {
        if self.panel.images != ImageMode::Off && content.iter().any(|block| matches!(block, ContentBlock::Image(_))) {
            // The first image that needs a drawing plan asks the terminal (once per process, see `detect`).
            let caps = self.browser_caps.unwrap_or_else(detect);
            self.set_image_caps(caps);
        }
        let Some(diagrams) = self.side.view_mut::<DiagramsView>() else {
            return;
        };
        let before = diagrams.shown();
        for block in content {
            if let ContentBlock::Image(image) = block {
                diagrams.show_image(image);
            }
        }
        if diagrams.shown() != before {
            self.open_tab("diagrams");
        }
    }

    /// Gives the Diagrams view's images the terminal's capabilities and the `panel.images` mode.
    pub(super) fn set_image_caps(&mut self, caps: Caps) {
        let mode = self.panel.images;
        if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.set_images(mode, caps);
        }
        for view in self.side.views_mut() {
            view.set_image_caps(mode, caps);
        }
        if let Some(git) = self.side.view_mut::<GitView>() {
            git.set_graph_images(mode, caps, self.panel.git_graph);
        }
    }

    /// The kitty escapes the Diagrams images queued while drawing (see [`DiagramsView::take_pending_write`]).
    pub(super) fn diagram_kitty_write(&mut self) -> Option<Vec<u8>> {
        self.side
            .view_mut::<DiagramsView>()
            .and_then(DiagramsView::take_pending_write)
    }

    /// Whether a Diagrams image's sixel picture moved or was removed since the last call: the screen must be repainted
    /// whole (see [`DiagramsView::take_full_repaint`]).
    pub(super) fn take_full_repaint(&mut self) -> bool {
        let diagrams = self
            .side
            .view_mut::<DiagramsView>()
            .is_some_and(DiagramsView::take_full_repaint);
        let git = self
            .side
            .view_mut::<GitView>()
            .is_some_and(GitView::take_graph_full_repaint);
        let mut other = false;
        for view in self.side.views_mut() {
            other |= view.take_full_repaint();
        }
        diagrams || git || other
    }

    /// The escapes that place the Git graph's picture, queued while drawing (see [`GitView::take_graph_image_write`]).
    pub(super) fn git_graph_write(&mut self) -> Option<Vec<u8>> {
        self.side
            .view_mut::<GitView>()
            .and_then(GitView::take_graph_image_write)
    }

    /// The Diagrams tab and the Git tab are not drawn: their kitty images must leave the terminal too, as the browser's
    /// do. Called after the frame, so the deletes go out with it.
    pub(super) fn hide_side_images_unless_shown(&mut self) {
        let shown =
            |id: &str| self.side_area.width > 0 && !self.side.shows_rail() && self.side.current_id() == Some(id);
        let diagrams_drawn = shown("diagrams");
        let git_drawn = shown("git");
        if !diagrams_drawn && let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.hide_images();
        }
        if !git_drawn && let Some(git) = self.side.view_mut::<GitView>() {
            git.hide_graph_image();
        }
        let current = self.shown_tab().and_then(|_| self.side.active_id());
        for view in self.side.views_mut() {
            if Some(view.id()) != current {
                view.hide_images();
            }
        }
    }

    /// The terminal has lost its pictures (another program had the screen): the side views forget what they sent, so the next
    /// frame sends it again.
    pub(super) fn resend_pictures(&mut self) {
        if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.hide_images();
        }
        if let Some(git) = self.side.view_mut::<GitView>() {
            git.hide_graph_image();
        }
        for view in self.side.views_mut() {
            view.hide_images();
        }
    }

    /// A click on a transcript placeholder: shows that diagram in the Diagrams view.
    pub(super) fn show_diagram(&mut self, id: DiagramId) {
        if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.open(id);
        }
        // The user asked for this diagram: the panel expands to show it.
        self.side.set_collapsed(false);
        self.select_view("diagrams");
        self.save_side_layout();
    }

    /// Advances the side panel to `now`: a diagram the cache rendered for the first time opens in the Diagrams view,
    /// and the Agents, Git, Notes and Files views and the panel move on. Each view's name with whether the screen must be
    /// drawn again for it.
    pub(super) fn tick_side(&mut self, now: Instant) -> [(&'static str, bool); 8] {
        let mut opened = false;
        for id in viewer::take_new() {
            if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
                diagrams.open(id);
            }
            self.open_tab("diagrams");
            opened = true;
        }
        let agents_shown = self.view_shown("agents");
        let jobs_shown = self.view_shown("jobs");
        let agents = self
            .side
            .view_mut::<AgentsView>()
            .is_some_and(|a| a.tick(now, agents_shown));
        let jobs = self
            .side
            .view_mut::<JobsView>()
            .is_some_and(|j| j.tick(now, jobs_shown));
        let shown = self.shown_tab();
        let views = self.side.tick_views(now, shown);
        self.sync_git_sources();
        let git_shown = self.view_shown("git");
        let git = self.side.view_mut::<GitView>().is_some_and(|g| g.tick(now, git_shown));
        let notes_shown = self.view_shown("notes");
        let files_shown = self.view_shown("files");
        let notes = self
            .side
            .view_mut::<NotesView>()
            .is_some_and(|n| n.tick(now, notes_shown));
        // Files takes its workers' results here too, so a listing that lands while the column is collapsed (or on
        // another tab) ends the loading shimmer under its rail icon without a click.
        let files = self
            .side
            .view_mut::<FilesView>()
            .is_some_and(|f| f.tick(now, files_shown));
        self.mark_moved_files();
        let panel = self.side.tick(now);
        // A view's background result (a PDF page, its text) leaves its request for the app here, as after a key.
        self.drain_view_request(now);
        [
            ("diagrams", opened),
            ("agents", agents),
            ("jobs", jobs),
            ("views", views),
            ("git", git),
            ("notes", notes),
            ("files", files),
            ("side-panel", panel),
        ]
    }

    /// The side tab on screen: the current one while the column is drawn and not collapsed to the rail, else `None`.
    pub(super) fn shown_tab(&self) -> Option<&'static str> {
        if self.side_area.width > 0 && !self.side.shows_rail() {
            self.side.current_id()
        } else {
            None
        }
    }

    /// Whether the side view `id` is on screen (see [`App::shown_tab`]). A tab's timers that only matter on screen (the
    /// Git poll) run only then.
    pub(super) fn view_shown(&self, id: &str) -> bool {
        self.shown_tab() == Some(id)
    }

    /// Each side view's next deadline with its name (see [`App::next_wake`]): the Agents, Git, Notes and Files views' next
    /// step or the panel's, or now when a diagram the transcript drew since the last tick waits to open its tab.
    pub(super) fn side_deadlines(&self, now: Instant) -> [(&'static str, Option<Instant>); 7] {
        if viewer::has_new() {
            return [
                ("diagrams", Some(now)),
                ("agents", None),
                ("jobs", None),
                ("views", None),
                ("git", None),
                ("notes", None),
                ("files", None),
            ];
        }
        let agents = self
            .side
            .view::<AgentsView>()
            .and_then(|a| a.next_deadline(now, self.view_shown("agents")));
        let jobs = self
            .side
            .view::<JobsView>()
            .and_then(|j| j.next_deadline(now, self.view_shown("jobs")));
        let views = self.side.views_deadline(now, self.shown_tab());
        let git = self
            .side
            .view::<GitView>()
            .and_then(|g| g.next_deadline(now, self.view_shown("git")));
        let notes = self
            .side
            .view::<NotesView>()
            .and_then(|n| n.next_deadline(now, self.view_shown("notes")));
        let files = self
            .side
            .view::<FilesView>()
            .and_then(|f| f.next_deadline(now, self.view_shown("files")));
        [
            ("agents", agents),
            ("jobs", jobs),
            ("views", views),
            ("git", git),
            ("notes", notes),
            ("files", files),
            ("side-panel", self.side.next_deadline(now)),
        ]
    }

    /// A key while the side column is drawn: the panel's keys first (view switch, width, focus and, when focused, the
    /// view's own), then whatever the view asked the app to do on its behalf (see [`ViewRequest`](crate::panel::side::ViewRequest)). True when the panel
    /// used it. Not while a dialog is open. The column counts as drawn while it holds the keys, and a screen wide enough
    /// can draw one at any time: `alt+1` on an empty, not-yet-drawn column must open it (that is how it is asked for),
    /// or the key reads as dead. Nothing is taken on a screen where not even the rail fits.
    pub(super) fn side_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if self.slash.is_some() {
            return self.slash_key(key, now);
        }
        // A `/` the column has no text field for: a list with a filter keeps it (see [`super::slash`]), any other view
        // sends it to the prompt, which takes the focus. A box keeps every key, the `/` included.
        if slash::is_slash(key) && self.side.focused() && !self.side.modal() && self.dialogs.is_empty() {
            match self.side.slash_route() {
                // A command name takes the prompt over, so only from an empty one: beside a draft the `/` is the filter's.
                SlashRoute::Filter if self.editor.is_empty() => {
                    self.hold_slash(key);
                    return true;
                }
                SlashRoute::View | SlashRoute::Filter => {}
                SlashRoute::Prompt => {
                    self.give_prompt_keys();
                    return false;
                }
            }
        }
        self.side_key_now(key, now)
    }

    /// The side column's keys as they are: the panel's own, then the view's (see [`App::side_key`], which holds a `/`).
    pub(super) fn side_key_now(&mut self, key: KeyEvent, now: Instant) -> bool {
        // Any screen with a width takes them: a tab key on a narrow screen opens the column as a takeover (see
        // `SidePanel::takes_over`), so it must reach the panel even when no column is drawn yet.
        let drawable = self.side_area.width > 0 || self.side.focused() || self.frame_width > 0;
        if !drawable || !self.dialogs.is_empty() {
            return false;
        }
        let before = self.side.current_id();
        let was = self.side.collapsed();
        let was_focused = self.side.focused();
        let unsaved: Vec<_> = self.edit.unsaved().map(Path::to_path_buf).collect();
        if let Some(notes) = self.side.view_mut::<NotesView>() {
            notes.set_unsaved(unsaved);
        }
        let used = self.side.handle_key(key);
        // A key that gives the column the keys (alt+N, alt+0) takes them from the edit pane, as a click on the header
        // does: otherwise the frame names the editor and the editor keeps the next keys.
        if !was_focused && self.side.focused() {
            self.edit.blur();
        }
        // Esc gave the keys back to the prompt: the run panel's own focus goes with them, or the next `j` would move
        // the Agents selection while the operator is typing again.
        if was_focused && !self.side.focused() {
            self.rail.focus = super::run_keys::Focus::Prompt;
        }
        self.after_view_change(before);
        if was && !self.side.collapsed() && self.side.current_id() == Some("browser") {
            self.viewport.force();
        }
        self.save_side_layout();
        self.drain_view_request(now);
        used
    }

    /// Does what the current view left for the app after a key or a mouse event ([`ViewRequest`](crate::panel::side::ViewRequest)): open the edit pane,
    /// put text in the prompt, copy to the clipboard.
    fn drain_view_request(&mut self, now: Instant) {
        if let Some(request) = self.side.take_request() {
            self.apply_view_request(request, now);
        }
    }

    /// A mouse event on the side column (drawn last frame). [`SideMouse::Ignored`] when the column does not take it:
    /// the transcript and the body's press (a text selection, see [`App::select_press`]). A press outside the column
    /// gives the keys back to the prompt, as Esc does; a click in the body takes them, as a click on the header does.
    pub(super) fn side_mouse(&mut self, m: MouseEvent, now: Instant) -> SideMouse {
        let area = self.side_area;
        if area.width == 0 {
            return SideMouse::Ignored;
        }
        let on_column = area.contains(Position::new(m.column, m.row));
        // The divider's grab zone reaches one column into the transcript — for a press only: the wheel there is the
        // transcript's, and a drag it starts is the width's. A takeover has no divider (see `SidePanel::takes_over`).
        let on_divider = !self.side.takes_over()
            && m.row >= area.y
            && m.row < area.bottom()
            && crate::panel::side::divider_at(m.column, area);
        if !on_column && !on_divider && m.kind == MouseEventKind::Down(MouseButton::Left) {
            self.side.set_focused(false);
        }
        if self.side.shows_rail() {
            let outcome = self.rail_mouse(m, on_column);
            self.drain_view_request(now);
            return outcome;
        }
        if let Some(outcome) = self.view_drag_mouse(m, on_column, now) {
            return outcome;
        }
        match m.kind {
            // The divider starts a width drag; the drag's moves and its release follow below.
            MouseEventKind::Down(MouseButton::Left) if on_divider => {
                let before = self.side.width_pct();
                if self.side.handle_mouse(m) != MouseOutcome::Ignored {
                    self.side_drag = DividerDrag::Dragging(before);
                }
                SideMouse::Used
            }
            // The header: a click selects the icon, the wheel steps the tabs.
            MouseEventKind::Down(MouseButton::Left) if on_column && m.row == area.y => {
                self.side_header_mouse(m);
                SideMouse::Used
            }
            MouseEventKind::Drag(MouseButton::Left) if matches!(self.side_drag, DividerDrag::Dragging(_)) => {
                if let MouseOutcome::Resize(pct) = self.side.handle_mouse(m) {
                    self.side.set_width_pct(pct);
                }
                SideMouse::Used
            }
            MouseEventKind::Up(MouseButton::Left) if matches!(self.side_drag, DividerDrag::Dragging(_)) => {
                let DividerDrag::Dragging(from) = std::mem::take(&mut self.side_drag) else {
                    return SideMouse::Ignored;
                };
                if from != self.side.width_pct() {
                    self.save_rail_pct();
                    // The drag and `alt+-`/`alt+=` say the same thing once per gesture: nothing on screen tells the
                    // operator the divider can be dragged, so the result of a drag is said.
                    let text = format!("Side panel {}%", self.side.width_pct());
                    self.widgets.notify(text, Level::Info, now);
                }
                SideMouse::Ended(AppCommand::SetPanelWidth(self.side.width_pct()))
            }
            // A press in the body with no drag is a click: the view gets it on the release (the text selection ends
            // there, see `select_release`), and the column takes the keys (see [`App::side_body_click`]).
            MouseEventKind::Up(MouseButton::Left) if on_column && m.row > area.y && self.panel_click() => {
                self.side_body_click(m, now);
                SideMouse::Ignored
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight
                if on_column =>
            {
                let before = self.side.current_id();
                self.side.handle_mouse(m);
                self.after_view_change(before);
                self.drain_view_request(now);
                SideMouse::Used
            }
            _ => SideMouse::Ignored,
        }
    }

    /// A press a view takes as a drag (the Jobs tab's shell divider) starts it: its moves and its release go to the view
    /// wherever the pointer is, as the width drag's do. `None` for every other event.
    fn view_drag_mouse(&mut self, m: MouseEvent, on_column: bool, now: Instant) -> Option<SideMouse> {
        // A new press ends a view's drag whose release was lost, so it takes no later drag or release.
        if matches!(m.kind, MouseEventKind::Down(_)) && self.side_drag == DividerDrag::Body {
            self.side_drag = DividerDrag::Idle;
        }
        match m.kind {
            // A right press in the body is the view's: the Files tab unpins the pinned root under it.
            MouseEventKind::Down(MouseButton::Right) if on_column => {
                let before = self.side.current_id();
                self.side.handle_mouse(m);
                self.after_view_change(before);
                self.drain_view_request(now);
            }
            MouseEventKind::Down(MouseButton::Left) if on_column && self.side.grabs_press(m) => {
                self.side.handle_mouse(m);
                self.side_drag = DividerDrag::Body;
                self.give_body_keys(now);
            }
            MouseEventKind::Drag(MouseButton::Left) if self.side_drag == DividerDrag::Body => {
                self.side.drag_view(m);
            }
            MouseEventKind::Up(MouseButton::Left) if self.side_drag == DividerDrag::Body => {
                self.side.drag_view(m);
                self.side_drag = DividerDrag::Idle;
            }
            _ => return None,
        }
        Some(SideMouse::Used)
    }

    /// A click in the column's body (a press and a release on one cell, not a drag): the view gets the click, and the
    /// column takes the keys, as it does from a click on its header. A pane that answers a click but leaves the keys
    /// behind the prompt is the classic "I clicked it and it ignored my key" bug: every other TUI gives the keys to the
    /// pane the operator clicked in. A view's open box keeps every key already, so it takes nothing else.
    fn side_body_click(&mut self, m: MouseEvent, now: Instant) {
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            ..m
        };
        self.side.handle_mouse(click);
        self.give_body_keys(now);
    }

    /// The column takes the keys after a press in its body (a click, or a press the view grabs, see
    /// [`SideView::grabs_press`]), as a click on its header does. A view's open box keeps every key, so nothing is given.
    fn give_body_keys(&mut self, now: Instant) {
        if !self.side.modal() {
            self.side.set_focused(true);
            self.edit.blur();
        }
        self.drain_view_request(now);
    }

    /// A press on the side column's tab strip (the header in the expanded panel): the panel selects the tab, collapses,
    /// or does nothing beside the glyphs, and the app runs what the change needs. A click on a tab hands the column the
    /// keys, as `alt+1`..`alt+9` does, so the main area's edit pane gives them up: otherwise the keys the operator means
    /// for the side view keep going into the file that is open there.
    fn side_header_mouse(&mut self, m: MouseEvent) {
        self.selection = None;
        let before = self.side.current_id();
        self.side.handle_mouse(m);
        if self.side.focused() {
            self.edit.blur();
        }
        self.after_view_change(before);
        if self.side.collapsed() {
            self.rail.focus = super::run_keys::Focus::Prompt;
        }
        self.save_side_layout();
    }

    /// A mouse event while the rail shows: a press goes to the panel (an icon or `«` expands it and takes its keys), and
    /// every other event on the rail is used and does nothing: no text selection, no divider drag, no transcript scroll.
    fn rail_mouse(&mut self, m: MouseEvent, on_column: bool) -> SideMouse {
        if !on_column {
            return SideMouse::Ignored;
        }
        if matches!(m.kind, MouseEventKind::Down(_)) {
            self.selection = None;
            let before = self.side.current_id();
            let was = self.side.collapsed();
            // A click on one of the rail's main-view icons is the tab strip's click: the main area switches, the column
            // stays as it is (collapsed, on its own tab, without the keys).
            if let MouseOutcome::MainView(index) = self.side.handle_mouse(m) {
                self.select_tab(index);
                return SideMouse::Used;
            }
            self.after_view_change(before);
            // An icon or the button took the keys with the expansion (see `SidePanel::rail_mouse`): the edit pane of the
            // main area gives them up, as it does for a click on the expanded header. A press that left the rail as it
            // was (a blank row) keeps no keys: the rail has none of its own.
            if self.side.focused() {
                self.edit.blur();
            } else {
                self.rail.focus = super::run_keys::Focus::Prompt;
            }
            if was && !self.side.collapsed() && self.side.current_id() == Some("browser") {
                self.viewport.force();
            }
            self.save_side_layout();
        }
        SideMouse::Used
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
impl App {
    /// The ids of the side panel's views in strip order: the bench's guard checks that each one has a fixture.
    pub(crate) fn side_view_ids(&self) -> Vec<&'static str> {
        self.side.view_ids()
    }

    /// The side panel itself: the render bench puts its fixtures in it.
    #[cfg(feature = "tab-bench")]
    pub(crate) fn side_panel_for_bench(&mut self) -> &mut SidePanel {
        &mut self.side
    }
}

impl App {
    /// Adds an extension's side views after the built-ins, in the order given. A view whose id a built-in or an earlier
    /// view already has is not added (see [`SidePanel::register`]).
    #[must_use]
    pub fn with_side_views(mut self, views: Vec<Box<dyn SideView>>) -> Self {
        for view in views {
            self.side.register(view);
        }
        self
    }
}
