//! The terminal cell's size in pixels, for sizing the browser view's viewport (see `panel/browser/viewport.rs`).
//!
//! [`cell_px`] takes the size from the window (its pixel size over its cell size). Terminals that leave the pixel size
//! at zero are asked once instead: the reply to `CSI 16 t` is probed by [`super::image::detect`] and kept by
//! [`super::image::probed_cell_px`]. Without either, [`FALLBACK`]. The result is never zero on either side.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::image::probed_cell_px;

/// The cell size assumed when the terminal reports none: 10 x 20 pixels, the usual 1x cell.
pub const FALLBACK: (u16, u16) = (10, 20);

/// Whether the terminal reports mouse positions in pixels (mode 1016 is on).
static PIXEL_MOUSE_ON: AtomicBool = AtomicBool::new(false);
/// The fractional cell position of each recent mouse event, oldest first, until a view takes it. Events reach a view in
/// order but not always at once (a burst of drags is handled together), so one position is kept per event, not one in all.
static MOUSE_CELLS: std::sync::Mutex<std::collections::VecDeque<(f32, f32)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
/// The most positions kept: the oldest are dropped past it.
const MOUSE_CELLS_KEPT: usize = 512;

/// Records that pixel mouse reporting is on or off.
pub fn set_pixel_mouse(on: bool) {
    PIXEL_MOUSE_ON.store(on, Ordering::Relaxed);
    if !on {
        MOUSE_CELLS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Whether mouse positions arrive in pixels.
pub fn pixel_mouse_on() -> bool {
    PIXEL_MOUSE_ON.load(Ordering::Relaxed)
}

/// The cell size in pixels when the terminal really told it (the window's pixel size, else its reply to `CSI 16 t`), `None`
/// when only the [`FALLBACK`] is left. A pixel mouse position is divided by it, so a guess would put every click off.
pub fn cell_px_known() -> Option<(u16, u16)> {
    let window = crossterm::terminal::window_size()
        .ok()
        .and_then(|size| cell_from_window(size.width, size.height, size.columns, size.rows));
    [window, probed_cell_px()]
        .into_iter()
        .flatten()
        .find(|&(width, height)| width > 0 && height > 0)
}

/// A mouse position in pixels as fractional cells `(column, row)` for cells of `cell` pixels.
pub fn cells_of_pixel(px: (u16, u16), cell: (u16, u16)) -> (f32, f32) {
    (
        f32::from(px.0) / f32::from(cell.0.max(1)),
        f32::from(px.1) / f32::from(cell.1.max(1)),
    )
}

/// How many pixel mouse events were seen, and how many sat at a position other than the first one's place in its cell: a
/// terminal that reports exact pixels varies; a multiplexer that turns cell positions into pixels reports the same spot
/// in every cell.
static SEEN_EVENTS: AtomicU64 = AtomicU64::new(0);
static VARIED_EVENTS: AtomicU64 = AtomicU64::new(0);
static FIRST_SPOT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether the pixel positions are exact: `Some(false)` when a dozen events all fell on the same spot of their cell (the
/// terminal or herdr passes cell positions, drawn as if pixels), `Some(true)` when they vary, `None` before enough events.
pub fn pixel_mouse_exact() -> Option<bool> {
    (SEEN_EVENTS.load(Ordering::Relaxed) >= 12).then(|| VARIED_EVENTS.load(Ordering::Relaxed) >= 3)
}

/// Keeps the fractional cell position of the last mouse event (pixel mouse only).
#[expect(
    clippy::cast_sign_loss,
    reason = "a pen stroke: a pixel position is a float that is clamped and floored first, and the handler follows the event kinds"
)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "a pen stroke: a pixel position is a float that is clamped and floored first, and the handler follows the event kinds"
)]
pub fn remember_mouse_cells(cells: (f32, f32)) {
    let spot = (u64::from(((cells.0.fract() * 50.0).round() as u32).to_le()) << 32)
        | u64::from((cells.1.fract() * 50.0).round() as u32);
    let first = FIRST_SPOT
        .compare_exchange(u64::MAX, spot, Ordering::Relaxed, Ordering::Relaxed)
        .unwrap_or_else(|v| v);
    SEEN_EVENTS.fetch_add(1, Ordering::Relaxed);
    if first != u64::MAX && first != spot {
        VARIED_EVENTS.fetch_add(1, Ordering::Relaxed);
    }
    let mut kept = MOUSE_CELLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    kept.push_back(cells);
    while kept.len() > MOUSE_CELLS_KEPT {
        kept.pop_front();
    }
}

/// The fractional cell position of the oldest recorded mouse event that fell in cell `column`, `row` (the event a view is
/// handling), and the events before it are forgotten. `None` without pixel mouse reporting or when no recorded event is in
/// that cell.
#[expect(
    clippy::float_cmp,
    reason = "a stored cell position is compared with the whole-cell value it was floored from"
)]
pub fn take_mouse_cells(column: u16, row: u16) -> Option<(f32, f32)> {
    let mut kept = MOUSE_CELLS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let at = kept
        .iter()
        .position(|&(c, r)| c.floor() == f32::from(column) && r.floor() == f32::from(row))?;
    let found = kept[at];
    kept.drain(..=at);
    Some(found)
}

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
    use std::sync::Mutex;

    /// The mouse statics are process-wide: the tests that touch them take turns.
    static MOUSE: Mutex<()> = Mutex::new(());

    #[test]
    fn a_pixel_position_is_a_fractional_cell() {
        // Cells of 10 x 20 pixels: pixel (25, 50) is cell (2.5, 2.5).
        assert_eq!(cells_of_pixel((25, 50), (10, 20)), (2.5, 2.5));
        assert_eq!(cells_of_pixel((0, 0), (10, 20)), (0.0, 0.0));
    }

    #[test]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a pen stroke: a pixel position is a float that is clamped and floored first, and the handler follows the event kinds"
    )]
    fn positions_at_one_spot_of_every_cell_are_reported_as_cell_positions() {
        let _turn = MOUSE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        SEEN_EVENTS.store(0, Ordering::Relaxed);
        VARIED_EVENTS.store(0, Ordering::Relaxed);
        FIRST_SPOT.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(pixel_mouse_exact(), None, "too few events");
        for n in 0..14 {
            remember_mouse_cells((n as f32 + 0.5, 3.5));
        }
        assert_eq!(
            pixel_mouse_exact(),
            Some(false),
            "every event at the middle of its cell"
        );
        for n in 0..6 {
            remember_mouse_cells((n as f32 + 0.1 * n as f32, 3.5));
        }
        assert_eq!(
            pixel_mouse_exact(),
            Some(true),
            "positions that vary inside their cells"
        );
    }

    #[test]
    fn the_last_mouse_position_round_trips() {
        let _turn = MOUSE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set_pixel_mouse(false);
        remember_mouse_cells((12.25, 3.75));
        remember_mouse_cells((13.5, 3.25));
        remember_mouse_cells((13.75, 3.5));
        // The second event's view asks first for cell (13, 3): it gets its own position, and the first is forgotten.
        assert_eq!(take_mouse_cells(13, 3), Some((13.5, 3.25)));
        assert_eq!(
            take_mouse_cells(13, 3),
            Some((13.75, 3.5)),
            "the next event in that cell is the third"
        );
        assert_eq!(take_mouse_cells(13, 3), None);
        assert_eq!(take_mouse_cells(12, 3), None, "forgotten with the events before");
        set_pixel_mouse(false);
    }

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
