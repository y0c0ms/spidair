//! The browser view's viewport: the size of the column's picture in physical pixels, which the panel tells the daemon so
//! the page is laid out and streamed at the size it is drawn. Pure: cells and numbers in, numbers out.
//!
//! The size is the image area's cells times the cell's pixels, so frames are not scaled down by the terminal. The
//! device scale is 2 for a `HiDPI` cell (at least 30 pixels high) and 1 otherwise; `SPIDAIR_BROWSER_DPR` (1 or 2)
//! overrides it. Each side is rounded down to a multiple of the scale, so the page's CSS size (`floor(side / scale)`)
//! is exact. The daemon takes sides from 16 to 8192 pixels; a column outside that sends nothing.
//!
//! [`ViewportSync`] decides when a size goes out: a change is sent once it has been stable for [`SETTLE`]; a repeat of
//! the last sent size sends nothing. The app calls [`ViewportSync::force`] after a (re)connect and after a resume, so
//! the current size is sent again.

use std::time::{Duration, Instant};

use ratatui::layout::Rect;

/// How long a size must stay the same before it is sent.
const SETTLE: Duration = Duration::from_millis(150);
/// The daemon's limits per side, in physical pixels.
const SIDE: std::ops::RangeInclusive<u32> = 16..=8192;
/// A cell this tall or taller is `HiDPI`: the device scale is 2 for it.
const HIDPI_CELL_HEIGHT: u16 = 30;

/// The size the panel tells the daemon: `width` and `height` in physical pixels, and the device `scale` (1 or 2). Both
/// sides are multiples of `scale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// The device pixel ratio the page is laid out with.
    pub scale: u32,
}

/// The `SPIDAIR_BROWSER_DPR` override: `1` or `2`, else `None` (the cell decides). Anything else is ignored.
pub fn dpr_override(value: Option<&str>) -> Option<u32> {
    match value.map(str::trim) {
        Some("1") => Some(1),
        Some("2") => Some(2),
        _ => None,
    }
}

/// The device scale for a cell `cell_height` pixels high: the override when given, else 2 for a `HiDPI` cell and 1 for
/// the rest.
fn scale_for(cell_height: u16, dpr: Option<u32>) -> u32 {
    dpr.unwrap_or(if cell_height >= HIDPI_CELL_HEIGHT { 2 } else { 1 })
}

/// The viewport for the picture `area` (its cells) drawn with cells of `cell` pixels. `None` when a side would be
/// outside the daemon's limits after rounding (a column too small to send).
pub fn viewport_for(area: Rect, cell: (u16, u16), dpr: Option<u32>) -> Option<Viewport> {
    let scale = scale_for(cell.1, dpr);
    let round = |cells: u16, px: u16| (u32::from(cells) * u32::from(px)) / scale * scale;
    let width = round(area.width, cell.0);
    let height = round(area.height, cell.1);
    let width = width.min(*SIDE.end());
    let height = height.min(*SIDE.end());
    (SIDE.contains(&width) && SIDE.contains(&height)).then_some(Viewport { width, height, scale })
}

/// Decides when a viewport goes to the daemon. Feed it what the column wants now ([`ViewportSync::observe`]); it returns
/// the size to send, or `None`. It holds the last size it sent and the size waiting to settle.
#[derive(Debug, Default)]
pub struct ViewportSync {
    /// The last size sent (cleared by [`ViewportSync::force`]).
    sent: Option<Viewport>,
    /// A size that differs from `sent`, and when it was first seen.
    pending: Option<(Viewport, Instant)>,
}

impl ViewportSync {
    /// What the column wants at `now`: `None` when there is no column to size (then nothing is pending any more, and
    /// nothing is sent). Returns the size to send when it has been stable for [`SETTLE`].
    pub fn observe(&mut self, want: Option<Viewport>, now: Instant) -> Option<Viewport> {
        let Some(want) = want else {
            self.pending = None;
            return None;
        };
        if self.sent == Some(want) {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((waiting, since)) if waiting == want => {
                if now.saturating_duration_since(since) < SETTLE {
                    return None;
                }
                self.pending = None;
                self.sent = Some(want);
                Some(want)
            }
            _ => {
                self.pending = Some((want, now));
                None
            }
        }
    }

    /// Forgets the last sent size, so the current size is sent again once it settles (after a (re)connect and a resume).
    pub fn force(&mut self) {
        self.sent = None;
    }

    /// When the waiting size settles: the app wakes then. `None` while nothing waits.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.map(|(_, since)| since + SETTLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(width: u32, height: u32, scale: u32) -> Viewport {
        Viewport { width, height, scale }
    }

    #[test]
    fn dpr_override_takes_1_or_2_only() {
        assert_eq!(dpr_override(Some("2")), Some(2));
        assert_eq!(dpr_override(Some(" 1 ")), Some(1));
        assert_eq!(dpr_override(Some("3")), None);
        assert_eq!(dpr_override(Some("")), None);
        assert_eq!(dpr_override(None), None);
    }

    #[test]
    fn scale_is_two_for_a_hidpi_cell_and_one_otherwise() {
        assert_eq!(scale_for(29, None), 1);
        assert_eq!(scale_for(30, None), 2, "30 px high is `HiDPI`");
        assert_eq!(scale_for(40, None), 2);
        assert_eq!(scale_for(20, Some(2)), 2, "the override wins over the cell");
        assert_eq!(scale_for(40, Some(1)), 1, "and it can turn `HiDPI` off");
    }

    #[test]
    fn viewport_is_the_picture_cells_in_pixels() {
        // 72 x 28 cells of 10 x 20 px: 720 x 560, scale 1 (20 px high cells).
        let area = Rect::new(0, 0, 72, 28);
        assert_eq!(viewport_for(area, (10, 20), None), Some(v(720, 560, 1)));
    }

    #[test]
    fn hidpi_cells_double_the_scale_and_keep_the_cell_count() {
        // The same cells at 20 x 40 px: 1440 x 1120 physical pixels at scale 2 (CSS 720 x 560).
        let area = Rect::new(0, 0, 72, 28);
        assert_eq!(viewport_for(area, (20, 40), None), Some(v(1440, 1120, 2)));
    }

    #[test]
    fn the_override_applies_to_the_viewport_too() {
        let area = Rect::new(0, 0, 72, 28);
        assert_eq!(viewport_for(area, (20, 40), Some(1)), Some(v(1440, 1120, 1)));
        assert_eq!(viewport_for(area, (10, 20), Some(2)), Some(v(720, 560, 2)));
    }

    #[test]
    fn sides_round_down_to_a_multiple_of_the_scale() {
        // 3 x 2 cells of 7 x 30 px at scale 2: the width 21 rounds down to 20; the height 60 is already even.
        let area = Rect::new(0, 0, 3, 2);
        assert_eq!(viewport_for(area, (7, 30), None), Some(v(20, 60, 2)));
        // Scale 1 never rounds.
        assert_eq!(viewport_for(area, (7, 19), None), Some(v(21, 38, 1)));
    }

    #[test]
    fn a_column_outside_the_daemon_limits_sends_nothing() {
        assert_eq!(
            viewport_for(Rect::new(0, 0, 1, 1), (10, 20), None),
            None,
            "10 x 20 is under 16"
        );
        assert_eq!(viewport_for(Rect::new(0, 0, 2, 1), (10, 20), None), Some(v(20, 20, 1)));
        assert_eq!(viewport_for(Rect::new(0, 0, 0, 40), (10, 20), None), None, "no columns");
        // A huge column is clamped to the largest side, not dropped.
        assert_eq!(
            viewport_for(Rect::new(0, 0, 1000, 40), (10, 20), None),
            Some(v(8192, 800, 1))
        );
    }

    #[test]
    fn a_changed_size_is_sent_once_it_has_been_stable_for_settle() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        assert_eq!(sync.observe(Some(v(720, 560, 1)), t0), None, "first sight waits");
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), t0 + Duration::from_millis(100)),
            None
        );
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), t0 + SETTLE),
            Some(v(720, 560, 1)),
            "stable for 150 ms"
        );
        assert_eq!(sync.next_deadline(), None, "nothing waits");
    }

    #[test]
    fn a_size_that_keeps_changing_restarts_the_wait() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        sync.observe(Some(v(700, 560, 1)), t0 + Duration::from_millis(100));
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), t0 + Duration::from_millis(200)),
            None,
            "the earlier size was not stable: the wait starts again"
        );
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), t0 + Duration::from_millis(200) + SETTLE),
            Some(v(720, 560, 1))
        );
    }

    #[test]
    fn a_repeat_of_the_last_sent_size_sends_nothing() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        sync.observe(Some(v(720, 560, 1)), t0 + SETTLE);
        for ms in [200, 400, 4000] {
            let at = t0 + Duration::from_millis(ms);
            assert_eq!(sync.observe(Some(v(720, 560, 1)), at), None, "at {ms} ms");
        }
        assert_eq!(sync.next_deadline(), None);
    }

    #[test]
    fn going_back_to_the_sent_size_before_it_settles_sends_nothing() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        sync.observe(Some(v(720, 560, 1)), t0 + SETTLE);
        sync.observe(Some(v(700, 560, 1)), t0 + SETTLE + Duration::from_millis(10));
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), t0 + SETTLE + Duration::from_millis(20)),
            None,
            "the sent size again: nothing to send"
        );
        assert_eq!(sync.next_deadline(), None);
    }

    #[test]
    fn force_sends_the_current_size_again_once_it_settles() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        sync.observe(Some(v(720, 560, 1)), t0 + SETTLE);
        sync.force();
        let at = t0 + SETTLE * 2;
        assert_eq!(
            sync.observe(Some(v(720, 560, 1)), at),
            None,
            "waits again after a reconnect"
        );
        assert_eq!(sync.observe(Some(v(720, 560, 1)), at + SETTLE), Some(v(720, 560, 1)));
    }

    #[test]
    fn no_column_sends_nothing_and_drops_the_wait_but_keeps_the_sent_size() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        sync.observe(Some(v(720, 560, 1)), t0 + SETTLE);
        sync.observe(Some(v(700, 560, 1)), t0 + SETTLE);
        assert!(sync.next_deadline().is_some());
        assert_eq!(sync.observe(None, t0 + SETTLE), None);
        assert_eq!(sync.next_deadline(), None, "the wait is dropped with the column");
        // Shown again at the size already sent: nothing to send.
        assert_eq!(sync.observe(Some(v(720, 560, 1)), t0 + SETTLE * 3), None);
    }

    #[test]
    fn next_deadline_is_the_settle_time_of_the_waiting_size() {
        let t0 = Instant::now();
        let mut sync = ViewportSync::default();
        sync.observe(Some(v(720, 560, 1)), t0);
        assert_eq!(sync.next_deadline(), Some(t0 + SETTLE));
    }
}
