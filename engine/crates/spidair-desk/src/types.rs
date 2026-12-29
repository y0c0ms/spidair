//! The plain types of the display's input and state.

use std::sync::Arc;

/// Called from the display's thread when there is something new to look at.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What can go wrong with the hidden display.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The X server that draws into memory is not installed.
    #[error("Xvfb is not installed")]
    Missing,
    /// This system has no hidden display.
    #[error("the browser view needs Linux")]
    Unsupported,
    /// The X server did not start, or it stopped.
    #[error("the hidden display does not run: {0}")]
    Server(String),
    /// Another spidair shows this browser.
    #[error("the browser is open in another spidair")]
    Taken,
    /// Files of the display could not be written.
    #[error("the hidden display: {0}")]
    Io(#[from] std::io::Error),
}

/// The result of this crate's functions.
pub type Result<T> = std::result::Result<T, Error>;

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// The left button.
    Left,
    /// The middle button.
    Middle,
    /// The right button.
    Right,
}

/// The modifier keys held during an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    /// Ctrl.
    pub ctrl: bool,
    /// Alt.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
}

/// A key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(missing_docs, reason = "the names on the keys")]
pub enum Key {
    /// A character, as typed.
    Char(char),
    /// A function key, F1 to F12.
    F(u8),
    Enter,
    Tab,
    Esc,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
}

/// The shape of the browser's mouse pointer: a name of the CSS `cursor` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pointer(pub(crate) Option<&'static str>);

/// The shapes the display has and passes on.
#[cfg_attr(not(target_os = "linux"), expect(dead_code, reason = "read by the Linux display"))]
pub(crate) const POINTERS: &[&str] = &[
    "default",
    "pointer",
    "text",
    "vertical-text",
    "crosshair",
    "wait",
    "progress",
    "help",
    "move",
    "grab",
    "grabbing",
    "not-allowed",
    "no-drop",
    "copy",
    "alias",
    "context-menu",
    "cell",
    "zoom-in",
    "zoom-out",
    "all-scroll",
    "col-resize",
    "row-resize",
    "n-resize",
    "s-resize",
    "e-resize",
    "w-resize",
    "ne-resize",
    "nw-resize",
    "se-resize",
    "sw-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
];

impl Pointer {
    /// The CSS name; `default` for a shape without one.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.0.unwrap_or("default")
    }
}

/// The windows on the display.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Windows {
    /// How many browser windows are open.
    pub browsers: usize,
    /// Whether a dialog (a file picker, a print dialog) is open in front.
    pub dialog: bool,
    /// Whether the front browser window has drawn anything yet.
    pub drawn: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_without_a_name_is_the_ordinary_pointer() {
        assert_eq!(Pointer::default().name(), "default");
        assert_eq!(Pointer(Some("text")).name(), "text");
    }
}
