//! Viewer input: what the operator does in the view (mouse, wheel, keys, text, navigation), as the client sends it.

use crate::{Error, Result};

/// A mouse event's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    /// The pointer moved.
    Move,
    /// A button went down.
    Down,
    /// A button went up.
    Up,
}

/// The mouse button of a mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Middle button.
    Middle,
    /// Secondary button.
    Right,
    /// No button (a plain move).
    None,
}

/// A key event's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// A full press (down then up, with text if any).
    Press,
    /// Key down only.
    Down,
    /// Key up only.
    Up,
}

/// Direction of a history move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Back in the tab's history.
    Back,
    /// Forward in the tab's history.
    Forward,
}

/// One input the viewer sends to the server. Coordinates are CSS pixels of the page viewport.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewInput {
    /// A mouse move, press or release.
    Mouse {
        /// Move, down or up.
        action: MouseAction,
        /// Horizontal position in CSS pixels.
        x: f64,
        /// Vertical position in CSS pixels.
        y: f64,
        /// The button involved.
        button: MouseButton,
        /// Click count (1 for a single click, 2 for a double click, ...).
        click_count: u32,
        /// Modifier bits: 1 alt, 2 ctrl, 4 meta, 8 shift.
        modifiers: u32,
    },
    /// A scroll wheel movement.
    Wheel {
        /// Horizontal position in CSS pixels.
        x: f64,
        /// Vertical position in CSS pixels.
        y: f64,
        /// Horizontal scroll delta.
        delta_x: f64,
        /// Vertical scroll delta.
        delta_y: f64,
        /// Modifier bits: 1 alt, 2 ctrl, 4 meta, 8 shift.
        modifiers: u32,
    },
    /// A key event. `key` is the DOM key name (for example `Enter`, `a`).
    Key {
        /// Press, down or up.
        action: KeyAction,
        /// DOM key name.
        key: String,
        /// Text the key produces, if any.
        text: Option<String>,
        /// Modifier bits: 1 alt, 2 ctrl, 4 meta, 8 shift.
        modifiers: u32,
    },
    /// Text typed into the page.
    Text(String),
    /// Navigate the tab to a URL.
    Navigate(String),
    /// Move through the tab's history.
    History(Direction),
    /// Reload the tab.
    Reload,
}

impl ViewInput {
    /// Refuses input the wire cannot carry: non-finite coordinates or deltas.
    pub(crate) fn check(&self) -> Result<()> {
        let finite = match self {
            Self::Mouse { x, y, .. } => [*x, *y].iter().all(|v| v.is_finite()),
            Self::Wheel {
                x, y, delta_x, delta_y, ..
            } => [*x, *y, *delta_x, *delta_y].iter().all(|v| v.is_finite()),
            _ => true,
        };
        if finite {
            Ok(())
        } else {
            Err(Error::InvalidInput(
                "coordinates and deltas must be finite numbers".to_owned(),
            ))
        }
    }
}
