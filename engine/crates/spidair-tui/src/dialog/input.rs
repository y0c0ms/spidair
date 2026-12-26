//! One line of text (Pi `ui.input`), optionally masked.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{Chrome, DialogOutcome};
use crate::component::{Component, Handled};
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

const HINTS: &[(&str, &str)] = &[("enter", "submit"), ("esc", "cancel")];
/// Pi's input prompt.
const PROMPT: &str = "> ";
/// Columns before the text: the dialog's padding and the prompt.
const LEFT: u16 = 3;
const MASK: &str = "•";

/// A single-line text field. Cursor moves by grapheme and counts display width; the view scrolls to keep it in
/// sight. Keys: arrows, Home/End (Ctrl+A/E), Backspace/Delete, Ctrl+W or Alt+Backspace (word), Ctrl+U/K (to
/// start/end); Enter submits, Esc cancels.
#[derive(Debug, Clone)]
pub struct Input {
    pub(super) chrome: Chrome,
    placeholder: String,
    masked: bool,
    text: String,
    /// Byte offset, always on a grapheme boundary.
    cursor: usize,
    /// First visible column of the text.
    scroll: usize,
    outcome: Option<DialogOutcome>,
}

impl Input {
    /// An empty field titled `title`.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            chrome: Chrome::new(title, None, HINTS),
            placeholder: String::new(),
            masked: false,
            text: String::new(),
            cursor: 0,
            scroll: 0,
            outcome: None,
        }
    }

    /// Dim text shown while the field is empty.
    #[must_use]
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Initial text, cursor at its end.
    #[must_use]
    #[cfg(test)]
    pub fn with_value(mut self, value: &str) -> Self {
        self.insert(value);
        self
    }

    /// Adds a description below the title.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.chrome.description = Some(description.into());
        self
    }

    /// Shows every grapheme as `•` (passwords, keys).
    #[must_use]
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// The text entered so far.
    pub fn value(&self) -> &str {
        &self.text
    }

    /// `Some` once submitted or cancelled.
    pub fn outcome(&self) -> Option<DialogOutcome> {
        self.outcome.clone()
    }

    fn insert(&mut self, text: &str) {
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    fn prev(&self) -> usize {
        slice_or_empty(&self.text, ..self.cursor)
            .graphemes(true)
            .next_back()
            .map_or(0, |g| self.cursor - g.len())
    }

    fn next(&self) -> usize {
        slice_or_empty(&self.text, self.cursor..)
            .graphemes(true)
            .next()
            .map_or(self.cursor, |g| self.cursor + g.len())
    }

    /// Start of the word before the cursor (skipping spaces first).
    fn word_start(&self) -> usize {
        let before = slice_or_empty(&self.text, ..self.cursor).trim_end();
        before
            .char_indices()
            .rfind(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }

    /// Deletes `from..to` and leaves the cursor at `from`.
    fn delete(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cursor = from;
    }

    /// Display width of `s` as shown (masked or not).
    fn width_of(&self, s: &str) -> usize {
        if self.masked {
            s.graphemes(true).count()
        } else {
            s.width()
        }
    }

    fn cursor_col(&self) -> usize {
        self.width_of(slice_or_empty(&self.text, ..self.cursor))
    }

    /// The visible part of the text for a view `view` columns wide, scrolling to keep the cursor inside.
    fn visible(&mut self, view: usize) -> String {
        let col = self.cursor_col();
        if col < self.scroll {
            self.scroll = col;
        } else if col >= self.scroll + view {
            self.scroll = col + 1 - view;
        }
        let mut out = String::new();
        let mut at = 0;
        for g in self.text.graphemes(true) {
            let shown = if self.masked { MASK } else { g };
            let w = self.width_of(g);
            if at >= self.scroll && at + w <= self.scroll + view {
                out.push_str(shown);
            }
            at += w;
        }
        out
    }

    fn edit(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Left => self.cursor = self.prev(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Backspace if alt => self.delete(self.word_start(), self.cursor),
            KeyCode::Char('w') if ctrl => self.delete(self.word_start(), self.cursor),
            KeyCode::Backspace => self.delete(self.prev(), self.cursor),
            KeyCode::Delete => self.delete(self.cursor, self.next()),
            KeyCode::Char('u') if ctrl => self.delete(0, self.cursor),
            KeyCode::Char('k') if ctrl => self.text.truncate(self.cursor),
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }
}

impl Component for Input {
    fn height(&mut self, width: u16) -> u16 {
        self.chrome.height(1, width)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let view = usize::from(area.width.saturating_sub(LEFT)).max(1);
        let mut line = Line::from(Span::styled(PROMPT, theme.fg(Token::Accent)));
        if self.text.is_empty() {
            line.push_span(Span::styled(self.placeholder.clone(), theme.fg(Token::Dim)));
        } else {
            line.push_span(Span::styled(self.visible(view), theme.fg(Token::Text)));
        }
        self.chrome.render(area, buf, theme, Line::default(), vec![line]);
    }

    fn handle_key(&mut self, key: KeyEvent) -> Handled {
        if self.chrome.page(key.code) {
            return Handled::Consumed;
        }
        match key.code {
            KeyCode::Enter => self.outcome = Some(DialogOutcome::Submitted(self.text.clone())),
            KeyCode::Esc => self.outcome = Some(DialogOutcome::Cancelled),
            _ if self.edit(key) => {}
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        self.insert(&text.replace(['\n', '\t'], " "));
        Handled::Consumed
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        let col = self.cursor_col().saturating_sub(self.scroll);
        let x = area
            .x
            .saturating_add(LEFT)
            .saturating_add(u16::try_from(col).unwrap_or(u16::MAX));
        let y = area.y + self.chrome.body_row(area.width);
        (x < area.right() && y < area.bottom()).then_some(Position::new(x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn typed(i: &mut Input, text: &str) {
        for c in text.chars() {
            assert_eq!(i.handle_key(key(KeyCode::Char(c))), Handled::Consumed);
        }
    }

    #[test]
    fn editing_moves_by_grapheme() {
        let mut i = Input::new("Name");
        typed(&mut i, "ae\u{301}中b");
        i.handle_key(key(KeyCode::Left));
        i.handle_key(key(KeyCode::Left));
        assert_eq!(i.cursor_col(), 2, "after a and é (one grapheme, width 1)");
        i.handle_key(key(KeyCode::Backspace));
        assert_eq!(i.value(), "a中b");
        i.handle_key(key(KeyCode::Delete));
        assert_eq!(i.value(), "ab");
        i.handle_key(ctrl('e'));
        i.handle_key(key(KeyCode::Right));
        assert_eq!(i.cursor, 2);
        i.handle_key(ctrl('a'));
        i.handle_key(key(KeyCode::Left));
        typed(&mut i, "x");
        assert_eq!(i.value(), "xab");
        i.handle_key(ctrl('k'));
        assert_eq!(i.value(), "x");
        i.handle_key(key(KeyCode::End));
        i.handle_paste("one\ttwo\nthree");
        assert_eq!(i.value(), "xone two three");
        i.handle_key(ctrl('w'));
        assert_eq!(i.value(), "xone two ");
        i.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT));
        assert_eq!(i.value(), "xone ");
        i.handle_key(key(KeyCode::Home));
        i.handle_key(key(KeyCode::End));
        i.handle_key(ctrl('u'));
        assert_eq!(i.value(), "");
        assert_eq!(i.handle_key(key(KeyCode::F(1))), Handled::Ignored);
        assert_eq!(i.handle_key(ctrl('x')), Handled::Ignored);
    }

    #[test]
    fn submit_and_cancel() {
        let mut i = Input::new("Name").with_value("bob");
        assert_eq!(i.outcome(), None);
        i.handle_key(key(KeyCode::Enter));
        assert_eq!(i.outcome(), Some(DialogOutcome::Submitted("bob".into())));
        let mut i = Input::new("Name");
        i.handle_key(key(KeyCode::Esc));
        assert_eq!(i.outcome(), Some(DialogOutcome::Cancelled));
    }

    #[test]
    fn view_scrolls_with_the_cursor() {
        let mut i = Input::new("Name").with_value("abcdefghij");
        assert_eq!(i.visible(4), "hij");
        assert_eq!(i.scroll, 7);
        i.handle_key(key(KeyCode::Home));
        assert_eq!(i.visible(4), "abcd");
        let mut m = Input::new("Key").masked().with_value("中中中");
        assert_eq!(m.visible(10), "•••");
        assert_eq!(m.cursor_col(), 3);
    }

    #[test]
    fn cursor_position_follows_layout() {
        let mut i = Input::new("Name").with_value("ab");
        let area = Rect::new(2, 5, 20, 9);
        let mut buf = Buffer::empty(area);
        i.render(area, &mut buf, &Theme::default());
        assert_eq!(i.cursor(area), Some(Position::new(2 + 3 + 2, 5 + 4)));
        let described = Input::new("Name").with_description("why");
        assert_eq!(described.cursor(area), Some(Position::new(5, 5 + 6)));
        assert_eq!(i.cursor(Rect::new(0, 0, 20, 2)), None);
    }
}
