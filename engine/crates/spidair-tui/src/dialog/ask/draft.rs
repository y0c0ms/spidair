//! The typed answer of the "Type something." row: one line, a cursor moved by grapheme, and a window that keeps the
//! cursor in view when the text is wider than the row.

use crate::text::slice_or_empty;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// A line of text with its cursor (a byte offset on a grapheme boundary).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Draft {
    text: String,
    cursor: usize,
}

impl Draft {
    /// The text typed so far.
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// True when the text is empty or only spaces: a blank draft is no answer.
    pub(super) fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Inserts `c` at the cursor.
    pub(super) fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Inserts pasted text on one line: line breaks and tabs become spaces, control characters are dropped.
    pub(super) fn paste(&mut self, text: &str) {
        for c in text
            .chars()
            .map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c })
        {
            if !c.is_control() {
                self.insert(c);
            }
        }
    }

    /// Deletes the grapheme before the cursor.
    pub(super) fn backspace(&mut self) {
        let prev = self.prev();
        self.text.replace_range(prev..self.cursor, "");
        self.cursor = prev;
    }

    /// Deletes the grapheme after the cursor.
    pub(super) fn delete(&mut self) {
        let next = self.next();
        self.text.replace_range(self.cursor..next, "");
    }

    /// Moves the cursor one grapheme left.
    pub(super) fn left(&mut self) {
        self.cursor = self.prev();
    }

    /// Moves the cursor one grapheme right.
    pub(super) fn right(&mut self) {
        self.cursor = self.next();
    }

    /// Moves the cursor to the start.
    pub(super) fn home(&mut self) {
        self.cursor = 0;
    }

    /// Moves the cursor to the end.
    pub(super) fn end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Empties the text (Ctrl+U).
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// The first byte to show and the cursor's column, for a window `width` columns wide: the text before the cursor
    /// is cut from the front until the cursor fits.
    pub(super) fn window(&self, width: usize) -> (usize, usize) {
        // Walked back from the cursor over what fits: a long paste is measured once, not once per character cut.
        let (mut start, mut used) = (self.cursor, 0);
        for grapheme in slice_or_empty(&self.text, 0..self.cursor).graphemes(true).rev() {
            let next = used + grapheme.width();
            if next >= width {
                break;
            }
            (start, used) = (start - grapheme.len(), next);
        }
        (start, used)
    }

    /// The text from `start` on (the window's text, before the cursor and after it).
    pub(super) fn split_at_cursor(&self, start: usize) -> (&str, &str) {
        (
            slice_or_empty(&self.text, start..self.cursor),
            slice_or_empty(&self.text, self.cursor..),
        )
    }

    fn prev(&self) -> usize {
        slice_or_empty(&self.text, ..self.cursor)
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        slice_or_empty(&self.text, self.cursor..)
            .graphemes(true)
            .next()
            .map_or(self.cursor, |g| self.cursor + g.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_moves_by_grapheme() {
        let mut d = Draft::default();
        for c in "ae\u{301}中b".chars() {
            d.insert(c);
        }
        d.left();
        d.left();
        d.backspace();
        assert_eq!(d.text(), "a中b");
        d.delete();
        assert_eq!(d.text(), "ab");
        d.home();
        d.right();
        d.insert('x');
        assert_eq!(d.text(), "axb");
        d.end();
        d.paste("c\nd\te\u{7}");
        assert_eq!(d.text(), "axbc d e");
        d.clear();
        assert!(d.is_blank());
        d.backspace();
        d.delete();
        d.left();
        d.right();
        assert_eq!(d.text(), "");
    }

    #[test]
    fn window_keeps_the_cursor_in_view() {
        let mut d = Draft::default();
        d.paste("abcdefghij");
        let (start, col) = d.window(4);
        assert_eq!(
            slice_or_empty(d.text(), start..),
            "hij",
            "the cursor is at the end: the window shows the last columns"
        );
        assert_eq!(col, 3);
        d.home();
        assert_eq!(d.window(4), (0, 0));
        assert_eq!(d.split_at_cursor(0), ("", "abcdefghij"));
    }

    /// The window is the longest end of the text before the cursor that leaves the cursor a column, and a long paste
    /// is measured in one walk.
    #[test]
    fn the_window_of_a_long_draft_is_found_without_measuring_it_again_and_again() {
        let mut d = Draft::default();
        d.paste(&"中a".repeat(100_000));
        let started = std::time::Instant::now();
        for _ in 0..20 {
            assert_eq!(d.window(6).1, 4, "中a fits, 中a中a does not");
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(d.window(7), (d.cursor - "中a中a".len(), 6));
        assert_eq!(d.window(1), (d.cursor, 0));
    }
}
