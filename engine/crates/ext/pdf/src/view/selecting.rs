//! Selecting the page's own text in scroll mode: a left drag that starts on a line of text marks the characters from the
//! press to the pointer in reading order, and the release copies them. A drag from blank paper moves the page instead
//! (see [`super::panning`]). The selection is one page's.

use crossterm::event::MouseEvent;
use spidair_tui::panel::side::ViewRequest;

use super::PdfView;
use crate::highlight::Span;

/// The cell of a page a text selection started in: the page, its left and right ends in page points, and its line.
#[derive(Debug, Clone, Copy)]
pub(super) struct TextAnchor {
    pub page: usize,
    ends: [[f32; 2]; 2],
    line: usize,
}

impl PdfView {
    /// The anchor of a selection for a press at the cell, `None` when no line of text is there.
    pub(super) fn text_anchor(&self, column: u16, row: u16) -> Option<TextAnchor> {
        let (page, [x, y]) = self.peek_point(column, row)?;
        let line = self
            .boxes
            .get(&page)?
            .iter()
            .position(|b| (b[0]..=b[2]).contains(&x) && (b[1]..=b[3]).contains(&y))?;
        let ends = self.cell_ends(column, row)?.1;
        Some(TextAnchor { page, ends, line })
    }

    /// The left and right ends of the cell on its page, at the height of its middle.
    fn cell_ends(&self, column: u16, row: u16) -> Option<(usize, [[f32; 2]; 2])> {
        let end = |across: f32| {
            let at = (f32::from(column) + across, f32::from(row) + 0.5);
            self.doc_point_at((column, row), at)
        };
        let (page, left) = end(0.01)?;
        let (_, right) = end(0.99)?;
        Some((page, [left, right]))
    }

    /// The pointer moved to the cell: the selection runs from the anchor to it. A pointer past the page area counts as on
    /// its edge, and one on another page keeps what was selected.
    pub(super) fn select_to(&mut self, anchor: TextAnchor, ev: MouseEvent) {
        let area = self.page_area(self.body);
        if area.is_empty() {
            return;
        }
        let column = ev.column.clamp(area.x, area.right() - 1);
        let row = ev.row.clamp(area.y, area.bottom() - 1);
        let Some((page, ends)) = self.cell_ends(column, row) else {
            return;
        };
        if page != anchor.page {
            return;
        }
        let Some(line) = self.nearest_line(page, middle(ends)) else {
            return;
        };
        let forward = (anchor.line, middle(anchor.ends)[0]) <= (line, middle(ends)[0]);
        let ((first, from), (last, to)) = if forward {
            ((anchor.line, anchor.ends), (line, ends))
        } else {
            ((line, ends), (anchor.line, anchor.ends))
        };
        // Both cells are in the selection: from the left end of the first to the right end of the last.
        let span = Span {
            first,
            last,
            start: self.caret(page, first, from[0]),
            end: self.caret(page, last, to[1]),
        };
        self.text_selection = Some((page, span));
    }

    /// The line of `page` at the point, else the closest one: by height first, then across.
    fn nearest_line(&self, page: usize, [x, y]: [f32; 2]) -> Option<usize> {
        let away = |at: f32, from: f32, to: f32| (from - at).max(at - to).max(0.0);
        let off = |b: &[f32; 4]| (away(y, b[1], b[3]), away(x, b[0], b[2]));
        let boxes = self.boxes.get(&page)?;
        let closest = boxes.iter().enumerate().min_by(|(_, a), (_, b)| {
            let (a, b) = (off(a), off(b));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        });
        closest.map(|(line, _)| line)
    }

    /// How many characters of `line` are before the point: those whose middle is left of it, all or none of them when the
    /// point is under or over the line. A helper that sent no character edges gives the whole line.
    fn caret(&self, page: usize, line: usize, [x, y]: [f32; 2]) -> usize {
        let length = self.page_lines(page).get(line).map_or(0, |l| l.chars().count());
        let Some(b) = self.boxes.get(&page).and_then(|boxes| boxes.get(line)) else {
            return 0;
        };
        if y < b[1] {
            return 0;
        }
        if y > b[3] {
            return length;
        }
        match self.chars.get(&page).and_then(|lines| lines.get(line)) {
            Some(chars) if !chars.is_empty() => chars.iter().filter(|c| f32::midpoint(c[0], c[1]) < x).count(),
            _ if x > f32::midpoint(b[0], b[2]) => length,
            _ => 0,
        }
    }

    /// The boxes of the selected text on `page`, one per line.
    pub(super) fn selection_boxes(&self, page: usize) -> Vec<[f32; 4]> {
        let Some((_, span)) = self.text_selection.filter(|&(at, _)| at == page) else {
            return Vec::new();
        };
        let boxes = self.boxes.get(&page).map_or(&[][..], Vec::as_slice);
        (span.first..=span.last)
            .filter_map(|line| {
                let bbox = self.cut_to(*boxes.get(line)?, page, line, span);
                (bbox[2] > bbox[0]).then_some(bbox)
            })
            .collect()
    }

    /// The release of a selection: its text goes to the clipboard. It stays marked until the next press.
    pub(super) fn copy_selection(&mut self) {
        let Some((page, span)) = self.text_selection else {
            return;
        };
        let text = copy_text(self.page_lines(page), span);
        if !text.is_empty() {
            self.request = Some(ViewRequest::CopyText(text));
        }
    }
}

/// The point in the middle of a cell given by its ends.
fn middle([left, right]: [[f32; 2]; 2]) -> [f32; 2] {
    [f32::midpoint(left[0], right[0]), left[1]]
}

/// The text of `span`, its lines joined into running text: a word broken by a hyphen at a line's end is whole again.
fn copy_text(lines: &[String], span: Span) -> String {
    let mut out = String::new();
    for at in span.first..=span.last {
        let Some(line) = lines.get(at) else {
            break;
        };
        let start = if at == span.first { span.start } else { 0 };
        let end = if at == span.last { span.end } else { usize::MAX };
        let part: String = line.chars().take(end).skip(start).collect();
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut tail = out.chars().rev();
        let (hyphen, before) = (tail.next(), tail.next());
        // PDFium writes the hyphen of a broken word as U+0002.
        let broken = matches!(hyphen, Some('-' | '\u{2}' | '\u{ad}' | '\u{2010}'))
            && before.is_some_and(char::is_alphabetic)
            && part.starts_with(char::is_lowercase);
        if broken {
            out.pop();
        } else if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out.replace(['\u{2}', '\u{ad}'], "-")
}

// Its tests talk to the fake helper, a shell script, which only unix runs.
#[cfg(test)]
#[cfg(unix)]
#[path = "selecting_tests.rs"]
mod tests;
