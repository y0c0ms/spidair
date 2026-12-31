//! The Todo tab's Needs you, on the host side: the session's inbox items for the UI, and what the tab's keys ask the
//! session to record (an answer to a question, a thread or question done, the milestones seen, a reply to a thread). The
//! items and the rules are the session's (`spidair_session::inbox`); this file only makes the calls and says what failed.
//! Before a snapshot, the questions nobody has to answer any more are closed (see [`close_stale`]).

use std::collections::HashSet;
use std::sync::Arc;

use spidair_session::{ChatReply, InboxItem, ItemKind};
use spidair_subagents::runner::Runner;
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::widgets::Level;
use spidair_types::AgentEvent;
use spidair_types::ids::now_ms;
use tokio::sync::mpsc::UnboundedSender;

use super::jobs_host::{reply_run, reply_run_then};
use super::{Controls, cache_idle};
use crate::compact_host::{SharedSession, lock};
use crate::ext_host::log_line;

/// Closes the session's questions that no longer wait for anyone: those of subagent runs that take no reply, and command
/// guard notices a day old.
fn close_stale(session: &SharedSession, runner: Option<&Arc<Runner>>) {
    // The runs are asked without the session held: a run that reports holds the runner and then takes the session.
    let Ok(runs) = lock(session).waiting_question_runs() else {
        return;
    };
    let ended: HashSet<String> = runner.map_or_else(HashSet::new, |runner| {
        runs.into_iter().filter(|run| !runner.takes_reply(run)).collect()
    });
    let closed = lock(session).close_stale_questions(now_ms(), &|run| !ended.contains(run));
    if let Err(e) = closed {
        log_line(&format!("inbox: old questions were not closed: {e}"));
    }
}

/// [`send_snapshot`] with the questions that wait for nobody closed first.
pub(crate) fn refresh(session: Option<&SharedSession>, runner: Option<&Arc<Runner>>, ui: &UnboundedSender<UiRequest>) {
    if let Some(session) = session {
        close_stale(session, runner);
    }
    send_snapshot(session, ui);
}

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
pub(super) fn after_event(controls: &Controls, event: &AgentEvent) {
    if matches!(event, AgentEvent::MessageEnd { .. } | AgentEvent::AgentEnd { .. }) {
        send_chat_replies(controls);
        refresh(controls.session.as_ref(), controls.runner.as_ref(), &controls.ui);
    }
}

/// Sends the runs the answers the operator gave in the chat, which the agent recorded with `answer`. A question closes
/// once its run has the answer; it stays open when the answer cannot be sent.
fn send_chat_replies(controls: &Controls) {
    let Some(session) = controls.session.as_ref() else {
        return;
    };
    let replies = lock(session).take_chat_replies();
    for reply in replies {
        // In a task of its own: a reply can wait for the run's slot.
        tokio::spawn(send_chat_reply(controls.clone(), Arc::clone(session), reply));
    }
}

/// Sends one [`ChatReply`] to its run and closes its question, which `session` holds, once the run has it.
async fn send_chat_reply(controls: Controls, session: SharedSession, reply: ChatReply) {
    let close = || {
        let closed = lock(&session).close_answered_in_chat(&reply.question, &reply.answer);
        if let Err(e) = closed {
            log_line(&format!("inbox: a question answered in the chat was not closed: {e}"));
        }
        send_snapshot(Some(&session), &controls.ui);
    };
    reply_run_then(&controls, &reply.run, &reply.answer, close).await;
}

/// The snapshot at the start, before the first event.
pub(super) fn start(controls: &Controls) {
    refresh(controls.session.as_ref(), controls.runner.as_ref(), &controls.ui);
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
        AppCommand::InboxDismissAll(ids) => dismiss_all(controls, &ids),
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
            controls.ui.send(UiRequest::ReturnPrompt(answer.to_owned())).ok();
            // Short: the notice is one line, and why a question closed is listed under `seen`.
            let said = if is_closed(session, id) {
                "Not sent (closed): your text is in the prompt".to_owned()
            } else {
                format!("answer not recorded, it is back in the prompt: {e}")
            };
            controls.notify(said, Level::Warning);
            None
        }
    }
}

/// Whether question `id` closed without an answer given to it here.
fn is_closed(session: &SharedSession, id: &str) -> bool {
    let items = lock(session).inbox_items(Some(ItemKind::Question));
    items.is_ok_and(|items| {
        items
            .iter()
            .any(|item| matches!(item, InboxItem::Question(q) if q.id == id && q.closed.is_some()))
    })
}

/// Dismisses the waiting questions `ids` (the Todo tab's `D`, after its yes).
fn dismiss_all(controls: &Controls, ids: &[String]) {
    let Some(session) = controls.session.as_ref() else {
        return;
    };
    let dismissed = lock(session).dismiss_questions(ids);
    match dismissed {
        Ok(count) => {
            let what = if count == 1 { "question" } else { "questions" };
            controls.notify(
                format!("Dismissed {count} {what}; they are under \"seen\"."),
                Level::Info,
            );
        }
        Err(e) => controls.notify(format!("not dismissed: {e}"), Level::Error),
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

#[cfg(test)]
mod tests {

    use spidair_session::{CLOSED_RUN_ENDED, RunRef, Session};
    use spidair_subagents::settings::Settings;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    /// Why the one question of a snapshot is closed, `None` while it waits.
    fn closing_of(snapshot: UiRequest) -> Option<String> {
        let UiRequest::SetInbox(items) = snapshot else {
            panic!("a snapshot");
        };
        let [InboxItem::Question(q)] = items.as_slice() else {
            panic!("one question: {items:?}");
        };
        q.closed.clone()
    }

    /// The snapshot the UI gets never holds, as waiting, a question of a run nobody can reply to.
    #[tokio::test]
    async fn a_snapshot_closes_the_question_of_a_run_that_takes_no_reply() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let shared: SharedSession = Arc::new(std::sync::Mutex::new(session));
        let run = RunRef {
            id: "run-gone".to_owned(),
            agent: "worker".to_owned(),
        };
        lock(&shared)
            .record_run_question(run, "Which one?".to_owned(), Vec::new(), None, None)
            .unwrap();
        let runs = dir.path().join("runs");
        let runner = Runner::new(Settings::default(), Vec::new(), runs, dir.path().to_path_buf(), 0, None);
        let (ui, mut rx) = unbounded_channel();
        refresh(Some(&shared), None, &ui);
        let kept = closing_of(rx.try_recv().unwrap());
        assert_eq!(kept, None, "without runs nothing is known to have ended");
        refresh(Some(&shared), Some(&runner), &ui);
        assert_eq!(closing_of(rx.try_recv().unwrap()), Some(CLOSED_RUN_ENDED.to_owned()));
    }
}
