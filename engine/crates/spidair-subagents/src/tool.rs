//! The `subagent` and `contact_supervisor` tools.
//!
//! `subagent` launches runs (single, parallel or a chain) and returns at once: their segments go on in a job whose
//! result arrives as a message, while the run tree streams as the call's updates. It also controls runs (`action`).
//! `contact_supervisor` is registered in child processes; the parent sees the call in the child's events.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_budget::Limits;
use spidair_types::{
    BoxFuture, CancelToken, Job, Model, Result, SubagentModel as _, ThinkingLevel, Tool, ToolContext, ToolDef,
    ToolOutcome, ToolOutput, ToolUpdates, supported_thinking_levels,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::agents::{self, DEFAULT_AGENT};
use crate::job_progress::reporting;
use crate::model::{AgentDef, RunId, RunNode, RunStatus, Segment};
use crate::runner::{EXIT_TEXT, LaunchRequest, Runner, lists_subagent};
use crate::tree::{Registry, render};

/// Minimum time between two progress updates.
const THROTTLE: Duration = Duration::from_millis(200);

const USAGE: &str = "Give exactly one of: action, task (single run), tasks (parallel runs) or chain (sequential runs).";

/// What the parent run has left, read when a call launches runs (see [`SubagentTool::with_budget`]). It counts what the
/// run's children have committed, so it is what a new allocation may be taken from.
pub type Remaining = Arc<dyn Fn() -> Limits + Send + Sync>;

/// The models a spawn's model is checked against, read at each check ([`SubagentTool::with_model_reader`]): the host reads
/// the model files again then, so a mark changed after startup is what the next spawn sees. An `Err` is the reason the
/// files could not be read; the spawn is refused with it.
pub type ModelReader = Arc<dyn Fn() -> std::result::Result<Vec<Model>, String> + Send + Sync>;

/// Whether a spawn may run a catalogue model the operator has not marked for subagents (see
/// [`SubagentTool::with_model_approval`]). The host asks the operator on screen; `Ok` lets this spawn run, and `Err` is the
/// refusal the model reads. Only an operator's allow gives `Ok`: with nobody to ask, the host refuses.
pub trait ModelApproval: Send + Sync {
    /// Whether the host has anyone to ask (a screen). Without one the tool refuses the spawn itself, naming the marked
    /// models, and does not call [`ModelApproval::allow`].
    fn can_ask(&self) -> bool;

    /// Whether one spawn may run `model` (`provider/id`), as the operator answers it. Called only when [`can_ask`] is true.
    ///
    /// [`can_ask`]: ModelApproval::can_ask
    fn allow(&self, model: &str) -> BoxFuture<'_, std::result::Result<(), String>>;
}

/// The `subagent` tool.
pub struct SubagentTool {
    runner: Arc<Runner>,
    remaining: Option<Remaining>,
    check: SpawnCheck,
}

/// The model check of a spawn: the models the files say now ([`ModelReader`]), and the operator's say on an unmarked one
/// ([`ModelApproval`]). Without a reader a spawn is refused: there are no marks to judge its model by.
#[derive(Clone, Default)]
struct SpawnCheck {
    models: Option<ModelReader>,
    /// `None`: an unmarked model is refused, as one the operator did not mark.
    approval: Option<Arc<dyn ModelApproval>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    List,
    Status,
    Reply,
    Steer,
    Interrupt,
    Stop,
    Budget,
}

/// Tokens and dollars a call names: an allocation for a spawn, or the new allocation of a run (`budget`).
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AllocationArg {
    tokens: Option<u64>,
    cost: Option<f64>,
}

/// A change to a run's allocation (`delta`): added to it, negative to take away.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeltaArg {
    tokens: Option<i64>,
    cost: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    agent: Option<String>,
    task: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    unlisted_model: Option<String>,
    thinking: Option<ThinkingLevel>,
    worktree: Option<bool>,
    budget: Option<AllocationArg>,
}

#[derive(Debug, Deserialize)]
struct Args {
    agent: Option<String>,
    task: Option<String>,
    tasks: Option<Vec<Step>>,
    chain: Option<Vec<Step>>,
    cwd: Option<PathBuf>,
    model: Option<String>,
    unlisted_model: Option<String>,
    thinking: Option<ThinkingLevel>,
    #[serde(default)]
    worktree: bool,
    action: Option<Action>,
    id: Option<String>,
    message: Option<String>,
    budget: Option<AllocationArg>,
    delta: Option<DeltaArg>,
}

/// A spawn as the call names it: its launch request, and whether its model came in `unlisted_model` (the operator may be
/// asked about it) rather than in `model` (an unmarked model is refused).
struct Spawn {
    req: LaunchRequest,
    unlisted: bool,
}

/// What a call waits for: runs already launched, then chain steps still to launch (each after the previous is done).
struct Plan {
    /// When the runs are expected to be delivered under the call's job, once it has moved to the background.
    delivery: Arc<Mutex<Delivery>>,
    /// A reply's send to its run. It may wait for an active-run slot, so it runs in the job, not in the call. `Err` is the
    /// reason the run did not take the reply.
    send: Option<BoxFuture<'static, std::result::Result<(), String>>>,
    launched: Vec<RunId>,
    rest: Vec<Spawn>,
    chain: bool,
    /// Read again for each chain step: the steps before it may have spent the parent's budget.
    remaining: Option<Remaining>,
    /// Checks each chain step's model as the step launches (see [`SpawnCheck`]).
    check: SpawnCheck,
    /// What a cancel of the job does to its runs.
    on_abort: OnAbort,
}

/// What a cancel of the job does to its runs. A spawn's runs are suspended (they end `interrupted`, resumable by a
/// reply); a reply interrupts the turn it sent, so its child stays resumable. The turn's abort does not reach the job: a
/// call returns at once, and its runs go on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnAbort {
    Suspend,
    Interrupt,
}

/// When a call's runs are expected under its job (see `Registry::expect_delivery`): once the call has its job and its
/// reply, if it has one, was taken. Until then a run's last report is the one from before the reply,
/// and an exit would hand that over as the answer.
#[derive(Default)]
struct Delivery {
    /// The call's reply has not been taken by its run yet.
    unsent: bool,
    /// The call's job.
    job: Option<String>,
}

impl Delivery {
    fn expect(&self, registry: &Registry, ids: &[RunId]) {
        if let (false, Some(job)) = (self.unsent, &self.job) {
            registry.expect_delivery(ids, job);
        }
    }

    fn lock(delivery: &Mutex<Self>) -> std::sync::MutexGuard<'_, Self> {
        delivery.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sent(delivery: &Mutex<Self>, registry: &Registry, ids: &[RunId]) {
        let mut delivery = Self::lock(delivery);
        delivery.unsent = false;
        delivery.expect(registry, ids);
    }

    /// A chain step launched once the call has moved to the background is expected under its job like the steps before
    /// it: a start after this process ends delivers each finished step, not only the first.
    fn step(delivery: &Mutex<Self>, registry: &Registry, id: &RunId) {
        if let Some(job) = &Self::lock(delivery).job {
            registry.expect_also(id, job);
        }
    }

    fn detached(delivery: &Mutex<Self>, registry: &Registry, ids: &[RunId], job: &str) {
        let mut delivery = Self::lock(delivery);
        delivery.job = Some(job.to_owned());
        delivery.expect(registry, ids);
    }
}

/// The error for an agent name no definition has, listing the valid names.
fn unknown_agent(name: &str, defs: &[AgentDef]) -> String {
    let valid: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    format!("unknown agent {name}; valid: {}", valid.join(", "))
}

/// How many model ids a refusal names at most: the refusal is read by the model, and a long list is noise.
const REFUSAL_LIST_MAX: usize = 8;

/// The models a rejected call is pointed at, `provider/id`, at most [`REFUSAL_LIST_MAX`] and then `+N more`: the ones
/// the operator marked `[sub]`, which are the only ones [`spidair_types::subagent_may_run`] lets run, so the tool's
/// hint and the picker agree. With none marked it says how to mark one.
fn capable_models(models: &[Model]) -> String {
    let shown = allowed_models(models, None);
    if shown.is_empty() {
        // Written for the model that reads it: "mark one with Ctrl+D" asked it for a key press only the user can make,
        // and it retried (Opus 5.5 feedback, 2026-12-03).
        return "none is marked, so subagents are off in this session: do the work yourself (only the user can mark a model, with Ctrl+D in /model)".to_owned();
    }
    let mut list: Vec<String> = shown.iter().take(REFUSAL_LIST_MAX).map(|m| m.full_id()).collect();
    if let Some(more) = shown.len().checked_sub(REFUSAL_LIST_MAX).filter(|n| *n > 0) {
        list.push(format!("+{more} more"));
    }
    list.join(", ")
}

/// The levels named in a refusal, `off, low, ...`.
fn level_names(levels: &[ThinkingLevel]) -> String {
    levels.iter().map(|l| l.as_str()).collect::<Vec<_>>().join(", ")
}

/// The models a call may name for `agent`, in catalogue order: the capable ones, narrowed to the agent's
/// `subagentModels:` when it has one. This is what the tool accepts, and what `/model --subagent` offers (see the
/// contract test in `spidair`), because both are [`spidair_types::subagent_may_run`].
pub fn allowed_models<'a>(models: &'a [Model], agent: Option<&AgentDef>) -> Vec<&'a Model> {
    spidair_types::subagent_capable(models, agent.and_then(|a| a.subagent_models.as_deref()))
}

/// The model `requested` names (`provider/id` or a bare id, case-insensitive). `provider/id` comes first, as the child
/// reads it: an id can hold a slash and look like another provider's model. Of several with a bare id, a marked one.
fn find_model<'a>(models: &'a [Model], requested: &str) -> Option<&'a Model> {
    let full = models.iter().find(|m| m.full_id().eq_ignore_ascii_case(requested));
    let by_id = || models.iter().filter(|m| m.id.eq_ignore_ascii_case(requested));
    full.or_else(|| by_id().find(|m| spidair_types::subagent_may_run(*m, None)))
        .or_else(|| by_id().next())
}

/// What the child is given for `requested`: the model that was checked, as `provider/id`, since the child reads a text by
/// its own rules and could run another one. A bare id that several providers have is left to the child (it knows which
/// are signed in) only when all of them are marked.
fn as_run(models: &[Model], requested: &str) -> String {
    let same_id = || models.iter().filter(|m| m.id.eq_ignore_ascii_case(requested));
    let any_will_do = same_id().count() > 1 && same_id().all(|m| spidair_types::subagent_may_run(m, None));
    match find_model(models, requested) {
        Some(model) if !any_will_do => model.full_id(),
        _ => requested.to_owned(),
    }
}

/// The provider and id `reference` names: split at the first `/`, a bare id having an empty provider.
fn split_reference(reference: &str) -> (&str, &str) {
    reference.split_once('/').unwrap_or(("", reference))
}

/// The catalogue model `requested` names when it lacks the operator's `[sub]` mark: one the host may ask the operator
/// about (see [`ModelApproval`]). `None` for a marked model, and for one the catalogue does not list.
fn unmarked_model(models: &[Model], requested: &str) -> Option<String> {
    find_model(models, requested)
        .filter(|m| !spidair_types::subagent_may_run(*m, None))
        .map(Model::full_id)
}

/// Why a spawn of `requested` at `thinking` may not run for `agent`, `None` when it may. The model must carry the
/// operator's `[sub]` mark (`subagent: true`) and, when the agent names `subagentModels`, be one of those, unless
/// `askable`: the model is unmarked and the operator may be asked about it, which the caller does after this check. The
/// level, when given, must be one the model supports: a subagent is not clamped to a level it lacks. An empty catalogue
/// refuses every spawn: with no model marked, none may run.
fn model_rejection(
    models: &[Model],
    agent: Option<&AgentDef>,
    requested: &str,
    thinking: Option<ThinkingLevel>,
    askable: bool,
) -> Option<String> {
    if models.is_empty() {
        return Some("no subagent models are marked (models.json has none); mark one with Ctrl+D in /model".to_owned());
    }
    let model = find_model(models, requested);
    if !askable && !model.is_some_and(|m| spidair_types::subagent_may_run(m, None)) {
        let id = model.map_or_else(|| requested.to_owned(), Model::full_id);
        return Some(format!(
            "model {id} is not marked [sub], so it cannot run a subagent; marked: {}",
            capable_models(models)
        ));
    }
    if let Some(agent) = agent
        && let Some(allowed) = agent.subagent_models.as_deref()
    {
        let key = model.map_or_else(|| split_reference(requested), Model::subagent_key);
        if !allowed.iter().any(|r| spidair_types::reference_names(r, key)) {
            let id = model.map_or_else(|| requested.to_owned(), Model::full_id);
            let list = if allowed.is_empty() {
                "no model (subagentModels is empty)".to_owned()
            } else {
                allowed.join(", ")
            };
            return Some(format!(
                "model {id} is not in {}'s subagentModels; it may use: {list}",
                agent.name
            ));
        }
    }
    let model = model?;
    let thinking = thinking?;
    let levels = supported_thinking_levels(model);
    if levels.contains(&thinking) {
        return None;
    }
    Some(format!(
        "model {} supports thinking levels: {}; thinking {} is not one of them",
        model.full_id(),
        level_names(&levels),
        thinking.as_str()
    ))
}

/// The parent's remainder at this moment; no remainder means no limits from the parent.
fn parent_remaining(remaining: Option<&Remaining>) -> Limits {
    remaining.map_or(Limits::NONE, |remaining| remaining())
}

/// The limits a call names in `budget` as an allocation. Turns are not allocated (no commitment counts them).
fn limits_of(amount: AllocationArg) -> Limits {
    Limits {
        max_turns: None,
        max_tokens: amount.tokens,
        max_cost_usd: amount.cost,
    }
}

/// Launches `req` with its allocation (see [`allocation_of`]). What is left is read and taken in one step: the calls of one
/// response run at the same time, and two of them would be given the same rest.
pub(crate) fn launch_allocated(
    runner: &Arc<Runner>,
    remaining: Option<&Remaining>,
    req: LaunchRequest,
) -> crate::model::Result<RunId> {
    let _granting = runner.granting();
    let allocation = allocation_of(remaining, req.budget).map_err(crate::model::Error::Budget)?;
    runner.launch_with(req, allocation)
}

/// The allocation a spawn gets: the limits its call names, else a quarter of what the parent has left on each axis the
/// parent limits. More than the parent has left is refused. An axis the parent does not limit is unlimited, unless the
/// call names it.
pub(crate) fn allocation_of(
    remaining: Option<&Remaining>,
    requested: Option<Limits>,
) -> std::result::Result<Limits, String> {
    let asked = requested.unwrap_or_default();
    asked.validate().map_err(|e| e.to_string())?;
    let left = parent_remaining(remaining);
    let max_tokens = match (asked.max_tokens, left.max_tokens) {
        (Some(want), Some(have)) if want > have => {
            return Err(format!(
                "the allocation asks for {want} tokens but the parent has {have} left"
            ));
        }
        (Some(want), _) => Some(want),
        (None, have) => have.map(|have| have / 4),
    };
    let max_cost_usd = match (asked.max_cost_usd, left.max_cost_usd) {
        (Some(want), Some(have)) if want > have => {
            return Err(format!(
                "the allocation asks for ${want:.2} but the parent has ${have:.2} left"
            ));
        }
        (Some(want), _) => Some(want),
        (None, have) => have.map(|have| have / 4.0),
    };
    Ok(Limits {
        max_turns: left.max_turns,
        max_tokens,
        max_cost_usd,
    })
}

/// Sets the axes `set` names on `next`: zero revokes an axis (its allocation becomes what the run has spent).
fn set_axes(next: &mut Limits, set: AllocationArg, node: &RunNode) -> std::result::Result<(), String> {
    if let Some(tokens) = set.tokens {
        next.max_tokens = Some(if tokens == 0 { node.spent_tokens() } else { tokens });
    }
    if let Some(cost) = set.cost {
        if !cost.is_finite() || cost < 0.0 {
            return Err(format!("a cost allocation must be a finite amount, not {cost}"));
        }
        next.max_cost_usd = Some(if cost > 0.0 { cost } else { node.spent_cost() });
    }
    Ok(())
}

/// Adds `delta` to the axes it names on `next`; an allocation below zero is refused.
fn add_delta(next: &mut Limits, delta: DeltaArg) -> std::result::Result<(), String> {
    // A delta changes a limit there is: counted from zero, "more" would cap a run that had none, below what it spent.
    let none = |axis: &str| {
        format!("the run has no {axis} limit, so there is nothing to change by a delta: set one with budget")
    };
    if let Some(by) = delta.tokens {
        next.max_tokens = Some(shifted(next.max_tokens.ok_or_else(|| none("token"))?, by)?);
    }
    if let Some(by) = delta.cost {
        let cost = next.max_cost_usd.ok_or_else(|| none("cost"))? + by;
        if !cost.is_finite() || cost < 0.0 {
            return Err(format!("a delta of ${by:.2} would take the cost allocation below zero"));
        }
        next.max_cost_usd = Some(cost);
    }
    Ok(())
}

/// `current` moved by `by` (a delta), refused below zero.
fn shifted(current: u64, by: i64) -> std::result::Result<u64, String> {
    u64::try_from(i128::from(current) + i128::from(by))
        .map_err(|_| format!("a delta of {by} would take the allocation below zero"))
}

impl SpawnCheck {
    /// Checks a spawn's model `requested`, for `agent` at `thinking`, against the marks the files say now (see
    /// [`model_rejection`]). An unmarked model goes to the operator when there is one to ask, and is refused otherwise.
    /// `Ok` when the spawn may start; `Err` is its refusal. Without a reader there are no marks to judge by, so the spawn
    /// is refused. `Ok` holds what the child is given as its model (see [`as_run`]).
    async fn model(
        &self,
        agent: Option<&AgentDef>,
        requested: &str,
        thinking: Option<ThinkingLevel>,
        asked: bool,
    ) -> std::result::Result<String, String> {
        let Some(read) = &self.models else {
            return Err("no subagent marks available, so the model cannot be checked".to_owned());
        };
        // The files are read on a blocking thread: the read is file I/O, and this runs on the async runtime.
        let read = Arc::clone(read);
        let models = tokio::task::spawn_blocking(move || read())
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(|e| format!("models.json could not be read, so the model cannot be checked: {e}"))?;
        let unmarked = unmarked_model(&models, requested).filter(|_| asked && self.approval.is_some());
        if let Some(reason) = model_rejection(&models, agent, requested, thinking, unmarked.is_some()) {
            return Err(reason);
        }
        match (unmarked, &self.approval) {
            (Some(id), Some(approval)) if approval.can_ask() => approval.allow(&id).await.map(|()| id),
            (Some(id), _) => Err(unasked_refusal(&id, &models)),
            (None, _) => Ok(as_run(&models, requested)),
        }
    }

    /// A spawn's model and thinking level, as the call names them: the shape every spawn must have. Reads no marks.
    fn shape(spawn: &Spawn) -> std::result::Result<(&str, ThinkingLevel), String> {
        let Some(model) = spawn.req.model.as_deref() else {
            return Err("model is required for a spawn".to_owned());
        };
        let Some(thinking) = spawn.req.thinking else {
            return Err(format!(
                "thinking is required for a spawn; levels: {}",
                level_names(&ThinkingLevel::ALL)
            ));
        };
        Ok((model, thinking))
    }

    /// [`SpawnCheck::model`] for a spawn, which names its model and thinking level (the schema requires both; see
    /// [`SpawnCheck::shape`]).
    async fn request(&self, runner: &Runner, spawn: &mut Spawn) -> std::result::Result<(), String> {
        let (model, thinking) = Self::shape(spawn)?;
        let name = spawn.req.agent.as_deref().unwrap_or(DEFAULT_AGENT);
        let agent = agents::find(runner.agents(), name).ok();
        let run = self.model(agent, model, Some(thinking), spawn.unlisted).await?;
        spawn.req.model = Some(run);
        Ok(())
    }
}

impl SubagentTool {
    /// The tool, launching through `runner`. Children get the limits of their agent without a parent remainder.
    pub fn new(runner: Arc<Runner>) -> Self {
        Self {
            runner,
            remaining: None,
            check: SpawnCheck::default(),
        }
    }

    /// The tool, launching through `runner`; each call narrows its children by `remaining()`, what the parent's run
    /// has left (the parent's `Budget::remaining` of its run limits).
    pub fn with_budget(runner: Arc<Runner>, remaining: Remaining) -> Self {
        Self {
            runner,
            remaining: Some(remaining),
            check: SpawnCheck::default(),
        }
    }

    /// The tool, checking each spawn's model against the models `read` returns at that spawn: a model the metadata marks
    /// `subagent: false` is refused (see [`model_rejection`]), as is one an agent's `subagentModels` leaves out. A host
    /// reads the model files there, so a mark changed after startup decides the next spawn, not the one the process
    /// started with.
    #[must_use]
    pub fn with_model_reader(mut self, read: ModelReader) -> Self {
        self.check.models = Some(read);
        self
    }

    /// The tool, letting a spawn run a catalogue model the operator has not marked for subagents once `approval` allows
    /// it, for that spawn. The schema names no model, so the call names it anyway. Without an approval such a call is
    /// refused, as before. An agent's `subagentModels` still has to name the model.
    #[must_use]
    pub fn with_model_approval(mut self, approval: Arc<dyn ModelApproval>) -> Self {
        self.check.approval = Some(approval);
        self
    }

    async fn call(&self, args: Value, ctx: ToolContext) -> ToolOutcome {
        let args: Args = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return done_err(format!("bad arguments: {e}. {USAGE}")),
        };
        let modes = [
            args.action.is_some(),
            args.task.is_some(),
            args.tasks.is_some(),
            args.chain.is_some(),
        ];
        if modes.iter().filter(|m| **m).count() != 1 {
            return done_err(USAGE);
        }
        let plan = match self.plan(args, &ctx).await {
            Ok(plan) => plan,
            Err(outcome) => return outcome,
        };
        // Every call returns at once: its runs (and a reply's send to its run) go on in the job, and the result arrives
        // as a message. An `async` argument is accepted and ignored.
        let runner = Arc::clone(&self.runner);
        let agents: Vec<String> = plan.launched.iter().map(|id| agent_of(&runner, id)).collect();
        let budget = runner.budget();
        let withheld = withheld_note(
            &agents,
            runner.agents(),
            budget.may_spawn(budget.depth() + 1),
            budget.limit(),
        );
        // A reply is sent in the job: a run that does not take it says so there, so it is not "started" yet.
        let (done, or_refusal) = if plan.send.is_some() {
            (
                "Started delivering your reply to",
                ", or why the run did not take the reply",
            )
        } else {
            ("Started", "")
        };
        let receipt = format!(
            "{done} {} ({}). The result arrives as a message{or_refusal}. Control: subagent \
             action=status|steer|reply|interrupt|stop id=<id>.{withheld}",
            plan.launched.join(", "),
            agents.join(", ")
        );
        let (mut job, completer) = Job::new(receipt);
        // A result is always a job message, never answered in the call (see `Job::delegated`).
        job.delegated = true;
        // Each run's session file grows as its child works: the watchdog reads it as the job's progress.
        job.logs = plan
            .launched
            .iter()
            .filter_map(|id| runner.registry().get(id))
            .map(|node| node.session_file())
            .collect();
        Delivery::detached(&plan.delivery, runner.registry(), &plan.launched, &job.id);
        let ids = Arc::new(Mutex::new(plan.launched.clone()));
        let (lines, progress) = mpsc::unbounded_channel();
        job.progress = Some(progress);
        // The call's updates go on as its job runs: a parent shows and keeps the run tree.
        let updates = ctx.updates.clone();
        tokio::spawn(async move {
            let registry = Arc::clone(runner.registry());
            let work = run_work(runner, plan, Arc::clone(&ids), completer.cancel.clone(), updates);
            completer.complete(reporting(&registry, &ids, lines, work).await);
        });
        ToolOutcome::Pending(job)
    }

    /// Runs an action or launches the runs of a call; `Err` is the finished outcome.
    async fn plan(&self, args: Args, ctx: &ToolContext) -> std::result::Result<Plan, ToolOutcome> {
        let cwd = args.cwd.clone().unwrap_or_else(|| ctx.cwd.clone());
        let named_twice = names_twice(args.model.as_ref(), args.unlisted_model.as_ref())
            || args
                .tasks
                .iter()
                .chain(&args.chain)
                .flatten()
                .any(|s| names_twice(s.model.as_ref(), s.unlisted_model.as_ref()));
        if named_twice {
            return Err(done_err(
                "give a spawn's model as model (a marked model) or as unlisted_model, not both",
            ));
        }
        if args.budget.is_some() && (args.tasks.is_some() || args.chain.is_some()) {
            return Err(done_err(
                "budget is per step with tasks or chain: give each step its own budget, not one at the top level",
            ));
        }
        let req = |s: Step| Spawn {
            unlisted: s.model.is_none() && s.unlisted_model.is_some(),
            req: LaunchRequest {
                agent: s.agent.or_else(|| args.agent.clone()),
                task: s.task,
                cwd: s.cwd.unwrap_or_else(|| cwd.clone()),
                worktree: s.worktree.unwrap_or(args.worktree),
                model: s.model.or(s.unlisted_model),
                thinking: s.thinking,
                budget: s.budget.map(limits_of),
            },
        };
        let (reqs, chain): (Vec<Spawn>, bool) = match (args.action, args.task, args.tasks, args.chain) {
            (Some(action), ..) => {
                return self
                    .action(action, args.id, args.message, args.budget, args.delta)
                    .await;
            }
            (_, Some(task), ..) => {
                let step = Step {
                    task,
                    model: args.model.clone(),
                    unlisted_model: args.unlisted_model.clone(),
                    thinking: args.thinking,
                    budget: args.budget,
                    ..Step::default()
                };
                (vec![req(step)], false)
            }
            (_, _, Some(tasks), _) => (tasks.into_iter().map(req).collect(), false),
            (.., Some(steps)) => (steps.into_iter().map(req).collect(), true),
            _ => return Err(done_err(USAGE)),
        };
        if reqs.is_empty() {
            return Err(done_err(format!("no tasks given. {USAGE}")));
        }
        self.launch(reqs, chain).await
    }

    /// Checks the agents, reserves the spawns (all or nothing) and launches the first chain step or all runs. When a
    /// launch fails, the runs already launched are stopped and the unused spawns are released.
    async fn launch(&self, mut reqs: Vec<Spawn>, chain: bool) -> std::result::Result<Plan, ToolOutcome> {
        for name in reqs.iter().filter_map(|r| r.req.agent.as_deref()) {
            agents::find(self.runner.agents(), name)
                .map_err(|_| done_err(unknown_agent(name, self.runner.agents())))?;
        }
        // Every spawn's shape (its model and thinking level are named) is checked as the call starts: a malformed spawn
        // refuses the call before any run starts. The marks are checked before any run starts too, for the call's spawns
        // and for a chain's first step; an unmarked model is asked about only when the call would otherwise run. A chain's
        // later steps read the marks as they launch (see `finish`): the marks may change while the steps before them run,
        // and an operator is asked about each step once.
        for r in &reqs {
            SpawnCheck::shape(r).map_err(done_err)?;
        }
        let at_call = if chain { 1 } else { reqs.len() };
        for r in reqs.iter_mut().take(at_call) {
            self.check.request(&self.runner, r).await.map_err(done_err)?;
        }
        let n = count(reqs.len());
        self.runner.budget().reserve(n).map_err(|e| done_err(e.to_string()))?;
        let rest = if chain { reqs.split_off(1) } else { Vec::new() };
        let mut launched = Vec::new();
        // Each allocation is taken from what is left after the runs before it were launched (they are reserved as soon
        // as they are registered).
        let launch = reqs.into_iter().try_for_each(|r| {
            launch_allocated(&self.runner, self.remaining.as_ref(), r.req).map(|id| launched.push(id))
        });
        if let Err(e) = launch {
            for id in &launched {
                let _ = self.runner.stop(id).await;
            }
            self.runner.budget().release(n - count(launched.len()));
            return Err(done_err(format!("launch failed: {e}")));
        }
        Ok(Plan {
            delivery: Arc::default(),
            send: None,
            launched,
            rest,
            chain,
            remaining: self.remaining.clone(),
            check: self.check.clone(),
            on_abort: OnAbort::Suspend,
        })
    }

    async fn action(
        &self,
        action: Action,
        id: Option<String>,
        message: Option<String>,
        budget: Option<AllocationArg>,
        delta: Option<DeltaArg>,
    ) -> std::result::Result<Plan, ToolOutcome> {
        let registry = self.runner.registry();
        let Some(id) = id else {
            return Err(match action {
                Action::List => done(ToolOutput::text(self.agent_list(true))),
                Action::Status => done(ToolOutput::text(status_all(&registry.snapshot()))),
                _ => done_err(format!("action {action:?} needs id")),
            });
        };
        let Some(node) = registry.get(&id) else {
            return Err(done_err(format!("unknown run {id}")));
        };
        let needs_message = matches!(action, Action::Reply | Action::Steer);
        let message = message.unwrap_or_default();
        if needs_message && message.is_empty() {
            return Err(done_err(format!("action {action:?} needs message")));
        }
        if matches!(action, Action::Budget) {
            return Err(match self.change_budget(&id, budget, delta).await {
                Ok(text) => done(ToolOutput::text(text).with_details(json!({"runs": registry.snapshot()}))),
                Err(e) => done_err(e),
            });
        }
        let r = &self.runner;
        let (result, verb) = match action {
            Action::List => return Err(done(ToolOutput::text(self.agent_list(true)))),
            Action::Status => {
                let (tree, path) = (render(std::slice::from_ref(&node)), node.output.display());
                let held = r.held_reply(&id).map_or_else(String::new, |reply| {
                    format!("\nIt waits for its job. Its last reply:\n{reply}")
                });
                return Err(done(ToolOutput::text(format!("{tree}Output: {path}{held}"))));
            }
            Action::Budget => unreachable!("handled above"),
            Action::Reply => {
                // A reply that revives the run takes its allocation's rest back from the parent: that must be there.
                if let Err(e) = headroom_to_revive(r, self.remaining.as_ref(), &id) {
                    return Err(done_err(e));
                }
                // A revival starts a child on the model the run was launched with, which is checked as a spawn's is.
                if let Some(model) = node.model.as_deref().filter(|_| r.revives(&id))
                    && let Err(e) = self
                        .check
                        .model(agents::find(r.agents(), &node.agent).ok(), model, node.thinking, true)
                        .await
                {
                    return Err(done_err(e));
                }
                let runner = Arc::clone(r);
                let target = id.clone();
                let remaining = self.remaining.clone();
                let send = Box::pin(async move {
                    let admit = || headroom_to_revive(&runner, remaining.as_ref(), &target);
                    let sent = runner.reply_admitted(&target, &message, &admit).await;
                    sent.map(drop).map_err(|e| e.to_string())
                });
                return Ok(Plan {
                    delivery: Arc::new(Mutex::new(Delivery {
                        unsent: true,
                        job: None,
                    })),
                    send: Some(send),
                    launched: vec![id],
                    rest: Vec::new(),
                    chain: false,
                    remaining: None,
                    check: self.check.clone(),
                    on_abort: OnAbort::Interrupt,
                });
            }
            Action::Steer => (r.steer(&id, &message).await, "Steered"),
            Action::Interrupt => (r.interrupt(&id).await, "Interrupted"),
            Action::Stop => (r.stop(&id).await, "Stopped"),
        };
        // The run tree goes with the result: the parent keeps it as this child's subtree, so it must show the state
        // this action left (a stopped run is not running any more).
        Err(match result {
            Ok(()) => {
                done(ToolOutput::text(format!("{verb} {id}.")).with_details(json!({"runs": registry.snapshot()})))
            }
            Err(e) => done_err(e.to_string()),
        })
    }

    /// `action=budget`: sets the allocation of run `id` (`set`: the axes it names, zero revokes, the allocation becomes
    /// what the run has spent) or changes it by `delta`. Raising it takes what the parent has left, refused above that.
    async fn change_budget(
        &self,
        id: &str,
        set: Option<AllocationArg>,
        delta: Option<DeltaArg>,
    ) -> std::result::Result<String, String> {
        if set.is_none() && delta.is_none() {
            return Err("action budget needs budget (the new allocation) or delta (a change)".to_owned());
        }
        self.grant(id, set, delta)?;
        self.runner.allocation_changed(id).await.map_err(|e| e.to_string())?;
        let line = self
            .runner
            .registry()
            .get(id)
            .and_then(|n| n.budget_line())
            .unwrap_or_else(|| "no limit".to_owned());
        Ok(format!("Budget of {id}: {line}"))
    }

    /// The change of [`SubagentTool::change_budget`] in the registry: read, checked and taken in one step (see
    /// [`launch_allocated`]).
    fn grant(&self, id: &str, set: Option<AllocationArg>, delta: Option<DeltaArg>) -> std::result::Result<(), String> {
        let registry = self.runner.registry();
        let _granting = self.runner.granting();
        let node = registry.get(id).ok_or_else(|| format!("unknown run {id}"))?;
        let mut next = node.allocation.unwrap_or_default();
        if let Some(set) = set {
            set_axes(&mut next, set, &node)?;
        }
        if let Some(delta) = delta {
            add_delta(&mut next, delta)?;
        }
        headroom_for(&self.runner, self.remaining.as_ref(), id, next)?;
        registry.set_allocation(id, Some(next)).map_err(|e| e.to_string())
    }

    /// `- name: description`, with the aliases it also answers to, and its tools and model when `detailed`.
    fn agent_list(&self, detailed: bool) -> String {
        // An agent started now runs one level down: when that level may not spawn, `subagent` is not listed for it, as
        // the child would not be offered it.
        let budget = self.runner.budget();
        let child_spawns = budget.may_spawn(budget.depth() + 1);
        let mut out = String::new();
        for a in self.runner.agents() {
            let _ = write!(out, "- {}: {}", a.name, a.description);
            let mut notes: Vec<String> = Vec::new();
            if !a.aliases.is_empty() {
                notes.push(format!("aliases: {}", a.aliases.join(", ")));
            }
            if detailed {
                let tools = a
                    .tools
                    .as_ref()
                    .map_or_else(|| "default".to_owned(), |t| listed_tools(t, child_spawns));
                let model = a.model.as_deref().unwrap_or("default");
                notes.push(format!("tools: {tools}"));
                notes.push(format!("model: {model}"));
                notes.extend(a.notes.iter().cloned());
            }
            if !notes.is_empty() {
                let _ = write!(out, " ({})", notes.join("; "));
            }
            out.push('\n');
        }
        out
    }
}

/// Whether the parent has what run `id` would take with `allocation`: the part of it the run does not already hold
/// (its charge). A spent run that is revived takes back its unspent allocation, so this is also checked for a reply.
fn headroom_for(
    runner: &Runner,
    remaining: Option<&Remaining>,
    id: &str,
    allocation: Limits,
) -> std::result::Result<(), String> {
    let charge = runner.charge_of(id);
    let left = parent_remaining(remaining);
    if let (Some(want), Some(have)) = (allocation.max_tokens, left.max_tokens) {
        let need = want.saturating_sub(charge.tokens);
        if need > have {
            return Err(format!(
                "the parent has {have} tokens left; {id} would take {need} more"
            ));
        }
    }
    if let (Some(want), Some(have)) = (allocation.max_cost_usd, left.max_cost_usd) {
        let need = (want - charge.cost_usd).max(0.0);
        if need > have {
            return Err(format!(
                "the parent has ${have:.2} left; {id} would take ${need:.2} more"
            ));
        }
    }
    Ok(())
}

/// What a run that is revived by itself is told.
const RESUME_MESSAGE: &str = "You were interrupted: the spidair engine ended (a restart, a closed terminal or a crash) \
    while you were working. It is running again. Check your worktree and what your last commands did before you go on, \
    then finish the task.";

/// A run that was working when its process ended, and what came of reviving it.
pub struct Resumed {
    /// The run's id.
    pub id: RunId,
    /// Its agent's name.
    pub agent: String,
    /// The end of its revived work, for the host to deliver; why it could not be revived, when it could not.
    pub outcome: std::result::Result<oneshot::Receiver<ToolOutput>, String>,
}

impl SubagentTool {
    /// Revives the runs of the open session that were working when their process ended (see
    /// [`Registry::take_resumable`](crate::tree::Registry::take_resumable)), each as a reply would: the parent's budget,
    /// the model marks and the run cap apply, so one beyond the cap waits queued. Returns once each is admitted or
    /// refused. A run's result is owed to the session like any other until the host has delivered it.
    pub async fn resume_interrupted(&self) -> Vec<Resumed> {
        let mut resumed = Vec::new();
        for node in self.runner.registry().take_resumable() {
            let outcome = self.resume_one(&node).await;
            if outcome.is_err() {
                self.runner.registry().give_up_resume(&node.id);
            }
            resumed.push(Resumed {
                id: node.id,
                agent: node.agent,
                outcome,
            });
        }
        resumed
    }

    async fn resume_one(&self, node: &RunNode) -> std::result::Result<oneshot::Receiver<ToolOutput>, String> {
        let runner = Arc::clone(&self.runner);
        headroom_to_revive(&runner, self.remaining.as_ref(), &node.id)?;
        if let Some(model) = node.model.as_deref() {
            let def = agents::find(runner.agents(), &node.agent).ok();
            self.check.model(def, model, node.thinking, false).await?;
        }
        let (admitted_tx, admitted) = oneshot::channel();
        let (end_tx, end) = oneshot::channel();
        let (remaining, id) = (self.remaining.clone(), node.id.clone());
        let mut changes = runner.registry().subscribe();
        tokio::spawn(async move {
            let admit = || headroom_to_revive(&runner, remaining.as_ref(), &id);
            let mut reply = std::pin::pin!(runner.reply_admitted(&id, RESUME_MESSAGE, &admit));
            let mut admitted_tx = Some(admitted_tx);
            // Queued for a place: admitted, and the reply itself returns only once the run has one.
            let sent = loop {
                tokio::select! {
                    biased;
                    sent = &mut reply => break sent,
                    Ok(()) = changes.changed(), if admitted_tx.is_some() => {
                        if runner.registry().get(&id).is_some_and(|n| n.status == RunStatus::Queued)
                            && let Some(tx) = admitted_tx.take()
                        {
                            let _ = tx.send(Ok(()));
                        }
                    }
                }
            };
            if let Err(e) = &sent
                && let Some(tx) = admitted_tx.take()
            {
                let _ = tx.send(Err(e.to_string()));
                return;
            }
            if let Some(tx) = admitted_tx.take() {
                let _ = tx.send(Ok(()));
            }
            runner.registry().expect_delivery(std::slice::from_ref(&id), &id);
            let ended = match sent {
                Ok(_) => runner.wait(&id).await,
                Err(e) => Err(e),
            };
            let out = match ended {
                // The engine is ending again: nothing to deliver, the run is revived by the next one.
                Ok(segment) if segment.text == EXIT_TEXT => return,
                Ok(segment) => result(&runner, &[segment], ""),
                Err(e) => ToolOutput::error(format!("Run {id} could not be resumed: {e}")),
            };
            let _ = end_tx.send(out);
        });
        match admitted.await {
            Ok(Ok(())) => Ok(end),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("its revival ended without an answer".to_owned()),
        }
    }
}

/// A reply that revives a run takes its allocation's rest back from the parent: that must be there.
fn headroom_to_revive(runner: &Runner, remaining: Option<&Remaining>, id: &str) -> std::result::Result<(), String> {
    match runner.registry().get(id).and_then(|node| node.allocation) {
        Some(allocation) => headroom_for(runner, remaining, id, allocation),
        None => Ok(()),
    }
}

/// The sentence the spawn result adds when a started child's level withholds `subagent` (the depth limit, see
/// `runner::prompt_for_level`): the parent must not wait for workers the child cannot start. Empty when none is withheld.
fn withheld_note(started: &[String], defs: &[AgentDef], may_spawn: bool, limit: u32) -> String {
    if may_spawn {
        return String::new();
    }
    let mut names: Vec<&str> = defs
        .iter()
        .filter(|def| started.contains(&def.name) && lists_subagent(def))
        .map(|def| def.name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return String::new();
    }
    format!(
        " The subagent tool is withheld from {} at the depth limit {limit}: they do the work themselves.",
        names.join(", ")
    )
}

/// The tool names an agent is listed with: `subagent` is left out when the agent's level may not spawn.
fn listed_tools(tools: &[String], may_spawn: bool) -> String {
    tools
        .iter()
        .filter(|name| may_spawn || name.as_str() != "subagent")
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
}

/// The refusal of an unmarked model nobody can be asked about: the model's name, how it may run, and the marked models
/// that would have worked (the list the other refusals give; none when none is marked).
fn unasked_refusal(model: &str, models: &[Model]) -> String {
    let mut text = format!(
        "model {model} is not marked [sub], so it cannot run a subagent, and no operator can be asked here: the operator must mark it (Ctrl+D in /model) or run spidair interactively"
    );
    if !allowed_models(models, None).is_empty() {
        let _ = write!(text, "; marked: {}", capable_models(models));
    }
    text
}

/// Whether a spawn names its model twice, as `model` and as `unlisted_model`: the model it runs on is then not known.
fn names_twice<T>(model: Option<&T>, unlisted: Option<&T>) -> bool {
    model.is_some() && unlisted.is_some()
}

/// The `model` property of a spawn: a plain string, with no list of models. The schema is part of the cached prompt and
/// must not change with the marks, so a spawn's model is checked when the spawn is made (see [`SpawnCheck::model`]).
fn model_property() -> Value {
    json!({
        "type": "string",
        "description": "Model the run uses (provider/id); it must be marked for subagents, else the spawn is refused and the refusal names the marked models"
    })
}

/// The `unlisted_model` property of a spawn: a catalogue model the operator has not marked for subagents. The operator
/// is asked on screen before the spawn runs (see `SubagentTool::with_model_approval`); with nobody to ask it is refused.
fn unlisted_property() -> Value {
    json!({
        "type": "string",
        "description": "A model (provider/id) that is not marked for subagents: the operator is asked on screen before the run starts, and a refusal says why. Give this or model, not both"
    })
}

/// The `budget` property: the tokens and dollars a spawn may spend, its subtree included, or the new allocation of a run
/// (`action=budget`). Without it a spawn gets a quarter of what the parent has left on each limited axis.
fn budget_property() -> Value {
    json!({
        "type": "object",
        "description": "Allocation: the tokens and/or dollars the run may spend, its subtree included. A spawn without it gets a quarter of what the parent has left; action=budget sets it (0 revokes: the run may spend nothing more)",
        "properties": {"tokens": {"type": "integer"}, "cost": {"type": "number"}}
    })
}

/// The `thinking` property of a spawn: the engine's levels. A model supports only some of them; a call asking for one
/// it lacks is refused, and the refusal lists the levels it has.
fn thinking_property() -> Value {
    json!({
        "type": "string",
        "enum": ThinkingLevel::ALL.map(ThinkingLevel::as_str),
        "description": "Thinking level the run uses, required for every spawn. A model supports only some levels; a level it lacks is refused, and the refusal lists its levels"
    })
}

impl Tool for SubagentTool {
    fn definition(&self) -> ToolDef {
        let model = model_property();
        let unlisted = unlisted_property();
        let thinking = thinking_property();
        // A spawn names its model by one of the two fields; the engine refuses a spawn that names neither.
        let names_model = json!([{"required": ["model"]}, {"required": ["unlisted_model"]}]);
        let step = json!({
            "type": "object",
            "properties": {
                "agent": {"type": "string"}, "task": {"type": "string"}, "cwd": {"type": "string"},
                "model": model, "unlisted_model": unlisted, "thinking": thinking, "worktree": {"type": "boolean"},
                "budget": budget_property()
            },
            "required": ["task", "thinking"],
            "anyOf": names_model
        });
        let link = json!({
            "type": "object",
            "properties": {
                "agent": {"type": "string"},
                "task": {"type": "string", "description": "{previous} is replaced by the previous step's result"},
                "model": model, "unlisted_model": unlisted, "thinking": thinking, "budget": budget_property()
            },
            "required": ["task", "thinking"],
            "anyOf": names_model
        });
        ToolDef {
            name: "subagent".into(),
            description: format!(
                "Delegate work to subagents: separate spidair processes with their own context. Give one task, \
                 parallel tasks or a chain. A spawn or a reply returns at once, and its result arrives later as a \
                 message: do not poll for it. Every spawn names its model and thinking level. action controls runs (list, status, \
                 reply, steer, interrupt, stop); reply revives a finished run from its session.\n\nAgents:\n{}",
                self.agent_list(false)
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "Agent name or one of its aliases (default: delegate)"},
                    "task": {"type": "string", "description": "Task for a single run"},
                    "tasks": {"type": "array", "items": step, "description": "Tasks run in parallel"},
                    "chain": {"type": "array", "items": link, "description": "Steps run in order"},
                    "async": {"type": "boolean", "description": "Ignored: every call returns at once and the result arrives later as a message"},
                    "cwd": {"type": "string", "description": "Working directory (default: the session's)"},
                    "model": model,
                    "unlisted_model": unlisted,
                    "thinking": thinking,
                    "worktree": {"type": "boolean", "description": "Run in a new git worktree"},
                    "action": {"type": "string", "enum": ["list", "status", "reply", "steer", "interrupt", "stop", "budget"]},
                    "budget": budget_property(),
                    "delta": {
                        "type": "object",
                        "description": "action=budget: change the run's allocation by this (negative takes away)",
                        "properties": {"tokens": {"type": "integer"}, "cost": {"type": "number"}}
                    },
                    "id": {"type": "string", "description": "Run id for actions"},
                    "message": {"type": "string", "description": "Text for reply and steer. A reply to a finished (done or failed) run revives it: its session continues with this message, under the same id"}
                }
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move { Ok(self.call(args, ctx).await) })
    }
}

/// Runs the plan to its result, and sends the runs as progress on every registry change, at most every [`THROTTLE`]:
/// the parent keeps the last tree it saw as this child's subtree. The final state goes out last.
async fn run_work(
    runner: Arc<Runner>,
    plan: Plan,
    ids: Arc<Mutex<Vec<RunId>>>,
    cancel: CancelToken,
    updates: ToolUpdates,
) -> ToolOutput {
    let mut changes = runner.registry().subscribe();
    let work = finish(Arc::clone(&runner), plan, Arc::clone(&ids), cancel);
    let mut work = std::pin::pin!(work);
    let mut next = Instant::now();
    let out = loop {
        tokio::select! {
            out = &mut work => break out,
            Ok(()) = changes.changed() => {
                tokio::select! {
                    out = &mut work => break out,
                    () = tokio::time::sleep_until(next) => {}
                }
                updates.send(progress(&runner, &ids));
                next = Instant::now() + THROTTLE;
            }
        }
    };
    updates.send(progress(&runner, &ids));
    out
}

/// The call's runs as a rendered tree, with all runs in the details.
fn progress(runner: &Runner, ids: &Mutex<Vec<RunId>>) -> ToolOutput {
    let nodes: Vec<_> = lock(ids).iter().filter_map(|id| runner.registry().get(id)).collect();
    ToolOutput::text(render(&nodes)).with_details(json!({"runs": runner.registry().snapshot()}))
}

/// Waits for the plan's segments, launching the remaining chain steps; `cancel` stops the call's runs.
async fn finish(runner: Arc<Runner>, mut plan: Plan, ids: Arc<Mutex<Vec<RunId>>>, cancel: CancelToken) -> ToolOutput {
    if let Some(send) = plan.send.take() {
        // An abort before the run took the reply drops it: the run is left as it was.
        let sent = tokio::select! {
            biased;
            () = cancel.cancelled() => return ToolOutput::error("Operation aborted"),
            sent = send => sent,
        };
        if let Err(e) = sent {
            return ToolOutput::error(e);
        }
        Delivery::sent(&plan.delivery, runner.registry(), &plan.launched);
    }
    let steps = plan.launched.len() + plan.rest.len();
    let on_abort = plan.on_abort;
    // The agent drops an aborted call after half a second, and a child may take seconds to stop: the runs are suspended by a
    // task of their own, all at once, so none is left working for nobody.
    let _over = (on_abort == OnAbort::Suspend).then(|| suspend_on(&cancel, &runner, plan.launched.clone(), &ids));
    // Each run is waited for by a task of its own, so its end is taken when it comes: a run that ends while another still works
    // can be revived by the operator's answer, and what it says then is delivered apart.
    let waits: Vec<_> = plan
        .launched
        .iter()
        .map(|id| {
            let (runner, id, cancel) = (Arc::clone(&runner), id.clone(), cancel.clone());
            tokio::spawn(async move { wait(&runner, &id, &cancel, on_abort).await })
        })
        .collect();
    let mut segments = Vec::new();
    for (id, ended) in plan.launched.iter().zip(waits) {
        segments.push(ended.await.unwrap_or_else(|e| Segment {
            id: id.clone(),
            status: RunStatus::Failed,
            text: e.to_string(),
        }));
    }
    let mut note = String::new();
    // A step that did not launch makes the call an error, though the steps before it ended well.
    let mut launch_error = None;
    let mut unused = plan.rest.len();
    let remaining = plan.remaining;
    for mut step in plan.rest {
        let Some(prev) = segments.last().filter(|s| s.status == RunStatus::Done) else {
            break;
        };
        if cancel.is_cancelled() {
            break;
        }
        step.req.task = step.req.task.replace("{previous}", &prev.text);
        // The step's model is checked as the step launches: the marks may have changed while the steps before it ran.
        let checked = plan.check.request(&runner, &mut step).await;
        let launched =
            checked.and_then(|()| launch_allocated(&runner, remaining.as_ref(), step.req).map_err(|e| e.to_string()));
        match launched {
            Ok(id) => {
                unused -= 1;
                lock(&ids).push(id.clone());
                Delivery::step(&plan.delivery, runner.registry(), &id);
                segments.push(wait(&runner, &id, &cancel, on_abort).await);
            }
            Err(e) => {
                launch_error = Some(e);
                break;
            }
        }
    }
    if let Some(e) = &launch_error {
        note = format!("Chain step {} of {steps} failed to launch: {e}", segments.len() + 1);
    }
    runner.budget().release(count(unused));
    if plan.chain
        && note.is_empty()
        && let Some(last) = segments.last().filter(|s| s.status != RunStatus::Done)
    {
        let (step, ended) = (segments.len(), name(last.status));
        note = format!("Chain stopped at step {step} of {steps}: it ended {ended}.");
    }
    let mut out = result(&runner, &segments, &note);
    out.is_error = out.is_error || launch_error.is_some();
    out
}

/// Ends the watch of [`suspend_on`] when a call that nobody cancelled is over. A cancelled call's watch stays: the agent
/// drops such a call after half a second, maybe before the watch has had its turn.
struct Over {
    cancel: CancelToken,
    done: CancelToken,
}

impl Drop for Over {
    fn drop(&mut self) {
        if !self.cancel.is_cancelled() {
            self.done.cancel();
        }
    }
}

/// Suspends the runs `launched` and those in `ids` once `cancel` fires, unless the returned guard is dropped before that.
fn suspend_on(cancel: &CancelToken, runner: &Arc<Runner>, launched: Vec<RunId>, ids: &Arc<Mutex<Vec<RunId>>>) -> Over {
    let done = CancelToken::new();
    let over = Over {
        cancel: cancel.clone(),
        done: done.clone(),
    };
    let (cancel, runner, ids) = (cancel.clone(), Arc::clone(runner), Arc::clone(ids));
    tokio::spawn(async move {
        // `done` first: the agent cancels a job's token when the job ends, so both are often set by the time this runs
        // on a busy machine, and a call that ended on its own must leave its paused runs alone.
        tokio::select! {
            biased;
            () = done.cancelled() => return,
            () = cancel.cancelled() => {}
        }
        let mut runs = launched;
        runs.extend(lock(&ids).iter().cloned());
        runner.suspend_all(runs).await;
    });
    over
}

/// The segment of `id`; when `cancel` fires first, the run is suspended or its turn interrupted (see [`OnAbort`]).
async fn wait(runner: &Runner, id: &str, cancel: &CancelToken, on_abort: OnAbort) -> Segment {
    let seg = tokio::select! {
        seg = runner.wait(id) => seg,
        () = cancel.cancelled() => {
            let _ = match on_abort {
                OnAbort::Suspend => runner.suspend(id).await,
                OnAbort::Interrupt => runner.interrupt(id).await,
            };
            runner.wait(id).await
        }
    };
    seg.unwrap_or_else(|e| Segment {
        id: id.to_owned(),
        status: RunStatus::Failed,
        text: e.to_string(),
    })
}

/// The result of run `id` once it next pauses or ends, as a `subagent` call returns it. For a run the operator answered:
/// the call that started it returned with the question, so no job is left to bring the rest to the conversation.
pub async fn next_result(runner: &Runner, id: &str) -> ToolOutput {
    let segment = wait(runner, id, &CancelToken::new(), OnAbort::Suspend).await;
    result(runner, &[segment], "")
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// One section per run (header, output file, report), then `note`; an error when any run failed.
fn result(runner: &Runner, segments: &[Segment], note: &str) -> ToolOutput {
    let mut text = String::new();
    for s in segments {
        let run = runner.registry().get(&s.id);
        let agent = run.as_ref().map(|n| n.agent.as_str()).unwrap_or_default();
        let _ = writeln!(text, "### {} {agent} {}", s.id, name(s.status));
        if let Some(n) = &run {
            let _ = writeln!(text, "output: {}", n.output.display());
        }
        if let Some(budget) = run.as_ref().and_then(RunNode::budget_line) {
            let _ = writeln!(text, "budget: {budget}");
        }
        let _ = write!(text, "\n{}\n\n", s.text);
    }
    text.push_str(note);
    // The whole run tree, as the progress updates carry it: the parent keeps the last one it saw as this child's
    // subtree, so a later call (reply, stop) must not shrink it to its own runs.
    // Each run's segment as data (its status and its report, question or error), so a host shows the exchange without
    // reading the text back.
    let segment_details: Vec<Value> = segments
        .iter()
        .map(|s| {
            let agent = runner.registry().get(&s.id).map(|n| n.agent).unwrap_or_default();
            json!({"id": s.id, "agent": agent, "status": name(s.status), "text": s.text})
        })
        .collect();
    let details = json!({ "runs": runner.registry().snapshot(), "segments": segment_details });
    let mut out = ToolOutput::text(text.trim_end()).with_details(details);
    out.is_error = segments.iter().any(|s| s.status == RunStatus::Failed);
    out
}

/// The whole run tree, or `No runs.`.
fn status_all(nodes: &[RunNode]) -> String {
    if nodes.is_empty() {
        "No runs.".to_owned()
    } else {
        render(nodes)
    }
}

fn agent_of(runner: &Runner, id: &str) -> String {
    runner.registry().get(id).map(|n| n.agent).unwrap_or_default()
}

fn name(status: RunStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn lock(ids: &Mutex<Vec<RunId>>) -> std::sync::MutexGuard<'_, Vec<RunId>> {
    ids.lock().unwrap_or_else(PoisonError::into_inner)
}

fn done(out: ToolOutput) -> ToolOutcome {
    ToolOutcome::Done(out)
}

fn done_err(text: impl Into<String>) -> ToolOutcome {
    ToolOutcome::Done(ToolOutput::error(text))
}

/// The `contact_supervisor` tool of child processes.
pub struct ContactSupervisorTool;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    NeedDecision,
    InterviewRequest,
    BudgetRequest,
    ProgressUpdate,
}

#[derive(Deserialize)]
struct ContactArgs {
    reason: Reason,
    #[expect(
        dead_code,
        reason = "the parent reads it from the child's tool_execution_start event"
    )]
    message: String,
    /// What a `budget_request` asks for: tokens and dollars.
    amount: Option<AllocationArg>,
}

impl Tool for ContactSupervisorTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "contact_supervisor".into(),
            description: "Contact your supervisor: need_decision or interview_request when blocked (then end your \
                          turn), budget_request with an amount and the reason when your allocation runs out (then end \
                          your turn), progress_update for news that changes the plan."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "reason": {"type": "string", "enum": ["need_decision", "interview_request", "budget_request", "progress_update"]},
                    "message": {"type": "string"},
                    "interview": {"type": "object"},
                    "amount": {
                        "type": "object",
                        "description": "budget_request: the tokens and/or dollars you need more of",
                        "properties": {"tokens": {"type": "integer"}, "cost": {"type": "number"}}
                    }
                },
                "required": ["reason", "message"]
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let out = match serde_json::from_value::<ContactArgs>(args) {
            Err(e) => ToolOutput::error(format!("bad arguments: {e}")),
            Ok(a) => match a.reason {
                Reason::NeedDecision | Reason::InterviewRequest if a.amount.is_none() => ToolOutput::text(
                    "Sent to your supervisor. End your turn now; the answer arrives as your next message.",
                ),
                Reason::BudgetRequest if a.amount.is_none() => {
                    ToolOutput::error("budget_request needs amount: the tokens and/or dollars you need")
                }
                Reason::BudgetRequest => ToolOutput::text(
                    "Sent to your supervisor. End your turn now; the answer arrives as your next message: a grant of \
                     the amount, or a denial with its reason.",
                ),
                Reason::NeedDecision | Reason::InterviewRequest => ToolOutput::text(
                    "Sent to your supervisor. End your turn now; the answer arrives as your next message.",
                ),
                Reason::ProgressUpdate => ToolOutput::text("Noted."),
            },
        };
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(out))))
    }
}

/// The subagent tools: `subagent`, plus `contact_supervisor` in child processes.
pub fn tools(runner: Arc<Runner>, child: bool) -> Vec<Arc<dyn Tool>> {
    let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(SubagentTool::new(runner))];
    if child {
        tools.push(Arc::new(ContactSupervisorTool));
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child::tests::fake_program;
    use crate::settings::Settings;
    use spidair_budget::{Commitments, Limits};
    use spidair_types::{ToolUpdates, blocks_text};
    use std::path::Path;
    use std::sync::RwLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(super) const LONG: Duration = Duration::from_secs(20);

    pub(super) fn runner(dir: &Path, cap: u32) -> Arc<Runner> {
        let worker = AgentDef {
            name: "worker".into(),
            description: "Does work".into(),
            tools: Some(vec!["read".into(), "bash".into()]),
            model: Some("a/m".into()),
            ..AgentDef::default()
        };
        runner_with(dir, cap, vec![worker])
    }

    fn runner_with(dir: &Path, cap: u32, agents: Vec<AgentDef>) -> Arc<Runner> {
        let settings = Settings {
            max_spawns_per_session: cap,
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        Runner::new(settings, agents, dir.join("runs"), dir.to_path_buf(), 0, None)
    }

    /// A model: only `subagent: Some(true)` is the `[sub]` mark that lets it run a subagent.
    fn model(provider: &str, id: &str, subagent: Option<bool>) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            subagent,
            ..Model::default()
        }
    }

    /// A reader that answers `models` at every read.
    pub(super) fn fixed(models: Vec<Model>) -> ModelReader {
        Arc::new(move || -> std::result::Result<Vec<Model>, String> { Ok(models.clone()) })
    }

    /// A reader of a list the test changes after the tool is built, as the model files can be changed.
    fn live(models: Vec<Model>) -> (Arc<RwLock<Vec<Model>>>, ModelReader) {
        let list = Arc::new(RwLock::new(models));
        let read = Arc::clone(&list);
        (
            list,
            Arc::new(move || -> std::result::Result<Vec<Model>, String> { Ok(read.read().unwrap().clone()) }),
        )
    }

    /// The host's catalogue, with two marked models and one that is not (its metadata is silent).
    pub(super) fn catalogue() -> Vec<Model> {
        vec![
            model("a", "m", Some(true)),
            model("a", "tiny", None),
            model("b", "big", Some(true)),
        ]
    }

    /// The check and the child must speak of one model: a gateway's id can read like `provider/id` of another provider,
    /// and a bare id can be on two.
    #[test]
    fn the_model_the_child_is_given_is_the_one_that_was_checked() {
        let models = [
            model("router", "anthropic/claude-x", Some(true)),
            model("anthropic", "claude-x", None),
            model("p1", "twin", None),
            model("p2", "twin", Some(true)),
            model("p3", "both", Some(true)),
            model("p4", "both", Some(true)),
            model("p5", "solo", Some(true)),
        ];
        // The unmarked model of the provider `anthropic` is what the child would run for this text: it is what is judged.
        assert_eq!(as_run(&models, "anthropic/claude-x"), "anthropic/claude-x");
        assert_eq!(
            find_model(&models, "anthropic/claude-x").map(|m| m.provider.as_str()),
            Some("anthropic")
        );
        assert_eq!(
            as_run(&models, "router/anthropic/claude-x"),
            "router/anthropic/claude-x"
        );
        assert_eq!(as_run(&models, "CLAUDE-X"), "anthropic/claude-x");
        assert_eq!(as_run(&models, "twin"), "p2/twin", "the marked one, by its full name");
        assert_eq!(
            as_run(&models, "both"),
            "both",
            "either may run: the child picks the one signed in"
        );
        assert_eq!(
            as_run(&models, "solo"),
            "p5/solo",
            "one provider has it: the child is told which"
        );
        assert_eq!(as_run(&models, "nothing"), "nothing");
    }

    /// A call naming a model that is not marked `[sub]` is refused, and the message lists the models that would have
    /// worked (the style of `unknown agent ...; valid: ...`).
    #[tokio::test]
    async fn an_incapable_model_is_rejected_with_the_capable_ones() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        let message = text(&out);
        assert_eq!(
            message,
            "model a/tiny is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        // A capable model still launches.
        for ok in ["a/m", "b/big"] {
            let out = done(
                &tool,
                json!({"model": ok, "thinking": "off", "task": "x"}),
                ctx(dir.path()),
            )
            .await;
            assert!(!out.is_error, "{ok}: {}", text_of(&out));
        }
    }

    /// The hint names the first few marked models and counts the rest instead of pasting them all into the model's
    /// context; with none marked it says subagents are off and who can turn them on.
    #[test]
    fn the_refusal_hint_is_bounded() {
        assert_eq!(
            capable_models(&[model("p", "tiny", None)]),
            "none is marked, so subagents are off in this session: do the work yourself (only the user can mark a model, with Ctrl+D in /model)"
        );
        let mut models: Vec<Model> = (0..20).map(|i| model("p", &format!("m{i}"), Some(true))).collect();
        models.push(model("p", "tiny", None));
        let hint = capable_models(&models);
        assert_eq!(hint, "p/m0, p/m1, p/m2, p/m3, p/m4, p/m5, p/m6, p/m7, +12 more");
        models.truncate(REFUSAL_LIST_MAX);
        assert!(
            !capable_models(&models).contains("more"),
            "exactly the cap needs no tail"
        );
    }

    /// `model` is for a marked model: an unmarked one named there is refused with the marked models and is not put to the
    /// operator, even when one could be asked. Only `unlisted_model` is put to the operator.
    #[tokio::test]
    async fn an_unmarked_model_named_as_model_is_refused_and_not_asked() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model a/tiny is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        assert!(
            asker.asked().is_empty(),
            "a model named as model is not put to the operator"
        );
    }

    /// A host with no screen: nobody can be asked, so `allow` must not be called.
    struct NoOperator;

    impl ModelApproval for NoOperator {
        fn can_ask(&self) -> bool {
            false
        }

        fn allow(&self, _model: &str) -> BoxFuture<'_, std::result::Result<(), String>> {
            panic!("nobody can answer, so nothing is asked");
        }
    }

    /// Answers the questions about unmarked models with `answer`, and records the models it was asked about.
    struct Asker {
        answer: std::result::Result<(), String>,
        asked: Mutex<Vec<String>>,
    }

    impl Asker {
        fn new(answer: std::result::Result<(), String>) -> Arc<Self> {
            Arc::new(Self {
                answer,
                asked: Mutex::new(Vec::new()),
            })
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl ModelApproval for Asker {
        fn can_ask(&self) -> bool {
            true
        }

        fn allow(&self, model: &str) -> BoxFuture<'_, std::result::Result<(), String>> {
            self.asked.lock().unwrap().push(model.to_owned());
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    /// A call naming a catalogue model the operator did not mark is put to the operator before the spawn: an allow runs
    /// it, and the next spawn asks again, since an allow is for one spawn. A marked model is not asked about.
    #[tokio::test]
    async fn an_unmarked_catalogue_model_asks_the_operator_before_each_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        for _ in 0..2 {
            let out = done(
                &tool,
                json!({"task": "x", "thinking": "off", "unlisted_model": "a/tiny"}),
                ctx(dir.path()),
            )
            .await;
            assert!(!out.is_error, "{}", text(&out));
        }
        assert_eq!(asker.asked(), ["a/tiny", "a/tiny"]);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/m"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(asker.asked().len(), 2, "a marked model is not asked about");
    }

    /// `unlisted_model` names a catalogue model the operator did not mark: it is put to the operator as `model` is. Naming
    /// both fields is refused before anything is asked.
    #[tokio::test]
    async fn an_unlisted_model_field_is_put_to_the_operator_and_both_fields_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "unlisted_model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(asker.asked(), ["a/tiny"]);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/m", "unlisted_model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "give a spawn's model as model (a marked model) or as unlisted_model, not both"
        );
        assert_eq!(asker.asked().len(), 1, "a refused call asks nothing");
    }

    /// The operator's refusal is the spawn's refusal: the model reads the operator's words, and no run is started.
    #[tokio::test]
    async fn a_refused_unmarked_model_starts_no_run() {
        let dir = tempfile::tempdir().unwrap();
        let refusal = "Denied by the user: a subagent on model a/tiny. Do not retry it; ask the user how to proceed.";
        let asker = Asker::new(Err(refusal.to_owned()));
        let run = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&run))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "unlisted_model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(text(&out), refusal);
        assert!(run.registry().snapshot().is_empty(), "no run was started");
        assert_eq!(asker.asked(), ["a/tiny"]);
    }

    /// With nobody to ask, an unmarked model is refused by the tool, with the reason and the marked models, and nothing is
    /// put to anyone.
    #[tokio::test]
    async fn an_unmarked_model_nobody_can_ask_about_is_refused_with_the_marked_models() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::new(NoOperator));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "unlisted_model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model a/tiny is not marked [sub], so it cannot run a subagent, and no operator can be asked here: the operator must mark it (Ctrl+D in /model) or run spidair interactively; marked: a/m, b/big"
        );
    }

    /// Without an approval, the unmarked model is refused as it always was (no question exists to ask).
    #[tokio::test]
    async fn without_an_approval_an_unmarked_model_is_refused_without_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/tiny is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
    }

    /// A model the catalogue does not list is not put to the operator: it is refused as before, and so is a marked model
    /// the call names without trouble.
    #[tokio::test]
    async fn a_marked_or_unknown_model_is_not_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/m"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "c/none"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model c/none is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        // Nor is it when named as `unlisted_model`, which is the argument that is put to the operator.
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "unlisted_model": "c/none"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model c/none is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        assert_eq!(asker.asked(), Vec::<String>::new());
    }

    /// The agent's `subagentModels` is judged before the operator is asked: a model the agent may not use is refused
    /// without a question, and an allow does not widen the agent's list.
    #[tokio::test]
    async fn an_approved_model_still_has_to_be_in_the_agents_subagent_models() {
        let dir = tempfile::tempdir().unwrap();
        let picky = agents::parse(
            "---\nname: picky\ndescription: Only one model\nsubagentModels: b/big\n---\nYou are picky.\n",
            None,
        )
        .unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner_with(dir.path(), 0, vec![picky]))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"task": "x", "agent": "picky", "thinking": "off", "unlisted_model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model a/tiny is not in picky's subagentModels; it may use: b/big"
        );
        assert_eq!(asker.asked(), Vec::<String>::new());
    }

    /// An agent's `subagentModels` narrows the capability further: a capable model outside its list is refused, and a
    /// model in the list is accepted. The agent comes from the front matter of a markdown file, as the runner loads it,
    /// so the loader and the tool are checked together.
    #[tokio::test]
    async fn an_agents_subagent_models_restricts_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let picky = agents::parse(
            "---\nname: picky\ndescription: Only one model\nsubagentModels: b/big\n---\nYou are picky.\n",
            None,
        )
        .unwrap();
        assert_eq!(picky.subagent_models, Some(vec!["b/big".to_owned()]));
        let tool = SubagentTool::new(runner_with(dir.path(), 0, vec![picky])).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"task": "x", "agent": "picky", "thinking": "off", "model": "a/m"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/m is not in picky's subagentModels; it may use: b/big"
        );
        let out = done(
            &tool,
            json!({"task": "x", "agent": "picky", "thinking": "off", "model": "b/big"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        // A bare id in the list names the model too, and a model the list leaves out is refused even when a separate
        // `subagentModels:` line is all that says so.
        let bare = agents::parse(
            "---\nname: bare\ndescription: A bare id\nsubagentModels: big\n---\nx\n",
            None,
        )
        .unwrap();
        let tool = SubagentTool::new(runner_with(dir.path(), 0, vec![bare])).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"task": "x", "agent": "bare", "thinking": "off", "model": "b/big"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "a bare id names b/big: {}", text_of(&out));
        // An empty list allows no model at all.
        let none = agents::parse(
            "---\nname: none\ndescription: No model at all\nsubagentModels:\n---\nx\n",
            None,
        )
        .unwrap();
        let tool = SubagentTool::new(runner_with(dir.path(), 0, vec![none])).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"task": "x", "agent": "none", "thinking": "off", "model": "b/big"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model b/big is not in none's subagentModels; it may use: no model (subagentModels is empty)"
        );
        // The agent's own `model:` is checked too when the call names none.
        let own = agents::parse(
            "---\nname: own\ndescription: Its model is incapable\nmodel: a/tiny\n---\nx\n",
            None,
        )
        .unwrap();
        let tool = SubagentTool::new(runner_with(dir.path(), 0, vec![own])).with_model_reader(fixed(catalogue()));
        // The call's model wins: the agent's `model: a/tiny` documents a default and is not checked for this call.
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "x", "agent": "own"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text_of(&out));
    }

    /// A spawn names its model and its thinking level: a call without either is refused before anything starts, and
    /// the refusal says what to pass. An agent's own `model:` decides nothing for a call. Actions need neither.
    /// A spawn result says which started children have no `subagent` tool at the limit: a child that lists it, not one
    /// that does not, and nothing below the limit.
    #[test]
    fn a_spawn_result_names_the_children_whose_subagent_tool_is_withheld() {
        let defs = [
            AgentDef {
                name: "worker".into(),
                tools: Some(vec!["read".into(), "subagent".into()]),
                ..AgentDef::default()
            },
            AgentDef {
                name: "reader".into(),
                tools: Some(vec!["read".into()]),
                ..AgentDef::default()
            },
        ];
        let started = ["worker".to_owned(), "reader".to_owned()];
        assert_eq!(withheld_note(&started, &defs, true, 3), "");
        assert_eq!(
            withheld_note(&started, &defs, false, 2),
            " The subagent tool is withheld from worker at the depth limit 2: they do the work themselves."
        );
        assert_eq!(withheld_note(&["reader".to_owned()], &defs, false, 2), "");
    }

    #[tokio::test]
    async fn a_spawn_without_model_or_thinking_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(&tool, json!({"task": "x", "thinking": "off"}), ctx(dir.path())).await;
        assert!(out.is_error);
        assert_eq!(text(&out), "model is required for a spawn");
        let out = done(&tool, json!({"task": "x", "model": "a/m"}), ctx(dir.path())).await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "thinking is required for a spawn; levels: off, minimal, low, medium, high, xhigh, max"
        );
        // Every entry of `tasks` and of `chain` carries its own pair: the top level does not stand in for them.
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "tasks": [{"task": "a", "model": "a/m", "thinking": "off"}, {"task": "b", "thinking": "off"}]}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert!(
            text(&out).starts_with("model is required for a spawn"),
            "{}",
            text(&out)
        );
        let out = done(
            &tool,
            json!({"chain": [{"task": "a", "model": "a/m", "thinking": "off"}, {"task": "b {previous}", "model": "a/m"}]}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert!(
            text(&out).starts_with("thinking is required for a spawn"),
            "{}",
            text(&out)
        );
    }

    /// The run a spawn starts keeps the model and the thinking level the call named: the run record (what the Agents
    /// row and the run tab show) and the child's `--thinking` (see `child::command_for`) both come from the call.
    #[tokio::test]
    async fn a_spawn_records_the_model_and_thinking_it_runs_with() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text_of(&out));
        let run = &runs(&out)[0];
        assert_eq!(run["model"], json!("a/m"));
        assert_eq!(run["thinking"], json!("off"));
    }

    /// The `model` of a spawn is a plain string: the schema names no model, so it is the same whatever the marks are (it is
    /// part of the cached prompt). `unlisted_model` stays a string too, and each `tasks` and `chain` step names its model
    /// by one of the two.
    #[test]
    fn the_spawn_schema_names_no_model_and_is_the_same_for_any_marks() {
        let dir = tempfile::tempdir().unwrap();
        let (list, reader) = live(catalogue());
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(reader);
        let before = tool.definition();
        *list.write().unwrap() = vec![model("a", "tiny", Some(true)), model("b", "big", Some(false))];
        let after = tool.definition();
        assert_eq!(before.description, after.description);
        assert_eq!(before.parameters, after.parameters);
        let params = &before.parameters;
        let model_schema = json!({
            "type": "string",
            "description": "Model the run uses (provider/id); it must be marked for subagents, else the spawn is refused and the refusal names the marked models"
        });
        assert_eq!(params["properties"]["model"], model_schema);
        assert_eq!(
            params["properties"]["tasks"]["items"]["properties"]["model"],
            model_schema
        );
        assert_eq!(
            params["properties"]["chain"]["items"]["properties"]["model"],
            model_schema
        );
        let text = params.to_string();
        assert!(
            !["a/m", "a/tiny", "b/big"].iter().any(|id| text.contains(id)),
            "no marked id is in the schema: {params}"
        );
        assert_eq!(params["properties"]["unlisted_model"]["type"], "string");
        assert!(params["properties"]["unlisted_model"].get("enum").is_none());
        let step = &params["properties"]["tasks"]["items"];
        assert_eq!(
            step["anyOf"],
            json!([{"required": ["model"]}, {"required": ["unlisted_model"]}])
        );
        assert_eq!(
            params["properties"]["thinking"]["enum"],
            json!(["off", "minimal", "low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(
            params["properties"]["tasks"]["items"]["required"],
            json!(["task", "thinking"])
        );
        assert_eq!(
            params["properties"]["chain"]["items"]["required"],
            json!(["task", "thinking"])
        );
    }

    /// A model unmarked after the tool was built is refused at the next spawn, which reads the model files again; the
    /// refusal names the models marked now, and no run starts.
    #[tokio::test]
    async fn a_model_unmarked_after_startup_is_refused_with_the_marked_models() {
        let dir = tempfile::tempdir().unwrap();
        let (list, reader) = live(catalogue());
        let run = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&run)).with_model_reader(reader);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/m"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        // The operator unmarks `a/m` (in models.json, or with Ctrl+D in `/model`) after the engine started.
        list.write().unwrap()[0] = model("a", "m", Some(false));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/m"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/m is not marked [sub], so it cannot run a subagent; marked: b/big"
        );
        assert_eq!(run.registry().snapshot().len(), 1, "the refused spawn started no run");
    }

    /// With no model marked (models.json reads as an empty list), every spawn is refused with how to mark one, and
    /// nobody is asked: the spawn does not run on a model the marks do not know.
    #[tokio::test]
    async fn an_empty_models_list_refuses_every_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let run = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&run))
            .with_model_reader(fixed(Vec::new()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let refusal = "no subagent models are marked (models.json has none); mark one with Ctrl+D in /model";
        for args in [
            json!({"task": "x", "thinking": "off", "model": "a/m"}),
            json!({"task": "x", "thinking": "off", "unlisted_model": "a/tiny"}),
        ] {
            let out = done(&tool, args, ctx(dir.path())).await;
            assert!(out.is_error);
            assert_eq!(text(&out), refusal);
        }
        assert!(
            asker.asked().is_empty(),
            "nobody is asked about a model when none is marked"
        );
        assert!(run.registry().snapshot().is_empty(), "no run was started");
    }

    /// A model marked after the tool was built is accepted at the next spawn, without a restart.
    #[tokio::test]
    async fn a_model_marked_after_startup_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let (list, reader) = live(catalogue());
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(reader);
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error, "not marked yet: {}", text(&out));
        list.write().unwrap()[1] = model("a", "tiny", Some(true));
        let out = done(
            &tool,
            json!({"task": "x", "thinking": "off", "model": "a/tiny"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
    }

    /// A chain whose later step names no thinking level is refused as the call starts: its first step starts no run.
    #[tokio::test]
    async fn a_malformed_chain_step_starts_no_run() {
        let dir = tempfile::tempdir().unwrap();
        let run = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&run)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"chain": [{"task": "a", "model": "a/m", "thinking": "off"}, {"task": "b {previous}", "model": "a/m"}]}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert!(
            text(&out).starts_with("thinking is required for a spawn"),
            "{}",
            text(&out)
        );
        assert!(run.registry().snapshot().is_empty(), "the first step did not start");
    }

    /// A chain step named by `unlisted_model` is put to the operator once, as it launches: the call does not ask for it too.
    #[tokio::test]
    async fn a_chain_step_unlisted_model_is_asked_once_at_its_launch() {
        let dir = tempfile::tempdir().unwrap();
        let asker = Asker::new(Ok(()));
        let tool = SubagentTool::new(runner(dir.path(), 0))
            .with_model_reader(fixed(catalogue()))
            .with_model_approval(Arc::clone(&asker) as Arc<dyn ModelApproval>);
        let out = done(
            &tool,
            json!({"chain": [
                {"model": "a/m", "thinking": "off", "task": "first"},
                {"unlisted_model": "a/tiny", "thinking": "off", "task": "second {previous}"}
            ]}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(asker.asked(), ["a/tiny"]);
    }

    /// Each chain step is checked as it launches: step 1 when the call starts, step 2 when it launches. The marks changed
    /// in between, so step 2 is unmarked by then: the chain stops there and step 2 starts no run. The call asks no model
    /// question for step 2 at the call, so the operator is asked about each step once (in `finish`).
    #[tokio::test]
    async fn a_chain_step_is_checked_when_it_launches() {
        let dir = tempfile::tempdir().unwrap();
        let run = runner(dir.path(), 0);
        // The reads: step 1 at the call (marked), then step 2 as it launches (unmarked).
        let reads = AtomicU32::new(0);
        let read: ModelReader = Arc::new(move || -> std::result::Result<Vec<Model>, String> {
            let n = reads.fetch_add(1, Ordering::SeqCst);
            Ok(vec![model("a", "m", Some(n < 1))])
        });
        let tool = SubagentTool::new(Arc::clone(&run)).with_model_reader(read);
        let out = done(
            &tool,
            json!({"chain": [
                {"model": "a/m", "thinking": "off", "task": "first"},
                {"model": "a/m", "thinking": "off", "task": "second {previous}"}
            ]}),
            ctx(dir.path()),
        )
        .await;
        let t = text(&out);
        assert!(
            t.contains("Chain step 2 of 2 failed to launch: model a/m is not marked [sub]"),
            "{t}"
        );
        assert!(out.is_error, "a step that did not launch is an error: {t}");
        assert_eq!(runs(&out).len(), 1, "only step 1 ran: {t}");
    }

    /// Parallel tasks are each checked before any of them starts: one unmarked model refuses the whole call.
    #[tokio::test]
    async fn a_parallel_spawn_on_an_unmarked_model_starts_no_run() {
        let dir = tempfile::tempdir().unwrap();
        let run = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&run)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"tasks": [
                {"model": "a/m", "thinking": "off", "task": "one"},
                {"model": "a/tiny", "thinking": "off", "task": "two"}
            ]}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/tiny is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        assert!(run.registry().snapshot().is_empty(), "no run was started");
    }

    /// A reply that revives a finished run starts a child on the run's model, which is checked as a spawn's is: unmarked
    /// since the run started, the revival is refused and the run stays finished.
    #[tokio::test]
    async fn a_reply_that_revives_a_run_on_an_unmarked_model_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (list, reader) = live(catalogue());
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(reader);
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "agent": "worker"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        list.write().unwrap()[0] = model("a", "m", Some(false));
        let out = done(
            &tool,
            json!({"action": "reply", "id": id, "message": "again"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/m is not marked [sub], so it cannot run a subagent; marked: b/big"
        );
    }

    /// A level the model does not support is refused, and the refusal lists the levels the model supports: a
    /// subagent is not clamped to the nearest one. `medium` is mapped to `null` (unsupported) and `xhigh` is mapped.
    #[tokio::test]
    async fn an_unsupported_thinking_level_is_refused_with_the_supported_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut reasoning = model("a", "think", Some(true));
        reasoning.reasoning = true;
        reasoning.thinking_level_map = Some(
            [
                ("medium".to_owned(), None),
                ("xhigh".to_owned(), Some("xhigh".to_owned())),
            ]
            .into_iter()
            .collect(),
        );
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(vec![reasoning]));
        let out = done(
            &tool,
            json!({"model": "a/think", "thinking": "medium", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "model a/think supports thinking levels: off, minimal, low, high, xhigh; thinking medium is not one of them"
        );
        let out = done(
            &tool,
            json!({"model": "a/think", "thinking": "xhigh", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text_of(&out));
        // A model that does not reason has only `off`.
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "high", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model a/m supports thinking levels: off; thinking high is not one of them"
        );
    }

    /// The model is judged for the child that will run on it: an id the catalogue does not list is refused as one not
    /// marked. A spawn with no model reader has no marks to judge by, so it is refused too.
    #[tokio::test]
    async fn an_unlisted_model_is_refused_as_unmarked() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "nowhere/x", "thinking": "off", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "model nowhere/x is not marked [sub], so it cannot run a subagent; marked: a/m, b/big"
        );
        let tool = SubagentTool::new(runner(dir.path(), 0));
        let out = done(
            &tool,
            json!({"model": "nowhere/x", "thinking": "high", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "no subagent marks available, so the model cannot be checked"
        );
    }

    pub(super) fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_path_buf(),
            ..ToolContext::default()
        }
    }

    pub(super) async fn call(tool: &dyn Tool, args: Value, ctx: ToolContext) -> ToolOutcome {
        tokio::time::timeout(LONG, tool.execute("c1".into(), args, ctx))
            .await
            .unwrap()
            .unwrap()
    }

    /// The call's output: every spawn returns a job, so the output is the job's result.
    async fn done(tool: &dyn Tool, args: Value, ctx: ToolContext) -> ToolOutput {
        match call(tool, args, ctx).await {
            ToolOutcome::Done(out) => out,
            ToolOutcome::Pending(job) => tokio::time::timeout(LONG, job.result).await.unwrap().unwrap(),
        }
    }

    /// `text`, for tests that also bind a local `text`.
    fn text_of(out: &ToolOutput) -> String {
        text(out)
    }

    fn text(out: &ToolOutput) -> String {
        blocks_text(&out.content)
    }

    fn runs(out: &ToolOutput) -> Vec<Value> {
        out.details.as_ref().unwrap()["runs"].as_array().unwrap().clone()
    }

    /// The id of the run that is waiting for its supervisor in a result (the result carries the whole run tree).
    fn waiting_id(out: &ToolOutput) -> String {
        runs(out)
            .iter()
            .find(|r| r["status"] == "waiting")
            .and_then(|r| r["id"].as_str())
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn definition_lists_agents_and_schema() {
        let dir = tempfile::tempdir().unwrap();
        let all = tools(runner(dir.path(), 0), true);
        let names: Vec<String> = all.iter().map(|t| t.definition().name).collect();
        assert_eq!(names, ["subagent", "contact_supervisor"]);
        assert_eq!(tools(runner(dir.path(), 0), false).len(), 1);
        let def = all[0].definition();
        assert!(
            def.description
                .contains("- delegate: Lightweight subagent that inherits the parent model"),
            "{}",
            def.description
        );
        assert!(def.description.contains("- worker: Does work\n"));
        let props = &def.parameters["properties"];
        for key in [
            "agent", "task", "tasks", "chain", "async", "cwd", "model", "worktree", "action", "id", "message",
        ] {
            assert!(props.get(key).is_some(), "{key}");
        }
        assert_eq!(props["action"]["enum"].as_array().unwrap().len(), 7);
        assert_eq!(props["tasks"]["items"]["required"], json!(["task", "thinking"]));
    }

    #[tokio::test]
    async fn argument_errors() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        for (args, want) in [
            (json!({}), "exactly one"),
            (
                json!({"task": "a", "chain": [{"model": "a/m", "thinking": "off", "task": "b"}]}),
                "exactly one",
            ),
            (json!({"model": "a/m", "thinking": "off", "task": 3}), "bad arguments"),
            (json!({"model": "a/m", "thinking": "off", "tasks": []}), "no tasks"),
            (json!({"action": "steer"}), "needs id"),
            (json!({"action": "reply", "id": "x"}), "unknown run x"),
            (
                json!({"model": "a/m", "thinking": "off", "task": "a", "agent": "nope"}),
                "unknown agent nope",
            ),
        ] {
            let out = done(&tool, args.clone(), ctx(dir.path())).await;
            assert!(out.is_error, "{args}");
            assert!(text(&out).contains(want), "{args}: {}", text(&out));
        }
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello"}),
            ctx(dir.path()),
        )
        .await;
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        for action in ["reply", "steer"] {
            let out = done(&tool, json!({"action": action, "id": id}), ctx(dir.path())).await;
            assert!(text(&out).contains("needs message"), "{}", text(&out));
        }
        let out = done(
            &tool,
            json!({"action": "steer", "id": id, "message": "x"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error && text(&out).contains("not working"), "{}", text(&out));
    }

    #[tokio::test]
    async fn an_optional_argument_may_be_null() {
        // A model that fills every property of the schema sends `null` for an optional one it has no value for: the
        // call is the one without them, and it runs (a Haiku session's `action: null` was refused). The two plain
        // booleans (`async`, `worktree`) read null only through the engine, which drops the nulls before any tool runs.
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({
                "action": null,
                "task": "hello",
                "tasks": null,
                "chain": null,
                "agent": null,
                "cwd": null,
                "model": "a/m",
                "thinking": "off",
                "id": null,
                "message": null,
            }),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text_of(&out));
        let runs = runs(&out);
        assert_eq!(runs.len(), 1, "the run started: {}", text_of(&out));
        assert_eq!(runs[0]["status"].as_str(), Some("done"), "{}", text_of(&out));
    }

    #[tokio::test]
    async fn a_single_call_returns_at_once_and_streams_its_progress() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let (updates, mut rx) = ToolUpdates::channel();
        let c = ToolContext {
            updates,
            ..ctx(dir.path())
        };
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "agent": "worker"}),
            c,
        )
        .await;
        assert!(!out.is_error);
        let runs = runs(&out);
        let id = runs[0]["id"].as_str().unwrap();
        assert_eq!(
            (runs[0]["status"].as_str(), runs[0]["agent"].as_str()),
            (Some("done"), Some("worker"))
        );
        let output = runs[0]["output"].as_str().unwrap();
        assert_eq!(
            text(&out),
            format!("### {id} worker done\noutput: {output}\n\ndone: hello"),
        );
        let mut updates = Vec::new();
        while let Some(u) = rx.recv().await {
            updates.push(u);
        }
        let first = &updates[0];
        assert!(first.details.as_ref().unwrap()["runs"].is_array());
        assert!(blocks_text(&first.content).contains(id));
        let last = updates.last().unwrap();
        assert_eq!(last.details.as_ref().unwrap()["runs"][0]["status"], "done");
    }

    /// An async spawn's receipt says which children were started without the `subagent` tool.
    #[tokio::test]
    async fn an_async_spawn_at_the_depth_limit_says_subagent_is_withheld() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_depth: 1,
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        let lead = AgentDef {
            name: "lead".into(),
            model: Some("a/m".into()),
            ..AgentDef::default()
        };
        let run = Runner::new(
            settings,
            vec![lead],
            dir.path().join("runs"),
            dir.path().into(),
            0,
            None,
        );
        let tool = SubagentTool::new(run).with_model_reader(fixed(catalogue()));
        let args = json!({"task": "hello", "agent": "lead", "model": "a/m", "thinking": "off", "async": true});
        let job = match call(&tool, args, ctx(dir.path())).await {
            ToolOutcome::Pending(job) => job,
            ToolOutcome::Done(out) => panic!("an async spawn is a job: {}", text(&out)),
        };
        assert!(
            job.receipt.ends_with(
                " The subagent tool is withheld from lead at the depth limit 1: they do the work themselves."
            ),
            "{}",
            job.receipt
        );
        tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn parallel_tasks_are_all_working_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let step = json!({"model": "a/m", "thinking": "off", "task": "slow"});
        let c = ctx(dir.path());
        let call = tokio::spawn(async move { done(&tool, json!({"tasks": [step, step]}), c).await });
        // Each `slow` child works until it is steered; its first message says it has the task.
        let mut changes = r.registry().subscribe();
        let both = changes.wait_for(|_| {
            let runs = r.registry().snapshot();
            runs.len() == 2 && runs.iter().all(|n| n.status == RunStatus::Running && n.tokens > 0)
        });
        tokio::time::timeout(LONG, both).await.unwrap().unwrap();
        for node in r.registry().snapshot() {
            r.steer(&node.id, "go").await.unwrap();
        }
        let out = tokio::time::timeout(LONG, call).await.unwrap().unwrap();
        assert_eq!(text(&out).matches("\n\nsteered: go").count(), 2, "{}", text(&out));
    }

    #[tokio::test]
    async fn parallel_runs() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let args = json!({"tasks": [{"model": "a/m", "thinking": "off", "task": "one"}, {"task": "fail", "agent": "worker", "thinking": "off", "model": "a/m"}]});
        let out = done(&tool, args, ctx(dir.path())).await;
        assert_eq!(runs(&out).len(), 2);
        let t = text(&out);
        assert!(
            t.contains("delegate done\noutput: ") && t.contains("\n\ndone: one") && t.contains("worker failed\n"),
            "{t}"
        );
        assert!(out.is_error);
    }

    #[tokio::test]
    async fn chain_passes_previous_and_stops_at_failure() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"chain": [{"model": "a/m", "thinking": "off", "task": "a"}, {"model": "a/m", "thinking": "off", "task": "b {previous}"}]}),
            ctx(dir.path()),
        )
        .await;
        let t = text(&out);
        assert!(t.contains("done: b done: a"), "{t}");
        assert!(
            !t.contains("Output:"),
            "the output path does not leak into the next step: {t}"
        );
        assert_eq!(runs(&out).len(), 2);

        let args = json!({"chain": [{"model": "a/m", "thinking": "off", "task": "a"}, {"model": "a/m", "thinking": "off", "task": "fail"}, {"model": "a/m", "thinking": "off", "task": "never"}]});
        let out = done(&tool, args, ctx(dir.path())).await;
        let t = text(&out);
        assert!(out.is_error);
        // The result carries the whole run tree: the first chain's two runs and this chain's two.
        assert_eq!(runs(&out).len(), 4);
        assert!(t.ends_with("Chain stopped at step 2 of 3: it ended failed."), "{t}");
        assert_eq!(r.budget().spawned(), 4, "the step that never ran is released");
    }

    #[tokio::test]
    async fn launch_by_name_delegate_and_unknown_lists_valid_names() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let ToolOutcome::Pending(job) = call(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "agent": "delegate", "async": true}),
            ctx(dir.path()),
        )
        .await
        else {
            panic!("expected Pending")
        };
        assert!(job.receipt.contains("(delegate)"), "{}", job.receipt);
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("done: hello"), "{}", text(&out));

        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "a", "agent": "nope"}),
            ctx(dir.path()),
        )
        .await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "unknown agent nope; valid: delegate, worker",
            "{}",
            text(&out)
        );
    }

    #[tokio::test]
    async fn async_job_result_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let ToolOutcome::Pending(job) = call(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "async": true}),
            ctx(dir.path()),
        )
        .await
        else {
            panic!("expected Pending")
        };
        assert!(
            job.receipt.starts_with("Started run-") && job.receipt.contains("(delegate)"),
            "{}",
            job.receipt
        );
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("done: hello"));

        let ToolOutcome::Pending(job) = call(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "slow", "async": true}),
            ctx(dir.path()),
        )
        .await
        else {
            panic!("expected Pending")
        };
        job.cancel.cancel();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("delegate interrupted"), "{}", text(&out));
    }

    #[tokio::test]
    async fn question_then_reply() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "ask"}),
            ctx(dir.path()),
        )
        .await;
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        assert!(text(&out).contains(&format!("{id} delegate waiting")), "{}", text(&out));
        assert!(text(&out).contains("asks: which one?"));
        let out = done(
            &tool,
            json!({"action": "reply", "id": id, "message": "left", "async": false}),
            ctx(dir.path()),
        )
        .await;
        assert!(text(&out).contains("\n\ndone: left"), "{}", text(&out));

        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "ask"}),
            ctx(dir.path()),
        )
        .await;
        let id = waiting_id(&out);
        let args = json!({"action": "reply", "id": id, "message": "right", "async": true});
        let ToolOutcome::Pending(job) = call(&tool, args, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("done: right"), "{}", text(&out));
    }

    #[tokio::test]
    async fn reply_on_a_finished_run_revives_it_and_returns_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SubagentTool::new(runner(dir.path(), 0)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "agent": "worker"}),
            ctx(dir.path()),
        )
        .await;
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        let out = done(
            &tool,
            json!({"action": "reply", "id": id, "message": "again", "async": false}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        assert!(text(&out).contains("done: again"), "{}", text(&out));
    }

    #[tokio::test]
    async fn a_reply_to_a_waiting_run_returns_at_once_and_its_result_arrives_as_a_job_message() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "ask"}),
            ctx(dir.path()),
        )
        .await;
        let id = waiting_id(&out);
        // The revived child keeps working: the reply's call must return before the child ends.
        let reply = json!({"action": "reply", "id": id, "message": "slow"});
        let returned = tokio::time::timeout(
            Duration::from_secs(1),
            tool.execute("c1".into(), reply, ctx(dir.path())),
        )
        .await
        .expect("the reply returned at once, not when the revived child ends")
        .unwrap();
        let ToolOutcome::Pending(job) = returned else {
            panic!("expected Pending")
        };
        assert!(
            job.receipt
                .starts_with(&format!("Started delivering your reply to {id} (delegate)")),
            "a reply that is refused later must not have been called started: {}",
            job.receipt
        );
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| r.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        // Its result is the job's: it arrives when the run ends (here, when the operator interrupts it).
        let out = done(&tool, json!({"action": "interrupt", "id": id}), ctx(dir.path())).await;
        assert_eq!(text(&out), format!("Interrupted {id}."));
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("interrupted"), "{}", text(&out));
        r.stop_all().await;
    }

    /// The list says what a definition's notes say (a file of the repository that was ignored); the tool description,
    /// sent with every request, does not.
    #[tokio::test]
    async fn the_agent_list_shows_the_notes_of_a_definition() {
        let dir = tempfile::tempdir().unwrap();
        let agent = AgentDef {
            name: "worker".into(),
            description: "Does work".into(),
            notes: vec!["x/worker.md is ignored".into()],
            ..AgentDef::default()
        };
        let runner = runner_with(dir.path(), 0, vec![agent]);
        assert!(
            !SubagentTool::new(Arc::clone(&runner))
                .definition()
                .description
                .contains("ignored")
        );
        let list = list_at(runner, dir.path()).await;
        assert!(list.contains("model: default; x/worker.md is ignored)"), "{list}");
    }

    /// The `action=list` text of a tool whose runner sits at spawn depth `depth`.
    async fn list_at(runner: Arc<Runner>, dir: &Path) -> String {
        let tool = SubagentTool::new(runner).with_model_reader(fixed(catalogue()));
        text(&done(&tool, json!({"action": "list"}), ctx(dir)).await)
    }

    /// A manager that lists `subagent` is shown with it only where its children may spawn: at the top (its workers are
    /// at depth 1) in Simple mode, and at depth 1 once the session is in Leads mode, where a worker is at depth 2 and
    /// the limit is 3. At depth 1 in Simple mode its workers would be at depth 2 = the limit, so the list leaves
    /// `subagent` out of the manager.
    #[tokio::test]
    async fn the_agent_list_leaves_subagent_out_of_a_level_that_may_not_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let manager = AgentDef {
            name: "manager".into(),
            description: "Starts workers".into(),
            tools: Some(vec!["read".into(), "subagent".into()]),
            model: Some("a/m".into()),
            ..AgentDef::default()
        };
        let settings = Settings {
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        let runs = dir.path().join("runs");
        let top = Runner::new(
            settings.clone(),
            vec![manager.clone()],
            runs.clone(),
            dir.path().to_path_buf(),
            0,
            None,
        );
        let list = list_at(top, dir.path()).await;
        assert!(
            list.contains("- manager: Starts workers (tools: read, subagent; model: a/m)"),
            "{list}"
        );

        let at_depth_one = Runner::new(settings, vec![manager], runs, dir.path().to_path_buf(), 1, None);
        let simple = list_at(Arc::clone(&at_depth_one), dir.path()).await;
        assert!(
            simple.contains("- manager: Starts workers (tools: read; model: a/m)"),
            "{simple}"
        );
        assert!(!simple.contains("read, subagent"), "{simple}");

        at_depth_one.swarm_leads().store(true, Ordering::SeqCst);
        let leads = list_at(at_depth_one, dir.path()).await;
        assert!(
            leads.contains("- manager: Starts workers (tools: read, subagent; model: a/m)"),
            "{leads}"
        );
    }

    #[tokio::test]
    async fn actions() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let c = || ctx(dir.path());
        assert_eq!(text(&done(&tool, json!({"action": "status"}), c()).await), "No runs.");
        let list = text(&done(&tool, json!({"action": "list"}), c()).await);
        assert!(
            list.contains("- worker: Does work (tools: read, bash; model: a/m)"),
            "{list}"
        );
        assert!(list.contains(
            "- delegate: Lightweight subagent that inherits the parent model with no default reads (tools: read, grep, \
             find, ls, bash, edit, write, contact_supervisor; model: default)"
        ));
        assert_eq!(list.matches("- delegate:").count(), 1, "{list}");

        let ToolOutcome::Pending(job) = call(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "slow", "async": true}),
            c(),
        )
        .await
        else {
            panic!()
        };
        let id = r.registry().snapshot()[0].id.clone();
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| r.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        let all = text(&done(&tool, json!({"action": "status"}), c()).await);
        assert!(all.contains(&id), "{all}");
        let one = text(&done(&tool, json!({"action": "status", "id": id}), c()).await);
        assert!(one.contains("Output: ") && one.contains("output.md"), "{one}");
        let list = text(&done(&tool, json!({"action": "list", "id": id}), c()).await);
        assert!(list.contains("- worker"));

        let out = done(&tool, json!({"action": "interrupt", "id": id}), c()).await;
        assert_eq!(text(&out), format!("Interrupted {id}."));
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("interrupted"), "{}", text(&out));

        let ToolOutcome::Pending(job) = call(
            &tool,
            json!({"action": "reply", "id": id, "message": "slow", "async": true}),
            c(),
        )
        .await
        else {
            panic!()
        };
        // The reply is sent in the job: the run is working once the child took it, and only then can it be steered.
        let mut rx = r.registry().subscribe();
        let working = rx.wait_for(|_| r.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, working).await.unwrap().unwrap();
        let out = done(&tool, json!({"action": "steer", "id": id, "message": "go"}), c()).await;
        assert_eq!(text(&out), format!("Steered {id}."));
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("steered: go"), "{}", text(&out));
        let out = done(&tool, json!({"action": "stop", "id": id}), c()).await;
        assert_eq!(text(&out), format!("Stopped {id}."));
    }

    #[tokio::test]
    async fn with_budget_narrows_the_children_by_the_parent_remainder() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let calls = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&calls);
        let remaining: Remaining = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Limits {
                max_turns: Some(2),
                ..Limits::NONE
            }
        });
        let tool = SubagentTool::with_budget(Arc::clone(&r), remaining).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "hello", "agent": "worker"}),
            ctx(dir.path()),
        )
        .await;
        assert!(!out.is_error, "{}", text(&out));
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "read once per launching call");
        assert_eq!(r.child_budget(&id).unwrap().max_turns, Some(2));
    }

    /// A lead asks its supervisor for more budget with a reason; the parent grants it (over what it has left is refused),
    /// and its reply restarts the lead with the new allocation, which the lead then works in.
    #[tokio::test]
    async fn lead_asks_for_more_and_parent_grants() {
        let dir = tempfile::tempdir().unwrap();
        let lead = AgentDef {
            name: "lead".into(),
            description: "Leads".into(),
            tools: Some(vec!["subagent".into()]),
            ..AgentDef::default()
        };
        let r = runner_with(dir.path(), 0, vec![lead]);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        // The parent has 1000 tokens; what its runs have committed is not left.
        let pool = commitments.clone();
        let remaining: Remaining = Arc::new(move || Limits {
            max_tokens: Some(1000 - pool.get().tokens),
            ..Limits::NONE
        });
        let tool = SubagentTool::with_budget(Arc::clone(&r), remaining).with_model_reader(fixed(catalogue()));
        let spawn = json!({"agent": "lead", "task": "budget", "model": "a/m", "thinking": "off",
                           "budget": {"tokens": 200}});
        let out = done(&tool, spawn, ctx(dir.path())).await;
        assert!(!out.is_error, "{}", text(&out));
        let id = waiting_id(&out);
        let question = runs(&out)[0]["question"].clone();
        assert!(
            question.is_null() || question.to_string().contains("budget request"),
            "{question}"
        );
        assert!(
            r.registry()
                .get(&id)
                .unwrap()
                .question
                .unwrap()
                .starts_with("budget request {\"tokens\":500}: need more"),
        );
        assert_eq!(commitments.get().tokens, 200, "the lead holds its 200 while it waits");

        // A grant above what the parent has left is refused; the allocation stays.
        let too_much = json!({"action": "budget", "id": id, "budget": {"tokens": 1100}});
        let refused = done(&tool, too_much, ctx(dir.path())).await;
        assert!(refused.is_error, "{}", text(&refused));
        assert!(
            text(&refused).contains("the parent has 800 tokens left"),
            "{}",
            text(&refused)
        );
        assert_eq!(r.registry().get(&id).unwrap().allocation.unwrap().max_tokens, Some(200));

        // The grant: 1000 in all, the 800 the parent has left.
        let grant = json!({"action": "budget", "id": id, "budget": {"tokens": 1000}});
        let granted = done(&tool, grant, ctx(dir.path())).await;
        assert!(!granted.is_error, "{}", text(&granted));
        assert!(text(&granted).contains("Budget of"), "{}", text(&granted));
        assert_eq!(
            r.registry().get(&id).unwrap().allocation.unwrap().max_tokens,
            Some(1000)
        );

        // Nothing is left for another child now: its default share is zero and it is refused.
        let no_room = json!({"agent": "lead", "task": "hi", "model": "a/m", "thinking": "off"});
        let refused = done(&tool, no_room, ctx(dir.path())).await;
        assert!(refused.is_error, "{}", text(&refused));

        // The reply revives the lead with the new allocation: its report comes back.
        let reply = json!({"action": "reply", "id": id, "message": "granted", "async": false});
        let resumed = done(&tool, reply, ctx(dir.path())).await;
        assert!(!resumed.is_error, "{}", text(&resumed));
        assert!(text(&resumed).contains("done: granted"), "{}", text(&resumed));
        assert_eq!(r.registry().get(&id).unwrap().status, RunStatus::Done);
    }

    #[tokio::test]
    async fn budget_refuses_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 1);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let out = done(&tool, json!({"tasks": [{"model": "a/m", "thinking": "off", "task": "a"}, {"model": "a/m", "thinking": "off", "task": "b"}]}), ctx(dir.path())).await;
        assert!(out.is_error);
        assert!(text(&out).contains("session spawn cap 1 reached"), "{}", text(&out));
        assert_eq!(r.registry().snapshot().len(), 0);
        assert_eq!(r.budget().spawned(), 0);
    }

    #[tokio::test]
    async fn a_cancelled_job_suspends_every_parallel_run_although_nobody_reads_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            child_command: fake_program("deaf"),
            ..Settings::default()
        };
        let r = Runner::new(settings, vec![], dir.path().join("runs"), dir.path().into(), 0, None);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let step = json!({"model": "a/m", "thinking": "off", "task": "slow"});
        let ToolOutcome::Pending(job) = call(&tool, json!({"tasks": [step, step, step]}), ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let count = |status: RunStatus| r.registry().snapshot().iter().filter(|n| n.status == status).count();
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| count(RunStatus::Running) == 3);
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        job.cancel.cancel();
        drop(job);
        let ended = rx.wait_for(|_| count(RunStatus::Interrupted) == 3);
        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .expect("all three end")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), r.stop_all())
            .await
            .expect("the exit does not hang");
    }

    #[tokio::test]
    async fn cancelling_a_chain_job_suspends_its_run() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let args = json!({"chain": [{"model": "a/m", "thinking": "off", "task": "slow"}, {"model": "a/m", "thinking": "off", "task": "x"}]});
        let ToolOutcome::Pending(job) = call(&tool, args, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| {
            r.registry()
                .snapshot()
                .first()
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        job.cancel.cancel();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("delegate interrupted"), "{}", text(&out));
        assert!(
            text(&out).ends_with("Chain stopped at step 1 of 2: it ended interrupted."),
            "{}",
            text(&out)
        );
        assert_eq!(r.registry().snapshot().len(), 1);
        assert_eq!(r.budget().spawned(), 1, "the cancelled step is released");
    }

    /// Cancelling the job of a reply interrupts the turn the reply started, and the child stays for the next reply. Only the
    /// runs of a spawn are suspended, as at the engine's exit.
    #[tokio::test]
    async fn cancelling_the_job_of_a_reply_interrupts_its_turn_and_suspends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "x"}),
            ctx(dir.path()),
        )
        .await;
        let id = r.registry().snapshot()[0].id.clone();
        let reply = json!({"action": "reply", "id": id, "message": "slow", "async": true});
        let ToolOutcome::Pending(job) = call(&tool, reply, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| r.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        job.cancel.cancel();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("interrupted"), "{}", text(&out));
        assert!(!text(&out).contains("engine exit"), "{}", text(&out));
        r.stop_all().await;
    }

    /// The turn's cancel does not reach a spawn's job: the run keeps working.
    #[tokio::test]
    async fn an_abort_of_the_call_leaves_its_runs_running() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let c = ctx(dir.path());
        let cancel = c.cancel.clone();
        let args = json!({"model": "a/m", "thinking": "off", "task": "slow"});
        let ToolOutcome::Pending(job) = call(&tool, args, c).await else {
            panic!("expected Pending")
        };
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| {
            r.registry()
                .snapshot()
                .first()
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        cancel.cancel();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!job.cancel.is_cancelled());
        let id = r.registry().snapshot()[0].id.clone();
        assert_eq!(r.registry().get(&id).map(|n| n.status), Some(RunStatus::Running));
        r.interrupt(&id).await.unwrap();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("interrupted"), "{}", text(&out));
        r.stop_all().await;
    }

    /// A reply that waits for an active-run slot returns at once: the run is queued, and the reply goes on when a slot
    /// frees.
    #[tokio::test]
    async fn a_reply_that_waits_for_a_slot_returns_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let worker = AgentDef {
            name: "worker".into(),
            tools: Some(vec!["read".into(), "bash".into()]),
            model: Some("a/m".into()),
            ..AgentDef::default()
        };
        let settings = Settings {
            max_active_runs: 1,
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        let r = Runner::new(
            settings,
            vec![worker],
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            0,
            None,
        );
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "ask"}),
            ctx(dir.path()),
        )
        .await;
        let waiting = waiting_id(&out);
        // The only slot is held by another run, which works until it is stopped.
        let slow = json!({"model": "a/m", "thinking": "off", "task": "slow", "async": true});
        assert!(matches!(
            call(&tool, slow, ctx(dir.path())).await,
            ToolOutcome::Pending(_)
        ));
        let mut rx = r.registry().subscribe();
        let holder = r
            .registry()
            .snapshot()
            .iter()
            .find(|n| n.id != waiting)
            .map(|n| n.id.clone())
            .unwrap();
        let running = rx.wait_for(|_| {
            r.registry()
                .get(&holder)
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();

        let reply = json!({"action": "reply", "id": waiting, "message": "go"});
        let outcome = tokio::time::timeout(Duration::from_secs(5), call(&tool, reply, ctx(dir.path())))
            .await
            .expect("the reply returned at once, not when a slot frees");
        let ToolOutcome::Pending(job) = outcome else {
            panic!("expected Pending")
        };
        let queued = rx.wait_for(|_| {
            r.registry()
                .get(&waiting)
                .is_some_and(|n| n.status == RunStatus::Queued)
        });
        tokio::time::timeout(LONG, queued).await.unwrap().unwrap();
        r.stop(&holder).await.unwrap();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("done: go"), "{}", text(&out));
        r.stop_all().await;
    }

    /// The turn's cancel does not stop a reply: its call returns at once and the child goes on. The job's cancel
    /// interrupts the child's turn, and the child stays resumable.
    #[tokio::test]
    async fn interrupting_a_reply_keeps_its_child_resumable() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"model": "a/m", "thinking": "off", "task": "ask"}),
            ctx(dir.path()),
        )
        .await;
        let id = waiting_id(&out);
        // The reply's child answers slowly; the parent's Esc arrives while the reply runs.
        let c = ctx(dir.path());
        let cancel = c.cancel.clone();
        let mut rx = r.registry().subscribe();
        let ToolOutcome::Pending(job) = call(&tool, json!({"action": "reply", "id": id, "message": "slow"}), c).await
        else {
            panic!("expected Pending")
        };
        let running = rx.wait_for(|_| r.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        cancel.cancel();
        assert_eq!(
            r.registry().get(&id).map(|n| n.status),
            Some(RunStatus::Running),
            "an abort leaves the child working"
        );
        job.cancel.cancel();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("interrupted"), "{}", text(&out));
        assert_eq!(
            r.registry().get(&id).map(|n| n.status),
            Some(RunStatus::Interrupted),
            "a cancelled reply interrupts the child's turn; it does not stop the child"
        );

        // The child is still there: a further reply continues its session.
        let out = done(
            &tool,
            json!({"action": "reply", "id": id, "message": "again"}),
            ctx(dir.path()),
        )
        .await;
        assert!(text(&out).contains("done: again"), "{}", text(&out));
    }

    #[tokio::test]
    async fn launch_failure_releases_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let runs_dir = dir.path().join("runs");
        std::fs::write(&runs_dir, "not a dir").unwrap();
        let out = done(&tool, json!({"tasks": [{"model": "a/m", "thinking": "off", "task": "a"}, {"model": "a/m", "thinking": "off", "task": "b"}]}), ctx(dir.path())).await;
        assert!(out.is_error && text(&out).contains("launch failed"), "{}", text(&out));
        assert_eq!(r.budget().spawned(), 0);

        // A chain step that fails to launch is released too.
        std::fs::remove_file(&runs_dir).unwrap();
        let c = ctx(dir.path());
        let mut rx = r.registry().subscribe();
        let task = tokio::spawn(async move {
            done(&tool, json!({"chain": [{"model": "a/m", "thinking": "off", "task": "slow"}, {"model": "a/m", "thinking": "off", "task": "x"}]}), c).await
        });
        let running = rx.wait_for(|_| {
            r.registry()
                .snapshot()
                .first()
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();
        let id = r.registry().snapshot()[0].id.clone();
        std::fs::rename(&runs_dir, dir.path().join("moved")).unwrap();
        std::fs::write(&runs_dir, "not a dir").unwrap();
        r.steer(&id, "go").await.unwrap();
        let out = tokio::time::timeout(LONG, task).await.unwrap().unwrap();
        assert!(
            text(&out).contains("Chain step 2 of 2 failed to launch"),
            "{}",
            text(&out)
        );
        assert_eq!(r.budget().spawned(), 1);
    }

    /// A reply that revives a run takes its allocation's rest back: two of one response both found it there, and the parent
    /// had promised more than it had.
    #[tokio::test]
    async fn two_replies_of_one_response_are_not_both_given_the_same_rest() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let commitments = Commitments::default();
        r.track_commitments(&commitments);
        let pool = commitments.clone();
        let remaining: Remaining = Arc::new(move || Limits {
            max_tokens: Some(1000 - pool.get().tokens),
            ..Limits::NONE
        });
        let spawns =
            SubagentTool::with_budget(Arc::clone(&r), Arc::clone(&remaining)).with_model_reader(fixed(catalogue()));
        for _ in 0..2 {
            let spawn = json!({"agent": "worker", "task": "hello", "model": "a/m", "thinking": "off",
                               "budget": {"tokens": 600}});
            let out = done(&spawns, spawn, ctx(dir.path())).await;
            assert!(!out.is_error, "{}", text(&out));
        }
        let ids: Vec<RunId> = r.registry().snapshot().into_iter().map(|n| n.id).collect();
        // Both replies have been checked as their calls came in before either goes on: the model files' read, which every
        // revival waits for, returns once both have asked for it.
        let both = std::sync::Barrier::new(2);
        let read: ModelReader = Arc::new(move || -> std::result::Result<Vec<Model>, String> {
            both.wait();
            Ok(catalogue())
        });
        let tool = SubagentTool::with_budget(Arc::clone(&r), remaining).with_model_reader(read);
        // The reply that is taken works until the test stops it, so the first call to return is the refused one.
        let reply = |id: &str| json!({"action": "reply", "id": id, "message": "slow", "async": false});
        let refused = tokio::select! {
            out = done(&tool, reply(&ids[0]), ctx(dir.path())) => out,
            out = done(&tool, reply(&ids[1]), ctx(dir.path())) => out,
        };
        assert!(text(&refused).contains("tokens left"), "{}", text(&refused));
        r.stop_all().await;
    }

    /// `status` shows the report of a child that still waits for its job; nothing else gives it out before the job ends.
    #[tokio::test]
    async fn status_shows_the_last_reply_of_a_run_that_waits_for_its_job() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let request = |task: &str| LaunchRequest {
            agent: None,
            task: task.into(),
            cwd: dir.path().to_path_buf(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let held = r.launch(request(crate::child::tests::WAIT_FOR_JOB)).unwrap();
        let busy = r.launch(request("slow")).unwrap();
        let mut rx = r.registry().subscribe();
        let there = rx.wait_for(|_| {
            let activity = |id: &str| r.registry().get(id).map(|n| n.activity).unwrap_or_default();
            activity(&held) == "waiting for background job job-1" && activity(&busy) == "thinking"
        });
        tokio::time::timeout(LONG, there).await.unwrap().unwrap();
        let status = |id: &str| json!({"action": "status", "id": id});
        let out = done(&tool, status(&held), ctx(dir.path())).await;
        assert!(
            text(&out).ends_with("\nIt waits for its job. Its last reply:\nI will report when it ends."),
            "{}",
            text(&out)
        );
        let out = done(&tool, status(&busy), ctx(dir.path())).await;
        assert!(!text(&out).contains("last reply"), "{}", text(&out));
        r.stop_all().await;
    }

    /// A reply that moves to the background while it waits for a slot: the run's last report is still the one from before,
    /// and an engine that quit then delivered that as the answer. Once the reply is taken, its result is owed.
    #[tokio::test]
    async fn a_reply_that_waits_for_a_slot_owes_no_report_until_it_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            max_active_runs: 1,
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        let runs_dir = dir.path().join("runs");
        let r = Runner::new(
            settings,
            Vec::new(),
            runs_dir.clone(),
            dir.path().to_path_buf(),
            0,
            None,
        );
        r.set_session(Some("s1"));
        let owed = |id: &str| -> Vec<String> {
            let found = Registry::new(runs_dir.clone()).undelivered("s1");
            let of_run = found.iter().filter(|(node, _)| node.id == id);
            of_run.map(|(_, out)| text(out)).collect()
        };
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "the old task"});
        let ToolOutcome::Pending(first) = call(&tool, spawn, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let out = tokio::time::timeout(LONG, first.result).await.unwrap().unwrap();
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        // The agent tells the registry when the result reaches the conversation.
        r.registry().mark_delivered(&first.id);
        let holder = r
            .launch(LaunchRequest {
                agent: None,
                task: "slow".into(),
                cwd: dir.path().to_path_buf(),
                worktree: false,
                model: None,
                thinking: None,
                budget: None,
            })
            .unwrap();
        let mut rx = r.registry().subscribe();
        let running = rx.wait_for(|_| {
            r.registry()
                .get(&holder)
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, running).await.unwrap().unwrap();

        let reply = json!({"action": "reply", "id": id, "message": "the new question"});
        let ToolOutcome::Pending(job) = call(&tool, reply, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        assert_eq!(owed(&id), Vec::<String>::new(), "the old report is not the answer");
        r.stop(&holder).await.unwrap();
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        assert!(text(&out).contains("done: the new question"), "{}", text(&out));
        let answer = owed(&id);
        assert!(answer[0].contains("done: the new question"), "{answer:?}");

        // A reply that is taken at once owes its result as well.
        r.registry().mark_delivered(&job.id);
        let again = json!({"action": "reply", "id": id, "message": "once more"});
        let ToolOutcome::Pending(job) = call(&tool, again, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        let answer = owed(&id);
        assert!(answer[0].contains("done: once more"), "{answer:?}");
        r.stop_all().await;
    }

    /// What a run would take is its allocation less what it holds (a finished run: what it has spent), and the parent's
    /// whole rest may be taken.
    #[tokio::test]
    async fn a_run_may_take_exactly_what_the_parent_has_left() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "hello"});
        let out = done(&tool, spawn, ctx(dir.path())).await;
        let id = runs(&out)[0]["id"].as_str().unwrap().to_owned();
        let spent = crate::model::ChildEvent::Usage {
            tokens: 30,
            cache_read: 0,
            cost_usd: 1.0,
        };
        r.registry().apply(&id, &spent).unwrap();
        let used = r.charge_of(&id);
        let allocation = Limits {
            max_tokens: Some(used.tokens + 70),
            max_cost_usd: Some(3.0),
            ..Limits::NONE
        };
        let left = |tokens: u64, cost: f64| -> Remaining {
            Arc::new(move || Limits {
                max_tokens: Some(tokens),
                max_cost_usd: Some(cost),
                ..Limits::NONE
            })
        };
        let taken = |remaining: Remaining| headroom_for(&r, Some(&remaining), &id, allocation);
        assert_eq!(taken(left(70, 2.0)), Ok(()));
        assert_eq!(
            taken(left(69, 2.0)),
            Err(format!("the parent has 69 tokens left; {id} would take 70 more"))
        );
        assert_eq!(
            taken(left(70, 1.5)),
            Err(format!("the parent has $1.50 left; {id} would take $2.00 more"))
        );
    }

    #[tokio::test]
    async fn contact_supervisor_texts() {
        let tool = ContactSupervisorTool;
        assert_eq!(tool.definition().parameters["required"], json!(["reason", "message"]));
        let c = ToolContext::default();
        for (reason, want) in [
            (
                "need_decision",
                "Sent to your supervisor. End your turn now; the answer arrives as your next message.",
            ),
            (
                "interview_request",
                "Sent to your supervisor. End your turn now; the answer arrives as your next message.",
            ),
            ("progress_update", "Noted."),
        ] {
            let out = done(
                &tool,
                json!({"reason": reason, "message": "m", "interview": {}}),
                c.clone(),
            )
            .await;
            assert_eq!((text(&out).as_str(), out.is_error), (want, false));
        }
        assert!(
            done(&tool, json!({"reason": "other", "message": "m"}), c)
                .await
                .is_error
        );
    }

    /// A parent with 1000 tokens and $2.00 left, whatever its runs have committed.
    fn parent_with_1000_tokens_and_2_dollars() -> Remaining {
        Arc::new(|| Limits {
            max_tokens: Some(1000),
            max_cost_usd: Some(2.0),
            ..Limits::NONE
        })
    }

    /// The tokens and dollars run `id` may spend.
    fn allocated(r: &Runner, id: &str) -> (Option<u64>, Option<f64>) {
        let allocation = r.registry().get(id).unwrap().allocation.unwrap();
        (allocation.max_tokens, allocation.max_cost_usd)
    }

    #[tokio::test]
    async fn a_spawn_without_a_budget_gets_a_quarter_and_one_with_a_budget_gets_what_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::with_budget(Arc::clone(&r), parent_with_1000_tokens_and_2_dollars())
            .with_model_reader(fixed(catalogue()));
        for (budget, want) in [
            (json!(null), (Some(250), Some(0.5))),
            (json!({"tokens": 400, "cost": 1.25}), (Some(400), Some(1.25))),
            // all that is left may be given to one run
            (json!({"tokens": 1000, "cost": 2.0}), (Some(1000), Some(2.0))),
        ] {
            let args = json!({"model": "a/m", "thinking": "off", "task": "hello", "budget": budget});
            let out = done(&tool, args, ctx(dir.path())).await;
            assert!(!out.is_error, "{budget}: {}", text(&out));
            let id = r.registry().snapshot().last().unwrap().id.clone();
            assert_eq!(allocated(&r, &id), want, "{budget}");
        }
    }

    #[tokio::test]
    async fn a_budget_above_the_parents_is_refused_with_both_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::with_budget(Arc::clone(&r), parent_with_1000_tokens_and_2_dollars())
            .with_model_reader(fixed(catalogue()));
        for (budget, want) in [
            (
                json!({"tokens": 1001}),
                "launch failed: spawn budget: the allocation asks for 1001 tokens but the parent has 1000 left",
            ),
            (
                json!({"cost": 2.5}),
                "launch failed: spawn budget: the allocation asks for $2.50 but the parent has $2.00 left",
            ),
        ] {
            let args = json!({"model": "a/m", "thinking": "off", "task": "hello", "budget": budget});
            let out = done(&tool, args, ctx(dir.path())).await;
            assert!(out.is_error, "{budget}");
            assert_eq!(text(&out), want);
        }
        assert!(r.registry().snapshot().is_empty(), "no run was started");
        assert_eq!(r.budget().spawned(), 0, "the refused spawns are given back");
    }

    #[tokio::test]
    async fn a_failed_parallel_launch_stops_the_started_run_and_gives_back_only_the_unused_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::with_budget(Arc::clone(&r), parent_with_1000_tokens_and_2_dollars())
            .with_model_reader(fixed(catalogue()));
        let out = done(
            &tool,
            json!({"tasks": [
                {"model": "a/m", "thinking": "off", "task": "slow"},
                {"model": "a/m", "thinking": "off", "task": "slow", "budget": {"tokens": 5000}}
            ]}),
            ctx(dir.path()),
        )
        .await;
        assert_eq!(
            text(&out),
            "launch failed: spawn budget: the allocation asks for 5000 tokens but the parent has 1000 left"
        );
        let runs = r.registry().snapshot();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, RunStatus::Stopped);
        assert_eq!(
            r.budget().spawned(),
            1,
            "the run that started counts, the other does not"
        );
    }

    /// `action=budget` on a finished run that has spent 10 tokens and $0.50: `budget` sets the axes it names, 0 revokes one
    /// (the allocation becomes what is spent), `delta` moves them, and nothing goes below zero.
    #[tokio::test]
    async fn action_budget_sets_revokes_and_shifts_an_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "hello"});
        assert!(!done(&tool, spawn, ctx(dir.path())).await.is_error);
        let id = r.registry().snapshot()[0].id.clone();
        let spend = crate::model::ChildEvent::Usage {
            tokens: 0,
            cache_read: 0,
            cost_usd: 0.5,
        };
        r.registry().apply(&id, &spend).unwrap();
        for (change, want) in [
            // an axis without a limit has nothing a delta could change
            (
                json!({"delta": {"tokens": 500}}),
                Err("the run has no token limit, so there is nothing to change by a delta: set one with budget"),
            ),
            (
                json!({"delta": {"cost": 0.5}}),
                Err("the run has no cost limit, so there is nothing to change by a delta: set one with budget"),
            ),
            (
                json!({"budget": {"tokens": 1000, "cost": 1.0}}),
                Ok("tokens 10/1000 · cost $0.50/$1.00"),
            ),
            (
                json!({"delta": {"tokens": -200, "cost": 0.5}}),
                Ok("tokens 10/800 · cost $0.50/$1.50"),
            ),
            (
                json!({"delta": {"tokens": -801}}),
                Err("a delta of -801 would take the allocation below zero"),
            ),
            (
                json!({"delta": {"cost": -2.0}}),
                Err("a delta of $-2.00 would take the cost allocation below zero"),
            ),
            (
                json!({"budget": {"cost": -1.0}}),
                Err("a cost allocation must be a finite amount, not -1"),
            ),
            // the refusals changed nothing: all of the $1.50 can be taken away
            (json!({"delta": {"cost": -1.5}}), Ok("tokens 10/800 · cost $0.50/$0.00")),
            (
                json!({"budget": {"tokens": 0, "cost": 0}}),
                Ok("tokens 10/10 · cost $0.50/$0.50"),
            ),
        ] {
            let mut args = change.clone();
            args["action"] = json!("budget");
            args["id"] = json!(id);
            let out = done(&tool, args, ctx(dir.path())).await;
            assert_eq!(out.is_error, want.is_err(), "{change}: {}", text(&out));
            let want = want.map_or_else(str::to_owned, |line| format!("Budget of {id}: {line}"));
            assert_eq!(text(&out), want, "{change}");
        }
    }

    /// A run that holds $1.00 already takes only the rest from its parent when its allocation is raised.
    #[tokio::test]
    async fn a_raised_cost_allocation_takes_only_what_the_run_does_not_hold_yet() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let one_dollar: Remaining = Arc::new(|| Limits {
            max_cost_usd: Some(1.0),
            ..Limits::NONE
        });
        let tool = SubagentTool::with_budget(Arc::clone(&r), one_dollar).with_model_reader(fixed(catalogue()));
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "ask", "budget": {"cost": 1.0}});
        let id = waiting_id(&done(&tool, spawn, ctx(dir.path())).await);
        let raise = |cost: f64| json!({"action": "budget", "id": id, "budget": {"cost": cost}});
        let out = done(&tool, raise(2.5), ctx(dir.path())).await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            format!("the parent has $1.00 left; {id} would take $1.50 more")
        );
        assert_eq!(allocated(&r, &id).1, Some(1.0), "a refused raise changes nothing");
        let out = done(&tool, raise(2.0), ctx(dir.path())).await;
        assert!(!out.is_error, "all that is left can be granted: {}", text(&out));
        assert_eq!(allocated(&r, &id).1, Some(2.0));
    }

    /// The marks decide which model a new child starts on. A run that waits has its child already, so its answer reaches it
    /// after its model was unmarked; one whose child is gone would start a new child, and that is refused.
    #[tokio::test]
    async fn an_unmarked_model_refuses_a_reply_only_when_it_starts_a_new_child() {
        let dir = tempfile::tempdir().unwrap();
        let (list, reader) = live(catalogue());
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(reader);
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "ask"});
        let first = waiting_id(&done(&tool, spawn.clone(), ctx(dir.path())).await);
        list.write().unwrap()[0] = model("a", "m", Some(false));
        let reply = |id: &str| json!({"action": "reply", "id": id, "message": "left", "async": false});
        let out = done(&tool, reply(&first), ctx(dir.path())).await;
        assert!(text(&out).contains("done: left"), "{}", text(&out));

        list.write().unwrap()[0] = model("a", "m", Some(true));
        let second = waiting_id(&done(&tool, spawn, ctx(dir.path())).await);
        r.stop_all().await;
        assert_eq!(r.registry().get(&second).unwrap().status, RunStatus::Interrupted);
        list.write().unwrap()[0] = model("a", "m", Some(false));
        let out = done(&tool, reply(&second), ctx(dir.path())).await;
        assert_eq!(
            text(&out),
            "model a/m is not marked [sub], so it cannot run a subagent; marked: b/big"
        );
    }

    /// At a depth limit of 1 the children of the top level start nothing: the receipt of a background spawn says so, and
    /// its job names the session file the child writes.
    #[tokio::test]
    async fn a_background_receipt_names_the_child_that_cannot_spawn_and_its_session_file() {
        let dir = tempfile::tempdir().unwrap();
        let lead = AgentDef {
            name: "lead".into(),
            tools: Some(vec!["subagent".into()]),
            ..AgentDef::default()
        };
        let settings = Settings {
            max_depth: 1,
            child_command: fake_program("rpc"),
            ..Settings::default()
        };
        let (runs_dir, cwd) = (dir.path().join("runs"), dir.path().to_path_buf());
        let r = Runner::new(settings, vec![lead], runs_dir.clone(), cwd, 0, None);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let spawn = json!({"agent": "lead", "model": "a/m", "thinking": "off", "task": "hello", "async": true});
        let ToolOutcome::Pending(job) = call(&tool, spawn, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let id = r.registry().snapshot()[0].id.clone();
        assert!(
            job.receipt.ends_with(
                "The subagent tool is withheld from lead at the depth limit 1: they do the work themselves."
            ),
            "{}",
            job.receipt
        );
        assert_eq!(job.logs, [runs_dir.join(id).join("session.jsonl")]);
        tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
    }

    /// The model learns from the schema that a spawn and a parallel task take a budget in tokens and dollars.
    #[test]
    fn the_schema_offers_a_budget_for_a_run_and_for_each_task() {
        let dir = tempfile::tempdir().unwrap();
        let params = SubagentTool::new(runner(dir.path(), 0)).definition().parameters;
        for budget in [
            &params["properties"]["budget"],
            &params["properties"]["tasks"]["items"]["properties"]["budget"],
        ] {
            assert_eq!(budget["type"], "object");
            assert_eq!(budget["properties"]["tokens"]["type"], "integer");
            assert_eq!(budget["properties"]["cost"]["type"], "number");
            let says = budget["description"].as_str().unwrap();
            assert!(says.contains("a quarter of what the parent has left"), "{says}");
        }
    }

    /// A child that asks for budget must say how much, and is told what each reason is for.
    #[tokio::test]
    async fn a_budget_request_needs_an_amount() {
        let tool = ContactSupervisorTool;
        let says = tool.definition().description;
        for reason in [
            "need_decision",
            "interview_request",
            "budget_request",
            "progress_update",
        ] {
            assert!(says.contains(reason), "{reason}: {says}");
        }
        let ask = json!({"reason": "budget_request", "message": "more"});
        let out = done(&tool, ask, ToolContext::default()).await;
        assert!(out.is_error);
        assert_eq!(
            text(&out),
            "budget_request needs amount: the tokens and/or dollars you need"
        );
        let ask = json!({"reason": "budget_request", "message": "more", "amount": {"tokens": 500}});
        let out = done(&tool, ask, ToolContext::default()).await;
        assert!(!out.is_error);
        assert_eq!(
            text(&out),
            "Sent to your supervisor. End your turn now; the answer arrives as your next message: a grant of the \
             amount, or a denial with its reason."
        );
    }

    /// A run that asks ends its call, and stays for the answer: cancelling the finished call must not suspend it.
    #[tokio::test]
    async fn a_cancel_after_the_call_ended_leaves_its_waiting_run_alone() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let tool = SubagentTool::new(Arc::clone(&r)).with_model_reader(fixed(catalogue()));
        let spawn = json!({"model": "a/m", "thinking": "off", "task": "ask", "async": true});
        let ToolOutcome::Pending(job) = call(&tool, spawn, ctx(dir.path())).await else {
            panic!("expected Pending")
        };
        let out = tokio::time::timeout(LONG, job.result).await.unwrap().unwrap();
        let id = waiting_id(&out);
        let child = r.registry().get(&id).unwrap().pid;
        job.cancel.cancel();
        // This runtime has one thread: whatever the cancel started gets its turn here.
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        r.reply(&id, "left").await.unwrap();
        let answered = tokio::time::timeout(LONG, r.wait(&id)).await.unwrap().unwrap();
        assert_eq!(answered.text, "done: left");
        assert_eq!(
            r.registry().get(&id).unwrap().pid,
            child,
            "the child that asked got the answer"
        );
    }

    /// The same when the end of the call and the cancel of its ended job both come before the watch has had a turn, as on
    /// a machine with one CPU. The run was suspended then: its child killed, the question never answered.
    #[tokio::test]
    async fn a_cancel_that_overtakes_the_watch_of_an_ended_call_suspends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let launch = LaunchRequest {
            agent: None,
            task: "ask".into(),
            cwd: dir.path().into(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let id = r.launch(launch).unwrap();
        let out = next(&r, &id).await;
        assert_eq!(waiting_id(&out), id);
        let child = r.registry().get(&id).unwrap().pid;
        let (cancel, ids) = (CancelToken::new(), Arc::new(Mutex::new(Vec::new())));
        // No await between the end of the call and the cancel: the watch sees both at its first turn.
        drop(suspend_on(&cancel, &r, vec![id.clone()], &ids));
        cancel.cancel();
        // This runtime has one thread: whatever the cancel started gets its turn here.
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        r.reply(&id, "left").await.unwrap();
        let answered = tokio::time::timeout(LONG, r.wait(&id)).await.unwrap().unwrap();
        assert_eq!(answered.text, "done: left");
        assert_eq!(
            r.registry().get(&id).unwrap().pid,
            child,
            "the child that asked got the answer"
        );
    }

    /// A call the agent drops after it was cancelled, before the watch had a turn, still has its runs suspended.
    #[tokio::test]
    async fn a_cancelled_call_that_is_dropped_before_the_watch_has_a_turn_suspends_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let launch = LaunchRequest {
            agent: None,
            task: "ask".into(),
            cwd: dir.path().into(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let id = r.launch(launch).unwrap();
        next(&r, &id).await;
        let (cancel, ids) = (CancelToken::new(), Arc::new(Mutex::new(Vec::new())));
        let over = suspend_on(&cancel, &r, vec![id.clone()], &ids);
        cancel.cancel();
        drop(over);
        let begun = std::time::Instant::now();
        while r.registry().get(&id).unwrap().status != RunStatus::Interrupted {
            assert!(begun.elapsed() < LONG, "the run was not suspended");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A run of session `s` in `dir` that is working when its engine ends by a restart, which holds it for the next engine.
    /// Returns the next engine, whose children are the `resumed` scenario, with the run adopted after the restart.
    async fn held_by_a_restart(dir: &Path, resumed: &str) -> Arc<Runner> {
        let settings = |scenario: &str| Settings {
            child_command: fake_program(scenario),
            ..Settings::default()
        };
        let first = Runner::new(settings("deaf"), vec![], dir.join("runs"), dir.into(), 0, None);
        first.set_session(Some("s"));
        let tool = SubagentTool::new(Arc::clone(&first)).with_model_reader(fixed(catalogue()));
        let step = json!({"model": "a/m", "thinking": "off", "task": "slow"});
        let ToolOutcome::Pending(job) = call(&tool, json!({"tasks": [step]}), ctx(dir)).await else {
            panic!("expected Pending")
        };
        let mut rx = first.registry().subscribe();
        let working = rx.wait_for(|_| {
            first
                .registry()
                .snapshot()
                .iter()
                .any(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(LONG, working).await.unwrap().unwrap();
        crate::runner::hold_live_for_resume();
        first.stop_all().await;
        drop(job);
        let next = Runner::new(settings(resumed), vec![], dir.join("runs"), dir.into(), 0, None);
        next.set_session(Some("s"));
        next.registry().adopt_after_restart(crate::tree::Scope {
            session: Some("s"),
            top_level: true,
            cwd: dir,
        });
        next
    }

    /// The run a restart held is revived by the next engine, and its end is the resumed child's answer.
    #[tokio::test]
    async fn a_run_held_by_a_restart_is_resumed_by_the_next_engine() {
        let dir = tempfile::tempdir().unwrap();
        let next = held_by_a_restart(dir.path(), "rpc").await;
        let tool = SubagentTool::new(Arc::clone(&next)).with_model_reader(fixed(catalogue()));
        let resumed = tool.resume_interrupted().await;
        assert_eq!(resumed.len(), 1, "one run was working");
        let end = resumed.into_iter().next().unwrap().outcome.unwrap();
        let out = tokio::time::timeout(LONG, end).await.unwrap().unwrap();
        assert!(!out.is_error && text_of(&out).contains("done"), "{}", text_of(&out));
    }

    /// An engine exit that ends a resumed run is not its result: nothing is delivered, and the run stays resumable.
    #[tokio::test]
    async fn a_resumed_run_ended_by_the_engine_exit_delivers_nothing_and_stays_resumable() {
        let dir = tempfile::tempdir().unwrap();
        let next = held_by_a_restart(dir.path(), "deaf").await;
        let tool = SubagentTool::new(Arc::clone(&next)).with_model_reader(fixed(catalogue()));
        let Resumed { id, outcome, .. } = tool.resume_interrupted().await.pop().unwrap();
        let end = outcome.unwrap();
        let mut rx = next.registry().subscribe();
        let working = rx.wait_for(|_| next.registry().get(&id).is_some_and(|n| n.status == RunStatus::Running));
        tokio::time::timeout(LONG, working).await.unwrap().unwrap();
        crate::runner::hold_live_for_resume();
        next.stop_all().await;
        assert!(
            tokio::time::timeout(LONG, end).await.unwrap().is_err(),
            "an engine exit is no result"
        );
        let record = std::fs::read_to_string(dir.path().join("runs").join(&id).join("run.json")).unwrap();
        let record: Value = serde_json::from_str(&record).unwrap();
        assert_eq!(record["resume"], true, "{record}");
    }

    async fn next(r: &Runner, id: &str) -> ToolOutput {
        tokio::time::timeout(LONG, next_result(r, id)).await.unwrap()
    }

    /// The operator answers a run whose call has returned: the host brings the rest to the conversation with this.
    #[tokio::test]
    async fn the_next_result_of_an_answered_run_is_its_report() {
        let dir = tempfile::tempdir().unwrap();
        let r = runner(dir.path(), 0);
        let launch = |task: &str| LaunchRequest {
            agent: None,
            task: task.into(),
            cwd: dir.path().into(),
            worktree: false,
            model: None,
            thinking: None,
            budget: None,
        };
        let id = r.launch(launch("ask")).unwrap();
        let asked = text(&next(&r, &id).await);
        assert!(asked.starts_with(&format!("### {id} delegate waiting\n")), "{asked}");
        assert!(asked.ends_with("asks: which one?"), "{asked}");
        r.reply(&id, "left").await.unwrap();
        let out = next(&r, &id).await;
        assert!(!out.is_error);
        assert!(text(&out).ends_with("\n\ndone: left"), "{}", text(&out));
        let failed = r.launch(launch("fail")).unwrap();
        assert!(next(&r, &failed).await.is_error);
    }
}

#[cfg(test)]
#[path = "tool/progress_tests.rs"]
mod progress_tests;

#[cfg(test)]
#[path = "tool/delivery_tests.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "tool/budget_args_tests.rs"]
mod budget_args_tests;
