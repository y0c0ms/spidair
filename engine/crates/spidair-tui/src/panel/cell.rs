//! The terminal cell's size in pixels, for sizing the browser view's viewport (see `panel/browser/viewport.rs`).
//!
//! [`cell_px`] takes the size from the window (its pixel size over its cell size). Terminals that leave the pixel size
//! at zero are asked once instead: the reply to `CSI 16 t` is probed by [`super::image::detect`] and kept by
//! [`super::image::probed_cell_px`]. Without either, [`FALLBACK`]. The result is never zero on either side.

use super::image::probed_cell_px;

/// The cell size assumed when the terminal reports none: 10 x 20 pixels, the usual 1x cell.
pub const FALLBACK: (u16, u16) = (10, 20);

/// The cell size in pixels: from the window size, else the terminal's reply to `CSI 16 t`, else [`FALLBACK`].
pub fn cell_px() -> (u16, u16) {
    let window = crossterm::terminal::window_size()
        .ok()
        .and_then(|size| cell_from_window(size.width, size.height, size.columns, size.rows));
    pick(window, probed_cell_px())
}

/// A cell's size from the window's pixel size and its size in cells; `None` when a count is zero or a cell would be
/// less than a pixel on a side (terminals that do not report pixels).
pub fn cell_from_window(xpixel: u16, ypixel: u16, columns: u16, rows: u16) -> Option<(u16, u16)> {
    let width = xpixel.checked_div(columns)?;
    let height = ypixel.checked_div(rows)?;
    (width > 0 && height > 0).then_some((width, height))
}

/// The first of `window` and `probed` that is set, else [`FALLBACK`]. A zero side counts as not set.
pub fn pick(window: Option<(u16, u16)>, probed: Option<(u16, u16)>) -> (u16, u16) {
    [window, probed]
        .into_iter()
        .flatten()
        .find(|&(width, height)| width > 0 && height > 0)
        .unwrap_or(FALLBACK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_pixels_over_cells() {
        // 1280 x 800 pixels on 128 x 40 cells: 10 x 20 px per cell.
        assert_eq!(cell_from_window(1280, 800, 128, 40), Some((10, 20)));
        // HiDPI: 2560 x 1600 pixels on the same cells: 20 x 40.
        assert_eq!(cell_from_window(2560, 1600, 128, 40), Some((20, 40)));
    }

    #[test]
    fn window_without_pixels_or_cells_has_no_cell() {
        assert_eq!(cell_from_window(0, 0, 80, 24), None, "terminal reports no pixels");
        assert_eq!(cell_from_window(800, 600, 0, 24), None, "no columns");
        assert_eq!(cell_from_window(800, 600, 80, 0), None, "no rows");
        assert_eq!(cell_from_window(5, 600, 80, 24), None, "a cell under one pixel wide");
    }

    #[test]
    fn the_window_wins_over_the_probe() {
        assert_eq!(pick(Some((20, 40)), Some((9, 18))), (20, 40));
    }

    #[test]
    fn the_probe_is_used_without_a_window_size() {
        assert_eq!(pick(None, Some((9, 18))), (9, 18));
        assert_eq!(
            pick(Some((0, 0)), Some((9, 18))),
            (9, 18),
            "a zero window size is not set"
        );
    }

    #[test]
    fn nothing_known_gives_the_fallback_and_never_zero() {
        assert_eq!(pick(None, None), FALLBACK);
        assert_eq!(pick(Some((0, 16)), Some((0, 0))), FALLBACK);
        let (w, h) = pick(None, None);
        assert!(w > 0 && h > 0);
    }

    #[test]
    fn cell_px_is_never_zero() {
        // Whatever the test terminal reports, the cell is a usable size.
        let (w, h) = cell_px();
        assert!(w > 0 && h > 0);
    }
}
