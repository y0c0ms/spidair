//! The Inbox tab's host side: the session's inbox items for the UI, and what the tab's keys ask the session to record (an
//! answer to a question, a thread or question done, the milestones seen, a reply to a thread). The items and the rules
//! are the session's (`spidair_session::inbox`); this file only makes the calls and says what failed.

use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::widgets::Level;
use spidair_types::AgentEvent;
use tokio::sync::mpsc::UnboundedSender;

use super::Controls;
use super::jobs_host::reply_run;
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

/// An Inbox tab command the app sent: the session records it, the agent gets the operator's message where there is one,
/// and the UI gets the next snapshot.
pub(super) fn command(controls: &Controls, command: AppCommand) {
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
            None => {
                if let Some(text) = answer_question(controls, &id, &answer) {
                    // The same routing as a typed message: a steer while a run is in progress, so the agent reads it during
                    // the run; a run starts when idle.
                    if controls.agent.is_idle() {
                        controls.agent.start(controls.prompt_message(&text, true));
                    } else {
                        controls.agent.steer(controls.prompt_message(&text, false));
                    }
                }
            }
        },
        AppCommand::InboxDone(id) => mark_done(controls, &id),
        AppCommand::InboxSeen(ids) => mark_seen(controls, &ids),
        AppCommand::ReplyThread { thread, text } => {
            let message = reply_text(controls, &thread, &text);
            controls.agent.start(controls.prompt_message(&message, true));
        }
        _ => return,
    }
    send_snapshot(controls.session.as_ref(), &controls.ui);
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

/// Marks inbox item `id` done (the Inbox tab's `d`).
fn mark_done(controls: &Controls, id: &str) {
    let Some(session) = controls.session.as_ref() else {
        return;
    };
    if let Err(e) = lock(session).mark_done(id) {
        controls.notify(format!("not marked done: {e}"), Level::Error);
    }
}

/// Marks the progress milestones `ids` seen (the progress list was shown).
fn mark_seen(controls: &Controls, ids: &[String]) {
    let Some(session) = controls.session.as_ref() else {
        return;
    };
    let mut session = lock(session);
    for id in ids {
        if let Err(e) = session.mark_seen(id) {
            controls.notify(format!("not marked seen: {e}"), Level::Error);
        }
    }
}

/// The text of a reply to thread `thread`: the session links the thread to the next message, and the message carries
/// the thread's question and earlier answer (`reply_attachment`) before the operator's text. A thread that cannot be
/// linked (gone or done) leaves the text as it is, with a notice.
fn reply_text(controls: &Controls, thread: &str, text: &str) -> String {
    let Some(session) = controls.session.as_ref() else {
        return text.to_owned();
    };
    let mut session = lock(session);
    if let Err(e) = session.continue_thread(thread) {
        controls.notify(format!("reply sent as a new message: {e}"), Level::Warning);
        return text.to_owned();
    }
    match session.reply_attachment(thread) {
        Ok(Some(attachment)) => format!("{attachment}\n\n{text}"),
        _ => text.to_owned(),
    }
}
