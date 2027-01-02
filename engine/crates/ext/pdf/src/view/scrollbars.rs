//! The tab's two scroll bars, with the chat's look: one in the margin right of the pages for the whole document, and one
//! under them while a zoomed page is wider than the view. Neither covers a page. A press on a track puts the thumb there,
//! and the thumb is dragged.

use crossterm::event::MouseEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::scrollbar;
use spidair_tui::theme::{Theme, Token};

use super::PdfView;

/// Which way a bar scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Axis {
    Down,
    Across,
}

/// A scroll bar as the last draw painted it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Bar {
    pub(super) axis: Axis,
    /// The cells of the track.
    pub(super) track: Rect,
    /// The thumb's first cell in the track and its length.
    pub(super) thumb: (u16, u16),
    /// The largest scroll: the top row, or the pan in pixels.
    span: u32,
}

impl Bar {
    /// A bar on `track`, `length` cells of a document of which `cells` show, from the cell `offset`.
    fn new(axis: Axis, track: Rect, length: usize, offset: usize, span: u32) -> Self {
        let cells = usize::from(track.width.max(track.height));
        let (top, size) = scrollbar::thumb(length, cells, offset, cells);
        let cell = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
        Self {
            axis,
            track,
            thumb: (cell(top), cell(size)),
            span,
        }
    }

    /// The cell of the track under the pointer, counted along it; 0 before its start.
    fn along(&self, ev: MouseEvent) -> u16 {
        match self.axis {
            Axis::Down => ev.row.saturating_sub(self.track.y),
            Axis::Across => ev.column.saturating_sub(self.track.x),
        }
    }

    fn paint(&self, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
        let (track, thumb) = match (tier, self.axis) {
            (IconMode::Ascii, Axis::Down) => ("|", "#"),
            (IconMode::Ascii, Axis::Across) => ("-", "#"),
            _ => ("░", "█"),
        };
        let (first, size) = self.thumb;
        for (at, cell) in (0_u16..).zip(self.track.positions()) {
            let (glyph, token) = if (first..first.saturating_add(size)).contains(&at) {
                (thumb, Token::ScrollbarThumb)
            } else {
                (track, Token::ScrollbarTrack)
            };
            buf.set_stringn(cell.x, cell.y, glyph, 1, theme.fg(token));
        }
    }
}

impl PdfView {
    /// The cells the pages are drawn in: the body less the toolbar, the key line, a column at each side (the right one is
    /// the scroll bar's) and, while a page is wider than the view, the row of the bar under it.
    pub(super) fn page_area(&self, body: Rect) -> Rect {
        if body.height < 3 || body.width < 3 {
            return Rect::new(body.x, body.y, body.width, 0);
        }
        let across = u16::from(self.zoom > 100 && body.height > 3);
        let buttons = self.button_rows(body).min(body.height - 2 - across);
        Rect::new(
            body.x + 1,
            body.y + 1,
            body.width - 2,
            body.height - 2 - across - buttons,
        )
    }

    /// Paints the bars the document needs beside and under the pages.
    pub(super) fn draw_bars(&mut self, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
        let (body, page_area) = (self.body, self.page_area(self.body));
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let (total, cell_w) = (layout.total, u32::from(layout.cell.0.max(1)));
        let below = u32::from(page_area.height);
        if total > below {
            let track = Rect::new(page_area.right(), page_area.y, 1, page_area.height);
            let span = total - below;
            let (length, offset) = (total as usize, self.top as usize);
            self.bars.push(Bar::new(Axis::Down, track, length, offset, span));
        }
        let span = self.max_pan(self.zoom);
        // A row is left under the pages only while one is wider than the view.
        if self.zoom > 100 && body.height > 3 {
            let track = Rect::new(page_area.x, page_area.bottom(), page_area.width, 1);
            let hidden = span.div_ceil(cell_w);
            let offset = if self.pan >= span { hidden } else { self.pan / cell_w };
            let length = usize::from(track.width) + hidden as usize;
            self.bars
                .push(Bar::new(Axis::Across, track, length, offset as usize, span));
        }
        for bar in &self.bars {
            bar.paint(buf, theme, tier);
        }
    }

    /// The bar whose track holds the cell.
    pub(super) fn bar_at(&self, column: u16, row: u16) -> Option<Bar> {
        let at = Position::new(column, row);
        self.bars.iter().copied().find(|bar| bar.track.contains(at))
    }

    /// A press on a track takes hold of the thumb, by the cell pressed or, beside it, by its middle, which comes there.
    pub(super) fn press_bar(&mut self, ev: MouseEvent) -> bool {
        let Some(bar) = self.bar_at(ev.column, ev.row) else {
            return false;
        };
        let (first, size) = bar.thumb;
        let at = bar.along(ev);
        let on_thumb = (first..first.saturating_add(size)).contains(&at);
        self.bar_grab = Some((bar.axis, if on_thumb { at - first } else { size / 2 }));
        if !on_thumb {
            self.drag_bar(ev);
        }
        true
    }

    /// The pointer moved with a thumb held: the view goes with it. `false` with none held.
    pub(super) fn drag_bar(&mut self, ev: MouseEvent) -> bool {
        let Some((axis, grab)) = self.bar_grab else {
            return false;
        };
        let Some(bar) = self.bars.iter().copied().find(|bar| bar.axis == axis) else {
            return true;
        };
        let cells = bar.track.width.max(bar.track.height);
        let room = cells.saturating_sub(bar.thumb.1);
        if room == 0 {
            return true;
        }
        let to = bar.along(ev).saturating_sub(grab).min(room);
        let value = u64::from(to) * u64::from(bar.span) / u64::from(room);
        let value = u32::try_from(value).unwrap_or(u32::MAX);
        match axis {
            Axis::Down => self.top = value,
            Axis::Across => self.pan = value,
        }
        true
    }
}
