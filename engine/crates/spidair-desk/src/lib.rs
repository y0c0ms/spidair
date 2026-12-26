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
//! Linux only. Elsewhere [`Desk::start`] says so.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod frame;
mod types;

#[cfg(target_os = "linux")]
mod clip;
#[cfg(target_os = "linux")]
mod cursors;
#[cfg(target_os = "linux")]
mod desk;
#[cfg(not(target_os = "linux"))]
mod elsewhere;
#[cfg(target_os = "linux")]
mod input;
#[cfg(target_os = "linux")]
mod manager;
#[cfg(target_os = "linux")]
mod server;
#[cfg(unix)]
mod watch;

#[cfg(target_os = "linux")]
pub use desk::Desk;
#[cfg(not(target_os = "linux"))]
pub use elsewhere::Desk;
pub use frame::{Frame, Span};
pub use types::{Button, Error, Key, Mods, Pointer, Result, Wake, Windows};
#[cfg(unix)]
pub use watch::Watch;
