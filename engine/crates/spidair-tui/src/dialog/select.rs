//! Pick one item from a list (Pi `ui.select`), with type-to-filter.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Chrome, DialogOutcome, option_row};
use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Rows of the list window (Pi's `maxVisible`).
const MAX_VISIBLE: usize = 10;
/// Labels are padded to the longest one, up to this many columns, so descriptions line up.
const LABEL_COLUMN_MAX: usize = 32;
const HINTS: &[(&str, &str)] = &[
    ("↑↓", "navigate"),
    ("type", "filter"),
    ("enter", "select"),
    ("esc", "cancel"),
];

/// One entry of a [`Select`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectItem {
    /// What is shown and filtered on.
    pub label: String,
    /// Shown dimmed after the label.
    pub description: Option<String>,
}

impl<S: Into<String>> From<S> for SelectItem {
    fn from(label: S) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }
}

/// A list with a highlighted item. Typing filters (substring first, then letters in order), arrows, Page Up/Down,
/// Home/End move, Enter picks, Esc cancels.
#[derive(Debug, Clone)]
pub struct Select {
    chrome: Chrome,
    items: Vec<SelectItem>,
    filter: String,
    /// Indices into `items` that match the filter, best first.
    matches: Vec<usize>,
    /// Position in `matches`.
    selected: usize,
    outcome: Option<DialogOutcome>,
}

impl Select {
    /// A dialog titled `title` over `items`; the first item is highlighted.
    pub fn new<I: Into<SelectItem>>(title: impl Into<String>, items: impl IntoIterator<Item = I>) -> Self {
        let items: Vec<SelectItem> = items.into_iter().map(Into::into).collect();
        Self {
            chrome: Chrome::new(title, None, HINTS),
            matches: (0..items.len()).collect(),
            items,
            filter: String::new(),
            selected: 0,
            outcome: None,
        }
    }

    /// Adds a description below the title.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.chrome.description = Some(description.into());
        self
    }

    /// The text typed so far.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Index (into the original items) of the highlighted item; `None` when nothing matches.
    pub fn selected(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    /// `Some` once an item was picked or the dialog cancelled.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        let mut scored: Vec<_> = (0..self.items.len())
            .filter_map(|i| score(&self.items[i].label, &self.filter).map(|s| (s, i)))
            .collect();
        scored.sort_by_key(|&(s, _)| s);
        self.matches = scored.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.matches.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    /// Body rows reserved (list and scroll info): stable while filtering so the dialog does not jump.
    fn list_rows(&self) -> usize {
        self.items.len().clamp(1, MAX_VISIBLE) + usize::from(self.items.len() > MAX_VISIBLE)
    }

    fn label_column(&self) -> usize {
        let widest = self.items.iter().map(|i| i.label.width()).max().unwrap_or(0);
        widest.min(LABEL_COLUMN_MAX)
    }

    fn body(&self, theme: &Theme) -> Vec<Line<'static>> {
        if self.matches.is_empty() {
            return vec![Line::styled("  No matches", theme.fg(Token::Muted))];
        }
        let len = self.matches.len();
        let start = self
            .selected
            .saturating_sub(MAX_VISIBLE / 2)
            .min(len.saturating_sub(MAX_VISIBLE));
        let end = (start + MAX_VISIBLE).min(len);
        let column = self.label_column();
        let mut rows: Vec<_> = (start..end)
            .map(|pos| {
                let item = &self.items[self.matches[pos]];
                let mut row = option_row(&item.label, pos == self.selected, theme);
                if let Some(d) = &item.description {
                    let pad = column.saturating_sub(item.label.width()) + 2;
                    row.push_span(Span::styled(format!("{}{d}", " ".repeat(pad)), theme.fg(Token::Muted)));
                }
                row
            })
            .collect();
        if start > 0 || end < len {
            let info = format!("  ({}/{len})", self.selected + 1);
            rows.push(Line::styled(info, theme.fg(Token::Muted)));
        }
        rows
    }
}

/// How well `label` matches `query` (lower is better): a substring by its position, else the letters of `query`
/// in order by the span they cover. Case-insensitive. `None`: no match.
fn score(label: &str, query: &str) -> Option<(u8, usize)> {
    let label = label.to_lowercase();
    let query = query.to_lowercase();
    if let Some(pos) = label.find(&query) {
        return Some((0, pos));
    }
    let mut chars = label.char_indices();
    let mut first = None;
    let mut last = 0;
    for q in query.chars() {
        let (i, _) = chars.find(|&(_, c)| c == q)?;
        first.get_or_insert(i);
        last = i;
    }
    Some((1, last - first.unwrap_or(0)))
}

impl Component for Select {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome
            .height(u16::try_from(self.list_rows()).unwrap_or(u16::MAX), width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let gap = if self.filter.is_empty() {
            Line::default()
        } else {
            Line::from(vec![
                Span::styled("filter ", theme.fg(Token::Muted)),
                Span::styled(self.filter.clone(), theme.fg(Token::Accent)),
            ])
        };
        let mut body = self.body(theme);
        body.resize(self.list_rows(), Line::default());
        self.chrome.render(area, buf, theme, gap, body);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = isize::try_from(MAX_VISIBLE).unwrap_or(isize::MAX);
        match key.code {
            KeyCode::Up => self.move_by(-1),
            KeyCode::Char('p') if ctrl => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Char('n') if ctrl => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Enter => {
                if let Some(i) = self.selected() {
                    self.outcome = Some(DialogOutcome::Selected(i));
                }
            }
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            KeyCode::Backspace => {
                let mut filter = self.filter.clone();
                filter.pop();
                self.set_filter(filter);
            }
            KeyCode::Char('u') if ctrl => self.set_filter(String::new()),
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.set_filter(format!("{}{c}", self.filter));
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        let line = text.lines().next().unwrap_or_default();
        self.set_filter(format!("{}{}", self.filter, line.trim()));
        Handled::Consumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(s: &mut Select, text: &str) {
        for c in text.chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn score_prefers_substrings_then_tight_subsequences() {
        assert_eq!(score("Claude Sonnet", "son"), Some((0, 7)));
        assert_eq!(score("gpt-5", "G5"), Some((1, 4)));
        assert_eq!(score("abc", "cb"), None);
        assert_eq!(score("anything", ""), Some((0, 0)));
    }

    #[test]
    fn filtering_orders_and_selects_first_match() {
        let mut s = Select::new("Model", ["gpt-5", "sonnet", "opus", "gemini-pro", "son-of-gpt"]);
        typed(&mut s, "son");
        assert_eq!(s.filter(), "son");
        assert_eq!(s.matches, [1, 4]);
        assert_eq!(s.selected(), Some(1));
        typed(&mut s, "x");
        assert_eq!(s.selected(), None);
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), None, "enter with no match does nothing");
        s.handle_key(key(KeyCode::Backspace));
        s.handle_key(key(KeyCode::Down));
        s.handle_key(key(KeyCode::Enter));
        assert_eq!(s.outcome(), Some(DialogOutcome::Selected(4)));
        // the substring in "gpt-5" beats the scattered letters in "gemini-pro"
        let mut s = Select::new("Model", ["gemini-pro", "gpt-5"]);
        typed(&mut s, "gp");
        assert_eq!(s.matches, [1, 0]);
        s.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(s.matches, [0, 1]);
        s.handle_paste("pro\nignored");
        assert_eq!(s.filter(), "pro");
    }

    #[test]
    fn navigation_clamps() {
        let items: Vec<String> = (1..=40).map(|i| format!("item {i}")).collect();
        let mut s = Select::new("Pick", items);
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        s.handle_key(key(KeyCode::Up));
        assert_eq!(s.selected(), Some(0));
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.selected(), Some(10));
        s.handle_key(ctrl('n'));
        s.handle_key(ctrl('p'));
        s.handle_key(key(KeyCode::Down));
        assert_eq!(s.selected(), Some(11));
        s.handle_key(key(KeyCode::End));
        assert_eq!(s.selected(), Some(39));
        s.handle_key(key(KeyCode::PageDown));
        assert_eq!(s.selected(), Some(39));
        s.handle_key(key(KeyCode::PageUp));
        assert_eq!(s.selected(), Some(29));
        s.handle_key(key(KeyCode::Home));
        assert_eq!(s.selected(), Some(0));
        assert_eq!(s.handle_key(key(KeyCode::F(2))), Handled::Ignored);
        s.handle_key(key(KeyCode::Esc));
        assert_eq!(s.outcome(), Some(DialogOutcome::Cancelled));
    }

    #[test]
    fn height_is_stable_while_filtering() {
        let items: Vec<String> = (1..=40).map(|i| format!("item {i}")).collect();
        let mut s = Select::new("Pick", items).with_description("one\ntwo");
        let h = s.height(80);
        assert_eq!(h, 4 + 3 + 11 + 4);
        typed(&mut s, "item 3");
        assert_eq!(s.height(80), h);
        assert_eq!(Select::new("Empty", Vec::<String>::new()).height(80), 9);
    }
}
