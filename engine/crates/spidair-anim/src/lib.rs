//! Native terminal animations for the spidair TUI.
//!
//! - [`Frame`], [`Cell`], [`CellFlags`], [`Grapheme`]: a grid of styled cells (vendored from cellophane, MIT).
//! - [`FrameBuilder`]: ANSI text to a [`Frame`]; [`Frame::to_lines`] turns it into ratatui lines (tool output).
//! - [`Animation`] and [`AnimationWidget`]: an animation produces frames, the widget draws one into a ratatui
//!   buffer. The TUI owns the terminal; ratatui diffs the output.
//! - [`Ticker`]: holds the running animations, tells the app loop when the next frame is due (`None` when idle)
//!   and advances them, capped at 60 frames per second.
//! - [`Spinner`], [`WorkingIndicator`]: Pi's braille spinner and the working line with a moving highlight.
//! - [`StreamReveal`]: smooth reveal of streamed text, adapting to the backlog.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod builder;
mod frame;
mod reveal;
mod spinner;
mod ticker;
mod widget;

pub use builder::FrameBuilder;
pub use frame::{Cell, CellFlags, Frame, Grapheme, to_graphemes};
pub use reveal::{CATCH_UP, MIN_RATE, StreamReveal};
pub use spinner::{BRAILLE, SPINNER_INTERVAL, Spinner, WorkingIndicator};
pub use ticker::{AnimId, Ticker};
pub use widget::{Animation, AnimationWidget, FRAME_CAP, FRAME_SLACK};

fn count(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}
