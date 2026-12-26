//! The page as styled lines, without a frame: the visible window of items (at most [`MAX_ROWS`] lines, scrolled so
//! the cursor shows), then the edit error, the help line of the highlighted item and its warning. The overlay places
//! the lines in its frame. Port of `renderSettingsLines`, without the box and the title.

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::page::{Item, SAVE_ALL_LABEL, SettingsPage};
use super::row::{SettingRow, value_text};
use crate::text::{clip, width};
use crate::theme::{Theme, Token};

/// The most item lines (headings, rows and actions) on screen at once. Help, warning and edit error lines come after.
pub const MAX_ROWS: usize = 16;

/// Columns of the label before the value.
const LABEL_COLS: usize = 26;

/// The help line of the save-all action.
const SAVE_ALL_HELP: &str = "Writes every row above that has a config key as its default.";

impl SettingsPage {
    /// The page's lines at `width` columns: at most [`MAX_ROWS`] item lines scrolled so the cursor shows, then the
    /// edit error (when a number edit was rejected), the help line of the highlighted item and its warning (when the
    /// row has one). The help line is always present, so the height only grows by the error and the warning.
    pub fn render(&self, width: u16, theme: &Theme) -> Vec<Line<'static>> {
        let cols = usize::from(width);
        let start = window_start(self.cursor, self.items.len(), MAX_ROWS);
        let end = (start + MAX_ROWS).min(self.items.len());
        let mut lines: Vec<Line<'static>> = (start..end).map(|at| self.item_line(at, cols, theme)).collect();
        if let Some(error) = self.edit.as_ref().and_then(|edit| edit.error.as_deref()) {
            lines.push(one_line(error, cols, theme.fg(Token::Error)));
        }
        let (help, warning) = self.help_and_warning();
        lines.push(one_line(&help, cols, theme.fg(Token::Muted)));
        if let Some(warning) = warning {
            lines.push(one_line(&warning, cols, theme.fg(Token::Warning)));
        }
        lines
    }

    /// The line of item `at`. The cursor item is in the accent token, headings are bold.
    fn item_line(&self, at: usize, cols: usize, theme: &Theme) -> Line<'static> {
        let active = at == self.cursor;
        match &self.items[at] {
            Item::Heading(text) => one_line(
                &format!("── {text} ──"),
                cols,
                theme.fg(Token::Text).add_modifier(Modifier::BOLD),
            ),
            Item::SaveAll => {
                let marker = if active { "› " } else { "  " };
                let style = if active {
                    theme.fg(Token::Accent)
                } else {
                    theme.fg(Token::Text)
                };
                one_line(&format!("{marker}{SAVE_ALL_LABEL}"), cols, style)
            }
            Item::Row(index) => {
                let row = &self.rows[*index];
                let value = self.shown_value(*index, row);
                let marker = if active { "› " } else { "  " };
                let label = fit(&row.label, LABEL_COLS);
                if active {
                    return one_line(&format!("{marker}{label} {value}"), cols, theme.fg(Token::Accent));
                }
                let spans = vec![
                    Span::styled(format!("{marker}{label} "), theme.fg(Token::Text)),
                    Span::styled(value, theme.fg(Token::Muted)),
                ];
                clip(&Line::from(spans), cols)
            }
        }
    }

    /// The value text of a row: the typed text with a cursor mark during its number edit (the current value when
    /// nothing is typed yet), else the value.
    fn shown_value(&self, index: usize, row: &SettingRow) -> String {
        match &self.edit {
            Some(edit) if edit.row == index && edit.text.is_empty() => value_text(row, &row.value),
            Some(edit) if edit.row == index => format!("{}_", edit.text),
            _ => value_text(row, &row.value),
        }
    }

    /// The help line and the warning of the cursor item (the warning only for a row that has one).
    pub fn help_and_warning(&self) -> (String, Option<String>) {
        match self.items.get(self.cursor) {
            Some(Item::Row(index)) => {
                let row = &self.rows[*index];
                (row.help.clone(), row.warn.clone())
            }
            Some(Item::SaveAll) => (SAVE_ALL_HELP.to_owned(), None),
            _ => (String::new(), None),
        }
    }
}

/// The first item of the window of `size` lines that keeps `cursor` in view.
fn window_start(cursor: usize, total: usize, size: usize) -> usize {
    if total <= size {
        return 0;
    }
    cursor.saturating_sub(size / 2).min(total - size)
}

/// `text` cut to `cols` columns and padded with spaces to `cols`.
fn fit(text: &str, cols: usize) -> String {
    let cut: String = clip(&Line::raw(text.to_owned()), cols)
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    let pad = cols.saturating_sub(width(&cut));
    format!("{cut}{}", " ".repeat(pad))
}

/// One styled line of `text`, clipped to `cols` columns.
fn one_line(text: &str, cols: usize, style: ratatui::style::Style) -> Line<'static> {
    clip(&Line::from(Span::styled(text.to_owned(), style)), cols)
}
