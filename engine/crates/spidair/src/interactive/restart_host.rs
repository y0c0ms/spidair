//! The `/restart` command's host side: the checks, then the hand-over (at once when idle, else when the turn ends), and a
//! failed hand-over, which keeps this engine and its session running.

use std::sync::Arc;

use spidair_ext::registry::NOTE_RESTART_FAILED;
use spidair_tui::widgets::Level;

use super::Controls;
use crate::compact_host::lock;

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
        controls.notify("The engine restarts when this turn ends.".to_owned(), Level::Info);
    }
}

/// A hand-over that could not start the new build (the UI thread's `exec` failed): the terminal is back, this engine
/// keeps running with the same session, and away mode is untouched, so away stays on. The failure goes into away's
/// report, and away wakes the agent with it, so an unattended run does not stop on a restart it cannot complete.
pub(super) fn restart_failed(controls: &Controls, error: &str) {
    let text = format!("restart failed: {error}; the engine keeps running");
    controls.notify(text.clone(), Level::Error);
    controls.ext.note(&controls.agent, NOTE_RESTART_FAILED, &text);
    // The hand-over gave up the session's hold before the new build was started (see `restart::hand_over`): take it again.
    if let Some(session) = controls.session.as_ref()
        && let Err(e) = lock(session).take_hold()
    {
        controls.notify(
            format!("the session is not locked again after the failed restart: {e}"),
            Level::Error,
        );
    }
}
