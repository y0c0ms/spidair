//! Moving about a page that is larger than the view: a drag of the page in scroll mode, and a zoom that holds the place
//! under the pointer (Ctrl+wheel) or in the middle of the view (keys) where it is.

use crossterm::event::MouseEvent;
use spidair_tui::panel::zoom::{self, ZoomChange};

use super::PdfView;
use super::selecting::TextAnchor;
use crate::layout::{self, Layout};

/// A left press on a page in scroll mode that took no mark, until its release: its drag selects text or moves the page.
#[derive(Debug, Clone, Copy)]
pub(super) struct PagePress {
    /// The cell pressed.
    column: u16,
    row: u16,
    /// Where the view was then: its first document row and its pan.
    top: u32,
    pan: u32,
    /// Whether the pointer left the cell: the press is then a drag of the page and no click.
    dragged: bool,
    /// Whether a release without a drag asks for the source of the place (not when the press let go of a mark).
    asks_source: bool,
    /// Where a text selection starts, when the press was on text: a drag then selects and the page stays.
    text: Option<TextAnchor>,
}

impl PdfView {
    /// Holds the press: a drag moves the page with the pointer, a release where it was is a click.
    pub(super) fn hold_page(&mut self, ev: MouseEvent, asks_source: bool) {
        self.page_press = Some(PagePress {
            column: ev.column,
            row: ev.row,
            top: self.top,
            pan: self.pan,
            dragged: false,
            asks_source,
            text: self.text_anchor(ev.column, ev.row),
        });
    }

    /// The pointer moved with the button down on a held page: the page follows it. `false` with no page held.
    pub(super) fn drag_page(&mut self, ev: MouseEvent) -> bool {
        let Some(mut press) = self.page_press else {
            return false;
        };
        press.dragged |= (ev.column, ev.row) != (press.column, press.row);
        self.page_press = Some(press);
        if press.dragged
            && let Some(anchor) = press.text
        {
            self.select_to(anchor, ev);
        } else if press.dragged {
            let cell_w = self.layout.as_ref().map_or(0, |l| l.cell.0);
            let across = (i64::from(press.column) - i64::from(ev.column)) * i64::from(cell_w);
            let down = i64::from(press.row) - i64::from(ev.row);
            let moved = |from: u32, by: i64| u32::try_from((i64::from(from) + by).max(0)).unwrap_or(u32::MAX);
            self.pan = moved(press.pan, across).min(self.max_pan(self.zoom));
            self.top = moved(press.top, down);
        }
        true
    }

    /// The release of a held page: one that was not dragged is a click. `false` with no page held.
    pub(super) fn release_page(&mut self, ev: MouseEvent) -> bool {
        let Some(press) = self.page_press.take() else {
            return false;
        };
        if press.dragged && press.text.is_some() {
            self.copy_selection();
        } else if !press.dragged && press.asks_source {
            self.ask_source(ev.column, ev.row);
        }
        true
    }

    /// The largest pan at `zoom`, 0 before the first draw.
    pub(super) fn max_pan(&self, zoom: u16) -> u32 {
        match (&self.layout, self.pages.get(self.current_page)) {
            (Some(l), Some(page)) => layout::max_pan(page.w, l.cols, l.cell.0, zoom),
            _ => 0,
        }
    }

    /// Moves the zoom by `change` in the shared level table. The place of the document at `at` (a position on the screen,
    /// in cells and parts of a cell) stays there; without one, or with one outside the pages, the middle of the view does.
    pub(super) fn zoom_about(&mut self, change: ZoomChange, at: Option<(f32, f32)>) {
        let next = zoom::percent(zoom::next(self.zoom_step(), change));
        if next == self.zoom {
            return;
        }
        // The view as it is on the screen, before the level changes.
        let area = self.page_area(self.body);
        let was = std::mem::replace(&mut self.zoom, next);
        let Some(old) = self.layout.as_ref() else {
            // Nothing is on the screen yet: no place to hold.
            self.pan = 0;
            return;
        };
        let (across, down) = at
            .map(|(x, y)| (x - f32::from(area.x), y - f32::from(area.y)))
            .filter(|&(x, y)| x >= 0.0 && x < f32::from(area.width) && y >= 0.0 && y < f32::from(area.height))
            // The same row at every level, whether the bar under the pages is there or not.
            .unwrap_or((
                f32::from(area.width) / 2.0,
                f32::from(self.body.height.saturating_sub(2)) / 2.0,
            ));
        let fresh = Layout::new(&self.pages, old.cols, old.cell, next);
        let ratio = f32::from(next) / f32::from(was);
        // The anchor's row in the document, as its page and the rows from that page's top. The view scrolls by whole rows:
        // the part of a row the last zoom rounded away is taken back, else the steps of one gesture add up.
        #[expect(clippy::cast_precision_loss, reason = "a document's rows: an f32 holds them exactly")]
        let exact = self
            .zoom_rest
            .filter(|&(zoom, top, _)| (zoom, top) == (was, self.top))
            .map_or(self.top as f32, |(_, top, rest)| top as f32 + rest);
        let row = exact + down;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a row of the document, not negative"
        )]
        let Some(page) = old.page_at(row as u32) else {
            return;
        };
        #[expect(clippy::cast_precision_loss, reason = "a document's rows: an f32 holds them exactly")]
        let [old_top, new_top] = [old.slots[page].top, fresh.slots[page].top].map(|top| top as f32);
        let wanted = (new_top + (row - old_top) * ratio - down).max(0.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "rows of the document, not negative after the max"
        )]
        let top = wanted.round() as u32;
        let across_px = across * f32::from(old.cell.0);
        let pan = layout::pixels(self.pan.min(self.max_pan(was)));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "pixels on one page, not negative after the max"
        )]
        let pan = ((pan + across_px) * ratio - across_px).round().max(0.0) as u32;
        self.top = fresh.clamp_top(top, u32::from(self.page_area(self.body).height));
        #[expect(clippy::cast_precision_loss, reason = "a document's rows: an f32 holds them exactly")]
        let rest = wanted - self.top as f32;
        // A top held at an end of the document is where the view is: nothing to take back.
        self.zoom_rest = (rest.abs() <= 0.5).then_some((next, self.top, rest));
        self.layout = Some(fresh);
        self.pan = pan.min(self.max_pan(next));
    }
}
