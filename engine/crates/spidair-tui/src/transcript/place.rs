//! What a scrolled-up view keeps while things change around it: the text on its top row, whatever arrives or resizes, and
//! the button that says something new came in below.
//!
//! [`Scroll::At`] names a row of a block's layout, and a layout belongs to one width: at another width the same row number
//! is other text. [`Place`] remembers which text the row showed, so the view finds it again at any width, and is back on
//! exactly the same row when the first width returns.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;

use super::{Scroll, Transcript};
use crate::prompt_frame::icons::glyphs;
use crate::text;
use crate::theme::{Theme, Token};

/// The text on the top row of a scrolled-up view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    /// The scroll position that shows the text at `width`.
    pub(super) block: usize,
    line: usize,
    width: u16,
    /// Where the user scrolled to: the row, the width it was laid out at, and the rows the block had there.
    first: (usize, u16, usize),
    /// The letters and digits of the block above the row.
    letters: usize,
    /// The rows from it down to the next one with a letter or digit: a blank row or a border has none of its own.
    gap: usize,
}

/// The letters and digits of a row: what is the same at every width (the padding, the borders and the breaks are not).
fn letters(line: &Line<'_>) -> usize {
    line.spans
        .iter()
        .flat_map(|span| span.content.chars())
        .filter(|c| c.is_alphanumeric())
        .count()
}

impl Transcript {
    /// Before a frame whose text is `width` columns wide: a scrolled-up view moves to the row that shows, at this width, the
    /// text its top row showed.
    pub(super) fn hold_place(&mut self, width: u16) {
        let Scroll::At { block, line } = self.scroll else {
            self.place = None;
            return;
        };
        if block >= self.blocks.len() {
            return;
        }
        let held = self.place.filter(|p| (p.block, p.line) == (block, line));
        let mut place = held.unwrap_or_else(|| {
            // The user scrolled since the last frame, over the rows of that frame.
            let scrolled_at = self.view.map_or(width, |view| view.width);
            self.place_at(block, line, scrolled_at)
        });
        if place.width != width {
            place.line = self.line_of(&place, width);
            place.width = width;
            self.scroll = Scroll::At {
                block,
                line: place.line,
            };
        }
        self.place = Some(place);
    }

    fn place_at(&mut self, block: usize, line: usize, width: u16) -> Place {
        let lines = self.block_lines(block, width);
        Place {
            block,
            line,
            width,
            first: (line, width, lines.len()),
            letters: lines.iter().take(line).map(letters).sum(),
            gap: lines.iter().skip(line).take_while(|l| letters(l) == 0).count(),
        }
    }

    /// The row of the place's block that shows its text at `width`.
    fn line_of(&mut self, place: &Place, width: u16) -> usize {
        let (line, first_width, rows) = place.first;
        let lines = self.block_lines(place.block, width);
        // A block that is as high as before was cut to the width, not wrapped: its rows are the same ones.
        if width == first_width || lines.len() == rows {
            return line;
        }
        let mut seen = 0;
        let next = lines.iter().position(|l| {
            seen += letters(l);
            seen > place.letters
        });
        next.unwrap_or(lines.len()).saturating_sub(place.gap)
    }

    /// The top row a frame of `width` x `height` shows. A scrolled-up view that has less than a screen left below its place
    /// (the screen grew, a block below got shorter) shows the last screen and keeps the place: it comes back when there is
    /// room below it again.
    pub(super) fn shown_top(&mut self, width: u16, height: u16) -> (usize, usize) {
        if let Scroll::At { block, line } = self.scroll
            && block < self.blocks.len()
        {
            // A block that got shorter (its output was collapsed) has no row `line` any more: its last one stands for it.
            let line = line.min(self.block_height(block, width).saturating_sub(1));
            if self.fills(block, line, width, height) {
                return (block, line);
            }
        }
        self.tail_top(width, height)
    }

    /// Block `block` was added or shows something new: news for a view that does not show the end. A block above the
    /// screen's last one changed out of sight, above, and is none.
    pub(super) fn note_news(&mut self, block: usize) {
        self.news |= self.keys.last().is_none_or(|&(last, _)| block >= last);
    }

    /// True when the view is scrolled up and something new came in below it: the button is drawn (see
    /// [`Transcript::news_button_at`]).
    pub fn has_news(&self) -> bool {
        self.news && !self.is_at_bottom()
    }

    /// Whether `(x, y)` is on the row of the "new messages" button the last frame drew. The whole row counts: it shows
    /// nothing else, and a finger is wider than the button.
    pub fn news_button_at(&self, x: u16, y: u16) -> bool {
        self.news_row.is_some_and(|row| row.contains(Position::new(x, y)))
    }

    /// Draws the button in the middle of `row`, the widest of its labels that fits.
    pub(super) fn draw_news_button(&mut self, row: Rect, buf: &mut Buffer, theme: &Theme) {
        let down = glyphs(self.icon_mode()).down;
        let labels = [
            format!(" new messages {down} "),
            format!(" new {down} "),
            down.to_owned(),
        ];
        let fits = labels
            .iter()
            .map(|label| (label, u16::try_from(text::width(label)).unwrap_or(u16::MAX)))
            .find(|&(_, width)| width <= row.width);
        if let Some((label, width)) = fits {
            let x = row.x + (row.width - width) / 2;
            buf.set_string(x, row.y, label, theme.filled(Token::Accent));
            self.news_row = Some(row);
        }
    }
}
