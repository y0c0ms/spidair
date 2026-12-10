//! A one-column vertical scrollbar, drawn the way the Files tab draws its list's: `scrollbarTrack` for the track,
//! `scrollbarThumb` for the thumb, one glyph per cell, and a thumb at least one cell long so a long list still says
//! where it is.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::theme::{Theme, Token};

/// The track's glyph: the light shade the Files tab draws.
const TRACK: &str = "░";
/// The thumb's glyph: a full block, as the Files tab draws it.
const THUMB: &str = "█";

/// The thumb of a list `total` rows long showing `visible` rows from `offset`: its first cell and its length, over
/// `cells` cells of track. `total` that fits the track fills it; a thumb never shrinks below one cell and never runs
/// past the last cell, so the bottom of the list always shows the thumb against the end of the track.
#[must_use]
pub(crate) fn thumb(total: usize, visible: usize, offset: usize, cells: usize) -> (usize, usize) {
    let cells = cells.max(1);
    if total <= cells {
        return (0, cells);
    }
    let size = (cells * cells / total).max(1);
    // The first row walks 0..=(total - visible), so the thumb walks 0..=(cells - size).
    let span = total.saturating_sub(visible).max(1);
    let top = (offset * (cells - size)) / span;
    (top.min(cells - size), size)
}

/// Paints `column`'s cells as track, the `size` cells from `top` as the thumb.
pub(crate) fn paint(buf: &mut Buffer, column: Rect, theme: &Theme, top: usize, size: usize) {
    for row in 0..usize::from(column.height) {
        let (glyph, token) = if row >= top && row < top + size {
            (THUMB, Token::ScrollbarThumb)
        } else {
            (TRACK, Token::ScrollbarTrack)
        };
        let y = column.y + u16::try_from(row).unwrap_or(u16::MAX);
        buf.set_stringn(column.x, y, glyph, 1, theme.fg(token));
    }
}

#[cfg(test)]
mod tests {
    use super::thumb;

    /// 20 cells of track showing a 200-row list: a 2-cell thumb.
    const CELLS: usize = 20;

    #[test]
    fn the_thumb_marks_the_top_the_middle_and_the_bottom_of_the_list() {
        let (total, visible) = (200, 20);
        assert_eq!(thumb(total, visible, 0, CELLS), (0, 2), "at the top");
        let middle = (total - visible) / 2;
        assert_eq!(thumb(total, visible, middle, CELLS), (9, 2), "halfway");
        assert_eq!(thumb(total, visible, total - visible, CELLS), (18, 2), "at the bottom");
    }

    #[test]
    fn a_short_list_fills_the_track() {
        assert_eq!(thumb(0, 0, 0, CELLS), (0, CELLS));
        assert_eq!(thumb(9, 5, 0, CELLS), (0, CELLS));
        assert_eq!(thumb(CELLS, CELLS, 0, CELLS), (0, CELLS));
        assert_eq!(thumb(5, 5, 0, 1), (0, 1));
    }

    #[test]
    fn a_long_list_keeps_a_one_cell_thumb_on_the_track() {
        for total in [401, 1_000, 10_000, 1_000_000] {
            let last = total - CELLS;
            for offset in [0, total / 3, last / 2, last] {
                let (top, size) = thumb(total, CELLS, offset, CELLS);
                assert_eq!(size, 1, "total {total}: the thumb stays one cell");
                assert!(top < CELLS, "total {total} offset {offset}: top {top} off the track");
            }
            assert_eq!(
                thumb(total, CELLS, last, CELLS).0,
                CELLS - 1,
                "total {total}: against the end"
            );
            assert_eq!(thumb(total, CELLS, 0, CELLS).0, 0, "total {total}: against the start");
        }
    }
}
