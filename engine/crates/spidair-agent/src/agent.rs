//! The [`Agent`] handle: shared state, queues, subscribers and the public API.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use spidair_types::{
    AgentEvent, BoxFuture, CancelToken, Error, Message, Model, Provider, RequestWait, Result, ThinkingLevel, Tool,
    ToolDef, UserMessage, log_line, run_aborted,
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::compaction::{CompactOutcome, Compaction};
use crate::config::{AgentConfig, JobDelivered};
use crate::events::{AgentEvents, Envelope};
use crate::jobs::{JobEntry, JobInfo, JobStatus};
use crate::lazy;
use crate::usage_wait::{self, WaitState};

/// The longest a run waits for its subscribers to handle the events of its last turn before it ends (see
/// [`Agent::settle_events`]).
const SETTLE_WAIT: Duration = Duration::from_secs(2);

/// The `spidair.log` line of a queue event: what the steering and follow-up queues hold after it. Every line starts with
/// `queue:`, so a report's timeline is one grep.
fn log_queues(event: &str, steering: usize, follow_up: usize) {
    log_line(&format!("queue: {event} (steering {steering}, follow-up {follow_up})"));
}

/// Whether the agent still starts runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    No,
    /// The queues were taken for a restart's hand-over: no run starts, and no message is taken, until the agent has stopped
    /// or the hand-over is given up (see [`Agent::take_for_hand_over`]).
    HandingOver,
    /// For good: `shutdown` or `halt`.
    Done,
}

/// The state of a request to end the run after its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopAfterTurn {
    No,
    Asked,
    /// It ended the last run: that task is not finished (see [`Agent::go_on_after_stop`]).
    EndedTheRun,
}

/// A job's result that waits for its session to be opened again.
pub(crate) struct Owed {
    /// The session the job was started in.
    pub(crate) session: Option<String>,
    pub(crate) message: Message,
    /// The user was told that it waits.
    pub(crate) told: bool,
}

/// State behind the agent's lock.
pub(crate) struct State {
    pub(crate) cfg: AgentConfig,
    pub(crate) messages: Vec<Message>,
    steering: VecDeque<Message>,
    /// True while the steering queue holds a message: what a waiting tool call hears (see [`Agent::preempt_flag`]).
    steering_waiting: watch::Sender<bool>,
    /// True while any operator message is queued (a steer, a follow-up or a prompt sent during the run): what a tool
    /// that waits for the operator hears (see [`Agent::input_flag`]).
    input_waiting: watch::Sender<bool>,
    follow_up: VecDeque<Message>,
    /// Notices that join the next request the agent sends anyway, and never cause one (see [`Agent::notice`]).
    riders: Vec<Message>,
    /// The notices of sessions left behind, each with its session: they join that session's next request once it is in place
    /// again (see [`Agent::set_session_id`]).
    left_riders: Vec<(Option<String>, Message)>,
    /// What the user's own commands (`!command`) gave while a run was active: they go in front of the user's next message, or
    /// join the conversation when the run ends (see [`Agent::tell_with_next`]).
    beside: Vec<Message>,
    /// Finished job results waiting for the next batch boundary.
    pub(crate) deliveries: Vec<Message>,
    /// How many callers wait in [`Agent::take_over`]: a run that ends then starts no next one.
    taking: u32,
    /// Results of jobs that another session started (see [`Agent::deliver_owed`]).
    pub(crate) owed: Vec<Owed>,
    /// Cancel token of the running run; `None` when idle.
    run: Option<CancelToken>,
    /// Cancel token of the running tool batch, a child of the run's: Esc cancels it (see [`Agent::interrupt_tools`]) and
    /// the run goes on; `None` when no batch runs.
    pub(crate) tool_batch: Option<CancelToken>,
    subscribers: Vec<Subscriber>,
    pub(crate) jobs: Vec<JobEntry>,
    stop: Stop,
    /// Something came in for a run while [`Agent::compact`] or a [`Held`] had the agent: a run takes the queues when it ends. A
    /// run looks at the queues itself at its end, so this counts for those two only.
    run_wanted: bool,
    /// The usage-limit wait: a pending resume and the episode's counters.
    pub(crate) usage: WaitState,
    /// The model request that waits now for a usage window or a refusal (see [`Agent::request_wait`]).
    pub(crate) request_wait: Option<RequestWait>,
    /// End the run after this turn's tool results, without another model request (see [`Agent::stop_after_turn`]).
    stop_after_turn: StopAfterTurn,
    /// An overflow was compacted and retried, and no response has come since: the next overflow ends the run (see
    /// `turn::overflow_retry`).
    pub(crate) overflow_retried: bool,
    /// Index in `messages` from which the usage of the assistant messages is from the current context: the messages before
    /// it are the ones the last compaction kept (see `StreamRequest::anchor_from`). 0 when nothing was compacted.
    pub(crate) usage_from: usize,
    /// Awaited before a run's first model request (see [`Agent::set_request_barrier`]).
    pub(crate) request_barrier: Option<RequestBarrier>,
    /// The request effort of the session: the level every request sends (`thinking`, `output_config.effort`), so the
    /// cached prefix does not move with the chosen level. The first request fixes it, and so does the first request after
    /// a compaction; `None` until then. The chosen level (`cfg.thinking`) is the user's: a lifecycle hook may map the
    /// level the requests send, and that mapped level is the one stored here.
    pub(crate) request_thinking: Option<ThinkingLevel>,
    /// The level the user chose, while the current model lacks it and `cfg.thinking` is the one it sends instead (see
    /// [`Agent::set_thinking_as`]); `None` when `cfg.thinking` is the choice.
    chosen_thinking: Option<ThinkingLevel>,
    /// Held while a chosen level is being saved (see [`Agent::hold_requests`]).
    pub(crate) level_gate: Arc<tokio::sync::Mutex<()>>,
}

impl State {
    /// Whether no run may start any more (see [`Agent::is_stopped`]).
    fn stopped(&self) -> bool {
        self.stop != Stop::No
    }

    /// Whether the agent has stopped for good (`shutdown` or `halt`).
    pub(crate) fn shut_down(&self) -> bool {
        self.stop == Stop::Done
    }

    /// Sends `event` to every subscriber, dropping closed ones.
    pub(crate) fn emit(&mut self, event: &AgentEvent) {
        self.subscribers
            .retain(|sub| sub.tx.send(Envelope::Event(event.clone())).is_ok());
    }

    /// Emits `message_start` / `message_end` for a complete message and appends it.
    pub(crate) fn add_message(&mut self, message: Message) {
        self.emit(&AgentEvent::MessageStart {
            message: Box::new(message.clone()),
        });
        self.emit(&AgentEvent::MessageEnd {
            message: Box::new(message.clone()),
        });
        self.messages.push(message);
    }

    /// Tells the hooks that the work on a user prompt begins.
    fn run_start(&self) {
        self.cfg.lifecycle_hooks.iter().for_each(|hook| hook.run_start());
    }

    /// Empties both queues: the texts of the user's messages, steering and follow-up apart, and the other messages.
    fn take_queues(&mut self) -> ((Vec<String>, Vec<String>), Vec<Message>) {
        let mut hidden = Vec::new();
        let mut texts = |queue: &mut VecDeque<Message>| {
            let mut texts = Vec::new();
            for message in queue.drain(..) {
                match message {
                    Message::User(u) => texts.push(u.content.text()),
                    other => hidden.push(other),
                }
            }
            texts
        };
        let texts = (texts(&mut self.steering), texts(&mut self.follow_up));
        (texts, hidden)
    }

    /// Keeps `message` for the next turn that happens anyway.
    pub(crate) fn add_rider(&mut self, message: Message) {
        self.riders.push(message);
    }

    /// Writes the job results that wait into the conversation, at a stop: no turn will take them. The job hook hears of
    /// each, as it does when a turn takes one: a result the session has is not delivered again at the next start.
    fn write_deliveries(&mut self) {
        for message in std::mem::take(&mut self.deliveries) {
            let job = crate::jobs::job_result_id(&message).map(str::to_owned);
            self.add_message(message);
            if let (Some(hook), Some(job)) = (&self.cfg.job_delivered, job) {
                hook(&job);
            }
        }
    }

    /// Writes what waited for the user's next message into the conversation: the run is over and no message took it.
    fn write_beside(&mut self) {
        for message in std::mem::take(&mut self.beside) {
            self.add_message(message);
        }
    }

    /// `next`, with what waits for the user's next message in front when `next` holds one.
    fn with_beside(&mut self, next: Vec<Message>) -> Vec<Message> {
        if !next.iter().any(|m| matches!(m, Message::User(_))) {
            return next;
        }
        let mut all = std::mem::take(&mut self.beside);
        all.extend(next);
        all
    }

    /// Steering messages and job results to add before the next request.
    pub(crate) fn take_steering(&mut self) -> Vec<Message> {
        let queued = !self.steering.is_empty();
        let steering = self.steering.drain(..).collect();
        let steering = lazy::announced(&self.cfg, steering);
        let mut next = self.with_beside(steering);
        if queued {
            self.emit_queues();
        }
        next.append(&mut self.deliveries);
        next.append(&mut self.riders);
        next
    }

    /// Queues a steer (see [`Agent::steer`]). Queued follow-ups are moved to the steering queue first: the queue is
    /// delivered in the order it was typed (steering before follow-ups), so a steer must not overtake a follow-up typed
    /// before it.
    pub(crate) fn queue_steer(&mut self, message: Message) {
        usage_wait::on_input(self);
        let earlier = std::mem::take(&mut self.follow_up);
        self.steering.extend(earlier);
        self.steering.push_back(message);
        log_queues("steer queued", self.steering.len(), self.follow_up.len());
        self.emit_queues();
    }

    /// Tells subscribers what is queued (Pi's `queue_update`): the texts of both queues, in queue order. Only user
    /// messages have text here. Also sets the steering-waiting flag of the running tool calls.
    pub(crate) fn emit_queues(&mut self) {
        self.steering_waiting.send_replace(!self.steering.is_empty());
        self.input_waiting
            .send_replace(!self.steering.is_empty() || !self.follow_up.is_empty());
        let texts = |queue: &VecDeque<Message>| -> Vec<String> {
            queue
                .iter()
                .filter_map(|m| match m {
                    Message::User(u) => Some(u.content.text()),
                    _ => None,
                })
                .collect()
        };
        let event = AgentEvent::QueueUpdate {
            steering: texts(&self.steering),
            follow_up: texts(&self.follow_up),
        };
        self.emit(&event);
    }
}

/// A live subscription: its channel, and whether its consumer applies extension effects (see
/// [`Agent::subscribe_effects`]).
struct Subscriber {
    tx: mpsc::UnboundedSender<Envelope>,
    effects: bool,
}

impl Subscriber {
    /// Queues a barrier behind the events already sent; its receiver completes when the subscriber pulls it. `None`
    /// when the subscriber was dropped.
    fn barrier(&self) -> Option<oneshot::Receiver<()>> {
        let (ack, acked) = oneshot::channel();
        self.tx.send(Envelope::Barrier(ack)).ok().map(|()| acked)
    }
}

pub(crate) struct Inner {
    state: Mutex<State>,
    /// True while a run is active.
    busy: watch::Sender<bool>,
}

/// What a run awaits before its first model request (see [`Agent::set_request_barrier`]).
pub type RequestBarrier = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// Counts one caller of [`Agent::take_over`] while it waits, also when its future is dropped.
struct Taking<'a>(&'a Agent);

impl<'a> Taking<'a> {
    fn new(agent: &'a Agent) -> Self {
        agent.lock().taking += 1;
        Self(agent)
    }
}

impl Drop for Taking<'_> {
    fn drop(&mut self) {
        self.0.lock().taking -= 1;
    }
}

/// The agent, kept idle while its conversation is replaced (see [`Agent::take_over`]). Dropped, it goes on: with the results
/// the conversation now in place is owed, and with what asked for a run meanwhile.
#[must_use = "the agent is only kept idle while this is held"]
pub struct Held(Option<Agent>);

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(agent) = self.0.take() {
            agent.with(|st| Self::let_go(&agent, st));
        }
    }
}

impl Held {
    /// Compacts the conversation from a take-over without letting the agent go in between: the compaction keeps the
    /// agent busy, a message queued or a job result that comes in keeps its wish, and the agent is released when the
    /// compaction ends, as dropping the `Held` would, so the wish starts a run after it.
    pub async fn compact(mut self) -> Result<CompactOutcome> {
        let Some(agent) = self.0.as_ref() else {
            return Err(Error::Session("the agent is no longer held".to_owned()));
        };
        let agent = agent.clone();
        let taken = agent.with(|st| {
            let compaction = st
                .cfg
                .compaction
                .clone()
                .ok_or_else(|| Error::Config("compaction is not configured".to_owned()));
            match compaction {
                Ok(compaction) => {
                    // The held agent is busy; the compaction's run token is the one `abort` cancels.
                    let cancel = CancelToken::new();
                    st.run = Some(cancel.clone());
                    agent.inner.busy.send_replace(true);
                    Ok((compaction, cancel))
                }
                Err(e) => Err(e),
            }
        });
        let result = match taken {
            Ok((compaction, cancel)) => agent.run_compaction(compaction.as_ref(), cancel).await,
            Err(refused) => Err(refused),
        };
        if let Some(agent) = self.0.take() {
            agent.with(|st| Self::let_go(&agent, st));
        }
        result
    }

    /// Releases what the `Held` kept: reports owed to this conversation, notices, and the run asked for meanwhile.
    fn let_go(agent: &Agent, st: &mut State) {
        agent.deliver_owed_in(st);
        crate::jobs::tell_owed(st);
        agent.release(st);
    }
}

/// Starts a task of the agent's. The race tests run it on shuttle's executor (see `agent/race.rs`).
pub(crate) fn spawn(task: impl Future<Output = ()> + Send + 'static) {
    #[cfg(test)]
    if spidair_testkit::race::exploring() {
        spidair_testkit::race::spawn(task);
        return;
    }
    tokio::spawn(task);
}

/// An in-process agent: a cheap, `Send + Sync` handle; clones share one conversation.
#[derive(Clone)]
pub struct Agent {
    inner: Arc<Inner>,
}

impl Agent {
    /// A new idle agent with no messages.
    pub fn new(cfg: AgentConfig) -> Self {
        let state = State {
            cfg,
            messages: Vec::new(),
            steering: VecDeque::new(),
            riders: Vec::new(),
            beside: Vec::new(),
            left_riders: Vec::new(),
            steering_waiting: watch::Sender::new(false),
            input_waiting: watch::Sender::new(false),
            follow_up: VecDeque::new(),
            deliveries: Vec::new(),
            taking: 0,
            owed: Vec::new(),
            run: None,
            tool_batch: None,
            subscribers: Vec::new(),
            jobs: Vec::new(),
            stop: Stop::No,
            run_wanted: false,
            usage: WaitState::default(),
            request_wait: None,
            stop_after_turn: StopAfterTurn::No,
            overflow_retried: false,
            usage_from: 0,
            request_barrier: None,
            request_thinking: None,
            chosen_thinking: None,
            level_gate: Arc::default(),
        };
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                busy: watch::Sender::new(false),
            }),
        }
    }

    pub(crate) fn from_weak(weak: &Weak<Inner>) -> Option<Self> {
        weak.upgrade().map(|inner| Self { inner })
    }

    pub(crate) fn downgrade(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.inner.state);
        self.inner.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on the locked state.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.lock())
    }

    /// A subscription to every event from now on (each subscriber gets all events). Keep polling it while the agent
    /// runs: compaction waits for every live subscriber to pull the events emitted before it (see [`crate::events`]).
    pub fn subscribe(&self) -> AgentEvents {
        self.subscribe_with(false)
    }

    /// A subscription for the consumer that applies the extensions' effects (the ext host's `on_agent_event`, then
    /// `apply`). Unlike [`Agent::subscribe`], the run waits for this consumer to handle a turn's events before it
    /// decides the run is over (see [`Agent::settle_events`]), so a steer an extension queues at `turn_end` joins the
    /// run's next request. Keep polling it, as with any subscription.
    pub fn subscribe_effects(&self) -> AgentEvents {
        self.subscribe_with(true)
    }

    fn subscribe_with(&self, effects: bool) -> AgentEvents {
        let (tx, rx) = mpsc::unbounded_channel();
        self.lock().subscribers.push(Subscriber { tx, effects });
        AgentEvents::new(rx)
    }

    /// Waits until every live subscriber has pulled the events emitted so far. The barriers are queued under the
    /// lock, so they follow exactly the events emitted before this call; the lock is released before the wait.
    /// Subscribers dropped meanwhile are skipped. A host that saves its session through a subscriber calls this
    /// before it hands the session file over.
    pub async fn flush_subscribers(&self) {
        self.flush_where(|_| true).await;
    }

    /// Waits at most `wait` for [`Agent::flush_subscribers`]; true when every live subscriber pulled the events in time.
    pub async fn flush_subscribers_within(&self, wait: Duration) -> bool {
        tokio::time::timeout(wait, self.flush_subscribers()).await.is_ok()
    }

    /// [`Agent::flush_subscribers`] for the subscribers `wanted` selects; the others are left alone.
    async fn flush_where(&self, wanted: impl Fn(&Subscriber) -> bool) {
        let acks: Vec<oneshot::Receiver<()>> = self.with(|st| {
            st.subscribers.retain(|sub| !sub.tx.is_closed());
            st.subscribers
                .iter()
                .filter(|sub| wanted(sub))
                .filter_map(Subscriber::barrier)
                .collect()
        });
        for ack in acks {
            // A subscriber dropped after queuing its barrier drops the ack sender: nothing is left to wait for.
            let _ = ack.await;
        }
    }

    /// Logs `text` to `spidair.log` and shows it to the user through [`AgentConfig::notify`].
    fn report(&self, text: &str) {
        log_line(text);
        if let Some(notify) = self.with(|st| st.cfg.notify.clone()) {
            notify(text);
        }
    }

    /// Waits until every effects subscriber ([`Agent::subscribe_effects`]) has pulled the events emitted so far, at
    /// most [`SETTLE_WAIT`]. A consumer pulls an event only after it has handled it, so an extension's steer queued at
    /// `turn_end` is in the queue when this returns; the run's decision then sees it. Returns at once when the run is
    /// cancelled. A consumer that does not keep up is logged and no longer holds the run.
    pub(crate) async fn settle_events(&self, cancel: &CancelToken) {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {}
            waited = tokio::time::timeout(SETTLE_WAIT, self.flush_where(|sub| sub.effects)) => {
                if waited.is_err() {
                    log_line(&format!(
                        "the subscribers did not handle the turn's events within {} s; the run goes on",
                        SETTLE_WAIT.as_secs()
                    ));
                }
            }
        }
    }

    /// Flushes the subscribers, then returns the conversation to compact. `Err(Aborted)` when the run is cancelled
    /// first or meanwhile, so no compaction starts on a cancelled run.
    async fn settled_messages(&self, cancel: &CancelToken) -> Result<Vec<Message>> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Error::Aborted),
            () = self.flush_subscribers() => {}
        }
        if cancel.is_cancelled() {
            return Err(Error::Aborted);
        }
        Ok(self.messages())
    }

    /// The preemption flag of the running tool calls: set while a steer waits in the queue, so a tool that can wait (a
    /// foreground bash command, `job wait`, a synchronous subagent) hands control back and the agent can answer. A
    /// steer is queued while a run is active; the queue is drained at the next batch boundary.
    pub(crate) fn preempt_flag(&self) -> watch::Receiver<bool> {
        self.lock().steering_waiting.subscribe()
    }

    /// The input flag of the running tool calls: set while any operator message is queued, a steer or a follow-up or a
    /// prompt sent during the run. A tool that waits for the operator (an MCP sign-in) hands control back on it.
    pub(crate) fn input_flag(&self) -> watch::Receiver<bool> {
        self.lock().input_waiting.subscribe()
    }

    /// Starts a run with `message` and returns when the agent is idle again (see [`Agent::start`]).
    pub async fn prompt(&self, message: impl Into<Message>) {
        self.start(message);
        self.wait_idle().await;
    }

    /// Sends `message`: when idle, starts a run whose first message is `message` (queued steering joins it); when
    /// busy, queues it as a follow-up.
    ///
    /// A user prompt that names a dormant tool bundle (see [`crate::lazy`]) also gets the hidden announcement of the
    /// tools it loaded, when it is delivered.
    ///
    /// Returns `false` when the agent is stopping (see [`Agent::is_stopped`]) and did not take the message: whoever holds the
    /// user's words says so.
    pub fn start(&self, message: impl Into<Message>) -> bool {
        let message = message.into();
        if let Message::User(user) = &message
            && self.check_prompt(&user.content.text()).is_err()
        {
            return true;
        }
        self.start_checked(message, |_| {})
    }

    /// Asks the lifecycle hooks about the prompt `text`; a refusal is reported and returned. Runs without the lock: a hook
    /// may take a while.
    ///
    /// # Errors
    /// The reason of the hook that refused.
    pub fn check_prompt(&self, text: &str) -> std::result::Result<(), String> {
        let hooks = self.with(|st| st.cfg.lifecycle_hooks.clone());
        let checked = hooks.iter().try_for_each(|hook| hook.prompt_submit(text));
        if let Err(reason) = &checked {
            self.report(&format!("prompt refused by a hook: {reason}"));
        }
        checked
    }

    /// [`Agent::start`] for a message [`Agent::check_prompt`] has passed. `accepted` is told, before the run's first event,
    /// whether a run starts with it (`true`) or it was queued behind one (`false`). It runs under the agent's lock, so it
    /// must not call the agent. Returns whether the message was taken, as [`Agent::start`] does.
    pub fn start_checked(&self, message: impl Into<Message>, accepted: impl FnOnce(bool)) -> bool {
        let message = message.into();
        let mut st = self.lock();
        let held = st.taking > 0;
        accepted(st.run.is_none() && !held);
        if st.stopped() {
            return false;
        }
        usage_wait::on_input(&mut st);
        if st.run.is_some() || held {
            st.follow_up.push_back(message);
            st.run_wanted = true;
            log_queues("follow-up queued", st.steering.len(), st.follow_up.len());
            st.emit_queues();
        } else {
            self.start_run(&mut st, vec![message]);
        }
        true
    }

    /// Queues `message` for the next request after the current tool batch (Pi's `steer`). Only queues: it never
    /// starts a run. A run started later drains the queue at its start. A message that must be answered goes through
    /// [`Agent::steer_or_start`]: asking [`Agent::is_idle`] first leaves it on an idle agent when the run ends in between.
    pub fn steer(&self, message: impl Into<Message>) {
        let message = message.into();
        if self.allowed(&message) {
            self.lock().queue_steer(message);
        }
    }

    /// Whether the hooks let `message` through: only what the user (or an extension in their name) wrote is asked about.
    fn allowed(&self, message: &Message) -> bool {
        !matches!(message, Message::User(user) if self.check_prompt(&user.content.text()).is_err())
    }

    /// Sends `message` as a steer while a run is active, else starts a run with it (as [`Agent::start`] does). The check
    /// and the queueing share one lock: a run that ends meanwhile cannot leave the message queued with nothing to drain
    /// it, which is what a steer sent to an idle agent would do (see [`Agent::steer`]). Returns whether the message was taken,
    /// as [`Agent::start`] does.
    pub fn steer_or_start(&self, message: impl Into<Message>) -> bool {
        let message = message.into();
        // Refused, it is answered for, as `start` answers: reported, and not handed back.
        if !self.allowed(&message) {
            return true;
        }
        let mut st = self.lock();
        if st.stopped() {
            return false;
        }
        if st.run.is_some() || st.taking > 0 {
            st.run_wanted = true;
            st.queue_steer(message);
            true
        } else {
            drop(st);
            self.start_checked(message, |_| {})
        }
    }

    /// Adds `message` to the next request the agent sends anyway: the next turn of the active run, else the next run's
    /// first request. Unlike [`Agent::steer`] it never makes a run take another turn, so a notice costs no request of
    /// its own (the engine's prompt-cache bust notice). It is for the session in place: when another one is opened first, it
    /// waits until this one is back.
    pub fn notice(&self, message: impl Into<Message>) {
        self.lock().riders.push(message.into());
    }

    /// Tells the agent `message` without a turn of its own (`Effect::SystemNotice`). Idle, it joins the conversation now:
    /// its events are emitted and it is saved like any message. While a run is active it waits in the riders, for that
    /// run's next request (see [`Agent::notice`]). Queued steering and follow-ups are left alone, so `dequeue` cannot take
    /// it back.
    pub fn tell(&self, message: impl Into<Message>) {
        let mut st = self.lock();
        if st.run.is_some() {
            st.riders.push(message.into());
        } else {
            st.add_message(message.into());
        }
    }

    /// Adds `message` to the conversation for the user's next message to go with, and never starts or lengthens a run: what a
    /// command the user ran themselves gave (`!command`). Idle, it joins now, as [`Agent::tell`] does. While a run is active it
    /// waits, so the model does not read it in the middle of its work: it goes in front of the next message the user sends
    /// into that run, else it joins when the run ends (Pi's `_flushPendingBashMessages`). Only ever at the end of the
    /// conversation, so the cached prefix stays.
    pub fn tell_with_next(&self, message: impl Into<Message>) {
        let mut st = self.lock();
        if st.run.is_some() {
            st.beside.push(message.into());
        } else {
            st.add_message(message.into());
        }
    }

    /// Queues `message` for when the agent would stop (Pi's `followUp`). Only queues: it never starts a run. A
    /// queued follow-up waits for the next run when the agent is idle.
    pub fn follow_up(&self, message: impl Into<Message>) {
        let message = message.into();
        if !self.allowed(&message) {
            return;
        }
        let mut st = self.lock();
        usage_wait::on_input(&mut st);
        st.follow_up.push_back(message);
        log_queues("follow-up queued", st.steering.len(), st.follow_up.len());
        st.emit_queues();
    }

    /// Delivers a job result: at the next batch boundary of the active run, else in a new run; after shutdown it
    /// is only recorded.
    pub(crate) fn start_or_deliver(&self, st: &mut State, message: Message) {
        if st.shut_down() {
            st.add_message(message);
        } else if st.run.is_some() || st.stopped() || st.taking > 0 {
            st.run_wanted = true;
            st.deliveries.push(message);
        } else {
            self.start_run(st, vec![message]);
        }
    }

    /// The tools a request declares, in its order.
    pub(crate) fn declared_tools(&self, cfg: &AgentConfig) -> Vec<ToolDef> {
        let mut tools: Vec<ToolDef> = cfg.tools.iter().map(|t| t.definition()).collect();
        if cfg.job_tool {
            tools.push(crate::jobs::JobTool(self.downgrade()).definition());
        }
        tools.extend(lazy::declared(cfg).iter().map(|t| t.definition()));
        tools
    }

    /// The tools the next request would declare (see `spidair_provider::request_settings`).
    pub fn next_request_tools(&self) -> Vec<ToolDef> {
        let cfg = self.config();
        self.declared_tools(&cfg)
    }

    /// Delivers the results that jobs of the session now in place brought while another session was open. A host calls it
    /// once a switch is complete (the conversation is the session's), so the run it starts has the right messages.
    pub fn deliver_owed(&self) {
        self.deliver_owed_in(&mut self.lock());
    }

    fn deliver_owed_in(&self, st: &mut State) {
        for message in Self::take_owed_in(st) {
            self.start_or_deliver(st, message);
        }
    }

    /// Takes the results [`Agent::deliver_owed`] would deliver, for a host that asks before a run starts with them. It hands
    /// each back: with [`Agent::deliver`], or as a [`Agent::notice`] when no run may start for it.
    pub fn take_owed(&self) -> Vec<Message> {
        Self::take_owed_in(&mut self.lock())
    }

    fn take_owed_in(st: &mut State) -> Vec<Message> {
        let owed = std::mem::take(&mut st.owed);
        let (now, later) = owed.into_iter().partition::<Vec<_>, _>(|owed| {
            owed.session == st.cfg.session_id || crate::jobs::belongs_to(&owed.message, &st.messages)
        });
        st.owed = later;
        now.into_iter().map(|owed| owed.message).collect()
    }

    /// Ends what runs, as [`Agent::abort`] does, and keeps the agent idle until the returned [`Held`] is dropped, so a host can
    /// put another conversation in its place: a run that started in between would carry the messages of one session into the
    /// other. What comes in meanwhile waits, and a prompt or a job's result starts a run then. Must not be called, nor
    /// [`Agent::compact`] or [`Agent::wait_idle`], by who holds it.
    pub async fn take_over(&self) -> Held {
        // Counted while this waits: what is queued, or a job that ends meanwhile, would else start a run in the
        // conversation that is about to be left, and be waited for to its end.
        let _waits = Taking::new(self);
        while !self.take_or_cancel() {
            self.wait_idle().await;
        }
        Held(Some(self.clone()))
    }

    /// Makes the idle agent busy and says so; a run that is active is cancelled instead.
    fn take_or_cancel(&self) -> bool {
        let mut st = self.lock();
        if let Some(run) = &st.run {
            run.cancel();
            return false;
        }
        st.run = Some(CancelToken::new());
        self.inner.busy.send_replace(true);
        true
    }

    pub(crate) fn start_run(&self, st: &mut State, initial: Vec<Message>) {
        if st.stopped() {
            return;
        }
        let mut initial = lazy::announced(&st.cfg, initial);
        if st.stop_after_turn == StopAfterTurn::EndedTheRun {
            st.stop_after_turn = StopAfterTurn::No;
        }
        initial.append(&mut st.take_steering());
        if initial.iter().any(|m| matches!(m, Message::User(_))) {
            st.run_start();
        }
        let cancel = CancelToken::new();
        st.run = Some(cancel.clone());
        self.inner.busy.send_replace(true);
        spawn(crate::turn::run(self.clone(), initial, cancel));
    }

    /// The messages for the next turn once the model stopped (steering, job results, else one follow-up); `None`
    /// ends the run (`agent_end`, idle) atomically, so nothing queued is left behind. An aborted run ends here and takes
    /// nothing: the queued messages stay queued (see [`Agent::abort`]).
    pub(crate) fn next_or_finish(&self, added: &[Message], cancel: &CancelToken) -> Option<Vec<Message>> {
        let mut st = self.lock();
        if cancel.is_cancelled() {
            self.end_run(&mut st, added);
            return None;
        }
        if let Some(next) = Self::take_next_batch(&mut st) {
            Some(next)
        } else {
            self.end_run(&mut st, added);
            None
        }
    }

    /// The messages of the next turn: the steering queue with waiting job results and notices, else the first
    /// follow-up. `None` when no turn would start (a notice alone starts none); a notice is left in the riders then.
    fn take_next_batch(st: &mut State) -> Option<Vec<Message>> {
        // Riders wait for a turn that happens anyway: alone they end the run and stay queued.
        let riders = std::mem::take(&mut st.riders);
        let steering_waiting = st.steering.len();
        let mut next = st.take_steering();
        if next.is_empty()
            && let Some(message) = st.follow_up.pop_front()
        {
            st.emit_queues();
            log_queues("follow-up delivered at run end", st.steering.len(), st.follow_up.len());
            st.run_start();
            let message = lazy::announced(&st.cfg, vec![message]);
            next = st.with_beside(message);
        } else if steering_waiting > 0 && !next.is_empty() {
            log_queues("steer delivered at run end", st.steering.len(), st.follow_up.len());
        }
        if next.is_empty() || st.stopped() {
            st.riders = riders;
            return None;
        }
        next.extend(riders);
        Some(next)
    }

    /// Puts messages from another engine's queues (a restart's hand-over) back at the front of the steering and
    /// follow-up queues, in their order, without starting a run. Tells subscribers what is queued now.
    pub fn requeue(&self, steering: Vec<Message>, follow_up: Vec<Message>) {
        if steering.is_empty() && follow_up.is_empty() {
            return;
        }
        let mut st = self.lock();
        log_queues("carried over a restart", steering.len(), follow_up.len());
        for message in steering.into_iter().rev() {
            st.steering.push_front(message);
        }
        for message in follow_up.into_iter().rev() {
            st.follow_up.push_front(message);
        }
        st.emit_queues();
    }

    /// Takes the queued steering and follow-up messages out of the queues, in their order (`steering`, `follow_up`),
    /// as a restart hand-over carries them to the new engine, and tells subscribers what is queued now. In the same step the
    /// agent stops taking messages ([`Agent::is_stopped`]): one that came in after this and before [`Agent::halt`] would be
    /// in neither engine. A hand-over that is given up ends that with [`Agent::keep_running`].
    pub fn take_for_hand_over(&self) -> (Vec<Message>, Vec<Message>) {
        let mut st = self.lock();
        st.stop = Stop::HandingOver;
        let steering: Vec<Message> = st.steering.drain(..).collect();
        let follow_up: Vec<Message> = st.follow_up.drain(..).collect();
        if !steering.is_empty() || !follow_up.is_empty() {
            log_queues("taken for a restart", steering.len(), follow_up.len());
            st.emit_queues();
        }
        (steering, follow_up)
    }

    /// The hand-over is given up: the agent takes messages again, and the ones taken for it go back to the queues.
    pub fn keep_running(&self, steering: Vec<Message>, follow_up: Vec<Message>) {
        self.with(|st| {
            if st.stop == Stop::HandingOver {
                st.stop = Stop::No;
            }
        });
        self.requeue(steering, follow_up);
    }

    /// Asks for a run with what is queued: it starts now when the agent is idle, else when the run or the compaction that has
    /// the agent ends. [`Agent::abort`] takes the wish back.
    pub fn want_run(&self) {
        let mut st = self.lock();
        if st.run.is_some() || st.taking > 0 {
            st.run_wanted = true;
        } else {
            self.start_queued_in(&mut st);
        }
    }

    /// Starts a run from the queued messages when idle, as the turn loop would take them: the steering queue with
    /// waiting job results and notices, else the first follow-up. A notice alone starts no run. Returns whether a
    /// run started.
    pub fn start_queued(&self) -> bool {
        let mut st = self.lock();
        self.start_queued_in(&mut st)
    }

    /// [`Agent::start_queued`] under the state lock, for the turn loop's error end.
    pub(crate) fn start_queued_in(&self, st: &mut State) -> bool {
        if st.run.is_some() || st.stopped() || st.taking > 0 {
            return false;
        }
        let Some(initial) = Self::take_next_batch(st) else {
            return false;
        };
        self.start_run(st, initial);
        true
    }

    /// Marks the agent idle, then emits `agent_end` and `agent_settled`. All of it happens under the state lock, so a
    /// subscriber that receives `agent_end` finds [`Agent::is_idle`] true, and nothing starts between the two events.
    pub(crate) fn end_run(&self, st: &mut State, added: &[Message]) {
        st.run = None;
        // A wish that came in while a take-over holds the agent waits for the drop of its [`Held`].
        if st.taking == 0 {
            st.run_wanted = false;
        }
        // Asked of this run only: a run that failed or was aborted would leave it to stop the next task half-way.
        if st.stop_after_turn == StopAfterTurn::Asked {
            st.stop_after_turn = StopAfterTurn::No;
        }
        st.write_beside();
        self.inner.busy.send_replace(false);
        st.emit(&AgentEvent::AgentEnd {
            messages: added.to_vec(),
        });
        st.emit(&AgentEvent::AgentSettled {
            aborted: run_aborted(added),
        });
    }

    /// Ends the run after the turn whose tool batch is running: the batch's results are recorded and the run ends
    /// with `agent_end`, without another model request. The `restart_engine` tool sets it, so the hand-over cannot
    /// kill a request in flight (a paid call whose answer would be thrown away).
    pub fn stop_after_turn(&self) {
        self.lock().stop_after_turn = StopAfterTurn::Asked;
    }

    /// Takes the stop-after-turn request, clearing it: true once, at the end of the turn's tool batch.
    pub(crate) fn take_stop_after_turn(&self) -> bool {
        let mut st = self.lock();
        let asked = st.stop_after_turn == StopAfterTurn::Asked;
        if asked {
            st.stop_after_turn = StopAfterTurn::EndedTheRun;
        }
        asked
    }

    /// What [`Agent::stop_after_turn`] was asked for does not happen: the request is taken back, and a run it ended goes on
    /// with `why` for the model. Queued messages start a run as well; with neither, the agent stays idle.
    pub fn go_on_after_stop(&self, why: Message) {
        let mut st = self.lock();
        if std::mem::replace(&mut st.stop_after_turn, StopAfterTurn::No) == StopAfterTurn::EndedTheRun {
            st.deliveries.push(why);
        }
        self.start_queued_in(&mut st);
    }

    /// Whether the agent has stopped for good (`shutdown` or `halt`), or is about to for a restart
    /// ([`Agent::take_for_hand_over`]): no run starts from here on, so a message sent now is not sent.
    pub fn is_stopped(&self) -> bool {
        self.lock().stopped()
    }

    /// Stops the turn loop for good: no run starts afterwards, queued messages are dropped and the active run is aborted.
    /// Running jobs are left to the caller.
    fn stop_loop(st: &mut State) {
        st.stop = Stop::Done;
        st.steering.clear();
        st.riders.clear();
        st.steering_waiting.send_replace(false);
        st.input_waiting.send_replace(false);
        st.follow_up.clear();
        usage_wait::drop_pending(st);
        if let Some(run) = &st.run {
            run.cancel();
        }
    }

    /// Stops the agent before the engine hands over to another build of itself (a restart), and returns once nothing of
    /// this agent is left running: no run starts from here on (so no job result, queued message or typed prompt starts a
    /// turn), the active run is aborted and has ended, every running job is cancelled and recorded as cancelled, and each
    /// cancelled job's tool has stopped (its process too). Each wait is bounded by `grace`; the caller hands over either way.
    pub async fn halt(&self, grace: Duration) {
        {
            let mut st = self.lock();
            Self::stop_loop(&mut st);
            st.write_deliveries();
            crate::jobs::cancel_all(self, &mut st, "job cancelled: the engine restarts");
        }
        let deadline = tokio::time::Instant::now() + grace;
        let _ = tokio::time::timeout_at(deadline, self.wait_idle()).await;
        // Read now, not with the cancel: a call of the run that has just ended may have gone to the background meanwhile
        // (`jobs::register` cancels its job at once).
        let ended: Vec<watch::Receiver<bool>> = self.with(|st| st.jobs.iter().map(|j| j.ended.clone()).collect());
        for mut ended in ended {
            let _ = tokio::time::timeout_at(deadline, ended.wait_for(|ended| *ended)).await;
        }
    }

    /// Aborts the active run: the streaming response ends with stop reason `aborted`, running tools get their
    /// cancel token cancelled. Queued messages stay queued (an aborted run does not take them into another turn; the
    /// UI sends them as the next run, see the host's abort); background jobs keep running.
    pub fn abort(&self) {
        let mut st = self.lock();
        st.run_wanted = false;
        if let Some(run) = &st.run {
            run.cancel();
        }
    }

    /// The wait of the active run's model request: a usage window that is used up, or a refusal that may pass. `None`
    /// while no request waits. [`Agent::abort`] ends it.
    pub fn request_wait(&self) -> Option<RequestWait> {
        self.lock().request_wait.clone()
    }

    /// Interrupts the running tool calls without aborting the run (the operator's Esc): each waiting call returns (a
    /// `job wait` or a foreground command says it was interrupted by the operator, and its job keeps running), and the
    /// turn goes on with those results. A call that ignores its cancel is cut loose as an abort is (see `turn`). Nothing
    /// happens when no tool batch runs.
    pub fn interrupt_tools(&self) {
        if let Some(batch) = &self.lock().tool_batch {
            batch.cancel();
        }
    }

    /// Returns when no run is active and its `agent_end` has been emitted. A run that starts immediately from the
    /// end of another (the queued messages of a failed run) is waited for too.
    pub async fn wait_idle(&self) {
        let mut rx = self.inner.busy.subscribe();
        loop {
            let _ = rx.wait_for(|busy| !*busy).await;
            // `end_run` holds the lock until `agent_end` is out: taking it here orders this check after that, and
            // sees a run started under the same lock as the end.
            if self.lock().run.is_none() {
                return;
            }
        }
    }

    /// True when no run is active. Set before `agent_end` is emitted: a subscriber that receives `agent_end` sees
    /// `true`.
    pub fn is_idle(&self) -> bool {
        !*self.inner.busy.borrow()
    }

    /// True while the session will go on without the operator: a run is active, a background job runs (its result
    /// starts a run), or a usage-limit resume waits. Queued messages of an idle agent do not count: they wait for the
    /// operator.
    pub fn work_pending(&self) -> bool {
        let st = self.lock();
        // A job of another session starts nothing here: its result waits for that session.
        let brings_a_run = |job| crate::jobs::reports_here(&st, job);
        st.run.is_some() || st.usage.resume_expected() || st.jobs.iter().any(brings_a_run)
    }

    /// Esc: aborts the run and, once it has ended, sends the queued messages (steering, then follow-ups) as the message of
    /// a new run. Returns false when the run did not end within `within`: nothing is sent and the queued messages stay
    /// queued. `build` makes the message from the joined texts.
    pub async fn abort_and_send_queued(&self, within: Duration, build: impl FnOnce(String) -> UserMessage) -> bool {
        self.abort();
        if tokio::time::timeout(within, self.wait_idle()).await.is_err() {
            return false;
        }
        self.send_queued(build)
    }

    /// Sends the queued user messages as one message of a new run, when no run is active. The queues are emptied in the
    /// same step that starts the run, so a message is never dropped. False when a run is active or the agent is shut down.
    fn send_queued(&self, build: impl FnOnce(String) -> UserMessage) -> bool {
        let mut st = self.lock();
        if st.run.is_some() || st.stopped() {
            return false;
        }
        let (texts, hidden) = st.take_queues();
        let texts: Vec<String> = texts.0.into_iter().chain(texts.1).collect();
        if texts.is_empty() {
            st.riders.extend(hidden);
            st.emit_queues();
            return true;
        }
        st.emit_queues();
        let mut run: Vec<Message> = vec![build(texts.join("\n\n")).into()];
        // A bundle's notice or a skill's text that waited with them goes with them.
        run.extend(hidden);
        self.start_run(&mut st, run);
        true
    }

    /// Drops the queued steering and follow-up messages and returns their texts, in queue order (Pi's `clearQueue`).
    /// The hidden messages that waited with them (a bundle's notice, a skill's text) join the next turn: the bundle counts
    /// as announced, so nothing would say it again.
    pub fn clear_queues(&self) -> (Vec<String>, Vec<String>) {
        let mut st = self.lock();
        let queued = !st.steering.is_empty() || !st.follow_up.is_empty();
        let (texts, hidden) = st.take_queues();
        st.riders.extend(hidden);
        if queued {
            st.emit_queues();
        }
        texts
    }

    /// Takes back the queued user messages whose text is one of `texts`: the steering, the follow-ups and the riders of the
    /// active run. For a message an extension sent for a state that has ended since (away's prompts after the operator is
    /// back). Returns how many were taken back; a message already delivered is not in any queue and is not touched.
    pub fn withdraw(&self, texts: &[String]) -> usize {
        let mut st = self.lock();
        let withdrawn = |m: &Message| matches!(m, Message::User(u) if texts.contains(&u.content.text()));
        let queued = st.steering.len() + st.follow_up.len() + st.riders.len();
        st.steering.retain(|m| !withdrawn(m));
        st.follow_up.retain(|m| !withdrawn(m));
        st.riders.retain(|m| !withdrawn(m));
        st.left_riders.retain(|(_, m)| !withdrawn(m));
        let left = st.steering.len() + st.follow_up.len() + st.riders.len();
        st.emit_queues();
        queued - left
    }

    /// The conversation so far.
    pub fn messages(&self) -> Vec<Message> {
        self.lock().messages.clone()
    }

    /// What `read` makes of the conversation so far, read under the lock: for a question that needs no copy of it.
    pub fn read_messages<R>(&self, read: impl FnOnce(&[Message]) -> R) -> R {
        read(&self.lock().messages)
    }

    /// The `details` of the newest tool result of `tool`, with the id of the call that produced it: read and cloned
    /// under the lock, so a caller that only wants that one value (the UI's 1 s feed) copies a piece instead of the
    /// whole conversation.
    ///
    /// `None` when the conversation holds no result of that tool; `Some((_, None))` when the newest one carries no
    /// details (an error, or a tool that sends none). Only the newest result is looked at: an older one is never
    /// returned in its place.
    pub fn last_tool_details(&self, tool: &str) -> Option<(String, Option<serde_json::Value>)> {
        let st = self.lock();
        let result = st.messages.iter().rev().find_map(|m| match m {
            Message::ToolResult(r) if r.tool_name == tool => Some(r),
            _ => None,
        })?;
        Some((result.tool_call_id.clone(), result.details.clone()))
    }

    /// Replaces the conversation (session switch, compaction); jobs and queues are kept. The request effort is fixed
    /// again by the next request (see [`Agent::set_request_thinking`]).
    pub fn replace_messages(&self, messages: Vec<Message>) {
        Self::set_messages(&mut self.lock(), messages);
    }

    fn set_messages(st: &mut State, messages: Vec<Message>) {
        st.messages = messages;
        st.usage_from = 0;
        st.request_thinking = None;
    }

    /// The request effort of the session, `None` until its first request or after a compaction (see
    /// `State::request_thinking`).
    pub fn request_thinking(&self) -> Option<ThinkingLevel> {
        self.lock().request_thinking
    }

    /// Sets the request effort of a resumed conversation: the one its last request sent (see
    /// `fixed_request_thinking`), so the resumed requests keep the cached prefix.
    pub fn set_request_thinking(&self, level: Option<ThinkingLevel>) {
        self.lock().request_thinking = level;
    }

    /// Replaces the messages with a compaction's. Its messages (the summary and the kept ones) carry usage from before the
    /// compaction; the usage of the messages after them is the current context's.
    pub(crate) fn replace_compacted(&self, messages: Vec<Message>) {
        let kept = messages.len();
        self.replace_messages(messages);
        self.lock().usage_from = kept;
    }

    /// A compaction inside a run replaced the messages: the lazy-tool state moves on, and the listeners hear of it
    /// (`AgentEvent::Compacted`). Not called by [`Agent::compact`]: a host's manual compaction refreshes what it shows itself.
    fn announce_compaction(&self) {
        self.with(|st| {
            lazy::on_compaction(&st.cfg);
            st.emit(&AgentEvent::Compacted);
        });
    }

    /// Compacts the conversation now. Fails when no compaction is configured or the agent is busy. While it runs the
    /// agent counts as busy: prompts queue as follow-ups and [`Agent::abort`] cancels it. On success the messages
    /// are replaced with the outcome's. A prompt, a steer that asks for a run or a job's result that came in meanwhile
    /// starts a run when it ends, unless an abort came after it.
    pub async fn compact(&self) -> Result<CompactOutcome> {
        self.compact_then(|_| {}).await
    }

    /// [`Agent::compact`], which tells `done` how it ended before the run of what came in meanwhile starts. `done` runs under
    /// the agent's lock, so it must not call the agent.
    pub async fn compact_then(&self, done: impl FnOnce(&Result<CompactOutcome>)) -> Result<CompactOutcome> {
        let result = match self.take_for_compaction() {
            Ok((compaction, cancel)) => self.run_compaction(compaction.as_ref(), cancel).await,
            Err(refused) => {
                let refused = Err(refused);
                done(&refused);
                return refused;
            }
        };
        self.with(|st| {
            done(&result);
            self.release(st);
        });
        result
    }

    /// Makes the agent idle after a compaction or a [`Held`], and starts the run that was asked for meanwhile.
    fn release(&self, st: &mut State) {
        st.run = None;
        st.write_beside();
        self.inner.busy.send_replace(false);
        if st.taking == 0 && std::mem::take(&mut st.run_wanted) {
            self.start_queued_in(st);
        }
    }

    /// Makes the idle agent busy for a compaction.
    fn take_for_compaction(&self) -> Result<(Arc<dyn Compaction>, CancelToken)> {
        let cancel = CancelToken::new();
        self.with(|st| {
            let compaction = st
                .cfg
                .compaction
                .clone()
                .ok_or_else(|| Error::Config("compaction is not configured".to_owned()))?;
            if st.run.is_some() {
                return Err(Error::Session("the agent is busy: compact when it is idle".to_owned()));
            }
            st.run = Some(cancel.clone());
            st.run_wanted = false;
            self.inner.busy.send_replace(true);
            Ok((compaction, cancel))
        })
    }

    async fn run_compaction(&self, compaction: &dyn Compaction, cancel: CancelToken) -> Result<CompactOutcome> {
        let messages = self.settled_messages(&cancel).await?;
        let outcome = compaction.compact(&messages, cancel).await?;
        self.replace_compacted(outcome.messages.clone());
        self.with(|st| lazy::on_compaction(&st.cfg));
        Ok(outcome)
    }

    /// Whether the compaction checks the threshold after every model response (false without a compaction).
    pub(crate) fn checks_each_response(&self) -> bool {
        self.with(|st| st.cfg.compaction.as_ref().is_some_and(|c| c.checks_each_response()))
    }

    /// Compacts after a request overflowed the context window (the retry of `turn::overflow_retry`). Returns the number of
    /// entries the summary replaced. `None`: no compaction is configured, the model does not retry an overflow, the run
    /// was cancelled, or the compaction failed (logged to spidair.log; the conversation is unchanged).
    pub(crate) async fn overflow_compact(&self, cancel: &CancelToken) -> Option<usize> {
        let compaction = self.with(|st| {
            let compaction = st.cfg.compaction.clone()?;
            compaction.overflow_retry(&st.cfg.model).then_some(compaction)
        })?;
        let messages = self.settled_messages(cancel).await.ok()?;
        let before = messages.len();
        match compaction.compact(&messages, cancel.clone()).await {
            Ok(outcome) => {
                let after = outcome.messages.len();
                self.replace_compacted(outcome.messages);
                self.announce_compaction();
                // The summary takes the place of one entry: the entries it replaced are the ones that are gone.
                Some((before + 1).saturating_sub(after))
            }
            Err(Error::Aborted) => None,
            Err(e) => {
                log_line(&format!(
                    "context overflow: compaction failed, the run ends with the error: {e}"
                ));
                None
            }
        }
    }

    /// Auto-compaction at the end of a run (called while the run is still active, so [`Agent::wait_idle`] returns
    /// after it): when nothing is queued, the context is over the model's threshold and the run was not cancelled.
    /// A failure is logged to `spidair.log` and leaves the conversation unchanged.
    pub(crate) async fn auto_compact(&self, cancel: &CancelToken) {
        if cancel.is_cancelled() {
            return;
        }
        let Some(compaction) = self.with(|st| {
            if !st.steering.is_empty() || !st.follow_up.is_empty() || !st.deliveries.is_empty() {
                return None;
            }
            let compaction = st.cfg.compaction.clone()?;
            let limit = compaction.threshold(&st.cfg.model)?;
            (compaction.tokens(&st.messages) > limit).then_some(compaction)
        }) else {
            return;
        };
        let Ok(messages) = self.settled_messages(cancel).await else {
            return;
        };
        match compaction.compact(&messages, cancel.clone()).await {
            Ok(outcome) => {
                self.replace_compacted(outcome.messages);
                self.announce_compaction();
            }
            Err(Error::Aborted) => {}
            Err(e) => self.report(&format!("auto compaction failed, the conversation is unchanged: {e}")),
        }
    }

    /// The current configuration.
    pub fn config(&self) -> AgentConfig {
        self.lock().cfg.clone()
    }

    /// Uses `model` from the next request on.
    pub fn set_model(&self, model: Model) {
        self.lock().cfg.model = model;
    }

    /// Makes each run wait for `barrier` before its first model request, once the run's prompt has been emitted. A host
    /// that persists the agent's events waits there until the prompt is written, so a run that stops during its first
    /// request has its prompt on disk.
    pub fn set_request_barrier(&self, barrier: RequestBarrier) {
        self.lock().request_barrier = Some(barrier);
    }

    /// Sets the mid-conversation tool changes of the resumed session, sent with every request (see [`AgentConfig::tool_loads`]).
    pub fn set_tool_loads(&self, loads: Option<spidair_types::ToolLoads>) {
        self.lock().cfg.tool_loads = loads;
    }

    /// Sends the next request to `provider` (the previous one gets no further request).
    pub fn set_provider(&self, provider: Arc<dyn Provider>) {
        self.lock().cfg.provider = provider;
    }

    /// Switches the provider and the model together, under one lock: a request sees both of the old pair or both of
    /// the new one (the two separate setters can pair the new provider with the old model).
    pub fn set_selection(&self, provider: Arc<dyn Provider>, model: Model) {
        let mut st = self.lock();
        // The request effort is fixed in the cached prompt of one model: another model starts its own cache, so the next
        // request fixes the effort again.
        if st.cfg.model.provider != model.provider || st.cfg.model.id != model.id {
            st.request_thinking = None;
        }
        st.cfg.provider = provider;
        st.cfg.model = model;
        // Under the lock, as the hooks must be fast and must not call the agent back (see `LifecycleHook`).
        for hook in &st.cfg.lifecycle_hooks {
            hook.model_changed(&st.cfg.model);
        }
    }

    /// Sets the chosen thinking level. It does not change the request effort: a model that cannot change its effort
    /// mid-session refuses the change or asks first (see `spidair_rpc::level_refusal`), and the effort changes at
    /// the next compaction (see [`Agent::request_thinking`]).
    pub fn set_thinking(&self, thinking: ThinkingLevel) {
        self.set_thinking_as(thinking, thinking);
    }

    /// Sets the chosen thinking level unless `refuse` has a reason against it, given the model, the request effort (`None`
    /// before the session's first request) and the level in force. The question and the change are one step: no request
    /// fixes its effort in between. On a model whose level change keeps its cache the next request sends the level.
    ///
    /// # Errors
    /// The reason `refuse` gave; nothing is changed.
    pub fn change_thinking<E>(
        &self,
        level: ThinkingLevel,
        refuse: impl FnOnce(&Model, Option<ThinkingLevel>, ThinkingLevel) -> Option<E>,
    ) -> Result<(), E> {
        let mut st = self.lock();
        let before = st.cfg.thinking;
        if let Some(reason) = refuse(&st.cfg.model, st.request_thinking, before) {
            return Err(reason);
        }
        st.cfg.thinking = level;
        st.chosen_thinking = None;
        // The markers of a model that takes them carry the level: only thinking on or off is fixed there.
        let model = &st.cfg.model;
        let follows = st.request_thinking.is_some_and(|effort| {
            spidair_provider::crosses_off(effort, level) || !spidair_provider::takes_mid_convo_effort(model)
        });
        if level != before && follows && !spidair_provider::rereads_the_cache(model, st.request_thinking, before, level)
        {
            st.request_thinking = Some(level);
        }
        Ok(())
    }

    /// Sets the level the user `chose` on a model that sends `sent` for it, because it lacks the level: the requests, the
    /// footer and the refusals go by `sent` (`cfg.thinking`), and the choice is kept for the next model that has it.
    pub fn set_thinking_as(&self, chose: ThinkingLevel, sent: ThinkingLevel) {
        let mut st = self.lock();
        st.cfg.thinking = sent;
        st.chosen_thinking = (chose != sent).then_some(chose);
    }

    /// The level the user chose: `cfg.thinking`, or the one the current model lacks (see [`Agent::set_thinking_as`]).
    pub fn chosen_thinking(&self) -> ThinkingLevel {
        let st = self.lock();
        st.chosen_thinking.unwrap_or(st.cfg.thinking)
    }

    /// Uses `tools` from the next tool batch on.
    pub fn set_tools(&self, tools: Vec<Arc<dyn Tool>>) {
        self.lock().cfg.tools = tools;
    }

    /// Sends `id` as the session id from the next request on (`None` for no session): after `/new` or `/resume` the
    /// provider sees the session that is now in place, not the one the agent started with.
    /// Results of the session before that still wait for a run stay that session's (see [`Agent::deliver_owed`]), and so do
    /// its notices (see [`Agent::notice`]): a report the user put off is no news to another conversation.
    pub fn set_session_id(&self, id: Option<String>) {
        Self::rename_session(&mut self.lock(), id);
    }

    /// [`Agent::set_session_id`] and [`Agent::replace_messages`] as one step, for a switch to another session: a job that
    /// ends between two steps finds the old conversation under the new id, or the new one under the old id, and its result
    /// reaches the wrong session. `saved` says whether the conversation now in place has a session file: a conversation
    /// without one cannot be resumed, and its job notices do not offer `/resume`.
    pub fn switch_conversation(&self, id: Option<String>, messages: Vec<Message>, saved: bool) {
        let mut st = self.lock();
        st.cfg.saved = saved;
        // A run asked for in the conversation left behind does not start in this one. A take-over that replaces
        // nothing keeps the wish for its [`Held`]'s drop.
        st.run_wanted = false;
        Self::rename_session(&mut st, id);
        Self::set_messages(&mut st, messages);
    }

    fn rename_session(st: &mut State, id: Option<String>) {
        if st.cfg.session_id == id {
            return;
        }
        let before = std::mem::replace(&mut st.cfg.session_id, id);
        // A resume waiting for a usage limit belongs to the conversation that hit it, not to the one that takes its place.
        usage_wait::on_input(st);
        let waiting = std::mem::take(&mut st.deliveries);
        st.owed.extend(waiting.into_iter().map(|message| Owed {
            session: before.clone(),
            message,
            told: false,
        }));
        let mut riders = std::mem::take(&mut st.riders);
        riders.append(&mut st.beside);
        let mut left = std::mem::take(&mut st.left_riders);
        left.extend(riders.into_iter().map(|message| (before.clone(), message)));
        let (back, left) = left
            .into_iter()
            .partition::<Vec<_>, _>(|(session, _)| *session == st.cfg.session_id);
        st.riders = back.into_iter().map(|(_, message)| message).collect();
        st.left_riders = left;
    }

    /// Sets the hook told each background job whose result reaches the conversation (see [`JobDelivered`]). It runs
    /// under the agent's lock when a `job` call returns a result, so it must not call the agent.
    pub fn set_job_delivered(&self, hook: Option<JobDelivered>) {
        self.lock().cfg.job_delivered = hook;
    }

    /// Runs the tools in `cwd` from the next tool batch on: the folder a session of another folder moves the run to.
    pub fn set_cwd(&self, cwd: impl Into<std::path::PathBuf>) {
        self.lock().cfg.cwd = cwd.into();
    }

    /// Uses `prompt` from the next request on.
    pub fn set_system_prompt(&self, prompt: impl Into<String>) {
        self.lock().cfg.system_prompt = prompt.into();
    }

    /// Whether job `id` is work handed to subagent runs (see `spidair_types::Job::delegated`).
    pub fn is_delegated_job(&self, id: &str) -> bool {
        self.lock().jobs.iter().any(|j| j.info.id == id && j.delegated)
    }

    /// All background jobs started by this agent, oldest first.
    pub fn jobs(&self) -> Vec<JobInfo> {
        self.lock().jobs.iter().map(|j| j.info.clone()).collect()
    }

    /// Cancels a running job; its cancelled result is delivered like any other. False for unknown or finished
    /// jobs.
    pub fn cancel_job(&self, id: &str) -> bool {
        let st = self.lock();
        let job = st
            .jobs
            .iter()
            .find(|j| j.info.id == id && j.info.status == JobStatus::Running);
        job.inspect(|j| j.cancel.cancel()).is_some()
    }

    /// Stops the agent: aborts the run, drops queued messages, cancels every running job and records each as a
    /// cancelled `job_result` message. No run starts afterwards.
    pub async fn shutdown(&self) {
        Self::stop_loop(&mut self.lock());
        self.wait_idle().await;
        let mut st = self.lock();
        st.write_deliveries();
        crate::jobs::cancel_all(self, &mut st, "job cancelled: the agent shut down");
    }
}

#[cfg(test)]
mod race;

#[cfg(test)]
mod tests {
    use serde_json::json;
    use spidair_types::{AssistantEvent, CancelToken, StreamRequest, ToolResultMessage};
    use tokio::sync::mpsc;

    use super::*;

    /// A provider nothing here asks: these tests only read the conversation.
    struct Silent;

    impl Provider for Silent {
        fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            mpsc::channel(1).1
        }
    }

    fn agent_with(messages: Vec<Message>) -> Agent {
        let agent = Agent::new(AgentConfig::new(Arc::new(Silent), Model::default()));
        agent.replace_messages(messages);
        agent
    }

    fn result(call: &str, tool: &str, details: Option<serde_json::Value>) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: call.to_owned(),
            tool_name: tool.to_owned(),
            details,
            ..ToolResultMessage::default()
        })
    }

    /// Stops `agent` with a job result waiting, by `halt` or `shutdown`, and returns what the job hook heard.
    async fn told_at_a_stop(agent: &Agent, halt: bool) -> Vec<String> {
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&told);
        let hook = move |job: &str| seen.lock().unwrap().push(job.to_owned());
        agent.set_job_delivered(Some(Arc::new(hook)));
        let report = crate::jobs::recovered_result("run-1", "subagent", &spidair_types::ToolOutput::text("done"));
        agent.lock().deliveries.push(report);
        if halt {
            agent.halt(Duration::from_secs(1)).await;
        } else {
            agent.shutdown().await;
        }
        let told = told.lock().unwrap();
        told.clone()
    }

    /// A job result that waits when the agent stops is written to the conversation, and the job hook hears of it: the
    /// next start does not deliver it again.
    #[tokio::test]
    async fn a_result_written_at_a_stop_is_reported_as_delivered() {
        for halt in [false, true] {
            let agent = agent_with(Vec::new());
            assert_eq!(told_at_a_stop(&agent, halt).await, ["run-1"], "halt: {halt}");
            assert_eq!(agent.messages().len(), 1, "halt: {halt}");
        }
    }

    /// The prompt that starts a run is told it starts it; one during a run or a take-over is queued instead.
    #[tokio::test]
    async fn start_checked_tells_whether_a_run_starts() {
        let agent = agent_with(Vec::new());
        let mut accepted = None;
        assert!(agent.start_checked(UserMessage::new("idle"), |started| accepted = Some(started)));
        assert_eq!(accepted, Some(true), "an idle agent starts the message's run");

        let agent = agent_with(Vec::new());
        agent.lock().run = Some(CancelToken::new());
        let mut accepted = None;
        assert!(agent.start_checked(UserMessage::new("busy"), |started| accepted = Some(started)));
        assert_eq!(accepted, Some(false), "a message behind the run is queued");

        let agent = agent_with(Vec::new());
        agent.lock().taking = 1;
        let mut accepted = None;
        assert!(agent.start_checked(UserMessage::new("held"), |started| accepted = Some(started)));
        assert_eq!(accepted, Some(false), "a message during a take-over is queued");
        let st = agent.lock();
        assert!(st.run.is_none(), "the take-over keeps the agent idle");
        assert_eq!(st.follow_up.len(), 1);
        assert!(st.run_wanted, "the queued message asks for the run after the take-over");
    }

    /// A steer while a run or a take-over holds the agent joins the steering queue, not the follow-ups and starts no run.
    #[tokio::test]
    async fn steer_or_start_steers_when_a_run_or_take_over_holds_the_agent() {
        let agent = agent_with(Vec::new());
        agent.start(UserMessage::new("first"));
        assert!(agent.steer_or_start(UserMessage::new("while-run")));
        {
            let st = agent.lock();
            assert_eq!(st.steering.len(), 1, "queued as a steer behind the run");
            assert!(st.follow_up.is_empty());
            assert!(st.run_wanted);
        }

        let agent = agent_with(Vec::new());
        agent.lock().taking = 1;
        assert!(agent.steer_or_start(UserMessage::new("while-held")));
        let st = agent.lock();
        assert!(st.run.is_none(), "no run starts during a take-over");
        assert_eq!(st.steering.len(), 1, "queued as a steer for after the take-over");
        assert!(st.follow_up.is_empty());
    }

    /// A wish for a run stays a wish while a run or a take-over holds the agent.
    #[test]
    fn want_run_keeps_the_wish_for_after_the_run_or_take_over() {
        let agent = agent_with(Vec::new());
        agent.lock().run = Some(CancelToken::new());
        agent.want_run();
        assert!(agent.lock().run_wanted);

        let agent = agent_with(Vec::new());
        agent.lock().taking = 1;
        agent.want_run();
        let st = agent.lock();
        assert!(st.run.is_none());
        assert!(st.run_wanted);
    }

    /// No queued message starts a run while a run, a stop or a take-over holds the agent; an idle agent starts one.
    #[tokio::test]
    async fn start_queued_starts_only_when_the_agent_is_idle() {
        let busy = agent_with(Vec::new());
        busy.lock().run = Some(CancelToken::new());
        busy.lock().follow_up.push_back(UserMessage::new("queued").into());
        assert!(!busy.start_queued(), "a run holds the agent");

        let stopped = agent_with(Vec::new());
        stopped.lock().stop = Stop::Done;
        stopped.lock().follow_up.push_back(UserMessage::new("queued").into());
        assert!(!stopped.start_queued(), "a stopped agent takes no run");

        let held = agent_with(Vec::new());
        held.lock().taking = 1;
        held.lock().follow_up.push_back(UserMessage::new("queued").into());
        assert!(!held.start_queued(), "a take-over holds the agent");
        assert!(held.lock().run.is_none());

        let idle = agent_with(Vec::new());
        idle.lock().follow_up.push_back(UserMessage::new("queued").into());
        assert!(idle.start_queued(), "an idle agent starts the queued message");
        assert!(idle.lock().run.is_some());
    }

    #[test]
    fn the_newest_result_of_that_tool_is_the_one_read() {
        let older = json!({"state": {"items": [], "nextId": 2}});
        let newer = json!({"state": {"items": [], "nextId": 3}});
        let agent = agent_with(vec![
            result("c1", "todo", Some(older)),
            result("c2", "bash", Some(json!({"exit": 0}))),
            result("c3", "todo", Some(newer.clone())),
        ]);
        assert_eq!(agent.last_tool_details("todo"), Some(("c3".to_owned(), Some(newer))));
        assert_eq!(
            agent.last_tool_details("bash"),
            Some(("c2".to_owned(), Some(json!({"exit": 0})))),
            "the tool asked for, not the newest result of any"
        );
        assert_eq!(agent.last_tool_details("read"), None, "no result of that tool");
    }

    #[test]
    fn a_newest_result_without_details_is_not_passed_over_for_an_older_one() {
        let older = json!({"state": {"items": [], "nextId": 2}});
        let agent = agent_with(vec![result("c1", "todo", Some(older)), result("c2", "todo", None)]);
        assert_eq!(
            agent.last_tool_details("todo"),
            Some(("c2".to_owned(), None)),
            "the newest result decides, even when it carries nothing"
        );
    }
}
