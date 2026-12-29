//! The session saver: writes the finished messages of an agent's events to a session file, in the order they were
//! emitted, and makes the session's own changes (a new session, a model switch, a name) in that same order.
//!
//! The saver is one task. It writes to a session that other parts of the process may also use (the session is shared,
//! see [`SharedSession`]). Its requests (see [`SaverHandle`]) and the agent's events share its loop: before a request
//! is applied, every event emitted so far is written, so a `model_change` entry lands after the messages it follows and
//! before the ones that come after it. A failed write is reported on stderr and the run goes
//! on, as in the other modes; a request reports its own failure to its caller.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use spidair_agent::AgentEvents;
use spidair_types::{AgentEvent, BoxFuture, Error, Message, RepairSpec, Result, ThinkingLevel, log_line};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle};

use crate::context::{iso_ms, stored_message};
use crate::session::sanitise_name;
use crate::session_id::new_session_id;
use crate::{Entry, NewCompaction, Session};

/// A session that several parts of a process write to (the saver, the extensions, the compaction). A new session
/// replaces the one inside it.
pub type SharedSession = Arc<Mutex<Session>>;

/// Where the saver takes the agent's events from: a subscription ([`AgentEvents`]) or a plain channel.
pub trait EventSource: Send + 'static {
    /// The next event, waiting for it; `None` once the source has ended.
    fn next_event(&mut self) -> BoxFuture<'_, Option<AgentEvent>>;
    /// The next event that is already queued, without waiting.
    fn queued_event(&mut self) -> Option<AgentEvent>;
}

impl EventSource for AgentEvents {
    fn next_event(&mut self) -> BoxFuture<'_, Option<AgentEvent>> {
        Box::pin(self.recv())
    }

    fn queued_event(&mut self) -> Option<AgentEvent> {
        self.try_recv().ok()
    }
}

impl EventSource for mpsc::UnboundedReceiver<AgentEvent> {
    fn next_event(&mut self) -> BoxFuture<'_, Option<AgentEvent>> {
        Box::pin(self.recv())
    }

    fn queued_event(&mut self) -> Option<AgentEvent> {
        self.try_recv().ok()
    }
}

/// Locks a shared session (a poisoned lock still holds a consistent session: every write is one line).
fn lock(session: &SharedSession) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records `event` in `session`: the finished messages (Pi's `AgentSession` persistence), and the inbox items the run's
/// messages and tool calls make (see [`crate::inbox`]). Other events are not saved.
pub fn save_event(session: &mut Session, event: &AgentEvent) -> Result<()> {
    match event {
        AgentEvent::AgentStart => {
            session.inbox_run_started();
            Ok(())
        }
        AgentEvent::AgentEnd { .. } => {
            session.inbox_run_ended();
            session.save_unsaved()
        }
        AgentEvent::AgentSettled { aborted } => session.inbox_settled(*aborted),
        AgentEvent::MessageEnd { message } => save_message(session, message),
        AgentEvent::SessionRepairs { repairs } => save_repairs(session, repairs),
        AgentEvent::SessionCompaction { first_kept, summary } => save_local_compaction(session, *first_kept, summary),
        AgentEvent::SessionDrop { first } => save_drop(session, *first),
        _ => Ok(()),
    }
}

/// Records the repairs of the agent (see `AgentEvent::SessionRepairs`). Each repair's entry must hold its message: a repair
/// never lands on another entry, so one that no entry holds is left out, and the others are written (the error names the
/// count left out; the run goes on).
fn save_repairs(session: &mut Session, repairs: &[RepairSpec]) -> Result<()> {
    // The indices count every message of the conversation, the unsaved ones too.
    session.save_unsaved()?;
    let indices: Vec<usize> = repairs.iter().map(|r| r.index).collect();
    let targets = session.repair_targets(&indices)?;
    let mut left_out = 0;
    for (repair, target) in repairs.iter().zip(targets) {
        match target {
            Some(id) => {
                session.append_repair(&id, repair.block, repair.replacement.clone(), &repair.reason)?;
            }
            None => left_out += 1,
        }
    }
    if left_out > 0 {
        return Err(Error::Session(format!(
            "{left_out} repair(s) had no session entry to hold them"
        )));
    }
    Ok(())
}

/// Drops the messages from index `first` on (see `AgentEvent::SessionDrop`): each entry that holds one is left out of every
/// later build. Nothing is dropped when one of them cannot be.
fn save_drop(session: &mut Session, first: usize) -> Result<()> {
    session.save_unsaved()?;
    for id in session.holders_from(first)? {
        session.append_context_drop(&id)?;
    }
    Ok(())
}

/// Records a local summary (see `AgentEvent::SessionCompaction`): a compaction whose first kept entry is the one holding
/// message `first_kept`, so the summary replaces everything before it.
fn save_local_compaction(session: &mut Session, first_kept: usize, summary: &str) -> Result<()> {
    session.save_unsaved()?;
    let Some(Some(first_kept_entry_id)) = session.repair_targets(&[first_kept])?.pop() else {
        return Err(Error::Session(format!(
            "no session entry holds message {first_kept} to keep after the summary"
        )));
    };
    session
        .append_compaction(NewCompaction {
            summary: summary.to_owned(),
            first_kept_entry_id: Some(first_kept_entry_id),
            ..NewCompaction::default()
        })
        .map(|_| ())
}

/// Appends one finished message, then what the inbox takes from it. A message the file cannot take now is held, and written
/// before the next append (see [`Session::save_unsaved`]); the inbox takes nothing from it, since the run it would read it
/// against is over by then.
fn save_message(session: &mut Session, message: &Message) -> Result<()> {
    match append_message_entry(session, message) {
        Ok(Some(id)) if !matches!(message, Message::Custom(_)) => session.inbox_message(&id, message),
        Ok(_) => Ok(()),
        Err(e) => {
            session.hold_unsaved(message);
            Err(e)
        }
    }
}

/// Writes `messages` into `session` in order, without the inbox: the conversation a session that is no longer saved
/// keeps in memory, copied into a new session file.
///
/// Every message gets an entry that builds the same message again: the agent and the file must agree on each one, or the
/// next compaction is refused. That includes the summary a compacted conversation starts with, the only record of what came
/// before it.
pub fn save_history(session: &mut Session, messages: &[Message]) -> Result<()> {
    let mut rest = messages;
    // A compaction carries the system message in front of its summary.
    if let [
        system @ Message::System(_),
        Message::CompactionSummary(summary),
        after @ ..,
    ] = messages
    {
        session.append_kept_summary(summary, Some(system.clone()))?;
        rest = after;
    }
    rest.iter().try_for_each(|message| {
        match message {
            Message::CompactionSummary(summary) => session.append_kept_summary(summary, None),
            Message::BranchSummary(summary) => session.append_branch_summary(summary),
            Message::Custom(_) => return append_message_entry(session, message).map(|_| ()),
            _ => session.append_message(message.clone()),
        }
        .map(|_| ())
    })
}

/// The entry of a message a session keeps, appended; its id. `None` for the messages a session does not keep.
pub(crate) fn append_message_entry(session: &mut Session, message: &Message) -> Result<Option<String>> {
    match message {
        Message::Custom(m) => session
            .append_custom_message_at(
                &m.custom_type,
                m.content.clone(),
                m.display,
                m.details.clone(),
                m.timestamp,
            )
            .map(Some),
        Message::User(_)
        | Message::Assistant(_)
        | Message::ToolResult(_)
        | Message::System(_)
        | Message::BashExecution(_) => session.append_message(message.clone()).map(Some),
        _ => Ok(None),
    }
}

/// What a host tells the user about the saving of the session (see [`SaveWatch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveNotice {
    /// The session stopped being saved for good: its file is gone. Said once.
    Lost,
    /// The file cannot take a write now, for this reason: the messages are held and written once it can. Said once.
    Waiting(String),
    /// The session is read-only (see [`Session::is_read_only`]), for this reason: nothing of the run is saved. Said once.
    ReadOnly(String),
    /// The held messages are written: the session is saved again.
    SavedAgain,
    /// Something of this event was not saved, for this reason. Said once for the same reason in a row.
    Failed(String),
}

/// Saves the events of a run and says what the user has to know, each thing once. It looks at the state of the session, not
/// only at the event's own result: another part of the process may have made the write that failed and dropped its error.
#[derive(Debug, Default)]
pub struct SaveWatch {
    /// The session file whose loss was said.
    lost: Option<PathBuf>,
    /// The session file that is said to take no writes for now.
    waiting: Option<PathBuf>,
    /// The last failure said.
    failed: Option<String>,
}

impl SaveWatch {
    /// Records `event` in `session` (see [`save_event`]), unless the session is not saved any more.
    pub fn save(&mut self, session: &mut Session, event: &AgentEvent) -> Option<SaveNotice> {
        let saved = if session.is_detached() {
            Ok(())
        } else {
            save_event(session, event)
        };
        if session.is_lost() {
            self.waiting = None;
            let said = self.lost.as_deref() == Some(session.path());
            self.lost = Some(session.path().to_owned());
            return (!said).then_some(SaveNotice::Lost);
        }
        if let Err(e) = &saved {
            log_line(&format!("session not saved: {e}"));
        }
        if session.unsaved() > 0 {
            let said = self.waiting.replace(session.path().to_owned());
            let why = saved.err().map_or_else(String::new, |e| e.to_string());
            return (said.as_deref() != Some(session.path())).then_some(SaveNotice::Waiting(why));
        }
        if let Err(e) = saved {
            let why = e.to_string();
            let said = self.failed.as_ref() == Some(&why);
            self.failed = Some(why.clone());
            let notice = if session.is_read_only() {
                SaveNotice::ReadOnly(why)
            } else {
                SaveNotice::Failed(why)
            };
            return (!said).then_some(notice);
        }
        // Another session may be in place by now: its saving was never in doubt.
        (self.waiting.take()? == session.path()).then_some(SaveNotice::SavedAgain)
    }
}

/// The session a saver writes to: its id and its file (`None` when it is not persisted, as with `--no-session`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Session id (UUID v7).
    pub id: String,
    /// The session file; it is written with the session's first message.
    pub file: Option<PathBuf>,
}

/// A change to the session that is written in order with the events.
enum Write {
    /// The model switched (and the thinking level, when it changed too).
    Model {
        provider: String,
        model_id: String,
        thinking: Option<ThinkingLevel>,
    },
    /// The thinking level changed.
    Thinking(ThinkingLevel),
}

/// A request to the saver task.
enum Request {
    /// Start a new session in the same directory (or, when nothing is persisted, a new identity).
    New(oneshot::Sender<Result<Identity>>),
    /// Write a change; the reply says whether it was written.
    Write(Write, oneshot::Sender<Result<()>>),
    /// Name the session; the reply is the name as stored (Pi's cleaned form).
    Name(String, oneshot::Sender<Result<String>>),
    /// Wait until the events queued before it are written; the reply comes after them.
    Saved(oneshot::Sender<Result<()>>),
    /// The messages of the branch, after the events queued before it are written; `None` when nothing is persisted.
    History(oneshot::Sender<Result<Option<Vec<Message>>>>),
}

/// The way to ask a running [`Saver`] for a change to its session. Cheap to clone.
#[derive(Clone)]
pub struct SaverHandle {
    requests: mpsc::UnboundedSender<Request>,
}

impl SaverHandle {
    /// Starts a new session, after the events emitted so far are written to the old one (Pi's `newSession`).
    pub async fn new_session(&self) -> Result<Identity> {
        self.ask(Request::New).await
    }

    /// Records a model switch (Pi's `appendModelChange`), then a thinking level change when `thinking` is given.
    pub async fn model_change(&self, provider: &str, model_id: &str, thinking: Option<ThinkingLevel>) -> Result<()> {
        let write = Write::Model {
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
            thinking,
        };
        self.ask(|reply| Request::Write(write, reply)).await
    }

    /// Records a thinking level change (Pi's `appendThinkingLevelChange`).
    pub async fn thinking_level(&self, level: ThinkingLevel) -> Result<()> {
        self.ask(|reply| Request::Write(Write::Thinking(level), reply)).await
    }

    /// Waits until the events the agent emitted before this call are written to the session. The events come through
    /// the saver's own subscription, so the request is applied after the ones already queued there.
    pub async fn saved(&self) -> Result<()> {
        self.ask(Request::Saved).await
    }

    /// Every message on the session's current branch, compacted ones included; `None` when nothing is persisted.
    pub async fn history(&self) -> Result<Option<Vec<Message>>> {
        self.ask(Request::History).await
    }

    /// Records the session's name (Pi's `appendSessionInfo`) and returns the name as stored: line breaks become
    /// spaces and the ends are trimmed.
    pub async fn session_name(&self, name: &str) -> Result<String> {
        let name = name.to_owned();
        self.ask(|reply| Request::Name(name, reply)).await
    }

    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<Result<T>>) -> Request) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        let stopped = || Error::Session("the session saver has stopped".into());
        self.requests.send(make(tx)).map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?
    }
}

/// A running saver: its task and the way to stop it. Get requests with [`Saver::handle`].
pub struct Saver {
    handle: SaverHandle,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Saver {
    /// Starts saving `events` to `session`; `None` when nothing is persisted (events are then dropped, and new sessions
    /// get an identity without a file).
    pub fn start<E: EventSource>(events: E, session: Option<SharedSession>) -> Self {
        let (requests_tx, requests) = mpsc::unbounded_channel();
        let (stop, stop_rx) = oneshot::channel();
        let task = tokio::spawn(run(events, session, requests, stop_rx));
        Self {
            handle: SaverHandle { requests: requests_tx },
            stop,
            task,
        }
    }

    /// A handle to ask this saver for session changes.
    pub fn handle(&self) -> SaverHandle {
        self.handle.clone()
    }

    /// Writes the events still queued, then ends the task.
    pub async fn finish(self) -> std::result::Result<(), JoinError> {
        let _ = self.stop.send(());
        self.task.await
    }
}

/// The saver loop: events, requests and the stop signal; a stop writes what is queued and ends.
async fn run<E: EventSource>(
    mut events: E,
    session: Option<SharedSession>,
    mut requests: mpsc::UnboundedReceiver<Request>,
    mut stop: oneshot::Receiver<()>,
) {
    let mut watch = SaveWatch::default();
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => {
                save_queued(&mut events, session.as_ref(), &mut watch);
                break;
            }
            Some(request) = requests.recv() => {
                save_queued(&mut events, session.as_ref(), &mut watch);
                apply(session.as_ref(), request);
            }
            event = events.next_event() => match event {
                Some(event) => save_one(session.as_ref(), &event, &mut watch),
                None => break,
            },
        }
    }
}

/// Writes the events that are already queued, in order.
fn save_queued<E: EventSource>(events: &mut E, session: Option<&SharedSession>, watch: &mut SaveWatch) {
    while let Some(event) = events.queued_event() {
        save_one(session, &event, watch);
    }
}

/// Saves one event. This saver has no screen: what went wrong is in the log, where the watch and the session write it.
fn save_one(session: Option<&SharedSession>, event: &AgentEvent, watch: &mut SaveWatch) {
    if let Some(s) = session {
        watch.save(&mut lock(s), event);
    }
}

/// Carries out one request and sends its reply (a dropped reply is not an error here: the caller went away).
fn apply(session: Option<&SharedSession>, request: Request) {
    match request {
        Request::New(reply) => {
            let identity = match session {
                Some(shared) => {
                    let mut old = lock(shared);
                    if let Err(e) = old.save_unsaved() {
                        log_line(&format!("{} message(s) not saved: {e}", old.unsaved()));
                    }
                    let next = old.next_session();
                    drop(old);
                    next.map(|next| {
                        let identity = identity_of(&next);
                        *lock(shared) = next;
                        identity
                    })
                }
                None => Ok(Identity {
                    id: new_session_id(),
                    file: None,
                }),
            };
            let _ = reply.send(identity);
        }
        Request::Write(write, reply) => {
            let done = match session {
                Some(s) => write_to(&mut lock(s), write),
                None => Ok(()),
            };
            let _ = reply.send(done);
        }
        Request::History(reply) => {
            let history = session
                .map(|s| lock(s).path_entries().map(|path| stored(&path)))
                .transpose();
            let _ = reply.send(history);
        }
        Request::Saved(reply) => {
            let _ = reply.send(Ok(()));
        }
        Request::Name(name, reply) => {
            let stored = match session {
                Some(s) => lock(s).append_session_info(&name).map(|_| sanitise_name(&name)),
                None => Ok(sanitise_name(&name)),
            };
            let _ = reply.send(stored);
        }
    }
}

/// The messages of `path`'s message entries.
fn stored(path: &[Entry]) -> Vec<Message> {
    path.iter()
        .filter_map(|entry| match entry {
            Entry::Message(entry) => Some(stored_message(&entry.message, iso_ms(&entry.timestamp))),
            _ => None,
        })
        .collect()
}

fn write_to(session: &mut Session, write: Write) -> Result<()> {
    match write {
        Write::Model {
            provider,
            model_id,
            thinking,
        } => {
            session.append_model_change(&provider, &model_id)?;
            if let Some(level) = thinking {
                session.append_thinking_level_change(level)?;
            }
            Ok(())
        }
        Write::Thinking(level) => session.append_thinking_level_change(level).map(|_| ()),
    }
}

/// The identity of a persisted session.
fn identity_of(session: &Session) -> Identity {
    Identity {
        id: session.id().to_owned(),
        file: Some(session.path().to_owned()),
    }
}
