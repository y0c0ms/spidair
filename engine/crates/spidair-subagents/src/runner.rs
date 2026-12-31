//! Launches runs and drives them to the end of a segment.
//!
//! A run's driver task waits for an active-run slot, optionally creates a git worktree, starts the child and pumps
//! its events into the [`Registry`]. A segment ends when the child goes idle (report, question or interruption) or the
//! run ends for good (failure, stop, timeout). [`Runner::wait`] returns the segment; [`Runner::reply`] starts the next.
//! A run holds its slot only while it works: a waiting or interrupted run frees it and [`Runner::reply`] takes a new one.
//! A finished run (done or failed) is revived by [`Runner::reply`]: a new child resumes the run's session file under the
//! same id (see [`Runner::revive`]).

use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use spidair_types::{BoxFuture, ThinkingLevel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::time::Instant;

use spidair_budget::{Commitment, Commitments, Limits, WARN_PERCENT};

use crate::agents::{self, DEFAULT_AGENT};
use crate::child::{Child, command_for};
use crate::model::{
    AgentDef, ChildEvent, Error, Report, Result, RunId, RunNode, RunStatus, Segment, WorktreeInfo, child_model,
};
use crate::settings::{BUDGET_ENV, Budget, DEPTH_ENV, LIMIT_ENV, MCP_BROKER_ENV, RUN_ENV, Settings, SlotRequest};
use crate::tree::{Registry, Scope};
use crate::worktree;

/// What a [`ChildHook`] gives one child: extra environment, and a guard kept until the child's run has ended.
#[derive(Default)]
pub struct ChildSetup {
    /// Environment variables for the child, after the runner's own.
    pub env: Vec<(String, String)>,
    /// Dropped once the child has stopped for good (the run ended), e.g. a broker that serves only this child.
    pub guard: Option<Box<dyn Any + Send + Sync>>,
}

/// Sets up each child just before it starts, from its agent definition. The process that starts children fills it in
/// (the `spidair` bin binds a per-child MCP broker here); the runner itself knows nothing of what it provides.
pub type ChildHook = Arc<dyn Fn(&AgentDef) -> BoxFuture<'static, ChildSetup> + Send + Sync>;

/// Receives what the runs report to their owner's inbox (see [`Report`]): the run id, its agent's name and the report.
pub type InboxSink = Arc<dyn Fn(&str, &str, &Report) + Send + Sync>;

/// A report that waits for its session (see `Runner::report`).
struct HeldReport {
    session: String,
    run: String,
    agent: String,
    report: Report,
}

/// The most reports held for one session that is never opened: the oldest of that session go first.
const HELD_PER_SESSION: usize = 256;

/// Where a run's report goes: the inbox sink, and the session it was set for.
#[derive(Clone)]
struct InboxSlot {
    session: Option<String>,
    sink: InboxSink,
}

/// What to run.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchRequest {
    /// Agent name; `None` runs the built-in delegate agent.
    pub agent: Option<String>,
    /// The task, sent as the child's first prompt.
    pub task: String,
    /// Working directory of the child.
    pub cwd: PathBuf,
    /// Whether the child works in its own git worktree.
    pub worktree: bool,
    /// Model override.
    pub model: Option<String>,
    /// The thinking level the child runs with (`--thinking`); `None` leaves the child's own default.
    pub thinking: Option<ThinkingLevel>,
    /// The tokens and dollars the run is allocated (see [`Runner::launch_with`]), as the call asked for them; `None`
    /// takes the parent's default share. Only the limits the call set are `Some`.
    pub budget: Option<Limits>,
}

/// The live part of a run, shared by its driver task and the commands.
#[derive(Default)]
struct Live {
    child: Option<Arc<Child>>,
    /// The active-run slot, held while the run is starting or working.
    slot: Option<OwnedSemaphorePermit>,
    /// The child's [`ChildSetup`] guard, released when the run ends for good.
    guard: Option<Box<dyn Any + Send + Sync>>,
    /// What the run had spent when the current child's prompt began: the child's limits are the allocation left after it
    /// (see [`left_of`]). Taken again at each prompt the child is given.
    spent_at_prompt: Commitment,
    /// The allocation the run was last sent its 80 % notice for: a new allocation gets its own notice.
    warned: Option<Limits>,
    interrupted: bool,
    /// The run has ended for good (or is ending); no further segment may be published.
    ended: bool,
    /// How often the run was taken up again: 0 for its first start, one more with each revival. What was begun for an earlier
    /// round (a start that still stands in the slot queue, the events of a child that was stopped) has no say in this one.
    round: u64,
    /// The replies and revivals that wait for an active-run slot now (see [`SlotWait`]).
    waiting: usize,
}

impl Live {
    /// Whether round `round` of the run is over: it has ended, or the run has been taken up again since.
    fn is_over(&self, round: u64) -> bool {
        self.ended || self.round != round
    }
}

/// The round of a run that was launched and not revived (see [`Live::round`]).
const FIRST: u64 = 0;

struct Run {
    /// The agent definition the run's child is started from (again, when the run is revived).
    def: AgentDef,
    /// The model override the run was launched with.
    model: Option<String>,
    /// The thinking level the run was launched with.
    thinking: Option<ThinkingLevel>,
    live: Mutex<Live>,
    /// The end of the current segment; `None` while the run is queued or working.
    segment: watch::Sender<Option<Segment>>,
    /// How many rounds of the run (see [`Live::round`]) are over: their process has exited and their end is published.
    over: watch::Sender<u64>,
    /// Told of each end ordered from outside (a stop, the engine's exit). A reply that waits to revive the finished run has
    /// no child yet that such an end could stop: it sees the change and gives up. Told under the run's lock.
    called_off: watch::Sender<()>,
    /// The run's only place for a process on its session file. A start takes it, and it is free again when that process has
    /// exited (see [`Child::spawn_in`]): two processes that write one session file would damage the conversation.
    place: Arc<Semaphore>,
}

/// What a reply finds a run to be (see [`Run::found`]).
enum Found {
    /// The round is ending: its child is being stopped, and its end is not published yet.
    Ending(u64),
    /// It was stopped for good.
    Stopped,
    /// It has no child and shows this end: a reply revives it.
    Finished(Segment),
    /// Its child waits for the next prompt.
    Paused,
    /// It is starting or working: the child that works, if there is one yet.
    Working(Option<Arc<Child>>),
}

impl Run {
    fn new(def: AgentDef, model: Option<String>, thinking: Option<ThinkingLevel>, end: Option<Segment>) -> Self {
        Self {
            def,
            model,
            thinking,
            live: Mutex::default(),
            segment: watch::channel(end).0,
            over: watch::channel(0).0,
            called_off: watch::channel(()).0,
            place: Arc::new(Semaphore::new(1)),
        }
    }

    /// What the run is now. `live` is its live part, locked by the caller: nothing of the answer changes until it lets go.
    fn found(&self, live: &Live) -> Found {
        if live.ended && *self.over.borrow() <= live.round {
            return Found::Ending(live.round);
        }
        match &*self.segment.borrow() {
            None => Found::Working(live.child.clone().filter(|_| live.slot.is_some())),
            Some(end) if end.status == RunStatus::Stopped => Found::Stopped,
            Some(_) if live.child.is_some() => Found::Paused,
            Some(end) => Found::Finished(end.clone()),
        }
    }

    /// Whether the run has ended, its process too, and nobody has taken it up again.
    fn is_over(&self) -> bool {
        let live = self.live();
        live.ended && !matches!(self.found(&live), Found::Ending(_))
    }

    /// Waits until round `round` is over. A later round may have begun by then.
    async fn round_over(&self, round: u64) {
        let _ = self.over.subscribe().wait_for(|rounds| *rounds > round).await;
    }

    /// The place for a process on the session file, once no other process has it.
    async fn place(&self) -> OwnedSemaphorePermit {
        let Ok(place) = Arc::clone(&self.place).acquire_owned().await else {
            unreachable!("the place of a run is never closed")
        };
        place
    }

    /// The place for the process of round `round`, once no other process has it. `None` when the round is over: a start for
    /// it waits for nothing then, as the child of a later round may keep the place for hours.
    async fn place_for(&self, round: u64) -> Option<OwnedSemaphorePermit> {
        let place = tokio::select! {
            biased;
            () = self.round_over(round) => return None,
            place = self.place() => place,
        };
        (!self.live().is_over(round)).then_some(place)
    }

    /// See [`Run::called_off`].
    fn call_off(&self) {
        self.called_off.send_replace(());
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.live);
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a run's allocation has committed to its parent: the allocation while the run is live (its spend when that is
/// more), and its spend once it has ended, so the unused rest is back with the parent.
fn charge(node: &RunNode) -> Commitment {
    let (spent_tokens, spent_cost) = (node.spent_tokens(), node.spent_cost());
    if node.status.is_final() {
        return Commitment {
            tokens: spent_tokens,
            cost_usd: spent_cost,
        };
    }
    let allocation = node.allocation.unwrap_or_default();
    Commitment {
        tokens: allocation.max_tokens.map_or(spent_tokens, |max| max.max(spent_tokens)),
        cost_usd: allocation.max_cost_usd.map_or(spent_cost, |max| max.max(spent_cost)),
    }
}

/// What the runs this process started have committed or spent (`of` each), in total.
fn total(registry: &Registry, of: fn(&RunNode) -> Commitment) -> Commitment {
    registry
        .snapshot()
        .iter()
        .map(of)
        .fold(Commitment::default(), |sum, c| Commitment {
            tokens: sum.tokens.saturating_add(c.tokens),
            cost_usd: sum.cost_usd + c.cost_usd,
        })
}

/// The first axis of `limits` at zero (a parent limit that is spent, see [`spidair_budget::Budget::remaining`]).
fn spent_axis(limits: &Limits) -> Option<&'static str> {
    if limits.max_turns == Some(0) {
        Some("turns")
    } else if limits.max_tokens == Some(0) {
        Some("tokens")
    } else if limits.max_cost_usd.is_some_and(|cost| cost <= 0.0) {
        Some("cost")
    } else {
        None
    }
}

/// The limits of a child's prompt, given the run's allocation and the spend the prompt begins with: what the allocation
/// leaves (an axis without an allocation stays unlimited).
fn left_of(allocation: Limits, spent: Commitment) -> Limits {
    Limits {
        max_turns: allocation.max_turns,
        max_tokens: allocation.max_tokens.map(|max| max.saturating_sub(spent.tokens)),
        max_cost_usd: allocation.max_cost_usd.map(|max| (max - spent.cost_usd).max(0.0)),
    }
}

/// What run `node` has spent: its own tokens and dollars and its subtree's.
fn spent_of(node: &RunNode) -> Commitment {
    Commitment {
        tokens: node.spent_tokens(),
        cost_usd: node.spent_cost(),
    }
}

/// The 80 % notice for run `node` against `allocation`: the message of the first allocated axis that has reached
/// [`WARN_PERCENT`] of it, `None` while every axis is below.
fn near_allocation(node: &RunNode, allocation: &Limits) -> Option<String> {
    let spent = node.spent_tokens();
    if let Some(max) = allocation.max_tokens
        && u128::from(spent) * 100 >= u128::from(max) * u128::from(WARN_PERCENT)
    {
        return Some(format!(
            "budget: tokens {spent}/{max} ({}%) of your allocation; the run stops at 100%",
            spent * 100 / max
        ));
    }
    let cost = node.spent_cost();
    if let Some(max) = allocation.max_cost_usd
        && cost * 100.0 >= max * f64::from(WARN_PERCENT)
    {
        return Some(format!(
            "budget: cost ${cost:.2}/${max:.2} ({:.0}%) of your allocation; the run stops at 100%",
            cost / max * 100.0
        ));
    }
    None
}

/// The agent a child is started from: its definition, with one line added to its prompt when its level withholds
/// `subagent` (the agent lists it, or uses the default set, but the child is at the depth limit). Without the line the
/// missing tool looks like a mistake, and the child keeps trying to start workers.
/// Whether an agent's definition lists `subagent`; a definition without a tool list gets the default set, which has it.
pub(crate) fn lists_subagent(def: &AgentDef) -> bool {
    def.tools.as_ref().is_none_or(|t| t.iter().any(|n| n == "subagent"))
}

fn prompt_for_level(def: &AgentDef, may_spawn: bool, limit: u32) -> AgentDef {
    if may_spawn || !lists_subagent(def) {
        return def.clone();
    }
    let mut out = def.clone();
    out.prompt = format!(
        "{}\n\nYou cannot start subagents: this run is at the depth limit {limit} of the swarm, so the subagent tool is \
         not offered. Do the work yourself with the tools you have.",
        out.prompt
    );
    out
}

/// The environment variable of the prompt-cache lifetime the engine reads (`setup::long_retention`).
const CACHE_RETENTION_ENV: &str = "PI_CACHE_RETENTION";

/// The environment of a child process: its spawn depth, its run id, its limits and the depth limit of its tree, and how
/// long its prompt cache lives (`long_cache`, see [`AgentDef::long_cache`]).
fn spawn_env(depth: u32, id: &str, limits: &Limits, tree_limit: u32, long_cache: bool) -> Vec<(String, String)> {
    let budget = serde_json::to_string(limits).unwrap_or_default();
    vec![
        (DEPTH_ENV.to_owned(), depth.to_string()),
        (RUN_ENV.to_owned(), id.to_owned()),
        (BUDGET_ENV.to_owned(), budget),
        (LIMIT_ENV.to_owned(), tree_limit.to_string()),
        // A child's turns come seconds apart: the 5 min prompt cache, whatever the parent's session chose (1 h writes cost
        // 2x). `PI_CACHE_RETENTION=short` pins it over any session choice or setting (see `setup::long_retention`). An
        // agent that waits long on its jobs says `cache: long`.
        (
            CACHE_RETENTION_ENV.to_owned(),
            if long_cache { "long" } else { "short" }.to_owned(),
        ),
    ]
}

/// The child of a started run and its events.
type Started = (Arc<Child>, mpsc::UnboundedReceiver<ChildEvent>);

/// Every runner made in this process (weak: a runner lives as long as its tool). [`stop_live`] stops them all.
static LIVE: Mutex<Vec<Weak<Runner>>> = Mutex::new(Vec::new());

/// Starts a task of the runner's; the receiver is told when it has ended. A task goes on when nobody waits for it. The race
/// tests run it on shuttle's executor (see `runner/race.rs`).
fn spawn(task: impl Future<Output = ()> + Send + 'static) -> oneshot::Receiver<()> {
    let (done, ended) = oneshot::channel();
    let task = async move {
        task.await;
        let _ = done.send(());
    };
    #[cfg(test)]
    if spidair_testkit::race::exploring() {
        spidair_testkit::race::spawn(task);
        return ended;
    }
    tokio::spawn(task);
    ended
}

/// A paused or finished run whose reply or revival waits for an active-run slot: it is shown `Queued`. The last one to go
/// puts back the status of the run's segment when none of them got to work (the call was aborted or detached); a run that
/// works again has no segment, and its status is left alone. Both happen under the run's lock, with the segment, so a run
/// that another reply took is never shown as waiting.
struct SlotWait<'a> {
    registry: &'a Registry,
    run: &'a Run,
    id: &'a str,
}

impl<'a> SlotWait<'a> {
    fn begin(registry: &'a Registry, run: &'a Run, id: &'a str) -> Result<Self> {
        let mut live = run.live();
        if run.segment.borrow().is_some() {
            registry.set_status(id, RunStatus::Queued)?;
        }
        live.waiting += 1;
        drop(live);
        Ok(Self { registry, run, id })
    }
}

impl Drop for SlotWait<'_> {
    fn drop(&mut self) {
        let mut live = self.run.live();
        live.waiting -= 1;
        let queued = |n: RunNode| n.status == RunStatus::Queued;
        if live.waiting == 0
            && let Some(segment) = &*self.run.segment.borrow()
            && self.registry.get(self.id).is_some_and(queued)
        {
            let _ = self.registry.set_status(self.id, segment.status);
        }
    }
}

/// The segment text of a run that an engine exit (quit, a stop signal) ended: resumable by a reply after the next start.
const EXIT_TEXT: &str = "interrupted (engine exit): reply resumes it from its session";

/// Starts subagent runs and drives them through their segments.
pub struct Runner {
    settings: Settings,
    agents: Vec<AgentDef>,
    budget: Budget,
    registry: Arc<Registry>,
    timeout: Option<Duration>,
    /// This process's own run id in its parent's registry: the parent of every run started here.
    parent: Option<RunId>,
    /// Whether this is the top-level process (no parent run): the only one that adopts legacy runs (see [`Scope`]).
    top_level: bool,
    /// The working directory of this process, which is its session's (see [`Scope::cwd`]).
    cwd: PathBuf,
    /// Whether this engine is a restart over its predecessor (see [`crate::settings::restarted`]): its predecessor's runs are
    /// adopted.
    restarted: bool,
    child_hook: Option<ChildHook>,
    inbox: Mutex<Option<InboxSlot>>,
    /// Reports of runs whose session is not open, with that session: they go to its inbox when it is opened again.
    held_reports: Mutex<Vec<HeldReport>>,
    /// In a fixed order: a race test's schedule decides everything else.
    runs: Mutex<BTreeMap<RunId, Arc<Run>>>,
    /// See [`Runner::granting`].
    grants: Mutex<()>,
}

/// Where the runs of this agent dir are written: `<agent dir>/subagents/runs`.
pub fn runs_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join("subagents").join("runs")
}

/// Steers a working child. `false` when it has ended its turn: the driver is about to say so, and this returns once it has.
async fn steer_or_wait(child: &Child, text: &str, segment: &mut watch::Receiver<Option<Segment>>) -> Result<bool> {
    let steered = child.steer(text).await?;
    if !steered {
        let _ = segment.changed().await;
    }
    Ok(steered)
}

impl Runner {
    /// A runner for a process at spawn depth `depth`, keeping run files under `runs_dir`; `cwd` is the working directory of
    /// the session it serves (see [`Scope::cwd`]). `child_hook` sets up each child (none: children get only the runner's
    /// own environment).
    pub fn new(
        settings: Settings,
        agents: Vec<AgentDef>,
        runs_dir: PathBuf,
        cwd: PathBuf,
        depth: u32,
        child_hook: Option<ChildHook>,
    ) -> Arc<Runner> {
        let timeout = settings.timeout();
        let parent = std::env::var(RUN_ENV).ok().filter(|p| !p.is_empty());
        Self::with_timeout(settings, agents, runs_dir, cwd, depth, timeout, parent, child_hook)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "`new` with the runs' session directory, a timeout and a parent given"
    )]
    fn with_timeout(
        settings: Settings,
        mut agents: Vec<AgentDef>,
        runs_dir: PathBuf,
        cwd: PathBuf,
        depth: u32,
        timeout: Option<Duration>,
        parent: Option<RunId>,
        child_hook: Option<ChildHook>,
    ) -> Arc<Runner> {
        if !agents.iter().any(|a| a.name == agents::delegate().name) {
            agents.insert(0, agents::delegate());
        }
        let runner = Arc::new(Runner {
            budget: Budget::new(&settings, depth),
            settings,
            agents,
            registry: Registry::new(runs_dir),
            timeout,
            top_level: parent.is_none(),
            cwd,
            restarted: crate::settings::restarted(),
            parent,
            child_hook,
            inbox: Mutex::new(None),
            held_reports: Mutex::new(Vec::new()),
            runs: Mutex::new(BTreeMap::new()),
            grants: Mutex::new(()),
        });
        // Before any session is known: the orphans that belong to no session (see `set_session` for the rest).
        runner.adopt(None);
        let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|w| w.strong_count() > 0);
        live.push(Arc::downgrade(&runner));
        runner
    }

    /// Sets where the runs' reports go (`None`: nowhere), for the session open now. The owner sets it with its session
    /// (see `set_runs_session`): what runs of that session reported while another was open goes to it now, and a report
    /// that comes between [`Runner::set_session`] and this call waits for this sink instead of going to the old one.
    pub fn set_inbox(&self, sink: Option<InboxSink>) {
        let open = self.registry.open_session();
        let slot = sink.clone().map(|sink| InboxSlot {
            session: open.clone(),
            sink,
        });
        self.inbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&slot);
        let Some(sink) = sink else {
            return;
        };
        let due: Vec<HeldReport> = {
            let mut held = self.held_reports.lock().unwrap_or_else(PoisonError::into_inner);
            let (due, later) = std::mem::take(&mut *held)
                .into_iter()
                .partition(|held| open.as_ref() == Some(&held.session));
            *held = later;
            due
        };
        for held in due {
            sink(&held.run, &held.agent, &held.report);
        }
    }

    /// The run registry.
    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// Makes the runs this process starts from now on belong to `session` (their results are delivered to it only, see
    /// [`Registry::set_session`]), and adopts the orphans of that session (see [`Scope`]).
    pub fn set_session(&self, session: Option<&str>) {
        self.registry.set_session(session.map(str::to_owned));
        self.adopt(session);
    }

    /// Adopts the orphans of `session` in this process's scope: a restart's predecessor's runs too when this engine is one.
    fn adopt(&self, session: Option<&str>) {
        let scope = Scope {
            session,
            top_level: self.top_level,
            cwd: &self.cwd,
        };
        if self.restarted {
            self.registry.adopt_after_restart(scope);
        } else {
            self.registry.adopt_orphans(scope);
        }
    }

    /// The known agent definitions; a definition named `delegate` is always among them, inserted first when the list
    /// the runner was built with has none.
    pub fn agents(&self) -> &[AgentDef] {
        &self.agents
    }

    /// Held while what the parent has left is read and a part of it is given to a run.
    pub(crate) fn granting(&self) -> MutexGuard<'_, ()> {
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.grants);
        self.grants.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The spawn budget. Callers reserve spawns before [`Runner::launch`]; launching does not.
    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// The session's Leads flag (see [`Budget::leads`]): store the swarm mode here when it switches. The children
    /// started after the switch get the depth limit of that mode.
    pub fn swarm_leads(&self) -> &Arc<AtomicBool> {
        self.budget.leads()
    }

    /// Registers a queued run without an allocation (nothing reserved from a parent); see [`Runner::launch_with`].
    ///
    /// # Errors
    /// As [`Runner::launch_with`].
    pub fn launch(self: &Arc<Self>, req: LaunchRequest) -> Result<RunId> {
        self.launch_with(req, Limits::NONE)
    }

    /// Registers a queued run and starts its driver task; returns the run id at once. Must run on a tokio runtime.
    ///
    /// `allocation` is what the parent gives the run to spend, its subtree included: it is reserved from the parent
    /// while the run is live, and the run's spend returns the unused rest when it ends (see [`charge`]). The agent's own
    /// `budget` narrows it: the stricter limit of the two is kept on the run ([`RunNode::allocation`]). The child process
    /// gets what is left of it ([`Runner::child_budget`]).
    ///
    /// # Errors
    /// [`Error::UnknownAgent`] for an unknown agent name, [`Error::Budget`] when the allocation has a spent axis
    /// (`Some(0)`: no child may start), I/O errors creating the run directory.
    pub fn launch_with(self: &Arc<Self>, req: LaunchRequest, allocation: Limits) -> Result<RunId> {
        // The list's own `delegate`, not the vendored one: the host prepared it (its tools, `job` with `bash`), and a file
        // of the user's may replace it.
        let agent = agents::find(&self.agents, req.agent.as_deref().unwrap_or(DEFAULT_AGENT))?.clone();
        if let Some(axis) = spent_axis(&allocation) {
            return Err(Error::Budget(format!("parent run has no {axis} left")));
        }
        let limits = Limits::for_child(&agent.budget, &allocation);
        let depth = self.budget.depth() + 1;
        // The model the child runs on when it has one of its own (the tool's override first, then its agent's); `None`
        // when it inherits this process's model, which is what `command_for` passes (no `--model` then).
        let model = req.model.clone().or_else(|| agent.model.clone());
        let id = self
            .registry
            .add(
                self.parent.clone(),
                &agent.name,
                &req.task,
                depth,
                req.cwd.clone(),
                model,
                req.thinking,
                req.worktree,
            )?
            .id;
        self.registry.set_allocation(&id, Some(limits))?;
        let run = Arc::new(Run::new(agent, req.model.clone(), req.thinking, None));
        self.lock().insert(id.clone(), Arc::clone(&run));
        // The place in the active-run queue is taken here, in launch order, before the driver task can run.
        let slot = self.budget.request_slot();
        spawn(Arc::clone(self).drive(run, id.clone(), req, slot));
        Ok(id)
    }

    /// The budget the next child process of run `id` gets: what is left of its allocation after its spend. A revived
    /// run's new process counts from zero, so it gets only what is left.
    ///
    /// # Errors
    /// As [`Runner::prompt_limits`].
    pub fn child_budget(&self, id: &str) -> Result<Limits> {
        self.prompt_limits(id).map(|(left, _)| left)
    }

    /// The limits of a child's prompt that begins now, and the spend they are measured from (see [`left_of`]).
    ///
    /// # Errors
    /// [`Error::UnknownRun`]; [`Error::Budget`] when an allocated axis is spent (the run needs a top-up first).
    fn prompt_limits(&self, id: &str) -> Result<(Limits, Commitment)> {
        let node = self.registry.get(id).ok_or_else(|| Error::UnknownRun(id.into()))?;
        let spent = spent_of(&node);
        let left = left_of(node.allocation.unwrap_or_default(), spent);
        if let Some(axis) = spent_axis(&left) {
            return Err(Error::Budget(format!(
                "run {id} has no {axis} left in its allocation; top it up with action=budget, then reply"
            )));
        }
        Ok((left, spent))
    }

    /// The commitments of this process's runs as the budget checks read them (see [`Commitments`]).
    pub fn track_commitments(&self, commitments: &Commitments) {
        let registry = Arc::clone(&self.registry);
        commitments.set(move || total(&registry, charge));
        let registry = Arc::clone(&self.registry);
        commitments.set_spent(move || total(&registry, spent_of));
    }

    /// What run `id` has committed to its parent now (see [`charge`]); zero for an unknown run.
    pub fn charge_of(&self, id: &str) -> Commitment {
        self.registry.get(id).map(|n| charge(&n)).unwrap_or_default()
    }

    /// Sets run `id`'s allocation. A live child gets what the new allocation leaves at once, up or down (see
    /// [`Runner::push_budget`]); a run over its new allocation is stopped now (see [`Runner::over_allocation`]). A run
    /// with no live child gets its budget when it next starts.
    ///
    /// # Errors
    /// [`Error::UnknownRun`].
    pub async fn set_allocation(&self, id: &str, allocation: Limits) -> Result<()> {
        self.registry.set_allocation(id, Some(allocation))?;
        self.allocation_changed(id).await
    }

    /// Lets the run feel the allocation the registry has for it now (see [`Runner::set_allocation`]).
    ///
    /// # Errors
    /// [`Error::UnknownRun`].
    pub(crate) async fn allocation_changed(&self, id: &str) -> Result<()> {
        let run = self.run(id)?;
        if let Some(text) = self.over_allocation(id) {
            self.end(&run, id, RunStatus::Failed, text).await;
        } else {
            self.push_budget(&run, id);
            self.warn_allocation(&run, id).await;
        }
        Ok(())
    }

    /// The child of `run` while its process is live.
    fn live_child(run: &Run) -> Option<Arc<Child>> {
        let live = run.live();
        if live.ended { None } else { live.child.clone() }
    }

    /// Gives the live child of run `id` the limits its allocation leaves for its current prompt (see [`left_of`]). Read and
    /// sent under the run's lock, so the child's last limit is the registry's last allocation. A child whose stdin is closed is
    /// ending, and its pump ends the run, so a failed send is not reported.
    fn push_budget(&self, run: &Run, id: &str) {
        let live = run.live();
        let Some(child) = live.child.as_ref().filter(|_| !live.ended) else {
            return;
        };
        let Some(allocation) = self.registry.get(id).and_then(|n| n.allocation) else {
            return;
        };
        let _ = child.budget(&left_of(allocation, live.spent_at_prompt));
    }

    /// Sends the live child of run `id` its 80 % notice (see [`near_allocation`]) once per allocation: not again while
    /// the allocation is the one it was sent for. A run with no live child is asked again at its next spend.
    async fn warn_allocation(&self, run: &Run, id: &str) {
        let Some(node) = self.registry.get(id) else {
            return;
        };
        let Some(allocation) = node.allocation else {
            return;
        };
        if run.live().warned == Some(allocation) {
            return;
        }
        let Some(text) = near_allocation(&node, &allocation) else {
            return;
        };
        let Some(child) = Self::live_child(run) else {
            return;
        };
        if child.notice(&text).await.is_ok() {
            run.live().warned = Some(allocation);
        }
    }

    /// The reason run `id` is over its allocation, `None` while it is within it (or has none). Tokens and dollars are
    /// checked; the run's spend includes its subtree.
    fn over_allocation(&self, id: &str) -> Option<String> {
        let node = self.registry.get(id)?;
        let allocation = node.allocation?;
        if let Some(max) = allocation.max_tokens
            && node.spent_tokens() >= max
        {
            return Some(format!(
                "budget: tokens {}/{max} reached the allocation; reply after a top-up resumes it",
                node.spent_tokens()
            ));
        }
        if let Some(max) = allocation.max_cost_usd
            && node.spent_cost() >= max
        {
            return Some(format!(
                "budget: cost ${:.2}/${max:.2} reached the allocation; reply after a top-up resumes it",
                node.spent_cost()
            ));
        }
        None
    }

    /// Waits for the end of the run's current segment; returns at once when it has already ended.
    ///
    /// # Errors
    /// [`Error::UnknownRun`].
    pub async fn wait(&self, id: &str) -> Result<Segment> {
        let mut rx = self.run(id)?.segment.subscribe();
        let segment = rx.wait_for(Option::is_some).await.ok().and_then(|s| s.clone());
        segment.ok_or_else(|| Error::UnknownRun(id.into()))
    }

    /// Whether an answer to a question of run `id` can still reach it: it is working or waiting, it can be revived from
    /// its session, another live process has it, or its result is still to be delivered here. False for a run that was
    /// stopped, for a finished one whose session or working folder is gone, and for one this process cannot revive (a
    /// run an earlier process finished and delivered). For a run deeper in the tree, whether it has not ended.
    #[must_use]
    pub fn takes_reply(&self, id: &str) -> bool {
        let Ok(run) = self.run(id) else {
            return self.registry.live_below(id) || self.registry.may_come_back(id);
        };
        let found = run.found(&run.live());
        match found {
            Found::Stopped => false,
            Found::Finished(_) => self.can_revive(id),
            Found::Ending(_) | Found::Paused | Found::Working(_) => true,
        }
    }

    /// Whether a revival of run `id` would find what it needs: its session file (or its task, when it never started)
    /// and its working folder.
    fn can_revive(&self, id: &str) -> bool {
        self.registry.get(id).is_some_and(|node| {
            let cwd = node
                .worktree
                .as_ref()
                .map_or_else(|| node.cwd.clone(), |w| worktree::dir_in(w, &node.cwd));
            self.revival_prompt(id, &node, "").is_ok() && cwd.is_dir()
        })
    }

    /// Whether [`Runner::reply`] would revive run `id` (start a child on it again) rather than prompt a live child. The
    /// subagent tool checks a revival's model as it checks a spawn's.
    #[must_use]
    pub fn revives(&self, id: &str) -> bool {
        let Ok(run) = self.run(id) else {
            return false;
        };
        let live = run.live();
        matches!(run.found(&live), Found::Finished(_) | Found::Ending(_))
    }

    /// Answers a waiting or interrupted run with a new prompt, or steers a working one. A paused run first waits
    /// (status `Queued`) for an active-run slot; when another reply resumes it meanwhile, this one steers it. A finished run
    /// (done or failed), or an interrupted run with no child (its owner process ended), is revived with the message (see
    /// [`Runner::revive`]). A run that is ending is first waited for: its child still has the session file.
    ///
    /// Cancelling the returned future leaves the run as it was: nothing of the run changes before the slot is held, and a
    /// revival cut after that is undone (see [`Claim`]).
    ///
    /// # Errors
    /// [`Error::UnknownRun`]; [`Error::Child`] when the run has no live child, has ended meanwhile or the child cannot
    /// be reached; when a stopped run is asked to resume, or a finished run cannot be revived.
    pub async fn reply(self: &Arc<Self>, id: &str, text: &str) -> Result<()> {
        self.reply_or_steer(id, text).await.map(drop)
    }

    /// [`Runner::reply`], which also says what became of the text: `true` when it began a segment of the run, whose result
    /// nobody may wait for yet; `false` when it steered a working run, which has its caller. Only the reply knows: a run
    /// whose child is still being stopped is shown as running.
    ///
    /// # Errors
    /// As [`Runner::reply`].
    pub async fn reply_or_steer(self: &Arc<Self>, id: &str, text: &str) -> Result<bool> {
        self.reply_admitted(id, text, &|| Ok(())).await
    }

    /// [`Runner::reply_or_steer`] with `admit`, which says whether the parent has what a revival takes back from it. It is
    /// asked where the run is taken, so two replies are not both given the same rest.
    pub(crate) async fn reply_admitted(
        self: &Arc<Self>,
        id: &str,
        text: &str,
        admit: &(dyn Fn() -> std::result::Result<(), String> + Sync),
    ) -> Result<bool> {
        let run = self.run(id)?;
        // From here on: a stop that comes while this reply waits for a slot ends the wait.
        let called_off = run.called_off.subscribe();
        let mut segment = run.segment.subscribe();
        loop {
            segment.mark_unchanged();
            let found = run.found(&run.live());
            // Not taken: the run became something else during a wait, so the reply looks again.
            let began = match found {
                Found::Ending(round) => {
                    run.round_over(round).await;
                    None
                }
                Found::Stopped => {
                    return Err(Error::Child(format!(
                        "run {id} was stopped and cannot be resumed; start a new run instead"
                    )));
                }
                Found::Finished(_) => self
                    .revive(&run, id, text, admit, called_off.clone())
                    .await?
                    .then_some(true),
                Found::Paused => self.resume(&run, id, text).await?.then_some(true),
                Found::Working(None) => return self.steer(id, text).await.map(|()| false),
                Found::Working(Some(child)) => steer_or_wait(&child, text, &mut segment).await?.then_some(false),
            };
            if let Some(began) = began {
                return Ok(began);
            }
        }
    }

    /// Prompts the child of a paused run with `text`, once the run has an active-run slot. `false` when the run is not paused
    /// any more by then.
    async fn resume(&self, run: &Run, id: &str, text: &str) -> Result<bool> {
        // A spent allocation is refused at once, not after the wait for a slot.
        self.prompt_limits(id)?;
        let mut segment = run.segment.subscribe();
        // Held to the end of this function: by then the run is `Running`, so the guard restores nothing.
        let _queued = SlotWait::begin(&self.registry, run, id)?;
        // Another reply may take the run while this one waits: the run then holds the slot this one waits for.
        let slot = tokio::select! {
            biased;
            _ = segment.wait_for(|s| s.as_ref().is_none_or(|s| s.status.is_final())) => None,
            slot = self.budget.slot() => Some(slot),
        };
        let mut live = run.live();
        if live.ended {
            return Err(Error::Child(format!("run {id} has ended")));
        }
        let paused = matches!(run.found(&live), Found::Paused);
        // The child it has now: the one from before the wait may have been replaced.
        let (Some(slot), Some(child), true) = (slot, live.child.clone(), paused) else {
            return Ok(false);
        };
        // Read now: the allocation may have changed during the wait.
        let (left, spent) = self.prompt_limits(id)?;
        live.interrupted = false;
        live.slot = Some(slot);
        live.spent_at_prompt = spent;
        let _ = self.registry.set_status(id, RunStatus::Running);
        run.segment.send_replace(None);
        // Under the lock, so the steer of a reply that comes second is behind this prompt.
        child.resume(&left, text)?;
        Ok(true)
    }

    /// Revives a finished run from its session file: a new child resumes the conversation with `text`, and the run
    /// works again under the same id. Its next segment is what [`Runner::wait`] returns then. A run that never started
    /// (no child was ever made, so it has no session file) starts from its task file instead, with `text` after the task.
    /// `false` when the run is not a finished one any more once it has a slot (another reply took it).
    ///
    /// # Errors
    /// [`Error::Child`] when the run's session file was never written and it has no task to start from, or its working
    /// directory is gone (the run cannot be resumed), or when the child cannot be started, or the run is stopped while
    /// this waits; [`Error::Budget`] when `admit` refuses. The run stays as it was then.
    async fn revive(
        self: &Arc<Self>,
        run: &Arc<Run>,
        id: &str,
        text: &str,
        admit: &(dyn Fn() -> std::result::Result<(), String> + Sync),
        mut called_off: watch::Receiver<()>,
    ) -> Result<bool> {
        let node = self.registry.get(id).ok_or_else(|| Error::UnknownRun(id.into()))?;
        let (prompt, fresh) = self.revival_prompt(id, &node, text)?;
        let cwd = node
            .worktree
            .as_ref()
            .map_or_else(|| node.cwd.clone(), |w| worktree::dir_in(w, &node.cwd));
        if !cwd.is_dir() {
            return Err(Error::Child(format!(
                "run {id} cannot be resumed: its working directory {} is gone",
                cwd.display()
            )));
        }
        // The slot first, as in `reply`: a revival that stops waiting for it leaves the finished run as it was.
        let mut segment = run.segment.subscribe();
        // Shown `Queued`, the run is charged its whole allocation again: checked and taken in one step (see `granting`).
        let _queued = {
            let _granting = self.granting();
            admit().map_err(Error::Budget)?;
            SlotWait::begin(&self.registry, run, id)?
        };
        let stopped = || Error::Child(format!("run {id} has ended"));
        // Another reply may revive the run while this one waits, for the slot that run then holds: this one steers it.
        let slot = tokio::select! {
            biased;
            _ = called_off.changed() => return Err(stopped()),
            _ = segment.wait_for(Option::is_none) => None,
            slot = self.budget.slot() => Some(slot),
        };
        let Some(slot) = slot else {
            return Ok(false);
        };
        // Claim the run under its lock: the end segment goes, so a concurrent reply finds no finished run. Only a run that has
        // no child, and none that is still being stopped, is claimed.
        let claim = {
            let mut live = run.live();
            let Found::Finished(prev) = run.found(&live) else {
                return Ok(false);
            };
            // Stopped between the slot and here.
            if called_off.has_changed().unwrap_or(true) {
                return Err(stopped());
            }
            live.ended = false;
            live.slot = Some(slot);
            live.round += 1;
            // Of the child before: an interrupt it never answered.
            live.interrupted = false;
            run.segment.send_replace(None);
            Claim {
                runner: self,
                run,
                id,
                round: live.round,
                prev: Some(prev),
            }
        };
        let round = claim.round;
        self.registry.claim(id)?;
        // From here on the last report is not this work's: an engine that dies now leaves a run that was cut off.
        self.registry.write_output(id, RunStatus::Running, "")?;
        // A run that never started makes its worktree now, as its first start would (see `start`). The worktree of one that
        // did was unlocked when it ended: it is locked again, so no pruning removes it under the new child.
        let (cwd, wt) = if fresh {
            self.fresh_place(id, &node).await?
        } else {
            if let Some(info) = &node.worktree {
                let _ = worktree::relock(info, id).await;
            }
            (cwd, node.worktree.clone())
        };
        let started = self.restart(run, id, round, &cwd, &prompt).await?;
        claim.keep();
        let Some((child, rx)) = started else {
            // Stopped meanwhile; that stop may have come before the worktree was locked.
            if let Some(info) = &wt {
                let _ = worktree::unlock(info).await;
            }
            return Err(Error::Child(format!("run {id} has ended")));
        };
        let (this, run, id) = (Arc::clone(self), Arc::clone(run), id.to_owned());
        spawn(async move { this.pump(&run, &id, round, child, rx).await });
        Ok(true)
    }

    /// Where a fresh revival works: the worktree the run already made when its folder exists (a run that failed after the
    /// worktree was made has no session file, so it is fresh too), else a new worktree as its first start would make.
    async fn fresh_place(&self, id: &str, node: &RunNode) -> Result<(PathBuf, Option<WorktreeInfo>)> {
        if let Some(info) = node
            .worktree
            .clone()
            .filter(|info| worktree::dir_in(info, &node.cwd).is_dir())
        {
            let _ = worktree::relock(&info, id).await;
            return Ok((worktree::dir_in(&info, &node.cwd), Some(info)));
        }
        self.prepare_cwd(id, &node.cwd, self.registry.worktree_requested(id))
            .await
    }

    /// What a revived run is sent for the reply `text`, and whether that is its first start: a run that never had a child has no
    /// session file to go on from.
    fn revival_prompt(&self, id: &str, node: &RunNode, text: &str) -> Result<(String, bool)> {
        let session = self.registry.session_path(id);
        if session.is_file() {
            return Ok((text.to_owned(), false));
        }
        match self.registry.task_of(id) {
            Some(task) if node.pid.is_none() => Ok((task_prompt(&task, text), true)),
            _ => Err(Error::Child(format!(
                "run {id} cannot be resumed: it stopped before its first model call, so its session file {} was never written; start a new run instead",
                session.display()
            ))),
        }
    }

    /// Starts the child of a revived run in `cwd` and sends it `text`. `None` when the run was stopped meanwhile.
    async fn restart(&self, run: &Run, id: &str, round: u64, cwd: &Path, text: &str) -> Result<Option<Started>> {
        if run.live().is_over(round) {
            return Ok(None);
        }
        let Some((child, rx)) = self.spawn_child(run, id, round, cwd, None).await? else {
            return Ok(None);
        };
        child.prompt(text).await?;
        Ok(Some((child, rx)))
    }

    /// Puts back the finished segment `prev` of a run whose revival failed, once the child it may have started has stopped
    /// and its worktree is unlocked again. A run that was stopped meanwhile keeps that end.
    fn unclaim(&self, run: &Arc<Run>, id: &str, round: u64, prev: Segment) {
        let (child, guard) = {
            let mut live = run.live();
            if live.is_over(round) {
                return;
            }
            live.ended = true;
            live.slot = None;
            (live.child.take(), live.guard.take())
        };
        let restore = move |registry: &Registry, run: &Run, id: &str| {
            let _live = run.live();
            let _ = registry.write_output(id, prev.status, &prev.text);
            let _ = registry.set_status(id, prev.status);
            run.segment.send_replace(Some(prev));
            run.over.send_replace(round + 1);
        };
        let worktree = self.registry.get(id).and_then(|n| n.worktree);
        if child.is_none() && worktree.is_none() {
            return restore(&self.registry, run, id);
        }
        let (registry, run, id) = (Arc::clone(&self.registry), Arc::clone(run), id.to_owned());
        spawn(async move {
            if let Some(child) = child {
                child.stop().await;
            }
            drop(guard);
            if let Some(info) = worktree {
                let _ = worktree::unlock(&info).await;
            }
            restore(&registry, &run, &id);
        });
    }

    /// The directory a run's child works in, and its worktree when `worktree` asks for one: the worktree is created from
    /// `cwd` and recorded on the run.
    async fn prepare_cwd(&self, id: &str, cwd: &Path, worktree: bool) -> Result<(PathBuf, Option<WorktreeInfo>)> {
        if !worktree {
            return Ok((cwd.to_path_buf(), None));
        }
        let (info, path) = worktree::create(cwd, id).await?;
        self.registry.set_worktree(id, info.clone())?;
        Ok((path, Some(info)))
    }

    /// Sends a steering message to a working run.
    ///
    /// # Errors
    /// [`Error::UnknownRun`]; [`Error::Child`] when the run is not working.
    pub async fn steer(&self, id: &str, text: &str) -> Result<()> {
        if self.working(id)?.1.steer(text).await? {
            return Ok(());
        }
        Err(Error::Child(format!("run {id} is not working")))
    }

    /// Aborts a working run's turn; the child stays alive and the segment ends `Interrupted`.
    ///
    /// # Errors
    /// [`Error::UnknownRun`]; [`Error::Child`] when the run is not working.
    pub async fn interrupt(&self, id: &str) -> Result<()> {
        let (run, child) = self.working(id)?;
        run.live().interrupted = true;
        child.abort().await
    }

    /// What the child of run `id` said last, while it waits for its own job: the report nobody has been given yet.
    pub(crate) fn held_reply(&self, id: &str) -> Option<String> {
        Self::live_child(&*self.run(id).ok()?)?.held_reply()
    }

    /// Stops a run for good: stops its child and ends it `Stopped` with its last activity. A no-op for ended runs.
    ///
    /// # Errors
    /// [`Error::UnknownRun`].
    pub async fn stop(&self, id: &str) -> Result<()> {
        let run = self.run(id)?;
        self.halt(&run, id, None, "stopped").await;
        Ok(())
    }

    /// Stops all runs for an engine exit (quit, a stop signal, a restart), in parallel: each live run is suspended (see
    /// [`Runner::suspend`]). A run that a waiting reply takes up again meanwhile is suspended again: none is left when this
    /// returns.
    pub async fn stop_all(self: &Arc<Self>) {
        loop {
            // Before any slot is freed: a reply that waits to revive a finished run must not get one.
            for run in self.lock().values() {
                run.call_off();
            }
            let mut left: Vec<(RunId, Arc<Run>)> = self
                .lock()
                .iter()
                .map(|(id, run)| (id.clone(), Arc::clone(run)))
                .collect();
            left.retain(|(_, run)| !run.is_over());
            if left.is_empty() {
                return;
            }
            self.suspend_all(left.into_iter().map(|(id, _)| id).collect()).await;
        }
    }

    /// Suspends the runs `ids` at the same time (see [`Runner::suspend`]). All of them are suspended, also when the caller
    /// goes away meanwhile.
    pub(crate) async fn suspend_all(self: &Arc<Self>, ids: Vec<RunId>) {
        let suspending: Vec<oneshot::Receiver<()>> = ids
            .into_iter()
            .map(|id| {
                let this = Arc::clone(self);
                spawn(async move {
                    let _ = this.suspend(&id).await;
                })
            })
            .collect();
        for suspended in suspending {
            let _ = suspended.await;
        }
    }

    /// Suspends a run: its child is stopped and the run ends `interrupted` with [`EXIT_TEXT`], so a reply resumes it from
    /// its session after the next start (see [`Registry::adopt_orphans`]). Used when the engine exits and when the call
    /// that launched the run is aborted. A run that had ended already is left as it is. An explicit [`Runner::stop`] ends a
    /// run `stopped` instead.
    ///
    /// # Errors
    /// [`Error::UnknownRun`].
    pub async fn suspend(&self, id: &str) -> Result<()> {
        let run = self.run(id)?;
        self.end(&run, id, RunStatus::Interrupted, EXIT_TEXT.to_owned()).await;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<RunId, Arc<Run>>> {
        #[cfg(test)]
        spidair_testkit::race::before_lock(&self.runs);
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, id: &str) -> Result<Arc<Run>> {
        let mut runs = self.lock();
        if let Some(run) = runs.get(id) {
            return Ok(Arc::clone(run));
        }
        // A run adopted from a dead process (see `Registry::adopt_orphans`) has no live state yet: it gets an interrupted
        // segment and its agent's definition here, so a reply can revive it from its session.
        let node = self
            .registry
            .get(id)
            .filter(|n| {
                matches!(
                    n.status,
                    RunStatus::Interrupted | RunStatus::Done | RunStatus::Failed | RunStatus::Stopped
                )
            })
            .ok_or_else(|| Error::UnknownRun(id.into()))?;
        let def = agents::find(&self.agents, &node.agent)?.clone();
        let end = Segment {
            id: id.to_owned(),
            status: node.status,
            text: node.activity,
        };
        let run = Arc::new(Run::new(def, node.model, node.thinking, Some(end)));
        runs.insert(id.to_owned(), Arc::clone(&run));
        Ok(run)
    }

    /// The run and its child when it is working: a live child, a slot and no ended segment.
    fn working(&self, id: &str) -> Result<(Arc<Run>, Arc<Child>)> {
        let run = self.run(id)?;
        let child = {
            let live = run.live();
            live.child.clone().filter(|_| live.slot.is_some())
        };
        match child {
            Some(child) if run.segment.borrow().is_none() => Ok((run, child)),
            _ if self.registry.get(id).is_some_and(|n| n.status == RunStatus::Queued) => Err(Error::Child(format!(
                "run {id} is queued: it waits for a free active-run slot and has not started, so it takes no steer yet"
            ))),
            _ => Err(Error::Child(format!("run {id} is not working"))),
        }
    }

    /// The driver task of one run: waits for its active-run slot, starts the child and pumps until the run has ended.
    async fn drive(self: Arc<Self>, run: Arc<Run>, id: RunId, req: LaunchRequest, slot: SlotRequest) {
        let slot = slot.wait().await;
        {
            let mut live = run.live();
            // Suspended while it was queued: a reply may have revived it since, and that revival starts the child.
            if live.is_over(FIRST) {
                return;
            }
            live.slot = Some(slot);
        }
        match self.start(&run, &id, &req).await {
            Ok(Some((child, rx))) => self.pump(&run, &id, FIRST, child, rx).await,
            Ok(None) => {}
            Err(e) => {
                self.end_round(&run, &id, Some(FIRST), RunStatus::Failed, e.to_string())
                    .await;
            }
        }
    }

    /// Creates the worktree, starts the child and sends the task. `None` when the run was stopped meanwhile.
    async fn start(&self, run: &Run, id: &str, req: &LaunchRequest) -> Result<Option<Started>> {
        let (cwd, wt) = self.prepare_cwd(id, &req.cwd, req.worktree).await?;
        let Some((child, rx)) = self.spawn_child(run, id, FIRST, &cwd, wt.as_ref()).await? else {
            return Ok(None);
        };
        child.prompt(&req.task).await?;
        Ok(Some((child, rx)))
    }

    /// Starts the child process of run `id` in `cwd` on the run's session file, and records it as the run's child.
    /// Its events come back on the receiver. `None` when the run ended meanwhile (the child is stopped again). A process that
    /// still has the session file is waited for: that of a start whose round is over, say.
    async fn spawn_child(
        &self,
        run: &Run,
        id: &str,
        round: u64,
        cwd: &Path,
        wt: Option<&WorktreeInfo>,
    ) -> Result<Option<Started>> {
        // The budget first: a run whose allocation is spent starts no child. Then the limits and ids (see `spawn_env`),
        // and the broker variable: empty when the hook gives none, an empty one and not an inherited one.
        let (budget, spent) = self.prompt_limits(id)?;
        let depth = self.budget.depth() + 1;
        let mut env = spawn_env(depth, id, &budget, self.budget.limit(), run.def.long_cache);
        env.push((MCP_BROKER_ENV.to_owned(), String::new()));
        let setup = match &self.child_hook {
            Some(hook) => hook(&run.def).await,
            None => ChildSetup::default(),
        };
        env.extend(setup.env);
        {
            let mut live = run.live();
            if !live.is_over(round) {
                live.guard = setup.guard;
            }
        }
        let session = self.registry.session_path(id);
        // Call, then the agent's own `model:`, then the `subagents.defaultModel` the `/model` panel set; the same
        // order the tool checks the choice in (`child_model`).
        let model = child_model(
            run.model.as_deref(),
            Some(&run.def),
            self.settings.default_model.as_deref(),
        );
        let def = prompt_for_level(
            &run.def,
            self.budget.may_spawn(self.budget.depth() + 1),
            self.budget.limit(),
        );
        let cmd = command_for(
            &self.settings.child_command,
            &def,
            model,
            run.thinking,
            cwd,
            env,
            &session,
        )?;
        if let Some(place) = run.place_for(round).await {
            let (child, rx) = Child::spawn_in(place, cmd, Some(self.registry.events_path(id))).await?;
            let child = Arc::new(child);
            if self.took(run, id, round, &child, spent)? {
                return Ok(Some((child, rx)));
            }
            child.stop().await;
        }
        // A stop that came while the worktree was being created found no worktree to unlock: unlock it here.
        if let Some(info) = wt {
            let _ = worktree::unlock(info).await;
        }
        Ok(None)
    }

    /// Records `child` as the child of run `id`, whose spend was `spent` when it was started. `false` when round `round` is over.
    fn took(&self, run: &Run, id: &str, round: u64, child: &Arc<Child>, spent: Commitment) -> Result<bool> {
        let mut live = run.live();
        if live.is_over(round) {
            return Ok(false);
        }
        live.child = Some(Arc::clone(child));
        live.spent_at_prompt = spent;
        // With the child, under the lock: a stop that comes now finds both, and its status is the last one.
        self.registry.set_pid(id, child.pid())?;
        self.registry.set_status(id, RunStatus::Running)?;
        Ok(true)
    }

    /// Feeds the child's events to the registry and ends segments until the run has ended for good (even when the
    /// child never reports its exit). A child that a reply replaced (see [`Runner::reply`]) no longer reports for the run.
    async fn pump(
        &self,
        run: &Arc<Run>,
        id: &str,
        round: u64,
        child: Arc<Child>,
        mut rx: mpsc::UnboundedReceiver<ChildEvent>,
    ) {
        let mut timeout = RunningTimeout::new(self.timeout);
        let mut segment = run.segment.subscribe();
        loop {
            let paused = self
                .registry
                .get(id)
                .is_some_and(|n| matches!(n.status, RunStatus::Waiting | RunStatus::Interrupted));
            let deadline = timeout.next_deadline(paused);
            // In this order, so that what a race test finds depends on its schedule only, and no flood of events holds up an end.
            let event = tokio::select! {
                biased;
                () = ended(&mut segment) => return,
                () = expiry(deadline) => {
                    let minutes = timeout.minutes();
                    return self.halt(run, id, Some(round), &format!("timed out after {minutes} min")).await;
                }
                event = rx.recv() => event,
            };
            if !is_current(run, &child) {
                return;
            }
            let Some(event) = event else {
                return self
                    .end_round(run, id, Some(round), RunStatus::Failed, "child events ended".into())
                    .await;
            };
            let spend = matches!(event, ChildEvent::Usage { .. } | ChildEvent::Subtree(_));
            let _ = self.registry.apply(id, &event);
            if let ChildEvent::Report(report) = &event {
                self.report(id, &run.def.name, report);
            }
            if spend && let Some(text) = self.over_allocation(id) {
                return self.end_round(run, id, Some(round), RunStatus::Failed, text).await;
            }
            if spend {
                self.warn_allocation(run, id).await;
            }
            match event {
                ChildEvent::Idle { text, is_error } => self.idle(run, id, round, text, is_error).await,
                ChildEvent::Exited { code, stderr_tail } => {
                    let code = code.map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
                    let text = format!("child exited with {code}\n{}", stderr_tail.trim_end());
                    return self.end_round(run, id, Some(round), RunStatus::Failed, text).await;
                }
                _ => {}
            }
        }
    }

    /// Hands a child's report to the inbox sink of the session it belongs to, if that sink is set; else holds it for
    /// that session. A sink set for another session (between a switch's two calls) is not used for it.
    fn report(&self, id: &str, agent: &str, report: &Report) {
        // Written now, a question of a session that is not open would show up in another conversation's inbox.
        let target = self
            .registry
            .run_session(id)
            .flatten()
            .or_else(|| self.registry.open_session());
        let slot = self.inbox.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(slot) = slot.filter(|slot| slot.session == target) else {
            let Some(session) = target else {
                return;
            };
            let held = HeldReport {
                session,
                run: id.to_owned(),
                agent: agent.to_owned(),
                report: report.clone(),
            };
            let mut reports = self.held_reports.lock().unwrap_or_else(PoisonError::into_inner);
            if reports.iter().filter(|other| other.session == held.session).count() >= HELD_PER_SESSION
                && let Some(oldest) = reports.iter().position(|other| other.session == held.session)
            {
                let dropped = reports.remove(oldest);
                spidair_types::log_line(&format!(
                    "subagent report of run {} ({}) dropped for session {}: more than {HELD_PER_SESSION} reports wait for a session that has not been opened (a question may be lost)",
                    dropped.run, dropped.agent, dropped.session
                ));
            }
            reports.push(held);
            return;
        };
        (slot.sink)(id, agent, report);
    }

    /// Ends the segment for an idle child: question, interruption, error or final report.
    async fn idle(&self, run: &Arc<Run>, id: &str, round: u64, text: String, is_error: bool) {
        // The segment has ended: only a reply makes the run work again, not a paused child that goes on by itself.
        if run.segment.borrow().is_some() {
            return;
        }
        let interrupted = std::mem::take(&mut run.live().interrupted);
        if let Some(question) = self.registry.get(id).and_then(|n| n.question) {
            let text = format!("{} ({id}) asks: {question}", run.def.name);
            self.pause(run, id, round, RunStatus::Waiting, text);
        } else if interrupted {
            let text = format!("interrupted\n{text}").trim_end().to_owned();
            self.pause(run, id, round, RunStatus::Interrupted, text);
        } else if is_error {
            self.end_round(run, id, Some(round), RunStatus::Failed, text).await;
        } else {
            self.end_round(run, id, Some(round), RunStatus::Done, text).await;
        }
    }

    /// Stops the run with `reason` and its last activity.
    async fn halt(&self, run: &Arc<Run>, id: &str, of: Option<u64>, reason: &str) {
        let activity = self.registry.get(id).map(|n| n.activity).unwrap_or_default();
        let text = format!("{reason}; last activity: {activity}");
        self.end_round(run, id, of, RunStatus::Stopped, text).await;
    }

    /// Ends the run for good: marks it ended, stops its child, frees its slot and guard, unlocks its worktree, then
    /// publishes the segment. Only the first end counts; a later one returns once the first has stopped the child, so
    /// that no caller (a `stop_all` on exit, say) returns while the child still runs.
    ///
    /// The work is a task of its own, so an end goes through when its caller is dropped: the agent drops a tool call half a
    /// second after an abort, and a child may take the whole stop grace. A run left half ended would be `running` for good,
    /// and every later end of it (the engine's exit) would wait for ever.
    async fn end(&self, run: &Arc<Run>, id: &str, status: RunStatus, text: String) {
        self.end_round(run, id, None, status, text).await;
    }

    /// [`Runner::end`] for what only knows round `of` of the run (see [`Live::round`]): nothing when the run has been taken up
    /// again since.
    async fn end_round(&self, run: &Arc<Run>, id: &str, of: Option<u64>, status: RunStatus, text: String) {
        let (taken, round) = {
            let mut live = run.live();
            if of.is_some_and(|round| round != live.round) {
                return;
            }
            // An end from outside, not one of the run's own.
            if of.is_none() {
                run.call_off();
            }
            let taken = if live.ended {
                None
            } else {
                live.ended = true;
                Some((live.child.take(), live.slot.take(), live.guard.take()))
            };
            (taken, live.round)
        };
        let Some((child, slot, guard)) = taken else {
            return run.round_over(round).await;
        };
        // A child that waits for its job has a report that no event has carried yet.
        let text = match child.as_ref().and_then(|child| child.held_reply()) {
            Some(reply) => format!("{text}\n\nIts last reply was:\n{reply}"),
            None => text,
        };
        let (registry, run, id) = (Arc::clone(&self.registry), Arc::clone(run), id.to_owned());
        let ending = spawn(async move {
            if let Some(child) = child {
                child.stop().await;
                registry.child_stopped(&id);
            }
            // A start that was under way has a process the run does not know of yet: it stops it, and that is waited for too.
            drop(run.place().await);
            drop(guard);
            drop(slot);
            let text = leave_worktree(registry.get(&id).and_then(|n| n.worktree), status, text).await;
            // Both under the lock: a reply finds the run ending until its end is published.
            let mut live = run.live();
            write_segment(&registry, &run, &mut live, &id, status, text);
            run.over.send_replace(round + 1);
        });
        let _ = ending.await;
    }

    /// Publishes a paused (non-final) segment, which frees the run's slot; one of an ended run is dropped.
    fn pause(&self, run: &Run, id: &str, round: u64, status: RunStatus, text: String) {
        let mut live = run.live();
        if !live.is_over(round) {
            write_segment(&self.registry, run, &mut live, id, status, text);
        }
    }

    /// Kills the children of this runner's runs now and marks the runs ended (see [`kill_children_for_restart`]).
    fn kill_children(&self) -> usize {
        let runs: Vec<Arc<Run>> = self.lock().values().cloned().collect();
        let mut killed = 0;
        for run in runs {
            let mut live = run.live();
            // A run that is ending already has its own task for its child.
            if live.ended {
                continue;
            }
            live.ended = true;
            if let Some(child) = live.child.take() {
                child.kill_now();
                killed += 1;
            }
            // Nothing is left to wait for: an exit after a restart that failed does not hang on the run.
            run.over.send_replace(live.round + 1);
        }
        killed
    }
}

/// The end of a run's use of its worktree `info`, when it has one: a finished run's report gets the list of what it
/// left there (made where the run takes no more steers, as it takes as long as `git status` does), and the worktree's
/// lock goes, so pruning judges it by the normal rules. A failed unlock leaves a lock of this live pid until the process
/// exits; pruning then clears it as stale.
async fn leave_worktree(info: Option<WorktreeInfo>, status: RunStatus, text: String) -> String {
    let Some(info) = info else {
        return text;
    };
    let text = if status == RunStatus::Done {
        let summary = worktree::summary(&info).await.unwrap_or_else(|e| e.to_string());
        format!("{text}\n\n{summary}")
    } else {
        text
    };
    let _ = worktree::unlock(&info).await;
    text
}

/// Sets the run's segment: the output file, the status and the waiters, and frees its slot. The caller holds the run's
/// live part and has checked that the segment may be published.
fn write_segment(registry: &Registry, run: &Run, live: &mut Live, id: &str, status: RunStatus, text: String) {
    live.slot = None;
    let _ = registry.write_output(id, status, &text);
    let _ = registry.set_status(id, status);
    run.segment.send_replace(Some(Segment {
        id: id.to_owned(),
        status,
        text,
    }));
}

/// A finished run that a reply is reviving. Dropped before [`Claim::keep`] (the revival failed, or its caller went away),
/// it puts the finished segment back (see [`Runner::unclaim`]).
struct Claim<'a> {
    runner: &'a Runner,
    run: &'a Arc<Run>,
    id: &'a str,
    /// The round the revival began (see [`Live::round`]).
    round: u64,
    prev: Option<Segment>,
}

impl Claim<'_> {
    /// The run works again, or was stopped meanwhile: the finished segment is not put back.
    fn keep(mut self) {
        self.prev = None;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            self.runner.unclaim(self.run, self.id, self.round, prev);
        }
    }
}

/// Kills the children of every runner of this process before the engine `exec`s over itself (a restart). Nothing may keep
/// writing a session the new engine resumes. The runs end without a status here (they are marked `ended` first, so a
/// child's exit writes nothing): the new engine reports each one interrupted as it adopts its record (see
/// [`Registry::adopt_after_restart`]).
pub fn kill_children_for_restart() -> usize {
    let runners: Vec<Arc<Runner>> = LIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    runners.iter().map(|runner| runner.kill_children()).sum()
}

/// Stops every run of every runner of this process, the way the top-level process does when it exits: no child
/// process outlives it. Runners are stopped one after another; each stop is bounded by the child's stop grace. The runs
/// end `interrupted` (see [`Runner::stop_all`]).
pub async fn stop_live() {
    let runners: Vec<Arc<Runner>> = LIVE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for runner in runners {
        runner.stop_all().await;
    }
}

/// The prompt of a run started from its task (see [`Runner::revive`]): the task, then the reply that revived it, if any.
fn task_prompt(task: &str, reply: &str) -> String {
    if reply.trim().is_empty() {
        task.to_owned()
    } else {
        format!("{task}\n\n{reply}")
    }
}

/// Whether `child` is the run's current child (see [`Runner::pump`]): not once the run has ended or was taken up again.
fn is_current(run: &Run, child: &Arc<Child>) -> bool {
    run.live()
        .child
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, child))
}

/// Waits until the segment is final: the run has ended for good.
async fn ended(segment: &mut watch::Receiver<Option<Segment>>) {
    let _ = segment
        .wait_for(|s| s.as_ref().is_some_and(|s| s.status.is_final()))
        .await;
}

/// The work timeout of a run's pump: counts the time the child works, not the time the run waits for an answer (Waiting
/// or Interrupted).
struct RunningTimeout {
    total: Option<Duration>,
    left: Option<Duration>,
    paused: bool,
    since: Instant,
}

impl RunningTimeout {
    fn new(total: Option<Duration>) -> Self {
        Self {
            total,
            left: total,
            paused: false,
            since: Instant::now(),
        }
    }

    /// Records the start of one pass of the pump: adds the time since the last pass to what is used while the run was
    /// not paused, then returns when the timeout runs out (`None` while paused or without a timeout).
    fn next_deadline(&mut self, paused: bool) -> Option<Instant> {
        if !self.paused
            && let Some(left) = self.left.as_mut()
        {
            *left = left.saturating_sub(self.since.elapsed());
        }
        self.paused = paused;
        self.since = Instant::now();
        if paused {
            None
        } else {
            self.left.map(|left| self.since + left)
        }
    }

    /// The timeout as whole minutes, for the message of a run timed out.
    fn minutes(&self) -> u64 {
        self.total.unwrap_or_default().as_secs() / 60
    }
}

/// Sleeps until `deadline`, forever without one.
async fn expiry(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod race;

#[cfg(all(test, unix))]
#[path = "runner/ending_tests.rs"]
mod ending_tests;
#[cfg(test)]
mod held_tests;

#[cfg(test)]
#[path = "runner/revive_worktree_tests.rs"]
mod revive_worktree_tests;
#[cfg(test)]
#[path = "runner/timeout_tests.rs"]
mod timeout_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child::tests::{allow_spending, fake_program};
    use spidair_budget::Limits;
    use std::path::Path;
    use std::process::Command as StdCommand;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    const LONG: Duration = Duration::from_secs(20);

    fn settings(max_active_runs: usize) -> Settings {
        Settings {
            max_active_runs,
            child_command: fake_program("rpc"),
            ..Settings::default()
        }
    }

    fn runner(dir: &Path, max_active_runs: usize, timeout: Option<Duration>) -> Arc<Runner> {
        let worker = AgentDef {
            name: "worker".into(),
            inherit_project_context: true,
            inherit_skills: true,
            ..AgentDef::default()
        };
        Runner::with_timeout(
            settings(max_active_runs),
            vec![worker],
            dir.join("runs"),
            dir.to_path_buf(),
            0,
            timeout,
            None,
            None,
        )
    }

    fn req(task: &str, cwd: &Path) -> LaunchRequest {
        LaunchRequest {
            agent: None,
            task: task.into(),
            cwd: cwd.to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        }
    }

    async fn wait(r: &Runner, id: &str) -> Segment {
        tokio::time::timeout(LONG, r.wait(id)).await.unwrap().unwrap()
    }

    async fn until_status(r: &Runner, id: &str, status: RunStatus) {
        let mut rx = r.registry().subscribe();
        let reached = rx.wait_for(|_| r.registry().get(id).is_some_and(|n| n.status == status));
        tokio::time::timeout(LONG, reached).await.unwrap().unwrap();
    }

    fn status(r: &Runner, id: &str) -> RunStatus {
        r.registry().get(id).unwrap().status
    }

    /// A runner whose `worker` agent has `budget` as its own limits.
    fn runner_with_budget(dir: &Path, budget: Limits) -> Arc<Runner> {
        let worker = AgentDef {
            name: "worker".into(),
            budget,
            ..AgentDef::default()
        };
        Runner::with_timeout(
            settings(4),
            vec![worker],
            dir.join("runs"),
            dir.to_path_buf(),
            0,
            None,
            None,
            None,
        )
    }

    #[tokio::test]
    async fn child_limits_are_the_agent_budget_narrowed_by_the_parent_remainder() {
        let dir = tempfile::tempdir().unwrap();
        let own = Limits {
            max_turns: Some(5),
            max_tokens: Some(100),
            max_cost_usd: None,
        };
        let r = runner_with_budget(dir.path(), own);
        let parent = Limits {
            max_turns: Some(3),
            max_tokens: Some(500),
            max_cost_usd: Some(1.0),
        };
        let mut q = req("hi", dir.path());
        q.agent = Some("worker".into());
        let id = r.launch_with(q, parent).unwrap();
        let expected = Limits {
            max_turns: Some(3),
            max_tokens: Some(100),
            max_cost_usd: Some(1.0),
        };
        assert_eq!(r.child_budget(&id).unwrap(), expected);
        // The parent's remainder is not widened by an unlimited child: no parent limit, own limits as they are.
        let mut q = req("hi", dir.path());
        q.agent = Some("worker".into());
        let own_only = r.launch(q).unwrap();
        assert_eq!(r.child_budget(&own_only).unwrap(), own);
        wait(&r, &id).await;
        wait(&r, &own_only).await;
    }

    #[tokio::test]
    async fn a_run_records_the_model_it_was_launched_with() {
        let dir = tempfile::tempdir().unwrap();
        let worker = AgentDef {
            name: "worker".into(),
            model: Some("opencode-go/x".into()),
            ..AgentDef::default()
        };
        let r = Runner::with_timeout(
            settings(4),
            vec![worker],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            None,
            None,
        );
        let model_of = |id: &str| r.registry().get(id).unwrap().model;
        // The tool's override wins over the agent's own model.
        let mut q = req("hi", dir.path());
        q.agent = Some("worker".into());
        q.model = Some("anthropic/y".into());
        let overridden = r.launch(q).unwrap();
        assert_eq!(model_of(&overridden).as_deref(), Some("anthropic/y"));
        // Without an override the child runs on its agent's model.
        let mut q = req("hi", dir.path());
        q.agent = Some("worker".into());
        let own = r.launch(q).unwrap();
        assert_eq!(model_of(&own).as_deref(), Some("opencode-go/x"));
        // With no model of its own the child inherits this process's: the run records none, so the footer does not
        // credit it with a provider.
        let inherited = r.launch(req("hi", dir.path())).unwrap();
        assert_eq!(model_of(&inherited), None);
        for id in [overridden, own, inherited] {
            wait(&r, &id).await;
        }
    }

    #[tokio::test]
    async fn a_spent_parent_budget_starts_no_child() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let spent = Limits {
            max_tokens: Some(0),
            ..Limits::NONE
        };
        let err = r.launch_with(req("hi", dir.path()), spent).unwrap_err();
        assert_eq!(err.to_string(), "spawn budget: parent run has no tokens left");
        assert_eq!(r.registry().snapshot().len(), 0);
        assert!(matches!(r.child_budget("run-00000000"), Err(Error::UnknownRun(_))));
    }

    /// A child whose level withholds `subagent` is told so; one that may spawn, or lists no `subagent`, keeps its prompt.
    #[test]
    fn a_child_at_the_limit_is_told_that_subagent_is_withheld() {
        let def = AgentDef {
            name: "worker".into(),
            prompt: "You work.".into(),
            tools: Some(vec!["read".into(), "subagent".into()]),
            ..AgentDef::default()
        };
        let at_limit = prompt_for_level(&def, false, 2);
        assert!(at_limit.prompt.starts_with("You work."), "{}", at_limit.prompt);
        assert!(at_limit.prompt.contains("depth limit 2"), "{}", at_limit.prompt);
        assert_eq!(prompt_for_level(&def, true, 2).prompt, "You work.");
        let no_subagent = AgentDef {
            tools: Some(vec!["read".into()]),
            ..def.clone()
        };
        assert_eq!(prompt_for_level(&no_subagent, false, 2).prompt, "You work.");
        let default_set = AgentDef { tools: None, ..def };
        assert!(
            prompt_for_level(&default_set, false, 2)
                .prompt
                .contains("cannot start subagents")
        );
    }

    /// The note is part of the prompt the child process is started with.
    #[tokio::test]
    async fn a_child_started_at_the_depth_limit_reads_in_its_prompt_that_subagent_is_withheld() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_depth: 1,
            ..settings(4)
        };
        // No tool list: the default set, which has `subagent`.
        let worker = AgentDef {
            name: "worker".into(),
            ..AgentDef::default()
        };
        let r = Runner::with_timeout(
            settings,
            vec![worker],
            dir.path().join("runs"),
            dir.path().into(),
            0,
            None,
            None,
            None,
        );
        let mut q = req("system prompt", dir.path());
        q.agent = Some("worker".into());
        let id = r.launch(q).unwrap();
        let seg = wait(&r, &id).await;
        assert!(seg.text.contains("depth limit 1 of the swarm"), "{}", seg.text);
    }

    #[test]
    fn spawn_env_pins_the_child_cache_to_five_minutes() {
        for (long_cache, retention) in [(false, "short"), (true, "long")] {
            let env = spawn_env(2, "run-0000000b", &Limits::NONE, 2, long_cache);
            assert!(
                env.contains(&(CACHE_RETENTION_ENV.to_owned(), retention.to_owned())),
                "{env:?}"
            );
        }
    }

    #[test]
    fn spawn_env_carries_the_child_budget() {
        let limits = Limits {
            max_turns: Some(2),
            max_tokens: None,
            max_cost_usd: Some(0.25),
        };
        let env = spawn_env(3, "run-0000000a", &limits, 2, false);
        assert_eq!(env[0], (DEPTH_ENV.to_owned(), "3".to_owned()));
        assert_eq!(env[1], (RUN_ENV.to_owned(), "run-0000000a".to_owned()));
        assert_eq!(env[2].0, BUDGET_ENV);
        let back: Limits = serde_json::from_str(&env[2].1).unwrap();
        assert_eq!(back, limits);
        assert_eq!(env[3], (LIMIT_ENV.to_owned(), "2".to_owned()));
        let none: Limits = serde_json::from_str(&spawn_env(1, "r", &Limits::NONE, 2, false)[2].1).unwrap();
        assert_eq!(none, Limits::NONE);
    }

    #[test]
    fn spent_axes_are_named_in_order() {
        assert_eq!(spent_axis(&Limits::NONE), None);
        let turns = Limits {
            max_turns: Some(0),
            ..Limits::NONE
        };
        assert_eq!(spent_axis(&turns), Some("turns"));
        let cost = Limits {
            max_cost_usd: Some(0.0),
            ..Limits::NONE
        };
        assert_eq!(spent_axis(&cost), Some("cost"));
        // With several spent, the first of turns, tokens, cost is named.
        let tokens = Limits {
            max_tokens: Some(0),
            ..cost
        };
        assert_eq!(spent_axis(&tokens), Some("tokens"));
        let all = Limits {
            max_turns: Some(0),
            ..tokens
        };
        assert_eq!(spent_axis(&all), Some("turns"));
    }

    #[tokio::test]
    async fn single_run_is_done_with_output_file() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        assert_eq!(r.agents()[0].name, "delegate");
        assert!(agents::find(r.agents(), "worker").is_ok());
        assert_eq!(r.budget().depth(), 0);
        let mut q = req("hello", dir.path());
        q.agent = Some("worker".into());
        q.model = Some("a/m".into());
        let id = r.launch(q).unwrap();
        let seg = wait(&r, &id).await;
        let node = r.registry().get(&id).unwrap();
        assert_eq!((seg.id.as_str(), seg.status), (id.as_str(), RunStatus::Done));
        assert_eq!(seg.text, "done: hello");
        assert_eq!(node.parent, None);
        assert_eq!(
            (node.agent.as_str(), node.depth, node.tokens, node.turns),
            ("worker", 1, 10, 1)
        );
        assert!(node.ended_ms.is_some());
        let output = std::fs::read_to_string(&node.output).unwrap();
        assert!(
            output.starts_with("## done ") && output.contains("done: hello"),
            "{output}"
        );
        assert!(r.registry().events_path(&id).is_file());
        assert_eq!(wait(&r, &id).await, seg, "an ended segment returns at once");
        r.reply(&id, "more").await.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: more", "a finished run is revived");
    }

    #[tokio::test]
    async fn a_child_reports_its_questions_and_milestones_to_the_sink() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        r.set_inbox(Some(Arc::new(move |run: &str, agent: &str, report: &Report| {
            log.lock()
                .unwrap()
                .push((run.to_owned(), agent.to_owned(), report.clone()));
        })));
        let id = r.launch(req("report", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        let seen = seen.lock().unwrap().clone();
        let agent = r.registry().get(&id).unwrap().agent;
        let want = vec![
            (
                id.clone(),
                agent.clone(),
                Report::Progress {
                    text: "tests pass".into(),
                    track: Some("fix".into()),
                },
            ),
            (
                id.clone(),
                agent.clone(),
                Report::Progress {
                    text: "halfway".into(),
                    track: None,
                },
            ),
            (
                id.clone(),
                agent,
                Report::Question {
                    text: "which one?".into(),
                    options: Vec::new(),
                    default: None,
                    recommended: None,
                },
            ),
        ];
        assert_eq!(seen, want);
    }

    /// The sink records into the session open now. What a run of another session says waits for that session.
    #[tokio::test]
    async fn a_report_of_a_run_of_another_session_waits_until_that_session_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let sink = |into: &Arc<Mutex<Vec<Report>>>| -> InboxSink {
            let into = Arc::clone(into);
            Arc::new(move |_: &str, _: &str, report: &Report| into.lock().unwrap().push(report.clone()))
        };
        let (one, two) = (Arc::default(), Arc::default());
        r.set_session(Some("one"));
        r.set_inbox(Some(sink(&one)));
        let id = r.launch(req("report", dir.path())).unwrap();
        // The operator opens another session before the child has said anything.
        r.set_session(Some("two"));
        r.set_inbox(Some(sink(&two)));
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        assert!(two.lock().unwrap().is_empty(), "nothing of it in the other session");
        r.set_session(Some("one"));
        r.set_inbox(Some(sink(&one)));
        assert_eq!(one.lock().unwrap().len(), 3, "two milestones and the question");
        r.set_inbox(Some(sink(&one)));
        assert_eq!(one.lock().unwrap().len(), 3, "told once");
    }

    /// A report of a run of the session opened now does not reach the inbox of the session before when it comes
    /// between `set_session` and `set_inbox`.
    #[tokio::test]
    async fn a_report_of_the_new_session_does_not_reach_the_old_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let sink = |into: &Arc<Mutex<Vec<Report>>>| -> InboxSink {
            let into = Arc::clone(into);
            Arc::new(move |_: &str, _: &str, report: &Report| into.lock().unwrap().push(report.clone()))
        };
        let (one, two) = (Arc::default(), Arc::default());
        r.set_session(Some("one"));
        r.set_inbox(Some(sink(&one)));
        // The session switched; its sink is set a moment later.
        r.set_session(Some("two"));
        let id = r.launch(req("report", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        assert!(one.lock().unwrap().is_empty(), "a report of two went to one");
        r.set_inbox(Some(sink(&two)));
        assert_eq!(two.lock().unwrap().len(), 3, "two milestones and the question");
    }

    /// Reports held for a session that is never opened are capped: the oldest of that session go first and are
    /// named in the log.
    #[tokio::test]
    async fn held_reports_are_capped_per_session() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        r.set_session(Some("one"));
        for i in 0..=HELD_PER_SESSION {
            r.report(
                "run-1",
                "worker",
                &Report::Progress {
                    text: format!("{i}"),
                    track: None,
                },
            );
        }
        let one = Arc::default();
        let sink = |into: &Arc<Mutex<Vec<Report>>>| -> InboxSink {
            let into = Arc::clone(into);
            Arc::new(move |_: &str, _: &str, report: &Report| into.lock().unwrap().push(report.clone()))
        };
        r.set_inbox(Some(sink(&one)));
        assert_eq!(one.lock().unwrap().len(), HELD_PER_SESSION);
    }

    #[tokio::test]
    async fn reply_revives_a_finished_run_from_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: hello");
        assert!(r.registry().session_path(&id).is_file(), "the child kept its session");
        r.reply(&id, "again").await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Done, "done: again"));
        let node = r.registry().get(&id).unwrap();
        assert_eq!(
            (node.turns, node.tokens),
            (2, 20),
            "the revived child ran the new prompt"
        );
        let output = std::fs::read_to_string(&node.output).unwrap();
        assert_eq!(output.matches("## done ").count(), 2, "{output}");
        assert!(output.contains("done: again"), "{output}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reply_revives_an_orphaned_run_from_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: hello");
        // The process that ran it is gone: a dead pid owns the run's record.
        let record = r.registry().session_path(&id).with_file_name("run.json");
        let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        json["owner"] = serde_json::json!({"pid": dead, "start": null});
        std::fs::write(&record, json.to_string()).unwrap();
        // The run was cut before it ended: its output has no final section (a crash mid-run).
        std::fs::write(record.with_file_name("output.md"), "").unwrap();
        // A later process over the same run dirs adopts it as interrupted; a reply revives it from its session.
        let later = runner(dir.path(), 4, None);
        let node = later.registry().get(&id).unwrap();
        assert_eq!(node.status, RunStatus::Interrupted);
        assert!(node.activity.starts_with("interrupted: "), "{}", node.activity);
        later.reply(&id, "more").await.unwrap();
        assert_eq!(wait(&later, &id).await.text, "done: more", "revived from the session");
        let owner: serde_json::Value = serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&record).unwrap(),
        )
        .unwrap()["owner"]["pid"]
            .clone();
        assert_eq!(
            owner,
            serde_json::json!(std::process::id()),
            "the reviving process owns the run"
        );
    }

    #[tokio::test]
    async fn a_reply_says_whether_it_began_a_segment() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        assert!(!r.reply_or_steer(&id, "left").await.unwrap(), "a steer");
        wait(&r, &id).await;
        assert!(r.reply_or_steer(&id, "slow").await.unwrap(), "a revival");
        // The child is being stopped: the run is still shown as running, and the reply revives it.
        let (suspended, replied) = tokio::join!(biased; r.suspend(&id), r.reply_or_steer(&id, "ask"));
        suspended.unwrap();
        assert!(replied.unwrap(), "a revival of a run that was ending");
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        assert!(r.reply_or_steer(&id, "go").await.unwrap(), "an answer");
    }

    /// A revival starts a child, so its model is checked first (see `tool.rs`); a prompt to a child that waits is none.
    #[tokio::test]
    async fn only_a_run_that_has_ended_and_was_not_stopped_is_revived() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        assert!(!r.revives(&id), "its child waits");
        r.reply(&id, "go").await.unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        assert!(r.revives(&id));
        r.reply(&id, "ask").await.unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        r.stop(&id).await.unwrap();
        assert!(!r.revives(&id), "it was stopped for good");
        assert!(!r.revives("run-00000000"));
    }

    /// What the question list asks of a run that asked something: can an answer still reach it?
    #[tokio::test]
    async fn a_run_takes_a_reply_while_it_waits_or_can_be_revived() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let waiting = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &waiting).await.status, RunStatus::Waiting);
        assert!(r.takes_reply(&waiting), "its child waits");
        let working = r.launch(req("slow", dir.path())).unwrap();
        assert!(r.takes_reply(&working), "at work");
        r.stop(&working).await.unwrap();
        let finished = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &finished).await;
        assert!(r.takes_reply(&finished), "a reply revives it");
        std::fs::remove_file(r.registry().session_path(&finished)).unwrap();
        assert!(!r.takes_reply(&finished), "its session is gone");
        r.stop(&waiting).await.unwrap();
        assert!(!r.takes_reply(&waiting), "stopped for good");
        assert!(!r.takes_reply("run-00000000"), "a run nobody knows");
    }

    #[tokio::test]
    async fn a_finished_run_whose_worktree_is_gone_takes_no_reply() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &id).await;
        r.registry()
            .set_worktree(
                &id,
                WorktreeInfo {
                    path: dir.path().join("gone"),
                    branch: "b".into(),
                    base: "main".into(),
                },
            )
            .unwrap();
        assert!(!r.takes_reply(&id));
    }

    /// The operator's case: a session opened again days later, whose runs an earlier process finished or left behind.
    #[cfg(unix)]
    #[tokio::test]
    async fn after_a_restart_a_finished_run_takes_no_reply_and_an_interrupted_one_does() {
        let dir = tempfile::tempdir().unwrap();
        let a = runner(dir.path(), 4, None);
        a.set_session(Some("sess-a"));
        let finished = a.launch(req("hello", dir.path())).unwrap();
        wait(&a, &finished).await;
        // A run a job started: owed to the session until the job's result reaches the conversation.
        let owed = a.launch(req("hello", dir.path())).unwrap();
        a.registry().expect_delivery(std::slice::from_ref(&owed), &owed);
        wait(&a, &owed).await;
        let waiting = a.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&a, &waiting).await.status, RunStatus::Waiting);
        orphan_all_runs(&dir.path().join("runs"));
        let later = runner(dir.path(), 4, None);
        later.set_session(Some("sess-a"));
        assert!(!later.takes_reply(&finished), "a reply would not find it");
        // The session's screen looks at the questions before the result is delivered.
        assert!(
            later.takes_reply(&owed),
            "its result is still to come, and then a reply revives it"
        );
        assert_eq!(later.registry().undelivered("sess-a").len(), 1);
        assert!(later.takes_reply(&owed), "delivered now, loaded and revivable");
        assert!(later.reply(&finished, "x").await.is_err(), "as the reply itself says");
        assert!(
            later.takes_reply(&waiting),
            "it was cut while it asked: a reply revives it"
        );
        // A run another live process has, and a run that a child of one of this runner's runs started.
        let record = later.registry().session_path(&finished).with_file_name("run.json");
        let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        let mut other = StdCommand::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        json["owner"] = serde_json::json!({"pid": other.id(), "start": null});
        std::fs::write(&record, json.to_string()).unwrap();
        let elsewhere = later.takes_reply(&finished);
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(elsewhere, "the other process can still be replied to");
        let below = RunNode {
            id: "run-below".to_owned(),
            status: RunStatus::Running,
            ..later.registry().get(&waiting).unwrap()
        };
        later
            .registry()
            .apply(&waiting, &ChildEvent::Subtree(vec![below]))
            .unwrap();
        assert!(later.takes_reply("run-below"));
    }

    #[tokio::test]
    async fn reply_revives_a_failed_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("fail", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Failed);
        r.reply(&id, "again").await.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: again");
    }

    #[tokio::test]
    async fn reply_to_a_finished_run_without_its_session_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &id).await;
        std::fs::remove_file(r.registry().session_path(&id)).unwrap();
        let err = r.reply(&id, "again").await.unwrap_err();
        assert!(
            matches!(&err, Error::Child(m) if m.contains("cannot be resumed") && m.contains("never written")),
            "{err}"
        );
        let seg = r.wait(&id).await.unwrap();
        assert_eq!(seg.status, RunStatus::Done, "the run stays finished");
    }

    #[tokio::test]
    async fn reply_to_a_finished_run_whose_worktree_is_gone_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &id).await;
        r.registry()
            .set_worktree(
                &id,
                WorktreeInfo {
                    path: dir.path().join("gone"),
                    branch: "b".into(),
                    base: "main".into(),
                },
            )
            .unwrap();
        let err = r.reply(&id, "again").await.unwrap_err();
        assert!(
            matches!(&err, Error::Child(m) if m.contains("working directory") && m.contains("is gone")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn stopped_run_is_not_revived() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        r.stop(&id).await.unwrap();
        wait(&r, &id).await;
        let err = r.reply(&id, "again").await.unwrap_err();
        assert!(err.to_string().contains("was stopped and cannot be resumed"), "{err}");
    }

    #[tokio::test]
    async fn question_waits_for_reply() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("ask", dir.path())).unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Waiting);
        assert_eq!(seg.text, format!("delegate ({id}) asks: which one?"));
        assert_eq!(r.registry().get(&id).unwrap().question.as_deref(), Some("which one?"));
        r.reply(&id, "left").await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Done);
        assert_eq!(seg.text, "done: left");
        let output = std::fs::read_to_string(r.registry().get(&id).unwrap().output).unwrap();
        assert!(
            output.contains("## waiting ") && output.contains("## done "),
            "{output}"
        );
    }

    /// Counts its drops.
    struct Guard(Arc<AtomicUsize>);

    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A hook whose guard counts its drops in `drops`, and which sets one environment variable.
    fn drop_counting_hook(drops: &Arc<AtomicUsize>) -> ChildHook {
        let drops = Arc::clone(drops);
        Arc::new(move |_: &AgentDef| -> BoxFuture<'static, ChildSetup> {
            let guard = Guard(Arc::clone(&drops));
            Box::pin(async move {
                ChildSetup {
                    env: vec![("SPIDAIR_TEST".into(), "1".into())],
                    guard: Some(Box::new(guard)),
                }
            })
        })
    }

    #[tokio::test]
    async fn child_hook_guard_is_released_when_the_run_ends() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let hook = drop_counting_hook(&drops);
        let r = Runner::with_timeout(
            settings(4),
            vec![],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            None,
            Some(hook),
        );
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "released before the run's end is published"
        );
    }

    #[tokio::test]
    async fn child_hook_guard_is_kept_while_the_run_works() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let hook = drop_counting_hook(&drops);
        let runs = dir.path().join("runs");
        let cwd = dir.path().to_path_buf();
        let r = Runner::with_timeout(settings(4), vec![], runs, cwd, 0, None, None, Some(hook));
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        assert_eq!(drops.load(Ordering::SeqCst), 0, "the child still needs it");
        r.stop(&id).await.unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// Two replies wait for a slot and are aborted, one after the other: the run is queued as long as one waits, and then
    /// waits with its question again.
    #[tokio::test]
    async fn replies_aborted_in_the_queue_leave_the_run_waiting_with_its_question() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let a = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &a).await.status, RunStatus::Waiting);
        let question = r.registry().get(&a).unwrap().question;
        assert!(question.is_some());
        let b = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &b, RunStatus::Running).await;
        let mut first = Box::pin(r.reply(&a, "one"));
        let mut second = Box::pin(r.reply(&a, "two"));
        for reply in [&mut first, &mut second] {
            let sent = tokio::time::timeout(Duration::from_millis(50), reply).await;
            assert!(sent.is_err(), "no slot is free");
        }
        assert_eq!(status(&r, &a), RunStatus::Queued);
        drop(first);
        assert_eq!(status(&r, &a), RunStatus::Queued, "the other one still waits");
        drop(second);
        assert_eq!(status(&r, &a), RunStatus::Waiting);
        assert_eq!(r.registry().get(&a).unwrap().question, question);
        r.stop_all().await;
    }

    #[tokio::test]
    async fn waiting_run_frees_its_slot() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let a = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &a).await.status, RunStatus::Waiting);
        let b = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &b).await.status, RunStatus::Done);
        r.reply(&a, "left").await.unwrap();
        assert!(wait(&r, &a).await.text.starts_with("done: left"));
    }

    #[tokio::test]
    async fn reply_queues_for_a_slot_and_fails_when_stopped_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let a = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &a).await.status, RunStatus::Waiting);
        let b = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &b, RunStatus::Running).await;
        let (r2, a2) = (Arc::clone(&r), a.clone());
        let replying = tokio::spawn(async move { r2.reply(&a2, "left").await });
        until_status(&r, &a, RunStatus::Queued).await;
        assert!(r.steer(&a, "x").await.is_err(), "no slot, not working");
        r.stop(&a).await.unwrap();
        r.stop(&b).await.unwrap();
        let err = tokio::time::timeout(LONG, replying)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(err.to_string().contains("has ended"), "{err}");
        assert_eq!(status(&r, &a), RunStatus::Stopped);
    }

    /// A finished run whose reply waits for a slot held by another run: the runner, the finished run, the holder and the
    /// reply.
    async fn a_reply_that_waits_to_revive(
        dir: &Path,
    ) -> (Arc<Runner>, RunId, RunId, tokio::task::JoinHandle<Result<()>>) {
        let r = runner(dir, 1, None);
        let done = r.launch(req("hello", dir)).unwrap();
        assert_eq!(wait(&r, &done).await.status, RunStatus::Done);
        let busy = r.launch(req("slow", dir)).unwrap();
        until_status(&r, &busy, RunStatus::Running).await;
        let replying = tokio::spawn(reply_to(Arc::clone(&r), done.clone(), "work that was stopped"));
        until_status(&r, &done, RunStatus::Queued).await;
        (r, done, busy, replying)
    }

    async fn refused_as_ended(replying: tokio::task::JoinHandle<Result<()>>) {
        let reply = tokio::time::timeout(LONG, replying).await.unwrap().unwrap();
        let err = reply.unwrap_err().to_string();
        assert!(err.contains("has ended"), "{err}");
    }

    /// A finished run whose reply waits for a slot is shown `queued`, with a stop in the Jobs tab. The stop found no child and
    /// said it had worked, and the work started when a slot was free.
    #[tokio::test]
    async fn a_stop_reaches_a_reply_that_waits_to_revive_a_finished_run() {
        let dir = tempfile::tempdir().unwrap();
        let (r, done, busy, replying) = a_reply_that_waits_to_revive(dir.path()).await;
        r.stop(&done).await.unwrap();
        refused_as_ended(replying).await;
        assert_eq!(status(&r, &done), RunStatus::Done);
        // A reply made after the stop is a new one: it revives the run.
        r.stop(&busy).await.unwrap();
        r.reply(&done, "after all").await.unwrap();
        assert!(wait(&r, &done).await.text.starts_with("done: after all"));
    }

    /// The engine's exit frees the slots, and such a reply took one of them.
    #[tokio::test]
    async fn an_exit_reaches_a_reply_that_waits_to_revive_a_finished_run() {
        let dir = tempfile::tempdir().unwrap();
        let (r, done, _, replying) = a_reply_that_waits_to_revive(dir.path()).await;
        r.stop_all().await;
        refused_as_ended(replying).await;
        assert_eq!(status(&r, &done), RunStatus::Done);
    }

    #[tokio::test]
    async fn pump_returns_when_the_run_ends_without_exit() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let id = r
            .registry()
            .add(None, "delegate", "t", 1, dir.path().into(), None, None, false)
            .unwrap()
            .id;
        let session = dir.path().join("session.jsonl");
        let cmd = command_for(
            &fake_program("rpc"),
            &agents::delegate(),
            None,
            None,
            dir.path(),
            vec![],
            &session,
        )
        .unwrap();
        let (child, _events) = Child::spawn(cmd, None).await.unwrap();
        // A channel that stays open and silent: only the end of the run can tell the pump to return.
        let (_silent, rx) = mpsc::unbounded_channel();
        let child = Arc::new(child);
        let run = Arc::new(Run {
            live: Mutex::new(Live {
                slot: Some(r.budget().slot().await),
                child: Some(Arc::clone(&child)),
                ..Live::default()
            }),
            ..Run::new(agents::delegate(), None, None, None)
        });
        let (r2, run2, id2) = (Arc::clone(&r), Arc::clone(&run), id.clone());
        let child2 = Arc::clone(&child);
        let pump = tokio::spawn(async move { r2.pump(&run2, &id2, FIRST, child2, rx).await });
        r.end(&run, &id, RunStatus::Stopped, "stopped".into()).await;
        tokio::time::timeout(LONG, pump).await.unwrap().unwrap();
        drop(tokio::time::timeout(LONG, r.budget().slot()).await.unwrap());
    }

    /// The tokens of run `id` reach `tokens` (its spend, its subtree included).
    async fn until_spent(r: &Runner, id: &str, tokens: u64) {
        let mut rx = r.registry().subscribe();
        let reached = rx.wait_for(|_| r.registry().get(id).is_some_and(|n| n.spent_tokens() >= tokens));
        tokio::time::timeout(LONG, reached).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn looping_child_stops_at_its_allocation_and_the_parent_continues() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        let allocation = Limits {
            max_tokens: Some(350),
            ..Limits::NONE
        };
        let looping = r.launch_with(req("loop", dir.path()), allocation).unwrap();
        let steady = r.launch(req("hi", dir.path())).unwrap();
        let stopped = wait(&r, &looping).await;
        assert_eq!(stopped.status, RunStatus::Failed, "{}", stopped.text);
        assert!(stopped.text.contains("reached the allocation"), "{}", stopped.text);
        // The looping child is stopped after the message that takes it over its allocation, not after 1000 messages.
        let spent = r.registry().get(&looping).unwrap().spent_tokens();
        assert!((350..500).contains(&spent), "spent {spent}");
        // The parent is not stopped with it: its other child runs to its report.
        assert_eq!(wait(&r, &steady).await.status, RunStatus::Done);
        let steady_spent = r.registry().get(&steady).unwrap().spent_tokens();
        assert_eq!(
            commitments.get().tokens,
            spent + steady_spent,
            "both ended: their spend is what the parent has committed"
        );
    }

    #[tokio::test]
    async fn unused_allocation_returns_to_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        let allocation = Limits {
            max_tokens: Some(1000),
            ..Limits::NONE
        };
        // `slow` reports 7 tokens and then works on until it is stopped.
        let id = r.launch_with(req("slow", dir.path()), allocation).unwrap();
        until_spent(&r, &id, 7).await;
        assert_eq!(
            commitments.get().tokens,
            1000,
            "the whole allocation is reserved while the run is live"
        );
        r.stop(&id).await.unwrap();
        assert_eq!(
            commitments.get().tokens,
            7,
            "the unused 993 tokens are back with the parent"
        );
    }

    /// The lines of run `id`'s child log whose `type` is `kind`, parsed.
    fn child_lines(r: &Runner, id: &str, kind: &str) -> Vec<serde_json::Value> {
        let log = std::fs::read_to_string(r.registry().events_path(id)).unwrap_or_default();
        log.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|v| v["type"] == kind)
            .collect()
    }

    /// Waits until run `id`'s child has logged `count` lines of `kind`. The limit is 60 s, not `LONG`: a real child starts
    /// slowly on the Windows runners under load (the same wait timed out at 20 s on two branches' gate runs).
    async fn until_child_lines(r: &Runner, id: &str, kind: &str, count: usize) {
        let logged = async {
            while child_lines(r, id, kind).len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), logged).await.unwrap();
    }

    #[tokio::test]
    async fn a_raised_allocation_reaches_the_running_child_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let allocation = Limits {
            max_tokens: Some(1000),
            ..Limits::NONE
        };
        // `watch` spends what the test allows and echoes the budget commands it reads.
        allow_spending(dir.path(), 200);
        let id = r.launch_with(req("watch", dir.path()), allocation).unwrap();
        until_spent(&r, &id, 200).await;
        let raised = Limits {
            max_tokens: Some(3000),
            ..Limits::NONE
        };
        r.set_allocation(&id, raised).await.unwrap();
        until_child_lines(&r, &id, "budget_seen", 1).await;
        // The child's prompt began at no spend, so its limit is the whole raised allocation.
        let seen = child_lines(&r, &id, "budget_seen");
        assert_eq!(seen[0]["line"]["maxTokens"], 3000, "{}", seen[0]);
        // Past the old allocation the run goes on: the child is not stopped by its old limit.
        allow_spending(dir.path(), 1200);
        until_spent(&r, &id, 1200).await;
        assert_eq!(status(&r, &id), RunStatus::Running);
        r.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn the_80_percent_notice_comes_once_per_allocation_level() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let allocation = Limits {
            max_tokens: Some(2000),
            ..Limits::NONE
        };
        allow_spending(dir.path(), 1600);
        let id = r.launch_with(req("watch", dir.path()), allocation).unwrap();
        // 80 % of 2000 is the first level's notice.
        until_child_lines(&r, &id, "notice_seen", 1).await;
        let first = child_lines(&r, &id, "notice_seen");
        assert!(
            first[0]["message"]
                .as_str()
                .is_some_and(|m| m.contains("tokens 1600/2000 (80%)")),
            "{}",
            first[0]
        );
        // Spending on within the level sends nothing more.
        allow_spending(dir.path(), 1800);
        until_spent(&r, &id, 1800).await;
        assert_eq!(child_lines(&r, &id, "notice_seen").len(), 1);
        // A raised allocation is a new level: its own notice comes at 80 % of 4000, once.
        let raised = Limits {
            max_tokens: Some(4000),
            ..Limits::NONE
        };
        r.set_allocation(&id, raised).await.unwrap();
        allow_spending(dir.path(), 3200);
        until_child_lines(&r, &id, "notice_seen", 2).await;
        allow_spending(dir.path(), 3400);
        until_spent(&r, &id, 3400).await;
        let all = child_lines(&r, &id, "notice_seen");
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(
            all[1]["message"]
                .as_str()
                .is_some_and(|m| m.contains("tokens 3200/4000 (80%)")),
            "{}",
            all[1]
        );
        r.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn runs_get_this_process_run_as_parent() {
        let dir = tempfile::tempdir().unwrap();
        let r = Runner::with_timeout(
            settings(4),
            vec![],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            Some("run-p".into()),
            None,
        );
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(r.registry().get(&id).unwrap().parent.as_deref(), Some("run-p"));
        wait(&r, &id).await;
    }

    #[tokio::test]
    async fn launch_by_name_delegate_works() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let mut q = req("hello", dir.path());
        q.agent = Some("delegate".into());
        let id = r.launch(q).unwrap();
        assert_eq!(r.registry().get(&id).unwrap().agent, "delegate");
        let seg = wait(&r, &id).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Done, "done: hello"));
        assert_eq!(r.agents().iter().filter(|a| a.name == "delegate").count(), 1);
    }

    #[test]
    fn explicit_delegate_definition_is_not_duplicated() {
        let dir = tempfile::tempdir().unwrap();
        let mine = AgentDef {
            name: "delegate".into(),
            description: "mine".into(),
            ..AgentDef::default()
        };
        let r = Runner::with_timeout(
            settings(4),
            vec![mine],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            None,
            None,
        );
        assert_eq!(r.agents().len(), 1);
        assert_eq!(r.agents()[0].description, "mine");
    }

    #[tokio::test]
    async fn interrupt_then_reply_and_steer() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        r.interrupt(&id).await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Interrupted, "interrupted"));
        assert!(r.steer(&id, "x").await.is_err(), "not working while interrupted");
        assert!(r.interrupt(&id).await.is_err());
        r.reply(&id, "slow").await.unwrap();
        r.reply(&id, "left").await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Done);
        assert_eq!(seg.text, "steered: left");
    }

    #[tokio::test]
    async fn failures() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let fail = r.launch(req("fail", dir.path())).unwrap();
        let exit = r.launch(req("exit", dir.path())).unwrap();
        let seg = wait(&r, &fail).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Failed, "boom"));
        let seg = wait(&r, &exit).await;
        assert_eq!(seg.status, RunStatus::Failed);
        assert!(seg.text.starts_with("child exited with code 3\n"), "{}", seg.text);
        assert!(seg.text.ends_with("xTAIL"));
        assert_eq!(status(&r, &exit), RunStatus::Failed);

        let mut s = settings(4);
        s.child_command = vec!["/nonexistent/spidair".into()];
        let bad = Runner::new(s, vec![], dir.path().join("runs"), dir.path().to_path_buf(), 0, None);
        let id = bad.launch(req("hello", dir.path())).unwrap();
        let seg = wait(&bad, &id).await;
        assert_eq!(seg.status, RunStatus::Failed);
        assert!(seg.text.contains("cannot start /nonexistent/spidair"), "{}", seg.text);

        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join(".git"), "gitdir: /nonexistent\n").unwrap();
        let mut q = req("hello", outside.path());
        q.worktree = true;
        let id = r.launch(q).unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Failed);
        assert!(seg.text.starts_with("git: "), "{}", seg.text);
    }

    #[tokio::test]
    async fn stop_and_unknown_ids() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        let mut rx = r.registry().subscribe();
        tokio::time::timeout(
            LONG,
            rx.wait_for(|_| !r.registry().get(&id).unwrap().activity.is_empty()),
        )
        .await
        .unwrap()
        .unwrap();
        r.stop(&id).await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Stopped);
        assert_eq!(seg.text, "stopped; last activity: thinking");
        r.stop(&id).await.unwrap();
        assert_eq!(wait(&r, &id).await, seg, "a second stop changes nothing");
        assert!(r.reply(&id, "x").await.is_err());

        let mut q = req("x", dir.path());
        q.agent = Some("nope".into());
        assert!(matches!(r.launch(q), Err(Error::UnknownAgent(a)) if a == "nope"));
        let unknown = |e: Error| assert!(matches!(e, Error::UnknownRun(_)), "{e}");
        unknown(r.wait("run-x").await.unwrap_err());
        unknown(r.reply("run-x", "t").await.unwrap_err());
        unknown(r.steer("run-x", "t").await.unwrap_err());
        unknown(r.interrupt("run-x").await.unwrap_err());
        unknown(r.stop("run-x").await.unwrap_err());
    }

    #[tokio::test]
    async fn one_slot_queues_the_second_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let first = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &first, RunStatus::Running).await;
        let second = r.launch(req("hello", dir.path())).unwrap();
        let third = r.launch(req("hello", dir.path())).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(status(&r, &second), RunStatus::Queued);
        assert!(r.steer(&second, "x").await.is_err(), "queued runs have no child");
        r.stop(&third).await.unwrap();
        assert_eq!(wait(&r, &third).await.text, "stopped; last activity: ");
        r.steer(&first, "go").await.unwrap();
        assert_eq!(wait(&r, &first).await.status, RunStatus::Done);
        assert_eq!(wait(&r, &second).await.status, RunStatus::Done);
        assert_eq!(status(&r, &third), RunStatus::Stopped);
    }

    #[tokio::test]
    async fn stop_all_ends_running_and_queued_runs_interrupted_not_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let running = r.launch(req("slow", dir.path())).unwrap();
        let queued = r.launch(req("hello", dir.path())).unwrap();
        until_status(&r, &running, RunStatus::Running).await;
        r.stop_all().await;
        for id in [&running, &queued] {
            let seg = wait(&r, id).await;
            assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Interrupted, EXIT_TEXT));
            assert_eq!(status(&r, id), RunStatus::Interrupted);
        }
        let output = std::fs::read_to_string(r.registry().get(&running).unwrap().output).unwrap();
        assert!(
            output.contains("## interrupted ") && !output.contains("## stopped "),
            "{output}"
        );
    }

    #[tokio::test]
    async fn a_run_ended_by_an_engine_exit_is_resumed_by_a_reply() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        assert!(r.registry().session_path(&id).is_file(), "the child kept its session");
        r.stop_all().await;
        assert_eq!(wait(&r, &id).await.status, RunStatus::Interrupted);
        r.reply(&id, "more").await.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: more", "revived from the session");
    }

    /// Makes every run under `runs` look as if its process died: a pid that has exited owns each record.
    #[cfg(unix)]
    fn orphan_all_runs(runs: &Path) {
        let mut child = StdCommand::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        for entry in std::fs::read_dir(runs).unwrap() {
            let record = entry.unwrap().path().join("run.json");
            let mut json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
            json["owner"] = serde_json::json!({"pid": dead, "start": null});
            std::fs::write(&record, json.to_string()).unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runs_beyond_the_cap_start_from_their_full_task_after_the_engine_ended() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let task = "first line of the task\nsecond line\n\nthird line, with detail";
        let running = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &running, RunStatus::Running).await;
        let queued: Vec<RunId> = (0..4).map(|_| r.launch(req(task, dir.path())).unwrap()).collect();
        orphan_all_runs(&dir.path().join("runs"));
        let later = runner(dir.path(), 1, None);
        for id in &queued {
            assert_eq!(status(&later, id), RunStatus::Interrupted, "listed after the exit");
        }
        assert_eq!(
            later.registry().task_of(&queued[2]).as_deref(),
            Some(task),
            "the whole task is on disk"
        );
        later.reply(&queued[2], "more").await.unwrap();
        let seg = wait(&later, &queued[2]).await;
        assert_eq!(seg.status, RunStatus::Done, "{}", seg.text);
        assert_eq!(
            seg.text,
            format!("done: {task}\n\nmore"),
            "the child got the full task, then the reply"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_runner_adopts_only_the_orphans_of_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let a = runner(dir.path(), 4, None);
        a.set_session(Some("sess-a"));
        let id = a.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&a, &id).await.status, RunStatus::Waiting);
        orphan_all_runs(&dir.path().join("runs"));
        // A top-level process of another session, and one of no session, list nothing of session A's.
        let b = runner(dir.path(), 4, None);
        assert!(b.registry().get(&id).is_none());
        b.set_session(Some("sess-b"));
        assert!(b.registry().get(&id).is_none());
        // Session A's own process adopts the run.
        let again = runner(dir.path(), 4, None);
        again.set_session(Some("sess-a"));
        assert_eq!(status(&again, &id), RunStatus::Interrupted);
    }

    #[tokio::test]
    async fn timeout_stops_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, Some(Duration::from_millis(300)));
        let id = r.launch(req("slow", dir.path())).unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Stopped);
        assert!(
            seg.text.starts_with("timed out after 0 min; last activity: "),
            "{}",
            seg.text
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn worktree_run_reports_its_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let r = runner(dir.path(), 4, None);
        let mut q = req("hello", &repo);
        q.worktree = true;
        let id = r.launch(q).unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(seg.status, RunStatus::Done);
        let wt = r.registry().get(&id).unwrap().worktree.unwrap();
        assert_eq!(wt.branch, format!("subagent/{id}"));
        assert!(seg.text.starts_with("done: hello\n\nworktree "), "{}", seg.text);
        assert!(
            seg.text
                .contains(&format!("(branch subagent/{id}): 0 commits, 0 changed files"))
        );
        let list = StdCommand::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .arg("-C")
            .arg(&repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let list = String::from_utf8_lossy(&list.stdout);
        assert!(!list.contains("locked"), "the ended run's worktree is unlocked: {list}");
    }

    /// A spend of `cost_usd` dollars, as the child's provider reports it.
    fn dollars(cost_usd: f64) -> ChildEvent {
        ChildEvent::Usage {
            tokens: 0,
            cache_read: 0,
            cost_usd,
        }
    }

    fn cost_limit(max: f64) -> Limits {
        Limits {
            max_cost_usd: Some(max),
            ..Limits::NONE
        }
    }

    /// A git repository at `dir/repo` with one commit.
    fn repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("f.txt"), "x").unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@t"],
            &["config", "commit.gpgsign", "false"],
            &["add", "."],
            &["commit", "-qm", "init"],
        ] {
            git(&repo, args);
        }
        repo
    }

    #[test]
    fn the_runs_are_kept_under_the_agent_dir() {
        assert_eq!(
            runs_dir(Path::new("/home/me/agent")),
            PathBuf::from("/home/me/agent/subagents/runs")
        );
    }

    #[tokio::test]
    async fn the_dollars_of_all_live_runs_are_committed_to_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        for cost in [1.0, 0.25] {
            let id = r.launch_with(req("ask", dir.path()), cost_limit(cost)).unwrap();
            assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        }
        assert_eq!(commitments.get().cost_usd, 1.25);
    }

    /// What the runs spent is told apart from what they still hold: a new prompt of the parent counts only the latter.
    #[tokio::test]
    async fn the_spend_of_the_runs_is_reported_apart_from_what_they_hold() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        let held = Limits {
            max_tokens: Some(1000),
            ..Limits::NONE
        };
        let id = r.launch_with(req("ask", dir.path()), held).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        let spent = r.registry().get(&id).unwrap().spent_tokens();
        assert!(spent > 0 && spent < 1000, "{spent}");
        assert_eq!(commitments.spent().tokens, spent);
        assert_eq!(commitments.get().tokens, 1000);
    }

    /// A run that spent $2.00: half of $4.00 is no reason for a notice, 80 % of $2.50 is, and $2.00 is all of it.
    #[tokio::test]
    async fn a_cost_allocation_warns_at_80_percent_and_stops_the_run_at_100() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_spent(&r, &id, 7).await;
        r.registry().apply(&id, &dollars(2.0)).unwrap();
        let half = Limits {
            max_tokens: Some(100),
            ..cost_limit(4.0)
        };
        r.set_allocation(&id, half).await.unwrap();
        assert_eq!(status(&r, &id), RunStatus::Running);
        let left = Limits {
            max_tokens: Some(93),
            ..cost_limit(2.0)
        };
        assert_eq!(r.child_budget(&id).unwrap(), left, "what a next child could spend");

        r.set_allocation(&id, cost_limit(2.5)).await.unwrap();
        until_child_lines(&r, &id, "notice_seen", 1).await;
        // The child reads its commands in order, so a notice at half of $4.00 would be the first here.
        assert_eq!(
            child_lines(&r, &id, "notice_seen")[0]["message"],
            "budget: cost $2.00/$2.50 (80%) of your allocation; the run stops at 100%"
        );
        assert_eq!(status(&r, &id), RunStatus::Running);

        r.set_allocation(&id, cost_limit(2.0)).await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(
            (seg.status, seg.text.as_str()),
            (
                RunStatus::Failed,
                "budget: cost $2.00/$2.00 reached the allocation; reply after a top-up resumes it"
            )
        );
    }

    /// A reply without a top-up starts no child: the run stays finished with its last result, and a reply after the top-up
    /// resumes it.
    #[tokio::test]
    async fn a_reply_to_a_run_out_of_budget_is_refused_until_it_is_topped_up() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let tokens = |max| Limits {
            max_tokens: Some(max),
            ..Limits::NONE
        };
        let id = r.launch_with(req("hello", dir.path()), tokens(5)).unwrap();
        let spent = wait(&r, &id).await;
        assert_eq!(
            (spent.status, spent.text.as_str()),
            (
                RunStatus::Failed,
                "budget: tokens 10/5 reached the allocation; reply after a top-up resumes it"
            )
        );
        let err = r.reply(&id, "again").await.unwrap_err().to_string();
        assert!(err.contains("has no tokens left in its allocation; top it up"), "{err}");
        assert_eq!(wait(&r, &id).await, spent, "the result it had");
        assert_eq!(status(&r, &id), RunStatus::Failed);
        r.set_allocation(&id, tokens(1000)).await.unwrap();
        tokio::time::timeout(LONG, r.reply(&id, "again"))
            .await
            .expect("the refused reply gave its slot back")
            .unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: again");
    }

    #[tokio::test]
    async fn a_reply_dropped_while_it_waits_for_a_slot_leaves_the_run_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let asking = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &asking).await.status, RunStatus::Waiting);
        let working = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &working, RunStatus::Running).await;
        let (r2, id) = (Arc::clone(&r), asking.clone());
        let replying = tokio::spawn(async move { r2.reply(&id, "left").await });
        until_status(&r, &asking, RunStatus::Queued).await;
        replying.abort();
        assert!(replying.await.unwrap_err().is_cancelled());
        assert_eq!(status(&r, &asking), RunStatus::Waiting);
        r.stop(&working).await.unwrap();
        r.reply(&asking, "right").await.unwrap();
        assert_eq!(wait(&r, &asking).await.text, "done: right");
    }

    #[tokio::test]
    async fn a_reply_to_an_interrupted_run_goes_to_the_child_it_has() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        r.interrupt(&id).await.unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Interrupted);
        let child = r.registry().get(&id).unwrap().pid;
        assert!(child.is_some());
        r.reply(&id, "more").await.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: more");
        assert_eq!(r.registry().get(&id).unwrap().pid, child, "no second child was started");
    }

    #[tokio::test]
    async fn a_steer_to_a_queued_run_says_that_it_has_not_started() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let first = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &first, RunStatus::Running).await;
        let second = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(
            r.steer(&second, "x").await.unwrap_err().to_string(),
            format!(
                "child: run {second} is queued: it waits for a free active-run slot and has not started, so it takes no \
                 steer yet"
            )
        );
        r.stop_all().await;
    }

    #[tokio::test]
    async fn a_run_that_ends_before_its_time_limit_is_done() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, Some(Duration::from_hours(1)));
        let id = r.launch(req("hello", dir.path())).unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Done, "done: hello"));
    }

    /// The guard is what serves the child (its MCP broker): it must live as long as the child works.
    #[tokio::test]
    async fn child_hook_guard_is_kept_while_the_child_works() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let r = Runner::with_timeout(
            settings(4),
            vec![],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
            None,
            Some(drop_counting_hook(&drops)),
        );
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_spent(&r, &id, 7).await;
        assert_eq!(drops.load(Ordering::SeqCst), 0, "the child is working");
        r.stop(&id).await.unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// What a child of the top level is told about its level, under a depth limit of `max_depth`.
    async fn told_at_limit(max_depth: u32) -> String {
        let dir = tempfile::tempdir().unwrap();
        let mut q = req("level", dir.path());
        q.agent = Some("lead".into());
        let lead = AgentDef {
            name: "lead".into(),
            prompt: "You lead.".into(),
            ..AgentDef::default()
        };
        let limited = Settings {
            max_depth,
            ..settings(4)
        };
        let runs = dir.path().join("runs");
        let r = Runner::new(limited, vec![lead], runs, dir.path().to_path_buf(), 0, None);
        let id = r.launch(q).unwrap();
        wait(&r, &id).await.text
    }

    #[tokio::test]
    async fn a_child_runs_one_level_down_and_is_told_when_that_is_the_limit() {
        let at_limit = told_at_limit(1).await;
        assert!(at_limit.starts_with("depth 1: "), "{at_limit}");
        assert!(
            at_limit.contains("You lead.\n\nYou cannot start subagents: this run is at the depth limit 1"),
            "{at_limit}"
        );
        let below = told_at_limit(2).await;
        assert!(below.starts_with("depth 1: "), "{below}");
        assert!(below.ends_with("You lead."), "{below}");
    }

    /// A run is interrupted and then ended, and its child takes a moment to exit. A reply in that moment starts the next process
    /// when the first is gone: two would write one session file. A reply to a run that is being stopped is refused.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_reply_to_an_ending_run_starts_no_process_beside_the_one_that_exits() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("processes");
        let slow = r#"echo start >> "$0"; "$@"; sleep 0.5; echo exit >> "$0""#;
        let mut child_command: Vec<String> = ["sh", "-c", slow].map(String::from).to_vec();
        child_command.push(log.display().to_string());
        child_command.extend(fake_program("rpc"));
        let settings = Settings {
            child_command,
            ..Settings::default()
        };
        let (runs, cwd) = (dir.path().join("runs"), dir.path().to_path_buf());
        let r = Runner::with_timeout(settings, Vec::new(), runs, cwd, 0, None, None, None);
        let id = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Waiting);
        r.reply(&id, "slow").await.unwrap();
        r.interrupt(&id).await.unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Interrupted);

        let (suspended, replied) = tokio::join!(biased; r.suspend(&id), r.reply(&id, "again"));
        suspended.unwrap();
        replied.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: again");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "start\nexit\nstart\nexit\n");

        let id = r.launch(req("ask", dir.path())).unwrap();
        wait(&r, &id).await;
        let (stopped, refused) = tokio::join!(biased; r.stop(&id), r.reply(&id, "again"));
        stopped.unwrap();
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("was stopped and cannot be resumed"), "{refused}");
    }

    /// A reply can revive a run before the exit of its old child is read: that exit is not the new child's.
    #[tokio::test]
    async fn the_exit_of_a_replaced_child_does_not_end_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let id = r
            .registry()
            .add(None, "delegate", "t", 1, dir.path().into(), None, None, false)
            .unwrap()
            .id;
        let start = || {
            let program = fake_program("rpc");
            let session = dir.path().join("session.jsonl");
            command_for(&program, &agents::delegate(), None, None, dir.path(), vec![], &session).unwrap()
        };
        let (old, _) = Child::spawn(start(), None).await.unwrap();
        let (new, _new_events) = Child::spawn(start(), None).await.unwrap();
        let run = Arc::new(Run {
            live: Mutex::new(Live {
                child: Some(Arc::new(new)),
                ..Live::default()
            }),
            ..Run::new(agents::delegate(), None, None, None)
        });
        r.registry().set_status(&id, RunStatus::Running).unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(ChildEvent::Exited {
            code: Some(0),
            stderr_tail: String::new(),
        })
        .unwrap();
        tokio::time::timeout(LONG, r.pump(&run, &id, FIRST, Arc::new(old), rx))
            .await
            .unwrap();
        assert_eq!(status(&r, &id), RunStatus::Running);
        assert_eq!(*run.segment.borrow(), None, "nobody is told that the run ended");
    }

    #[tokio::test]
    async fn a_revived_worktree_run_goes_on_in_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let r = runner(dir.path(), 4, None);
        let mut q = req("hello", &repo);
        q.worktree = true;
        let id = r.launch(q).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        let worktree = r.registry().get(&id).unwrap().worktree.unwrap();
        r.reply(&id, "more").await.unwrap();
        assert_eq!(
            wait(&r, &id).await.text,
            format!(
                "done: more\n\nworktree {} (branch subagent/{id}): 0 commits, 0 changed files",
                worktree.path.display()
            )
        );
    }

    /// A run that was cut while it was queued has no worktree yet: the reply that starts it makes the one it asked for.
    #[tokio::test]
    async fn a_worktree_run_that_never_started_gets_its_worktree_when_a_reply_starts_it() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let r = runner(dir.path(), 1, None);
        let working = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &working, RunStatus::Running).await;
        let mut q = req("hello", &repo);
        q.worktree = true;
        let queued = r.launch(q).unwrap();
        r.stop_all().await;
        assert_eq!(status(&r, &queued), RunStatus::Interrupted);
        r.reply(&queued, "more").await.unwrap();
        let seg = wait(&r, &queued).await;
        assert!(seg.text.starts_with("done: hello\n\nmore\n\nworktree "), "{}", seg.text);
        let worktree = r.registry().get(&queued).unwrap().worktree.unwrap();
        assert!(worktree.path.join("f.txt").is_file());
    }

    /// A runner whose children answer prompts but ignore an abort and a closed stdin, so ending one takes the whole stop
    /// grace.
    fn deaf_runner(dir: &Path, max_active_runs: usize) -> Arc<Runner> {
        let settings = Settings {
            child_command: fake_program("deaf"),
            ..settings(max_active_runs)
        };
        let runs = dir.join("runs");
        Runner::with_timeout(settings, vec![], runs, dir.to_path_buf(), 0, None, None, None)
    }

    #[tokio::test]
    async fn a_stop_whose_caller_goes_away_still_ends_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = deaf_runner(dir.path(), 4);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        // The agent drops an aborted tool call after 500 ms; a child that is slow to exit takes longer to stop.
        let cut = tokio::time::timeout(Duration::from_millis(200), r.stop(&id)).await;
        assert!(cut.is_err(), "the caller went away while the child was stopping");
        assert_eq!(wait(&r, &id).await.status, RunStatus::Stopped);
        assert_eq!(status(&r, &id), RunStatus::Stopped);
        tokio::time::timeout(LONG, r.stop_all())
            .await
            .expect("the engine's exit does not hang on the run");
    }

    #[tokio::test]
    async fn a_second_stop_of_a_revived_run_waits_for_its_new_child() {
        let dir = tempfile::tempdir().unwrap();
        let r = deaf_runner(dir.path(), 4);
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        r.reply(&id, "slow").await.unwrap();
        let pid = r.registry().get(&id).unwrap().pid.unwrap();
        let (first, id2) = (Arc::clone(&r), id.clone());
        let first = tokio::spawn(async move { first.stop(&id2).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        r.stop(&id).await.unwrap();
        assert!(
            !crate::platform::pid_alive(pid),
            "the second stop returned while the child still ran"
        );
        first.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_interrupt_the_child_never_answered_is_not_carried_into_the_revival() {
        let dir = tempfile::tempdir().unwrap();
        let r = deaf_runner(dir.path(), 4);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        r.interrupt(&id).await.unwrap();
        r.suspend(&id).await.unwrap();
        r.reply(&id, "again").await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!((seg.status, seg.text.as_str()), (RunStatus::Done, "done: again"));
    }

    /// The default agent of a call is the `delegate` of the list: the host gave it `job` with its `bash`, and a file of the
    /// user's may have replaced it. A call without a name got the vendored one.
    #[tokio::test]
    async fn a_launch_without_an_agent_runs_the_lists_delegate() {
        let dir = tempfile::tempdir().unwrap();
        let own = AgentDef {
            name: "delegate".into(),
            tools: Some(vec!["read".into(), "bash".into(), "job".into()]),
            ..AgentDef::default()
        };
        let r = Runner::new(
            settings(4),
            vec![own.clone()],
            dir.path().join("runs"),
            dir.path().into(),
            0,
            None,
        );
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(r.run(&id).unwrap().def.tools, own.tools);
        wait(&r, &id).await;
    }

    #[tokio::test]
    async fn a_revived_worktree_run_works_in_its_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("engine")).unwrap();
        std::fs::write(repo.join("engine/f.txt"), "x").unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@t"],
            &["config", "commit.gpgsign", "false"],
            &["add", "."],
            &["commit", "-qm", "init"],
        ] {
            git(&repo, args);
        }
        let r = runner(dir.path(), 4, None);
        let mut q = req("where", &repo.join("engine"));
        q.worktree = true;
        let id = r.launch(q).unwrap();
        let folder = |text: &str| text.lines().next().unwrap_or_default().to_owned();
        let first = folder(&wait(&r, &id).await.text);
        assert!(Path::new(&first).ends_with("engine"), "{first}");
        r.reply(&id, "where").await.unwrap();
        assert_eq!(folder(&wait(&r, &id).await.text), first);
    }

    /// The record still ended in the report of the work before, so the next start delivered that as the answer to the reply.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_dies_during_a_revival_leaves_an_interrupted_run_and_no_old_report() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        r.set_session(Some("s1"));
        let id = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &id).await;
        r.reply(&id, "slow").await.unwrap();
        r.registry().expect_delivery(std::slice::from_ref(&id), "job-1");
        orphan_all_runs(&dir.path().join("runs"));
        let later = runner(dir.path(), 4, None);
        later.set_session(Some("s1"));
        assert_eq!(status(&later, &id), RunStatus::Interrupted);
        assert!(later.registry().undelivered("s1").is_empty(), "nothing old to deliver");
        r.stop(&id).await.unwrap();
    }

    /// The first end of an adopted run is the failure of its revival, which told nobody that nothing is left to stop.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_exit_after_a_failed_revival_of_an_adopted_run_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        until_session_file(&r, &id).await;
        orphan_all_runs(&dir.path().join("runs"));
        let broken = Settings {
            child_command: vec!["/nonexistent/spidair".into()],
            ..settings(4)
        };
        let later = Runner::new(broken, vec![], dir.path().join("runs"), dir.path().into(), 0, None);
        later.reply(&id, "go on").await.unwrap_err();
        tokio::time::timeout(Duration::from_secs(5), later.stop_all())
            .await
            .expect("the exit returns");
        r.stop(&id).await.unwrap();
    }

    /// Waits until the child has written its session file, from which a run is revived.
    #[cfg(unix)]
    async fn until_session_file(r: &Runner, id: &str) {
        let session = r.registry().session_path(id);
        let written = async {
            while !session.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(LONG, written).await.unwrap();
    }

    async fn reply_to(r: Arc<Runner>, id: RunId, text: &'static str) -> Result<()> {
        r.reply(&id, text).await
    }

    /// A child's setup that takes its time.
    async fn slow_setup() -> ChildSetup {
        tokio::time::sleep(Duration::from_millis(300)).await;
        ChildSetup::default()
    }

    /// A revival is overtaken before its child starts: the run is suspended, and another reply revives it. The first one waits
    /// for nothing, as the newer child may work for hours. Found by exploration on 2026-12-24.
    #[tokio::test]
    async fn an_overtaken_revival_does_not_wait_for_the_child_that_took_its_place() {
        let dir = tempfile::tempdir().unwrap();
        // The setup of the second child, which is the first revival's, takes as long as the test likes.
        let (entered, held) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let hook = second_setup_waits(Arc::clone(&entered), Arc::clone(&held));
        let (runs, cwd) = (dir.path().join("runs"), dir.path().to_path_buf());
        let r = Runner::with_timeout(settings(4), vec![], runs, cwd, 0, None, None, Some(hook));
        let id = r.launch(req("hello", dir.path())).unwrap();
        wait(&r, &id).await;
        let first = tokio::spawn(reply_to(Arc::clone(&r), id.clone(), "again"));
        entered.notified().await;
        r.suspend(&id).await.unwrap();
        r.reply(&id, "slow").await.unwrap();
        held.notify_one();
        let overtaken = tokio::time::timeout(LONG, first)
            .await
            .expect("the overtaken reply waits for the newer child");
        let refused = overtaken.unwrap().unwrap_err().to_string();
        assert!(refused.contains("has ended"), "{refused}");
        assert_eq!(status(&r, &id), RunStatus::Running, "the newer child works on");
        r.stop(&id).await.unwrap();
    }

    /// A hook under which the setup of the second child says it has begun and then waits to be told to go on; the others do
    /// not wait.
    fn second_setup_waits(entered: Arc<Notify>, held: Arc<Notify>) -> ChildHook {
        let children = Arc::new(AtomicUsize::new(0));
        Arc::new(move |_: &AgentDef| -> BoxFuture<'static, ChildSetup> {
            let (children, entered, held) = (Arc::clone(&children), Arc::clone(&entered), Arc::clone(&held));
            Box::pin(setup_of(children, entered, held))
        })
    }

    async fn setup_of(children: Arc<AtomicUsize>, entered: Arc<Notify>, held: Arc<Notify>) -> ChildSetup {
        if children.fetch_add(1, Ordering::SeqCst) == 1 {
            entered.notify_one();
            held.notified().await;
        }
        ChildSetup::default()
    }

    #[tokio::test]
    async fn a_reply_dropped_while_it_revives_leaves_the_run_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let slow: ChildHook = Arc::new(|_: &AgentDef| -> BoxFuture<'static, ChildSetup> { Box::pin(slow_setup()) });
        let runs = dir.path().join("runs");
        let r = Runner::with_timeout(
            settings(4),
            vec![],
            runs,
            dir.path().to_path_buf(),
            0,
            None,
            None,
            Some(slow),
        );
        let id = r.launch(req("hello", dir.path())).unwrap();
        let end = wait(&r, &id).await;
        let cut = tokio::time::timeout(Duration::from_millis(100), r.reply(&id, "again")).await;
        assert!(cut.is_err(), "the reply was cut while its child was set up");
        assert_eq!(wait(&r, &id).await, end, "the finished run is as it was");
        assert_eq!(status(&r, &id), RunStatus::Done);
        r.reply(&id, "once more").await.unwrap();
        assert_eq!(wait(&r, &id).await.text, "done: once more", "and can be revived again");
    }

    #[tokio::test]
    async fn a_revived_runs_worktree_is_locked_while_it_works() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@t"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-qm", "init", "--allow-empty"],
        ] {
            git(&repo, args);
        }
        let r = runner(dir.path(), 4, None);
        let mut q = req("hello", &repo);
        q.worktree = true;
        let id = r.launch(q).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        let path = r.registry().get(&id).unwrap().worktree.unwrap().path;
        r.reply(&id, "slow").await.unwrap();
        // Another session of the repository starts now and prunes: the worktree is clean, and idle for longer than 0 days.
        let later = std::time::SystemTime::now() + Duration::from_hours(48);
        let report = crate::prune::prune(&repo, 1, later);
        assert!(path.is_dir(), "the working run's worktree was removed: {report:?}");
        r.stop(&id).await.unwrap();
        let report = crate::prune::prune(&repo, 1, later);
        assert!(!path.is_dir(), "the ended run's worktree is unlocked again: {report:?}");
    }

    #[tokio::test]
    async fn an_exit_after_a_failed_restart_does_not_hang_on_the_killed_runs() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &id, RunStatus::Running).await;
        assert_eq!(r.kill_children(), 1);
        // The hand-over failed, so this engine goes on and quits later.
        tokio::time::timeout(LONG, r.stop_all())
            .await
            .expect("the killed runs have ended");
    }

    #[tokio::test]
    async fn two_replies_that_wait_for_a_slot_do_not_both_prompt_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1, None);
        let a = r.launch(req("ask", dir.path())).unwrap();
        assert_eq!(wait(&r, &a).await.status, RunStatus::Waiting);
        let b = r.launch(req("slow", dir.path())).unwrap();
        until_status(&r, &b, RunStatus::Running).await;
        let reply = |text: &'static str| tokio::spawn(reply_to(Arc::clone(&r), a.clone(), text));
        let first = reply("slow");
        until_status(&r, &a, RunStatus::Queued).await;
        let second = reply("the other answer");
        tokio::time::sleep(Duration::from_millis(100)).await;
        r.stop(&b).await.unwrap();
        for replied in [first, second] {
            tokio::time::timeout(LONG, replied)
                .await
                .expect("both replies are taken")
                .unwrap()
                .unwrap();
        }
        assert_eq!(
            wait(&r, &a).await.text,
            "steered: the other answer",
            "the second reply steers the working run"
        );
    }

    #[tokio::test]
    async fn a_question_answered_while_the_run_works_is_not_asked_again_at_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        let id = r.launch(req("ask and work on", dir.path())).unwrap();
        let mut rx = r.registry().subscribe();
        let asked = rx.wait_for(|_| r.registry().get(&id).unwrap().question.is_some());
        tokio::time::timeout(LONG, asked).await.unwrap().unwrap();
        r.reply(&id, "the left one").await.unwrap();
        let seg = wait(&r, &id).await;
        assert_eq!(
            (seg.status, seg.text.as_str()),
            (RunStatus::Done, "steered: the left one")
        );
    }

    /// One command of the storm below, chosen by `n`, on run `id`.
    async fn command(r: &Arc<Runner>, id: &str, n: u64) {
        let _ = match n % 7 {
            0 => r.stop(id).await,
            1 => r.suspend(id).await,
            2 => r.interrupt(id).await,
            3 => r.steer(id, "left").await,
            4 => r.reply(id, "slow").await,
            5 => r.reply(id, "ask").await,
            _ => r.reply(id, "hello").await,
        };
    }

    /// Run `id` has ended in the registry and for its waiters, and its child is gone.
    async fn assert_ended(r: &Runner, id: &str, round: u64) {
        let node = r.registry().get(id).unwrap();
        let segment = tokio::time::timeout(LONG, r.wait(id)).await;
        assert!(segment.is_ok(), "round {round}: {id} is wedged as {:?}", node.status);
        assert!(
            !matches!(node.status, RunStatus::Running | RunStatus::Queued),
            "round {round}: {id} still shows {:?}",
            node.status
        );
        #[cfg(unix)]
        if let Some(pid) = node.pid {
            assert!(
                !crate::platform::pid_alive(pid),
                "round {round}: the child of {id} still runs"
            );
        }
    }

    /// Commands on the same runs from many callers at once, a third of them dropped halfway (as an aborted tool call is):
    /// whatever the order, no run is left wedged. The exit ends every run and returns, every active-run slot is free again
    /// and no child process is left. `SPIDAIR_STORM_ROUNDS` runs more rounds than the gate does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_storm_of_commands_wedges_no_run() {
        let rounds = std::env::var("SPIDAIR_STORM_ROUNDS").ok().and_then(|n| n.parse().ok());
        for round in 0..rounds.unwrap_or(3_u64) {
            storm_round(round).await;
        }
    }

    async fn storm_round(round: u64) {
        const SLOTS: usize = 2;
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), SLOTS, None);
        let ids: Vec<RunId> = ["slow", "ask", "hello"]
            .iter()
            .map(|task| r.launch(req(task, dir.path())).unwrap())
            .collect();
        // A linear congruential generator: the same commands in the same round, in whatever order they land.
        let mut seed = round.wrapping_mul(7919) + 1;
        let mut next = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed >> 33
        };
        let mut storm = tokio::task::JoinSet::new();
        for _ in 0..40 {
            let (n, delay, cut) = (next(), next() % 400, next() % 3 == 0);
            let id = ids[usize::try_from(next()).unwrap() % ids.len()].clone();
            // A dropped caller is one that waits a few milliseconds at most.
            let patience = if cut { Duration::from_millis(n % 20) } else { LONG * 2 };
            let r = Arc::clone(&r);
            storm.spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                let _ = tokio::time::timeout(patience, command(&r, &id, n)).await;
            });
        }
        // Replies may still wait for a slot that a working run holds: the exit below lets them go.
        tokio::time::sleep(Duration::from_millis(600)).await;
        let exit = tokio::time::timeout(LONG, r.stop_all()).await;
        assert!(exit.is_ok(), "round {round}: the exit hangs");
        storm.shutdown().await;
        // A reply that took its slot during the exit revived its run: an engine that exits stops its agent first.
        tokio::time::timeout(LONG, r.stop_all()).await.expect("the second exit");
        for id in &ids {
            assert_ended(&r, id, round).await;
        }
        for _ in 0..SLOTS {
            let slot = tokio::time::timeout(LONG, r.budget().slot()).await;
            slot.expect("every slot is free again").forget();
        }
    }

    /// Whether git lists a locked worktree in `repo`.
    fn any_worktree_locked(repo: &Path) -> bool {
        let list = StdCommand::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .arg("-C")
            .arg(repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&list.stdout).contains("\nlocked")
    }

    /// The revival locks the worktree before it finds that the budget starts no child: a lock left behind would keep the
    /// worktree from being pruned.
    #[tokio::test]
    async fn a_failed_revival_leaves_the_worktree_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let r = runner(dir.path(), 4, None);
        let mut q = req("hello", &repo);
        q.worktree = true;
        let spent = Limits {
            max_tokens: Some(5),
            ..Limits::NONE
        };
        let id = r.launch_with(q, spent).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Failed);
        assert!(!any_worktree_locked(&repo));
        r.reply(&id, "again").await.unwrap_err();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Failed, "its old end is back");
        assert!(!any_worktree_locked(&repo));
    }

    /// A finished run whose result was not delivered before the engine died is delivered by the next process and can be
    /// replied to there: the reply revives it from its session.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_finished_run_delivered_after_a_restart_can_be_replied_to() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 4, None);
        r.set_session(Some("s1"));
        let id = r.launch(req("hello", dir.path())).unwrap();
        assert_eq!(wait(&r, &id).await.status, RunStatus::Done);
        r.registry().expect_delivery(std::slice::from_ref(&id), "job-1");
        orphan_all_runs(&dir.path().join("runs"));
        let later = runner(dir.path(), 4, None);
        later.set_session(Some("s1"));
        assert_eq!(later.registry().undelivered("s1").len(), 1, "the result is owed");
        later.reply(&id, "next").await.unwrap();
        let seg = wait(&later, &id).await;
        assert_eq!(seg.status, RunStatus::Done, "{}", seg.text);
        assert!(seg.text.contains("done: next"), "{}", seg.text);
    }
}
