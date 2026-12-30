//! The relay between the agent and the screen: each event is saved to the session, ends the checkpoint turn and the
//! footer's run, reaches the extensions and then the app. The loop also runs the 1 s feed (footer values and the Todo
//! tab, see `feed.rs`) and answers `sync` requests with the events queued so far.

use std::sync::{Arc, Mutex};

use spidair::rewind::Rewind;
use spidair_agent::AgentEvents;
use spidair_session::SaveWatch;
use spidair_subagents::tree::Registry;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::{AgentEvent, Message};
use spidair_usage::UsageService;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

use super::{Controls, FEED_PERIOD, Shared, lock_state, loop_host};
use crate::compact_host::lock;
use crate::setup::session_detached;
use crate::wiring::BudgetLink;

/// Where the agent's events go: the session (finished messages), the checkpoints (the turn ends with the run), the
/// footer, the extensions, the budget line, and the app. The footer's host values (usage text, wait note, swarm count)
/// are fed here too: at each run's end and on the 1 s tick.
pub(super) struct Relay {
    pub(super) controls: Controls,
    /// Saves the events, and knows what was said about it.
    pub(super) saves: SaveWatch,
    /// The todo result the Todo tab holds: the id of the call that produced it and the list. A result that was
    /// already shown needs no second UI message, and a newest result that carries no list must clear a stale one.
    pub(super) last_todo: Option<(String, spidair_todo::TodoState)>,
    pub(super) app: UnboundedSender<AgentEvent>,
    /// The checkpoints: the turn ends with the agent's run.
    pub(super) rewind: Option<Arc<Rewind>>,
    /// The run's budget: the footer's budget line follows its turns.
    pub(super) budget: BudgetLink,
    /// For the swarm count: this process's subagent runs.
    pub(super) runs: Arc<Registry>,
    /// For the usage text: fetched off the relay loop, the result comes back on `usage_tx`'s channel.
    pub(super) usage: Arc<UsageService>,
    pub(super) usage_tx: UnboundedSender<Option<String>>,
    pub(super) usage_fetching: bool,
}

impl Relay {
    /// A prompt's checkpoint turn is keyed by the entry of its user message: `/revert` finds the turn by that entry.
    /// Called once the event is saved, so the session's leaf is the message when it is a user message.
    fn tag_prompt_turn(&self, event: &AgentEvent) {
        let AgentEvent::MessageEnd { message } = event else {
            return;
        };
        let (Message::User(_), Some(rewind), Some(session)) =
            (&**message, &self.rewind, self.controls.session.as_ref())
        else {
            return;
        };
        // The leaf is not this message when the message was not written.
        if session_detached(session) || lock(session).unsaved() > 0 {
            return;
        }
        let entry = lock(session).leaf_id().map(str::to_owned);
        if let Some(entry) = entry
            && let Err(e) = rewind.tag_turn(&entry)
        {
            self.controls.notify(format!("checkpoints: {e}"), Level::Error);
        }
    }

    /// A refused prompt was dropped from the conversation (returned to the editor): the next prompt continues the
    /// conversation before it, whose prefix is still cached.
    fn after_drop(&self, event: &AgentEvent) {
        if matches!(event, AgentEvent::SessionDrop { .. }) {
            self.controls.remember_cache_prefix();
        }
    }

    /// Tells the command loop when a program sent a message (`spidair send`). A stopped agent is a restart's: the message
    /// waits in its file for the engine that starts next.
    fn look_for_mail(&self) {
        if !self.controls.agent.is_stopped() {
            self.controls.mail.look();
        }
    }

    /// Saves, counts and shows one event, then the extensions see it.
    pub(super) fn relay(&mut self, event: AgentEvent) {
        // The footer follows the run's end first: its context and usage are the session's as the run left them.
        match &event {
            AgentEvent::AgentEnd { .. } => self.run_ended(),
            // A compaction inside the run (the overflow retry, the threshold check after a response) replaced the
            // messages: the footer shows the compacted context now, as `Controls::compact` leaves it.
            AgentEvent::Compacted => self.controls.refresh_context(),
            _ => {}
        }
        let controls = &self.controls;
        if let Some(session) = controls.session.as_ref() {
            let notice = self.saves.save(&mut lock(session), &event);
            if let Some(notice) = notice {
                controls.save_notice(&notice);
            }
        }
        self.tag_prompt_turn(&event);
        self.after_drop(&event);
        // The Inbox tab shows what a saved message changed (a thread opened, a question or progress recorded).
        super::inbox_host::after_event(controls.session.as_ref(), &controls.ui, &event);
        // The turn ends with the run, whichever way it ended (answer, error, abort, quit).
        if matches!(event, AgentEvent::AgentEnd { .. })
            && let Some(rewind) = &self.rewind
            && let Err(e) = rewind.finish_turn()
        {
            controls.notify(format!("checkpoints: {e}"), Level::Error);
        }
        // The run's session file is complete now (its messages were saved above): the session list shows it.
        if matches!(event, AgentEvent::AgentEnd { .. }) {
            controls.refresh_commands();
        }
        // A restart the tool asked for waits for the run to end: the tool's result and the turn's messages are saved
        // above, and the run ends right after that turn's tool batch (`Agent::stop_after_turn`), so nothing is in
        // flight when the UI thread restores the terminal and performs the exec. What follows this event would only
        // feed a process that is about to be replaced — away's settle nudge, for one, would start a run the exec
        // kills — so nothing else hears it.
        if matches!(event, AgentEvent::AgentEnd { .. })
            && crate::restart::hand_over(
                &controls.restart,
                &controls.ui,
                controls.session.as_ref(),
                &controls.approver,
                &controls.ext.host,
            )
        {
            return;
        }
        {
            let mut state = lock_state(&controls.state);
            if state.footer.add_event(&event) {
                controls
                    .ui
                    .send(UiRequest::SetFooterData(Box::new(state.footer.clone())))
                    .ok();
            }
        }
        controls.ext.on_event(&controls.agent, &event);
        // `/loop`: the end of a run is the loop's next round. On a task of its own, because a `loop.mode = compact`
        // continuation compacts first, and compaction settles on this relay (it aborts and waits for the events queued
        // so far), which this task must not do to itself. The driver drops a continuation the loop has outgrown.
        if let AgentEvent::AgentEnd { messages } = &event
            && loop_host::running(controls)
        {
            let controls = controls.clone();
            let messages = messages.clone();
            let todo = self.last_todo.as_ref().map(|(_, state)| state.clone());
            tokio::spawn(async move {
                loop_host::after_run(&controls, &messages, todo.as_ref()).await;
            });
        }
        if matches!(event, AgentEvent::TurnEnd { .. } | AgentEvent::AgentEnd { .. }) {
            controls.ui.send(UiRequest::SetBudget(self.budget.line())).ok();
        }
        note_app_run(&controls.state, &event);
        super::voice_host::agent_event(controls, &event);
        self.app.send(event).ok();
    }
}

/// Records the run event the app is sent next: its running flag follows `AgentStart` and `AgentEnd` (see the `Prompt` arm
/// of `apply`), so a prompt that meets a busy agent can say what the app last saw.
fn note_app_run(state: &Mutex<Shared>, event: &AgentEvent) {
    let app_run = match event {
        AgentEvent::AgentStart => "AgentStart",
        AgentEvent::AgentEnd { .. } => "AgentEnd",
        _ => return,
    };
    lock_state(state).app_run = app_run;
}

/// Relays the agent's events until `stop` fires, then those still queued. The agent's subscribers outlive its
/// shutdown, so the stop signal (not the channel's end) is what ends this. A `sync` request passes on the events
/// queued so far and acks (see [`Controls::settle`]).
pub(super) async fn relay_until_stopped(
    mut events: AgentEvents,
    mut relay: Relay,
    mut usage: UnboundedReceiver<Option<String>>,
    mut stop: oneshot::Receiver<()>,
    mut sync: UnboundedReceiver<oneshot::Sender<()>>,
) {
    relay.fetch_usage();
    let mut tick = tokio::time::interval(FEED_PERIOD);
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => break,
            Some(ack) = sync.recv() => {
                pass_on_queued(&mut events, &mut relay);
                ack.send(()).ok();
            }
            event = events.recv() => match event {
                Some(event) => relay.relay(event),
                None => break,
            },
            Some(text) = usage.recv() => relay.set_usage(text),
            _ = tick.tick() => {
                relay.feed();
                relay.push_todo();
                relay.look_for_mail();
            },
        }
    }
    pass_on_queued(&mut events, &mut relay);
}

/// Relays the events already queued on `events`.
fn pass_on_queued(events: &mut AgentEvents, relay: &mut Relay) {
    while let Ok(event) = events.try_recv() {
        relay.relay(event);
    }
}
