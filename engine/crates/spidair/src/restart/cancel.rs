//! A restart that was accepted and is not done after all: the checks at the hand-over, and what the engine goes on with.

use std::sync::Arc;

use spidair_agent::Agent;
use spidair_subagents::tree::Registry;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::{CustomMessage, Extra, Message, UserContent, ids};
use tokio::sync::mpsc::UnboundedSender;

use super::{Pending, Resume, Stamp, log_hand_over, resume_of, running};

/// `customType` of the message that tells the agent a restart did not happen.
const CANCELLED_TYPE: &str = "engine_restart_cancelled";

/// Whether the restart checked at its request still holds when the turn has ended, which can be much later: the same session
/// and model, the same file (a build may be replacing it), and no work it would stop unasked. `Err` says why not. Checked
/// before anything is written or stopped, so the engine goes on as it is.
pub(super) fn still_valid(
    pending: &Pending,
    resume: &Resume,
    agent: &Agent,
    runs: Option<&Arc<Registry>>,
) -> Result<(), String> {
    let cfg = agent.config();
    if resume_of(resume, &cfg.model.provider, &cfg.model.id, agent.chosen_thinking())? != pending.resumed {
        return Err(
            "restart cancelled: the session or its model changed after the preflight; ask for the restart again"
                .to_owned(),
        );
    }
    let now = std::fs::metadata(&pending.candidate).map(|meta| Stamp::of(&meta));
    if !now.is_ok_and(|now| now == pending.stamp) {
        return Err(format!(
            "restart cancelled: the new build changed or is gone since it was checked; ask for the restart again when it is \
             built ({})",
            pending.candidate.display()
        ));
    }
    let blockers = running(&agent.jobs(), &runs.map(|runs| runs.snapshot()).unwrap_or_default());
    if !pending.force && !blockers.is_empty() {
        return Err(format!(
            "restart cancelled: it would stop work that started after it was asked for; ask again when this has ended: {}",
            blockers.join("; ")
        ));
    }
    Ok(())
}

/// Says why the restart is cancelled, and lets the run it ended go on: the agent was told that nothing else is needed from it.
pub(super) fn cancel(agent: &Agent, ui: &UnboundedSender<UiRequest>, why: String) {
    log_hand_over(&why);
    agent.go_on_after_stop(Message::Custom(CustomMessage {
        custom_type: CANCELLED_TYPE.to_owned(),
        content: UserContent::Text(format!(
            "[engine notice] {why}. The engine did not restart: it runs on with this session. Continue the work you were doing."
        )),
        display: false,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    }));
    ui.send(UiRequest::Notify {
        text: why,
        level: Level::Error,
    })
    .ok();
}
