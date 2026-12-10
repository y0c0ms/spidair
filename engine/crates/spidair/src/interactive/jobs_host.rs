//! The Jobs tab's host side: a subagent run is stopped, or sent the operator's text (its reply when it waits for one, a
//! steering message while it works).

use spidair_tui::widgets::Level;

use super::Controls;

/// The Jobs tab's `x` on a subagent run, after its confirm: the run is stopped for good, and a failure is said.
pub(super) async fn stop_run(controls: &Controls, id: &str) {
    let Some(runner) = &controls.runner else {
        return;
    };
    if let Err(e) = runner.stop(id).await {
        controls.notify(format!("Could not stop run {id}: {e}"), Level::Error);
    }
}

/// The Jobs tab's `r`: a run that waits for a reply gets the reply (it goes on), a working run a steering message.
pub(super) async fn reply_run(controls: &Controls, id: &str, text: &str) {
    let Some(runner) = &controls.runner else {
        return;
    };
    let waiting = runner
        .registry()
        .get(id)
        .is_some_and(|run| run.status == spidair_subagents::RunStatus::Waiting);
    let sent = if waiting {
        runner.reply(id, text).await
    } else {
        runner.steer(id, text).await
    };
    if let Err(e) = sent {
        controls.notify(format!("Could not send to run {id}: {e}"), Level::Error);
    }
}
