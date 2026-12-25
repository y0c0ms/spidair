//! The Settings side tab: the settings the engine reads, in two sections. **Session** holds the values of this session
//! only (the model, the thinking level and the prompt-cache lifetime of the session, kept on the session file) and the
//! actions of the session (Restart, Update). **Harness** holds the values every session reads (settings.json, and
//! web-search.json for the search providers), and the rows extensions declare. The rows come from the host
//! (`settings_rows`) through [`SettingsSide::set_rows`]; the page model ([`SettingsPage`]) moves the cursor and works the
//! value keys. A change leaves as [`ViewRequest::SaveSetting`] (or a preview of the theme, or the glyph tier) for the app
//! to carry out, and the tab stays open. The wheel scrolls the list and takes the cursor along when its row leaves the
//! window; `PageUp` and `PageDown` move the cursor by a window, `Home` and `End` to the ends. `/` filters the rows by their
//! label, group and section; `alt+0` shows the tab (see `SidePanel`). The tab is always the last one (see
//! [`SideView::stays_last`]). The design is in `docs/engine/design/settings-tab.md`.

use std::any::Any;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use serde_json::{Value, json};

use super::icons::ViewIcon;
use super::{KeyHelp, RenderCtx, SideView, ViewRequest};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::settings::{
    Button, PageAction, RowKind, SaveKey, Section, SettingRow, SettingsPage, Tone, pins, value_text,
};
use crate::text::{clip, width};
use crate::theme::Token;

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
/// Columns of the value at the end of a row, at most: a long value takes less of the label.
const VALUE_COLS: usize = 16;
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
        action: "filter",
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

/// The name of a section, as the filter matches it.
fn section_name(section: Section) -> &'static str {
    match section {
        Section::Session => "Session",
        Section::Harness => "Harness",
    }
}

/// Whether a row is shown for the lower-case `query`: its label, its group or its section's name contains it.
fn matches(row: &SettingRow, query: &str) -> bool {
    [row.label.as_str(), row.group.as_str(), section_name(row.section)]
        .iter()
        .any(|text| text.to_lowercase().contains(query))
}

/// The first line of the window of `size` lines that keeps `cursor` in view.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    cursor.saturating_sub(size / 2).min(total.saturating_sub(size))
}

/// The row on line `line` of the list, `None` on a heading.
fn row_of(lines: &[Entry], line: usize) -> Option<usize> {
    match lines.get(line) {
        Some(Entry::Row(row)) => Some(*row),
        _ => None,
    }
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

/// The Settings tab: the host's rows, in two sections, the cursor over them, the filter and the theme preview.
#[derive(Debug)]
pub struct SettingsSide {
    page: SettingsPage,
    request: Option<ViewRequest>,
    /// The filter text (`/`): only the rows whose label, group or section contains it are shown.
    filter: String,
    /// The filter line has the keys: typed text goes to the filter until Enter (keeps it) or Esc (clears it).
    filtering: bool,
    /// The theme `settings.json` names (the saved one). A Theme row that holds another value is a preview.
    theme_saved: Option<String>,
    /// The newer release the last check found, which the update button offers to install.
    update: Option<String>,
    /// The update row as the host sent it: what the button goes back to when there is nothing to offer.
    check_row: Option<SettingRow>,
    /// The first line of the list the last frame drew, and how many lines it had room for.
    start: usize,
    height: usize,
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
            theme_saved: None,
            update: None,
            check_row: None,
            start: 0,
            height: 0,
            scrolled: false,
        }
    }

    /// Shows `rows` (the host's: the Session rows first, then the Harness rows). The cursor stays on its place, and the
    /// filter stays on.
    pub fn set_rows(&mut self, rows: Vec<SettingRow>) {
        self.theme_saved = theme_value(&rows);
        self.check_row = rows.iter().find(|row| row.id == UPDATE_ID).cloned();
        self.page.replace_rows(rows);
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
        let query = self.filter.to_lowercase();
        self.page.show_only(|row| query.is_empty() || matches(row, &query));
    }

    /// The lines of the list, and the line the cursor's row is on.
    fn lines(&self) -> (Vec<Entry>, usize) {
        let lines = entries(self.page.rows(), &self.page.shown_rows());
        let cursor = self
            .page
            .cursor_index()
            .and_then(|row| lines.iter().position(|line| *line == Entry::Row(row)))
            .unwrap_or(0);
        (lines, cursor)
    }

    /// The first line of a window of `size` lines over `total`: where the wheel put it, moved only as far as the cursor's
    /// line needs, or else around the cursor's line.
    fn window(&self, cursor: usize, total: usize, size: usize) -> usize {
        if !self.scrolled || size == 0 {
            return window_start(cursor, total, size);
        }
        self.start
            .max((cursor + 1).saturating_sub(size))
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
        let nearest = if cursor < start { rows.next() } else { rows.next_back() };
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
            let mode = crate::prompt_frame::icons::parse_icon_mode(value.as_str().unwrap_or_default());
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
            self.filter.clear();
            self.filtering = false;
            self.apply_filter();
            return true;
        }
        false
    }

    /// Keys while the filter line has them: text is typed (Backspace deletes), Enter leaves the line and keeps the filter,
    /// Esc clears it, and the cursor and the value keys still work.
    fn filter_key(&mut self, key: KeyEvent) -> bool {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.filter.clear();
                self.filtering = false;
                self.apply_filter();
            }
            KeyCode::Enter => self.filtering = false,
            KeyCode::Backspace => {
                self.filter.pop();
                self.apply_filter();
            }
            KeyCode::Char(c) if plain => {
                self.filter.push(c);
                self.apply_filter();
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
        let mut folders = pins::paths(self.page.rows());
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
            save: SaveKey::Setting {
                path: pins::PINS_KEY.iter().map(|key| (*key).to_owned()).collect(),
            },
            value: Value::Array(folders.into_iter().map(Value::String).collect()),
        });
        true
    }

    /// One row's line: its marker and label (with the plug when an extension declared it), then its value at the end of
    /// the line. A buttons row shows its value, then its buttons.
    fn render_row(&self, index: usize, area: Rect, y: u16, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let row = &self.page.rows()[index];
        let on_cursor = self.page.cursor_index() == Some(index);
        let cols = usize::from(area.width);
        let marker = if on_cursor { "› " } else { "  " };
        let label_style = if on_cursor {
            cx.theme.fg(Token::Accent)
        } else {
            cx.theme.fg(Token::Text)
        };
        if let RowKind::Buttons(buttons) = &row.kind {
            let text = row.value.as_str().unwrap_or_default();
            // By columns: the cursor's marker is more bytes than columns.
            let label_cols = if row.label.is_empty() { width(marker) } else { 12 };
            let mut spans = vec![Span::styled(
                fit(&format!("{marker}{}", row.label), label_cols),
                label_style,
            )];
            spans.push(Span::styled(text.to_owned(), cx.theme.fg(Token::Text)));
            for (at, button) in buttons.iter().enumerate() {
                spans.push(Span::raw(" "));
                let focused = on_cursor && self.page.button() == at;
                spans.extend(self.waiting_dot(row, cx));
                spans.push(button_span(&self.fitted(row, button, cols), focused, cx));
            }
            buf.set_line(area.x, y, &Line::from(spans), area.width);
            return;
        }
        let value = self.shown_value(index, row);
        let value_cols = width(&value).clamp(1, VALUE_COLS);
        let label_cols = cols.saturating_sub(value_cols + 2);
        // The plug follows the label (the mock-up's layout), and the label is cut to make room for it.
        let label = match row.owner {
            Some(_) => format!("{marker}{} {}", row.label, plug(cx.icons)),
            None => format!("{marker}{}", row.label),
        };
        let value_style = match row.kind {
            RowKind::Toggle if value == "on" => cx.theme.fg(Token::Success),
            _ => cx.theme.fg(Token::Text),
        };
        let spans = vec![
            Span::styled(fit(&label, label_cols), label_style),
            Span::raw(" "),
            Span::styled(clip_to(&value, value_cols), value_style),
        ];
        buf.set_line(area.x, y, &Line::from(spans), area.width);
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

    /// The help of the row under the cursor, then its warning, or a rejected edit's error in the warning's place.
    fn render_detail(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height < DETAIL_LINES {
            return;
        }
        let top = area.bottom() - DETAIL_LINES;
        let (help, warning) = self.page.help_and_warning();
        buf.set_line(area.x, top, &Line::styled(help, cx.theme.fg(Token::Dim)), area.width);
        let error = self.page.edit().and_then(|(_, _, error)| error.map(str::to_owned));
        if let Some(text) = error.or(warning) {
            buf.set_line(
                area.x,
                top + 1,
                &Line::styled(text, cx.theme.fg(Token::Warning)),
                area.width,
            );
        }
    }

    /// The filter line at the top of the list, while the filter is typed or set.
    fn render_filter(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let cursor = if self.filtering { "_" } else { "" };
        let text = format!("/ {}{cursor}", self.filter);
        buf.set_line(
            area.x,
            area.y,
            &Line::styled(text, cx.theme.fg(Token::Accent)),
            area.width,
        );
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
        if area.is_empty() {
            return;
        }
        if self.page.rows().is_empty() {
            buf.set_line(
                area.x,
                area.y,
                &Line::styled("No settings.", cx.theme.fg(Token::Dim)),
                area.width,
            );
            return;
        }
        let filter_line = u16::from(self.filtering || !self.filter.is_empty());
        if filter_line == 1 {
            self.render_filter(Rect { height: 1, ..area }, buf, cx);
        }
        let list = Rect {
            y: area.y + filter_line,
            height: area.height.saturating_sub(DETAIL_LINES + filter_line),
            ..area
        };
        if self.page.shown_rows().is_empty() {
            buf.set_line(
                area.x,
                list.y,
                &Line::styled(
                    format!("no setting matches \"{}\"", self.filter),
                    cx.theme.fg(Token::Dim),
                ),
                area.width,
            );
            self.render_detail(area, buf, cx);
            return;
        }
        let (list_entries, cursor_line) = self.lines();
        self.height = usize::from(list.height);
        self.start = self.window(cursor_line, list_entries.len(), self.height);
        let start = self.start;
        for (line, entry) in list_entries.iter().enumerate().skip(start) {
            let Some(y) = line_at(list, line - start) else {
                break;
            };
            match entry {
                Entry::Heading(section) => {
                    let style = cx.theme.fg(Token::Accent);
                    buf.set_line(area.x, y, &Line::styled(heading(*section), style), area.width);
                }
                Entry::Group(name) => {
                    buf.set_line(
                        area.x,
                        y,
                        &Line::styled(format!(" {name}"), cx.theme.fg(Token::Dim)),
                        area.width,
                    );
                }
                Entry::Row(index) => self.render_row(*index, list, y, buf, cx),
            }
        }
        self.render_detail(area, buf, cx);
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        // An open number edit keeps every key (Esc cancels it). The filter line keeps every key while it is typed.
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
            MouseEventKind::ScrollUp => self.scroll(-rows),
            MouseEventKind::ScrollDown => self.scroll(rows),
            _ => return false,
        }
        true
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
        self.filtering
    }

    fn slash_filters(&self) -> bool {
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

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
        assert!(tab.takes_esc(), "the filter line keeps Esc");
        type_text(&mut tab, "view");
        assert_eq!(tab.filter(), "view");
        let lines = lines_of(&mut tab, 60, 12);
        assert!(lines[0].starts_with("/ view_"), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("label of tui.bootAnimation")));
        assert!(!lines.iter().any(|l| l.contains("label of defaultThinkingLevel")));
        assert!(!lines.iter().any(|l| l.contains("label of session.cacheRetention")));
        assert_eq!(tab.cursor_index(), Some(1), "the cursor moves to the first kept row");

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
        assert!(lines[0].starts_with("/ session"), "{lines:?}");
        assert!(!lines[0].ends_with('_'), "not typing any more");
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
                .any(|l| l.contains("no setting matches \"zzz\""))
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
                mode: IconMode::Ascii,
            })
        );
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
        let lines = lines_of(tab, 40, height);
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
        let before = lines_of(&mut tab, 40, 12);
        assert!(wheel(&mut tab, MouseEventKind::ScrollDown, 1));
        let after = lines_of(&mut tab, 40, 12);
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
            lines_of(&mut tab, 40, 12)[0].contains("Harness"),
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
        assert!(lines_of(&mut tab, 40, 12)[0].contains("Harness"));
        // A window of one line still moves, over the headings too.
        lines_of(&mut tab, 40, 3);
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
            lines_of(&mut tab, 40, 12)[0].contains("Harness"),
            "the headings come back with the first row"
        );
    }

    #[test]
    fn the_wheel_leaves_a_number_edit_and_a_list_that_fits_alone() {
        let mut tab = long_tab(3);
        on_screen(&mut tab, 12);
        assert!(wheel(&mut tab, MouseEventKind::ScrollDown, 3));
        assert_eq!(tab.cursor_index(), Some(0));
        assert!(lines_of(&mut tab, 40, 12)[0].contains("Harness"));

        let mut rows: Vec<SettingRow> = long_tab(30).rows().to_vec();
        rows[0].kind = RowKind::Number {
            step: 1.0,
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
            lines_of(&mut tab, 40, height);
            wheel(&mut tab, MouseEventKind::ScrollDown, 1);
        }
    }
}
