//! Text helpers for the editor: positions, grapheme steps, word boundaries, display width and soft-wrapping.

use crate::text::slice_or_empty;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;

/// A cursor position: logical line and byte offset (always on a grapheme boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Pos {
    pub(super) line: usize,
    pub(super) col: usize,
}

/// One visual row of the wrapped text: a byte range of logical line `line`; `last` marks the line's final row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) line: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) last: bool,
}

/// Display width in terminal cells, summed per grapheme (as ratatui draws it).
pub(super) fn width(s: &str) -> usize {
    s.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// The grapheme boundary before `at` (0 at the start).
pub(super) fn prev_grapheme(s: &str, at: usize) -> usize {
    GraphemeCursor::new(at, s.len(), true)
        .prev_boundary(s, 0)
        .ok()
        .flatten()
        .unwrap_or(0)
}

/// The grapheme boundary after `at` (`s.len()` at the end).
pub(super) fn next_grapheme(s: &str, at: usize) -> usize {
    GraphemeCursor::new(at, s.len(), true)
        .next_boundary(s, 0)
        .ok()
        .flatten()
        .unwrap_or(s.len())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(g: &str) -> Class {
    match g.chars().next() {
        Some(c) if c.is_whitespace() => Class::Space,
        Some(c) if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Punct,
    }
}

/// Start of the word before `at`: skips whitespace, then one run of word or punctuation graphemes.
pub(super) fn word_left(s: &str, at: usize) -> usize {
    let mut pos = at;
    let mut it = slice_or_empty(s, ..at).grapheme_indices(true).rev().peekable();
    while let Some((i, _)) = it.next_if(|(_, g)| class(g) == Class::Space) {
        pos = i;
    }
    if let Some(&(_, g)) = it.peek() {
        let c = class(g);
        while let Some((i, _)) = it.next_if(|(_, g)| class(g) == c) {
            pos = i;
        }
    }
    pos
}

/// End of the word after `at`: skips whitespace, then one run of word or punctuation graphemes.
pub(super) fn word_right(s: &str, at: usize) -> usize {
    let mut pos = at;
    let mut it = slice_or_empty(s, at..).grapheme_indices(true).peekable();
    while let Some((i, g)) = it.next_if(|(_, g)| class(g) == Class::Space) {
        pos = at + i + g.len();
    }
    if let Some(&(_, g)) = it.peek() {
        let c = class(g);
        while let Some((i, g)) = it.next_if(|(_, g)| class(g) == c) {
            pos = at + i + g.len();
        }
    }
    pos
}

/// Soft-wraps `s` into byte ranges of at most `max` cells. Breaks after the last whitespace that fits, else before the
/// grapheme that overflows; whitespace that overflows hangs at the row end (the editor keeps one spare column).
pub(super) fn wrap(s: &str, max: usize) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    let (mut start, mut w) = (0, 0);
    let mut brk: Option<(usize, usize)> = None; // (byte after a whitespace, width up to it)
    for (i, g) in s.grapheme_indices(true) {
        let gw = UnicodeWidthStr::width(g);
        let space = class(g) == Class::Space;
        if w + gw > max && i > start && space {
            rows.push((start, i + g.len()));
            (start, w, brk) = (i + g.len(), 0, None);
            continue;
        }
        // A break moves the row's start back to the last space, so the grapheme that caused it is checked again on the
        // shorter row: it may still overflow there (a wide one after a space at 3 columns), and it breaks again.
        while w + gw > max && i > start {
            let (cut, cut_w) = brk.unwrap_or((i, w));
            rows.push((start, cut));
            (start, w, brk) = (cut, w - cut_w, None);
        }
        w += gw;
        if space {
            brk = Some((i + g.len(), w));
        }
    }
    rows.push((start, s.len()));
    rows
}

/// The position in `row` of `s` closest to display column `goal` without passing it. Only the line's last row may
/// put the cursor after its last grapheme (elsewhere that position is the start of the next row).
pub(super) fn col_at(s: &str, row: Row, goal: usize) -> usize {
    let (mut best, mut w) = (row.start, 0);
    for (i, g) in slice_or_empty(s, row.start..row.end).grapheme_indices(true) {
        if w > goal {
            break;
        }
        best = row.start + i;
        w += UnicodeWidthStr::width(g);
    }
    if row.last && w <= goal { row.end } else { best }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(s: &str, max: usize) -> Vec<&str> {
        wrap(s, max).into_iter().map(|(a, b)| slice_or_empty(s, a..b)).collect()
    }

    #[test]
    fn graphemes_and_width() {
        let s = "a中👍🏽e\u{301}";
        assert_eq!(width(s), 1 + 2 + 2 + 1);
        assert_eq!(next_grapheme(s, 1), 4);
        assert_eq!(next_grapheme(s, 4), 12);
        assert_eq!(prev_grapheme(s, s.len()), 12);
        assert_eq!(prev_grapheme(s, 0), 0);
        assert_eq!(next_grapheme(s, s.len()), s.len());
    }

    #[test]
    fn words() {
        let s = "foo.bar  baz";
        assert_eq!(word_left(s, s.len()), 9);
        assert_eq!(word_left(s, 9), 4);
        assert_eq!(word_left(s, 4), 3);
        assert_eq!(word_left(s, 3), 0);
        assert_eq!(word_right(s, 0), 3);
        assert_eq!(word_right(s, 3), 4);
        assert_eq!(word_right(s, 7), 12);
        assert_eq!(word_left("   ", 3), 0);
    }

    #[test]
    fn wraps_at_words_wide_chars_and_long_runs() {
        assert_eq!(rows("hello world foo", 11), ["hello world ", "foo"]);
        assert_eq!(rows("hello world foo", 8), ["hello ", "world ", "foo"]);
        assert_eq!(rows("hello world", 5), ["hello ", "world"]);
        assert_eq!(rows("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(rows("中文字符", 5), ["中文", "字符"]);
        assert_eq!(rows("", 5), [""]);
        assert_eq!(rows("中", 1), ["中"]);
        // A last space that fits, or one wider than the room, opens no empty row after it.
        assert_eq!(rows("hello ", 6), ["hello "]);
        assert_eq!(rows("\u{3000}", 1), ["\u{3000}"]);
    }

    #[test]
    fn col_at_respects_row_ends() {
        let s = "ab中cd";
        let row = Row {
            line: 0,
            start: 0,
            end: s.len(),
            last: true,
        };
        assert_eq!(col_at(s, row, 0), 0);
        assert_eq!(col_at(s, row, 3), 2);
        assert_eq!(col_at(s, row, 4), 5);
        assert_eq!(col_at(s, row, 99), s.len());
        let mid = Row { last: false, ..row };
        assert_eq!(col_at(s, mid, 99), 6);
    }

    /// Runs `f` on its own thread and fails when it does not return within two seconds: a layout loop that cannot
    /// advance (a grapheme wider than the room, found by the chaos run at 4 columns) hangs rather than panics.
    fn within_two_seconds<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()).ok());
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("the wrap did not return within two seconds")
    }

    proptest::proptest! {
        #![proptest_config(spidair_testkit::hostile::cases())]

        /// Every width from 0 to 8: the rows terminate, cover the text in order, and fit (a row wider than the width is
        /// one grapheme that does not fit a row by itself, or the whitespace that hangs past the edge).
        #[test]
        fn wrap_terminates_and_fits_at_small_widths(text in spidair_testkit::hostile::hostile_text(), max in 0usize..=8) {
            let owned = text.clone();
            let rows = within_two_seconds(move || wrap(&owned, max));
            let mut at = 0;
            for &(start, end) in &rows {
                proptest::prop_assert_eq!(start, at, "rows cover the text in order");
                proptest::prop_assert!(end >= start);
                at = end;
                let row = slice_or_empty(&text, start..end);
                // Whitespace that overflows hangs at the row end (the doc of `wrap`): the fit is measured without the
                // graphemes the editor classes as space. At width 0 nothing fits, so only termination is checked there.
                let body: Vec<&str> = row.graphemes(true).collect();
                let kept = body.iter().rposition(|g| class(g) != Class::Space).map_or(0, |last| last + 1);
                let fitted: usize = body[..kept].iter().map(|g| UnicodeWidthStr::width(*g)).sum();
                proptest::prop_assert!(
                    max == 0 || fitted <= max || kept <= 1,
                    "row {row:?} is {fitted} cells wide at {max} columns"
                );
            }
            proptest::prop_assert_eq!(at, text.len(), "rows reach the end of the text");
        }
    }
}
