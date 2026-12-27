//! Timing of the side panel's motion, as pure functions of the elapsed time: the slide when the active tab changes,
//! the shimmer sweep across a loading row, the pulse of a status dot. Every function gives the still frame when
//! `low_motion` is set (`panel.lowMotion`), so the caller needs no branch of its own.
//!
//! The caller keeps the clock (the time since a slide began, the time since the panel opened) and asks each frame
//! what to draw; [`animating`] says whether a frame must be scheduled at all, at [`FRAME_MS`] apart.

/// Length of the slide when the active side tab changes.
pub const SLIDE_MS: u64 = 200;
/// Share of the body width the slide starts from (the approved mock's `translateX(30%)`).
pub const SLIDE_START_PCT: u64 = 30;
/// Time the shimmer takes to cross the row once.
pub const SHIMMER_PERIOD_MS: u64 = 1000;
/// Full period of the status-dot pulse (bright half, dim half).
pub const PULSE_PERIOD_MS: u64 = 1400;
/// Full period of a running job's breath in the Jobs list: its mark goes from dim up to full and back, 1.6 s.
pub const BREATH_PERIOD_MS: u64 = 1600;
/// Gap between two animation frames (20 frames per second). The ticker's [`spidair_anim::FRAME_CAP`] (16 ms) is the
/// fastest it may draw; the side panel needs no more than this.
pub const FRAME_MS: u64 = 50;

/// Columns a slide starts from: [`SLIDE_START_PCT`] of `width`.
pub fn slide_start(width: u16) -> i32 {
    let start = u64::from(width) * SLIDE_START_PCT / 100;
    i32::try_from(start).unwrap_or(i32::MAX)
}

/// Columns the new content is still shifted toward the new tab's side at `elapsed_ms` into a slide.
///
/// It starts at [`slide_start`] columns and eases out (cubic) to zero at [`SLIDE_MS`]; the magnitude never grows.
/// `dir` gives the side (its sign: positive shifts right, negative left, zero none). Zero when the slide is over, when
/// `width` is zero, or when `low_motion` is set.
pub fn slide_offset(width: u16, elapsed_ms: u64, dir: i8, low_motion: bool) -> i32 {
    if low_motion || width == 0 || elapsed_ms >= SLIDE_MS {
        return 0;
    }
    // Integer maths: start * (1 - t)^3 with t = elapsed / SLIDE_MS, rounded to the nearest column.
    let start = u64::try_from(slide_start(width)).unwrap_or(0);
    let left = SLIDE_MS - elapsed_ms;
    let den = SLIDE_MS * SLIDE_MS * SLIDE_MS;
    let remaining = (start * left * left * left + den / 2) / den;
    let remaining = i32::try_from(remaining).unwrap_or(i32::MAX);
    i32::from(dir.signum()) * remaining
}

/// The column the shimmer highlight is on, in `0..width`, at `elapsed_ms`; it sweeps once per [`SHIMMER_PERIOD_MS`].
/// `None` when `width` is zero or `low_motion` is set.
pub fn shimmer_column(elapsed_ms: u64, width: u16, low_motion: bool) -> Option<u16> {
    if low_motion || width == 0 {
        return None;
    }
    let phase = elapsed_ms % SHIMMER_PERIOD_MS;
    let col = phase * u64::from(width) / SHIMMER_PERIOD_MS;
    u16::try_from(col).ok().map(|c| c.min(width - 1))
}

/// Whether the status dot is in its bright half at `elapsed_ms`. Always bright when `low_motion` is set.
pub fn pulse_bright(elapsed_ms: u64, low_motion: bool) -> bool {
    low_motion || elapsed_ms % PULSE_PERIOD_MS < PULSE_PERIOD_MS / 2
}

/// How far a running job's mark is toward full at `elapsed_ms`: 0 (dim) to 100 (full) and back over each
/// [`BREATH_PERIOD_MS`], a triangle wave. Always 100 when `low_motion` is set, so the mark stays still.
pub fn breath_percent(elapsed_ms: u64, low_motion: bool) -> u8 {
    if low_motion {
        return 100;
    }
    let half = BREATH_PERIOD_MS / 2;
    let phase = elapsed_ms % BREATH_PERIOD_MS;
    let rise = if phase < half { phase } else { BREATH_PERIOD_MS - phase };
    u8::try_from(rise * 100 / half).unwrap_or(100)
}

/// Whether the panel must keep drawing frames: a slide is in flight (`since_slide_ms` is the time since it began,
/// `None` when none is), a row is loading, or a status dot pulses. Always `false` when `low_motion` is set.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the four flags are the caller's contract, fixed by the spec"
)]
pub fn animating(since_slide_ms: Option<u64>, loading: bool, has_dot: bool, low_motion: bool) -> bool {
    if low_motion {
        return false;
    }
    since_slide_ms.is_some_and(|e| e < SLIDE_MS) || loading || has_dot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_is_zero_when_done() {
        assert_eq!(slide_offset(80, SLIDE_MS, 1, false), 0);
        assert_eq!(slide_offset(80, SLIDE_MS + 500, -1, false), 0);
    }

    #[test]
    fn slide_starts_near_thirty_percent_of_width() {
        assert_eq!(slide_start(100), 30);
        assert_eq!(slide_offset(100, 0, 1, false), 30);
        assert_eq!(slide_offset(100, 0, -1, false), -30);
    }

    #[test]
    fn slide_magnitude_is_monotone_decreasing() {
        let mut prev = i32::MAX;
        for t in (0..SLIDE_MS).step_by(5) {
            let m = slide_offset(60, t, 1, false);
            assert!(m >= 0 && m <= prev, "at {t} ms: {m} after {prev}");
            prev = m;
        }
    }

    #[test]
    fn slide_follows_the_direction() {
        assert!(slide_offset(60, 20, 1, false) > 0);
        assert!(slide_offset(60, 20, -1, false) < 0);
        assert_eq!(slide_offset(60, 20, 0, false), 0);
    }

    #[test]
    fn slide_is_zero_under_low_motion_or_zero_width() {
        for t in [0, 50, 199] {
            assert_eq!(slide_offset(80, t, 1, true), 0);
        }
        assert_eq!(slide_offset(0, 0, 1, false), 0);
    }

    #[test]
    fn shimmer_wraps_within_width() {
        for t in 0..(3 * SHIMMER_PERIOD_MS) {
            let c = shimmer_column(t, 17, false).unwrap();
            assert!(c < 17, "column {c} at {t} ms");
        }
        assert_eq!(shimmer_column(0, 17, false), Some(0));
        assert_eq!(shimmer_column(SHIMMER_PERIOD_MS / 2, 17, false), Some(8), "half way");
        assert_eq!(
            shimmer_column(SHIMMER_PERIOD_MS - 1, 17, false),
            Some(16),
            "the last column"
        );
        assert_eq!(
            shimmer_column(SHIMMER_PERIOD_MS, 17, false),
            shimmer_column(0, 17, false),
            "one period is a full sweep"
        );
        assert_eq!(shimmer_column(0, 0, false), None);
    }

    #[test]
    fn shimmer_is_none_under_low_motion() {
        assert_eq!(shimmer_column(123, 20, true), None);
    }

    #[test]
    fn pulse_alternates() {
        assert!(pulse_bright(0, false));
        assert!(!pulse_bright(PULSE_PERIOD_MS / 2, false));
        assert!(pulse_bright(PULSE_PERIOD_MS, false));
        assert!(!pulse_bright(PULSE_PERIOD_MS + PULSE_PERIOD_MS / 2, false));
    }

    #[test]
    fn pulse_is_always_bright_under_low_motion() {
        for t in [0, PULSE_PERIOD_MS / 2, 999] {
            assert!(pulse_bright(t, true));
        }
    }

    #[test]
    fn breath_goes_from_dim_to_full_and_back_in_one_period() {
        assert_eq!(breath_percent(0, false), 0);
        assert_eq!(breath_percent(BREATH_PERIOD_MS / 2, false), 100);
        assert_eq!(breath_percent(BREATH_PERIOD_MS, false), 0);
        assert_eq!(breath_percent(BREATH_PERIOD_MS / 4, false), 50);
        assert_eq!(breath_percent(3 * BREATH_PERIOD_MS / 4, false), 50);
    }

    #[test]
    fn breath_is_full_under_low_motion() {
        for t in [0, 400, 800, 1234] {
            assert_eq!(breath_percent(t, true), 100);
        }
    }

    #[test]
    fn animating_is_false_under_low_motion() {
        assert!(!animating(Some(0), true, true, true));
        assert!(!animating(None, true, true, true));
    }

    #[test]
    fn animating_follows_its_inputs() {
        assert!(animating(Some(10), false, false, false));
        assert!(!animating(Some(SLIDE_MS), false, false, false));
        assert!(!animating(None, false, false, false));
        assert!(animating(None, true, false, false));
        assert!(animating(None, false, true, false));
    }
}
