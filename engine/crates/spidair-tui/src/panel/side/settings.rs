//! The Settings side tab: the settings the engine reads, in two sections. **Session** holds the values of this session
//! only (the model, the thinking level and the prompt-cache lifetime of the session, kept on the session file) and the
//! actions of the session (Restart, Update). **Harness** holds the values every session reads (settings.json, and
//! web-search.json for the search providers), and the rows extensions declare. The rows come from the host
//! (`settings_rows`) through [`SettingsSide::set_rows`]; the page model ([`SettingsPage`]) moves the cursor and works the
//! value keys. A change leaves as [`ViewRequest::SaveSetting`] (or a preview of the theme, or the glyph tier) for the app
//! to carry out, and the tab stays open. The wheel scrolls the list and takes the cursor along when its row leaves the
//! window; `PageUp` and `PageDown` move the cursor by a window, `Home` and `End` to the ends. A search field stays at the top
//! (`/` or a click, see `search`); `alt+0` shows the tab (see `SidePanel`). The tab is always the last one (see
//! [`SideView::stays_last`]). The design is in `docs/engine/design/settings-tab.md`.

use std::any::Any;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use serde_json::{Value, json};

use super::icons::ViewIcon;
use super::{KeyHelp, RenderCtx, SideView, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::prompt_frame::icons::{GlyphSetting, parse_glyph_setting};
use crate::settings::{
    Button, PageAction, RowKind, SaveKey, Section, SettingRow, SettingsPage, Tone, pins, value_text,
};
use crate::text::{clip, width};
use crate::theme::Token;

mod search;

/// The tab's name in the strip.
const TITLE: &str = "Settings";
/// The row of the theme: its value is the theme's name, and a change is a preview until Enter saves it.
const THEME_ID: &str = "theme";
/// The row of the glyph tier, saved in the user's settings file under `status-line.icons`.
const GLYPHS_ID: &str = "status-line.icons";
/// The row of the update button: the host's button checks for a newer release, and one that was found replaces it.
const UPDATE_ID: &str = "session.update";
/// The lines under the list: the help of the row under the cursor, and its warning (or a rejected edit's error).
const DETAIL_LINES: u16 = 2;
/// The most lines they take where a narrow panel wraps them.
const MAX_DETAIL_LINES: u16 = 4;
/// The indent of a value, button or label line that continues a row.
const INDENT: &str = "    ";
/// The keys the tab answers, as the `?` overlay and the foot row list them.
const KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "↑↓",
        action: "move",
    },
    KeyHelp {
        key: "←→",
        action: "change",
    },
    KeyHelp {
        key: "enter",
        action: "toggle or press",
    },
    KeyHelp {
        key: "/",
        action: "search",
    },
    KeyHelp {
        key: "pgup pgdn",
        action: "page",
    },
    KeyHelp {
        key: "home end",
        action: "first, last",
    },
    KeyHelp {
        key: "esc",
        action: "back",
    },
];

/// The heading of a section, with where its values are kept.
fn heading(section: Section) -> &'static str {
    match section {
        Section::Session => "Session · this session only",
        Section::Harness => "Harness · every session",
    }
}

/// The glyph that marks a row an extension declared: nerd `nf-fa-plug`, unicode `⌁` (the plug has no character outside the
/// emoji), ascii `[ext]`.
fn plug(icons: IconMode) -> &'static str {
    match icons {
        IconMode::Nerd => "\u{f1e6}",
        IconMode::Unicode => "⌁",
        IconMode::Ascii => "[ext]",
    }
}

/// One line of the list: a section heading, a group heading (a row's group within a section), or a row by its index.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Heading(Section),
    Group(String),
    Row(usize),
}

/// The lines of the shown rows (`shown`, indices into `rows`, in order): a heading where the section changes, a heading
/// where the group changes, then the row.
fn entries(rows: &[SettingRow], shown: &[usize]) -> Vec<Entry> {
    let mut out = Vec::with_capacity(shown.len() * 2);
    let mut section = None;
    let mut group: Option<&str> = None;
    for &index in shown {
        let row = &rows[index];
        if section != Some(row.section) {
            out.push(Entry::Heading(row.section));
            section = Some(row.section);
            group = None;
        }
        // A row with no group (the action bar) has no heading.
        if !row.group.is_empty() && group != Some(row.group.as_str()) {
            out.push(Entry::Group(row.group.clone()));
            group = Some(row.group.as_str());
        }
        out.push(Entry::Row(index));
    }
    out
}

/// The name of a section, as the search matches it.
fn section_name(section: Section) -> &'static str {
    match section {
        Section::Session => "Session",
        Section::Harness => "Harness",
    }
}

/// The first line of the window of `size` lines that keeps `cursor` in view.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    cursor.saturating_sub(size / 2).min(total.saturating_sub(size))
}

/// The row on line `line` of the list, `None` on a heading.
fn row_of(lines: &[ListLine], line: usize) -> Option<usize> {
    match lines.get(line) {
        Some(ListLine {
            entry: Entry::Row(row), ..
        }) => Some(*row),
        _ => None,
    }
}

/// One drawn line of the list: its entry, and which of the entry's lines it is (a narrow panel wraps a row).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ListLine {
    entry: Entry,
    part: usize,
}

/// A row as drawn on the screen: every cell of its line is the row's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowHit {
    rect: Rect,
    row: usize,
}

/// A button as drawn on a buttons row: only its own cells press it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ButtonHit {
    rect: Rect,
    row: usize,
    button: usize,
}

/// What a click (or a held button) is on in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClickTarget {
    /// The row, by its index in the page's rows.
    Row(usize),
    /// A button of the row's buttons row, by the row and the button.
    Button(usize, usize),
}

/// The rectangle of a span drawn at `x` on `y`, clipped to `area`, when it has any cells there.
fn drawn_rect(area: Rect, x: usize, y: u16, cols: usize) -> Option<Rect> {
    let left = x.max(usize::from(area.x));
    let right = x.saturating_add(cols).min(usize::from(area.right()));
    if right <= left {
        return None;
    }
    Some(Rect::new(
        u16::try_from(left).ok()?,
        y,
        u16::try_from(right - left).ok()?,
        1,
    ))
}

/// A piece of a row's line, styled when it is drawn.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    Label(String),
    Value(String),
    Gap(String),
    /// The text a buttons row shows before its buttons.
    Text(String),
    /// The dot before the install button.
    Dot,
    Button(usize, Button),
}

/// The lines of a buttons row while its pieces are placed: what does not fit beside the label goes on the next line.
struct Flow {
    lines: Vec<Vec<Part>>,
    line: Vec<Part>,
    used: usize,
    cols: usize,
}

impl Flow {
    /// The row's text, beside the label when it fits, else under it, wrapped.
    fn text(&mut self, text: &str) {
        if self.used + width(text) <= self.cols {
            if !text.is_empty() {
                self.line.push(Part::Text(text.to_owned()));
                self.used += width(text);
            }
            return;
        }
        let mut parts = wrapped_value(text, self.cols.saturating_sub(2));
        let last = parts.pop().unwrap_or_default();
        self.used = 2 + width(&last);
        self.lines.push(std::mem::take(&mut self.line));
        self.lines.extend(
            parts
                .into_iter()
                .map(|text| vec![Part::Gap("  ".into()), Part::Text(text)]),
        );
        self.line = vec![Part::Gap("  ".into()), Part::Text(last)];
    }

    /// The `at`th button, on the next line when it does not fit on this one (a line with only the marker keeps it).
    fn button(&mut self, at: usize, mut button: Button, dot: bool, marker: usize) {
        // A space, the dot, and the button's two brackets or pads.
        let around = 3 + usize::from(dot) * 2;
        let size = around + width(&button.label);
        if self.used + size > self.cols && self.used > marker {
            self.lines.push(std::mem::take(&mut self.line));
            self.line.push(Part::Gap(" ".into()));
            self.used = 1;
        }
        self.line.push(Part::Gap(" ".into()));
        if dot {
            self.line.push(Part::Dot);
        }
        let room = self.cols.saturating_sub(self.used + around);
        button.label = clip_to(&button.label, room.max(1));
        self.line.push(Part::Button(at, button));
        self.used += size;
    }
}

/// [`wrapped`] for a value: a word wider than the line (a model's `provider/name`, a path) breaks after a `/` first.
fn wrapped_value(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(1);
    let mut lines = Vec::new();
    let mut rest = text;
    while width(rest) > cols {
        let head = crate::text::prefix_within(rest, cols);
        let Some(at) = head.rfind('/').filter(|&at| at > 0) else {
            break;
        };
        let (line, after) = rest.split_at(at + 1);
        lines.push(line.to_owned());
        rest = after;
    }
    lines.extend(wrapped(rest, cols));
    lines
}

/// `text` word-wrapped to `cols` columns, as plain lines.
fn wrapped(text: &str, cols: usize) -> Vec<String> {
    // Most lines fit: the wrap is for the narrow panel, and every frame asks.
    if width(text) <= cols {
        return vec![text.to_owned()];
    }
    crate::text::wrap(&Line::raw(text.to_owned()), cols)
        .iter()
        .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect()
}

/// A row's name on lines of its own, wrapped to `cols`: the marker stands before the first.
fn label_lines(marker: &str, label: &str, cols: usize) -> Vec<Vec<Part>> {
    wrapped(label, cols.saturating_sub(2))
        .into_iter()
        .enumerate()
        .map(|(line, text)| vec![Part::Label(format!("{}{text}", if line == 0 { marker } else { "  " }))])
        .collect()
}

/// `text` cut to `cols` columns and padded with spaces to `cols`.
fn fit(text: &str, cols: usize) -> String {
    let cut = clip_to(text, cols);
    let pad = cols.saturating_sub(width(&cut));
    format!("{cut}{}", " ".repeat(pad))
}

/// `text` cut to `cols` columns (no padding).
fn clip_to(text: &str, cols: usize) -> String {
    clip(&Line::raw(text.to_owned()), cols)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// The row at line `line` of the area, when it is inside the area.
fn line_at(area: Rect, line: usize) -> Option<u16> {
    let offset = u16::try_from(line).ok()?;
    (offset < area.height).then(|| area.y + offset)
}

/// The Settings tab: the host's rows, in two sections, the cursor over them, the search and the theme preview.
#[derive(Debug)]
pub struct SettingsSide {
    page: SettingsPage,
    request: Option<ViewRequest>,
    /// The text of the search field: only the rows it finds are shown (see [`search::matches`]).
    filter: String,
    /// The search field has the keys: typed text goes to it until Enter (keeps it) or Esc (clears it).
    filtering: bool,
    /// `/` gave the field the keys, not a click: a command's name that no setting matches then goes to the prompt.
    from_slash: bool,
    /// Where the last frame drew the search field and its `×`.
    search_hits: search::Hits,
    /// Where the last frame drew each row and each button, for a click: from the drawn lines, never from counted rows.
    row_hits: Vec<RowHit>,
    button_hits: Vec<ButtonHit>,
    /// What a held left button is on, lit while it is down (as path links are, see `press_at`).
    pressed: Option<ClickTarget>,
    /// The theme `settings.json` names (the saved one). A Theme row that holds another value is a preview.
    theme_saved: Option<String>,
    /// The newer release the last check found, which the update button offers to install.
    update: Option<String>,
    /// The update row as the host sent it: what the button goes back to when there is nothing to offer.
    check_row: Option<SettingRow>,
    /// The first line of the list the last frame drew, and how many lines it had room for.
    start: usize,
    height: usize,
    /// The width and glyph tier of the last frame, which decide how the rows wrap.
    cols: usize,
    icons: IconMode,
    /// The wheel put the window where it is: it stays there while the cursor is in it. Until then the cursor's row is
    /// in the middle.
    scrolled: bool,
}

impl Default for SettingsSide {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsSide {
    /// The tab with no rows yet (the host sends them with [`SettingsSide::set_rows`]).
    #[must_use]
    pub fn new() -> Self {
        Self {
            page: SettingsPage::list(Vec::new()),
            request: None,
            filter: String::new(),
            filtering: false,
            from_slash: false,
            search_hits: search::Hits::default(),
            row_hits: Vec::new(),
            button_hits: Vec::new(),
            pressed: None,
            theme_saved: None,
            update: None,
            check_row: None,
            start: 0,
            height: 0,
            cols: usize::from(u16::MAX),
            icons: IconMode::Unicode,
            scrolled: false,
        }
    }

    /// Shows `rows` (the host's: the Session rows first, then the Harness rows). The cursor stays on its row, and the
    /// filter, an open number edit and a theme preview stay.
    pub fn set_rows(&mut self, rows: Vec<SettingRow>) {
        // The screen still shows the preview, so the row must too: Esc undoes it, Enter keeps it.
        let preview = self.theme_pending().then(|| theme_value(self.page.rows())).flatten();
        self.theme_saved = theme_value(&rows);
        self.check_row = rows.iter().find(|row| row.id == UPDATE_ID).cloned();
        self.page.replace_rows(rows);
        if let Some(preview) = preview {
            self.page.set_value(THEME_ID, json!(preview));
        }
        self.show_update();
        self.apply_filter();
    }

    /// Offers `version` on the update button (`None`: the button checks for a new version again).
    pub fn set_update(&mut self, version: Option<String>) {
        self.update = version;
        self.show_update();
        self.apply_filter();
    }

    /// Writes the update row for what is known: the host's check button, or the install of the release found.
    fn show_update(&mut self) {
        let Some(mut row) = self.check_row.clone() else {
            return;
        };
        if let Some(version) = &self.update {
            row.kind = RowKind::Buttons(vec![Button {
                label: format!("Update to {version}"),
                tone: Tone::Ok,
                command: "update".into(),
            }]);
            // Short: the help is one line of a panel that can be 22 columns wide.
            row.help = format!("{version}: Enter installs");
        }
        self.page.set_row(row);
    }

    /// The rows, with the values the tab holds (after its changes).
    #[must_use]
    pub fn rows(&self) -> &[SettingRow] {
        self.page.rows()
    }

    /// The index of the row under the cursor, `None` with no rows shown.
    #[must_use]
    pub fn cursor_index(&self) -> Option<usize> {
        self.page.cursor_index()
    }

    /// The filter text as typed (empty when no filter is set).
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether the Theme row holds a theme that is not saved yet (the whole screen shows the preview).
    fn theme_pending(&self) -> bool {
        self.page
            .rows()
            .iter()
            .find(|row| row.id == THEME_ID)
            .and_then(|row| row.value.as_str())
            .is_some_and(|value| Some(value) != self.theme_saved.as_deref())
    }

    /// Recomputes the shown rows from the filter text.
    fn apply_filter(&mut self) {
        let query = self.filter.as_str();
        self.page
            .show_only(|row| query.is_empty() || search::matches(row, query));
    }

    /// The search text changed: the rows it finds are shown, around the cursor's row.
    fn search_changed(&mut self) {
        self.scrolled = false;
        self.apply_filter();
    }

    /// Empties the search field and leaves it: every row is shown again, and the cursor stays on its row.
    fn clear_search(&mut self) {
        self.filter.clear();
        self.filtering = false;
        self.search_changed();
    }

    /// A click on the search field takes the typing (an unfinished number is dropped), one on its `×` clears it. On a
    /// row it does what Enter does there, and on a button of a buttons row it presses that button. False on empty
    /// space (the tab then only gets the keys).
    fn click(&mut self, column: u16, row: u16) -> bool {
        match self.search_hits.at(column, row) {
            Some(search::Target::Clear) => {
                self.clear_search();
                return true;
            }
            Some(search::Target::Field) => {
                if self.page.is_editing() {
                    self.page_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                }
                self.filtering = true;
                self.from_slash = false;
                return true;
            }
            None => {}
        }
        let Some(target) = self.target_at(Position::new(column, row)) else {
            return false;
        };
        self.activate(target);
        true
    }

    /// What is drawn under `pos` in the list: a button before the row it sits on.
    fn target_at(&self, pos: Position) -> Option<ClickTarget> {
        if let Some(hit) = self.button_hits.iter().find(|hit| hit.rect.contains(pos)) {
            return Some(ClickTarget::Button(hit.row, hit.button));
        }
        self.row_hits
            .iter()
            .find(|hit| hit.rect.contains(pos))
            .map(|hit| ClickTarget::Row(hit.row))
    }

    /// Leaves the search field and drops an open number edit, as a click elsewhere does.
    fn leave_fields(&mut self) {
        if self.page.is_editing() {
            self.page_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        }
        if self.filtering {
            self.filtering = false;
            self.from_slash = false;
        }
    }

    /// Enter on the cursor's row, through the same path as the key: a pinned folder's key first, the theme's keep,
    /// else the page's Enter.
    fn enter_cursor(&mut self) {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        if self.pin_key(enter) {
            return;
        }
        if self.page.cursor_row().is_some_and(|row| row.id == THEME_ID) {
            self.keep_theme();
        } else {
            self.page_key(enter);
        }
    }

    /// Does what a click on `target` means, via the same paths as Enter on that row or button.
    fn activate(&mut self, target: ClickTarget) {
        self.leave_fields();
        match target {
            ClickTarget::Row(index) => {
                self.page.select_row(index);
                // A buttons row's buttons take the click; its rest selects the row without pressing a button.
                if !matches!(
                    self.page.rows().get(index).map(|row| &row.kind),
                    Some(RowKind::Buttons(_))
                ) {
                    self.enter_cursor();
                }
            }
            ClickTarget::Button(index, at) => {
                self.page.select_row(index);
                if self.page.focus_button(at) {
                    self.enter_cursor();
                }
            }
        }
    }

    /// The lines of the list at the last frame's width, and the first line of the cursor's row.
    fn lines(&self) -> (Vec<ListLine>, usize) {
        let mut lines = Vec::new();
        for entry in entries(self.page.rows(), &self.page.shown_rows()) {
            let parts = match &entry {
                Entry::Heading(section) => wrapped(heading(*section), self.cols).len(),
                Entry::Group(_) => 1,
                Entry::Row(index) => self.row_height(*index),
            };
            lines.extend((0..parts.max(1)).map(|part| ListLine {
                entry: entry.clone(),
                part,
            }));
        }
        let cursor = self
            .page
            .cursor_index()
            .and_then(|row| lines.iter().position(|line| line.entry == Entry::Row(row)))
            .unwrap_or(0);
        (lines, cursor)
    }

    /// The first line of a window of `size` lines over `total`: where the wheel put it, moved only as far as the cursor's
    /// lines need, or else around the cursor's line.
    fn window(&self, cursor: usize, total: usize, size: usize) -> usize {
        if size == 0 {
            return window_start(cursor, total, size);
        }
        // The last line of the cursor's row, which a narrow panel draws on several.
        let height = self.page.cursor_index().map_or(1, |row| self.row_height(row));
        let end = cursor + height.saturating_sub(1);
        let start = if self.scrolled {
            self.start
        } else {
            window_start(cursor, total, size)
        };
        start
            .max((end + 1).saturating_sub(size))
            .min(cursor)
            .min(total.saturating_sub(size))
    }

    /// The wheel: the window moves `by` lines, and the cursor goes to the nearest row still in it when its own is not.
    fn scroll(&mut self, by: isize) {
        let (lines, cursor) = self.lines();
        // A number edit stays on its row, and a list that fits has nowhere to go.
        if self.page.is_editing() || self.height == 0 || lines.len() <= self.height {
            return;
        }
        let start = self
            .window(cursor, lines.len(), self.height)
            .saturating_add_signed(by)
            .min(lines.len() - self.height);
        self.start = start;
        self.scrolled = true;
        let inside = start..start + self.height;
        if inside.contains(&cursor) {
            return;
        }
        let mut rows = inside.filter_map(|line| row_of(&lines, line));
        let current = self.page.cursor_index();
        let nearest = if by.is_positive() {
            // A wrapped row takes several lines: do not pick the cursor's own row again from its middle, which would
            // leave the cursor where it was and stall the wheel at the top of that row.
            rows.find(|&row| Some(row) != current)
        } else {
            rows.next_back()
        };
        if let Some(row) = nearest {
            self.page.select_row(row);
        }
    }

    /// The keys that move the cursor over the list: one row, a window (`PageUp`, `PageDown`) or to an end (`Home`,
    /// `End`). False for another key.
    fn move_key(&mut self, key: KeyEvent) -> bool {
        let (lines, cursor) = self.lines();
        let page = self.height.saturating_sub(1).max(1);
        let row = |line: usize| row_of(&lines, line);
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let target = match key.code {
            KeyCode::Up | KeyCode::Down => {
                self.page_key(key);
                None
            }
            // A window up or down, to the farthest row in it; a window with only headings in it goes on to the next row.
            KeyCode::PageUp if plain => (cursor.saturating_sub(page)..cursor)
                .find_map(row)
                .or_else(|| (0..cursor).rev().find_map(row)),
            KeyCode::PageDown if plain => (cursor + 1..=cursor + page)
                .rev()
                .find_map(row)
                .or_else(|| (cursor + 1..lines.len()).find_map(row)),
            KeyCode::Home if plain => (0..lines.len()).find_map(row),
            KeyCode::End if plain => (0..lines.len()).rev().find_map(row),
            _ => return false,
        };
        if let Some(row) = target {
            self.page.select_row(row);
        }
        // The headings right above the cursor's row come into the window with it.
        let (lines, cursor) = self.lines();
        let headings = (0..cursor)
            .rev()
            .take_while(|&line| row_of(&lines, line).is_none())
            .count();
        self.start = self.start.min(cursor - headings);
        true
    }

    /// The value text of the row at `index`: the typed number during an edit, else the value, in the arrows of a choice
    /// or a number.
    fn shown_value(&self, index: usize, row: &SettingRow) -> String {
        let current = value_text(row, &row.value);
        let text = match self.page.edit() {
            Some((edit_row, typed, _)) if edit_row == index && !typed.is_empty() => format!("{typed}_"),
            _ => current,
        };
        match row.kind {
            RowKind::Toggle | RowKind::Buttons(_) | RowKind::Pin => text,
            RowKind::Choice(_) | RowKind::NamedChoice(_) | RowKind::Number { .. } => format!("‹ {text} ›"),
        }
    }

    /// A value changed on the page: the row's save key, with the new value, goes to the app. A theme is a preview, and
    /// the glyph tier is applied as it is saved.
    fn changed(&mut self, id: &str, value: Value) {
        let Some(row) = self.page.rows().iter().find(|row| row.id == id) else {
            return;
        };
        if id == THEME_ID {
            self.request = value.as_str().map(|name| ViewRequest::PreviewTheme(name.to_owned()));
        } else if id == GLYPHS_ID {
            // `auto` is no set of its own: it stays `auto` in the file.
            let mode = match parse_glyph_setting(value.as_str().unwrap_or_default()) {
                Some(GlyphSetting::Set(mode)) => Some(mode),
                Some(GlyphSetting::Auto) | None => None,
            };
            self.request = row.save.clone().map(|save| ViewRequest::SetGlyphs { save, mode });
        } else if let Some(save) = row.save.clone() {
            self.request = Some(ViewRequest::SaveSetting { save, value });
        }
    }

    /// Enter on the Theme row keeps the theme on screen and saves it.
    fn keep_theme(&mut self) {
        let Some(row) = self.page.rows().iter().find(|row| row.id == THEME_ID) else {
            return;
        };
        let value = row.value.clone();
        self.theme_saved = value.as_str().map(str::to_owned);
        self.request = Some(ViewRequest::SaveSetting {
            save: SaveKey::Setting {
                path: vec![THEME_ID.to_owned()],
            },
            value,
        });
    }

    /// Esc outside a number edit: undoes a theme preview first, then clears the filter. False when neither is there, so the
    /// key goes back to the prompt.
    fn esc(&mut self) -> bool {
        if self.theme_pending() {
            let saved = self.theme_saved.clone().unwrap_or_default();
            self.page.set_value(THEME_ID, json!(saved));
            self.request = Some(ViewRequest::PreviewTheme(saved));
            return true;
        }
        if !self.filter.is_empty() {
            self.clear_search();
            return true;
        }
        false
    }

    /// Keys while the search field has them: text is typed (Backspace deletes), Enter leaves the field and keeps the text,
    /// Esc clears it, and the cursor and the value keys still work.
    fn filter_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.clear_search(),
            KeyCode::Enter => self.filtering = false,
            KeyCode::Backspace => {
                self.filter.pop();
                self.search_changed();
            }
            KeyCode::Char(c) if plain => {
                self.filter.push(c);
                self.search_changed();
                // The other lists of the column send `/quit` to the prompt; here only when there is nothing to find.
                if self.from_slash
                    && self.page.shown_rows().is_empty()
                    && crate::commands::is_command_name(&self.filter)
                {
                    self.request = Some(ViewRequest::TypeCommand(self.filter.clone()));
                }
            }
            KeyCode::Left | KeyCode::Right => self.page_key(key),
            _ => {
                self.move_key(key);
            }
        }
        true
    }

    /// A key for the page: the cursor, a value, a button press, or a number edit's digit.
    fn page_key(&mut self, key: KeyEvent) {
        match self.page.handle_key(key) {
            PageAction::Change { id, value } => self.changed(&id, value),
            PageAction::Press { command, .. } => self.request = Some(ViewRequest::RunCommand(command)),
            _ => {}
        }
    }

    /// The keys of a pinned folder's row: left and right move it along the list, enter (or space) removes it, and the
    /// whole list is saved as `files.pins`. Another key, or another row, is the page's (false).
    fn pin_key(&mut self, key: KeyEvent) -> bool {
        let Some(at) = self.page.cursor_row().and_then(pins::position) else {
            return false;
        };
        let before = pins::paths(self.page.rows());
        let mut folders = before.clone();
        if at >= folders.len() {
            return false;
        }
        let cursor = match key.code {
            KeyCode::Left if at > 0 => {
                folders.swap(at, at - 1);
                at - 1
            }
            KeyCode::Right if at + 1 < folders.len() => {
                folders.swap(at, at + 1);
                at + 1
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                folders.remove(at);
                at.min(folders.len().saturating_sub(1))
            }
            KeyCode::Left | KeyCode::Right => return true,
            _ => return false,
        };
        let rows = pins::with_pins(self.page.rows(), &folders);
        self.page.replace_rows(rows);
        self.apply_filter();
        if let Some(index) = self
            .page
            .rows()
            .iter()
            .position(|row| pins::position(row) == Some(cursor))
        {
            self.page.select_row(index);
        }
        self.request = Some(ViewRequest::SaveSetting {
            save: SaveKey::Pins { before },
            value: Value::Array(folders.into_iter().map(Value::String).collect()),
        });
        true
    }

    /// How many lines [`SettingsSide::row_layout`] draws the row at `index` on, without building them for the one-line
    /// row that fits.
    fn row_height(&self, index: usize) -> usize {
        let row = &self.page.rows()[index];
        if !matches!(row.kind, RowKind::Buttons(_)) {
            let plug = row.owner.as_ref().map_or(0, |_| 1 + width(plug(self.icons)));
            let label = 2 + width(&row.label) + plug;
            if label + width(&self.shown_value(index, row)).max(1) < self.cols.max(8) {
                return 1;
            }
        }
        self.row_layout(index).len()
    }

    /// The lines of the row at `index` in a panel `cols` wide. Label and value share a line while both fit; else the
    /// label takes its own lines and the value follows, at the right. A buttons row puts a button that does not fit on
    /// the next line.
    fn row_layout(&self, index: usize) -> Vec<Vec<Part>> {
        let row = &self.page.rows()[index];
        let cols = self.cols.max(8);
        let on_cursor = self.page.cursor_index() == Some(index);
        let marker = if on_cursor { "› " } else { "  " };
        // A named row that only tells something has no buttons: it is laid out as a row with a value.
        if let RowKind::Buttons(buttons) = &row.kind
            && (row.label.is_empty() || !buttons.is_empty())
        {
            let text = row.value.as_str().unwrap_or_default();
            // By columns: the cursor's marker is more bytes than columns. Short names share a column of their own.
            let label_cols = match width(&row.label) {
                0 => width(marker),
                label => (width(marker) + label + 2).max(12),
            };
            let mut flow = if label_cols <= cols {
                Flow {
                    lines: Vec::new(),
                    line: vec![Part::Label(fit(&format!("{marker}{}", row.label), label_cols))],
                    used: label_cols,
                    cols,
                }
            } else {
                Flow {
                    lines: label_lines(marker, &row.label, cols),
                    line: vec![Part::Gap("  ".into())],
                    used: width(marker),
                    cols,
                }
            };
            flow.text(text);
            for (at, button) in buttons.iter().enumerate() {
                let dot = row.id == UPDATE_ID && self.update.is_some();
                flow.button(at, self.fitted(row, button, cols), dot, width(marker));
            }
            flow.lines.push(flow.line);
            return flow.lines;
        }
        let value = self.shown_value(index, row);
        // The plug follows the label (the mock-up's layout), and the label is cut to make room for it.
        let label = match row.owner {
            Some(_) => format!("{marker}{} {}", row.label, plug(self.icons)),
            None => format!("{marker}{}", row.label),
        };
        let value_cols = width(&value).max(1);
        if width(&label) + value_cols < cols {
            let label_cols = cols.saturating_sub(value_cols + 2).max(width(&label));
            return vec![vec![
                Part::Label(fit(&label, label_cols)),
                Part::Gap(" ".into()),
                Part::Value(value),
            ]];
        }
        let mut lines = label_lines(marker, label.get(marker.len()..).unwrap_or_default(), cols);
        for text in wrapped_value(&value, cols.saturating_sub(width(INDENT))) {
            let pad = cols.saturating_sub(width(&text));
            lines.push(vec![Part::Gap(" ".repeat(pad)), Part::Value(text)]);
        }
        lines
    }

    /// Line `part` of the row at `index`: drawn, and its cells and buttons recorded for a click.
    fn render_row(&mut self, (index, part): (usize, usize), area: Rect, y: u16, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let on_cursor = self.page.cursor_index() == Some(index);
        let label_style = if on_cursor {
            cx.theme.fg(Token::Accent)
        } else {
            cx.theme.fg(Token::Text)
        };
        let Some(line) = self.row_layout(index).into_iter().nth(part) else {
            return;
        };
        let line_rect = Rect {
            x: area.x,
            y,
            width: area.width,
            height: 1,
        };
        self.row_hits.push(RowHit {
            rect: line_rect,
            row: index,
        });
        let pressed_row = self.pressed == Some(ClickTarget::Row(index));
        let mut spans = Vec::new();
        let mut x = usize::from(area.x);
        for piece in line {
            let mut pushed: Vec<Span<'static>> = Vec::new();
            match piece {
                Part::Label(text) => pushed.push(Span::styled(text, label_style)),
                Part::Gap(text) => pushed.push(Span::raw(text)),
                Part::Text(text) => pushed.push(Span::styled(text, cx.theme.fg(Token::Text))),
                Part::Value(text) => {
                    let row = &self.page.rows()[index];
                    let style = match row.kind {
                        RowKind::Toggle if row.value == Value::Bool(true) => cx.theme.fg(Token::Success),
                        _ => cx.theme.fg(Token::Text),
                    };
                    pushed.push(Span::styled(text, style));
                }
                Part::Dot => {
                    let row = &self.page.rows()[index];
                    pushed.extend(self.waiting_dot(row, cx));
                }
                Part::Button(at, button) => {
                    let focused = on_cursor && self.page.button() == at;
                    let pressed = self.pressed == Some(ClickTarget::Button(index, at));
                    let span = button_span(&button, focused || pressed, cx);
                    self.button_hits
                        .extend(drawn_rect(area, x, y, width(&span.content)).map(|rect| ButtonHit {
                            rect,
                            row: index,
                            button: at,
                        }));
                    pushed.push(span);
                }
            }
            for span in pushed {
                x = x.saturating_add(width(&span.content));
                spans.push(span);
            }
        }
        buf.set_line(area.x, y, &Line::from(spans), area.width);
        if pressed_row {
            buf.set_style(line_rect, cx.theme.bg(Token::SelectedBg).add_modifier(Modifier::BOLD));
        }
    }

    /// What stands in place of the rows when the search finds none, with the way out.
    fn render_no_match(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let cols = usize::from(area.width);
        let found = format!("No setting matches \"{}\".", self.filter.trim());
        let way_out = format!("Esc or {} clears the search.", search::clear_mark(cx.icons));
        let lines = wrapped(&found, cols)
            .into_iter()
            .map(|text| Line::styled(text, cx.theme.fg(Token::Text)))
            .chain(
                wrapped(&way_out, cols)
                    .into_iter()
                    .map(|text| Line::styled(text, cx.theme.fg(Token::Dim))),
            );
        for (y, line) in (area.top()..area.bottom()).zip(lines) {
            buf.set_line(area.x, y, &line, area.width);
        }
    }

    /// The dot before the install button: a release waiting is seen without the cursor on it.
    fn waiting_dot(&self, row: &SettingRow, cx: &RenderCtx<'_>) -> Option<Span<'static>> {
        let dot = if cx.icons == IconMode::Ascii { "* " } else { "● " };
        (row.id == UPDATE_ID && self.update.is_some()).then(|| Span::styled(dot, cx.theme.fg(Token::Success)))
    }

    /// The update button with a shorter label when the panel is too narrow for the whole one.
    fn fitted(&self, row: &SettingRow, button: &Button, cols: usize) -> Button {
        let mut button = button.clone();
        // The marker, the space before the button, its brackets and the dot.
        let around = 5 + if self.update.is_some() { 2 } else { 0 };
        if row.id == UPDATE_ID && width(&button.label) + around > cols {
            button.label = match &self.update {
                Some(version) => format!("Update {version}"),
                None => "Check version".to_owned(),
            };
        }
        button
    }

    /// The lines of the detail under the list in `area`: the most any shown row's help and warning wrap to, so the list
    /// does not move as the cursor does; at least two, at most [`MAX_DETAIL_LINES`] and a third of the height.
    fn detail_lines(&self, area: Rect) -> u16 {
        let cols = usize::from(area.width);
        let rows = self.page.rows();
        let most = MAX_DETAIL_LINES.min(area.height / 3).max(DETAIL_LINES);
        let mut needed = 0;
        for index in self.page.shown_rows() {
            if needed >= usize::from(most) {
                break;
            }
            let Some(row) = rows.get(index) else { continue };
            let lines = |text: &str| wrapped(text, cols).len();
            needed = needed.max(lines(&row.help) + row.warn.as_deref().map_or(0, lines));
        }
        u16::try_from(needed).unwrap_or(u16::MAX).clamp(DETAIL_LINES, most)
    }

    /// The help of the row under the cursor, then its warning, or a rejected edit's error in the warning's place, each
    /// wrapped to the panel; the warning keeps its lines and the help takes the rest.
    fn render_detail(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let lines = self.detail_lines(area);
        if area.height < lines {
            return;
        }
        let top = area.bottom() - lines;
        let (help, warning) = self.page.help_and_warning();
        let error = self.page.edit().and_then(|(_, _, error)| error.map(str::to_owned));
        let cols = usize::from(area.width);
        let lines = usize::from(lines);
        let mut warning: Vec<String> = error.or(warning).map_or_else(Vec::new, |text| wrapped(&text, cols));
        warning.truncate(lines - 1);
        let mut help = wrapped(&help, cols);
        help.truncate(lines - warning.len());
        let styled = help
            .into_iter()
            .map(|text| Line::styled(text, cx.theme.fg(Token::Dim)))
            .chain(
                warning
                    .into_iter()
                    .map(|text| Line::styled(text, cx.theme.fg(Token::Warning))),
            );
        for (at, line) in (0u16..).zip(styled) {
            buf.set_line(area.x, top + at, &line, area.width);
        }
    }
}

/// A button drawn as a block: a filled accent block, or an outlined ok-coloured label. The focused one is filled with the
/// text colour (reverse video).
fn button_span(button: &Button, focused: bool, cx: &RenderCtx<'_>) -> Span<'static> {
    let style = match button.tone {
        Tone::Accent => cx.theme.filled(Token::Accent),
        Tone::Ok => cx.theme.fg(Token::Success).add_modifier(Modifier::BOLD),
    };
    let style = if focused { cx.theme.filled(Token::Text) } else { style };
    let text = match button.tone {
        Tone::Accent => format!(" {} ", button.label),
        Tone::Ok => format!("[{}]", button.label),
    };
    Span::styled(text, style)
}

/// The theme value of the rows (the Theme row's), when there is one.
fn theme_value(rows: &[SettingRow]) -> Option<String> {
    rows.iter()
        .find(|row| row.id == THEME_ID)
        .and_then(|row| row.value.as_str().map(str::to_owned))
}

impl SideView for SettingsSide {
    fn id(&self) -> &'static str {
        "settings"
    }

    fn title(&self) -> &str {
        TITLE
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Settings
    }

    fn stays_last(&self) -> bool {
        true
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let area = area.intersection(buf.area);
        self.row_hits.clear();
        self.button_hits.clear();
        if area.is_empty() {
            return;
        }
        if self.page.rows().is_empty() {
            self.search_hits = search::Hits::default();
            buf.set_line(
                area.x,
                area.y,
                &Line::styled("No settings.", cx.theme.fg(Token::Dim)),
                area.width,
            );
            return;
        }
        self.cols = usize::from(area.width);
        self.icons = cx.icons;
        let matched = self.page.shown_rows().len();
        let (head, hits) = search::draw(area, buf, cx, &self.filter, self.filtering, matched);
        self.search_hits = hits;
        // The rest of the tab is under the search field, which never scrolls.
        let area = Rect {
            y: area.y + head,
            height: area.height - head,
            ..area
        };
        if matched == 0 {
            self.render_no_match(area, buf, cx);
            return;
        }
        let list = Rect {
            height: area.height.saturating_sub(self.detail_lines(area)),
            ..area
        };
        let (list_entries, cursor_line) = self.lines();
        self.height = usize::from(list.height);
        self.start = self.window(cursor_line, list_entries.len(), self.height);
        let start = self.start;
        for (line, ListLine { entry, part }) in list_entries.iter().enumerate().skip(start) {
            let Some(y) = line_at(list, line - start) else {
                break;
            };
            match entry {
                Entry::Heading(section) => {
                    let style = cx.theme.fg(Token::Accent);
                    let text = wrapped(heading(*section), self.cols)
                        .into_iter()
                        .nth(*part)
                        .unwrap_or_default();
                    buf.set_line(area.x, y, &Line::styled(text, style), area.width);
                }
                Entry::Group(name) => {
                    buf.set_line(
                        area.x,
                        y,
                        &Line::styled(format!(" {name}"), cx.theme.fg(Token::Dim)),
                        area.width,
                    );
                }
                Entry::Row(index) => self.render_row((*index, *part), list, y, buf, cx),
            }
        }
        self.render_detail(area, buf, cx);
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        // An open number edit keeps every key (Esc cancels it). The search field keeps every key while it is typed.
        if self.page.is_editing() {
            self.page_key(key);
            return true;
        }
        if self.filtering {
            return self.filter_key(key);
        }
        if self.pin_key(key) {
            return true;
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('/') if plain => {
                self.filtering = true;
                self.from_slash = true;
                true
            }
            KeyCode::Esc => self.esc(),
            KeyCode::Enter if self.page.cursor_row().is_some_and(|row| row.id == THEME_ID) => {
                self.keep_theme();
                true
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ') => {
                self.page_key(key);
                true
            }
            _ => self.move_key(key),
        }
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        let rows = isize::from(wheel.rows);
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => return self.click(ev.column, ev.row),
            MouseEventKind::ScrollUp => self.scroll(-rows),
            MouseEventKind::ScrollDown => self.scroll(rows),
            _ => return false,
        }
        true
    }

    fn press_at(&mut self, at: Option<Position>) {
        self.pressed = at.and_then(|pos| self.target_at(pos));
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        KEYS
    }

    fn takes_esc(&self) -> bool {
        self.page.is_editing() || self.filtering || !self.filter.is_empty() || self.theme_pending()
    }

    fn takes_text(&self) -> bool {
        self.filtering || self.page.is_editing()
    }

    fn on_paste(&mut self, text: &str) -> bool {
        if self.filtering {
            self.filter.push_str(&crate::text::one_line(text));
            self.search_changed();
        }
        self.filtering
    }

    fn lost_focus(&mut self) {
        self.filtering = false;
        self.pressed = None;
    }

    fn slash_filters(&self) -> bool {
        true
    }

    fn slash_searches(&self) -> bool {
        true
    }

    fn clear_search(&mut self) {
        SettingsSide::clear_search(self);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod search_tests;

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;
    use ratatui::layout::Rect;
    use serde_json::json;

    use super::*;
    use crate::prompt_frame::icons::IconMode;
    use crate::settings::{RowKind, SessionKey};
    use crate::theme::Theme;

    fn harness(group: &str, id: &str, value: Value) -> SettingRow {
        SettingRow {
            id: id.into(),
            section: Section::Harness,
            owner: None,
            group: group.into(),
            label: format!("label of {id}"),
            kind: RowKind::Toggle,
            value,
            help: format!("help of {id}"),
            warn: None,
            save: Some(SaveKey::Setting {
                path: id.split('.').map(str::to_owned).collect(),
            }),
        }
    }

    fn session(id: &str, value: Value) -> SettingRow {
        SettingRow {
            id: id.into(),
            section: Section::Session,
            owner: None,
            group: "Session".into(),
            label: format!("label of {id}"),
            kind: RowKind::Toggle,
            value,
            help: format!("help of {id}"),
            warn: None,
            save: Some(SaveKey::Session {
                key: SessionKey::CacheRetention,
            }),
        }
    }

    fn actions() -> SettingRow {
        SettingRow {
            id: "session.actions".into(),
            section: Section::Session,
            owner: None,
            group: "Actions".into(),
            label: String::new(),
            kind: RowKind::Buttons(vec![
                Button {
                    label: "Restart".into(),
                    tone: Tone::Accent,
                    command: "restart".into(),
                },
                Button {
                    label: "Update · 0.2.9".into(),
                    tone: Tone::Ok,
                    command: "update".into(),
                },
            ]),
            value: Value::Null,
            help: "Restart and update.".into(),
            warn: None,
            save: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(tab: &mut SettingsSide, text: &str) {
        for c in text.chars() {
            tab.on_key(key(KeyCode::Char(c)));
        }
    }

    /// The lines under the search field of a tab that leaves them `height` rows: what scrolls, and the help under it.
    fn body_of(tab: &mut SettingsSide, width: u16, height: u16) -> Vec<String> {
        // The field, and its rule in a tab of ten rows or more.
        let head = if height + 2 >= 10 { 2 } else { 1 };
        lines_of(tab, width, height + head).split_off(usize::from(head))
    }

    /// The text of each line of a `width` x `height` render of `tab`.
    fn lines_of(tab: &mut SettingsSide, width: u16, height: u16) -> Vec<String> {
        lines_with(tab, width, height, IconMode::Unicode)
    }

    fn lines_with(tab: &mut SettingsSide, width: u16, height: u16, icons: IconMode) -> Vec<String> {
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: std::time::Instant::now(),
            icons,
        };
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, &cx);
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>())
            .collect()
    }

    fn two_sections() -> SettingsSide {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![
            session("session.cacheRetention", json!(true)),
            harness("View", "tui.bootAnimation", json!(true)),
            harness("Model", "defaultThinkingLevel", json!("medium")),
        ]);
        tab
    }

    fn theme_row(value: &str) -> SettingRow {
        SettingRow {
            kind: RowKind::Choice(vec!["dark".into(), "light".into(), "high-contrast".into()]),
            save: Some(SaveKey::Setting {
                path: vec!["theme".into()],
            }),
            ..harness("View", "theme", json!(value))
        }
    }

    #[test]
    fn the_tab_is_named_settings_and_stays_last() {
        let tab = SettingsSide::new();
        assert_eq!(tab.id(), "settings");
        assert_eq!(tab.title(), "Settings");
        assert!(tab.stays_last());
    }

    #[test]
    fn the_sections_follow_the_row_section() {
        let rows = two_sections();
        let got: Vec<Entry> = entries(rows.rows(), &rows.page.shown_rows());
        assert_eq!(
            got,
            [
                Entry::Heading(Section::Session),
                Entry::Group("Session".into()),
                Entry::Row(0),
                Entry::Heading(Section::Harness),
                Entry::Group("View".into()),
                Entry::Row(1),
                Entry::Group("Model".into()),
                Entry::Row(2),
            ]
        );
    }

    #[test]
    fn the_render_shows_both_headings_and_the_rows_under_them() {
        let mut tab = two_sections();
        let lines = lines_of(&mut tab, 60, 12);
        let at = |text: &str| lines.iter().position(|l| l.contains(text));
        let session = at("Session · this session only").expect("the Session heading");
        let harness = at("Harness · every session").expect("the Harness heading");
        assert!(session < harness);
        let row = at("label of session.cacheRetention").expect("the session row");
        assert!(session < row && row < harness, "the session row is under its heading");
        assert!(at("label of tui.bootAnimation").is_some_and(|line| line > harness));
    }

    #[test]
    fn a_key_on_a_row_changes_it_and_asks_the_app_to_save_it() {
        let mut tab = two_sections();
        assert!(tab.on_key(key(KeyCode::Down)), "the cursor move is the tab's");
        assert_eq!(tab.cursor_index(), Some(1));
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["tui".into(), "bootAnimation".into()],
                },
                value: json!(false),
            })
        );
        assert_eq!(tab.rows()[1].value, json!(false), "the tab holds the new value");
        assert_eq!(tab.take_request(), None, "a request is taken once");
    }

    #[test]
    fn a_session_row_asks_for_a_session_save() {
        let mut tab = two_sections();
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Session {
                    key: SessionKey::CacheRetention,
                },
                value: json!(false),
            })
        );
    }

    #[test]
    fn keys_the_tab_does_not_use_go_on_to_the_prompt() {
        let mut tab = two_sections();
        assert!(!tab.on_key(key(KeyCode::Char('x'))));
        assert!(!tab.on_key(key(KeyCode::Tab)));
        assert_eq!(tab.take_request(), None);
    }

    #[test]
    fn esc_cancels_a_number_edit_and_only_that() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Number {
                min: Some(1.0),
                max: Some(100.0),
                step: 5.0,
                whole: false,
            },
            value: json!(60),
            ..harness("Side panel", "panel.maxWidthPct", json!(60))
        }]);
        assert!(!tab.takes_esc());
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert!(tab.takes_esc(), "an open edit keeps Esc");
        assert!(tab.on_key(key(KeyCode::Esc)));
        assert!(!tab.takes_esc());
        assert_eq!(tab.take_request(), None, "a cancelled edit saves nothing");
    }

    #[test]
    fn a_new_set_of_rows_keeps_the_cursor_on_its_place() {
        let mut tab = two_sections();
        tab.on_key(key(KeyCode::Down));
        tab.on_key(key(KeyCode::Down));
        assert_eq!(tab.cursor_index(), Some(2));
        tab.set_rows(two_sections().rows().to_vec());
        assert_eq!(tab.cursor_index(), Some(2));
        tab.set_rows(vec![harness("View", "tui.bootAnimation", json!(true))]);
        assert_eq!(tab.cursor_index(), Some(0), "clamped to the rows there are");
    }

    #[test]
    fn a_rejected_number_shows_its_error_on_the_last_line_of_the_tab() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Number {
                min: Some(1.0),
                max: Some(100.0),
                step: 5.0,
                whole: false,
            },
            value: json!(60),
            ..harness("Side panel", "panel.maxWidthPct", json!(60))
        }]);
        tab.on_key(key(KeyCode::Enter));
        for c in "150".chars() {
            tab.on_key(key(KeyCode::Char(c)));
        }
        tab.on_key(key(KeyCode::Enter));
        let lines = lines_of(&mut tab, 60, 10);
        assert!(lines[9].contains("must be a number from 1 to 100"), "{lines:?}");
        assert!(
            lines[8].contains("help of"),
            "the help line is above the error: {lines:?}"
        );
    }

    #[test]
    fn a_tab_with_no_rows_says_so() {
        let mut tab = SettingsSide::new();
        assert!(lines_of(&mut tab, 40, 4)[0].contains("No settings."));
    }

    #[test]
    fn slash_filters_the_rows_by_label_group_and_section_and_esc_clears_it() {
        let mut tab = two_sections();
        assert!(tab.on_key(key(KeyCode::Char('/'))));
        assert!(tab.takes_esc(), "the search field keeps Esc");
        type_text(&mut tab, "view");
        assert_eq!(tab.filter(), "view");
        let lines = lines_of(&mut tab, 60, 12);
        assert!(lines[0].starts_with("⌕ [view"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("label of tui.bootAnimation")));
        assert!(!lines.iter().any(|l| l.contains("label of defaultThinkingLevel")));
        assert!(!lines.iter().any(|l| l.contains("label of session.cacheRetention")));
        assert_eq!(tab.cursor_index(), Some(1), "the cursor moves to the first kept row");

        // `view` above is a group's name; a word of a label and a section's name filter too.
        for (query, kept) in [
            ("bootanim", &["tui.bootAnimation"][..]),
            ("harness", &["tui.bootAnimation", "defaultThinkingLevel"][..]),
        ] {
            tab.on_key(key(KeyCode::Esc));
            tab.on_key(key(KeyCode::Char('/')));
            type_text(&mut tab, query);
            let lines = lines_of(&mut tab, 60, 12);
            for id in ["session.cacheRetention", "tui.bootAnimation", "defaultThinkingLevel"] {
                let label = format!("label of {id}");
                assert_eq!(
                    lines.iter().any(|l| l.contains(&label)),
                    kept.contains(&id),
                    "{query}: {lines:?}"
                );
            }
        }

        tab.on_key(key(KeyCode::Esc));
        assert_eq!(tab.filter(), "");
        assert!(!tab.takes_esc());
        assert!(
            lines_of(&mut tab, 60, 12)
                .iter()
                .any(|l| l.contains("label of defaultThinkingLevel"))
        );
    }

    #[test]
    fn enter_leaves_the_filter_and_keeps_the_filtered_list() {
        let mut tab = two_sections();
        tab.on_key(key(KeyCode::Char('/')));
        type_text(&mut tab, "session");
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert_eq!(tab.filter(), "session", "Enter keeps the text");
        assert!(tab.takes_esc(), "a kept filter is still cleared by Esc");
        let lines = lines_of(&mut tab, 60, 12);
        assert!(lines[0].starts_with("⌕ session"), "{lines:?}");
        assert!(!lines[0].contains('['), "not typing any more");
        assert!(!lines.iter().any(|l| l.contains("label of tui.bootAnimation")));
        tab.on_key(key(KeyCode::Char('a')));
        assert_eq!(
            tab.filter(),
            "session",
            "after Enter a letter is the prompt's, not the filter's"
        );
        tab.on_key(key(KeyCode::Esc));
        assert_eq!(tab.filter(), "");
    }

    #[test]
    fn a_filter_that_matches_nothing_says_so() {
        let mut tab = two_sections();
        tab.on_key(key(KeyCode::Char('/')));
        type_text(&mut tab, "zzz");
        assert_eq!(tab.cursor_index(), None);
        assert!(
            lines_of(&mut tab, 60, 12)
                .iter()
                .any(|l| l.contains("No setting matches \"zzz\"."))
        );
    }

    #[test]
    fn the_theme_row_previews_while_the_cursor_moves_and_enter_saves() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![theme_row("dark")]);
        assert!(tab.on_key(key(KeyCode::Right)));
        assert_eq!(tab.take_request(), Some(ViewRequest::PreviewTheme("light".into())));
        assert!(tab.takes_esc(), "a preview is undone by Esc");
        assert_eq!(tab.rows()[0].value, json!("light"));
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["theme".into()],
                },
                value: json!("light"),
            }),
            "Enter keeps the theme and saves it, without moving on to the next one"
        );
        assert!(!tab.takes_esc(), "kept: nothing to undo");
        assert_eq!(tab.rows()[0].value, json!("light"));
    }

    #[test]
    fn esc_restores_the_saved_theme() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![theme_row("dark")]);
        tab.on_key(key(KeyCode::Right));
        tab.take_request();
        assert!(tab.on_key(key(KeyCode::Esc)));
        assert_eq!(tab.take_request(), Some(ViewRequest::PreviewTheme("dark".into())));
        assert_eq!(tab.rows()[0].value, json!("dark"));
        assert!(!tab.takes_esc());
        assert!(
            !tab.on_key(key(KeyCode::Esc)),
            "nothing left to undo: the prompt gets Esc"
        );
    }

    #[test]
    fn the_glyph_row_switches_the_tier_and_saves_it_to_the_user_file() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Choice(vec!["nerd".into(), "unicode".into(), "ascii".into()]),
            save: Some(SaveKey::UserSetting {
                path: vec!["status-line".into(), "icons".into()],
            }),
            ..harness("View", "status-line.icons", json!("nerd"))
        }]);
        // The tiers are nerd, unicode, ascii: left from nerd wraps to ascii.
        tab.on_key(key(KeyCode::Left));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SetGlyphs {
                save: SaveKey::UserSetting {
                    path: vec!["status-line".into(), "icons".into()],
                },
                mode: Some(IconMode::Ascii),
            })
        );
    }

    #[test]
    fn choosing_auto_in_the_glyphs_row_saves_auto() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Choice(vec!["auto".into(), "nerd".into(), "unicode".into()]),
            save: Some(SaveKey::UserSetting {
                path: vec!["status-line".into(), "icons".into()],
            }),
            ..harness("View", "status-line.icons", json!("nerd"))
        }]);
        tab.on_key(key(KeyCode::Left));
        assert!(matches!(
            tab.take_request(),
            Some(ViewRequest::SetGlyphs { mode: None, .. })
        ));
    }

    #[test]
    fn a_button_press_runs_its_command_and_left_right_move_between_the_buttons() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions()]);
        assert_eq!(tab.page.button(), 0);
        tab.on_key(key(KeyCode::Right));
        assert_eq!(tab.page.button(), 1, "right moves to Update");
        tab.on_key(key(KeyCode::Right));
        assert_eq!(tab.page.button(), 1, "and stops at the last button");
        assert_eq!(tab.take_request(), None, "moving is not a press");
        tab.on_key(key(KeyCode::Enter));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("update".into())));
        tab.on_key(key(KeyCode::Left));
        tab.on_key(key(KeyCode::Enter));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("restart".into())));
    }

    #[test]
    fn the_action_bar_draws_both_buttons_and_the_focus_is_reverse_video() {
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: std::time::Instant::now(),
            icons: IconMode::Unicode,
        };
        let button = Button {
            label: "Restart".into(),
            tone: Tone::Accent,
            command: "/restart".into(),
        };
        let filled = |token| theme.fg(token).add_modifier(Modifier::REVERSED | Modifier::BOLD);
        assert_eq!(button_span(&button, false, &cx).style, filled(Token::Accent));
        assert_eq!(button_span(&button, true, &cx).style, filled(Token::Text));

        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions()]);
        let lines = lines_of(&mut tab, 60, 4);
        assert!(
            lines
                .iter()
                .any(|l| l.contains(" Restart ") && l.contains("[Update · 0.2.9]")),
            "{lines:?}"
        );
    }

    /// The host's update row: the check button.
    fn update_row() -> SettingRow {
        SettingRow {
            id: UPDATE_ID.into(),
            kind: RowKind::Buttons(vec![Button {
                label: "Check for new version".into(),
                tone: Tone::Ok,
                command: "update check".into(),
            }]),
            help: "Running 0.2.11.".into(),
            ..actions()
        }
    }

    #[test]
    fn the_update_button_checks_until_a_newer_release_is_found() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![update_row()]);
        let lines = lines_of(&mut tab, 40, 4).join("\n");
        assert!(lines.contains("[Check for new version]"), "{lines}");
        assert!(!lines.contains('●') && !lines.contains("Update"), "{lines}");
        tab.on_key(key(KeyCode::Enter));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("update check".into())));

        tab.set_update(Some("0.2.12".into()));
        // The host sends the rows again (with its check button) after many things: the offer stays.
        tab.set_rows(vec![update_row()]);
        let lines = lines_of(&mut tab, 40, 4).join("\n");
        assert!(lines.contains("● [Update to 0.2.12]"), "{lines}");
        assert!(!lines.contains("Check for new version"), "{lines}");
        assert!(lines.contains("0.2.12: Enter installs"), "{lines}");
        assert!(
            lines_with(&mut tab, 40, 4, IconMode::Ascii)
                .join("\n")
                .contains("* [Update to 0.2.12]")
        );
        tab.on_key(key(KeyCode::Enter));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("update".into())));

        // A narrow panel gets shorter labels, whole.
        let narrow = lines_of(&mut tab, 22, 4).join("\n");
        assert!(narrow.contains("● [Update 0.2.12]"), "{narrow}");
        tab.set_update(None);
        let narrow = lines_of(&mut tab, 22, 4).join("\n");
        assert!(narrow.contains("[Check version]"), "{narrow}");
        let lines = lines_of(&mut tab, 40, 4).join("\n");
        assert!(
            lines.contains("[Check for new version]") && !lines.contains('●'),
            "{lines}"
        );
    }

    /// The operator's case (2026-12-22): a phone held the pane at 98 columns, so the panel was 29 wide, and labels and
    /// values were cut. A value that does not fit beside its label goes under it; a long label or value wraps; nothing is
    /// cut at 29 or 22 columns.
    #[test]
    fn a_narrow_panel_shows_every_label_value_and_button_whole() {
        let long = |id: &str, label: &str, value: &str| SettingRow {
            label: label.into(),
            kind: RowKind::Choice(vec![value.into()]),
            help: "The model that answers in this session, and every one after it.".into(),
            ..harness("Voice", id, json!(value))
        };
        for cols in [29_u16, 22] {
            let mut tab = SettingsSide::new();
            let model = SettingRow {
                label: "Model".into(),
                value: json!("anthropic/claude-opus-5-5"),
                ..actions()
            };
            tab.set_rows(vec![
                actions(),
                model,
                long("a", "Model in use", "anthropic/claude-opus-5-5"),
                long("b", "Barge-in without cancellation", "off"),
                long("c", "Speech-to-text server", "not set"),
            ]);
            // The cursor on a row with a long help, which shows under the list.
            lines_of(&mut tab, cols, 40);
            tab.on_key(key(KeyCode::Down));
            tab.on_key(key(KeyCode::Down));
            // Wrapped lines are joined with their indents and breaks removed.
            let squeeze = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            let shown = squeeze(&lines_of(&mut tab, cols, 40).concat());
            for whole in [
                "Session·thissessiononly",
                "[Update·0.2.9]",
                "Restart",
                "‹anthropic/claude-opus-5-5›",
                "Modelanthropic/claude-opus-5-5",
                "Barge-inwithoutcancellation",
                "‹off›",
                "Speech-to-textserver",
                "‹notset›",
                "andeveryoneafterit.",
            ] {
                assert!(
                    shown.contains(&squeeze(whole)),
                    "{cols}: {whole} is not whole in {shown}"
                );
            }
        }
    }

    /// A name longer than ten letters was cut there, with the text or the button right behind it: "Wake phrasHey spidair".
    #[test]
    fn the_name_of_a_row_with_a_text_or_a_button_is_whole_at_every_width() {
        let rows = [
            ("Echo canceller", "not checked", None),
            ("Where transcripts are kept", "the session file only", None),
            ("Speech-to-text server", "not set", Some("Test voice")),
            ("Model", "a/b", Some("Change")),
        ];
        for cols in 12..90 {
            let mut tab = SettingsSide::new();
            let made = rows.iter().map(|(label, value, press)| SettingRow {
                label: (*label).into(),
                kind: RowKind::Buttons(press.iter().map(|label| button(label)).collect()),
                ..harness("Voice", label, json!(value))
            });
            tab.set_rows(made.collect());
            lines_of(&mut tab, cols, 40);
            for (index, (label, value, press)) in rows.iter().enumerate() {
                let lines = tab.row_layout(index);
                let words: Vec<String> = lines
                    .iter()
                    .flat_map(|line| texts(line))
                    .flat_map(|part| part.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
                    .filter(|word| word != "›")
                    .collect();
                let mut wanted: Vec<String> = [*label, *value].join(" ").split(' ').map(str::to_owned).collect();
                wanted.extend(
                    press
                        .iter()
                        .flat_map(|p| format!("[{p}]").split(' ').map(str::to_owned).collect::<Vec<_>>()),
                );
                assert!(cols < 24 || words == wanted, "{cols}: {lines:?}");
                let widest = lines.iter().map(|line| width(&texts(line).concat())).max();
                assert!(widest <= Some(usize::from(cols)), "{cols}: {lines:?}");
            }
        }
        // Short names keep a column of their own; a long one has two spaces after it. Without a button the text is a value.
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![
            SettingRow {
                label: "Model".into(),
                kind: RowKind::Buttons(vec![button("Change")]),
                ..harness("Voice", "m", json!("a/b"))
            },
            SettingRow {
                label: "Speech server".into(),
                kind: RowKind::Buttons(vec![button("Test")]),
                ..harness("Voice", "s", json!("not set"))
            },
            SettingRow {
                label: "Wake phrase".into(),
                kind: RowKind::Buttons(Vec::new()),
                ..harness("Voice", "w", json!("Hey spidair"))
            },
        ]);
        lines_of(&mut tab, 40, 20);
        assert_eq!(
            texts(&tab.row_layout(0)[0])
                .concat()
                .trim_start_matches('›')
                .trim_start(),
            "Model     a/b [Change]"
        );
        assert_eq!(texts(&tab.row_layout(1)[0]).concat(), "  Speech server  not set [Test]");
        assert_eq!(
            texts(&tab.row_layout(2)[0]).concat(),
            format!("  Wake phrase{}Hey spidair", " ".repeat(15))
        );
    }

    /// The text of each part of a laid-out line.
    fn texts(line: &[Part]) -> Vec<String> {
        line.iter()
            .map(|part| match part {
                Part::Label(text) | Part::Value(text) | Part::Gap(text) | Part::Text(text) => text.clone(),
                Part::Dot => "●".into(),
                Part::Button(_, button) => format!("[{}]", button.label),
            })
            .collect()
    }

    fn button(label: &str) -> Button {
        Button {
            label: label.into(),
            tone: Tone::Ok,
            command: "c".into(),
        }
    }

    #[test]
    fn a_button_goes_to_the_next_line_only_when_it_does_not_fit_with_its_pads_and_dot() {
        let flow = |used: usize, cols: usize, buttons: &[(&str, bool)]| {
            let mut flow = Flow {
                lines: Vec::new(),
                line: Vec::new(),
                used,
                cols,
            };
            for (at, (label, dot)) in buttons.iter().enumerate() {
                flow.button(at, button(label), *dot, 2);
            }
            flow.lines.len()
        };
        // Four columns used, a space, "[abcde]": 12 columns; with the dot and its space 14.
        assert_eq!(flow(4, 12, &[("abcde", false)]), 0);
        assert_eq!(flow(4, 11, &[("abcde", false)]), 1);
        assert_eq!(flow(4, 14, &[("abcde", true)]), 0);
        assert_eq!(flow(4, 13, &[("abcde", true)]), 1);
        // A line with only the marker keeps a button that is too wide, rather than start an empty line.
        assert_eq!(flow(2, 6, &[("abcdefgh", false)]), 0);
        // The second button counts the first: 4 + 6 + 6 = 16.
        assert_eq!(flow(4, 16, &[("abc", false), ("abc", false)]), 0);
        assert_eq!(flow(4, 15, &[("abc", false), ("abc", false)]), 1);
    }

    #[test]
    fn a_text_under_its_label_leaves_room_for_the_button_beside_it() {
        let mut flow = Flow {
            lines: Vec::new(),
            line: Vec::new(),
            used: 12,
            cols: 16,
        };
        // Ten columns do not fit beside the label: the text goes under it at two columns, and "[Go]" after it (2 + 10 + 5).
        flow.text("abcdefghij");
        flow.button(0, button("Go"), false, 2);
        flow.cols = 17;
        assert_eq!(
            flow.lines.len(),
            2,
            "the label, then the text and the button that no longer fit at 16"
        );
        let mut flow = Flow {
            lines: Vec::new(),
            line: Vec::new(),
            used: 12,
            cols: 17,
        };
        flow.text("abcdefghij");
        flow.button(0, button("Go"), false, 2);
        assert_eq!(
            flow.lines.len(),
            1,
            "the text and the button share the line: {:?}",
            texts(&flow.line)
        );
    }

    #[test]
    fn a_text_beside_its_label_is_kept_there_and_counts_for_the_button() {
        let mut flow = Flow {
            lines: Vec::new(),
            line: Vec::new(),
            used: 4,
            cols: 12,
        };
        flow.text("abc");
        // 4 used, the text's 3 and " [Go]": 12 columns, one line.
        flow.button(0, button("Go"), false, 2);
        assert_eq!(flow.lines.len(), 0);
        assert_eq!(texts(&flow.line), ["abc", " ", "[Go]"]);
        let mut flow = Flow {
            lines: Vec::new(),
            line: Vec::new(),
            used: 12,
            cols: 16,
        };
        flow.text("abc");
        assert_eq!(flow.lines.len(), 0, "15 of 16 columns: it stays beside the label");
    }

    #[test]
    fn a_value_on_the_line_of_its_label_ends_one_column_short_of_the_edge() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![harness("View", "a", json!(false))]);
        tab.cols = 30;
        let line = texts(&tab.row_layout(0)[0]).concat();
        assert_eq!(line, format!("{:<25} off", "› label of a"));
    }

    #[test]
    fn a_long_value_breaks_after_a_slash_and_only_when_it_does_not_fit() {
        assert_eq!(wrapped_value("abc/def", 7), ["abc/def"]);
        assert_eq!(wrapped_value("abc/defg", 7), ["abc/", "defg"]);
        assert_eq!(wrapped_value("aa/bb/cc/dd", 4), ["aa/", "bb/", "cc/", "dd"]);
        // A leading slash is no place to break: the path is cut by columns.
        assert_eq!(wrapped_value("/abcdefghij", 5), ["/abcd", "efghi", "j"]);
    }

    /// `row_height`, which every frame uses to place the window, says what `row_layout` draws at every width.
    #[test]
    fn the_height_of_every_row_is_the_lines_it_draws_at_every_width() {
        let mut tab = SettingsSide::new();
        let model = SettingRow {
            label: "Model".into(),
            value: json!("anthropic/claude-opus-5-5"),
            ..actions()
        };
        tab.set_rows(vec![
            model,
            update_row(),
            actions(),
            harness("View", "a", json!(true)),
            SettingRow {
                owner: Some("brave-search".into()),
                ..harness("View", "bb", json!(false))
            },
            theme_row("high-contrast"),
            SettingRow {
                label: "x".into(),
                ..theme_row("high-contrast")
            },
            SettingRow {
                label: "pinned".into(),
                kind: RowKind::Pin,
                value: json!(""),
                ..harness("View", "pin", json!(""))
            },
        ]);
        let rows = tab.page.rows().len();
        let cases = [IconMode::Unicode, IconMode::Ascii]
            .into_iter()
            .flat_map(|icons| (8..=60).map(move |cols| (icons, cols)));
        for (icons, cols) in cases {
            (tab.icons, tab.cols) = (icons, cols);
            let heights: Vec<usize> = (0..rows).map(|index| tab.row_height(index)).collect();
            let drawn: Vec<usize> = (0..rows).map(|index| tab.row_layout(index).len()).collect();
            assert_eq!(heights, drawn, "at {cols} columns");
        }
    }

    #[test]
    fn a_value_that_would_fill_the_line_to_its_last_column_goes_under_its_label() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![harness("View", "a", json!(false))]);
        // "  label of a" is 12 columns and "off" 3: one line needs a space between them, 16.
        tab.cols = 15;
        assert_eq!(tab.row_layout(0).len(), 2);
        tab.cols = 16;
        assert_eq!(tab.row_layout(0).len(), 1);
    }

    #[test]
    fn a_toggle_that_is_on_is_drawn_in_the_success_colour_and_one_that_is_off_is_not() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![
            harness("View", "a", json!(true)),
            harness("View", "b", json!(false)),
        ]);
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: std::time::Instant::now(),
            icons: IconMode::Unicode,
        };
        let area = Rect::new(0, 0, 30, 8);
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, &cx);
        let colour = |value: &str| {
            (0..area.height)
                .find_map(|y| {
                    let line: String = (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect();
                    let at = line.trim_end().strip_suffix(&format!(" {value}"))?.chars().count() + 1;
                    Some(buf[(u16::try_from(at).unwrap(), y)].fg)
                })
                .unwrap_or_else(|| panic!("no row ends in {value}"))
        };
        assert_eq!(Some(colour("on")), theme.fg(Token::Success).fg);
        assert_eq!(Some(colour("off")), theme.fg(Token::Text).fg);
    }

    fn with_help(id: &str, help: &str, warn: Option<&str>) -> SettingRow {
        SettingRow {
            help: help.into(),
            warn: warn.map(str::to_owned),
            ..harness("View", id, json!(true))
        }
    }

    #[test]
    fn the_detail_takes_the_lines_its_help_and_warning_need_and_at_most_a_third() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![with_help("a", "aaaa bbbb cccc dddd", Some("warn"))]);
        // Two lines of help at ten columns, and one of warning.
        assert_eq!(tab.detail_lines(Rect::new(0, 0, 10, 30)), 3);
        tab.set_rows(vec![with_help("a", &"word ".repeat(30), None)]);
        assert_eq!(tab.detail_lines(Rect::new(0, 0, 10, 30)), MAX_DETAIL_LINES);
        assert_eq!(tab.detail_lines(Rect::new(0, 0, 10, 6)), DETAIL_LINES);
    }

    #[test]
    fn the_warning_keeps_its_line_under_a_help_longer_than_the_detail() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![with_help("a", &"word ".repeat(30), Some("mind this"))]);
        let lines = lines_of(&mut tab, 20, 30);
        assert!(lines[29].contains("mind this"), "{lines:?}");
        assert!(lines[26].starts_with("word"), "{lines:?}");
    }

    #[test]
    fn an_area_as_tall_as_the_detail_still_shows_it() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![with_help("a", "the help", None)]);
        assert!(body_of(&mut tab, 30, 2)[0].contains("the help"));
    }

    /// A row that takes three lines is all in view when the cursor is on it, with the line above it.
    #[test]
    fn a_tall_row_under_the_cursor_is_seen_whole() {
        let mut tab = SettingsSide::new();
        let mut rows: Vec<SettingRow> = (0..20)
            .map(|i| harness("View", &format!("r{i:02}"), json!(true)))
            .collect();
        rows[10] = SettingRow {
            label: "alpha bravo charlie delta".into(),
            ..harness("View", "tall", json!(true))
        };
        tab.set_rows(rows);
        // Six lines: four of list and two of help.
        body_of(&mut tab, 20, 6);
        for _ in 0..10 {
            tab.on_key(key(KeyCode::Down));
        }
        assert_eq!(tab.row_height(10), 3);
        let shown = body_of(&mut tab, 20, 6);
        assert!(shown[0].contains("r09"), "{shown:?}");
        assert!(shown[1].contains("alpha bravo"), "{shown:?}");
        assert!(shown[3].trim_end().ends_with("on"), "{shown:?}");
    }

    #[test]
    fn with_a_filter_on_the_last_row_is_still_above_the_help() {
        let mut tab = long_tab(30);
        lines_of(&mut tab, 40, 10);
        type_text(&mut tab, "/label");
        tab.on_key(key(KeyCode::Enter));
        tab.on_key(key(KeyCode::End));
        let shown = lines_of(&mut tab, 40, 10);
        assert!(shown[7].contains("r29"), "{shown:?}");
    }

    #[test]
    fn a_label_that_just_fits_stays_whole() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![update_row()]);
        // Two columns of marker, a space, then the 23 of the button.
        assert!(lines_of(&mut tab, 26, 4).concat().contains("[Check for new version]"));
        assert!(lines_of(&mut tab, 25, 4).concat().contains("[Check version]"));
    }

    /// Whether the cell where `text` starts is drawn in reverse video (how a focused button is told apart).
    fn reversed(tab: &mut SettingsSide, text: &str) -> bool {
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: std::time::Instant::now(),
            icons: IconMode::Unicode,
        };
        let area = Rect::new(0, 0, 60, 6);
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, &cx);
        for y in 0..area.height {
            let line: String = (0..area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect();
            if let Some((before, _)) = line.split_once(text) {
                let x = u16::try_from(before.chars().count()).unwrap();
                let style = buf[(x, y)].style();
                return style.fg == theme.fg(Token::Text).fg && style.add_modifier.contains(Modifier::REVERSED);
            }
        }
        panic!("{text} is not on screen");
    }

    #[test]
    fn only_the_button_under_the_cursor_is_drawn_as_focused() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions(), update_row()]);
        assert!(reversed(&mut tab, "Restart"));
        assert!(!reversed(&mut tab, "[Update"), "the other button of the row");
        assert!(!reversed(&mut tab, "[Check"), "a button of another row");
        tab.on_key(key(KeyCode::Right));
        assert!(reversed(&mut tab, "[Update"));
        assert!(!reversed(&mut tab, "Restart"));
    }

    #[test]
    fn an_extension_row_has_the_plug_in_its_glyph_tier_and_no_row_of_the_core_has_one() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![
            SettingRow {
                owner: Some("brave-search".into()),
                ..harness("Web search", "web-search.brave", json!(true))
            },
            harness("View", "tui.bootAnimation", json!(true)),
        ]);
        let unicode = lines_with(&mut tab, 60, 8, IconMode::Unicode);
        assert!(
            unicode.iter().any(|l| l.contains("label of web-search.brave ⌁")),
            "{unicode:?}"
        );
        assert!(
            unicode
                .iter()
                .any(|l| l.contains("label of tui.bootAnimation") && !l.contains('⌁'))
        );
        let ascii = lines_with(&mut tab, 60, 8, IconMode::Ascii);
        assert!(
            ascii.iter().any(|l| l.contains("label of web-search.brave [ext]")),
            "{ascii:?}"
        );
        let nerd = lines_with(&mut tab, 60, 8, IconMode::Nerd);
        assert!(nerd.iter().any(|l| l.contains('\u{f1e6}')), "{nerd:?}");
    }

    /// The cell where `needle` starts on the drawn lines, and its row.
    fn cell_of(lines: &[String], needle: &str) -> (u16, u16) {
        let y = lines
            .iter()
            .position(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} is on the screen: {lines:?}"));
        let x = lines[y]
            .split_once(needle)
            .unwrap_or_else(|| panic!("{needle} in {:?}", lines[y]))
            .0
            .chars()
            .count();
        (u16::try_from(x).expect("a column"), u16::try_from(y).expect("a row"))
    }

    fn click_at(tab: &mut SettingsSide, width: u16, height: u16, column: u16, row: u16) -> bool {
        tab.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            Rect::new(0, 0, width, height),
            Wheel::default(),
        )
    }

    #[test]
    fn a_click_on_a_toggle_row_turns_it_over_like_enter() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![harness("View", "tui.bootAnimation", json!(true))]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "label of tui.bootAnimation");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert_eq!(tab.cursor_index(), Some(0));
        assert_eq!(tab.rows()[0].value, json!(false));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["tui".into(), "bootAnimation".into()],
                },
                value: json!(false),
            })
        );
    }

    #[test]
    fn a_click_on_a_choice_row_steps_it_like_enter() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Choice(vec!["a".into(), "b".into(), "c".into()]),
            value: json!("a"),
            ..harness("View", "pick", json!("a"))
        }]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "label of pick");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert_eq!(tab.rows()[0].value, json!("b"));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["pick".into()],
                },
                value: json!("b"),
            })
        );
    }

    #[test]
    fn a_click_on_a_number_row_opens_the_edit_like_enter() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            kind: RowKind::Number {
                min: Some(1.0),
                max: Some(100.0),
                step: 5.0,
                whole: false,
            },
            value: json!(60),
            ..harness("Side panel", "panel.maxWidthPct", json!(60))
        }]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "label of panel.maxWidthPct");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert!(tab.page.is_editing(), "the edit is open");
        type_text(&mut tab, "75");
        assert!(tab.on_key(key(KeyCode::Enter)));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["panel".into(), "maxWidthPct".into()],
                },
                value: json!(75),
            })
        );
    }

    #[test]
    fn a_click_on_a_button_presses_that_button_and_no_other() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions()]);
        let lines = lines_of(&mut tab, 60, 6);
        let (x, y) = cell_of(&lines, "Restart");
        assert!(click_at(&mut tab, 60, 6, x, y));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("restart".into())));
        let lines = lines_of(&mut tab, 60, 6);
        let (x, y) = cell_of(&lines, "Update · 0.2.9");
        assert!(click_at(&mut tab, 60, 6, x, y));
        assert_eq!(tab.page.button(), 1, "the clicked button has the focus");
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("update".into())));
    }

    #[test]
    fn a_click_on_the_change_button_of_the_model_row_runs_model() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            id: "session.model".into(),
            group: "Model".into(),
            label: "Model".into(),
            kind: RowKind::Buttons(vec![Button {
                label: "Change…".into(),
                tone: Tone::Accent,
                command: "model".into(),
            }]),
            value: json!("anthropic/claude-opus-5-5"),
            help: "The model of this session.".into(),
            ..actions()
        }]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "Change…");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("model".into())));
    }

    #[test]
    fn a_click_on_a_button_row_outside_its_buttons_selects_and_runs_nothing() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions()]);
        let lines = lines_of(&mut tab, 60, 6);
        let (_, y) = cell_of(&lines, "Restart");
        assert!(click_at(&mut tab, 60, 6, 59, y), "the end of the row is the row's");
        assert_eq!(tab.take_request(), None, "no button was pressed");
        assert_eq!(tab.cursor_index(), Some(0));
    }

    #[test]
    fn a_click_on_a_pin_row_removes_it_like_enter() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            id: "files.pin.0".into(),
            section: Section::Harness,
            owner: None,
            group: "Files".into(),
            label: "pinned folder".into(),
            kind: RowKind::Pin,
            value: json!("/tmp/one"),
            help: "pinned".into(),
            warn: None,
            save: None,
        }]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "pinned folder");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Pins {
                    before: vec!["/tmp/one".into()],
                },
                value: json!([]),
            })
        );
        assert_eq!(tab.rows()[0].id, "files.pins.none");
    }

    #[test]
    fn a_click_on_the_theme_row_keeps_it_like_enter() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![theme_row("dark")]);
        let lines = lines_of(&mut tab, 60, 8);
        let (x, y) = cell_of(&lines, "label of theme");
        assert!(click_at(&mut tab, 60, 8, x, y));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["theme".into()],
                },
                value: json!("dark"),
            })
        );
    }

    #[test]
    fn a_click_on_a_filtered_row_acts_and_leaves_the_field() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![
            harness("View", "tui.bootAnimation", json!(true)),
            harness("View", "panel.autoOpenBrowser", json!(false)),
        ]);
        lines_of(&mut tab, 60, 10);
        tab.on_key(key(KeyCode::Char('/')));
        type_text(&mut tab, "boot");
        let lines = lines_of(&mut tab, 60, 10);
        assert!(!lines.iter().any(|l| l.contains("autoOpenBrowser")));
        let (x, y) = cell_of(&lines, "label of tui.bootAnimation");
        assert!(tab.takes_text(), "the field has the keys before the click");
        assert!(click_at(&mut tab, 60, 10, x, y));
        assert!(!tab.takes_text(), "the click took the keys out of the field");
        assert_eq!(tab.filter(), "boot", "the search stays active");
        assert_eq!(tab.rows()[0].value, json!(false));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["tui".into(), "bootAnimation".into()],
                },
                value: json!(false),
            })
        );
    }

    #[test]
    fn a_click_on_a_scrolled_list_hits_the_row_it_is_drawn_on() {
        let mut tab = long_tab(30);
        for _ in 0..14 {
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
        }
        let lines = lines_of(&mut tab, 40, 12);
        let y = lines
            .iter()
            .position(|line| line.contains("label of r"))
            .expect("a row is on the screen");
        let drawn = lines[y].clone();
        let y = u16::try_from(y).expect("a row");
        let id = drawn
            .split("label of ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("a row id")
            .to_owned();
        let index: usize = id.strip_prefix('r').expect("rNN").parse().expect("a row number");
        assert!(y > 0, "the list is scrolled (its first line is not the first row)");
        assert!(click_at(&mut tab, 40, 12, 3, y));
        assert_eq!(tab.rows()[index].value, json!(true), "the clicked row {id}");
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting { path: vec![id] },
                value: json!(true),
            })
        );
    }

    #[test]
    fn a_click_on_a_wrapped_row_works_on_any_of_its_lines() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![SettingRow {
            label: "a very long setting label that wraps onto several lines at a narrow width".into(),
            ..harness("View", "long", json!(true))
        }]);
        let lines = lines_of(&mut tab, 22, 14);
        let (x, y) = cell_of(&lines, "narrow");
        assert!(click_at(&mut tab, 22, 14, x, y));
        assert_eq!(tab.rows()[0].value, json!(false));
        assert_eq!(
            tab.take_request(),
            Some(ViewRequest::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["long".into()],
                },
                value: json!(false),
            })
        );
    }

    #[test]
    fn a_click_on_empty_space_or_a_heading_is_not_a_row() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![harness("View", "a", json!(true))]);
        let lines = lines_of(&mut tab, 40, 12);
        let (_, heading) = cell_of(&lines, "Harness · every session");
        assert!(!click_at(&mut tab, 40, 12, 4, heading), "a heading is not a row");
        assert!(!click_at(&mut tab, 40, 12, 4, 11), "the detail is not a row");
        assert_eq!(tab.take_request(), None);
        assert_eq!(tab.rows()[0].value, json!(true));
    }

    #[test]
    fn a_held_button_lights_the_row_and_releasing_clears_it() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![harness("View", "a", json!(true))]);
        let lines = lines_of(&mut tab, 40, 10);
        let (x, y) = cell_of(&lines, "label of a");
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: std::time::Instant::now(),
            icons: IconMode::Unicode,
        };
        let area = Rect::new(0, 0, 40, 10);
        tab.press_at(Some(Position::new(x, y)));
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, &cx);
        assert_eq!(buf[(x, y)].bg, theme.color(Token::SelectedBg), "the held row is lit");
        tab.press_at(None);
        let mut buf = Buffer::empty(area);
        tab.render(area, &mut buf, &cx);
        assert_ne!(buf[(x, y)].bg, theme.color(Token::SelectedBg));
    }

    #[test]
    fn the_wheel_scrolls_past_a_wrapped_cursor_row() {
        let mut tab = SettingsSide::new();
        let mut rows: Vec<SettingRow> = (0..12)
            .map(|i| harness("View", &format!("r{i:02}"), json!(false)))
            .collect();
        rows[0].label = "a setting name long enough to wrap over several lines in a narrow column".into();
        tab.set_rows(rows);
        let area = Rect::new(0, 0, 20, 12);
        let mut before = lines_of(&mut tab, 20, 12);
        for step in 0..6 {
            assert!(tab.on_mouse(
                MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 3,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                },
                area,
                Wheel::default(),
            ));
            let after = lines_of(&mut tab, 20, 12);
            assert_ne!(after, before, "wheel step {step} moved the window");
            before = after;
        }
        assert_eq!(
            tab.cursor_index(),
            Some(1),
            "the wrapped row no longer holds the cursor after it scrolls"
        );
    }

    #[test]
    fn the_wheel_up_takes_the_nearest_row_above() {
        let mut tab = long_tab(30);
        on_screen(&mut tab, 12);
        assert!(tab.on_key(key(KeyCode::End)));
        assert_eq!(tab.cursor_index(), Some(29));
        on_screen(&mut tab, 12);
        assert!(wheel(&mut tab, MouseEventKind::ScrollUp, 1));
        on_screen(&mut tab, 12);
        assert_eq!(tab.cursor_index(), Some(28), "the nearest row above the window");
    }

    #[test]
    fn a_button_that_ends_exactly_at_the_column_edge_takes_a_click_on_its_last_cell() {
        let mut tab = SettingsSide::new();
        let label = "B".repeat(25);
        tab.set_rows(vec![SettingRow {
            label: String::new(),
            kind: RowKind::Buttons(vec![Button {
                label: label.clone(),
                tone: Tone::Accent,
                command: "edge".into(),
            }]),
            value: Value::Null,
            ..actions()
        }]);
        let lines = lines_of(&mut tab, 30, 8);
        let y = lines
            .iter()
            .position(|line| line.contains(&label))
            .expect("the button is on the screen");
        assert!(
            lines[y].trim_end().ends_with(&label),
            "the button ends at the right edge: {:?}",
            lines[y]
        );
        assert!(
            click_at(&mut tab, 30, 8, 29, u16::try_from(y).expect("a row")),
            "the last cell of the button is the button's"
        );
        assert_eq!(tab.take_request(), Some(ViewRequest::RunCommand("edge".into())));
    }

    #[test]
    fn focus_button_refuses_an_index_one_past_the_last_button() {
        let mut tab = SettingsSide::new();
        tab.set_rows(vec![actions()]);
        assert!(tab.page.focus_button(1), "Update is the second of two buttons");
        assert!(!tab.page.focus_button(2), "there is no third button");
        assert_eq!(tab.page.button(), 1, "the focus stays on the last button");
    }

    /// A list of `n` harness rows (`r00`, `r01`, …) in groups of five: taller than the windows below.
    fn long_tab(n: usize) -> SettingsSide {
        let rows = (0..n)
            .map(|i| harness(&format!("Group {}", i / 5), &format!("r{i:02}"), json!(false)))
            .collect();
        let mut tab = SettingsSide::new();
        tab.set_rows(rows);
        tab
    }

    fn wheel(tab: &mut SettingsSide, kind: MouseEventKind, rows: u8) -> bool {
        let ev = MouseEvent {
            kind,
            column: 3,
            row: 3,
            modifiers: KeyModifiers::NONE,
        };
        let step = Wheel {
            rows,
            ..Wheel::default()
        };
        tab.on_mouse(ev, Rect::new(0, 0, 40, 12), step)
    }

    /// The rows on screen, and that the cursor's row is one of them.
    fn on_screen(tab: &mut SettingsSide, height: u16) -> Vec<String> {
        let lines = body_of(tab, 40, height);
        let list = &lines[..usize::from(height - DETAIL_LINES)];
        assert!(
            list.iter().any(|line| line.contains('›')),
            "the cursor is in view: {list:?}"
        );
        list.iter()
            .filter_map(|line| line.split("label of ").nth(1))
            .map(|rest| rest.chars().take(3).collect())
            .collect()
    }

    #[test]
    fn the_wheel_scrolls_the_list_at_once_and_reaches_both_ends() {
        let mut tab = long_tab(30);
        assert_eq!(on_screen(&mut tab, 12).first().map(String::as_str), Some("r00"));
        // The section heading leaves with the first event, the group's with the second: no dead events at the top.
        let before = body_of(&mut tab, 40, 12);
        assert!(wheel(&mut tab, MouseEventKind::ScrollDown, 1));
        let after = body_of(&mut tab, 40, 12);
        assert_eq!(
            after[..8].iter().map(|l| l.replace('›', " ")).collect::<Vec<_>>(),
            before[1..9].iter().map(|l| l.replace('›', " ")).collect::<Vec<_>>()
        );
        assert_eq!(tab.cursor_index(), Some(0), "the cursor stays while its row is in view");
        assert!(wheel(&mut tab, MouseEventKind::ScrollDown, 3));
        assert_eq!(on_screen(&mut tab, 12).first().map(String::as_str), Some("r02"));
        assert_eq!(tab.cursor_index(), Some(2), "then it goes along");
        for _ in 0..60 {
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
            on_screen(&mut tab, 12);
        }
        assert_eq!(on_screen(&mut tab, 12).last().map(String::as_str), Some("r29"));
        for _ in 0..60 {
            wheel(&mut tab, MouseEventKind::ScrollUp, 1);
            on_screen(&mut tab, 12);
        }
        assert!(
            body_of(&mut tab, 40, 12)[0].contains("Harness"),
            "the top again, with its heading"
        );
    }

    #[test]
    fn page_keys_move_a_window_and_home_and_end_go_to_the_ends() {
        let mut tab = long_tab(30);
        on_screen(&mut tab, 12);
        assert!(tab.on_key(key(KeyCode::PageDown)));
        // Ten lines of list: nine lines down from r00 (line 2) is line 11, r08 (the heading of Group 1 is line 7).
        assert_eq!(tab.cursor_index(), Some(8));
        on_screen(&mut tab, 12);
        assert!(tab.on_key(key(KeyCode::PageUp)));
        assert_eq!(tab.cursor_index(), Some(0));
        assert!(tab.on_key(key(KeyCode::End)));
        assert_eq!(tab.cursor_index(), Some(29));
        assert_eq!(on_screen(&mut tab, 12).last().map(String::as_str), Some("r29"));
        assert!(
            tab.on_key(key(KeyCode::PageDown)),
            "at the end the key is still the tab's"
        );
        assert_eq!(tab.cursor_index(), Some(29));
        assert!(tab.on_key(key(KeyCode::Home)));
        assert_eq!(tab.cursor_index(), Some(0));
        assert!(body_of(&mut tab, 40, 12)[0].contains("Harness"));
        // A window of one line still moves, over the headings too.
        body_of(&mut tab, 40, 3);
        for want in 1..30 {
            tab.on_key(key(KeyCode::PageDown));
            assert_eq!(tab.cursor_index(), Some(want));
            on_screen(&mut tab, 3);
        }
    }

    #[test]
    fn a_key_after_the_wheel_moves_from_the_window_on_screen() {
        let mut tab = long_tab(30);
        on_screen(&mut tab, 12);
        for _ in 0..12 {
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
        }
        let first = on_screen(&mut tab, 12);
        tab.on_key(key(KeyCode::Down));
        assert_eq!(
            on_screen(&mut tab, 12),
            first,
            "the window does not jump to put the cursor in its middle"
        );
        for _ in 0..30 {
            tab.on_key(key(KeyCode::Up));
            on_screen(&mut tab, 12);
        }
        assert!(
            body_of(&mut tab, 40, 12)[0].contains("Harness"),
            "the headings come back with the first row"
        );
    }

    #[test]
    fn the_wheel_leaves_a_number_edit_and_a_list_that_fits_alone() {
        let mut tab = long_tab(3);
        on_screen(&mut tab, 12);
        assert!(wheel(&mut tab, MouseEventKind::ScrollDown, 3));
        assert_eq!(tab.cursor_index(), Some(0));
        assert!(body_of(&mut tab, 40, 12)[0].contains("Harness"));

        let mut rows: Vec<SettingRow> = long_tab(30).rows().to_vec();
        rows[0].kind = RowKind::Number {
            step: 1.0,
            whole: false,
            min: None,
            max: None,
        };
        rows[0].value = json!(4);
        let mut tab = SettingsSide::new();
        tab.set_rows(rows);
        on_screen(&mut tab, 12);
        tab.on_key(key(KeyCode::Enter));
        tab.on_key(key(KeyCode::Char('7')));
        for _ in 0..20 {
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
        }
        assert_eq!(tab.cursor_index(), Some(0), "the row being typed stays");
        assert!(tab.takes_esc(), "and its edit is still open");
        // No room for a list: nothing to scroll, nothing panics.
        for height in 0..4 {
            body_of(&mut tab, 40, height);
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
        }
    }
}
