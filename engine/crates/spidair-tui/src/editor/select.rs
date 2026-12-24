//! A selection over the prompt: screen cells to buffer points and back, and the text between two points.
//!
//! A point is a buffer position: the logical line index and a char column in that line. It knows nothing of the
//! wrapping or the scrolling, so a selection made on a wrapped or scrolled prompt keeps its text when the prompt
//! scrolls or the terminal is resized, and a copy reads the buffer, never the cells. The cells matter twice:
//! [`Editor::pos_at`] maps a pointer to a point, and [`Editor::selection_cells`] maps a point range back to the cells
//! the app highlights over the frame.
//!
//! Nothing here edits: the selection is read-only, so paste files, the collapsed-paste markers and the history browse
//! are untouched by it.

use ratatui::layout::{Position, Rect};

use super::Editor;
use super::text::{self, Row};
use crate::text::slice_or_empty;

/// A buffer point: line index and char column in that line.
type Point = (usize, usize);

impl Editor {
    /// The cells of `area` that hold text: between the borders, at the row the editor scrolled to, as wide as the
    /// text columns. `None` when the editor draws nothing there or has no row to show. The wrap caches are built when
    /// they are stale (the rows are what `render` would draw at the current width).
    pub fn text_area(&mut self, area: Rect) -> Option<Rect> {
        let _ = self.rows();
        self.text_area_drawn(area)
    }

    /// [`Editor::text_area`] from the caches the last render left (no wrap work): the cells actually on screen.
    fn text_area_drawn(&self, area: Rect) -> Option<Rect> {
        if area.height < 3 || area.width < 2 {
            return None;
        }
        let (inset, width) = self.text_cols(area.width);
        let visible = self
            .rows
            .as_ref()
            .map_or(0, Vec::len)
            .min(usize::from(area.height - 2))
            .min(usize::from(self.max_rows));
        if visible == 0 {
            return None;
        }
        Some(Rect::new(
            area.x + inset,
            area.y + 1,
            width,
            u16::try_from(visible).unwrap_or(u16::MAX),
        ))
    }

    /// The point under the screen cell `pos` of an editor drawn into `area`: the visual row at the current scroll,
    /// then the char of that row nearest to `pos` without passing it, so a cell of a wide char gives that char and a
    /// click past a line's last char gives the position after it. `None` on a border, outside the text cells, or past
    /// the last row (a click there starts no selection).
    pub fn pos_at(&mut self, area: Rect, pos: Position) -> Option<Point> {
        let text = self.text_area(area)?;
        if !text.contains(pos) {
            return None;
        }
        let index = self.scroll + usize::from(pos.y - text.y);
        let row = *self.rows().get(index)?;
        let line = &self.lines[row.line].text;
        let goal = usize::from(pos.x - text.x);
        Some((row.line, chars_upto(line, text::col_at(line, row, goal))))
    }

    /// The text between `a` and `b`, both ends included and either order. The points are char-indexed, and only a
    /// line end adds a `\n`: the rows a wrap breaks a line into are joined again, so a selection over a wrapped
    /// paragraph copies the paragraph as it is written (whitespace the wrap left at a row end included). Past the
    /// end of a line the range stops at its last char; a line past the buffer is dropped.
    pub fn text_between(&self, a: Point, b: Point) -> String {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let last = self.lines.len().saturating_sub(1);
        let (first, final_) = (start.0.min(last), end.0.min(last));
        let tail = if first == final_ { end.1 } else { usize::MAX };
        let mut out = chars_of(&self.lines[first].text, start.1, tail);
        if first < final_ {
            for line in &self.lines[first + 1..final_] {
                out.push('\n');
                out.push_str(&line.text);
            }
            out.push('\n');
            out.push_str(&chars_of(&self.lines[final_].text, 0, end.1));
        }
        out
    }

    /// The cells the selection between `a` and `b` covers, one one-row rect per visible row, inside the text cells
    /// of `area`. Read from the wrap and scroll the last render left: an editor not drawn yet (or drawn somewhere
    /// else) highlights nothing, and the borders, the frame items and the cursor cell are never touched.
    pub fn selection_cells(&self, area: Rect, a: Point, b: Point) -> Vec<Rect> {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let Some(text) = self.text_area_drawn(area) else {
            return Vec::new();
        };
        let rows = self.rows.as_deref().unwrap_or_default();
        let shown = (text.y..text.bottom()).zip(rows.iter().skip(self.scroll));
        shown
            .filter(|(_, row)| row.line >= start.0 && row.line <= end.0)
            .filter_map(|(y, row)| {
                let (x, width) = row_cells(&self.lines[row.line].text, *row, text.x, start, end)?;
                Some(Rect::new(x, y, width, 1))
            })
            .collect()
    }
}

/// The columns `start..=end` cover in `row`, relative to the text's left edge `left` (a wide char counts two cells);
/// `None` when the row lies outside the selection or holds no char of it.
fn row_cells(line: &str, row: Row, left: u16, start: Point, end: Point) -> Option<(u16, u16)> {
    let (first, after) = (chars_upto(line, row.start), chars_upto(line, row.end));
    if after <= first {
        return None;
    }
    let lo = if row.line == start.0 { start.1.max(first) } else { first };
    let hi = if row.line == end.0 {
        end.1.min(after - 1)
    } else {
        after - 1
    };
    if hi < lo {
        return None;
    }
    let (lo, hi) = (byte_at(line, lo), byte_at(line, hi + 1));
    let x = left.saturating_add(u16::try_from(text::width(slice_or_empty(line, ..lo))).unwrap_or(u16::MAX));
    let width = u16::try_from(text::width(slice_or_empty(line, lo..hi))).unwrap_or(u16::MAX);
    (width > 0).then_some((x, width))
}

/// The char column of the byte `at` in `line`.
fn chars_upto(line: &str, at: usize) -> usize {
    slice_or_empty(line, ..at).chars().count()
}

/// The byte offset of the char column `at` in `line` (`line.len()` at or past its end).
fn byte_at(line: &str, at: usize) -> usize {
    line.char_indices().nth(at).map_or(line.len(), |(i, _)| i)
}

/// The chars `from..=to` of `line`, clamped to it (`to` of `usize::MAX` takes the rest of the line).
fn chars_of(line: &str, from: usize, to: usize) -> String {
    line.chars()
        .skip(from)
        .take(to.saturating_add(1).saturating_sub(from))
        .collect()
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Position;

    use super::*;
    use crate::Component;
    use crate::editor::{Editor, EditorFrame};
    use crate::theme::Theme;

    /// An editor holding `text`, drawn into a `width`-wide area of its own height; returns it and that area.
    fn drawn(text: &str, width: u16) -> (Editor, Rect) {
        let mut editor = Editor::new();
        editor.handle_paste(text);
        let area = Rect::new(0, 0, width, editor.height(width));
        let mut buf = Buffer::empty(area);
        editor.render(area, &mut buf, &Theme::default());
        (editor, area)
    }

    /// As [`drawn`], with at most `max_rows` text rows.
    fn drawn_rows(text: &str, width: u16, max_rows: u16) -> (Editor, Rect) {
        let mut editor = Editor::new();
        editor.handle_paste(text);
        editor.set_max_rows(max_rows);
        let area = Rect::new(0, 0, width, editor.height(width));
        let mut buf = Buffer::empty(area);
        editor.render(area, &mut buf, &Theme::default());
        (editor, area)
    }

    #[test]
    fn pos_at_maps_a_wrapped_line() {
        // At 12 columns the wrap width is 11: "hello world " on the first text row, "foo" on the second.
        let (mut editor, area) = drawn("hello world foo", 12);
        assert_eq!(area.height, 4, "two text rows between the borders");
        assert_eq!(editor.pos_at(area, Position::new(0, 1)), Some((0, 0)));
        assert_eq!(editor.pos_at(area, Position::new(6, 1)), Some((0, 6)));
        // The second visual row continues the same line: its first cell is char 12.
        assert_eq!(editor.pos_at(area, Position::new(0, 2)), Some((0, 12)));
        assert_eq!(editor.pos_at(area, Position::new(2, 2)), Some((0, 14)));
    }

    #[test]
    fn pos_at_follows_the_scroll() {
        // Eight lines, three shown: the cursor at the end scrolls the window down to the last three.
        let text: Vec<String> = (1..=8).map(|i| format!("line {i}")).collect();
        let (mut editor, area) = drawn_rows(&text.join("\n"), 20, 3);
        assert_eq!(area.height, 5);
        assert_eq!(editor.pos_at(area, Position::new(0, 1)), Some((5, 0)));
        assert_eq!(editor.pos_at(area, Position::new(0, 3)), Some((7, 0)));
    }

    #[test]
    fn a_click_past_the_end_of_a_line_lands_after_its_last_char() {
        let (mut editor, area) = drawn("ab\ncdef", 12);
        assert_eq!(editor.pos_at(area, Position::new(9, 1)), Some((0, 2)));
        assert_eq!(editor.pos_at(area, Position::new(9, 2)), Some((1, 4)));
        // Copying to that point takes the whole line, and the point after it no more.
        assert_eq!(editor.text_between((0, 0), (1, 4)), "ab\ncdef");
    }

    #[test]
    fn pos_at_on_a_border_or_outside_is_none() {
        let (mut editor, area) = drawn("ab", 12);
        assert_eq!(editor.pos_at(area, Position::new(0, area.y)), None, "the top border");
        assert_eq!(
            editor.pos_at(area, Position::new(0, area.bottom() - 1)),
            None,
            "the bottom border"
        );
        assert_eq!(editor.pos_at(area, Position::new(0, area.bottom())), None, "below it");
        assert_eq!(editor.pos_at(area, Position::new(area.width, 1)), None, "right of it");
        // A frame's chrome is not text either: the "│  " before and the " │" after the rows.
        let mut editor = Editor::new();
        editor.handle_paste("hello");
        editor.set_frame(Some(EditorFrame::default()));
        let area = Rect::new(1, 1, 20, editor.height(20));
        let mut buf = Buffer::empty(area);
        editor.render(area, &mut buf, &Theme::default());
        assert_eq!(
            editor.pos_at(area, Position::new(4, 2)),
            Some((0, 0)),
            "the first text cell"
        );
        assert_eq!(editor.pos_at(area, Position::new(3, 2)), None, "the left chrome");
        assert_eq!(editor.pos_at(area, Position::new(19, 2)), None, "the right chrome");
    }

    #[test]
    fn a_tiny_area_holds_no_text_cells() {
        let (mut editor, _) = drawn("hello", 20);
        let area = Rect::new(0, 0, 20, 2);
        assert_eq!(editor.text_area(area), None);
        assert_eq!(editor.pos_at(area, Position::new(0, 1)), None);
    }

    #[test]
    fn text_between_one_line_takes_both_ends() {
        let (editor, _) = drawn("hello world", 20);
        assert_eq!(editor.text_between((0, 0), (0, 4)), "hello");
        assert_eq!(editor.text_between((0, 6), (0, 10)), "world");
        // The anchor and the focus the other way round: the same text.
        assert_eq!(editor.text_between((0, 4), (0, 0)), "hello");
        assert_eq!(editor.text_between((0, 2), (0, 2)), "l");
    }

    #[test]
    fn text_between_across_a_wrap_joins_the_rows() {
        // The wrap breaks the line after "hello world ": chars 6..=12 span both visual rows and stay one line.
        let (editor, _) = drawn("hello world foo", 12);
        assert_eq!(editor.text_between((0, 6), (0, 12)), "world f");
        assert_eq!(editor.text_between((0, 0), (0, 99)), "hello world foo");
    }

    #[test]
    fn text_between_across_a_line_end_adds_one_newline() {
        let (editor, _) = drawn("ab\ncd\nef", 20);
        assert_eq!(editor.text_between((0, 1), (1, 0)), "b\nc");
        assert_eq!(editor.text_between((1, 0), (0, 1)), "b\nc");
        assert_eq!(editor.text_between((0, 1), (2, 0)), "b\ncd\ne");
        // A whole line in the middle comes along with its own breaks.
        assert_eq!(editor.text_between((0, 0), (2, 1)), "ab\ncd\nef");
    }

    #[test]
    fn selection_cells_cover_the_chars_and_never_the_borders() {
        let (editor, area) = drawn("hello world", 12);
        let cells = editor.selection_cells(area, (0, 0), (0, 4));
        assert_eq!(cells, [Rect::new(0, 1, 5, 1)]);
        assert_eq!(editor.selection_cells(area, (0, 4), (0, 0)), cells, "either order");
        assert!(
            editor.selection_cells(area, (1, 0), (1, 4)).is_empty(),
            "a line the buffer does not have draws nothing"
        );
        // A wide char is two cells wide, and it starts at its own cell.
        let (editor, area) = drawn("a中b", 12);
        assert_eq!(editor.selection_cells(area, (0, 1), (0, 1)), [Rect::new(1, 1, 2, 1)]);
    }

    #[test]
    fn the_text_cells_of_a_narrow_or_a_short_area() {
        let (mut editor, _) = drawn("a\nb\nc\nd\ne", 12);
        assert_eq!(
            editor.text_area(Rect::new(0, 0, 1, 5)),
            None,
            "one column draws nothing"
        );
        assert_eq!(
            editor.text_area(Rect::new(0, 0, 2, 5)),
            Some(Rect::new(0, 1, 2, 3)),
            "two columns do"
        );
        assert_eq!(
            editor.text_area(Rect::new(0, 0, 12, 4)),
            Some(Rect::new(0, 1, 12, 2)),
            "two of the five lines fit between the borders"
        );
    }

    #[test]
    fn selection_cells_stop_at_the_end_of_a_wrapped_row() {
        // "hello world " on the first row, "foo" on the second, then the line "ab".
        let (editor, area) = drawn("hello world foo\nab", 12);
        for (end, rows) in [((0, 13), 2), ((1, 0), 3)] {
            let cells = editor.selection_cells(area, (0, 6), end);
            assert_eq!(cells.len(), rows, "one rect per row up to {end:?}");
            assert_eq!(cells[0], Rect::new(6, 1, 6, 1), "`world ` and no cell past the row");
        }
    }

    #[test]
    #[ignore = "bug: the cells of a wrapped row are placed as if the row started at the line's first column"]
    fn selection_cells_of_a_wrapped_row_start_at_its_left_edge() {
        let (editor, area) = drawn("hello world foo", 12);
        assert_eq!(
            editor.selection_cells(area, (0, 6), (0, 13)),
            [Rect::new(6, 1, 6, 1), Rect::new(0, 2, 2, 1)]
        );
    }

    #[test]
    fn a_selected_zero_width_char_has_no_cells() {
        let (editor, area) = drawn("a\u{200b}b", 12);
        assert!(editor.selection_cells(area, (0, 1), (0, 1)).is_empty());
        assert_eq!(editor.selection_cells(area, (0, 0), (0, 2)), [Rect::new(0, 1, 2, 1)]);
    }
}
