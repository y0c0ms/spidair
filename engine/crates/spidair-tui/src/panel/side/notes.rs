//! The Notes tab of the side panel: many notes, one markdown file each under `<cwd>/.spidair/notes/`, most recently
//! edited first.
//!
//! **The modeline.** The absolute path of the notes folder sits in a row under the header, always on screen, so the
//! agent can be pointed at the folder itself; under the home directory it is shown with `~`.
//!
//! **The list.** Two rows per note: a one-cell state glyph (open, complete, or being renamed), the title in bold and
//! the age of its last write with the checked/total count dim at the right (`3m 2/5`), and under it, dim, the list's
//! hint — the first item that is still open ([`crate::panel::notes::format::hint`]). A note whose boxes are all checked
//! recedes: its glyph, title and count go dim, and it has no hint. The selected note has the selection background on
//! both rows and an accent bar in its gutter. Under [`HINT_MIN`] columns a note is one row — glyph, title, age — and the
//! hint and the count drop; the glyph and the title never do.
//!
//! **The sections.** Unfiltered, the notes are grouped by the age of their last write under one muted label each:
//! `today` (the same local calendar day), `this week` (up to seven days back) and `older`. The labels are rows of the
//! list — they scroll with their notes and cost one row per non-empty group — but they are never selectable: the
//! selection is an index into the notes, so `j`/`k`, the arrows, the wheel and a click step over them. A filter
//! flattens the list into one group with no labels, and the header says `1/3 notes` instead: a search result grouped
//! by age would say something about the note, not about the match.
//!
//! **The `+` row.** It sits at the very top of the list, above the first label, and is clickable; `k` (or `↑`, or `g`)
//! from the first note focuses it, `j`/`↓` returns to the first note, and `enter` on it opens the new-note row. `n` and
//! ctrl+n keep working from anywhere.
//!
//! **The keys** (focused): `j`/`k` and `↑`/`↓` move a note, `g`/`G` go to the ends, the wheel moves three notes,
//! `enter` opens the selected note in the main area's edit pane (a [`ViewRequest::OpenNote`] the app performs; the
//! side tab stays on Notes). It does so whether or not the pane already shows a file: the app's key routing lets the
//! tab's `enter` past the pane, and a buffer with unsaved edits asks first (`Discard the changes to <file> and open
//! <note>?`). `n` asks for a new note's title in the row at the foot, `r` renames the selected note
//! there, `d` deletes it after ONE confirmation (the first `d` arms it and the second moves the file into
//! `.spidair/notes/.trash/`; the armed row shows `d again` where its age was), `/` filters the list by title as it is
//! typed, and `esc` drops an armed delete, a filter, or the `+` row's focus.
//!
//! **Saving and scanning** are the store's ([`crate::panel::notes::store`]): every create, rename, delete and scan
//! runs on the store's own thread and lands on its channel; [`NotesView::tick`] drains it and
//! [`NotesView::next_deadline`] asks for the next scan. The edit pane's `ctrl+s` on a note shows here within a scan,
//! without a key. The legacy `<cwd>/.spidair/notes.md` is imported once by the store and the tab says so once, in the
//! first hint row.

use std::any::Any;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

mod render;

use self::render::{Paint, Right, Section, draw_hint, draw_note, draw_plus, draw_section, note_rows, render_empty};
use super::{RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::editor::{Area, AreaStyle, KeyOutcome};
use crate::panel::notes::store::{self, Note, Store};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::Token;

/// Columns under which a note is one row: the glyph, the title and the age stay, the hint and the count drop.
const HINT_MIN: u16 = 36;
/// The hint is indented under the title, past the bar and the glyph.
const HINT_INDENT: &str = "   ";
/// The row at the top of the list: click it (or press `n`, or ctrl+n anywhere) to start a note.
const PLUS_ROW: &str = "+ new note";
/// The dim keys rows at the foot of the list.
const HINTS: [&str; 2] = [
    "n new · enter open · d delete · r rename",
    "/ filter · j/k move · g/G ends",
];
/// The dim keys row under an input row.
const INPUT_HINTS: &str = "enter save · esc cancel";
/// The label over the title row: a new note, or the selected one renamed.
const NEW_LABEL: &str = "new note:";
const RENAME_LABEL: &str = "rename note:";
const FILTER_LABEL: &str = "filter:";
/// The empty state: the `+` is above it, and this is the one inviting line under it.
const EMPTY: &str = "no notes yet · n starts one";
/// What a filtered list says when nothing matches.
const NO_MATCH: &str = "no note matches the filter";
/// What the selected row says at its right edge while `d` has armed the delete.
const CONFIRM_HINT: &str = "d again";

/// The Notes tab. See the [module docs](self).
pub struct NotesView {
    /// The notes folder, its notes and the background jobs that scan and change it.
    store: Store,
    /// The home directory, shown as `~` in the modeline; `None` when it is unknown.
    home: Option<PathBuf>,
    /// The selected note, by its place in the filtered list.
    selected: usize,
    /// The path of the selected note, so a rescan that reorders the list keeps the operator's place.
    selected_path: Option<PathBuf>,
    /// The title filter, empty for every note.
    filter: String,
    /// The row at the foot: a new title, a rename, or the filter being typed.
    input: Option<Input>,
    /// The path `d` armed for deletion; the next `d` moves it to the trash.
    confirm: Option<PathBuf>,
    /// The glyph set of the row's state (the app's icon mode).
    icons: IconMode,
    /// The `+` row has the focus: `k` (or the wheel, or `g`) from the first note puts it there.
    plus_focused: bool,
    /// First visible row of the list.
    scroll: usize,
    /// The list must show the selection at the next render (set by moves, not by wheel scrolls).
    follow: bool,
    /// The notes of the last render, top to bottom: one entry per row, with whether it is the hint row.
    rows: Vec<Row>,
    /// The first row of the notes at the last render (the modeline, its rule and the `+` row come before it).
    list_top: u16,
    /// The `+ new note` row at the top of the list, as the last render drew it.
    plus_row: Option<Rect>,
    /// The one-time legacy import message, until the operator presses a key.
    notice: Option<String>,
    /// What the last key asked the app to do (the edit pane), taken by the app.
    request: Option<ViewRequest>,
    /// The note the last left click landed on, and when: a second click on it within [`DOUBLE_CLICK`] opens it.
    last_click: Option<(usize, Instant)>,
    /// The files whose edit pane holds unsaved text, as of the last key: renaming one would leave two notes.
    unsaved: Vec<PathBuf>,
    /// The note a rename in flight started from.
    renaming: Option<PathBuf>,
}

/// The longest gap between the two clicks of a double click on a note (the usual desktop default).
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// One drawn row of the list: a section's muted label, or one of a note's rows. The labels are rows too — the list
/// scrolls as one — but they are not selectable: [`Row::note`] is `None` for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The `today` / `this week` / `older` label over its notes.
    Header(Section),
    /// A note's title row, or on a wide list the dim hint row under it.
    Note {
        /// Index of the note in the store.
        note: usize,
        /// The dim hint row under the title.
        hint: bool,
    },
}

impl Row {
    /// The note this row belongs to, `None` for a section label.
    fn note(self) -> Option<usize> {
        match self {
            Row::Header(_) => None,
            Row::Note { note, .. } => Some(note),
        }
    }

    /// This row is a note's dim hint row.
    fn is_hint(self) -> bool {
        matches!(self, Row::Note { hint: true, .. })
    }
}

/// What one drawn row needs from the view: whether it is the selected note's, and whether the list is wide enough for
/// the hint line and the count.
#[derive(Debug, Clone, Copy)]
struct RowPaint {
    /// This row belongs to the selected note.
    selected: bool,
    /// The list is wide enough for the hint and the count.
    wide: bool,
}

/// The row at the foot of the tab: the buffer, and what it is for.
struct Input {
    /// The buffer the row edits through.
    area: Area,
    /// A new note's title, the selected note's rename, or the filter.
    kind: Kind,
}

/// What the input row is editing.
enum Kind {
    /// A new note: its title.
    New,
    /// The note at this path, retitled.
    Rename(PathBuf),
    /// The list's title filter.
    Filter,
}

/// Where the last render put the parts of the body.
#[derive(Debug, Clone, Copy, Default)]
struct Layout {
    /// The row holding the folder's path.
    modeline: Rect,
    /// The rule under it.
    rule: Rect,
    /// The list (or the empty state).
    list: Rect,
    /// The label over the input row, while one is open.
    label: Option<Rect>,
    /// The input row, while one is open.
    input: Option<Rect>,
    /// The dim key rows at the foot.
    hints: Rect,
}

impl Default for NotesView {
    /// A view with no folder: nothing is read until [`NotesView::set_cwd`].
    fn default() -> Self {
        Self::new()
    }
}

impl NotesView {
    /// An empty view: no folder, no notes, nothing read yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            store: Store::new(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            selected: 0,
            selected_path: None,
            filter: String::new(),
            input: None,
            confirm: None,
            icons: IconMode::Unicode,
            plus_focused: false,
            scroll: 0,
            follow: false,
            rows: Vec::new(),
            list_top: 0,
            plus_row: None,
            notice: None,
            request: None,
            last_click: None,
            unsaved: Vec::new(),
            renaming: None,
        }
    }

    /// The session's folder, whose `.spidair/notes/` the tab shows and writes. The folder is scanned on a background
    /// thread; nothing is written until the operator asks.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the app hands the session folder over by value; the view keeps none of it"
    )]
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.set_dir(store::notes_dir(&cwd));
    }

    /// Points the tab at a notes folder directly (the review example's `--notes`); its legacy file is
    /// `<folder>/../notes.md`.
    pub fn set_dir(&mut self, dir: PathBuf) {
        self.store.set_dir(dir);
        self.store.load();
        self.reset();
    }

    /// Clears the selection and the rows that belonged to the old folder.
    fn reset(&mut self) {
        self.selected = 0;
        self.selected_path = None;
        self.filter.clear();
        self.scroll = 0;
        self.follow = false;
        self.input = None;
        self.confirm = None;
        self.plus_focused = false;
        self.notice = None;
    }

    /// Sets the glyph set of the row's state glyphs (the app's icon mode).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// Opens the new-note row at the foot of the tab, as `n` does; false when the tab has no folder to write into.
    /// The app's ctrl+n and the `+` row use this, so a note starts wherever the operator is.
    pub fn new_note(&mut self) -> bool {
        if self.store.dir().is_none() {
            return false;
        }
        if self.input.is_none() {
            self.open_input(Kind::New);
        }
        self.plus_focused = false;
        true
    }

    /// The files with unsaved text in an edit pane.
    pub fn set_unsaved(&mut self, unsaved: Vec<PathBuf>) {
        self.unsaved = unsaved;
    }

    /// Re-reads the folder now (on a background thread), whether or not its stamp moved.
    pub fn refresh(&mut self) {
        self.store.load();
    }

    /// Advances the view to `now` (the replies of the background jobs and, while shown, the next scan). True when the
    /// screen must be drawn again; a hidden view draws nothing, so a change it reads then is drawn when it is shown.
    pub fn tick(&mut self, now: Instant, shown: bool) -> bool {
        let mut redraw = self.store.tick(now, shown);
        if let Some(notice) = self.store.take_notice() {
            self.notice = Some(notice);
            redraw = true;
        }
        let before = self.selected;
        self.reconcile();
        shown && (redraw || (self.selected != before))
    }

    /// When the view next wants a tick at `now`: the next scan while the tab is shown and has a folder.
    pub fn next_deadline(&self, now: Instant, shown: bool) -> Option<Instant> {
        self.store.next_deadline(now, shown)
    }

    /// How many notes the tab holds.
    #[must_use]
    pub fn count(&self) -> usize {
        self.store.count()
    }

    /// The notes folder, `None` before the folder is known.
    #[must_use]
    pub fn path(&self) -> Option<&std::path::Path> {
        self.store.dir()
    }

    /// The path as the modeline shows it: under the home directory, with `~`.
    fn display_path(&self) -> String {
        let Some(path) = self.store.dir() else {
            return String::new();
        };
        match self.home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
            Some(rest) => format!("~/{}", rest.display()),
            None => path.display().to_string(),
        }
    }

    /// The places in the store of the notes the filter lets through, in the store's order.
    fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.store
            .notes()
            .iter()
            .enumerate()
            .filter(|(_, note)| needle.is_empty() || note.title.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect()
    }

    /// The note the operator has selected, if there is one.
    fn selected_note(&self) -> Option<&Note> {
        let visible = self.visible();
        visible
            .get(self.selected)
            .and_then(|index| self.store.notes().get(*index))
    }

    /// The number of notes the filter lets through.
    fn visible_count(&self) -> usize {
        self.visible().len()
    }

    /// Puts the selection back on the note it was on after a rescan, and inside the list.
    fn reconcile(&mut self) {
        // The note that was just created or renamed is the selected one, whatever its file is called.
        if let Some(path) = self.store.take_written() {
            if let Some(from) = self.renaming.take()
                && let Some(note) = self.store.notes().iter().find(|note| note.path == path)
            {
                let (to, title) = (path.clone(), note.title.clone());
                self.request = Some(ViewRequest::NoteRenamed { from, to, title });
            }
            self.selected_path = Some(path);
            self.follow = true;
        }
        let visible = self.visible();
        if let Some(path) = &self.selected_path
            && let Some(at) = visible
                .iter()
                .position(|index| &self.store.notes()[*index].path == path)
        {
            self.selected = at;
        }
        self.selected = self.selected.min(visible.len().saturating_sub(1));
        self.selected_path = visible
            .get(self.selected)
            .map(|index| self.store.notes()[*index].path.clone());
    }

    /// Selects the first note the filter lets through, and remembers it: the next rescan would otherwise put the
    /// selection back on the note it was on.
    fn select_first(&mut self) {
        self.selected = 0;
        self.follow = true;
        self.remember_selection();
    }

    /// Moves the selection by `delta` notes, clamped, asking for it to be shown. A step up from the first note (or a
    /// wheel notch on it) focuses the `+` row; a step down from the `+` row returns to the first note.
    fn move_by(&mut self, delta: isize) -> bool {
        if self.plus_focused {
            if delta > 0 {
                self.plus_focused = false;
                self.selected = 0;
                self.follow = true;
                self.remember_selection();
            }
            // Up at the top of the list stays there, and the key is the view's (it never reaches the prompt).
            return true;
        }
        let count = self.visible_count();
        if count == 0 {
            if delta < 0 {
                self.plus_focused = true;
                return true;
            }
            return false;
        }
        if delta < 0 && self.selected == 0 {
            self.plus_focused = true;
            self.follow = true;
            return true;
        }
        self.selected = self.selected.saturating_add_signed(delta).min(count - 1);
        self.follow = true;
        self.remember_selection();
        true
    }

    /// `g` / `G`: the top of the list (the `+` row) or the last note.
    fn move_end(&mut self, last: bool) -> bool {
        let count = self.visible_count();
        if last {
            if count == 0 {
                return false;
            }
            self.plus_focused = false;
            self.selected = count - 1;
        } else {
            self.plus_focused = true;
            self.selected = 0;
        }
        self.follow = true;
        self.remember_selection();
        true
    }

    /// Keeps `selected_path` in step with the index after a move.
    fn remember_selection(&mut self) {
        let visible = self.visible();
        self.selected_path = visible
            .get(self.selected)
            .map(|index| self.store.notes()[*index].path.clone());
    }

    /// `enter`: asks the app to open the selected note in the main area's edit pane, under its title.
    fn open_selected(&mut self) -> bool {
        let Some(note) = self.selected_note() else {
            return false;
        };
        self.request = Some(ViewRequest::OpenNote {
            path: note.path.clone(),
            title: note.title.clone(),
        });
        true
    }

    /// `n`, `r` and `/`: opens the row at the foot, empty, prefilled with the title, or empty for the filter.
    fn open_input(&mut self, kind: Kind) {
        let mut area = Area::new();
        area.set_single_line(true);
        area.set_tab_width(2);
        match &kind {
            Kind::New => {}
            Kind::Rename(_) => {
                if let Some(note) = self.selected_note() {
                    area.set_text(&note.title);
                }
            }
            Kind::Filter => {
                self.filter.clear();
                self.selected = 0;
                self.follow = true;
            }
        }
        self.input = Some(Input { area, kind });
    }

    /// `enter` in the input row: the new title, the rename, or the finished filter. An empty title adds and renames
    /// nothing; an empty filter shows every note.
    fn submit_input(&mut self) -> bool {
        let Some(input) = self.input.take() else {
            return false;
        };
        let text = input.area.text();
        let text = text.trim();
        if let Kind::Rename(path) = &input.kind
            && self.unsaved.contains(path)
        {
            self.notice = Some("open and unsaved: ctrl+s first".to_owned());
            self.input = Some(input);
            return true;
        }
        // A job already in flight (a scan is one) makes the store refuse the change: the row stays open with the
        // title in it, so the operator presses enter again instead of losing what they typed.
        let refused = match &input.kind {
            Kind::New => !text.is_empty() && !self.store.create(text),
            Kind::Rename(path) => !text.is_empty() && !self.store.rename(path.clone(), text),
            Kind::Filter => false,
        };
        if refused {
            self.input = Some(input);
            return true;
        }
        self.renaming = match &input.kind {
            Kind::Rename(path) => Some(path.clone()),
            Kind::New | Kind::Filter => None,
        };
        // After a new title the selection stays until the file is written: `reconcile` then moves it to that note.
        if matches!(input.kind, Kind::Filter) {
            self.filter.clear();
            self.filter.push_str(text);
            self.select_first();
        }
        true
    }

    /// `d`: the first press arms the delete, the second moves the file to the trash. A store that refuses the change
    /// (a job is in flight) leaves the delete armed, so the next `d` is the one that does it.
    fn delete(&mut self) -> bool {
        let Some(note) = self.selected_note() else {
            return false;
        };
        let path = note.path.clone();
        if self.confirm.as_ref() == Some(&path) {
            if self.store.delete(path) {
                self.confirm = None;
                self.selected_path = None;
                self.plus_focused = false;
                self.follow = true;
            }
        } else {
            self.confirm = Some(path);
        }
        true
    }

    /// A key while the input row is open: `enter` saves, `esc` cancels, every other key edits the row (and a filter
    /// filters as it is typed).
    fn input_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => {
                self.input = None;
                self.filter.clear();
                self.select_first();
                true
            }
            KeyCode::Enter => self.submit_input(),
            _ => {
                let Some(input) = self.input.as_mut() else {
                    return false;
                };
                let used = input.area.handle_key(key) != KeyOutcome::Ignored;
                if used && matches!(input.kind, Kind::Filter) {
                    self.filter = input.area.text();
                    self.select_first();
                }
                used
            }
        }
    }

    /// The layout of this frame.
    fn layout(&self, area: Rect) -> Layout {
        let mut layout = Layout::default();
        if area.width == 0 || area.height == 0 {
            return layout;
        }
        layout.modeline = Rect::new(area.x, area.y, area.width, 1);
        if area.height < 2 {
            return layout;
        }
        layout.rule = Rect::new(area.x, area.y + 1, area.width, 1);
        let top = area.y + 2;
        let open = self.input.is_some();
        // The foot: below the list, from the bottom — the hint row, and above it the input row's label and row (or a
        // blank and a second hint row).
        let (mut hint_rows, mut input_rows) = if open { (1, 2) } else { (2, 0) };
        let mut foot = hint_rows + input_rows;
        if area.height < foot + 3 {
            hint_rows = 0;
            foot = if open { 2 } else { 0 };
        }
        if area.height < foot + 3 {
            input_rows = 0;
            foot = 0;
        }
        let list_height = area.height.saturating_sub(2).saturating_sub(foot);
        layout.list = Rect::new(area.x, top, area.width, list_height);
        let mut y = area.bottom().saturating_sub(foot);
        if open && input_rows > 0 {
            layout.label = Some(Rect::new(area.x, y, area.width, 1));
            y += 1;
            // `input_rows` counts the label: one row is left, and the hint row below it.
            layout.input = Some(Rect::new(area.x, y, area.width, 1));
            y += 1;
        }
        if hint_rows > 0 {
            let rows = hint_rows.min(area.bottom().saturating_sub(y));
            layout.hints = Rect::new(area.x, y, area.width, rows);
        }
        layout
    }

    /// Draws the modeline, the rule and the foot.
    fn render_chrome(&self, layout: Layout, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if layout.modeline.height > 0 {
            let line = Line::styled(self.display_path(), cx.theme.fg(Token::Dim));
            let cut = text::truncate(&line, usize::from(layout.modeline.width), "…");
            buf.set_line(layout.modeline.x, layout.modeline.y, &cut, layout.modeline.width);
        }
        if layout.rule.height > 0 {
            let rule = "─".repeat(usize::from(layout.rule.width));
            buf.set_stringn(
                layout.rule.x,
                layout.rule.y,
                &rule,
                usize::from(layout.rule.width),
                cx.theme.fg(Token::BorderMuted),
            );
        }
        if let Some(label) = layout.label {
            let text = match self.input.as_ref().map(|input| &input.kind) {
                Some(Kind::Rename(_)) => RENAME_LABEL,
                Some(Kind::Filter) => FILTER_LABEL,
                _ => NEW_LABEL,
            };
            buf.set_stringn(
                label.x,
                label.y,
                text,
                usize::from(label.width),
                cx.theme.fg(Token::Dim),
            );
        }
        if layout.hints.height > 0 {
            self.render_hints(layout.hints, buf, cx);
        }
    }

    /// The hint rows: the one-time import notice, the armed delete and the error take the first row; the keys the
    /// second (and, with the input row open, the only one).
    fn render_hints(&self, rect: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let open = self.input.is_some();
        let mut rows: Vec<(String, Token)> = Vec::new();
        if let Some(error) = self.store.error() {
            rows.push((format!("not saved: {error}"), Token::Error));
        } else if self.confirm.is_some() {
            rows.push(("moves to .trash/ · esc cancel".to_owned(), Token::Warning));
        } else if let Some(notice) = &self.notice {
            rows.push((notice.clone(), Token::Accent));
        } else if !open {
            rows.push((HINTS[0].to_owned(), Token::Dim));
        }
        if open {
            rows.push((INPUT_HINTS.to_owned(), Token::Dim));
        } else {
            rows.push((HINTS[1].to_owned(), Token::Dim));
        }
        // The panel's one foot convention: dim (or the row's own token), cut with the ellipsis (see `foot_row`).
        for (i, (text, token)) in rows.iter().take(usize::from(rect.height)).enumerate() {
            let y = rect.y + u16::try_from(i).unwrap_or(0);
            crate::panel::side::foot_row(rect, y, buf, cx.theme, text, *token);
        }
    }

    /// Draws the list: the `+` row, then the section labels and the visible notes' state and hint rows, the empty
    /// state, or the no-match line. Under [`HINT_MIN`] columns a note is one row, and while the filter is active the
    /// list is one flat group with no labels.
    fn render_list(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.rows.clear();
        self.plus_row = None;
        if area.height == 0 || area.width == 0 {
            self.list_top = area.y;
            return;
        }
        // The `+` row stays at the top of the list whatever the list holds: a note starts from an empty tab too.
        let plus = Rect::new(area.x, area.y, area.width, 1);
        self.plus_row = Some(plus);
        draw_plus(plus, self.plus_focused, buf, cx.theme);
        let area = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(1),
            ..area
        };
        self.list_top = area.y;
        if area.height == 0 {
            return;
        }
        // An empty folder gets the `+` row and one inviting line, never a label over nothing.
        if self.store.notes().is_empty() && self.filter.is_empty() {
            render_empty(area, buf, cx);
            return;
        }
        let wide = area.width >= HINT_MIN;
        let visible = self.visible();
        let now = SystemTime::now();
        let rows = note_rows(
            &visible,
            self.store.notes(),
            wide,
            self.filter.is_empty(),
            now,
            render::local_offset(now),
        );
        if rows.is_empty() {
            let line = Line::styled(NO_MATCH, cx.theme.fg(Token::Dim));
            let cut = text::truncate(&line, usize::from(area.width), "…");
            buf.set_line(area.x, area.y, &cut, area.width);
            return;
        }
        self.rows = self.draw_rows(area, &rows, wide, buf, cx);
    }

    /// What a note's row says at its right edge: `d again` while its delete is armed, else its age and — on a wide list
    /// and for a note with a list — its count.
    fn right_of(&self, note: &Note, wide: bool) -> Right {
        if self.confirm.as_ref() == Some(&note.path) {
            Right::Confirm
        } else {
            Right::Age {
                count: wide && note.total > 0,
            }
        }
    }

    /// Draws the rows the list can show from `rows`, keeping the selection (or the `+` row) on screen, and returns the
    /// rows it painted. A section label is on screen only with the notes it belongs to: it is one of the rows.
    fn draw_rows(&mut self, area: Rect, rows: &[Row], wide: bool, buf: &mut Buffer, cx: &RenderCtx<'_>) -> Vec<Row> {
        let visible = self.visible();
        let height = usize::from(area.height);
        if self.follow {
            let target = visible.get(self.selected).copied();
            let first = if self.plus_focused {
                0
            } else {
                // The label above the note is part of the window, so the selected note's title is what is revealed.
                rows.iter()
                    .position(|row| row.note() == target && !row.is_hint())
                    .unwrap_or(0)
            };
            reveal(&mut self.scroll, first, height);
            self.follow = false;
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(height));
        let scroll = self.scroll;
        let mut drawn = Vec::with_capacity(height);
        for (offset, row) in rows.iter().skip(scroll).take(height).enumerate() {
            let y = area.y + u16::try_from(offset).unwrap_or(0);
            let selected =
                !self.plus_focused && row.note().is_some_and(|note| visible.get(self.selected) == Some(&note));
            let paint = RowPaint { selected, wide };
            self.draw_row(Rect::new(area.x, y, area.width, 1), *row, paint, buf, cx);
            drawn.push(*row);
        }
        drawn
    }

    /// Draws one row of the list — a section's label, a note's hint, or a note's title — with the selection background
    /// on the selected note's two rows. A label has nothing to select.
    fn draw_row(&self, rect: Rect, row: Row, paint: RowPaint, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let selected = paint.selected;
        let base = if selected {
            let style = cx.theme.bg(Token::SelectedBg);
            buf.set_style(rect, style);
            style
        } else {
            Style::default()
        };
        match row {
            Row::Header(section) => draw_section(rect, section, buf, cx.theme),
            Row::Note { note: index, hint } => {
                let Some(note) = self.store.notes().get(index) else {
                    return;
                };
                if hint {
                    draw_hint(rect, note, base, buf, cx.theme);
                    return;
                }
                let paint = Paint {
                    base,
                    selected,
                    editing: matches!(
                        self.input.as_ref().map(|input| &input.kind),
                        Some(Kind::Rename(path)) if path == &note.path
                    ),
                    right: self.right_of(note, paint.wide),
                };
                draw_note(rect, note, paint, buf, cx.theme, self.icons);
            }
        }
    }
}

/// Moves `scroll` so that row `selected` is inside a `height`-row window that starts at `scroll`.
fn reveal(scroll: &mut usize, selected: usize, height: usize) {
    if height == 0 {
        return;
    }
    if selected < *scroll {
        *scroll = selected;
    } else if selected >= *scroll + height {
        *scroll = selected + 1 - height;
    }
}

impl SideView for NotesView {
    fn id(&self) -> &'static str {
        "notes"
    }

    fn title(&self) -> &'static str {
        "Notes"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Notes
    }

    fn meta(&self) -> String {
        let count = self.store.count();
        if self.filter.is_empty() {
            format!("{count} note{}", if count == 1 { "" } else { "s" })
        } else {
            format!("{}/{count} notes", self.visible_count())
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let layout = self.layout(area);
        self.render_chrome(layout, buf, cx);
        self.render_list(layout.list, buf, cx);
        if let Some(rect) = layout.input {
            let style = AreaStyle {
                line_numbers: false,
                ..AreaStyle::from_theme(cx.theme)
            };
            if let Some(input) = self.input.as_mut() {
                input.area.render(rect, buf, &style);
            }
        }
    }

    /// The `+` row is a pane of its own, reached with `k` from the first note (see `move_by`); Tab does not move to it.
    fn pane(&self) -> Option<&'static str> {
        Some(if self.plus_focused { "new note" } else { "list" })
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if self.input.is_some() {
            return self.input_key(key);
        }
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        // A message or an armed delete lasts one key: any key but its own drops it.
        if key.code != KeyCode::Esc && key.code != KeyCode::Char('d') {
            self.notice = None;
            self.confirm = None;
        }
        // The `+` row keeps the focus only while the operator stays on it or moves: every other key acts on the
        // selected note, so the focus is dropped first.
        let keeps_plus = matches!(
            key.code,
            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k' | 'g' | 'G') | KeyCode::Esc | KeyCode::Enter
        );
        if self.plus_focused && !keeps_plus {
            self.plus_focused = false;
        }
        match key.code {
            KeyCode::Esc => {
                if self.confirm.take().is_some() {
                    return true;
                }
                if self.plus_focused {
                    self.plus_focused = false;
                    return true;
                }
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.selected = 0;
                    self.follow = true;
                    return true;
                }
                false
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Char('g') => self.move_end(false),
            KeyCode::Char('G') => self.move_end(true),
            KeyCode::Enter if self.plus_focused => self.new_note(),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Char('n') => {
                self.open_input(Kind::New);
                true
            }
            KeyCode::Char('r') => {
                let Some(note) = self.selected_note() else {
                    return false;
                };
                self.open_input(Kind::Rename(note.path.clone()));
                true
            }
            KeyCode::Char('d') => self.delete(),
            KeyCode::Char('/') => {
                self.open_input(Kind::Filter);
                true
            }
            _ => false,
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        if self.input.is_some() {
            return false;
        }
        match ev.kind {
            MouseEventKind::ScrollUp => self.move_by(-isize::from(wheel.rows)),
            MouseEventKind::ScrollDown => self.move_by(isize::from(wheel.rows)),
            // The `+` row is the way to a note with the pointer, at any list width and with no note to select.
            MouseEventKind::Down(MouseButton::Left)
                if self
                    .plus_row
                    .is_some_and(|row| row.contains(ratatui::layout::Position::new(ev.column, ev.row))) =>
            {
                self.new_note()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if ev.row < self.list_top {
                    return false;
                }
                let Some(row) = self
                    .rows
                    .get(usize::from(ev.row.saturating_sub(self.list_top)))
                    .copied()
                else {
                    return false;
                };
                // A section label is not a row to select: the click lands on nothing and the selection stays.
                let Some(note) = row.note() else {
                    return true;
                };
                let visible = self.visible();
                if let Some(at) = visible.iter().position(|index| *index == note) {
                    self.selected = at;
                    self.plus_focused = false;
                    self.follow = true;
                    self.remember_selection();
                }
                // A second click on the same note soon after the first opens it, as Enter does.
                let now = Instant::now();
                let double = self
                    .last_click
                    .is_some_and(|(last, at)| last == note && now.saturating_duration_since(at) <= DOUBLE_CLICK);
                if double {
                    self.last_click = None;
                    self.open_selected();
                } else {
                    self.last_click = Some((note, now));
                }
                true
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn on_paste(&mut self, text: &str) -> bool {
        let Some(input) = self.input.as_mut() else {
            return false;
        };
        let used = input.area.handle_paste(text);
        if used && matches!(input.kind, Kind::Filter) {
            self.filter = input.area.text();
            self.selected = 0;
            self.follow = true;
        }
        used
    }

    fn modal(&self) -> bool {
        self.input.is_some()
    }

    fn slash_filters(&self) -> bool {
        true
    }

    fn takes_esc(&self) -> bool {
        self.confirm.is_some() || !self.filter.is_empty() || self.plus_focused
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
#[path = "notes_tests.rs"]
mod tests;

#[cfg(test)]
impl NotesView {
    /// The notes' titles, in the store's order (tests read the list without drawing it).
    pub(crate) fn titles(&self) -> Vec<&str> {
        self.store.notes().iter().map(|note| note.title.as_str()).collect()
    }

    /// The notes' hints, in the store's order.
    pub(crate) fn hints(&self) -> Vec<Option<&str>> {
        self.store.notes().iter().map(|note| note.hint.as_deref()).collect()
    }
}
