//! `/resume`: the sessions of this folder, of the whole machine, and of sesync, on tabs.
//!
//! The panel holds no file access and no sesync path. The host reads the sessions (this folder and every folder of
//! the machine) and the sesync rows and sends them as a [`ResumeData`] in answer to [`AppCommand::ResumeData`]; that is
//! what keeps the sesync reader (`spidair_sesync::sessions`, behind its `Source` trait) and the store out of the TUI.
//! Enter opens the selected session; on the sesync tab the host imports it first (see [`AppCommand::ResumeImport`]).
//! Ctrl+D asks once and then sends [`AppCommand::DeleteSession`]; the host's answer comes back as
//! [`UiRequest::ResumeDeleted`](crate::app::UiRequest::ResumeDeleted) and says why when it could not delete.
//! Ctrl+R renames the highlighted session inline and sends [`AppCommand::RenameSession`]; the answer comes back as
//! [`UiRequest::ResumeRenamed`](crate::app::UiRequest::ResumeRenamed).
//!
//! Keys: `tab`/`shift+tab` and `alt+1`/`alt+2`/`alt+3` switch tabs; typing filters (no `/` or key needed — the filter
//! is the panel's only text field); `j`/`k`, the arrows, `g`/`G` and page up/down move; the wheel scrolls; `esc` clears
//! the filter and then closes; `enter` opens. `j k g G` are the filter's letters once a filter is typed: the arrows
//! still move.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::resume_preview::{self, Header, PreviewBody, PreviewState};
use super::{Panel, PanelOutcome};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

/// How wide the panel must be for the preview beside the list, and the rows the preview asks for at least.
const PREVIEW_MIN_WIDTH: u16 = 90;
const PREVIEW_ROWS: u16 = 14;

/// The key line.
const HINT: &str = "tab switch · ↑↓ move · type filter · enter open · ctrl+r rename · ctrl+d delete · esc close";

/// The key line while a row's name is edited.
const RENAME_HINT: &str = "enter save · esc cancel";

/// `/import` without sesync on this machine: where its state was looked for, and what makes the tab appear.
pub const SESYNC_MISSING: &str = "sesync was not found on this machine (no ~/.local/share/sesync/state.json). \
     Install sesync and run its daemon; the sessions it mirrors then show on this panel's sesync tab.";

/// One spidair session, as the panel shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionRow {
    /// Session id.
    pub id: String,
    /// The transcript this row was read from: what Ctrl+D deletes. Two folders may hold the same id, so the id alone
    /// does not name a file.
    pub path: PathBuf,
    /// The folder the session ran in (the header's `cwd`).
    pub cwd: String,
    /// The first user message, cleaned and cut.
    pub title: String,
    /// Seconds since the session's file last changed.
    pub age_secs: u64,
    /// Message entries in the file.
    pub messages: u64,
    /// The model last used (empty when unknown).
    pub model: String,
    /// All tokens the session's messages used.
    pub tokens: u64,
}

/// One session sesync knows about, as the panel shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SesyncRow {
    /// The id sesync knows the conversation by.
    pub id: String,
    /// The machine the session belongs to.
    pub machine: String,
    /// The tool that owns it (`spidair`, `omp`, `claude`, `opencode`).
    pub tool: String,
    /// Its title.
    pub title: String,
    /// The folder it ran in (empty when sesync's copy does not say).
    pub folder: String,
    /// Seconds since sesync last saw it change.
    pub age_secs: u64,
    /// The file to import; `None` when this machine has none (`OpenCode`, or a copy sesync lost).
    pub path: Option<PathBuf>,
}

/// What the panel shows: the store's sessions, and sesync's when it is installed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeData {
    /// The folder of this run, for the first tab.
    pub folder: String,
    /// Every spidair session on this machine, newest first.
    pub sessions: Vec<SessionRow>,
    /// Every session sesync knows about, newest first; `None` when sesync is absent (the tab is hidden).
    pub sesync: Option<Vec<SesyncRow>>,
    /// Why the sessions could not be read, when they could not.
    pub error: Option<String>,
}

/// One tab of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The sessions of this folder.
    Folder,
    /// Every spidair session on this machine, under its folder.
    All,
    /// Every session sesync knows about.
    Sesync,
}

impl Tab {
    /// The tab's name in the strip.
    fn label(self) -> &'static str {
        match self {
            Self::Folder => "this folder",
            Self::All => "all spidair",
            Self::Sesync => "sesync",
        }
    }

    /// The tab's name when the strip is too narrow for [`Tab::label`].
    fn short(self) -> &'static str {
        match self {
            Self::Folder => "this",
            Self::All => "all",
            Self::Sesync => "sync",
        }
    }
}

/// How a line is drawn.
#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) text: Style,
    pub(super) muted: Style,
    pub(super) dim: Style,
    pub(super) accent: Style,
    pub(super) error: Style,
}

impl Look {
    /// The styles of `theme`; the default theme when there is none (the height pass).
    pub(super) fn of(theme: Option<&Theme>) -> Self {
        let style = |token: Token, fallback: Style| theme.map_or(fallback, |t| t.fg(token));
        Self {
            text: style(Token::Text, Style::new()),
            muted: style(Token::Muted, Style::new()),
            dim: style(Token::Dim, Style::new()),
            accent: style(Token::Accent, Style::new()),
            error: style(Token::Error, Style::new()),
        }
    }
}

/// One line of the body: a tab strip, a group header, a row or a note.
struct Item {
    line: Line<'static>,
    /// The row this line shows, counted in the tab's visible rows; `None` for a header or a note.
    row: Option<usize>,
}

/// A name being typed for a session row: the row's id and file, and the name so far.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rename {
    id: String,
    path: PathBuf,
    text: String,
}

/// A note under the list (no sessions, a failed delete).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Note {
    text: String,
    error: bool,
}

/// The `/resume` panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePanel {
    data: Option<ResumeData>,
    tab: Tab,
    filter: String,
    /// Index into the visible rows of the current tab.
    cursor: usize,
    /// The session a delete waits for: its id, the file the row names, and whether it is a sesync row (another tool's
    /// file) (`y` deletes, anything else cancels).
    confirm: Option<(String, PathBuf, bool)>,
    /// The name being typed for the highlighted row (Ctrl+R); every key is the edit's until Enter or Esc.
    rename: Option<Rename>,
    /// The preview of each transcript the panel has asked for (see [`ResumePanel::request_preview`]).
    previews: BTreeMap<PathBuf, PreviewState>,
    notice: Option<Note>,
    /// The rows the body had at the last render (page up/down).
    page: usize,
    /// Where the list was drawn at the last render, for a click on one of its rows.
    list_area: Rect,
    outcomes: VecDeque<PanelOutcome>,
    /// The tab `/import` asked for: taken when the host's data arrives (see [`ResumePanel::sesync`]).
    wanted: Option<Tab>,
    /// The rows one wheel event moves (`panel.wheelRows`); set by the host when the panel opens.
    wheel: Wheel,
}

impl ResumePanel {
    /// The panel over a store that is still being read: it asks the host for the sessions.
    pub fn new(filter: &str) -> Self {
        Self {
            filter: filter.to_owned(),
            outcomes: VecDeque::from([PanelOutcome::Send(AppCommand::ResumeData)]),
            ..Self::default()
        }
    }

    /// `/import`: the panel on its sesync tab once the sessions arrive, or a notice when sesync is not on this machine.
    pub fn sesync() -> Self {
        Self {
            wanted: Some(Tab::Sesync),
            ..Self::new("")
        }
    }

    /// The wheel steps of the panel's list (`panel.wheelRows`).
    pub fn set_wheel(&mut self, wheel: Wheel) {
        self.wheel = wheel;
    }

    /// A panel that already holds `data` (tests, and the host's first paint).
    pub fn with_data(data: ResumeData, filter: &str) -> Self {
        Self {
            data: Some(data),
            filter: filter.to_owned(),
            ..Self::default()
        }
    }

    /// Takes the host's sessions. The cursor stays on its row when it still exists.
    pub fn set_data(&mut self, data: ResumeData) {
        let selected = self.selected_id();
        self.data = Some(data);
        self.tab = self.tab.clamp_to(&self.tabs());
        self.cursor = selected
            .and_then(|id| self.row_index_of(&id))
            .unwrap_or(self.cursor)
            .min(self.rows_in(self.tab).saturating_sub(1));
        if let Some(tab) = self.wanted.take() {
            if self.tabs().contains(&tab) {
                self.tab = tab;
                self.cursor = 0;
            } else {
                self.notice = Some(Note {
                    text: SESYNC_MISSING.to_owned(),
                    error: true,
                });
            }
        }
    }

    /// The host's answer to a delete: the row goes, or the notice says why it stayed.
    pub fn set_deleted(&mut self, path: &std::path::Path, result: Result<(), String>) {
        match result {
            Ok(()) => {
                if let Some(data) = &mut self.data {
                    // The file that went, not every row with the same id: two folders may hold the same session id.
                    data.sessions.retain(|row| row.path != path);
                }
                if let Some(rows) = self.data.as_mut().and_then(|data| data.sesync.as_mut()) {
                    rows.retain(|row| row.path.as_deref() != Some(path));
                }
                self.notice = Some(Note {
                    text: "Deleted the session.".into(),
                    error: false,
                });
                self.cursor = self.cursor.min(self.rows_in(self.tab).saturating_sub(1));
            }
            Err(why) => {
                self.notice = Some(Note {
                    text: format!("Not deleted: {why}"),
                    error: true,
                });
            }
        }
    }

    /// The host's answer to a rename: the row shows the new name, or the notice says why it did not change.
    pub fn set_renamed(&mut self, path: &std::path::Path, name: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                if let Some(row) = self
                    .data
                    .as_mut()
                    .and_then(|data| data.sessions.iter_mut().find(|row| row.path == path))
                {
                    name.clone_into(&mut row.title);
                }
                self.notice = Some(Note {
                    text: "Renamed the session.".into(),
                    error: false,
                });
            }
            Err(why) => {
                self.notice = Some(Note {
                    text: format!("Not renamed: {why}"),
                    error: true,
                });
            }
        }
    }

    /// The host's answer to a preview request: the read's facts, or why it could not read them.
    pub fn set_preview(&mut self, path: &std::path::Path, result: Result<PreviewBody, String>) {
        let state = match result {
            Ok(body) => PreviewState::Ready(body),
            Err(why) => PreviewState::Failed(why),
        };
        self.previews.insert(path.to_path_buf(), state);
    }

    /// Asks the host for the highlighted row's preview unless it is read already (or failed). Called after every key,
    /// mouse event and host answer that can move the cursor. A request is queued only when no other outcome is, since
    /// the queue sends one command per key; the next key asks again when this one could not go out.
    pub fn request_preview(&mut self) {
        if !self.outcomes.is_empty() {
            return;
        }
        let Some((path, tool)) = self.selected_transcript() else {
            return;
        };
        if matches!(
            self.previews.get(&path),
            Some(PreviewState::Ready(_) | PreviewState::Failed(_))
        ) {
            return;
        }
        self.previews.insert(path.clone(), PreviewState::Loading);
        self.send(PanelOutcome::Send(AppCommand::ResumePreview { path, tool }));
    }

    /// The highlighted row's transcript, and the tool that wrote it (sesync rows only). `None` for a sesync row with no
    /// file here.
    fn selected_transcript(&self) -> Option<(PathBuf, Option<String>)> {
        if let Some(row) = self.selected_session() {
            return Some((row.path.clone(), None));
        }
        let row = self.selected_sesync()?;
        Some((row.path.clone()?, Some(row.tool.clone())))
    }

    /// The preview of the highlighted row (its state, `None` when not asked for) and its header: the row's own facts,
    /// with the read's model and times once they are in.
    fn preview_pane(&self) -> Option<(Option<&PreviewState>, Header)> {
        if let Some(row) = self.selected_session() {
            let state = self.previews.get(&row.path);
            let body = ready(state);
            let header = Header {
                folder: folder_name(&row.cwd),
                model: body.map_or_else(|| row.model.clone(), |b| text_or(&b.model, &row.model)),
                created: body.map_or_else(String::new, |b| b.created.clone()),
                updated: body.map_or_else(String::new, |b| b.updated.clone()),
                messages: Some(row.messages),
            };
            return Some((state, header));
        }
        let row = self.selected_sesync()?;
        let state = row.path.as_ref().and_then(|path| self.previews.get(path));
        let body = ready(state);
        let header = Header {
            folder: folder_name(&row.folder),
            model: body.map_or_else(String::new, |b| b.model.clone()),
            created: body.map_or_else(String::new, |b| b.created.clone()),
            updated: body.map_or_else(String::new, |b| b.updated.clone()),
            messages: body.and_then(|b| b.messages),
        };
        Some((state, header))
    }

    /// The sessions of the first two tabs (`None` before the host answered).
    pub fn data(&self) -> Option<&ResumeData> {
        self.data.as_ref()
    }

    /// The tab shown.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The filter typed.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The tab's rows, for tests.
    pub fn rows(&self) -> usize {
        self.rows_in(self.tab)
    }

    /// The note under the list (a failed delete, sesync not found), for tests.
    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|note| note.text.as_str())
    }

    /// The tabs: sesync's only when the host found sesync.
    fn tabs(&self) -> Vec<Tab> {
        let mut tabs = vec![Tab::Folder, Tab::All];
        if self.data.as_ref().is_some_and(|d| d.sesync.is_some()) {
            tabs.push(Tab::Sesync);
        }
        tabs
    }

    /// The sessions of `tab` after the filter, as (row of the data, folder).
    fn visible(&self, tab: Tab) -> Vec<Visible<'_>> {
        let Some(data) = &self.data else {
            return Vec::new();
        };
        let filter = self.filter.trim().to_lowercase();
        match tab {
            Tab::Folder => data
                .sessions
                .iter()
                .filter(|s| s.cwd == data.folder && matches(&filter, &[&s.title, &s.cwd, &s.id]))
                .map(Visible::Session)
                .collect(),
            Tab::All => by_folder(
                data.sessions
                    .iter()
                    .filter(|s| matches(&filter, &[&s.title, &s.cwd, &s.id])),
            ),
            Tab::Sesync => data
                .sesync
                .iter()
                .flatten()
                .filter(|s| matches(&filter, &[&s.title, &s.folder, &s.id, &s.machine, &s.tool]))
                .map(Visible::Sesync)
                .collect(),
        }
    }

    /// Rows the tab shows after the filter.
    fn rows_in(&self, tab: Tab) -> usize {
        self.visible(tab).len()
    }

    /// The selected row's id (spidair's, or sesync's).
    fn selected_id(&self) -> Option<String> {
        match self.visible(self.tab).get(self.cursor)? {
            Visible::Session(s) => Some(s.id.clone()),
            Visible::Sesync(s) => Some(s.id.clone()),
        }
    }

    /// The selected spidair row, when the tab is one of the store's.
    fn selected_session(&self) -> Option<&SessionRow> {
        match self.visible(self.tab).get(self.cursor)? {
            Visible::Session(s) => Some(s),
            Visible::Sesync(_) => None,
        }
    }

    /// The selected sesync row, on the sesync tab.
    fn selected_sesync(&self) -> Option<&SesyncRow> {
        match self.visible(self.tab).get(self.cursor)? {
            Visible::Sesync(s) => Some(s),
            Visible::Session(_) => None,
        }
    }

    /// The visible index of the row with `id`.
    fn row_index_of(&self, id: &str) -> Option<usize> {
        self.visible(self.tab).iter().position(|v| v.id() == id)
    }

    /// Moves the cursor by `delta` rows, clamped.
    fn move_by(&mut self, delta: isize) {
        let last = self.rows_in(self.tab).saturating_sub(1);
        let next = self.cursor.cast_signed() + delta;
        self.cursor = usize::try_from(next.max(0)).unwrap_or(0).min(last);
    }

    /// Switches to the next (`1`) or previous (`-1`) tab, wrapping.
    fn cycle_tab(&mut self, step: isize) {
        let tabs = self.tabs();
        if tabs.is_empty() {
            return;
        }
        let at = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
        let len = tabs.len().cast_signed();
        let next = (at.cast_signed() + step).rem_euclid(len);
        if let Some(tab) = usize::try_from(next).ok().and_then(|i| tabs.get(i)) {
            self.select_tab(*tab);
        }
    }

    /// Shows `tab` with the cursor on its first row.
    fn select_tab(&mut self, tab: Tab) {
        if self.tabs().contains(&tab) {
            self.tab = tab;
            self.cursor = 0;
            self.notice = None;
        }
    }

    /// Sends the command and keeps the panel as it is.
    fn send(&mut self, outcome: PanelOutcome) {
        self.outcomes.push_back(outcome);
    }

    /// Enter: open the selected session, or import a sesync one.
    fn open(&mut self) {
        if let Some(row) = self.selected_session() {
            self.send(PanelOutcome::SendAndClose(AppCommand::ResumeFile(row.path.clone())));
        } else if let Some(row) = self.selected_sesync() {
            match &row.path {
                Some(path) => self.send(PanelOutcome::SendAndClose(AppCommand::ResumeImport {
                    path: path.clone(),
                    tool: row.tool.clone(),
                })),
                None => {
                    self.notice = Some(Note {
                        text: not_importable(row),
                        error: true,
                    });
                }
            }
        }
    }

    /// Ctrl+R: starts the inline rename of the selected session, prefilled with its title. On the sesync tab the file
    /// is the other tool's, and nothing here can rename it: the panel says so.
    fn begin_rename(&mut self) {
        if self.tab == Tab::Sesync {
            self.notice = Some(Note {
                text: "Not renamed: sesync cannot rename the other tool's file.".into(),
                error: true,
            });
        } else if let Some(row) = self.selected_session() {
            self.rename = Some(Rename {
                id: row.id.clone(),
                path: row.path.clone(),
                text: row.title.clone(),
            });
        }
    }

    /// The keys of the rename: typing edits the name, Enter saves it, Esc cancels. An empty name is refused and the
    /// edit stays open.
    fn key_rename(&mut self, key: KeyEvent) {
        let Some(rename) = self.rename.as_mut() else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.rename = None,
            KeyCode::Enter => {
                if rename.text.trim().is_empty() {
                    self.notice = Some(Note {
                        text: "Not renamed: the name is empty.".into(),
                        error: true,
                    });
                } else {
                    let name = rename.text.trim().to_owned();
                    let command = AppCommand::RenameSession {
                        id: rename.id.clone(),
                        path: rename.path.clone(),
                        name,
                    };
                    self.rename = None;
                    self.send(PanelOutcome::Send(command));
                }
            }
            KeyCode::Backspace => {
                rename.text.pop();
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() => rename.text.push(c),
            _ => {}
        }
    }

    /// Ctrl+D: asks before deleting the selected session. On the sesync tab that is the other tool's own session file;
    /// a row with no file here (a peer's share) cannot be deleted from this machine.
    fn ask_delete(&mut self) {
        if self.tab == Tab::Sesync {
            let Some(row) = self.selected_sesync() else {
                return;
            };
            match &row.path {
                Some(path) => self.confirm = Some((row.id.clone(), path.clone(), true)),
                None => {
                    self.notice = Some(Note {
                        text: format!(
                            "{} keeps this session on another machine: delete it there.",
                            row.machine
                        ),
                        error: true,
                    });
                }
            }
        } else if let Some(row) = self.selected_session() {
            self.confirm = Some((row.id.clone(), row.path.clone(), false));
        }
    }

    /// The answer to the delete question (`y/N`): `y` deletes, anything else cancels, Enter included.
    fn answer_delete(&mut self, yes: bool) {
        if let Some((id, path, sesync)) = self.confirm.take().filter(|_| yes) {
            let command = if sesync {
                AppCommand::DeleteSesyncSession { path }
            } else {
                AppCommand::DeleteSession { id, path }
            };
            self.send(PanelOutcome::Send(command));
        }
        self.notice = None;
    }

    /// The body's lines at `width`: the tab strip (or the delete question), then the tab's rows (or its notes).
    fn items(&self, width: usize, theme: Option<&Theme>) -> Vec<Item> {
        let look = Look::of(theme);
        let mut items = vec![self.head_line(width, &look)];
        if self.data.is_none() {
            items.push(note("Reading the sessions...", &look.muted));
            return items;
        }
        if let Some(message) = &self.notice {
            let style = if message.error { look.error } else { look.muted };
            items.push(note(&format!(" {}", message.text), &style));
        }
        match self.tab {
            Tab::Folder | Tab::All => self.session_items(&mut items, width, &look),
            Tab::Sesync => self.sesync_items(&mut items, width, &look),
        }
        if items.len() == 1 {
            items.push(note(&self.empty(), &look.muted));
        }
        items
    }

    /// The strip's line, or the delete question while one is asked.
    fn head_line(&self, width: usize, look: &Look) -> Item {
        if let Some((id, _, sesync)) = &self.confirm {
            return self.question(id, *sesync, look);
        }
        let tabs = self.tabs();
        let counts: Vec<usize> = tabs.iter().map(|tab| self.rows_in(*tab)).collect();
        let full = strip_line(&tabs, self.tab, &counts, false, look);
        let line = if full.width() <= width {
            full
        } else {
            strip_line(&tabs, self.tab, &counts, true, look)
        };
        Item { line, row: None }
    }

    /// What the list says when it has no line: the read's error, or that nothing matches.
    fn empty(&self) -> String {
        if let Some(error) = self.data.as_ref().and_then(|d| d.error.as_deref()) {
            return format!(" {error}");
        }
        let text = if self.filter.is_empty() {
            "No sessions."
        } else {
            "No session matches."
        };
        format!(" {text}")
    }

    /// The delete question, over the tab strip: `y` or Enter deletes the selected session.
    fn question(&self, id: &str, sesync: bool, look: &Look) -> Item {
        let (ask, title) = if sesync {
            let row = self.selected_sesync().filter(|s| s.id == id);
            (
                format!(
                    " Delete this {} session file? y/N",
                    row.map_or("sesync", |s| s.tool.as_str())
                ),
                row.map_or_else(String::new, |s| format!(" {}", cut(&s.title, 40))),
            )
        } else {
            let title = self
                .selected_session()
                .filter(|s| s.id == id)
                .map_or_else(String::new, |s| format!(" {}", cut(&s.title, 40)));
            (" Delete this session? y/N".to_owned(), title)
        };
        Item {
            line: Line::from(vec![Span::styled(ask, look.error), Span::styled(title, look.muted)]),
            row: None,
        }
    }

    /// The store's rows: the folder tab flat, the machine tab under a header per folder.
    fn session_items(&self, items: &mut Vec<Item>, width: usize, look: &Look) {
        let visible = self.visible(self.tab);
        let mut folder = String::new();
        let mut index = 0;
        for row in &visible {
            let Visible::Session(session) = row else {
                continue;
            };
            if self.tab == Tab::All && session.cwd != folder {
                folder.clone_from(&session.cwd);
                let count = visible
                    .iter()
                    .filter(|v| matches!(v, Visible::Session(s) if s.cwd == folder))
                    .count();
                items.push(Item {
                    line: Line::from(vec![
                        Span::styled(format!(" {}", folder_name(&folder)), look.muted),
                        Span::styled(format!("  {count}"), look.dim),
                    ]),
                    row: None,
                });
            }
            let selected = index == self.cursor;
            let title = self
                .rename
                .as_ref()
                .filter(|r| r.path == session.path)
                .map_or_else(|| session.title.clone(), |r| format!("{}▏", r.text));
            items.push(Item {
                line: session_line(session, &title, selected, width, look),
                row: Some(index),
            });
            index += 1;
        }
    }

    /// sesync's rows, flat: machine and tool are the dim columns on the right.
    fn sesync_items(&self, items: &mut Vec<Item>, width: usize, look: &Look) {
        for (index, row) in self.visible(Tab::Sesync).iter().enumerate() {
            let Visible::Sesync(session) = row else {
                continue;
            };
            items.push(Item {
                line: sesync_line(session, index == self.cursor, width, look),
                row: Some(index),
            });
        }
    }

    /// The preview beside the list: a divider column, then the highlighted row's preview in the rest of the width.
    fn render_preview(&self, area: Rect, list: u16, buf: &mut Buffer, theme: &Theme) {
        let look = Look::of(Some(theme));
        let divider = area.x + list;
        for y in area.y..area.y + area.height {
            buf.set_string(divider, y, "│", look.dim);
        }
        let Some((state, header)) = self.preview_pane() else {
            return;
        };
        let x = divider + 1;
        let width = area.width.saturating_sub(list + 1);
        let lines = resume_preview::lines(state, &header, usize::from(width), usize::from(area.height), &look);
        for (i, line) in lines.iter().enumerate() {
            let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
            buf.set_line(x, y, line, width);
        }
    }

    /// The line the cursor is on, counted in the body's lines.
    fn cursor_line(&self, items: &[Item]) -> usize {
        items.iter().position(|i| i.row == Some(self.cursor)).unwrap_or(0)
    }

    /// One key, once the delete question is out of the way.
    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let page = self.page.max(1).cast_signed();
        match key.code {
            // Every row again, with the cursor still on its session: Enter after Esc opens what was highlighted.
            KeyCode::Esc if !self.filter.is_empty() => {
                let id = self.selected_id();
                self.filter.clear();
                let ids = self.visible(self.tab);
                let at = ids.iter().position(|row| {
                    let found = match row {
                        Visible::Session(s) => &s.id,
                        Visible::Sesync(s) => &s.id,
                    };
                    Some(found) == id.as_ref()
                });
                self.cursor = at.unwrap_or(0);
            }
            KeyCode::Esc => self.send(PanelOutcome::Close),
            KeyCode::Tab => self.cycle_tab(1),
            KeyCode::BackTab => self.cycle_tab(-1),
            KeyCode::Char(c) if alt && !ctrl && matches!(c, '1'..='3') => {
                let i = usize::try_from(c.to_digit(10).unwrap_or(1)).unwrap_or(1) - 1;
                if let Some(tab) = self.tabs().get(i) {
                    self.select_tab(*tab);
                }
            }
            KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'r') => self.begin_rename(),
            KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'d') => self.ask_delete(),
            KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'u') => {
                self.filter.clear();
                self.cursor = 0;
            }
            KeyCode::Enter => self.open(),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.move_by(self.rows_in(self.tab).cast_signed()),
            KeyCode::Backspace => {
                self.filter.pop();
                self.cursor = 0;
            }
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => self.typed(c),
            _ => {}
        }
    }

    /// A printable key: it starts (or extends) the filter, except the movement letters while no filter is typed.
    fn typed(&mut self, c: char) {
        if self.filter.is_empty() {
            match c {
                'j' => return self.move_by(1),
                'k' => return self.move_by(-1),
                'g' => return self.cursor = 0,
                'G' => return self.move_by(self.rows_in(self.tab).cast_signed()),
                _ => {}
            }
        }
        self.filter.push(c);
        self.cursor = 0;
    }

    /// A click on a row's line selects it (the tab strip and the notes are not rows).
    fn click(&mut self, row: u16) {
        let items = self.items(0, None);
        let start = window_start(self.cursor_line(&items), items.len(), self.page.max(1));
        let at = start + usize::from(row);
        if let Some(index) = items.get(at).and_then(|i| i.row) {
            self.cursor = index;
        }
    }
}
impl Default for ResumePanel {
    fn default() -> Self {
        Self {
            data: None,
            tab: Tab::Folder,
            filter: String::new(),
            cursor: 0,
            confirm: None,
            rename: None,
            previews: BTreeMap::new(),
            notice: None,
            page: 0,
            list_area: Rect::default(),
            outcomes: VecDeque::new(),
            wanted: None,
            wheel: Wheel::default(),
        }
    }
}

/// A row of the current tab, borrowed from the data.
enum Visible<'a> {
    Session(&'a SessionRow),
    Sesync(&'a SesyncRow),
}

impl Visible<'_> {
    /// The row's id.
    fn id(&self) -> &str {
        match self {
            Self::Session(s) => &s.id,
            Self::Sesync(s) => &s.id,
        }
    }
}

impl Tab {
    /// `self`, or the closest tab that exists (sesync's goes away when the host finds no sesync).
    fn clamp_to(self, tabs: &[Tab]) -> Tab {
        if tabs.contains(&self) {
            return self;
        }
        tabs.last().copied().unwrap_or(Tab::Folder)
    }
}

/// The rows a tab holds before the filter.
fn total_in(data: Option<&ResumeData>, tab: Tab) -> usize {
    let Some(data) = data else {
        return 0;
    };
    match tab {
        Tab::Folder => data.sessions.iter().filter(|s| s.cwd == data.folder).count(),
        Tab::All => data.sessions.len(),
        Tab::Sesync => data.sesync.as_ref().map_or(0, Vec::len),
    }
}

/// The filter matches when it is empty or one of `fields` contains it (case-insensitive).
fn matches(filter: &str, fields: &[&str]) -> bool {
    filter.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(filter))
}

/// Why a sesync row cannot be imported.
fn not_importable(row: &SesyncRow) -> String {
    if row.tool == "opencode" {
        return "OpenCode keeps this session in its database: pick it from OpenCode with /import.".into();
    }
    format!("sesync has no copy of this session on this machine ({}).", row.machine)
}

/// The tab strip: each tab with its count, the active one in the accent. `short` uses the narrow names
/// (`this 3 · all 5 · sync 3`).
fn strip_line(tabs: &[Tab], active: Tab, counts: &[usize], short: bool, look: &Look) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, tab) in tabs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", look.dim));
        }
        let style = if *tab == active { look.accent } else { look.muted };
        let name = if short { tab.short() } else { tab.label() };
        let number = if short { String::new() } else { format!("{} ", i + 1) };
        let count = counts.get(i).copied().unwrap_or(0);
        spans.push(Span::styled(format!("{number}{name}"), style));
        spans.push(Span::styled(format!(" {count}"), look.dim));
    }
    Line::from(spans)
}

/// A one-colour line under the strip.
fn note(text: &str, style: &Style) -> Item {
    Item {
        line: Line::from(Span::styled(text.to_owned(), *style)),
        row: None,
    }
}

/// The folder as a header: the home directory shortened to `~`.
fn folder_name(folder: &str) -> String {
    if folder.is_empty() {
        return "(no folder)".into();
    }
    std::env::var("HOME")
        .ok()
        .and_then(|home| in_home(folder, &home))
        .unwrap_or_else(|| folder.to_owned())
}

/// `folder` with `home` shortened to `~`; `None` when it is not `home` or a folder in it (`/home/me2` is not in `/home/me`), and
/// without a home.
fn in_home(folder: &str, home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    let rest = folder.strip_prefix(home.trim_end_matches(['/', '\\']))?;
    (rest.is_empty() || rest.starts_with(['/', '\\'])).then(|| format!("~{rest}"))
}

/// A session's line: cursor, title, then the age, the message count, the model and the tokens as far as they fit.
fn session_line(row: &SessionRow, title: &str, selected: bool, width: usize, look: &Look) -> Line<'static> {
    let right = columns(
        width,
        &[
            age(row.age_secs),
            format!("{} msg", row.messages),
            row.model.clone(),
            tokens(row.tokens),
        ],
    );
    row_line(title, selected, width, right, look)
}

/// A sesync row's line: cursor, title, then the machine and the tool as far as they fit.
fn sesync_line(row: &SesyncRow, selected: bool, width: usize, look: &Look) -> Line<'static> {
    let right = columns(width, &[row.machine.clone(), row.tool.clone(), age(row.age_secs)]);
    row_line(&row.title, selected, width, right, look)
}

/// One row: the cursor and the title on the left (cut to what the columns leave), the columns on the right.
fn row_line(title: &str, selected: bool, width: usize, right: Option<String>, look: &Look) -> Line<'static> {
    let used = right.as_ref().map_or(0, |r| r.width() + 2);
    let marker = if selected { "› " } else { "  " };
    let room = width.saturating_sub(used + marker.width());
    let text = cut(title, room.max(1));
    let mut spans = vec![
        Span::styled(marker.to_owned(), look.dim),
        Span::styled(text, if selected { look.accent } else { look.text }),
    ];
    if let Some(right) = right {
        spans.push(Span::styled(right, look.dim));
    }
    Line::from(spans)
}

/// The columns that fit `width` with at least [`MIN_TITLE`] columns for the title: from the left, `two spaces` each.
fn columns(width: usize, wanted: &[String]) -> Option<String> {
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    for column in wanted.iter().filter(|c| !c.is_empty()) {
        let add = column.width() + 2;
        if width < used + add + MIN_TITLE {
            break;
        }
        used += add;
        kept.push(column);
    }
    (!kept.is_empty()).then(|| format!("  {}", kept.join("  ")))
}

/// Columns the title keeps even when the terminal is narrow.
const MIN_TITLE: usize = 8;

/// `text` cut to `width` columns (an ellipsis when it does not fit).
pub(super) fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    format!("{}…", crate::text::prefix_within(text, width - 1))
}

/// A relative age: `3m`, `2h`, `4d` (and `now` under a minute).
fn age(secs: u64) -> String {
    match secs {
        0..=59 => "now".into(),
        60..=3_599 => format!("{}m", secs / 60),
        3_600..=86_399 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// A token total in the footer's units: `950`, `12k`, `1.2M`.
fn tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", n / 1_000),
        _ => {
            let tenths = n / 100_000;
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    }
}

impl Component for ResumePanel {
    fn height(&mut self, width: u16) -> u16 {
        let list = list_width(width);
        let lines = u16::try_from(self.items(usize::from(list), None).len()).unwrap_or(u16::MAX);
        if list < width { lines.max(PREVIEW_ROWS) } else { lines }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let list = list_width(area.width);
        let items = self.items(usize::from(list), Some(theme));
        let rows = usize::from(area.height);
        self.page = rows;
        self.list_area = Rect::new(area.x, area.y, list, area.height);
        let start = window_start(self.cursor_line(&items), items.len(), rows);
        for (i, item) in items.iter().skip(start).take(rows).enumerate() {
            let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
            buf.set_line(area.x, y, &item.line, list);
        }
        if list < area.width {
            self.render_preview(area, list, buf, theme);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        if self.confirm.is_some() {
            // A chord (Ctrl+Y) is the editor's key, not an answer.
            let chord = key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT);
            let yes = !chord && matches!(key.code, KeyCode::Char('y' | 'Y'));
            self.answer_delete(yes);
            return Handled::Consumed;
        }
        if self.rename.is_some() {
            self.key_rename(key);
            return Handled::Consumed;
        }
        self.notice = None;
        self.key(key);
        self.request_preview();
        Handled::Consumed
    }

    /// The paste goes to the field that has the keys: the new name, else the filter. The delete question takes none.
    fn handle_paste(&mut self, text: &str) -> Handled {
        if self.confirm.is_some() {
            return Handled::Ignored;
        }
        let line = crate::text::one_line(text);
        if let Some(rename) = self.rename.as_mut() {
            rename.text.push_str(&line);
            return Handled::Consumed;
        }
        self.notice = None;
        self.filter.push_str(&line);
        self.cursor = 0;
        self.request_preview();
        Handled::Consumed
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        // The delete question names its row: the cursor stays on it until the answer.
        if self.confirm.is_some() {
            return Handled::Consumed;
        }
        let on_list = self.list_area.contains(Position::new(event.column, event.row));
        match event.kind {
            MouseEventKind::ScrollDown => self.move_by(isize::from(self.wheel.rows)),
            MouseEventKind::ScrollUp => self.move_by(-isize::from(self.wheel.rows)),
            MouseEventKind::Down(MouseButton::Left) if on_list => self.click(event.row - self.list_area.y),
            _ => {}
        }
        self.request_preview();
        Handled::Consumed
    }
}

impl Panel for ResumePanel {
    fn title(&self) -> String {
        "Resume".into()
    }

    fn title_right(&self) -> String {
        let shown = self.rows_in(self.tab);
        format!("{shown} of {}", total_in(self.data.as_ref(), self.tab))
    }

    fn title_filter(&self) -> Option<String> {
        Some(self.filter.clone())
    }

    fn hint(&self) -> String {
        if self.confirm.is_some() {
            return "y delete · n cancel".into();
        }
        if self.rename.is_some() {
            return RENAME_HINT.into();
        }
        HINT.into()
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcomes.pop_front()
    }
}

/// The list's width: the panel's width when it is too narrow for a preview, else 45% of it (the rest is the preview's).
fn list_width(width: u16) -> u16 {
    if width < PREVIEW_MIN_WIDTH {
        return width;
    }
    u16::try_from(u32::from(width) * 45 / 100).unwrap_or(width)
}

/// The read's text when it has one, else `fallback`.
fn text_or(read: &str, fallback: &str) -> String {
    if read.is_empty() { fallback } else { read }.to_owned()
}

/// The read of a preview, when the host has answered.
fn ready(state: Option<&PreviewState>) -> Option<&PreviewBody> {
    match state? {
        PreviewState::Ready(body) => Some(body),
        PreviewState::Loading | PreviewState::Failed(_) => None,
    }
}

/// First line of a window of `size` lines that keeps `cursor` visible.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    if total <= size {
        return 0;
    }
    let start = cursor.cast_signed() - (size / 2).cast_signed();
    let last = (total - size).cast_signed();
    usize::try_from(start.min(last).max(0)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::in_home;

    #[test]
    fn only_the_home_folder_and_what_is_in_it_is_shortened() {
        assert_eq!(in_home("/home/me/proj", "/home/me").as_deref(), Some("~/proj"));
        assert_eq!(in_home("/home/me", "/home/me/").as_deref(), Some("~"));
        assert_eq!(in_home("/home/me2/proj", "/home/me"), None, "another user's folder");
        assert_eq!(in_home("/work/proj", ""), None, "no home");
        assert_eq!(in_home(r"C:\Users\me\proj", r"C:\Users\me").as_deref(), Some(r"~\proj"));
    }
}

/// The sessions of the All tab: each folder once, under one header, the folders in the order of their newest session.
fn by_folder<'a>(sessions: impl Iterator<Item = &'a SessionRow>) -> Vec<Visible<'a>> {
    let mut shown: Vec<&SessionRow> = sessions.collect();
    let mut folders: Vec<&str> = Vec::new();
    for session in &shown {
        if !folders.contains(&session.cwd.as_str()) {
            folders.push(&session.cwd);
        }
    }
    shown.sort_by_key(|s| folders.iter().position(|folder| *folder == s.cwd));
    shown.into_iter().map(Visible::Session).collect()
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A session title cut fits its width, and the columns of the title line fit theirs, for any text.
        #[test]
        fn title_cut_and_columns_fit(text in hostile_text(), width in 0usize..80, other in hostile_text()) {
            prop_assert!(UnicodeWidthStr::width(cut(&text, width).as_str()) <= width);
            if let Some(line) = columns(width, &[text, other]) {
                prop_assert!(UnicodeWidthStr::width(line.as_str()) <= width);
            }
        }

    }
}
