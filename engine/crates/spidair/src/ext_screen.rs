//! The default-on and user extensions as the terminal UI runs them: their events and effects, shown on the screen (the
//! notes, the footer's status entries) and saved to the session (the custom entries). Moved out of `interactive` to keep
//! that module within its size cap.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use spidair::ext_host::{ExtHost, Output};
use spidair_agent::Agent;
use spidair_ext::event::EventName;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::{AgentEvent, Result};
use tokio::sync::mpsc::UnboundedSender;

use crate::compact_host::{SharedSession, lock, session_facts};

/// The default-on and user extensions as the screen runs them: the host, the screen's channel, and the session their
/// entries are saved to.
#[derive(Clone)]
pub(crate) struct Ext {
    pub(crate) host: Arc<ExtHost>,
    pub(crate) ui: UnboundedSender<UiRequest>,
    pub(crate) session: Option<SharedSession>,
    /// The last `set_status` per key: the footer's entries as the extensions set them. Recorded so the host's `/loop`
    /// driver can see that away mode is on (away's own status line) without reading the extension's state.
    pub(crate) statuses: Arc<Mutex<BTreeMap<String, Option<String>>>>,
}

impl Ext {
    /// Delivers a host event that is not an agent event, then applies what the extensions queued.
    pub(crate) fn emit(&self, agent: &Agent, name: EventName, payload: Value) {
        self.host.emit(name, payload);
        self.apply(agent);
    }

    /// Runs a slash command an extension owns (`/afk` is away's), then applies what it queued.
    pub(crate) fn command(&self, agent: &Agent, name: &str, args: &str) {
        self.host.command(name, args);
        self.apply(agent);
    }

    /// Gives the extensions the session now in place (`None` when it has no file) and tells them it switched: `/new`,
    /// `/fork`, `/clone`, `/resume` and `/tree` call it. Then applies what the extensions queued.
    pub(crate) fn session_switched(&self, agent: &Agent, session: Option<&SharedSession>) {
        self.set_session(session);
        self.host.set_agent_model(agent);
        self.emit(agent, EventName::SessionSwitch, serde_json::json!({}));
    }

    /// Gives the extensions the session `session` (`None` when it has no file) without an event, at startup.
    pub(crate) fn set_session(&self, session: Option<&SharedSession>) {
        let facts = session_facts(session);
        self.host
            .set_session(facts.as_ref().map(|(id, file)| (id.as_str(), file.as_path())));
    }

    /// Gives the extensions the agent's model, with the session (see [`ExtHost::set_agent_model`]).
    pub(crate) fn set_agent_model(&self, agent: &Agent) {
        self.host.set_agent_model(agent);
    }

    /// Delivers an agent event, then applies what the extensions queued. Quarantine notices are queued with the
    /// effects and so reach the screen once, through [`TuiOutput::note`].
    pub(crate) fn on_event(&self, agent: &Agent, event: &AgentEvent) {
        self.host.on_agent_event(agent, event);
        self.apply(agent);
    }

    /// Hands the extensions the state the engine that handed this session over kept (away: still away, its events and
    /// its counters), then applies what it queued.
    pub(crate) fn restore_state(&self, agent: &Agent, state: &Value) {
        self.host.restore_state(state);
        self.apply(agent);
    }

    /// Tells the extensions what the host itself did (`restart`, `restart_failed`), then applies what it queued: away
    /// records it and, for a hand-over that failed while it is on, starts the turn that keeps the agent working.
    pub(crate) fn note(&self, agent: &Agent, kind: &str, text: &str) {
        self.host.note(kind, text);
        self.apply(agent);
    }

    fn apply(&self, agent: &Agent) {
        let mut out = TuiOutput {
            ui: &self.ui,
            session: self.session.as_ref(),
            statuses: &self.statuses,
        };
        self.host.apply(agent, &mut out);
    }
}

/// Where the extensions' effects go in the TUI: notes to the transcript's notice line, the status entries to the
/// footer, and custom entries to the session. Widgets are not shown (see the module docs of `ext_host`).
struct TuiOutput<'a> {
    ui: &'a UnboundedSender<UiRequest>,
    session: Option<&'a SharedSession>,
    /// The board [`Ext::statuses`] keeps: every status entry is recorded before it is shown.
    statuses: &'a Mutex<BTreeMap<String, Option<String>>>,
}

impl Output for TuiOutput<'_> {
    fn note(&mut self, line: &str) {
        self.ui
            .send(UiRequest::Notify {
                text: line.to_owned(),
                level: Level::Warning,
            })
            .ok();
    }

    fn append_entry(&mut self, entry_type: &str, data: Value) -> Result<()> {
        match self.session {
            Some(session) => lock(session).append_custom(entry_type, Some(data)).map(|_| ()),
            None => Ok(()),
        }
    }

    fn set_status(&mut self, key: &str, text: Option<&str>) {
        self.statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_owned(), text.map(str::to_owned));
        self.ui
            .send(UiRequest::SetStatus {
                key: key.to_owned(),
                text: text.map(str::to_owned),
            })
            .ok();
    }
}
