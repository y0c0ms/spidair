//! How far one mouse wheel event scrolls. `panel.wheelLines` is the step of the text views (the transcript, the edit and
//! file view, diagrams, the run log, the browser page); `panel.wheelRows` is the step of the lists (Files, Git, notes,
//! todo, resume, agents, the run tree). Both default to one, so each wheel event moves one line or one row and a
//! smooth wheel that sends several events per notch never skips an entry.

/// The step of both settings when they are not set.
pub const DEFAULT_STEP: u8 = 1;
/// The largest step a setting accepts.
pub const MAX_STEP: u8 = 10;
/// CSS pixels of a browser page that one text line of wheel step scrolls.
pub const BROWSER_PX_PER_LINE: f64 = 40.0;

/// The wheel steps of the panel settings: text lines and list rows per wheel event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wheel {
    /// Lines per wheel event in the text views (`panel.wheelLines`).
    pub lines: u8,
    /// Rows per wheel event in the lists (`panel.wheelRows`).
    pub rows: u8,
}

impl Default for Wheel {
    fn default() -> Self {
        Self {
            lines: DEFAULT_STEP,
            rows: DEFAULT_STEP,
        }
    }
}
