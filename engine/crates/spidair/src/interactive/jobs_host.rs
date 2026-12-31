//! The Jobs tab's host side: a subagent run is stopped, or sent the operator's text (its reply when it waits for one, a
//! steering message while it works).

use spidair_subagents::tool::next_result;
use spidair_tui::widgets::Level;

use super::Controls;
use crate::app::SUBAGENT_TOOL;

/// The Jobs tab's `x` on a subagent run, after its confirm: the run is stopped for good, and a failure is said.
pub(super) async fn stop_run(controls: &Controls, id: &str) {
    let Some(runner) = &controls.runner else {
        return;
    };
    if let Err(e) = runner.stop(id).await {
        controls.notify(format!("Could not stop run {id}: {e}"), Level::Error);
    }
}

/// The operator's text for a run (the Jobs tab's `r`, an answer in the Todo tab): a run that waits for a reply gets the
/// reply and goes on, one that has finished meanwhile, or is just ending, is revived with it, and the result of both is
/// delivered to the agent; a working run gets a steering message. Returns when the answered run has paused or ended, so the
/// caller gives it a task of its own.
pub(super) async fn reply_run(controls: &Controls, id: &str, text: &str) {
    reply_run_then(controls, id, text, || {}).await;
}

/// [`reply_run`], calling `sent` once the run has the text, before the wait for its result.
pub(super) async fn reply_run_then(controls: &Controls, id: &str, text: &str, sent: impl FnOnce()) {
    let Some(runner) = &controls.runner else {
        return;
    };
    // The report belongs to the conversation the operator answered in. The run may work for a long time, and another session
    // may be open when it ends.
    let session = controls.agent.config().session_id;
    match runner.reply_or_steer(id, text).await {
        Err(e) => controls.notify(format!("Could not send to run {id}: {e}"), Level::Error),
        // A working run still has its call or job.
        Ok(false) => sent(),
        // Nothing waits for the rest of the run: its next result goes to the agent here, under the run's own id (as a result
        // that an earlier engine left undelivered does).
        Ok(true) => {
            sent();
            runner.registry().expect_delivery(&[id.to_owned()], id);
            let result = next_result(runner, id).await;
            let report = spidair_agent::recovered_result(id, SUBAGENT_TOOL, &result);
            controls.agent.deliver_to(session, report);
        }
    }
}
