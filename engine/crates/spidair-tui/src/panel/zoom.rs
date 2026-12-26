//! The zoom levels of the Diagrams tab's items: one step table for every kind of item it shows (a diagram, an image, the
//! PDF). A level is an index into [`STEPS`]; the tab header shows it as a percentage (`150%`).
//!
//! The keys are the same for all of them, while the Diagrams tab has the keys: `ctrl+=`/`ctrl++`/`+` zoom in, `ctrl+-`/`-`
//! zoom out, `ctrl+0` resets to 100 %. Ctrl+wheel up and down zoom the same way. See [`ZoomChange`].

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

/// The zoom levels in percent, smallest first. 100 is the level a new item starts at.
pub const STEPS: [u16; 7] = [50, 75, 100, 125, 150, 200, 300];

/// Index of the 100 % level in [`STEPS`]: where every item starts.
pub const DEFAULT_STEP: usize = 2;

/// One zoom change: a step in, a step out, or back to 100 %.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomChange {
    /// One level closer (larger).
    In,
    /// One level further out (smaller).
    Out,
    /// Back to 100 %.
    Reset,
}

/// The level `step` moves to on `change`: one step in or out, clamped at both ends; a reset goes to [`DEFAULT_STEP`].
#[must_use]
pub fn next(step: usize, change: ZoomChange) -> usize {
    match change {
        ZoomChange::In => (step + 1).min(STEPS.len() - 1),
        ZoomChange::Out => step.saturating_sub(1),
        ZoomChange::Reset => DEFAULT_STEP,
    }
}

/// The percentage of level `step` (clamped into [`STEPS`]).
#[must_use]
pub fn percent(step: usize) -> u16 {
    STEPS[step.min(STEPS.len() - 1)]
}

/// The level as the tab header shows it: `100%`.
#[must_use]
pub fn label(step: usize) -> String {
    format!("{}%", percent(step))
}

/// Columns a width `cols` takes at `percent`: `cols` at 100, scaled by the level, never below one.
#[must_use]
pub fn scaled_cols(cols: u16, percent: u16) -> u16 {
    let scaled = u32::from(cols) * u32::from(percent) / 100;
    u16::try_from(scaled.max(1)).unwrap_or(u16::MAX)
}

/// The zoom change a key asks for while a zooming tab has the keys: `+` and `=` zoom in, `-` out, `ctrl+0` resets;
/// the Ctrl forms (`ctrl++`, `ctrl+=`, `ctrl+-`) do the same. Other modifiers (alt, super) are not zoom keys.
#[must_use]
pub fn from_key(key: KeyEvent) -> Option<ZoomChange> {
    let mods = key.modifiers.difference(KeyModifiers::SHIFT);
    let plain = mods.is_empty();
    let ctrl = mods == KeyModifiers::CONTROL;
    match key.code {
        KeyCode::Char('+' | '=') if plain || ctrl => Some(ZoomChange::In),
        KeyCode::Char('-') if plain || ctrl => Some(ZoomChange::Out),
        KeyCode::Char('0') if ctrl => Some(ZoomChange::Reset),
        _ => None,
    }
}

/// The zoom change of a wheel step with Ctrl held: up zooms in, down out. `None` for any other mouse event.
#[must_use]
pub fn from_wheel(ev: MouseEvent) -> Option<ZoomChange> {
    if !ev.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    match ev.kind {
        MouseEventKind::ScrollUp => Some(ZoomChange::In),
        MouseEventKind::ScrollDown => Some(ZoomChange::Out),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_move_one_level_at_a_time_and_stop_at_the_ends() {
        assert_eq!(percent(DEFAULT_STEP), 100);
        assert_eq!(next(DEFAULT_STEP, ZoomChange::In), 3, "125 %");
        assert_eq!(next(DEFAULT_STEP, ZoomChange::Out), 1, "75 %");
        assert_eq!(
            next(STEPS.len() - 1, ZoomChange::In),
            STEPS.len() - 1,
            "300 % is the largest"
        );
        assert_eq!(next(0, ZoomChange::Out), 0, "50 % is the smallest");
        assert_eq!(next(0, ZoomChange::Reset), DEFAULT_STEP);
        assert_eq!(label(DEFAULT_STEP), "100%");
    }

    #[test]
    fn scaled_cols_is_the_width_at_the_level_and_at_least_one() {
        assert_eq!(scaled_cols(36, 100), 36);
        assert_eq!(scaled_cols(36, 125), 45);
        assert_eq!(scaled_cols(36, 50), 18);
        assert_eq!(scaled_cols(1, 50), 1, "never below one column");
    }
}
