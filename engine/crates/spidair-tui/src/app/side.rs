//! The side panel in the app: the five views it holds, what the app feeds them (runs, diagrams, the browser stream,
//! the changed files, the todo list), which view a new diagram, a browser stream or a finished run selects, and the
//! keys and mouse events the column takes. The panel's own rules (layout, keys, slide, badges) are in
//! [`crate::panel::side`]; this file is the app's side of them.
//!
//! The column is drawn when a view has something to show: runs (even an empty Agents view is not drawn), an opened
//! diagram, a browser stream that is shown, or changed files (see [`App::side_wanted`]).

use crate::panel::side::markdown_page::MarkdownPage;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use spidair_subagents::RunNode;
use spidair_todo::TodoState;
use spidair_types::ContentBlock;

use super::{App, AppCommand, slash};

use crate::keyboard::Keyboard;
use crate::panel::changes::Baseline;
use crate::panel::changes_local::EditBaselines;
use crate::panel::git::repos;
use crate::panel::image::{Caps, ImageMode, detect};
use crate::panel::settings::PanelSettings;
use crate::panel::side::agents::AgentsView;
use crate::panel::side::board::BoardView;
use crate::panel::side::diagrams::{DiagramsView, Shown};
use crate::panel::side::files::FilesView;
use crate::panel::side::git::GitView;
use crate::panel::side::jobs::JobsView;
use crate::panel::side::live_browser::LiveBrowser;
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

/// The side panel with its views in the strip's order: Agents (the default), Canvas, Files, Git, Todo, Jobs,
/// Board, Settings. The Files and Git views have no repository or folder until [`App::with_session_cwd`]. Jobs
/// comes before Settings so the `alt+N` numbers of the others stay where they were, and Settings is always the last tab
/// (see [`SideView::stays_last`]). The Browser tab is not here: `panel.browserTab` adds it before Settings (see
/// [`App::with_panel_settings`]).
pub(super) fn side_panel(keys: Keyboard) -> SidePanel {
    let views: Vec<Box<dyn SideView>> = vec![
        Box::new(AgentsView::new()),
        Box::new(DiagramsView::with_config(ViewerConfig::default())),
        Box::new(FilesView::new(PathBuf::new(), Baseline::default())),
        Box::new(GitView::new()),
        Box::new(TodoView::default()),
        Box::new(JobsView::new()),
        Box::new(BoardView::new()),
        Box::new(SettingsSide::new()),
    ];
    let mut panel = SidePanel::new(views, false);
    // Hosted by Canvas: no tab of its own.
    panel.register(Box::new(MarkdownPage::default()));
    panel.set_width_pct(PanelSettings::default().width_pct);
    panel.share_keys(keys);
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

/// Tab ids a saved layout may name that moved: the PDF view is hosted by the Canvas tab (2026-12-21), and the Board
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
    /// session names the tabs (`tabs: 1 Agents · 2 Canvas · …`) — the header's numbers and the foot's `alt+1-9` mean
    /// nothing until the order has been said once.
    pub(super) fn toggle_side(&mut self, now: Instant) {
        let collapsed = self.side.toggle_collapsed();
        self.dirty = true;
        if collapsed {
            let browser = self.side.view::<LiveBrowser>().is_some_and(LiveBrowser::is_running);
            let said = if browser && self.side.current_id() == Some("browser") {
                "The browser goes on: alt+\\ shows it, shift+f6 closes it"
            } else {
                "Side panel hidden: click an icon or alt+\\ to bring it back"
            };
            self.widgets.notify(said, Level::Info, now);
        } else {
            if self.side.current_id() == Some("files") {
                self.refresh_files();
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
    pub(super) fn open_tab(&mut self, id: &str) {
        if self.side.shows_rail() {
            self.side.mark_unseen(id);
        } else {
            self.select_view(id);
        }
    }

    /// The session's folder: the Files tab lists the changes made in it since this call (the baseline is captured
    /// here) and the Git tab reads the repository it sits in. Outside a git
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
        if let Some(board) = self.side.view_mut::<BoardView>() {
            board.set_cwd(cwd.clone());
        }
        self.edit.set_repo(cwd.clone());
        self.side.path_line_mut().set_folder(cwd.clone());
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

    /// The Canvas view (the opened diagrams and the shown one), `None` only if the side panel lost it.
    pub fn diagrams(&self) -> Option<&DiagramsView> {
        self.side.view::<DiagramsView>()
    }

    /// The Canvas view, mutably.
    pub fn diagrams_mut(&mut self) -> Option<&mut DiagramsView> {
        self.side.view_mut::<DiagramsView>()
    }

    /// Whether the side column has something to show: a run, an opened diagram or a mermaid fence being drawn, a shown
    /// browser stream, a changed file, the Files or Git tab or the reminders (content the operator asked for by selecting it), the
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
        let browser = self.side.current_id() == Some("browser")
            && self.side.view::<LiveBrowser>().is_some_and(LiveBrowser::is_running);
        let files = self.side.view::<FilesView>().is_some_and(|f| f.count() > 0);
        let content_tab = matches!(self.side.current_id(), Some("files" | "git"))
            // The reminders are content too; a Todo tab without their file has nothing of its own.
            || (self.side.current_id() == Some("todo")
                && self.side.view::<TodoView>().is_some_and(TodoView::has_reminders));
        agents || jobs || diagrams || browser || files || content_tab || self.side.focused() || self.side.asked()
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
                self.select_view(id);
                let shown = self.side.expand_for_view();
                self.dirty = true;
                let name = super::view_names::display_name(id);
                if shown {
                    format!("Opened {name}.")
                } else {
                    format!("{name} is selected on the side rail: the screen is too narrow to show it beside the chat.")
                }
            }
            Err(message) => message,
        }
    }

    /// `open_view` for the model: a field the operator types in stays in front (the view gets the dot), and keys meant for the
    /// view before never become the new one's (a `w` in the PDF view writes the PDF): the prompt takes them.
    pub(super) fn agent_opens_view(&mut self, name: &str) -> String {
        let before = self.side.current_id();
        if self.side.types()
            && let Ok(id) = super::view_names::resolve_view(name, &self.side.view_ids())
            && before != Some(id)
        {
            self.side.mark_unseen(id);
            self.dirty = true;
            let (view, tab) = (
                super::view_names::display_name(id),
                before.map_or("side", super::view_names::display_name),
            );
            return format!(
                "{view} is not in front: the operator types in the {tab} tab. {view} has a dot on the side bar."
            );
        }
        let answer = self.open_view_named(name);
        if self.side.current_id() != before {
            self.side.set_focused(false);
        }
        answer
    }

    /// `/settings`: expands the column, shows the Settings tab and gives it the keys (as Ctrl+N does for the reminders).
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

    /// A finished assistant message's newest mermaid fence opens in the Canvas view (when it can be drawn); the tab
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

    /// The Canvas view shows the lines received so far of the mermaid fence the streamed answer is drawing. The tab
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
    /// Canvas view; the newest one opens it, as a diagram does. A user prompt's images are not listed.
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
        // A document on show is the operator's: what the agent reads is listed behind it.
        let document = matches!(before, Some(Shown::Hosted(_)));
        let listed = diagrams.count();
        let add = if document {
            DiagramsView::list_behind
        } else {
            DiagramsView::show_image
        };
        for block in content {
            if let ContentBlock::Image(image) = block {
                add(diagrams, image);
            }
        }
        if document && diagrams.count() > listed {
            self.side.mark_unseen("diagrams");
            let notice = "the agent's image is in the Canvas tab, behind the document: ← → there";
            self.widgets.notify(notice, Level::Info, Instant::now());
            return;
        }
        if diagrams.shown() != before {
            self.open_tab("diagrams");
        }
    }

    /// Gives the Canvas view's images the terminal's capabilities and the `panel.images` mode.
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

    /// The kitty escapes the Canvas images queued while drawing (see [`DiagramsView::take_pending_write`]).
    pub(super) fn diagram_kitty_write(&mut self) -> Option<Vec<u8>> {
        self.side
            .view_mut::<DiagramsView>()
            .and_then(DiagramsView::take_pending_write)
    }

    /// Whether a Canvas image's sixel picture moved or was removed since the last call: the screen must be repainted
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

    /// The side column is on screen and painted its view's body in this frame (see [`SidePanel::body_painted`]).
    fn side_body_shown(&self) -> bool {
        self.side_area.width > 0 && self.side.body_painted()
    }

    /// The Canvas tab and the Git tab are not drawn: their kitty images must leave the terminal too, as the browser's
    /// do. Called after the frame, so the deletes go out with it.
    pub(super) fn hide_side_images_unless_shown(&mut self) {
        let body = self.side_body_shown();
        let shown = |id: &str| body && self.side.current_id() == Some(id);
        let diagrams_drawn = shown("diagrams");
        let git_drawn = shown("git");
        if !diagrams_drawn && let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.hide_images();
        }
        if !git_drawn && let Some(git) = self.side.view_mut::<GitView>() {
            git.hide_graph_image();
        }
        let current = self.side.active_id().filter(|_| body);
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

    /// A click on a transcript placeholder: shows that diagram in the Canvas view.
    pub(super) fn show_diagram(&mut self, id: DiagramId) {
        if let Some(diagrams) = self.side.view_mut::<DiagramsView>() {
            diagrams.open(id);
        }
        // The user asked for this diagram: the panel expands to show it.
        self.side.set_collapsed(false);
        self.select_view("diagrams");
        self.save_side_layout();
    }

    /// Advances the side panel to `now`: a diagram the cache rendered for the first time opens in the Canvas view,
    /// and the Agents, Git and Files views and the panel move on. Each view's name with whether the screen must be
    /// drawn again for it.
    pub(super) fn tick_side(&mut self, now: Instant) -> [(&'static str, bool); 7] {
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
        let files_shown = self.view_shown("files");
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

    /// Each side view's next deadline with its name (see [`App::next_wake`]): the Agents, Git and Files views' next
    /// step or the panel's, or now when a diagram the transcript drew since the last tick waits to open its tab.
    pub(super) fn side_deadlines(&self, now: Instant) -> [(&'static str, Option<Instant>); 6] {
        if viewer::has_new() {
            return [
                ("diagrams", Some(now)),
                ("agents", None),
                ("jobs", None),
                ("views", None),
                ("git", None),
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
        let files = self
            .side
            .view::<FilesView>()
            .and_then(|f| f.next_deadline(now, self.view_shown("files")));
        [
            ("agents", agents),
            ("jobs", jobs),
            ("views", views),
            ("git", git),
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
        let used = self.side.handle_key(key);
        self.after_view_change(before);
        self.save_side_layout();
        self.drain_view_request(now);
        used
    }

    /// Does what the current view left for the app after a key or a mouse event ([`ViewRequest`](crate::panel::side::ViewRequest)): open the edit pane,
    /// put text in the prompt, copy to the clipboard.
    pub(super) fn drain_view_request(&mut self, now: Instant) {
        if let Some(request) = self.side.take_request() {
            self.apply_view_request(request, now);
        }
    }

    /// A left press while a view's box is on the screen (the Git tab's push box): it lies over the chat too, so the press is
    /// the box's wherever it lands. True when there was a box.
    pub(super) fn side_box_mouse(&mut self, m: MouseEvent) -> bool {
        self.side_area.width > 0
            && m.kind == MouseEventKind::Down(MouseButton::Left)
            && self.side.overlay_click(Position::new(m.column, m.row))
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
            self.side.press_at(None);
        }
        if self.side.shows_rail() {
            let outcome = self.rail_mouse(m, on_column);
            self.drain_view_request(now);
            return outcome;
        }
        if let Some(outcome) = self.view_drag_mouse(m, on_column, now) {
            return outcome;
        }
        if let Some(outcome) = self.side_body_mouse(m, area, on_column, on_divider, now) {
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

    /// The body's press feedback and click: a left press lights what is under it until the button goes up (the
    /// Settings tab, as path links do), a drag or a release clears it, and a release on the same cell is the click the
    /// view gets (see [`App::side_body_click`]). Returns `Some` when the event is the body's and is to stop here.
    fn side_body_mouse(
        &mut self,
        m: MouseEvent,
        area: Rect,
        on_column: bool,
        on_divider: bool,
        now: Instant,
    ) -> Option<SideMouse> {
        let on_body = on_column && !on_divider && m.row > area.y;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if on_body => {
                self.side.press_at(Some(Position::new(m.column, m.row)));
                Some(SideMouse::Ignored)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.side.press_at(None);
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.side.press_at(None);
                if on_body && self.panel_click() {
                    self.side_body_click(m, now);
                    return Some(SideMouse::Ignored);
                }
                None
            }
            _ => None,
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
                // A view may act on the release (a click that is no drag).
                self.drain_view_request(now);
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
        }
        self.drain_view_request(now);
    }

    /// A press on the side column's tab strip (the header in the expanded panel): the panel selects the tab, collapses,
    /// or does nothing beside the glyphs, and the app runs what the change needs. A click on a tab hands the column the
    /// keys, as `alt+1`..`alt+9` does.
    fn side_header_mouse(&mut self, m: MouseEvent) {
        self.selection = None;
        let before = self.side.current_id();
        self.side.handle_mouse(m);
        self.after_view_change(before);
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
            // A click on one of the rail's main-view icons is the tab strip's click: the main area switches, the column
            // stays as it is (collapsed, on its own tab, without the keys).
            if let MouseOutcome::MainView(index) = self.side.handle_mouse(m) {
                self.select_tab(index);
                return SideMouse::Used;
            }
            self.after_view_change(before);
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
