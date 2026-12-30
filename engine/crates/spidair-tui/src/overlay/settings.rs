//! `/settings` panel: the groups on the left, the highlighted group's settings on the right, a filter typed over the
//! settings. The rows and the key rules of a row (toggle, choice, number and its inline edit) are the page model of
//! [`crate::settings`]; the host supplies the rows with their values. A change goes to the host at once as
//! [`AppCommand::SaveSetting`], and the panel stays open.
//!
//! Focus is on the group list first. Right or Enter moves to the settings, Tab moves back (and forward again); on the
//! settings, Left and Right change the value. Esc closes.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use serde_json::Value;

use super::{Panel, PanelOutcome};
use crate::app::AppCommand;
use crate::component::{Component, Handled};
use crate::settings::{PageAction, RowKind, SettingRow, SettingsPage, value_text};
use crate::text::{clip, width};
use crate::theme::{Theme, Token};

/// The panel's key hint.
const HINT: &str = "↑↓ move · ←→ pane / change value · enter toggle · type to filter · esc close";
/// The line under the title that says where the values are kept: settings.json, and web-search.json for the search
/// providers, which the Node engine reads too.
const SAVED: &str = "saved to settings.json + web-search.json";
/// Settings shown at once in the right pane; the list scrolls.
const MAX_ROWS: u16 = 10;
/// Columns of the group list, its marker and count, and the divider after it.
const GROUP_COLS: usize = 24;
/// Columns of the value at the end of a setting's line.
const VALUE_COLS: usize = 16;
/// Lines of the body: the filter, the column header, the settings, the help line and the warning line.
const BODY_LINES: u16 = 2 + MAX_ROWS + 2;

/// Which list the arrow keys move in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Groups,
    Settings,
}

/// The `/settings` panel over the host's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsPanel {
    /// Every row, with the value the panel holds for it (updated by each change).
    rows: Vec<SettingRow>,
    /// The group names, in order of first appearance.
    groups: Vec<String>,
    /// The highlighted group.
    group: usize,
    focus: Focus,
    /// The typed filter: the settings whose label contains it (any case) are listed.
    filter: String,
    /// The highlighted group's settings that match the filter, as a plain list (the page model's keys and edit).
    page: SettingsPage,
    outcome: Option<PanelOutcome>,
}

impl SettingsPanel {
    /// The panel over `rows`, the first group highlighted and the group list focused.
    pub fn new(rows: Vec<SettingRow>) -> Self {
        let mut groups: Vec<String> = Vec::new();
        for row in &rows {
            if !groups.contains(&row.group) {
                groups.push(row.group.clone());
            }
        }
        let mut panel = Self {
            rows,
            groups,
            group: 0,
            focus: Focus::Groups,
            filter: String::new(),
            page: SettingsPage::list(Vec::new()),
            outcome: None,
        };
        panel.rebuild();
        panel
    }

    /// Whether `row` matches the typed filter.
    fn matches(&self, row: &SettingRow) -> bool {
        self.filter.is_empty() || row.label.to_lowercase().contains(&self.filter.to_lowercase())
    }

    /// How many settings of `group` match the filter.
    fn count(&self, group: &str) -> usize {
        self.rows
            .iter()
            .filter(|row| row.group == group && self.matches(row))
            .count()
    }

    /// The page over the highlighted group's settings that match the filter, with the values the panel holds.
    fn rebuild(&mut self) {
        let group = self.groups.get(self.group).cloned().unwrap_or_default();
        let visible = self
            .rows
            .iter()
            .filter(|row| row.group == group && self.matches(row))
            .cloned()
            .collect();
        self.page = SettingsPage::list(visible);
    }

    /// Highlights the group `step` away (no wrap) and lists its settings.
    fn move_group(&mut self, step: isize) {
        let last = self.groups.len().saturating_sub(1);
        let next = self.group.saturating_add_signed(step).min(last);
        if next != self.group {
            self.group = next;
            self.rebuild();
        }
    }

    /// The filter changed: a highlighted group with no match gives way to the first group that has one, so typing a
    /// setting's name shows it rather than "No setting matches the filter." beside a group count that says it exists.
    fn filtered(&mut self) {
        let current = self.groups.get(self.group).map_or(0, |group| self.count(group));
        if current == 0
            && let Some(first) = self.groups.iter().position(|group| self.count(group) > 0)
        {
            self.group = first;
        }
        self.rebuild();
    }

    /// Hands a key to the page (the cursor, the value change, the number edit).
    fn page_key(&mut self, key: KeyEvent) {
        if let PageAction::Change { id, value } = self.page.handle_key(key) {
            self.changed(&id, value);
        }
    }

    /// A setting took `value`: the panel holds it, and the host saves it under the row's key.
    fn changed(&mut self, id: &str, value: Value) {
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return;
        };
        row.value = value.clone();
        if let Some(save) = &row.save {
            self.outcome = Some(PanelOutcome::Send(AppCommand::SaveSetting {
                save: save.clone(),
                value,
            }));
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        // An open number edit takes every key (Esc cancels it, the page keeps the panel open).
        if self.page.edit().is_some() {
            return self.page_key(key);
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let on_groups = self.focus == Focus::Groups;
        match key.code {
            KeyCode::Esc => self.outcome = Some(PanelOutcome::Close),
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = if on_groups { Focus::Settings } else { Focus::Groups };
            }
            KeyCode::Up if on_groups => self.move_group(-1),
            KeyCode::Down if on_groups => self.move_group(1),
            KeyCode::Right | KeyCode::Enter if on_groups => self.focus = Focus::Settings,
            KeyCode::Left if on_groups => {}
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Enter => self.page_key(key),
            KeyCode::Backspace => {
                self.filter.pop();
                self.filtered();
            }
            KeyCode::Char(c) if plain => {
                self.filter.push(c);
                self.filtered();
            }
            _ => {}
        }
    }

    /// The value text of the setting at `index` of the page: the typed number during an edit, else the value.
    fn shown_value(&self, index: usize, row: &SettingRow) -> String {
        let current = value_text(row, &row.value);
        let text = match self.page.edit() {
            Some((edit_row, typed, _)) if edit_row == index && !typed.is_empty() => format!("{typed}_"),
            _ => current,
        };
        match row.kind {
            RowKind::Toggle => text,
            RowKind::Choice(_) | RowKind::Number { .. } => format!("‹ {text} ›"),
        }
    }
}

/// `text` cut to `cols` columns and padded with spaces to `cols`.
fn fit(text: &str, cols: usize) -> String {
    let cut: String = clip(&Line::raw(text.to_owned()), cols)
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let pad = cols.saturating_sub(width(&cut));
    format!("{cut}{}", " ".repeat(pad))
}

/// The first row of the window of `size` lines that keeps `cursor` in view.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    cursor.saturating_sub(size / 2).min(total.saturating_sub(size))
}

impl SettingsPanel {
    /// The filter line, and where the values are kept on the right.
    fn render_filter(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let filter = Line::from(vec![
            Span::styled("filter: ", theme.fg(Token::Muted)),
            Span::styled(format!("{}_", self.filter), theme.fg(Token::Text)),
        ]);
        buf.set_line(area.x, area.y, &filter, area.width);
        let saved_at = (area.x + area.width).saturating_sub(u16::try_from(width(SAVED)).unwrap_or(0));
        buf.set_line(
            saved_at,
            area.y,
            &Line::styled(SAVED, theme.fg(Token::Muted)),
            area.width,
        );
    }

    /// The column headers of both lists, then the group list and its divider.
    fn render_groups(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let muted = theme.fg(Token::Muted);
        let header_y = area.y + 1;
        buf.set_line(area.x + 1, header_y, &Line::styled("group", muted), area.width);
        let settings_x = settings_x(area);
        buf.set_line(settings_x, header_y, &Line::styled("setting", muted), area.width);
        let value_x = (area.x + area.width).saturating_sub(u16::try_from(VALUE_COLS).unwrap_or(0));
        let value_head = format!("{:>width$}", "value", width = VALUE_COLS);
        buf.set_line(value_x, header_y, &Line::styled(value_head, muted), area.width);

        let list_y = area.y + 2;
        let divider_x = area.x + u16::try_from(GROUP_COLS).unwrap_or(u16::MAX);
        for line in 0..MAX_ROWS {
            let y = list_y + line;
            if y >= area.bottom() {
                break;
            }
            buf.set_line(divider_x, y, &Line::styled("│", muted), 1);
            let Some(name) = self.groups.get(usize::from(line)) else {
                continue;
            };
            let selected = usize::from(line) == self.group;
            let marker = if selected { "› " } else { "  " };
            let style = if selected && self.focus == Focus::Groups {
                theme.fg(Token::Accent)
            } else {
                theme.fg(Token::Text)
            };
            let count = self.count(name);
            let label = fit(&format!("{marker}{name}"), GROUP_COLS - 4);
            let entry = Line::from(vec![
                Span::styled(label, style),
                Span::styled(format!("{count:>3}"), muted),
            ]);
            buf.set_line(area.x, y, &entry, u16::try_from(GROUP_COLS).unwrap_or(0));
        }
    }

    /// The settings of the highlighted group that match the filter, one line each, scrolled to the cursor.
    fn render_settings(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let list_y = area.y + 2;
        let settings_x = settings_x(area);
        let cols = usize::from(area.width).saturating_sub(GROUP_COLS + 1);
        let rows = self.page.rows();
        let cursor = self.page.cursor_index();
        let start = window_start(cursor.unwrap_or(0), rows.len(), usize::from(MAX_ROWS));
        for line in 0..MAX_ROWS {
            if list_y + line >= area.bottom() {
                break;
            }
            let Some(index) = start.checked_add(usize::from(line)).filter(|i| *i < rows.len()) else {
                continue;
            };
            let on_cursor = cursor == Some(index);
            let marker = if on_cursor { "› " } else { "  " };
            let style = if on_cursor && self.focus == Focus::Settings {
                theme.fg(Token::Accent)
            } else {
                theme.fg(Token::Text)
            };
            let row = &rows[index];
            let value = self.shown_value(index, row);
            let value_style = match row.kind {
                RowKind::Toggle if value == "on" => theme.fg(Token::Success),
                RowKind::Toggle => theme.fg(Token::Muted),
                _ => theme.fg(Token::Text),
            };
            let label_cols = cols.saturating_sub(VALUE_COLS + 1);
            let spans = vec![
                Span::styled(fit(&format!("{marker}{}", row.label), label_cols), style),
                Span::styled(format!("{value:>VALUE_COLS$}"), value_style),
            ];
            buf.set_line(
                settings_x,
                list_y + line,
                &Line::from(spans),
                u16::try_from(cols).unwrap_or(0),
            );
        }
        if rows.is_empty() {
            let note = if self.groups.is_empty() {
                "No settings."
            } else {
                "No setting matches the filter."
            };
            buf.set_line(
                settings_x,
                list_y,
                &Line::styled(note, theme.fg(Token::Muted)),
                area.width,
            );
        }
    }

    /// The help of the highlighted setting, then its warning, or the edit's error in its place.
    fn render_detail(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let detail_y = area.y + 2 + MAX_ROWS;
        if detail_y >= area.bottom() {
            return;
        }
        let (help, warning) = self.page.help_and_warning();
        buf.set_line(
            area.x + 1,
            detail_y,
            &Line::styled(help, theme.fg(Token::Muted)),
            area.width,
        );
        let error = self.page.edit().and_then(|(_, _, error)| error);
        if let Some(error) = error {
            let line = Line::styled(error.to_owned(), theme.fg(Token::Error));
            buf.set_line(area.x + 1, detail_y + 1, &line, area.width);
        } else if let Some(warning) = warning {
            buf.set_line(
                area.x + 1,
                detail_y + 1,
                &Line::styled(warning, theme.fg(Token::Warning)),
                area.width,
            );
        }
    }
}

/// Where the settings list starts: after the group list and its divider.
fn settings_x(area: Rect) -> u16 {
    area.x + u16::try_from(GROUP_COLS + 1).unwrap_or(u16::MAX)
}

impl Component for SettingsPanel {
    fn height(&mut self, _width: u16) -> u16 {
        BODY_LINES
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        // The body is drawn at fixed rows below the top; a frame shorter than that leaves the rest out (and must not
        // write past the buffer or over the frame's rule).
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        self.render_filter(area, buf, theme);
        // The group list's header is on the row below the filter.
        if area.height >= 2 {
            self.render_groups(area, buf, theme);
        }
        self.render_settings(area, buf, theme);
        self.render_detail(area, buf, theme);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        self.key(key);
        Handled::Consumed
    }
}

impl Panel for SettingsPanel {
    fn title(&self) -> String {
        "Settings".into()
    }

    fn hint(&self) -> String {
        HINT.into()
    }

    fn take_outcome(&mut self) -> Option<PanelOutcome> {
        self.outcome.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SaveKey;

    fn row(group: &str, id: &str, label: &str, kind: RowKind, value: Value) -> SettingRow {
        let path = id.split('.').map(str::to_owned).collect();
        SettingRow {
            id: id.into(),
            group: group.into(),
            label: label.into(),
            kind,
            value,
            help: format!("help of {label}"),
            warn: None,
            save: Some(SaveKey::Setting { path }),
        }
    }

    fn sample() -> SettingsPanel {
        SettingsPanel::new(vec![
            row(
                "View",
                "tui.bootAnimation",
                "Boot animation",
                RowKind::Toggle,
                Value::Bool(true),
            ),
            row(
                "Side panel",
                "panel.maxWidthPct",
                "Side panel width",
                RowKind::Number {
                    min: Some(1.0),
                    max: Some(100.0),
                    step: 5.0,
                },
                Value::from(60),
            ),
        ])
    }

    /// A filter that matches no setting leaves the page empty with the cursor still on it: Enter, Space, the arrows and
    /// `s` must do nothing (they panicked on the empty list, found by the chaos run, seed 2 at 40x12).
    #[test]
    fn keys_on_an_empty_filter_result_do_nothing() {
        let mut panel = sample();
        for c in "zzz".chars() {
            panel.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(panel.page.rows().len(), 0);
        for code in [
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Char('s'),
        ] {
            panel.key(KeyEvent::new(code, KeyModifiers::NONE));
        }
    }

    /// A frame shorter than the body (or taller than the buffer, as a small terminal gives) draws what fits and no
    /// more: the rows are placed at fixed offsets, and an overlay that drew them past the buffer panicked (40x12).
    #[test]
    fn a_frame_shorter_than_the_body_draws_what_fits() {
        use ratatui::buffer::Buffer;
        let theme = Theme::default();
        let mut panel = sample();
        for (width, height) in [(40_u16, 12_u16), (20, 6), (40, 4)] {
            let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
            // The body starts below the top of the buffer (the frame's header and rule are above it) and is taller than
            // what is left, as it is when the terminal is short.
            panel.render(Rect::new(0, 3, width, BODY_LINES), &mut buf, &theme);
        }
    }

    #[test]
    fn groups_come_in_order_and_the_first_is_highlighted() {
        let panel = sample();
        assert_eq!(panel.groups, ["View", "Side panel"]);
        assert_eq!(panel.group, 0);
        assert_eq!(panel.page.rows().len(), 1);
        assert_eq!(panel.title(), "Settings");
        assert_eq!(panel.hint(), HINT);
    }

    #[test]
    fn the_filter_narrows_the_settings_of_the_group_by_label() {
        let mut panel = sample();
        panel.key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT));
        assert_eq!(panel.filter, "B");
        assert_eq!(panel.count("View"), 1);
        assert_eq!(panel.count("Side panel"), 0);
        panel.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert_eq!(panel.page.rows().len(), 0);
        panel.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        panel.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(panel.filter, "");
    }

    #[test]
    fn the_filter_moves_to_the_first_group_with_a_match() {
        let mut panel = sample();
        for c in "width".chars() {
            panel.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(panel.group, 1, "View has no match: Side panel is highlighted");
        assert_eq!(panel.page.rows().len(), 1, "and its matching setting is listed");
        // A filter matching nothing leaves the highlight where it is.
        panel.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        assert_eq!(panel.group, 1);
        assert_eq!(panel.page.rows().len(), 0);
    }

    #[test]
    fn a_change_is_sent_under_the_row_key_and_the_panel_stays_open() {
        let mut panel = sample();
        panel.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(panel.focus, Focus::Settings);
        panel.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            panel.take_outcome(),
            Some(PanelOutcome::Send(AppCommand::SaveSetting {
                save: SaveKey::Setting {
                    path: vec!["tui".into(), "bootAnimation".into()],
                },
                value: Value::Bool(false),
            }))
        );
        assert_eq!(panel.rows[0].value, Value::Bool(false), "the panel holds the new value");
    }

    #[test]
    fn esc_closes_and_tab_moves_between_the_lists() {
        let mut panel = sample();
        panel.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(panel.focus, Focus::Settings);
        panel.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(panel.focus, Focus::Groups);
        panel.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(panel.take_outcome(), Some(PanelOutcome::Close));
    }

    #[test]
    fn left_on_the_group_list_does_nothing_and_down_moves_the_group() {
        let mut panel = sample();
        panel.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(panel.take_outcome(), None);
        panel.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(panel.group, 1);
        assert_eq!(panel.page.rows()[0].id, "panel.maxWidthPct");
        panel.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(panel.group, 1, "no wrap past the last group");
    }

    #[test]
    fn a_number_is_typed_and_applied_or_rejected() {
        let mut panel = sample();
        panel.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        panel.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        panel.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(panel.page.edit().is_some());
        for c in "150".chars() {
            panel.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        panel.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(panel.take_outcome(), None, "150 is out of 1 to 100");
        assert!(panel.page.edit().is_some(), "the edit stays open");
        panel.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(panel.page.edit().is_none(), "Esc cancels the edit");
        assert_eq!(panel.take_outcome(), None, "and does not close the panel");
    }

    #[test]
    fn fit_pads_and_cuts() {
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("abcdef", 3), "abc");
    }
}
