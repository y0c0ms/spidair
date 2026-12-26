//! The Todo tab's Needs you, on the host side: the session's inbox items for the UI, and what the tab's keys ask the
//! session to record (an answer to a question, a thread or question done, the milestones seen, a reply to a thread). The
//! items and the rules are the session's (`spidair_session::inbox`); this file only makes the calls and says what failed.

use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::widgets::Level;
use spidair_types::AgentEvent;
use tokio::sync::mpsc::UnboundedSender;

use super::jobs_host::reply_run;
use super::{Controls, cache_idle};
use crate::compact_host::{SharedSession, lock};

/// Sends the UI the session's inbox items.
pub(crate) fn send_snapshot(session: Option<&SharedSession>, ui: &UnboundedSender<UiRequest>) {
    let Some(session) = session else {
        return;
    };
    let Ok(items) = lock(session).inbox_items(None) else {
        return;
    };
    ui.send(UiRequest::SetInbox(items)).ok();
}

/// The snapshot after a saved event that changes the inbox: a message (a thread opened or answered, a question or
/// progress recorded) or the run's end (a default taken).
pub(super) fn after_event(session: Option<&SharedSession>, ui: &UnboundedSender<UiRequest>, event: &AgentEvent) {
    if matches!(event, AgentEvent::MessageEnd { .. } | AgentEvent::AgentEnd { .. }) {
        send_snapshot(session, ui);
    }
}

/// The snapshot at the start, before the first event.
pub(super) fn start(controls: &Controls) {
    send_snapshot(controls.session.as_ref(), &controls.ui);
}

/// A Todo tab answer or dismissal the app sent: the session records it, the agent gets the operator's message where there is one,
/// and the UI gets the next snapshot.
pub(super) async fn command(controls: &Controls, command: AppCommand) {
    match command {
        AppCommand::AnswerQuestion { id, answer } => match question_run(controls, &id) {
            // A question a subagent run asked: the run gets the answer as its reply, in a task of its own (a reply can
            // wait for the run's slot), as the Jobs tab's reply does.
            Some(run) => {
                if answer_question(controls, &id, &answer).is_some() {
                    let controls = controls.clone();
                    tokio::spawn(async move { reply_run(&controls, &run, &answer).await });
                }
            }
            None => answer_agent(controls, &id, &answer).await,
        },
        AppCommand::InboxDone(id) => mark_done(controls, &id),
        _ => return,
    }
    send_snapshot(controls.session.as_ref(), &controls.ui);
}

/// The operator's `answer` to question `id` of the agent. What can keep it from the agent is looked at before it is recorded,
/// so the question stays open then: its request may re-write the cached prompt, which is asked as for a typed prompt, and an
/// engine that stops for a restart takes no message.
async fn answer_agent(controls: &Controls, id: &str, answer: &str) {
    if controls.agent.is_stopped() {
        let text = "not sent, the engine is stopping for a restart: the question stays open";
        return controls.notify(text.to_owned(), Level::Warning);
    }
    if controls.agent.is_idle() && !cache_idle::before_prompt(controls, None).await {
        controls.ui.send(UiRequest::ReturnPrompt(answer.to_owned())).ok();
        return controls.notify("Not answered: the question stays open.".to_owned(), Level::Info);
    }
    let Some(text) = answer_question(controls, id, answer) else {
        return;
    };
    // The same routing as a typed message: a steer while a run is in progress, so the agent reads it during the run; a run
    // starts when idle.
    let taken = if controls.agent.is_idle() {
        controls.agent.start(controls.prompt_message(&text, true))
    } else {
        // The run may end meanwhile: the answer then starts one.
        controls.agent.steer_or_start(controls.prompt_message(&text, false))
    };
    controls.say_if_not_sent(taken, text);
}

/// The id of the subagent run question `id` came from, when it came from one.
fn question_run(controls: &Controls, id: &str) -> Option<String> {
    let session = controls.session.as_ref()?;
    lock(session).question_run(id).ok().flatten().map(|run| run.id)
}

/// The answer to question `id`: the session records it and returns the message the agent gets. `None` when nothing was
/// recorded (the question is answered already, or gone), with a notice.
fn answer_question(controls: &Controls, id: &str, answer: &str) -> Option<String> {
    let session = controls.session.as_ref()?;
    let result = lock(session).answer_question(id, answer);
    match result {
        Ok(text) => Some(text),
        Err(e) => {
            controls.notify(format!("answer not recorded: {e}"), Level::Error);
            None
        }
    }
}

/// Marks inbox item `id` done (the Todo tab's `d`).
fn mark_done(controls: &Controls, id: &str) {
    let Some(session) = controls.session.as_ref() else {
        return;
    };
    if let Err(e) = lock(session).mark_done(id) {
        controls.notify(format!("not marked done: {e}"), Level::Error);
    }
}
