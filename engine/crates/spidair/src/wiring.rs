//! Hooks, plan mode and budgets of one agent, wired the same way in every mode: the tool chain (plan gate, the guard
//! with the approval gate and checkpoints, user hooks, in that order), the lifecycle hooks (user hooks, budget),
//! `propose_plan`, the notices and the subagent tools narrowed by the run's remainder.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use serde_json::Value;
use spidair_agent::{Agent, AgentConfig, HookChain, LifecycleHook, ToolHook};
use spidair_approve::AskBridge;
use spidair_budget::{BudgetHook, Commitments, Limits, Meter, Notifier};
use spidair_config::Env;
use spidair_hooks::{HooksConfig, ShellHooks};
use spidair_plan::{Approval, PLAN_PROMPT_SECTION, PlanApproval, PlanGate, PlanMode, ProposePlan};
use spidair_provider::BustNotifier;
use spidair_session::Entry;
use spidair_subagents::settings::{BUDGET_ENV, budget_of};
use spidair_subagents::tool::Remaining;
use spidair_types::{BoxFuture, Error, Message, ModelCost, Result, Tool, ToolContext, ToolDef, ToolOutcome};
use spidair_verify::{
    ENABLED_ENTRY, LADDER_ENTRY, PROMPT_ENTRY, Process, SessionLog, Verify, VerifyInputs, VerifySettings,
};

use spidair::config::BudgetSettings;

use crate::args::BudgetFlags;
use crate::compact_host::{SharedSession, lock};

thread_local! {
    /// Set while a notice is being sent to the Notification hooks: a problem of such a hook is shown but not sent to
    /// them again (that would recurse).
    static SENDING: Cell<bool> = const { Cell::new(false) };
}

/// The limits of the run and of the session: each `flags` value overrides the setting it names, the others keep it.
/// A subagent process's limit from its parent (`SPIDAIR_SUBAGENT_BUDGET`) narrows the run limits (see [`BudgetLink::new`]).
pub(crate) fn budget_limits(settings: &BudgetSettings, flags: &BudgetFlags) -> Result<(Limits, Limits)> {
    let run = Limits {
        max_turns: flags.max_turns.or(settings.run.max_turns),
        max_tokens: flags.max_tokens.or(settings.run.max_tokens),
        max_cost_usd: flags.max_cost.or(settings.run.max_cost_usd),
    };
    let session = Limits {
        max_turns: flags.session_max_turns.or(settings.session.max_turns),
        max_tokens: flags.session_max_tokens.or(settings.session.max_tokens),
        max_cost_usd: flags.session_max_cost.or(settings.session.max_cost_usd),
    };
    run.validate()
        .and(session.validate())
        .map_err(|e| Error::Config(format!("budget: {e}")))?;
    Ok((run, session))
}

/// The run's budget as the subagent tools see it. The tools are built before the agent (their runner is shared with the
/// mode), so they read the meter through this link: [`Wiring::new`] fills it. Until then nothing has been spent.
#[derive(Clone)]
pub(crate) struct BudgetLink {
    meter: Arc<OnceLock<Arc<BudgetHook>>>,
    /// The run limits of this process's own settings and flags, before its parent's limit narrows them.
    own: Limits,
    run: Limits,
    session: Limits,
    /// What this process's runs have committed to their children; the runner reports it, the budget counts it.
    commitments: Commitments,
}

impl BudgetLink {
    /// The footer's budget line: the run's limits that are set, each with what the run has spent so far (`turns 3/10`,
    /// `tokens 1200/50000`, `cost $0.04/$0.25`), or `None` when no limit is set.
    pub(crate) fn line(&self) -> Option<String> {
        let meter = self.meter.get()?;
        budget_line(&self.run, &meter.snapshot().run().clone())
    }

    /// A link for a run with the limits `flags` and `settings` give (see [`budget_limits`]), narrowed by the limit
    /// the parent gave this process (`SPIDAIR_SUBAGENT_BUDGET` in `env`).
    pub(crate) fn new(settings: &BudgetSettings, flags: &BudgetFlags, env: &Env) -> Result<Self> {
        let (own, session) = budget_limits(settings, flags)?;
        let parent =
            budget_of(env.get(BUDGET_ENV).as_deref()).map_err(|e| Error::Config(format!("{BUDGET_ENV}: {e}")))?;
        let run = own.min_with(&parent);
        run.validate().map_err(|e| Error::Config(format!("budget: {e}")))?;
        Ok(Self {
            meter: Arc::new(OnceLock::new()),
            own,
            run,
            session,
            commitments: Commitments::default(),
        })
    }

    /// Narrows the run to what the parent has left for the prompt it gives now (the `budget` command): this process's own
    /// limits, at most `left`. Takes effect from the next check.
    ///
    /// # Errors
    /// When `left` is not valid limits, or the agent is not wired yet.
    pub(crate) fn set_parent_left(&self, left: Limits) -> std::result::Result<(), String> {
        left.validate().map_err(|e| format!("budget: {e}"))?;
        let meter = self.meter.get().ok_or("budget: the run is not wired yet")?;
        meter.set_run(self.own.min_with(&left));
        Ok(())
    }

    /// What the run has left once its children's commitments are counted: a child's allocation is taken from it.
    pub(crate) fn remaining(&self) -> Remaining {
        let meter = Arc::clone(&self.meter);
        let run = self.run;
        Arc::new(move || meter.get().map_or(run, |m| m.remaining()))
    }

    /// The commitments handle the subagent runner reports its runs' commitments to (see `Runner::track_commitments`).
    pub(crate) fn commitments(&self) -> Commitments {
        self.commitments.clone()
    }
}

/// What a caller gives the agent's wiring besides the agent's own parts: who answers `propose_plan` (`None` headless),
/// the budget the subagent tools share (see [`BudgetLink`]), and who answers the approval gate (`None`: the line bridge
/// or none, see `approve::bridge`; the interactive screen gives its dialog).
pub(crate) struct Links {
    pub(crate) plan_approver: Option<Arc<dyn PlanApproval>>,
    pub(crate) budget: BudgetLink,
    pub(crate) approval: Option<Arc<dyn AskBridge>>,
    /// Shows each prompt-cache bust (see `cache_notice`); `None`: no warning (print and rpc, or `cache-control.warn`
    /// false).
    pub(crate) bust: Option<BustNotifier>,
    /// The prompt-cache stats the run's providers share, including a provider a model switch builds (see
    /// `setup::cache_options`). The interactive screen keeps a clone for its model switches.
    pub(crate) cache_stats: spidair_provider::CacheStats,
    /// Keeps each file's content before its first edit or write (the Files tab outside a git repo); `None` elsewhere.
    pub(crate) edit_baselines: Option<Arc<dyn ToolHook>>,
    /// Shows the agent's notices on the screen (see `spidair_agent::AgentConfig::notify`); print, line and rpc modes give
    /// [`stderr_notifier`].
    pub(crate) notify: Option<spidair_agent::Notifier>,
    /// MCP servers are still being asked for their tools: the `mcp` bundle keeps its place for them (see
    /// `interactive::mcp_late`).
    pub(crate) mcp_late: bool,
    /// Start without any credentials (interactive): the screen opens `/login`.
    pub(crate) first_login: bool,
    /// The host sends a subagent run the answer the operator gave in the chat to its question (the interactive screen).
    pub(crate) replies_to_runs: bool,
}

/// The budget line of a run that has spent `spent` against `run` (see [`BudgetLink::line`]).
fn budget_line(run: &Limits, spent: &Meter) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(max) = run.max_turns {
        parts.push(format!("turns {}/{max}", spent.turns()));
    }
    if let Some(max) = run.max_tokens {
        parts.push(format!("tokens {}/{max}", spent.tokens()));
    }
    if let Some(max) = run.max_cost_usd {
        parts.push(format!("cost ${:.2}/${max:.2}", spent.cost_usd()));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The notices of budgets and hooks: logged, shown on the screen when there is one (`screen`, the TUI), else printed
/// on stderr; and passed to the Notification hooks. The hooks take the notifier at construction, so it reaches them
/// through a weak slot filled right after.
fn notifier(slot: Arc<OnceLock<Weak<ShellHooks>>>, screen: Option<spidair_agent::Notifier>) -> Notifier {
    Arc::new(move |message: String| {
        crate::ext_host::log_line(&message);
        match &screen {
            Some(show) => show(&message),
            None => print_notice(&message),
        }
        if SENDING.get() {
            return;
        }
        SENDING.set(true);
        if let Some(hooks) = slot.get().and_then(Weak::upgrade) {
            hooks.fire_notification(&message);
        }
        SENDING.set(false);
    })
}

/// A notice of print, line and rpc modes, which have no screen: stderr is their channel for it.
#[expect(
    clippy::print_stderr,
    reason = "print, line and rpc modes have no screen: their notices go to stderr"
)]
pub(crate) fn print_notice(message: &str) {
    eprintln!("spidair: {message}");
}

/// The agent's notices in print, line and rpc modes: stderr (see [`print_notice`]).
pub(crate) fn stderr_notifier() -> spidair_agent::Notifier {
    Arc::new(print_notice)
}

/// Writes the startup notices (see `spidair_types::startup_notice`) to stderr: print, line and rpc modes have no screen
/// to show them on. Call once the start is done; a later notice is only logged.
pub(crate) fn print_startup_notices() {
    for notice in spidair_types::take_startup_notices() {
        print_notice(&notice);
    }
}

/// The approver of print, line and rpc modes: nobody can answer, so the plan is kept for the mode to show.
#[derive(Default)]
pub(crate) struct Headless {
    plan: Mutex<Option<String>>,
}

impl PlanApproval for Headless {
    fn approve(&self, plan: &str) -> Approval {
        *self.plan.lock().unwrap_or_else(PoisonError::into_inner) = Some(plan.to_owned());
        Approval::Unavailable
    }
}

/// Runs a tool's `execute` on the blocking pool. `propose_plan` waits for the user inside `execute`; that wait must
/// not hold a runtime worker (on a single-thread runtime the code that answers would never run).
struct OffThread(Arc<dyn Tool>);

impl Tool for OffThread {
    fn definition(&self) -> ToolDef {
        self.0.definition()
    }

    fn execute(&self, call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let tool = Arc::clone(&self.0);
        Box::pin(async move {
            let handle = tokio::runtime::Handle::current();
            let joined = tokio::task::spawn_blocking(move || handle.block_on(tool.execute(call_id, args, ctx))).await;
            joined.map_err(|e| Error::Tool(format!("tool thread: {e}")))?
        })
    }
}

/// What [`Wiring::new`] needs from the app.
pub(crate) struct Parts {
    /// The `hooks` settings.
    pub(crate) hooks: HooksConfig,
    /// Working directory of the agent: hook commands run there, the command guard checks paths against it.
    pub(crate) cwd: PathBuf,
    /// The session id in the hook input (a fresh one for a session that is not saved).
    pub(crate) session_id: String,
    /// Plan mode at start.
    pub(crate) plan_on: bool,
    /// The command guard with the approval gate and the checkpoints (`setup::build_with` composes it).
    pub(crate) guard: Arc<dyn ToolHook>,
    /// The command guard `guard` wraps (the same hook, before the wrap): the folder the run moves to is set on it.
    pub(crate) command: Arc<spidair::guard::GuardHook>,
    /// The role-bash gate of a restricted subagent role (`None` for every other agent). It refuses in `gate` like the
    /// plan gate, so it sits right after the plan gate, in front of the approval prompt.
    pub(crate) role_gate: Option<Arc<dyn ToolHook>>,
    /// Who answers `propose_plan`: the TUI's dialog; `None` for a headless mode, which shows the plan instead.
    pub(crate) plan_approver: Option<Arc<dyn PlanApproval>>,
    /// The budget the run and the subagent tools share (see [`BudgetLink`]).
    pub(crate) link: BudgetLink,
    /// The model's prices, `None` when the model has none: turns the provider reports no cost for are priced with
    /// these, and without them they are cost-unknown (see [`known_price`]).
    pub(crate) price: Option<ModelCost>,
    /// What the auto-verify and effort-ladder hook needs from the run (see [`VerifyParts`]).
    pub(crate) verify: VerifyParts,
    /// Shows the notices on the screen (see `Links::notify`); `None` in print, line and rpc modes.
    pub(crate) screen: Option<spidair_agent::Notifier>,
}

/// The run's inputs to the verify hook: the profile and the UI decide the defaults, `settings` are the saved blocks, and
/// `session` keeps the hook's entries.
pub(crate) struct VerifyParts {
    /// The headless profile.
    pub(crate) headless: bool,
    /// A run with a UI: false for print and json modes.
    pub(crate) has_ui: bool,
    /// The `autoVerify` and `effortLadder` blocks of `settings.json` (see [`read_verify_settings`]).
    pub(crate) settings: VerifySettings,
    /// The session the run writes to, `None` for a run without one.
    pub(crate) session: Option<SharedSession>,
}

/// The `autoVerify` and `effortLadder` blocks of `settings.json` in the agent dir. A missing or unreadable file gives
/// the defaults (the profile decides).
pub(crate) fn read_verify_settings(agent_dir: &Path) -> VerifySettings {
    std::fs::read_to_string(agent_dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok())
        .map(|root| VerifySettings::from_root(&root))
        .unwrap_or_default()
}

/// The session's custom entries for the verify hook: reads the active path, appends to the session. A failed read gives
/// none and a failed append is dropped (see the hook's module docs).
struct SessionEntries(SharedSession);

impl SessionLog for SessionEntries {
    fn custom_entries(&self) -> Vec<(String, Option<Value>)> {
        // Only the types the verify hook reads (its `custom_entries` callers match these three and ignore the rest).
        let kinds = [PROMPT_ENTRY, ENABLED_ENTRY, LADDER_ENTRY];
        lock(&self.0)
            .path_named(&[], &kinds, false)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Custom(custom) => Some((custom.custom_type, custom.data)),
                _ => None,
            })
            .collect()
    }

    fn user_prompted(&self) -> bool {
        lock(&self.0)
            .path_reader()
            .any(|entry| matches!(entry, Entry::Message(m) if matches!(m.message, Message::User(_))))
    }

    fn append_custom(&self, custom_type: &str, data: Value) {
        let _ = lock(&self.0).append_custom(custom_type, Some(data));
    }
}

/// The model's prices as the budget needs them: `None` when no rate and no tier is set. Such a model has no price
/// known to us, so its cost is unknown; a model that is really free is reported the same way (see the budget's
/// notice), since the catalog does not tell the two apart.
pub(crate) fn known_price(cost: &ModelCost) -> Option<ModelCost> {
    let unset = cost.input == 0.0
        && cost.output == 0.0
        && cost.cache_read == 0.0
        && cost.cache_write == 0.0
        && cost.tiers.as_ref().is_none_or(Vec::is_empty);
    (!unset).then(|| cost.clone())
}

/// The hooks, plan mode and budget of one agent. The setup installs its parts into the agent.
#[derive(Clone)]
pub(crate) struct Wiring {
    /// Plan gate, command guard and user hooks, in that order: the agent's tool hook.
    pub(crate) tool_hook: Arc<dyn ToolHook>,
    /// User hooks, then the budget: the agent's lifecycle hooks.
    pub(crate) lifecycle: Vec<Arc<dyn LifecycleHook>>,
    /// The `propose_plan` tool.
    pub(crate) propose: Arc<dyn Tool>,
    plan: PlanMode,
    shell: Arc<ShellHooks>,
    /// The command guard of the tool hook (see [`Parts::command`]).
    command: Arc<spidair::guard::GuardHook>,
    /// The verify hook, also in the tool hook and the lifecycle hooks.
    verify: Arc<Verify>,
    headless: Arc<Headless>,
}

/// How a model that has `propose_plan` only through `use_tool` calls it, after [`PLAN_PROMPT_SECTION`].
const PROPOSE_WITH_USE_TOOL: &str = "\nCall propose_plan through use_tool: \
    {\"name\": \"propose_plan\", \"arguments\": {\"plan\": \"<the whole plan as Markdown>\"}}.";

impl Wiring {
    /// The command guard, for the user's own commands: it hides the secrets in them.
    pub(crate) fn guard(&self) -> Arc<spidair::guard::GuardHook> {
        Arc::clone(&self.command)
    }

    /// Builds the hooks, the plan mode and the budget from `parts`.
    pub(crate) fn new(parts: Parts) -> Self {
        let slot = Arc::new(OnceLock::new());
        let shell = Arc::new(ShellHooks::new(
            parts.hooks,
            parts.cwd.clone(),
            parts.session_id,
            notifier(Arc::clone(&slot), parts.screen.clone()),
        ));
        // The notifier reaches the hooks through a weak reference: the two do not keep each other alive.
        let _ = slot.set(Arc::downgrade(&shell));
        let budget = Arc::new(
            BudgetHook::new(
                parts.link.run,
                parts.link.session,
                parts.price,
                notifier(slot, parts.screen),
            )
            .with_commitments(parts.link.commitments.clone()),
        );
        // The subagent tools read the meter from here (before any run, they see the run limits unspent).
        let _ = parts.link.meter.set(Arc::clone(&budget));
        let plan = PlanMode::default();
        plan.set(parts.plan_on);
        let headless = Arc::new(Headless::default());
        let approver = parts
            .plan_approver
            .unwrap_or_else(|| Arc::clone(&headless) as Arc<dyn PlanApproval>);
        // Refusals come first (plan, then role): neither a plan refusal nor a role refusal reaches the approval prompt
        // in `guard`. The verify hook is last: its `after_batch` runs once the batch's results are in.
        let mut hooks = vec![Arc::new(PlanGate::new(plan.clone())) as Arc<dyn ToolHook>];
        hooks.extend(parts.role_gate);
        hooks.push(parts.guard);
        // The verify command passes what a bash call of this agent passes: plan mode, the role, the command guard and
        // the approvals (operator, 30 Dec 2026). The user's hook commands and the extensions see tool calls only.
        let bash_gate = Arc::new(HookChain::new(hooks.clone()));
        // The verify hook reads its entries and env here, once per run (see `VerifyInputs`).
        let command_for_redact = Arc::clone(&parts.command);
        let verify = Arc::new(Verify::new(VerifyInputs {
            headless: parts.verify.headless,
            has_ui: parts.verify.has_ui,
            settings: parts.verify.settings,
            env_command: std::env::var("SPIDAIR_VERIFY_CMD").ok(),
            env_ladder: std::env::var("SPIDAIR_EFFORT_LADDER").ok(),
            cwd: parts.cwd,
            bash_gate,
            redact: Arc::new(move |text: &str| command_for_redact.redact(text)),
            log: parts
                .verify
                .session
                .map(|s| Arc::new(SessionEntries(s)) as Arc<dyn SessionLog>),
            exec: Arc::new(Process),
        }));
        hooks.extend([
            Arc::clone(&shell) as Arc<dyn ToolHook>,
            Arc::clone(&verify) as Arc<dyn ToolHook>,
        ]);
        let tool_hook = HookChain::new(hooks);
        Self {
            command: parts.command,
            verify: Arc::clone(&verify),
            tool_hook: Arc::new(tool_hook),
            lifecycle: vec![
                Arc::clone(&shell) as Arc<dyn LifecycleHook>,
                budget as Arc<dyn LifecycleHook>,
                verify as Arc<dyn LifecycleHook>,
            ],
            propose: Arc::new(OffThread(Arc::new(ProposePlan::new(plan.clone(), approver)))),
            plan,
            shell,
            headless,
        }
    }

    /// Puts the secret guard's settings in force again (the Settings tab changed them); what is wrong with their files.
    pub(crate) fn follow_secret_guard(&self, env: &Env, cwd: &Path) -> Vec<String> {
        crate::guard_settings::follow(&self.command, env, cwd)
    }

    /// Moves the run's hooks to the workspace `cwd`: the command guard's checks, the hook commands' directory and the
    /// verify command's. Called when a session of another folder is opened in this run.
    pub(crate) fn set_cwd(&self, cwd: &Path) {
        self.command.set_cwd(cwd);
        self.shell.set_cwd(cwd);
        self.verify.set_cwd(cwd);
    }

    /// The agent's tools are chosen: auto-verify runs only in an agent that has the bash tool.
    pub(crate) fn tools_chosen(&self, tools: &[Arc<dyn Tool>]) {
        self.verify
            .offer_bash(tools.iter().any(|tool| tool.definition().name == "bash"));
    }

    /// Another session is in place: hook commands get its id, and the verify command is that session's.
    pub(crate) fn session_changed(&self, id: &str) {
        self.shell.set_session_id(id);
        self.verify.session_changed();
    }

    /// The plan mode the agent and the TUI share.
    pub(crate) fn plan_mode(&self) -> PlanMode {
        self.plan.clone()
    }

    /// `base` (the system prompt without the plan section) with the plan section while plan mode is on. The section says how
    /// the agent of `cfg` calls `propose_plan`: a model without native tool changes does not have it in its tool list, and
    /// adding it there would re-write the cached prompt from its first token.
    pub(crate) fn system_prompt(&self, base: &str, cfg: &AgentConfig) -> String {
        if !self.plan.enabled() {
            return base.to_owned();
        }
        let dispatched = cfg.lazy_tools.is_some() && !spidair_agent::declares_mid_conversation(&cfg.model);
        let how = if dispatched { PROPOSE_WITH_USE_TOOL } else { "" };
        format!("{base}\n\n{PLAN_PROMPT_SECTION}{how}")
    }

    /// Sets the agent's system prompt for the next prompt (see [`Wiring::system_prompt`]).
    pub(crate) fn prompt_starts(&self, agent: &Agent, base: &str) {
        agent.set_system_prompt(self.system_prompt(base, &agent.config()));
    }

    /// The plan the last `propose_plan` handed over to a headless approver, if any (taken: shown once).
    pub(crate) fn take_plan(&self) -> Option<String> {
        self.headless.plan.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Runs the `SessionStart` hooks.
    pub(crate) fn session_start(&self) {
        self.shell.fire_session_start();
    }

    /// Runs the `SessionEnd` hooks.
    pub(crate) fn session_end(&self) {
        self.shell.session_end();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};

    use serde_json::json;
    use spidair_types::{ToolContext, ToolOutput, ToolUpdates};

    use super::*;

    /// Answers a plan only when its channel is sent to: a blocking approver, as the TUI's is.
    struct Blocking(Mutex<Receiver<()>>);

    impl PlanApproval for Blocking {
        fn approve(&self, _plan: &str) -> Approval {
            let _ = self.0.lock().unwrap_or_else(PoisonError::into_inner).recv();
            Approval::Approved
        }
    }

    #[test]
    fn a_blocking_approval_does_not_hold_a_single_thread_runtime() {
        let (answer, wait) = channel();
        let mode = PlanMode::default();
        mode.set(true);
        let tool = OffThread(Arc::new(ProposePlan::new(
            mode.clone(),
            Arc::new(Blocking(Mutex::new(wait))),
        )));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (updates, _rx) = ToolUpdates::channel();
        let ctx = ToolContext {
            cwd: PathBuf::from("."),
            cancel: spidair_types::CancelToken::new(),
            updates,
        };
        // The UI stand-in is a task on the same runtime: it answers only if the approval does not block it.
        let outcome = runtime.block_on(async {
            let call = tool.execute("call".into(), json!({"plan": "1. edit"}), ctx);
            let ui = async {
                tokio::task::yield_now().await;
                let _ = answer.send(());
            };
            let (outcome, ()) = tokio::join!(call, ui);
            outcome
        });
        let Ok(ToolOutcome::Done(out)) = outcome else {
            panic!("propose_plan did not finish");
        };
        assert_eq!(out, ToolOutput::text("Plan approved; plan mode is off. Proceed."));
        assert!(!mode.enabled());
    }

    /// A link with no limits: the tests that do not look at the budget.
    fn no_budget() -> BudgetLink {
        BudgetLink::new(
            &BudgetSettings::default(),
            &BudgetFlags::default(),
            &Env::fixed(std::iter::empty::<(&str, &str)>()),
        )
        .unwrap()
    }

    /// Verify inputs of a run with no session and no settings: the profile decides.
    fn no_verify() -> VerifyParts {
        VerifyParts {
            headless: false,
            has_ui: true,
            settings: VerifySettings::default(),
            session: None,
        }
    }

    /// Whether a hook runs under `sh` (unix, and Git Bash on Windows when it is installed) and not under `cmd /C`:
    /// the same choice `spidair_hooks` makes in `platform::shell` (Git for Windows' `bash.exe` in a default install
    /// directory).
    fn hook_shell_is_sh() -> bool {
        if !cfg!(windows) {
            return true;
        }
        ["ProgramFiles", "ProgramFiles(x86)"]
            .iter()
            .filter_map(std::env::var_os)
            .any(|dir| PathBuf::from(dir).join("Git").join("bin").join("bash.exe").is_file())
    }

    /// The Settings tab saves the guard's mode and calls this: the run's own command guard obeys the file as it is now, and what
    /// is wrong with it comes back to be shown.
    #[test]
    fn the_runs_guard_follows_the_settings_file_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".config/spidair/user-settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let env = Env::fixed([
            ("HOME", dir.path().display().to_string()),
            ("SPIDAIR_CONFIG", dir.path().join("none.json").display().to_string()),
        ]);
        let command = spidair::guard::guard_hook(dir.path());
        let wiring = Wiring::new(Parts {
            screen: None,
            hooks: HooksConfig::default(),
            cwd: dir.path().to_path_buf(),
            session_id: "s".into(),
            plan_on: false,
            guard: command.clone(),
            command,
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: no_verify(),
        });
        let reads_a_secret = || {
            let args = json!({"command": "cat .env"});
            wiring.tool_hook.before("bash", &args).is_ok()
        };
        assert!(!reads_a_secret(), "block is the default");
        std::fs::write(&file, r#"{"secret-guard": {"mode": "redact"}}"#).unwrap();
        assert_eq!(wiring.follow_secret_guard(&env, dir.path()), Vec::<String>::new());
        assert!(reads_a_secret(), "redact lets it run");
        std::fs::write(&file, "{ broken").unwrap();
        let problems = wiring.follow_secret_guard(&env, dir.path());
        assert!(
            problems.len() == 1 && problems[0].contains("user-settings.json"),
            "{problems:?}"
        );
        assert!(!reads_a_secret(), "a broken file blocks again");
    }

    #[test]
    fn the_notifier_reaches_hooks_and_recursion_stops_at_one_level() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("seen.txt");
        // The Notification hook copies its input to `seen.txt` and fails (exit 1) on every call. The notice that failure
        // causes goes to the hook once, as a second input; the failure of that second call is only shown, so the hook
        // runs exactly twice. The file name is relative to the hook's cwd (the test dir), which both shells read.
        //
        // The shell is `spidair_hooks`' choice (`platform::shell`): Git Bash on Windows when it is installed, `cmd /C`
        // otherwise. `sh` copies the payload whether or not its last line ends in a newline; the `cmd` path always
        // gets that newline (see `platform::stdin_bytes`), so `more` copies it in full.
        let cmd = if hook_shell_is_sh() {
            "cat >> seen.txt; echo >> seen.txt; exit 1"
        } else {
            "more >> seen.txt & exit /b 1"
        };
        let hooks: HooksConfig =
            serde_json::from_value(json!({"Notification": [{"hooks": [{"command": cmd}]}]})).unwrap();
        let wiring = Wiring::new(Parts {
            screen: None,
            hooks,
            cwd: dir.path().to_path_buf(),
            session_id: "s".into(),
            plan_on: false,
            guard: spidair::guard::guard_hook(dir.path()),
            command: spidair::guard::guard_hook(dir.path()),
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: no_verify(),
        });
        wiring.shell.fire_notification("hello");
        let text = std::fs::read_to_string(&seen).unwrap_or_default();
        assert_eq!(text.lines().filter(|line| !line.trim().is_empty()).count(), 2, "{text}");
        assert!(text.contains("hello") && text.contains("hook Notification"), "{text}");
    }

    #[test]
    fn budget_line_names_only_the_limits_that_are_set() {
        let spent = Meter::default();
        assert_eq!(budget_line(&Limits::NONE, &spent), None);
        let turns = Limits {
            max_turns: Some(10),
            ..Limits::NONE
        };
        assert_eq!(budget_line(&turns, &spent).as_deref(), Some("turns 0/10"));
        let all = Limits {
            max_turns: Some(10),
            max_tokens: Some(50_000),
            max_cost_usd: Some(0.25),
        };
        assert_eq!(
            budget_line(&all, &spent).as_deref(),
            Some("turns 0/10 · tokens 0/50000 · cost $0.00/$0.25")
        );
    }

    #[test]
    fn a_model_without_prices_has_no_known_price() {
        assert!(known_price(&ModelCost::default()).is_none());
        let priced = ModelCost {
            output: 15.0,
            ..ModelCost::default()
        };
        assert_eq!(known_price(&priced), Some(priced.clone()));
    }

    #[test]
    fn verify_settings_are_read_from_the_agent_dir_settings() {
        let dir = tempfile::tempdir().unwrap();
        // No file: the defaults (the profile decides).
        assert_eq!(read_verify_settings(dir.path()), VerifySettings::default());
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"autoVerify": {"enabled": false, "command": "pytest -q"}, "effortLadder": {"headlessDefault": true}, "planMode": true}"#,
        )
        .unwrap();
        let read = read_verify_settings(dir.path());
        assert_eq!(read.auto_verify, Some(false));
        assert_eq!(read.command.as_deref(), Some("pytest -q"));
        assert_eq!(read.ladder, None);
        assert!(read.ladder_headless_default);
        // A broken file gives the defaults and does not stop the run.
        std::fs::write(dir.path().join("settings.json"), "{not json").unwrap();
        assert_eq!(read_verify_settings(dir.path()), VerifySettings::default());
    }

    /// A provider nobody asks.
    struct Silent;

    impl spidair_types::Provider for Silent {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }

    #[test]
    fn the_verify_redaction_reads_the_current_folders_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let parts = |cwd: &Path| Parts {
            screen: None,
            hooks: HooksConfig::default(),
            cwd: cwd.to_path_buf(),
            session_id: "s".into(),
            plan_on: false,
            guard: spidair::guard::guard_hook(cwd),
            command: spidair::guard::guard_hook(cwd),
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: no_verify(),
        };
        let wiring = Wiring::new(parts(dir.path()));
        std::fs::write(dir.path().join(".env"), "DB_PASSWORD=plainwordsecret\n").unwrap();
        let redacted = wiring.verify.redact("settings: plainwordsecret");
        assert!(!redacted.contains("plainwordsecret"), "{redacted}");
        assert!(
            redacted.starts_with("settings: "),
            "the rest of the output stays: {redacted}"
        );
        let guard = spidair::guard::guard_hook(dir.path()).redact("settings: plainwordsecret");
        assert!(guard.starts_with("settings: "), "{guard}");
        wiring.set_cwd(other.path());
        std::fs::write(other.path().join(".env"), "DB_PASSWORD=otherplainsecret\n").unwrap();
        let redacted = wiring.verify.redact("settings: otherplainsecret");
        assert!(!redacted.contains("otherplainsecret"), "{redacted}");
    }

    /// Another session is in place: hook commands hear its id, and the verify command is read from its first prompt.
    #[cfg(unix)]
    #[test]
    fn a_session_change_reaches_the_hook_commands_and_the_verify_command() {
        let dir = tempfile::tempdir().unwrap();
        let seen = dir.path().join("hook-input.json");
        let command = format!("cat > '{}'", seen.display());
        let hooks = json!({"UserPromptSubmit": [{"hooks": [{"type": "command", "command": command}]}]});
        let open = || spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        let shared: SharedSession = Arc::new(Mutex::new(open()));
        let wiring = Wiring::new(Parts {
            screen: None,
            hooks: serde_json::from_value(hooks).unwrap(),
            cwd: dir.path().to_path_buf(),
            session_id: "first".into(),
            plan_on: false,
            guard: spidair::guard::guard_hook(dir.path()),
            command: spidair::guard::guard_hook(dir.path()),
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: VerifyParts {
                session: Some(Arc::clone(&shared)),
                ..no_verify()
            },
        });
        let prompt = |text: &str| {
            for hook in &wiring.lifecycle {
                hook.prompt_submit(text).unwrap();
            }
        };
        let named = || {
            let entries = lock(&shared).path_named(&[], &[PROMPT_ENTRY], false).unwrap();
            entries.iter().filter(|e| matches!(e, Entry::Custom(_))).count()
        };
        prompt("Check with `pytest -q`");
        assert_eq!(named(), 1);
        *lock(&shared) = open();
        wiring.session_changed("second");
        prompt("Check with `cargo test`");
        assert_eq!(named(), 1, "the new session's first prompt names its command");
        let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
        assert_eq!(input["session_id"], "second");
    }

    #[test]
    fn plan_section_follows_plan_mode() {
        let dir = tempfile::tempdir().unwrap();
        let parts = || Parts {
            screen: None,
            hooks: HooksConfig::default(),
            cwd: dir.path().to_path_buf(),
            session_id: "s".into(),
            plan_on: true,
            guard: spidair::guard::guard_hook(dir.path()),
            command: spidair::guard::guard_hook(dir.path()),
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: no_verify(),
        };
        let on = Wiring::new(parts());
        let mut cfg = AgentConfig::new(Arc::new(Silent), spidair_types::Model::default());
        let listed = on.system_prompt("base", &cfg);
        assert!(listed.starts_with("base\n\nPlan mode is on"));
        assert!(
            !listed.contains("use_tool"),
            "without a registry the tool is in the list"
        );
        let off = Wiring::new(Parts {
            plan_on: false,
            ..parts()
        });
        assert_eq!(off.system_prompt("base", &cfg), "base");
        // The section told a model to call a tool that was not in its list, and the call failed.
        cfg.lazy_tools = Some(spidair_lazy::Registry::new(Vec::new(), Vec::new(), None));
        let dispatched = on.system_prompt("base", &cfg);
        assert!(
            dispatched.contains(r#"use_tool: {"name": "propose_plan", "arguments": {"plan": "#),
            "{dispatched}"
        );
        cfg.model.api = "anthropic-messages".into();
        cfg.model.compat = Some(json!({"supportsMidConvoSystemMessages": true, "supportsMidConvoToolChanges": true}));
        assert_eq!(on.system_prompt("base", &cfg), listed, "a native model has it declared");
    }

    /// Answers every approval question with `answer` and counts them.
    struct Questions {
        answer: spidair_approve::Answer,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl AskBridge for Questions {
        fn ask(&self, _req: spidair_approve::AskRequest) -> BoxFuture<'_, spidair_approve::Answer> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let answer = self.answer;
            Box::pin(async move { answer })
        }
    }

    /// What auto-verify appended to one successful edit in a run with verify on in `settings.json`, the given plan
    /// mode, approval mode and approval answer, and whether the agent has bash. The verify command is `cargo test` in an
    /// empty folder: it fails at once, and its block names it.
    fn verify_block(
        plan_on: bool,
        mode: spidair_approve::Mode,
        answer: Option<spidair_approve::Answer>,
        bash: bool,
    ) -> (String, usize) {
        let dir = tempfile::tempdir().unwrap();
        let bridge = answer.map(|answer| {
            Arc::new(Questions {
                answer,
                asked: std::sync::atomic::AtomicUsize::new(0),
            })
        });
        let approver = Arc::new(spidair_approve::Approver::new(dir.path(), mode));
        let guard = spidair::guard::composed_hook(
            dir.path(),
            false,
            approver,
            bridge.clone().map(|b| b as Arc<dyn AskBridge>),
            None,
            Vec::new(),
        );
        let wiring = Wiring::new(Parts {
            screen: None,
            hooks: HooksConfig::default(),
            cwd: dir.path().to_path_buf(),
            session_id: "s".into(),
            plan_on,
            guard: Arc::clone(&guard) as Arc<dyn ToolHook>,
            command: guard,
            role_gate: None,
            plan_approver: None,
            link: no_budget(),
            price: None,
            verify: VerifyParts {
                headless: true,
                has_ui: false,
                settings: VerifySettings {
                    auto_verify: Some(true),
                    command: Some("cargo test".into()),
                    ..VerifySettings::default()
                },
                session: None,
            },
        });
        let tools: Vec<Arc<dyn Tool>> = crate::setup::tools()
            .into_iter()
            .filter(|tool| bash || tool.definition().name != "bash")
            .collect();
        wiring.tools_chosen(&tools);
        let calls = [spidair_types::ToolCall::new(
            "c",
            "edit",
            json!({"path": "lib.rs", "edits": []}),
        )];
        let mut outs = [ToolOutput::text("edited")];
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancel = spidair_types::CancelToken::new();
        runtime.block_on(wiring.tool_hook.after_batch(&calls, &mut outs, &cancel));
        let text: Vec<&str> = outs[0].content.iter().filter_map(|b| b.as_text()).collect();
        let asked = bridge.map_or(0, |b| b.asked.load(std::sync::atomic::Ordering::SeqCst));
        (text.join("\n"), asked)
    }

    #[test]
    fn auto_verify_passes_the_same_gate_as_a_bash_call_of_the_agent() {
        use spidair_approve::{Answer, Mode};
        let ran = |(text, _): &(String, usize)| text.contains("[auto-verify] cargo test");
        // Yolo with bash: it runs (the control case).
        assert!(ran(&verify_block(false, Mode::Yolo, None, true)));
        // Write mode asks before a command that changes things: a no means no run, a yes runs it.
        let declined = verify_block(false, Mode::Write, Some(Answer::Deny), true);
        assert_eq!((ran(&declined), declined.1), (false, 1), "{declined:?}");
        let allowed = verify_block(false, Mode::Write, Some(Answer::AllowOnce), true);
        assert_eq!((ran(&allowed), allowed.1), (true, 1), "{allowed:?}");
        // Write mode with nobody to ask (print, rpc without a dialog): refused.
        assert!(!ran(&verify_block(false, Mode::Write, None, true)));
        // Plan mode refuses it, and an agent without bash never runs it.
        assert!(!ran(&verify_block(true, Mode::Yolo, None, true)));
        assert!(!ran(&verify_block(false, Mode::Yolo, None, false)));
    }
}
