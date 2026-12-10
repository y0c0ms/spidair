//! The browser view stream's types come from `spidair-browser-view`, which owns the wire codec (wire v1, see
//! `docs/engine/PANEL-VIEWS.md`). This module re-exports the public event types and holds the viewer's stop command.

pub use spidair_browser_view::{CaptionPhase, Frame, PauseReason, ViewEvent};

/// The viewer's stop command as its exact wire text: `{"v":1,"type":"stop"}`. The server rejects a command without
/// `v`, so the version is part of the message. The crate's own client sends the same bytes (its `stop()` test pins
/// the literal); the crate keeps its command type private, so this helper is tested against the literal.
pub fn stop_text() -> &'static str {
    r#"{"v":1,"type":"stop"}"#
}
