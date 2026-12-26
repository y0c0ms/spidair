//! The `/restart` command's host side: the checks, then the hand-over (at once when idle, else when the turn ends), and a
//! failed hand-over, which keeps this engine and its session running.

use std::sync::Arc;

use spidair_ext::registry::NOTE_RESTART_FAILED;
use spidair_tui::widgets::Level;

use super::Controls;

/// `/restart [path]`: the checks and the preflight run off the async workers; an idle engine hands over at once, a
/// busy one waits for the relay's end of turn.
pub(super) async fn restart_command(controls: &Controls, path: String) {
    let accepted = crate::restart::command(&controls.ui, Arc::clone(&controls.restart), path).await;
    if !accepted {
        return;
    }
    if controls.agent.is_idle() {
        // The idle operator's hand-over: nothing else runs after this call either.
        let _ = crate::restart::hand_over(
            &controls.restart,
            &controls.ui,
            controls.session.as_ref(),
            &controls.approver,
            &controls.ext.host,
        );
    } else {
        // One line, cut on the right: what to press comes first. The prompt frame shows until when the turn waits.
        let text = if controls.agent.request_wait().is_some() {
            "Esc ends the wait and restarts now; else the engine restarts when this turn ends."
        } else {
            "The engine restarts when this turn ends."
        };
        controls.notify(text.to_owned(), Level::Info);
    }
}

/// A hand-over that could not start the new build (the UI thread's launch failed) after this engine stopped for it: the
/// engine ends with its session kept (the UI quits). The failure goes into away's report.
pub(super) fn restart_failed(controls: &Controls, error: &str) {
    let text = format!("restart failed: {error}; the engine had stopped for the restart, so it ends here");
    crate::restart::log_hand_over(&text);
    controls.restart.set_failed(text.clone());
    controls.notify(text.clone(), Level::Error);
    controls.ext.note(&controls.agent, NOTE_RESTART_FAILED, &text);
}
