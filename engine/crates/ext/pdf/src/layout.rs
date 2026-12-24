//! The page geometry of the PDF tab, with no drawing: how many rows a page takes at a zoom, where each page starts in the
//! document's rows, which pages a viewport shows, and the horizontal window a page is cut to when it is wider than the
//! column.
//!
//! A page is fitted to the column's width at 100 % (one column of margin on each side); a zoom scales it from that.
//! The cell is taken as `cell.0 x cell.1` pixels, the same cell the image widget uses.

use spidair_pdf::wire::{MAX_PIXELS, MAX_SIDE, PageSize};

/// Rows left between two pages.
pub const GAP_ROWS: u32 = 1;

/// One page's place in the document: its first row and its height in rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    /// The page's first row in document rows.
    pub top: u32,
    /// The page's height in rows.
    pub rows: u32,
}

/// What a viewport shows of one page: the page, the first of its rows that shows (`offset`), and how many rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// The page's index, from 0.
    pub page: usize,
    /// The first row of the page that the viewport shows.
    pub offset: u32,
    /// How many of the page's rows the viewport shows.
    pub rows: u32,
    /// The viewport row where the shown part starts (0 is the viewport's first row).
    pub screen_row: u32,
}

/// The layout of a whole document at one column width and zoom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Every page's slot, in order.
    pub slots: Vec<Slot>,
    /// The document's height in rows, gaps included.
    pub total: u32,
    /// The column's width in cells, the width a page is fitted to at 100 %.
    pub cols: u16,
    /// The zoom the layout was made at, in percent.
    pub zoom: u16,
    /// The cell in pixels the rows are counted in.
    pub cell: (u16, u16),
}

/// Pixels per point at `zoom` for pages `cols` cells wide: the fitted width at 100 %, scaled.
#[must_use]
pub fn scale(page_w: f32, cols: u16, cell_w: u16, zoom: u16) -> f32 {
    let fit = f32::from(cols) * f32::from(cell_w);
    fit * f32::from(zoom) / 100.0 / page_w
}

/// How much smaller than `w x h` pixels a page's window is drawn so that the helper takes it: 1 for one within its
/// limits. The picture is stretched to its place.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a factor from 0 to 1: the last digits of a pixel count do not matter"
)]
pub fn render_factor(w: u32, h: u32) -> f32 {
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let sides = f64::from(MAX_SIDE) / w.max(h);
    let area = (MAX_PIXELS as f64 / (w * h)).sqrt();
    sides.min(area).min(1.0) as f32
}

/// `pixels` pixels made smaller by `factor` (see [`render_factor`]).
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a pixel count times a factor from 0 to 1"
)]
pub fn shrunk(pixels: u32, factor: f32) -> u32 {
    (f64::from(pixels) * f64::from(factor)) as u32
}

/// The rows a page of `page` points takes at `zoom` in a column `cols` cells wide.
#[must_use]
pub fn page_rows(page: PageSize, cols: u16, cell: (u16, u16), zoom: u16) -> u32 {
    if page.w <= 0.0 || page.h <= 0.0 || cell.1 == 0 {
        return 1;
    }
    let height_px = page.h * scale(page.w, cols, cell.0, zoom);
    rows_for_pixels(height_px, cell.1)
}

/// The rows that `pixels` pixels take at `cell_h` pixels a row, rounded up and never below one.
#[must_use]
pub fn rows_for_pixels(pixels: f32, cell_h: u16) -> u32 {
    let rows = (pixels / f32::from(cell_h)).ceil();
    if rows.is_finite() && rows >= 1.0 {
        // The clamp keeps a huge page in range; the cast is then exact for any row count the screen can show.
        #[expect(clippy::cast_sign_loss, reason = "rows is at least 1 here")]
        #[expect(clippy::cast_possible_truncation, reason = "clamped to u32::MAX first")]
        let r = rows.min(f32::from(u16::MAX) * 64.0) as u32;
        r
    } else {
        1
    }
}

impl Layout {
    /// The layout of `pages` in a column `cols` cells wide at `zoom`, with the cell `cell`.
    #[must_use]
    pub fn new(pages: &[PageSize], cols: u16, cell: (u16, u16), zoom: u16) -> Self {
        let mut slots = Vec::with_capacity(pages.len());
        let mut top = 0_u32;
        for page in pages {
            let rows = page_rows(*page, cols, cell, zoom);
            slots.push(Slot { top, rows });
            top += rows + GAP_ROWS;
        }
        let total = top.saturating_sub(GAP_ROWS);
        Self {
            slots,
            total,
            cols,
            zoom,
            cell,
        }
    }

    /// The top row that keeps `top` inside the document for a viewport `height` rows tall.
    #[must_use]
    pub fn clamp_top(&self, top: u32, height: u32) -> u32 {
        top.min(self.total.saturating_sub(height))
    }

    /// The page at document row `row` (the page the viewport's first row is on), `None` for an empty document.
    #[must_use]
    pub fn page_at(&self, row: u32) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let i = self.slots.partition_point(|s| s.top <= row);
        Some(i.saturating_sub(1))
    }

    /// The pages a viewport of `height` rows starting at document row `top` shows, in order, with the rows each shows.
    #[must_use]
    pub fn visible(&self, top: u32, height: u32) -> Vec<Shown> {
        let bottom = top.saturating_add(height);
        let mut out = Vec::new();
        for (page, slot) in self.slots.iter().enumerate() {
            let end = slot.top + slot.rows;
            if slot.top >= bottom {
                break;
            }
            if end <= top {
                continue;
            }
            let offset = top.saturating_sub(slot.top);
            let first = slot.top.max(top);
            let last = end.min(bottom);
            out.push(Shown {
                page,
                offset,
                rows: last - first,
                screen_row: first - top,
            });
        }
        out
    }

    /// The top row after the zoom changes from `old` to this layout: the same place in the document, by the ratio of
    /// the two heights.
    #[must_use]
    pub fn rescale_top(&self, old: &Self, top: u32) -> u32 {
        if old.total == 0 {
            return 0;
        }
        let scaled = u64::from(top) * u64::from(self.total) / u64::from(old.total);
        u32::try_from(scaled).unwrap_or(u32::MAX)
    }
}

/// A pixel position on a page as a float.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "a pixel of a page, far below the 2^24 an f32 holds exactly"
)]
pub fn pixels(n: u32) -> f32 {
    n as f32
}

/// The cell a position in cells falls in, `None` when it is left of or above the window, or far outside it.
#[must_use]
pub fn whole_cell(at: f32) -> Option<u16> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be in the range first"
    )]
    (-0.5..f32::from(u16::MAX)).contains(&at).then_some(at.max(0.0) as u16)
}

/// The horizontal window of a page `page_w` points wide at a zoom: the largest left offset `pan` (in pixels) that keeps
/// the `cols x cell_w` window inside the scaled page. Zero when the page fits.
#[must_use]
pub fn max_pan(page_w: f32, cols: u16, cell_w: u16, zoom: u16) -> u32 {
    let scaled = page_w * scale(page_w, cols, cell_w, zoom);
    let window = f32::from(cols) * f32::from(cell_w);
    let room = (scaled - window).max(0.0).floor();
    if room >= f32::from(u16::MAX) * 64.0 {
        u32::MAX
    } else {
        #[expect(clippy::cast_sign_loss, reason = "room is not negative after the max above")]
        #[expect(clippy::cast_possible_truncation, reason = "bounded by the check above")]
        let r = room as u32;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LETTER: PageSize = PageSize { w: 612.0, h: 792.0 };
    const CELL: (u16, u16) = (10, 20);

    #[test]
    fn a_page_at_100_percent_is_as_tall_as_it_is_wide_in_the_column() {
        // 60 columns of 10 px is 600 px for 612 pt: 792 pt scales to 776 px, 39 rows of 20 px.
        assert_eq!(page_rows(LETTER, 60, CELL, 100), 39);
    }

    #[test]
    fn a_zoom_of_200_percent_doubles_the_rows() {
        assert_eq!(page_rows(LETTER, 60, CELL, 200), 78);
    }

    #[test]
    fn the_document_stacks_pages_with_a_gap_row_between_them() {
        let layout = Layout::new(&[LETTER, LETTER], 60, CELL, 100);
        assert_eq!(layout.slots[0], Slot { top: 0, rows: 39 });
        assert_eq!(layout.slots[1], Slot { top: 40, rows: 39 });
        assert_eq!(layout.total, 79, "no gap after the last page");
    }

    #[test]
    fn a_viewport_shows_the_pages_it_crosses_with_their_offsets() {
        let layout = Layout::new(&[LETTER, LETTER], 60, CELL, 100);
        let shown = layout.visible(30, 20);
        assert_eq!(
            shown,
            vec![
                Shown {
                    page: 0,
                    offset: 30,
                    rows: 9,
                    screen_row: 0
                },
                Shown {
                    page: 1,
                    offset: 0,
                    rows: 10,
                    screen_row: 10
                },
            ]
        );
    }

    #[test]
    fn the_page_at_a_row_is_the_one_whose_slot_holds_it() {
        let layout = Layout::new(&[LETTER, LETTER, LETTER], 60, CELL, 100);
        assert_eq!(layout.page_at(0), Some(0));
        assert_eq!(layout.page_at(39), Some(0), "the gap row belongs to the page before it");
        assert_eq!(layout.page_at(40), Some(1));
        assert_eq!(layout.page_at(10_000), Some(2));
        assert_eq!(Layout::new(&[], 60, CELL, 100).page_at(0), None);
    }

    #[test]
    fn the_top_row_is_clamped_so_the_last_row_stays_at_the_bottom() {
        let layout = Layout::new(&[LETTER, LETTER], 60, CELL, 100);
        assert_eq!(layout.clamp_top(500, 20), 59);
        assert_eq!(
            layout.clamp_top(5, 200),
            0,
            "a viewport taller than the document starts at the top"
        );
    }

    #[test]
    fn a_zoom_keeps_the_place_in_the_document_by_the_height_ratio() {
        let old = Layout::new(&[LETTER, LETTER], 60, CELL, 100);
        let new = Layout::new(&[LETTER, LETTER], 60, CELL, 200);
        assert_eq!(new.rescale_top(&old, 40), 79, "40 of 79 rows is 79 of 157");
    }

    #[test]
    fn a_wide_page_has_a_pan_range_only_past_the_column() {
        assert_eq!(max_pan(LETTER.w, 60, CELL.0, 100), 0);
        assert_eq!(
            max_pan(LETTER.w, 60, CELL.0, 200),
            600,
            "the 1200 px page minus the 600 px window"
        );
    }

    #[test]
    fn a_window_within_the_helpers_limits_is_drawn_as_it_is_and_one_over_them_smaller() {
        assert!((render_factor(800, 1000) - 1.0).abs() < f32::EPSILON);
        assert!(
            (render_factor(3000, 4000) - 1.0).abs() < f32::EPSILON,
            "12 million pixels"
        );
        assert!((render_factor(6000, 8000) - 0.5).abs() < 1e-6, "four times too many");
        let tall = render_factor(500, 16_000);
        assert!((tall - 0.5).abs() < 1e-6, "too tall: {tall}");
        assert_eq!(shrunk(16_000, tall), 8000);
        assert_eq!(shrunk(500, 1.0), 500);
    }
}
