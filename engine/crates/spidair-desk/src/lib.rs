//! A hidden display with a real browser window on it, for the side panel's Browser tab.
//!
//! The browser is the ordinary Chromium with its own tabs, address bar, menus and dialogs. It runs on an X server that
//! draws into memory (`Xvfb`), so nothing shows on the operator's screen. [`Desk`] owns that server and is its window
//! manager; it hands out the pixels that changed ([`Desk::look`]) and gives the browser real mouse and key events, which
//! a page cannot tell from a person's.
//!
//! The display is private: its socket needs a cookie that only this user can read, and it has no network port. What the
//! browser copies reaches the caller only right after the caller's own input ([`Desk::take_copied`]), and the browser sees
//! the operator's clipboard only when he pastes ([`Desk::paste`]).
//!
//! On Windows no such display exists; there the browser's own windows are cloaked and read one by one (see `windows.rs`), behind the
//! same calls. Elsewhere [`Desk::start`] says that there is none.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod frame;
mod types;

#[cfg(target_os = "linux")]
mod clip;
#[cfg(target_os = "linux")]
mod cursors;
#[cfg(target_os = "linux")]
mod desk;
#[cfg(not(any(target_os = "linux", windows)))]
mod elsewhere;
#[cfg(target_os = "linux")]
mod input;
#[cfg(any(windows, test))]
mod layers;
#[cfg(target_os = "linux")]
mod manager;
#[cfg(target_os = "linux")]
mod server;
#[cfg(any(windows, test))]
mod strokes;
#[cfg(unix)]
mod watch;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use self::windows::{Desk, Wire, ask_to_close, screen_pointer};
#[cfg(target_os = "linux")]
pub use desk::Desk;
#[cfg(not(any(target_os = "linux", windows)))]
pub use elsewhere::Desk;
pub use frame::{Frame, Span};
pub use types::{Button, Error, Key, Mods, Pointer, Result, Wake, Windows};
#[cfg(unix)]
pub use watch::Watch;

/// The pixel of the screens the mouse is at. `None` where the terminal reports the pixel itself, or the system does not tell.
#[cfg(not(windows))]
#[must_use]
pub fn screen_pointer() -> Option<(i32, i32)> {
    None
}

#[cfg(test)]
mod tests {
    /// Elsewhere the terminal reports the pixel itself: nothing is asked of the system.
    #[cfg(not(windows))]
    #[test]
    fn nowhere_else_is_the_mouse_pixel_told() {
        assert_eq!(super::screen_pointer(), None);
    }
}
