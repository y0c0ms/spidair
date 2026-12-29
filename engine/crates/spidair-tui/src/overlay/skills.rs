//! `/skills`: the active skills of this session (manage) and the skill shop (shop), in one popup on two tabs.
//!
//! The panel holds no file access. The host reads the skills and the index and answers [`AppCommand::SkillsData`] with a
//! [`SkillsData`] (`UiRequest::SetSkills`); a switch, a refresh and an install go out as commands and come back as new
//! data. Keys: `tab`/`shift+tab` and `alt+1`/`alt+2` switch tabs; typing filters (`j`/`k` and `space` are keys only
//! while no filter is typed); `↑↓` move; `space` flips the session switch and `ctrl+g` the default switch (manage);
//! `enter` asks once and then installs (shop); `ctrl+r` refreshes the index (shop); `esc` clears the filter, then closes.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Panel, PanelOutcome};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

/// The key line of the manage tab.
const MANAGE_HINT: &str = "tab shop · ↑↓ move · type filter · space session · ctrl+g default · esc close";
/// The key line of the shop tab.
const SHOP_HINT: &str = "tab manage · ↑↓ move · type filter · enter install · ctrl+r refresh index · esc close";
/// The key line while an install waits for its second enter.
const CONFIRM_HINT: &str = "enter again installs · esc cancels";

/// Which switch a change sets: this session only, or the default for every session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillScope {
    /// This session only.
    Session,
    /// The default: the state file, read by every session.
    Default,
}

/// One skill the host can see, as the manage tab shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow {
    /// The skill's name (the switch key).
    pub name: String,
    /// The frontmatter description.
    pub description: String,
    /// Where it was found: `user`, `shipped`.
    pub source: String,
    /// The model never invokes it (`disable-model-invocation`): it is started by `/name` only.
    pub user_only: bool,
    /// The session switch, when one was set this session.
    pub session: Option<bool>,
    /// The default switch, when the state file has one.
    pub default: Option<bool>,
    /// The effective state: on or off now.
    pub on: bool,
    /// The system prompt lists it now (the listing as last built).
    pub listed: bool,
}

/// One skill of the shop index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShopRow {
    /// The entry's identity (`owner/repo#folder`), what an install names.
    pub id: String,
    /// The skill's name.
    pub name: String,
    /// The frontmatter description.
    pub description: String,
    /// The repository it comes from.
    pub source: String,
    /// The licence the skill's licence file names (empty when the skill and its repository have none).
    pub license: String,
    /// The regular files of the skill folder, relative to it.
    pub files: Vec<String>,
    /// A skill of this name is installed already.
    pub installed: bool,
}

/// What the panel shows: the manage rows, the shop index, and a note from the last change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillsData {
    /// The skills the session sees.
    pub rows: Vec<SkillRow>,
    /// The shop index's skills.
    pub shop: Vec<ShopRow>,
    /// When the index was fetched (ISO), empty when it never was.
    pub fetched: String,
    /// A note: the result of the last change, or why it failed.
    pub notice: Option<String>,
    /// A refresh of the index is running.
    pub refreshing: bool,
    /// Skill injection is on: a matching skill's text goes in with each prompt, and the system prompt lists none.
    pub injection: bool,
}

/// The tabs of the popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The active skills of this session.
    Manage,
    /// The skill shop.
    Shop,
}

impl Tab {
    /// The other tab.
    fn other(self) -> Self {
        match self {
            Self::Manage => Self::Shop,
            Self::Shop => Self::Manage,
        }
    }
}

/// The `/skills` panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillsPanel {
    data: Option<SkillsData>,
    tab: Tab,
    filter: String,
    /// Index into the visible rows of the current tab.
    cursor: usize,
    /// The shop id an install waits for its second enter.
    confirm: Option<String>,
    outcomes: VecDeque<PanelOutcome>,
    wheel: Wheel,
}

impl Default for SkillsPanel {
    fn default() -> Self {
        Self {
            data: None,
            tab: Tab::Manage,
            filter: String::new(),
            cursor: 0,
            confirm: None,
            outcomes: VecDeque::from([PanelOutcome::Send(AppCommand::SkillsData)]),
            wheel: Wheel { lines: 3, rows: 3 },
        }
    }
}

impl SkillsPanel {
    /// The panel on the manage tab; it asks the host for the skills as it opens.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A panel that already holds `data` (tests and the host's first paint), on `tab`.
    #[must_use]
    pub fn with_data(data: SkillsData, tab: Tab) -> Self {
        Self {
            data: Some(data),
            tab,
            outcomes: VecDeque::new(),
            ..Self::default()
        }
    }

    /// The wheel steps of the list (`panel.wheelRows`).
    pub fn set_wheel(&mut self, wheel: Wheel) {
        self.wheel = wheel;
    }

    /// Takes the host's answer. The cursor stays on its row when the row still exists.
    pub fn set_data(&mut self, data: SkillsData) {
        self.data = Some(data);
        self.cursor = self.cursor.min(self.visible_len().saturating_sub(1));
    }

    /// The tab shown.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The filter typed.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The data the host sent, when it sent some.
    #[must_use]
    pub fn data(&self) -> Option<&SkillsData> {
        self.data.as_ref()
    }

    /// The rows of the current tab that the filter keeps.
    #[must_use]
    pub fn visible_len(&self) -> usize {
        let Some(data) = &self.data else {
            return 0;
        };
        match self.tab {
            Tab::Manage => data
                .rows
                .iter()
                .filter(|r| matches_filter(&self.filter, &[&r.name, &r.description, &r.source]))
                .count(),
            Tab::Shop => data
                .shop
                .iter()
                .filter(|s| matches_filter(&self.filter, &[&s.name, &s.description, &s.source]))
                .count(),
        }
    }

    /// The name of the highlighted manage row, if any. For tests.
    #[must_use]
    pub fn selected_name(&self) -> Option<String> {
        let data = self.data.as_ref()?;
        data.rows
            .iter()
            .filter(|r| matches_filter(&self.filter, &[&r.name, &r.description, &r.source]))
            .nth(self.cursor)
            .map(|r| r.name.clone())
    }

    fn selected_manage(&self) -> Option<&SkillRow> {
        let data = self.data.as_ref()?;
        data.rows
            .iter()
            .filter(|r| matches_filter(&self.filter, &[&r.name, &r.description, &r.source]))
            .nth(self.cursor)
    }

    fn selected_shop(&self) -> Option<&ShopRow> {
        let data = self.data.as_ref()?;
        data.shop
            .iter()
            .filter(|s| matches_filter(&self.filter, &[&s.name, &s.description, &s.source]))
            .nth(self.cursor)
    }

    /// The highlighted row's name on the tab shown.
    fn cursor_name(&self) -> Option<String> {
        match self.tab {
            Tab::Manage => self.selected_manage().map(|row| row.name.clone()),
            Tab::Shop => self.selected_shop().map(|row| row.name.clone()),
        }
    }

    /// Esc on a filter: every row again, with the cursor still on the row it was on.
    fn clear_filter(&mut self) {
        let name = self.cursor_name();
        self.filter.clear();
        let Some(data) = &self.data else {
            return;
        };
        let at = match self.tab {
            Tab::Manage => data.rows.iter().position(|row| Some(&row.name) == name.as_ref()),
            Tab::Shop => data.shop.iter().position(|row| Some(&row.name) == name.as_ref()),
        };
        self.cursor = at.unwrap_or(0);
    }

    fn send(&mut self, outcome: PanelOutcome) {
        self.outcomes.push_back(outcome);
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.visible_len().saturating_sub(1).cast_signed();
        self.cursor = self
            .cursor
            .cast_signed()
            .saturating_add(delta)
            .clamp(0, last.max(0))
            .cast_unsigned();
    }

    fn select_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.cursor = 0;
        self.confirm = None;
        if let Some(data) = &mut self.data {
            data.notice = None;
        }
    }

    fn switch(&mut self, scope: SkillScope) {
        let Some(row) = self.selected_manage() else {
            return;
        };
        // The session switch flips the state on screen. The default flips its own value: a session switch over it
        // keeps the state on screen, so flipping that would show nothing.
        let target = match scope {
            SkillScope::Session => !row.on,
            SkillScope::Default => !row.default.unwrap_or(row.on),
        };
        let name = row.name.clone();
        self.send(PanelOutcome::Send(AppCommand::SkillsSet {
            name,
            scope,
            on: target,
        }));
    }

    fn enter(&mut self) {
        let Some(row) = self.selected_shop() else {
            return;
        };
        let (id, name, installed) = (row.id.clone(), row.name.clone(), row.installed);
        if installed {
            if let Some(data) = &mut self.data {
                data.notice = Some(format!("{name} is installed already."));
            }
        } else if self.confirm.as_deref() == Some(id.as_str()) {
            self.confirm = None;
            self.send(PanelOutcome::Send(AppCommand::SkillsInstall { id }));
        } else {
            self.confirm = Some(id);
        }
    }

    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.confirm.is_some() {
            match key.code {
                KeyCode::Enter => self.enter(),
                KeyCode::Esc => self.confirm = None,
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc if !self.filter.is_empty() => self.clear_filter(),
            KeyCode::Esc => self.send(PanelOutcome::Close),
            KeyCode::Tab | KeyCode::BackTab => self.select_tab(self.tab.other()),
            KeyCode::Char('1') if alt => self.select_tab(Tab::Manage),
            KeyCode::Char('2') if alt => self.select_tab(Tab::Shop),
            KeyCode::Char(c)
                if ctrl && !alt && c.eq_ignore_ascii_case(&'r') && self.tab == Tab::Shop && !self.refreshing() =>
            {
                self.send(PanelOutcome::Send(AppCommand::SkillsRefresh));
            }
            KeyCode::Enter if self.tab == Tab::Shop => self.enter(),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.move_by(self.visible_len().cast_signed()),
            KeyCode::Backspace => {
                self.filter.pop();
                self.cursor = 0;
            }
            KeyCode::Char(' ') if self.tab == Tab::Manage && self.filter.is_empty() => {
                self.switch(SkillScope::Session);
            }
            // A chord: a plain `g` starts a filter (`git`), and this switch is saved for every later session.
            KeyCode::Char(c) if ctrl && !alt && c.eq_ignore_ascii_case(&'g') && self.tab == Tab::Manage => {
                self.switch(SkillScope::Default);
            }
            KeyCode::Char('j') if self.filter.is_empty() => self.move_by(1),
            KeyCode::Char('k') if self.filter.is_empty() => self.move_by(-1),
            KeyCode::Char(c) if !ctrl && !alt && !c.is_control() => {
                self.filter.push(c);
                self.cursor = 0;
            }
            _ => {}
        }
    }

    /// A refresh of the index is running: a second one is not asked for.
    fn refreshing(&self) -> bool {
        self.data.as_ref().is_some_and(|data| data.refreshing)
    }

    fn fetched_label(data: &SkillsData) -> String {
        if data.fetched.is_empty() {
            "index not fetched: ctrl+r".to_owned()
        } else {
            let day = data.fetched.get(..10).unwrap_or(&data.fetched);
            format!("index {day} · {} skills", data.shop.len())
        }
    }
}

/// Whether every word of `filter` (lower case, split on spaces) is in one of the `fields` (lower-cased, joined).
fn matches_filter(filter: &str, fields: &[&str]) -> bool {
    let haystack = fields.join(" ").to_lowercase();
    filter
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

impl Component for SkillsPanel {
    fn height(&mut self, _width: u16) -> u16 {
        u16::try_from(self.visible_len().max(1) + 2).unwrap_or(u16::MAX)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let text = theme.fg(Token::Text);
        let quiet = theme.fg(Token::Muted);
        let accent = theme.fg(Token::Accent);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut cursor_line = 0;
        let tabs = Line::from(vec![
            Span::styled(
                if self.tab == Tab::Manage {
                    "● manage  "
                } else {
                    "○ manage  "
                },
                if self.tab == Tab::Manage { accent } else { quiet },
            ),
            Span::styled(
                if self.tab == Tab::Shop { "● shop" } else { "○ shop" },
                if self.tab == Tab::Shop { accent } else { quiet },
            ),
        ]);
        lines.push(tabs);
        if let Some(data) = &self.data {
            if let Some(notice) = &data.notice {
                lines.push(Line::styled(notice.clone(), quiet));
            }
            if data.refreshing {
                lines.push(Line::styled("refreshing the index…", quiet));
            }
            cursor_line = match self.tab {
                Tab::Manage => self.manage_lines(data, &mut lines, text, quiet, accent),
                Tab::Shop => self.shop_lines(data, &mut lines, text, quiet, accent),
            };
        } else {
            lines.push(Line::styled("reading the skills…", quiet));
        }
        let rows = usize::from(area.height);
        // An install waiting for its second enter: every line wraps to the width, and the window starts at the row asked
        // about, so the question and the warnings under it are what is on screen.
        let start = if self.confirm.is_some() {
            let wrap = |line: &Line<'static>| crate::text::wrap(line, usize::from(area.width).max(1));
            let above: usize = lines.iter().take(cursor_line).map(|line| wrap(line).len()).sum();
            lines = lines.iter().flat_map(wrap).collect();
            above.min(lines.len().saturating_sub(rows))
        } else {
            window_start(cursor_line, lines.len(), rows)
        };
        for (i, line) in lines.iter().skip(start).take(rows).enumerate() {
            buf.set_line(area.x, area.y + u16::try_from(i).unwrap_or(u16::MAX), line, area.width);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        if let Some(data) = &mut self.data {
            data.notice = None;
        }
        self.key(key);
        Handled::Consumed
    }

    /// The paste extends the filter; the install question takes none.
    fn handle_paste(&mut self, text: &str) -> Handled {
        if self.confirm.is_some() {
            return Handled::Ignored;
        }
        if let Some(data) = &mut self.data {
            data.notice = None;
        }
        self.filter.push_str(&crate::text::one_line(text));
        self.cursor = 0;
        Handled::Consumed
    }

    fn handle_mouse(&mut self, event: MouseEvent) -> Handled {
        match event.kind {
            MouseEventKind::ScrollDown => self.move_by(isize::from(self.wheel.rows)),
            MouseEventKind::ScrollUp => self.move_by(-isize::from(self.wheel.rows)),
            _ => {}
        }
        Handled::Consumed
    }
}

impl SkillsPanel {
    /// The install note under a shop row, while its install waits for the second enter: the licence the skill names
    /// (or that none was found), the files of the folder, and the ones to look at first.
    fn confirm_lines(&self, row: &ShopRow, accent: Style, quiet: Style) -> Vec<Line<'static>> {
        if self.confirm.as_deref() != Some(row.id.as_str()) {
            return Vec::new();
        }
        let licence = if row.license.is_empty() {
            "none found"
        } else {
            row.license.as_str()
        };
        let mut lines = vec![Line::styled(
            format!(
                "    install {} from {}? licence: {licence} · {CONFIRM_HINT}",
                row.name, row.source
            ),
            accent,
        )];
        if row.license.is_empty() {
            lines.push(Line::styled(
                "    no licence file in the skill or its repository: read the terms before you install",
                accent,
            ));
        }
        // The files to look at first come before the whole list, which may run off the screen.
        let flagged: Vec<String> = row.files.iter().filter_map(|file| flag(file)).collect();
        if !flagged.is_empty() {
            let text = format!("    look first ({}): {}", flagged.len(), flagged.join(", "));
            lines.push(Line::styled(text, accent));
        }
        lines.push(Line::styled(
            format!("    files ({}): {}", row.files.len(), row.files.join(", ")),
            quiet,
        ));
        lines
    }

    /// The manage rows, appended to `lines`; returns the line the cursor row is on.
    fn manage_lines(
        &self,
        data: &SkillsData,
        lines: &mut Vec<Line<'static>>,
        text: Style,
        quiet: Style,
        accent: Style,
    ) -> usize {
        let rows: Vec<&SkillRow> = data
            .rows
            .iter()
            .filter(|r| matches_filter(&self.filter, &[&r.name, &r.description, &r.source]))
            .collect();
        if rows.is_empty() {
            let text = if self.filter.is_empty() {
                "no skills yet; tab opens the shop"
            } else {
                "no skill matches; esc clears the filter"
            };
            lines.push(Line::styled(text, quiet));
            return 0;
        }
        lines.push(Line::styled(
            format!(
                "{:<22}{:<10}{:<10}{:<16}{}",
                "name", "session", "default", "in prompt", "source"
            ),
            quiet,
        ));
        for (i, row) in rows.iter().enumerate() {
            let marker = if i == self.cursor { "▸ " } else { "  " };
            let prompt = prompt_state(row, data.injection);
            let mut name = row.name.clone();
            if row.user_only {
                name.push_str(" (/name only)");
            }
            let line = format!(
                "{marker}{:<20}{:<10}{:<10}{:<16}{}",
                clip(&name, 20),
                switch_mark(row.session, row.on),
                switch_mark(row.default, row.on),
                prompt,
                row.source
            );
            lines.push(Line::styled(line, if i == self.cursor { accent } else { text }));
        }
        lines.len() - rows.len() + self.cursor
    }

    /// The shop rows, appended to `lines`; returns the line the cursor row is on.
    fn shop_lines(
        &self,
        data: &SkillsData,
        lines: &mut Vec<Line<'static>>,
        text: Style,
        quiet: Style,
        accent: Style,
    ) -> usize {
        let title = Self::fetched_label(data);
        lines.push(Line::styled(title, quiet));
        let rows: Vec<&ShopRow> = data
            .shop
            .iter()
            .filter(|s| matches_filter(&self.filter, &[&s.name, &s.description, &s.source]))
            .collect();
        if rows.is_empty() {
            let text = if self.filter.is_empty() {
                "the shop is empty: ctrl+r to retry"
            } else {
                "no skill matches; esc clears the filter"
            };
            lines.push(Line::styled(text, quiet));
            return 0;
        }
        let mut cursor_line = lines.len();
        for (i, row) in rows.iter().enumerate() {
            if i == self.cursor {
                cursor_line = lines.len();
            }
            let marker = if i == self.cursor { "▸ " } else { "  " };
            let state = if row.installed { "installed" } else { "" };
            let licence = if row.license.is_empty() {
                "no licence found"
            } else {
                row.license.as_str()
            };
            let line = format!(
                "{marker}{:<20}{:<22}{:<22}{}",
                clip(&row.name, 20),
                clip(&row.source, 22),
                clip(licence, 22),
                state
            );
            lines.push(Line::styled(line, if i == self.cursor { accent } else { text }));
            if i == self.cursor {
                lines.push(Line::styled(format!("    {}", row.description), quiet));
                lines.extend(self.confirm_lines(row, accent, quiet));
            }
        }
        cursor_line
    }
}

/// The prompt column of a manage row. With injection on, a skill that is on and not `/name`-only is `per prompt` (its
/// text goes in when a prompt matches it). Otherwise the listing should hold the skills that are on and not `/name`-only:
/// `yes` or `no` when the listing as last built agrees, else `at compaction`.
fn prompt_state(row: &SkillRow, injection: bool) -> &'static str {
    let eligible = row.on && !row.user_only;
    if injection {
        return if eligible { "per prompt" } else { "no" };
    }
    if eligible != row.listed {
        "at compaction"
    } else if row.listed {
        "yes"
    } else {
        "no"
    }
}

/// A file of an installed skill that needs a look before install: a script (`scripts/`) or a file that is not `.md`.
fn flag(file: &str) -> Option<String> {
    let mut why = Vec::new();
    if file.starts_with("scripts/") {
        why.push("script");
    }
    let markdown = std::path::Path::new(file).extension().is_some_and(|ext| ext == "md");
    if !markdown {
        why.push("not .md");
    }
    (!why.is_empty()).then(|| format!("{file} ({})", why.join(", ")))
}

/// `[x]` on, `[ ]` off, `-` when the switch is unset (the effective state is the one shown elsewhere).
fn switch_mark(set: Option<bool>, on: bool) -> &'static str {
    match set {
        Some(true) => "[x]",
        Some(false) => "[ ]",
        None if on => "(on)",
        None => "(off)",
    }
}

/// `text` cut to `cols` columns, with an ellipsis when it is cut.
fn clip(text: &str, cols: usize) -> String {
    if text.width() <= cols {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.to_string().width() + 1 > cols {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// The first row of a window of `size` rows that keeps `line` in view.
fn window_start(line: usize, total: usize, size: usize) -> usize {
    line.saturating_sub(size / 2).min(total.saturating_sub(size))
}

impl Panel for SkillsPanel {
    fn title(&self) -> String {
        "Skills".into()
    }

    fn title_right(&self) -> String {
        match (&self.data, self.tab) {
            (Some(data), Tab::Manage) => {
                let on = data.rows.iter().filter(|r| r.on).count();
                format!("{on} on · {} off", data.rows.len() - on)
            }
            (Some(data), Tab::Shop) => format!("{} in the index", data.shop.len()),
            (None, _) => String::new(),
        }
    }

    fn hint(&self) -> String {
        if self.confirm.is_some() {
            CONFIRM_HINT.into()
        } else {
            match self.tab {
                Tab::Manage => MANAGE_HINT.into(),
                Tab::Shop => SHOP_HINT.into(),
            }
        }
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcomes.pop_front()
    }

    fn filter_text(&self) -> Option<String> {
        Some(self.filter.clone())
    }

    fn filter_count(&self) -> Option<String> {
        Some(format!("{} shown", self.visible_len()))
    }
}
