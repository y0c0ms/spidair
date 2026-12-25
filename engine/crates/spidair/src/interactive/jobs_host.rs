//! The Jobs tab's host side: a subagent run is stopped, or sent the operator's text (its reply when it waits for one, a
//! steering message while it works).

use spidair_subagents::RunStatus;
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
/// reply and goes on, one that has finished meanwhile is revived with it, and the result of both is delivered to the agent; a
/// working run gets a steering message. Returns when the answered run has paused or ended, so the caller gives it a task of
/// its own.
pub(super) async fn reply_run(controls: &Controls, id: &str, text: &str) {
    let Some(runner) = &controls.runner else {
        return;
    };
    // The agent's call for the run has ended.
    let paused = runner.registry().get(id).is_some_and(|run| {
        matches!(
            run.status,
            RunStatus::Waiting | RunStatus::Interrupted | RunStatus::Done | RunStatus::Failed
        )
    });
    // The report belongs to the conversation the operator answered in. The run may work for a long time, and another session
    // may be open when it ends.
    let session = controls.agent.config().session_id;
    if let Err(e) = runner.reply(id, text).await {
        controls.notify(format!("Could not send to run {id}: {e}"), Level::Error);
        return;
    }
    // Nothing waits for the rest of the run: its next result goes to the agent
    // here, under the run's own id (as a result that an earlier engine left undelivered does). A working run still has its
    // call or job.
    if paused {
        runner.registry().expect_delivery(&[id.to_owned()], id);
        let result = next_result(runner, id).await;
        let report = spidair_agent::recovered_result(id, SUBAGENT_TOOL, &result);
        controls.agent.deliver_to(session, report);
    }
}
