//! Client for the `BrowserMCP` browser view stream (envelope `v` 1, session protocol 2: view, stop/resume, input and
//! navigation; see `docs/engine/PANEL-VIEWS.md`).
//!
//! [`ViewClient`] connects to the localhost view endpoint and yields typed [`ViewEvent`]s. Frames are
//! latest-wins: a slow consumer sees the newest frame and [`ViewClient::dropped_frames`] counts the ones it skipped.
//! [`ViewClient::send_input`] sends a [`ViewInput`] (mouse, wheel, key, text, navigation); the server answers an
//! input sent with an `id` with a [`ViewEvent::Ack`].
//! The daemon's port and token come from [`read_daemon_info`], which refuses a file readable by other users.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod client;
mod daemon;
mod error;
mod event;
mod input;
mod pixels;
mod platform;
mod wire;

pub use client::ViewClient;
pub use daemon::{DaemonInfo, read_daemon_info};
pub use error::{Error, Result};
pub use event::{CaptionPhase, Frame, PauseReason, ViewEvent};
pub use input::{Direction, KeyAction, MouseAction, MouseButton, ViewInput};
