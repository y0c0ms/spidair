//! The subagent tools of this process, offered in every mode: `subagent` below the depth limit (a process at the limit
//! cannot spawn) and `contact_supervisor` in any child. The settings are the `subagents` namespace of the config file
//! that `discovery::locate` finds (`SPIDAIR_CONFIG`, else `config/spidair.config.json` above the binary), else the user
//! file `~/.config/spidair/config.json`; the agent definitions come from the agent dirs, the scan dirs of
//! `settings.json`, and the project dir.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use spidair::config::{AgentDir, Config, Env, PROFILE_VAR};
use spidair::mcp_tools;
use spidair::tools::web_tools;
use spidair_agent::{Agent, JOB_TOOL_NAME};
use spidair_approve::{Approver, AskBridge, AskRequest};
use spidair_mcp::Allow;
use spidair_mcp::broker::{self, BrokerHandle};
use spidair_mcp::bundle::McpBundle;
use spidair_session::RunRef;
use spidair_subagents::AgentDef;
use spidair_subagents::agents;
use spidair_subagents::discovery;
use spidair_subagents::model::{Report, RunStatus};
use spidair_subagents::runner::{self, ChildHook, ChildSetup, InboxSink, Runner};
use spidair_subagents::settings::{DEPTH_ENV, LIMIT_ENV, MCP_BROKER_ENV, Settings, depth_of};
use spidair_subagents::tool::{ContactSupervisorTool, ModelApproval, ModelReader, Remaining, SubagentTool};
use spidair_subagents::tree::Registry;
use spidair_tui::app::UiRequest;
use spidair_types::ids::now_ms;
use spidair_types::settings_file::{self, FileKind};
use spidair_types::{BoxFuture, CustomMessage, Extra, Message, Tool, ToolOutput, UserContent};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::app::{CONTACT_SUPERVISOR_TOOL, SUBAGENT_TOOL, tools};
use crate::approve::INHERITED_MODE_ENV;
use crate::compact_host::{SharedSession, lock};
use crate::interactive::inbox_host::send_snapshot;
use crate::prompt;
use crate::skills::config_path;
use crate::wiring::BudgetLink;

/// The `subagents` namespace of the spidair config file (`discovery::locate`: `SPIDAIR_CONFIG`, else the repo's
/// `config/spidair.config.json` above the binary, else the user file `~/.config/spidair/config.json`, see
/// [`config_path`]: a bare binary outside the checkout still finds the user's settings). Unset, unreadable, invalid or
/// not an object: the defaults (flat mode, depth limit 1). A searched file (not `SPIDAIR_CONFIG`) is named on stderr.
pub(crate) fn subagent_settings(env: &Env, exe: Option<&Path>) -> Settings {
    let (settings, searched) = subagent_settings_found(env, exe);
    if let Some(path) = searched {
        crate::ext_host::log_line(&format!("subagent settings from {}", path.display()));
    }
    settings
}

/// [`subagent_settings`] without the stderr notice: also returns the searched file, when the settings came from it.
pub(crate) fn subagent_settings_found(env: &Env, exe: Option<&Path>) -> (Settings, Option<PathBuf>) {
    let (settings, searched) = config_settings_found(env, exe);
    (settings.with_inherited_limit(env.get(LIMIT_ENV).as_deref()), searched)
}

/// The spawn depth of this process: `SPIDAIR_SUBAGENT_DEPTH` in `env`, 0 when unset or bad (see `settings::depth_of`).
pub(crate) fn spawn_depth(env: &Env) -> u32 {
    depth_of(env.get(DEPTH_ENV).as_deref())
}

/// [`subagent_settings_found`] from the config files alone, before the limit a parent passed down (`LIMIT_ENV`).
fn config_settings_found(env: &Env, exe: Option<&Path>) -> (Settings, Option<PathBuf>) {
    // A file named by hand is the whole answer.
    if let Some(named) = env.get("SPIDAIR_CONFIG") {
        return discovery::settings_found(Some(&named), exe);
    }
    let file = discovery::locate(None, exe).unwrap_or_else(|| config_path(env));
    let settings = with_own_keys(discovery::namespace(&file), own_namespace(env));
    let searched = (settings != Settings::default()).then_some(file);
    (settings, searched)
}

/// The `subagents` namespace of the agent dir's `settings.json`, the user's own file.
fn own_namespace(env: &Env) -> Option<serde_json::Value> {
    let dir = AgentDir::locate_in(env).ok()?;
    discovery::namespace(&dir.path().join("settings.json"))
}

/// The settings of the config file's namespace with the keys of the user's `settings.json` over it (#63: a key set
/// there had no effect). `defaultModel` is the config file's when it has one: the `/model` panel writes it there.
fn with_own_keys(config: Option<serde_json::Value>, own: Option<serde_json::Value>) -> Settings {
    let object = |value: Option<serde_json::Value>| match value {
        Some(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let (mut merged, mut own) = (object(config), object(own));
    if merged.contains_key("defaultModel") {
        own.remove("defaultModel");
    }
    merged.extend(own);
    if merged.is_empty() {
        return Settings::default();
    }
    Settings::from_json(&serde_json::Value::Object(merged))
}

/// The spidair config file the subagent settings come from and the `/model` panel's subagent list writes:
/// `SPIDAIR_CONFIG`, else the checkout's `config/spidair.config.json` found above the binary, else the user file.
pub(crate) fn config_file(env: &Env, exe: Option<&Path>) -> PathBuf {
    if let Some(path) = env.get("SPIDAIR_CONFIG") {
        return PathBuf::from(path);
    }
    discovery::locate(None, exe).unwrap_or_else(|| config_path(env))
}

/// Sets `subagents.defaultModel` in the config file at `path`, keeping every other key. A missing file (and its
/// directory) is created. The runner reads the key for a child whose call and agent name no model; a session that is
/// already running keeps the tools it was built with, so it takes effect at the next one.
pub(crate) fn save_default_model(path: &Path, model: &str) -> Result<(), String> {
    settings_file::change_object(path, FileKind::Settings, |root| {
        settings_file::set_path(root, &["subagents", "defaultModel"], serde_json::Value::from(model));
        Ok(())
    })
}

/// The tool names a child can be given with `--tools`: the built-in ones, the web tools this agent dir enables, `todo`,
/// `ask_user_question`, and `job`, `subagent` and `contact_supervisor`. It is the set `select_tools` accepts, so an
/// agent file that names a web tool keeps it instead of losing it to a warning.
fn engine_tool_names(config: &Config, env: &Env) -> Vec<String> {
    let web = web_tools(config.dir().path(), |k| env.get(k));
    let mut names: Vec<String> = tools().iter().chain(&web).map(|t| t.definition().name).collect();
    names.extend(
        [
            spidair_todo::TOOL_NAME,
            spidair_ask::TOOL_NAME,
            JOB_TOOL_NAME,
            SUBAGENT_TOOL,
            CONTACT_SUPERVISOR_TOOL,
        ]
        .map(str::to_owned),
    );
    names
}

/// The runner of this process at spawn depth `depth`, with the agent definitions it can see, and the problems of those
/// definitions (a file that failed to load, a tool name that was dropped). The caller says where the problems go:
/// stderr in print, line and rpc mode (rpc's stdout is the protocol), the screen and the log in interactive mode.
/// Its runs go under `<agent dir>/subagents/runs`; each child gets a broker over `bundles` and this process's approval
/// mode. Its children are this binary in rpc mode.
pub(crate) fn subagent_runner(
    config: &Config,
    env: &Env,
    cwd: &Path,
    settings: Settings,
    depth: u32,
    child: ChildHook,
) -> (Arc<Runner>, Vec<String>) {
    let agent_dir = config.dir().path();
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).map(PathBuf::from);
    let names = engine_tool_names(config, env);
    let available: Vec<&str> = names.iter().map(String::as_str).collect();
    let trusted = crate::interactive::is_trusted(agent_dir, cwd);
    let (mut defs, problems) = agents::discover_for(home.as_deref(), cwd, agent_dir, &available, trusted);
    // `todo` is declared on every request of a run (setup's ALWAYS_TOOLS), so a child gets it too; `usage` (the
    // provider quota report) rides along so a child can plan around quota resets as the parent does.
    agents::with_always(&mut defs, &[spidair_todo::TOOL_NAME, crate::usage_tool::TOOL_NAME]);
    // A child with `bash` needs `job` to wait for a command that moved to the background.
    agents::with_job_for_bash(&mut defs);
    let runs = runner::runs_dir(agent_dir);
    (
        Runner::new(
            settings,
            defs,
            runs,
            cwd.to_path_buf(),
            depth,
            Some(with_profile(child, config.profile())),
        ),
        problems,
    )
}

/// `child`, with the parent's resolved profile in each child's environment (Node's `childEnv.SPIDAIR_PROFILE`). Without it
/// a child would resolve `auto` again: an rpc child has a piped stdin, so it would turn headless.
fn with_profile(child: ChildHook, profile: Option<String>) -> ChildHook {
    let Some(profile) = profile else {
        return child;
    };
    Arc::new(move |agent: &AgentDef| -> BoxFuture<'static, ChildSetup> {
        let setup = child(agent);
        let profile = profile.clone();
        Box::pin(async move {
            let mut setup = setup.await;
            setup.env.push((PROFILE_VAR.to_owned(), profile));
            setup
        })
    })
}

/// The problems of the agent definitions, one stderr line each (the modes whose stdout is not the terminal's).
#[expect(
    clippy::print_stderr,
    reason = "startup of the print, line and rpc modes, before any screen: their notices go to stderr"
)]
pub(crate) fn print_problems(problems: &[String]) {
    for p in on_screen(problems) {
        eprintln!("spidair: {p}");
    }
}

/// The problems worth showing at every start: all but a tool an agent file names that the engine has not ported yet
/// (`reuse_scout` in the shipped lead, manager and worker files). Those are known and the same each time, so they go
/// to `spidair.log` only; a broken agent file still shows.
pub(crate) fn on_screen(problems: &[String]) -> impl Iterator<Item = &String> {
    problems
        .iter()
        .filter(|p| !p.ends_with("is not in the Rust engine; dropped"))
}

/// Appends the problems to the agent dir's `spidair.log`: the interactive start shows them on the screen and keeps
/// them here, since the terminal is the UI's from the alternate screen on.
pub(crate) fn append_log(agent_dir: &Path, lines: &[String]) {
    for line in lines {
        spidair_types::append_log_line(&agent_dir.join("spidair.log"), &format!("spidair: {line}")).ok();
    }
}

/// The MCP and subagent tools of this process: its MCP tools by its environment (see `mcp_tools::setup`), then the
/// subagent tools at its spawn depth. The bundles it owns are shared with the brokers of its children. Each child of
/// this process starts in the mode `approver` has when the child is spawned (`None`: the child starts in its own mode).
/// `budget` is this process's run's budget: each child is allocated from what it has left (see `SubagentTool::with_budget`).
/// `bridge` is the question this process asks the operator with (`approve::bridge`): an unmarked model is put to it, and
/// without one such a model is refused. Each spawn's model is checked against the model files read again then (see
/// [`model_reader`]).
pub(crate) async fn tools_for_approver(
    config: &Arc<Config>,
    env: &Env,
    cwd: &Path,
    approver: Option<&Arc<Approver>>,
    budget: &BudgetLink,
    bridge: Option<Arc<dyn AskBridge>>,
) -> (Vec<Arc<dyn Tool>>, Option<Arc<Runner>>) {
    // The headless profile has subagents and MCP forced off: no runner is built and no server starts.
    if prompt::is_headless(config.profile().as_deref()) {
        return (Vec::new(), None);
    }
    let mcp = mcp_tools::setup(env, config.dir().path()).await;
    let (mut tools, runner) = subagent_tools(config, env, cwd, mcp.bundles, approver, bridge, budget);
    tools.extend(mcp.tools);
    (tools, runner)
}

/// Stores the session's stored swarm mode in the runner's Leads flag, as the TUI does at start (`interactive.rs`): a
/// print or rpc top that opens a Leads session starts its children at the Leads depth. No session or no runner: nothing.
pub(crate) fn apply_session_swarm_mode(runner: Option<&Arc<Runner>>, session: Option<&SharedSession>) {
    let (Some(runner), Some(session)) = (runner, session) else {
        return;
    };
    runner.swarm_leads().store(lock(session).leads_mode(), Ordering::SeqCst);
}

/// Makes the runs this process starts belong to `session`: their results are delivered to that session's conversation and
/// to no other (see `Registry::set_session`), and what they report (questions, milestones) goes to its inbox (see
/// `inbox_sink`). No session: the runs belong to none, and report nowhere.
pub(crate) fn set_runs_session(
    runner: Option<&Arc<Runner>>,
    session: Option<&SharedSession>,
    ui: Option<&UnboundedSender<UiRequest>>,
) {
    let Some(runner) = runner else {
        return;
    };
    let id = session.map(|s| lock(s).id().to_owned());
    runner.set_session(id.as_deref());
    runner.set_inbox(session.map(|s| inbox_sink(s, ui.cloned())));
}

/// Whether a subagent run is queued or working. One that waits for its supervisor or was interrupted goes on only when
/// someone acts.
pub(crate) fn runs_working(runs: &Registry) -> bool {
    runs.snapshot()
        .iter()
        .any(|run| matches!(run.status, RunStatus::Queued | RunStatus::Running))
}

/// The sink that records what a run reports in `session`'s inbox: a question (answering it replies to the run) or a
/// milestone, each with its run and agent. A failed write detaches the session, which the host reports once. A recorded
/// report sends the UI the next inbox snapshot (`ui`), since the UI refreshes its inbox only at the parent's own events.
fn inbox_sink(session: &SharedSession, ui: Option<UnboundedSender<UiRequest>>) -> InboxSink {
    let session = Arc::clone(session);
    Arc::new(move |run: &str, agent: &str, report: &Report| {
        let run = RunRef {
            id: run.to_owned(),
            agent: agent.to_owned(),
        };
        let recorded = match report {
            Report::Question {
                text,
                options,
                default,
                recommended,
            } => lock(&session).record_run_question(
                run,
                text.clone(),
                options.clone(),
                default.clone(),
                recommended.clone(),
            ),
            Report::Progress { text, track } => lock(&session).record_run_progress(run, text.clone(), track.clone()),
        };
        if recorded.is_ok()
            && let Some(ui) = &ui
        {
            send_snapshot(Some(&session), ui);
        }
    })
}

/// Serves `session` from its start: its Leads flag is the runner's (see `apply_session_swarm_mode`), the runs it launches
/// are its own (see `set_runs_session`), and the registry is told each job whose result reaches its conversation. What the
/// session is still owed is delivered later (see [`deliver_owed_runs`]).
pub(crate) fn serve_session(
    runner: Option<&Arc<Runner>>,
    session: Option<&SharedSession>,
    agent: &Agent,
    ui: Option<&UnboundedSender<UiRequest>>,
) {
    let Some(runner) = runner else {
        return;
    };
    apply_session_swarm_mode(Some(runner), session);
    set_runs_session(Some(runner), session, ui);
    let registry = Arc::clone(runner.registry());
    agent.set_job_delivered(Some(Arc::new(move |job_id: &str| registry.mark_delivered(job_id))));
}

/// Delivers to the agent, as their `job_result` messages, the results of `session`'s runs that finished and were never
/// delivered: an earlier engine process ended first. The first one starts a run of the idle agent at once, so whoever saves
/// and shows the agent's events must be subscribed before this. A run that started unheard reached the model and neither the
/// file nor the screen, and the session could not be compacted from then on.
pub(crate) fn deliver_owed_runs(runner: Option<&Arc<Runner>>, session: Option<&SharedSession>, agent: &Agent) {
    for result in owed_runs(runner, session) {
        agent.deliver(result);
    }
}

/// The results [`deliver_owed_runs`] delivers, as their messages. Each is given out once.
pub(crate) fn owed_runs(runner: Option<&Arc<Runner>>, session: Option<&SharedSession>) -> Vec<Message> {
    let (Some(runner), Some(session)) = (runner, session) else {
        return Vec::new();
    };
    let id = lock(session).id().to_owned();
    let owed = runner.registry().undelivered(&id);
    owed.iter()
        .map(|(node, result)| spidair_agent::recovered_result(&node.id, SUBAGENT_TOOL, result))
        .collect()
}

/// The models a spawn's model is checked against: the model files read again at each check (`Config::reread_models`, no
/// network), so a mark changed by hand, or by `/model`, after this process started is what the next spawn sees.
pub(crate) fn model_reader(config: &Arc<Config>) -> ModelReader {
    let config = Arc::clone(config);
    Arc::new(move || config.reread_models().map_err(|e| e.to_string()))
}

/// `customType` of the notice that says which runs were revived by themselves.
const RESUMED_TYPE: &str = "subagent_resume";

/// Brings the end of revived run `id` to `session` (see [`resume_runs`]).
async fn deliver_resumed(
    id: String,
    end: oneshot::Receiver<ToolOutput>,
    agent: Agent,
    session: String,
    held: impl Fn(&Agent) -> bool + Send + 'static,
) {
    let Ok(out) = end.await else { return };
    let result = spidair_agent::recovered_result(&id, SUBAGENT_TOOL, &out);
    if held(&agent) {
        agent.notice(result);
    } else {
        agent.deliver_to(Some(session), result);
    }
}

/// Revives the runs of `session` that were working when their process ended (a restart, a closed terminal, a power cut)
/// and tells the agent in one notice; each result comes to the session when the run ends. `held` says that a result must
/// not start a run now (the operator has not yet accepted what the resumed session's first request costs): it then goes
/// with the next message.
pub(crate) async fn resume_runs(
    tool: &SubagentTool,
    session: Option<&SharedSession>,
    agent: &Agent,
    held: impl Fn(&Agent) -> bool + Clone + Send + 'static,
) {
    let Some(session) = session.map(|s| lock(s).id().to_owned()) else {
        return;
    };
    let resumed = tool.resume_interrupted().await;
    if resumed.is_empty() {
        return;
    }
    let (mut going, mut failed) = (Vec::new(), Vec::new());
    for run in resumed {
        match run.outcome {
            Ok(end) => {
                going.push(format!("{} ({})", run.id, run.agent));
                let (agent, session, held) = (agent.clone(), session.clone(), held.clone());
                tokio::spawn(deliver_resumed(run.id, end, agent, session, held));
            }
            Err(why) => failed.push(format!("{} ({}): {why}", run.id, run.agent)),
        }
    }
    let mut text = String::from("The spidair engine ended while subagent runs were working.");
    if !going.is_empty() {
        text = format!(
            "{text} Resumed from their sessions, their results arrive by themselves (do not reply to them): {}.",
            going.join(", ")
        );
    }
    if !failed.is_empty() {
        text = format!("{text} NOT resumed: {}.", failed.join("; "));
    }
    agent.tell(Message::Custom(CustomMessage {
        custom_type: RESUMED_TYPE.to_owned(),
        content: UserContent::Text(text),
        display: true,
        details: None,
        extra: Extra::default(),
        timestamp: now_ms(),
    }));
}

/// [`resume_runs`] for a process whose runs are narrowed by its own budget (rpc), with nothing held back.
pub(crate) async fn resume_owned_runs(
    runner: Option<&Arc<Runner>>,
    config: &Arc<Config>,
    remaining: Remaining,
    session: Option<&SharedSession>,
    agent: &Agent,
) {
    let Some(runner) = runner else {
        return;
    };
    let tool = SubagentTool::with_budget(Arc::clone(runner), remaining).with_model_reader(model_reader(config));
    resume_runs(&tool, session, agent, |_| false).await;
}

/// The subagent tools this process offers at spawn depth `depth`, and the runner they use (`None` when no `subagent` is
/// offered). The runner (and its agent definitions) is built only when `subagent` is. Its runs go under
/// `<agent dir>/subagents/runs`. Each child gets a broker over `bundles`.
#[expect(
    clippy::too_many_arguments,
    reason = "the subagent tools' parts: the config and the process's folder, the MCP bundles, the approver and its question, the budget"
)]
fn subagent_tools(
    config: &Arc<Config>,
    env: &Env,
    cwd: &Path,
    bundles: Vec<McpBundle>,
    approver: Option<&Arc<Approver>>,
    bridge: Option<Arc<dyn AskBridge>>,
    budget: &BudgetLink,
) -> (Vec<Arc<dyn Tool>>, Option<Arc<Runner>>) {
    let settings = subagent_settings(env, std::env::current_exe().ok().as_deref());
    let depth = spawn_depth(env);
    spidair_subagents::prune::prune_at_depth(cwd, depth, settings.worktree_retain_days);
    let (subagent, supervisor) = settings.offered(depth);
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    let mut offered_runner = None;
    if subagent {
        let (runner, problems) = subagent_runner(
            config,
            env,
            cwd,
            settings,
            depth,
            child_hook(bundles, approver.cloned()),
        );
        runner.track_commitments(&budget.commitments());
        print_problems(&problems);
        // The state of the runs this session started (Node's `swarm_status`). A child (a lead, a worker) does not get
        // it, as Node's subagents-tree skips children (`PI_SUBAGENT_CHILD`).
        if depth == 0 {
            tools.push(Arc::new(spidair_subagents::swarm_status::SwarmStatusTool::new(
                Arc::clone(runner.registry()),
            )));
        }
        offered_runner = Some(Arc::clone(&runner));
        let mut subagent_tool =
            SubagentTool::with_budget(runner, budget.remaining()).with_model_reader(model_reader(config));
        if let Some(approver) = approver {
            subagent_tool = subagent_tool.with_model_approval(model_approval(approver, bridge));
        }
        tools.push(Arc::new(subagent_tool));
    }
    if supervisor {
        tools.push(Arc::new(ContactSupervisorTool));
    }
    (tools, offered_runner)
}

/// The operator's say on a model the operator has not marked for subagents (see [`ModelApproval`]): the approver's session
/// grants, and the question the approval gate asks too, on the same dialog. With no question to ask (print, rpc, a child
/// process) the spawn is refused, and the refusal says how to allow it.
struct OperatorModels {
    approver: Arc<Approver>,
    bridge: Option<Arc<dyn AskBridge>>,
}

impl ModelApproval for OperatorModels {
    fn can_ask(&self) -> bool {
        self.bridge.is_some()
    }

    fn allow(&self, model: &str) -> BoxFuture<'_, Result<(), String>> {
        let model = model.to_owned();
        Box::pin(async move {
            // The tool asks `can_ask` first and refuses the spawn itself when there is no question, so this is only the
            // answer a host without a screen would give if it were asked anyway.
            let Some(bridge) = self.bridge.as_deref() else {
                return Err(format!(
                    "model {model} is not marked [sub], and no operator can be asked here"
                ));
            };
            let req = AskRequest {
                tool: SUBAGENT_TOOL.to_owned(),
                pattern: format!("model {model}"),
                summary: format!("a subagent on model {model}, which is not marked for subagents"),
                detail: format!(
                    "A subagent would run on {model}, which is not marked for subagents. Allow once: this spawn only. Allow for this session: every spawn on {model} until /new or /resume. Nothing is saved to models.json."
                ),
                offers_session: true,
                deny_focused: false,
                rule: None,
            };
            self.approver.confirm(req, bridge).await
        })
    }
}

/// The approval of unmarked models for the subagent tool of a process: `approver`'s grants, asked on `bridge`.
pub(crate) fn model_approval(approver: &Arc<Approver>, bridge: Option<Arc<dyn AskBridge>>) -> Arc<dyn ModelApproval> {
    Arc::new(OperatorModels {
        approver: Arc::clone(approver),
        bridge,
    })
}

/// The runner's child hook: each child gets a broker over `bundles`, allowing the servers its agent lists in `mcp:`.
/// A child whose agent lists none (the default) gets no broker and no socket. The child also gets the approval mode
/// `approver` has now, in [`INHERITED_MODE_ENV`].
pub(crate) fn child_hook(bundles: Vec<McpBundle>, approver: Option<Arc<Approver>>) -> ChildHook {
    let bundles = Arc::new(bundles);
    Arc::new(move |agent: &AgentDef| -> BoxFuture<'static, ChildSetup> {
        let bundles = Arc::clone(&bundles);
        let allow = agent.mcp.clone().unwrap_or(Allow::None);
        let mode = approver.as_ref().map(|a| a.mode());
        Box::pin(async move {
            let mut setup = child_setup(&bundles, allow).await;
            if let Some(mode) = mode {
                setup
                    .env
                    .push((INHERITED_MODE_ENV.to_owned(), mode.as_str().to_owned()));
            }
            setup
        })
    })
}

/// The environment and the broker guard of one child. A broker that cannot bind costs this child its MCP servers only;
/// the error is one line on stderr.
async fn child_setup(bundles: &[McpBundle], allow: Allow) -> ChildSetup {
    if allow == Allow::None || bundles.is_empty() {
        return ChildSetup::default();
    }
    match ChildBroker::bind(bundles, allow).await {
        Ok(broker) => ChildSetup {
            env: vec![(MCP_BROKER_ENV.to_owned(), broker.socket())],
            guard: Some(Box::new(broker)),
        },
        Err(e) => {
            crate::ext_host::log_line(&format!("subagent runs without MCP servers: {e}"));
            ChildSetup::default()
        }
    }
}

/// Where a child's broker directory goes: `XDG_RUNTIME_DIR` when it names an existing directory, else the temp dir.
/// A runtime dir that is set but missing (WSL without a login session, `su`, some sudo setups) made every bind fail,
/// so subagents ran without their MCP servers (2026-12-09, seen on WSL as `/run/user/0`).
fn broker_base(runtime: Option<std::ffi::OsString>, temp: impl FnOnce() -> PathBuf) -> PathBuf {
    runtime
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .unwrap_or_else(temp)
}

/// A broker serving one child, in a private directory of its own. Dropping it ends the broker and removes the socket,
/// then the directory.
struct ChildBroker {
    broker: BrokerHandle,
    /// Removed after `broker` (fields drop in order), so the socket (or pipe) is gone by then.
    _dir: tempfile::TempDir,
}

impl ChildBroker {
    /// Binds a broker over `bundles` with `allow`, in a new directory under `XDG_RUNTIME_DIR` or the temp dir. The
    /// endpoint is a unix socket file in that directory, or a named pipe on Windows (see `broker::endpoint_in`).
    async fn bind(bundles: &[McpBundle], allow: Allow) -> Result<Self, String> {
        let base = broker_base(std::env::var_os("XDG_RUNTIME_DIR"), std::env::temp_dir);
        let dir = tempfile::Builder::new()
            .prefix("spidair-")
            .tempdir_in(base)
            .map_err(|e| e.to_string())?;
        let socket = broker::endpoint_in(dir.path());
        let broker = broker::bind(&socket, bundles.to_vec(), allow)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self { broker, _dir: dir })
    }

    /// The endpoint (socket path, or pipe name on Windows), for the child's environment.
    fn socket(&self) -> String {
        self.broker.socket_path().to_string_lossy().into_owned()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;
    use spidair_approve::{Answer, Mode};
    use spidair_mcp::config::McpConfig;

    use super::*;

    /// Answers every question with `answer`, and counts them.
    struct Asks {
        answer: Answer,
        asked: AtomicUsize,
    }

    impl Asks {
        fn new(answer: Answer) -> Arc<Self> {
            Arc::new(Self {
                answer,
                asked: AtomicUsize::new(0),
            })
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    impl AskBridge for Asks {
        fn ask(&self, _req: AskRequest) -> BoxFuture<'_, Answer> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let answer = self.answer;
            Box::pin(async move { answer })
        }
    }

    /// The approval of unmarked models for `approver`, asking on `asks` (or on no bridge).
    fn approval_on(approver: &Arc<Approver>, asks: Option<&Arc<Asks>>) -> Arc<dyn ModelApproval> {
        model_approval(approver, asks.map(|a| Arc::clone(a) as Arc<dyn AskBridge>))
    }

    /// An unmarked model is put to the operator on each spawn: an allow is for one spawn, so the second asks again.
    #[tokio::test]
    async fn an_unmarked_model_is_put_to_the_operator_on_each_spawn() {
        let approver = Arc::new(Approver::new("/w", Mode::Ask));
        let asks = Asks::new(Answer::AllowOnce);
        let approval = approval_on(&approver, Some(&asks));
        assert!(approval.allow("a/tiny").await.is_ok());
        assert_eq!(asks.asked(), 1, "the dialog is shown");
        assert!(approval.allow("a/tiny").await.is_ok());
        assert_eq!(asks.asked(), 2, "the second spawn asks again");
    }

    /// "Allow for this session" runs the same model again without asking, until the session's grants are cleared (`/new`
    /// and `/resume` do that).
    #[tokio::test]
    async fn a_session_allow_is_not_asked_again_until_the_session_clears() {
        let approver = Arc::new(Approver::new("/w", Mode::Ask));
        let asks = Asks::new(Answer::AllowSession);
        let approval = approval_on(&approver, Some(&asks));
        assert!(approval.allow("a/tiny").await.is_ok());
        assert!(approval.allow("a/tiny").await.is_ok());
        assert_eq!(asks.asked(), 1, "the second spawn is not asked");
        approver.clear_grants();
        assert!(approval.allow("a/tiny").await.is_ok());
        assert_eq!(asks.asked(), 2, "a new session asks again");
    }

    /// Deny refuses the spawn, and the refusal names the model.
    #[tokio::test]
    async fn a_denial_refuses_the_spawn_and_names_the_model() {
        let approver = Arc::new(Approver::new("/w", Mode::Ask));
        let asks = Asks::new(Answer::Deny);
        let approval = approval_on(&approver, Some(&asks));
        let refused = approval.allow("a/tiny").await.expect_err("refused");
        assert_eq!(
            refused,
            "Denied by the user: a subagent on model a/tiny, which is not marked for subagents. Do not retry it; ask the user how to proceed."
        );
    }

    /// With no operator to ask (print, rpc, a child process) there is no question: the tool refuses the spawn itself.
    #[test]
    fn with_no_operator_there_is_no_question_to_ask() {
        let approver = Arc::new(Approver::new("/w", Mode::Yolo));
        assert!(!approval_on(&approver, None).can_ask());
        let asks = Asks::new(Answer::AllowOnce);
        assert!(approval_on(&approver, Some(&asks)).can_ask());
    }

    /// Yolo runs every tool call without asking, but it does not allow a model: the operator is asked here too.
    #[tokio::test]
    async fn yolo_mode_still_puts_an_unmarked_model_to_the_operator() {
        let approver = Arc::new(Approver::new("/w", Mode::Yolo));
        let asks = Asks::new(Answer::AllowOnce);
        assert!(approval_on(&approver, Some(&asks)).allow("a/tiny").await.is_ok());
        assert_eq!(asks.asked(), 1);
    }

    const LEAD: &str = "---\nname: lead\ndescription: test\ntools: read, subagent_supervisor, web_search, contact_supervisor\n---\nYou lead.\n";

    /// The `/model` panel's subagent list writes `subagents.defaultModel` and keeps every other key of the config
    /// file (`subagents` included); a missing file is created.
    #[test]
    fn saving_the_default_subagent_model_keeps_the_other_config_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spidair.config.json");
        std::fs::write(
            &file,
            json!({"subagents": {"mode": "lead"}, "theme": "dark"}).to_string(),
        )
        .unwrap();
        save_default_model(&file, "anthropic/claude-sonnet-4").unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved["subagents"]["defaultModel"], json!("anthropic/claude-sonnet-4"));
        assert_eq!(
            saved["subagents"]["mode"],
            json!("lead"),
            "the other subagent keys stay"
        );
        assert_eq!(saved["theme"], json!("dark"), "the other namespaces stay");

        let fresh = dir.path().join("nested/config.json");
        save_default_model(&fresh, "a/m").unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert_eq!(saved["subagents"]["defaultModel"], json!("a/m"));

        std::fs::write(&file, json!({"subagents": 3}).to_string()).unwrap();
        save_default_model(&file, "b/n").unwrap();
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved["subagents"]["defaultModel"], json!("b/n"));

        std::fs::write(&file, json!([1]).to_string()).unwrap();
        assert!(
            save_default_model(&file, "c/o").is_err(),
            "a file that is not an object is refused"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[1]", "and is not clobbered");
    }

    #[test]
    fn lead_file_names_are_resolved_and_each_change_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("spidair-lead.md"), LEAD).unwrap();
        let available = ["read", "subagent", "job", "contact_supervisor"];
        let (mut defs, errors) = agents::discover(&[dir.path().to_path_buf()]);
        assert!(errors.is_empty(), "{errors:?}");
        let problems: Vec<String> = agents::resolve_tools(&mut defs, &available)
            .into_iter()
            .map(|w| format!("agent tools: {w}"))
            .collect();
        let lead = agents::find(&defs, "lead").unwrap();
        assert_eq!(
            lead.tools.as_deref(),
            Some(
                &[
                    "read".to_owned(),
                    "subagent".to_owned(),
                    "contact_supervisor".to_owned()
                ][..]
            )
        );
        assert_eq!(
            problems
                .iter()
                .filter(|p| p.starts_with("agent tools: lead:"))
                .collect::<Vec<_>>(),
            ["agent tools: lead: tool web_search is not in the Rust engine; dropped"]
        );
    }

    /// A worker's file names the web tools and `todo`; the engine has them, so the runner keeps them for the child's
    /// A subagent's question and milestones land in the parent session's inbox: the question is open (the badge
    /// counts it), it replies to the run, and the milestone is unread in progress.
    #[test]
    fn a_run_question_and_progress_reach_the_parent_inbox_and_badge() {
        let dir = tempfile::tempdir().unwrap();
        let session = spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        let shared: SharedSession = Arc::new(std::sync::Mutex::new(session));
        let sink = inbox_sink(&shared, None);
        let run = |id: &str| RunRef {
            id: id.to_owned(),
            agent: "worker".to_owned(),
        };
        sink(
            "run-aaaa1111",
            "worker",
            &Report::Progress {
                text: "tests pass".into(),
                track: Some("fix".into()),
            },
        );
        sink(
            "run-aaaa1111",
            "worker",
            &Report::Question {
                text: "which one?".into(),
                options: vec!["left".into(), "right".into()],
                default: None,
                recommended: None,
            },
        );
        let session = lock(&shared);
        let counts = session.inbox_counts().unwrap();
        assert_eq!((counts.questions, counts.progress, counts.total()), (1, 1, 2));
        let items = session.inbox_items(None).unwrap();
        let question = items.iter().find_map(|i| match i {
            spidair_session::InboxItem::Question(q) => Some(q.id.clone()),
            _ => None,
        });
        let question = question.expect("the question is recorded");
        assert_eq!(session.question_run(&question).unwrap(), Some(run("run-aaaa1111")));
    }

    /// `--tools` instead of dropping them with a warning. `toolActivation: off` takes the web tools away again.
    #[test]
    fn the_runner_keeps_the_web_tools_and_todo_an_agent_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::compact_host::tests::config(dir.path());
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let names = engine_tool_names(&config, &env);
        for want in [
            "read",
            "bash",
            "web_search",
            "fetch_content",
            "todo",
            "ask_user_question",
            "job",
        ] {
            assert!(names.iter().any(|n| n == want), "{want} missing from {names:?}");
        }
        std::fs::create_dir_all(dir.path().join("agents")).unwrap();
        std::fs::write(
            dir.path().join("agents/finder.md"),
            "---\nname: finder\ndescription: test\ntools: read, web_search\n---\nYou find.\n",
        )
        .unwrap();
        let (runner, _) = subagent_runner(
            &config,
            &env,
            dir.path(),
            Settings::default(),
            0,
            child_hook(Vec::new(), None),
        );
        let finder = agents::find(runner.agents(), "finder").unwrap();
        assert_eq!(
            finder.tools.as_deref(),
            Some(&["read", "web_search", "todo", "usage"].map(str::to_owned)[..])
        );
        std::fs::write(dir.path().join("web-search.json"), r#"{"toolActivation": "off"}"#).unwrap();
        let off = engine_tool_names(&config, &env);
        assert!(!off.iter().any(|n| n == "web_search"), "{off:?}");
        assert!(off.iter().any(|n| n == "todo"));
    }

    /// The fake stdio server of `spidair-mcp` next to this test binary; `None` when it is not built.
    fn fake_server() -> Option<PathBuf> {
        let name = format!("spidair-mcp-fake-server{}", std::env::consts::EXE_SUFFIX);
        let exe = std::env::current_exe().ok()?;
        exe.ancestors().map(|dir| dir.join(&name)).find(|path| path.is_file())
    }

    /// Bundles of one stdio server `command` (none is started by building them), with caches under `dir`.
    fn bundles_of(command: &str, dir: &Path) -> Vec<McpBundle> {
        let config = McpConfig::parse(&json!({"mcpServers": {"fake": {"command": command}}}).to_string()).unwrap();
        spidair_mcp::bundle::bundles(&config, &dir.join("cache"), &dir.join("auth"))
    }

    /// Calls `mcp__fake__echo` through the broker at `socket` and returns its text.
    async fn echo_through(socket: &str, word: &str) -> String {
        use spidair_types::{ContentBlock, ToolContext, ToolOutcome, ToolOutput};
        let tools = spidair_mcp::broker_client::broker_tools(Path::new(socket))
            .await
            .unwrap();
        let echo = tools.iter().find(|t| t.definition().name == "mcp__fake__echo").unwrap();
        let outcome = echo.execute("c".into(), json!({"text": word}), ToolContext::default());
        let ToolOutcome::Done(ToolOutput { content, .. }) = outcome.await.unwrap() else {
            panic!("expected a finished call")
        };
        content
            .into_iter()
            .filter_map(|b| match b {
                ContentBlock::Text(t) => Some(t.text),
                _ => None,
            })
            .collect()
    }

    /// The names of the tools a broker offers to a child.
    async fn offered_names(socket: &str) -> Vec<String> {
        let tools = spidair_mcp::broker_client::broker_tools(Path::new(socket))
            .await
            .unwrap();
        tools.iter().map(|t| t.definition().name).collect()
    }

    #[tokio::test]
    async fn no_mcp_allow_means_no_broker_and_no_socket() {
        let dir = tempfile::tempdir().unwrap();
        let bundles = bundles_of("/nonexistent/never-run", dir.path());
        let setup = child_setup(&bundles, Allow::None).await;
        assert!(setup.env.is_empty() && setup.guard.is_none());
        let setup = child_setup(&[], Allow::All).await;
        assert!(setup.env.is_empty() && setup.guard.is_none(), "nothing to share");
    }

    /// The child's broker is reachable through the endpoint in its environment, offers no tool to an empty bundle set,
    /// and is gone with the child's run. Unix checks (socket file, 0700 directory) run only on unix; Windows checks the
    /// reachability only, since a named pipe is not a file.
    #[test]
    fn a_missing_runtime_dir_falls_back_to_the_temp_dir() {
        let real = tempfile::tempdir().unwrap();
        let temp = || PathBuf::from("/the-temp-dir");
        assert_eq!(broker_base(Some(real.path().into()), temp), real.path());
        let gone = real.path().join("not-there");
        assert_eq!(broker_base(Some(gone.into()), temp), PathBuf::from("/the-temp-dir"));
        assert_eq!(broker_base(Some("".into()), temp), PathBuf::from("/the-temp-dir"));
        assert_eq!(broker_base(None, temp), PathBuf::from("/the-temp-dir"));
    }

    #[tokio::test]
    async fn child_broker_lives_with_the_child_and_its_directory_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let bundles = bundles_of("/nonexistent/never-run", dir.path());
        let setup = child_setup(&bundles, Allow::All).await;
        let socket = PathBuf::from(&setup.env[0].1);
        assert_eq!(setup.env[0].0, MCP_BROKER_ENV);
        #[cfg(unix)]
        let sub = {
            use std::os::unix::fs::PermissionsExt;
            assert!(socket.exists());
            let sub = socket.parent().unwrap().to_path_buf();
            assert!(sub.file_name().unwrap().to_string_lossy().starts_with("spidair-"));
            assert_eq!(std::fs::metadata(&sub).unwrap().permissions().mode() & 0o777, 0o700);
            sub
        };
        assert!(
            spidair_mcp::broker_client::broker_tools(&socket)
                .await
                .unwrap()
                .is_empty()
        );
        #[cfg(unix)]
        {
            drop(setup);
            assert!(
                !socket.exists() && !sub.exists(),
                "the child's run ended: socket and directory are gone"
            );
        }
    }

    /// Two children of one parent share one server process through the broker hook: both are allowed the fake
    /// server, the echo answers for each, and the wrapper records one start. A child whose `mcp:` lists another server
    /// sees no fake tool. Unix only: the server is a `#!/bin/sh` wrapper script that records the start.
    #[cfg(unix)]
    #[tokio::test]
    async fn children_share_one_server_process_and_disallowed_servers_are_absent() {
        use std::os::unix::fs::PermissionsExt;
        let Some(server) = fake_server() else {
            eprintln!(
                "skipped: build spidair-mcp-fake-server first (cargo build -p spidair-mcp --bin spidair-mcp-fake-server)"
            );
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("starts");
        let wrap = dir.path().join("fake.sh");
        let body = format!(
            "#!/bin/sh\necho start >> '{}'\nexec '{}' \"$@\"\n",
            marker.display(),
            server.display()
        );
        std::fs::write(&wrap, body).unwrap();
        std::fs::set_permissions(&wrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bundles = bundles_of(&wrap.display().to_string(), dir.path());
        // The parent lists the server once (this starts it and writes the cache); the children then share it.
        for bundle in &bundles {
            bundle.load(true).await.unwrap();
        }
        let all = child_setup(&bundles, Allow::All).await;
        let also = child_setup(&bundles, Allow::Servers(["fake".to_owned()].into())).await;
        let other = child_setup(&bundles, Allow::Servers(["elsewhere".to_owned()].into())).await;
        let (first, second) = (&all.env[0].1, &also.env[0].1);
        assert!(offered_names(first).await.contains(&"mcp__fake__echo".to_owned()));
        assert!(offered_names(second).await.contains(&"mcp__fake__echo".to_owned()));
        assert!(
            offered_names(&other.env[0].1)
                .await
                .iter()
                .all(|n| !n.starts_with("mcp__fake__")),
            "a child that does not list fake sees none of its tools"
        );
        assert_eq!(echo_through(first, "one").await, "one");
        assert_eq!(echo_through(second, "two").await, "two");
        let starts = std::fs::read_to_string(&marker).unwrap().lines().count();
        assert_eq!(starts, 1, "one server process for the parent and both children");
    }

    /// A child inherits the parent's approval mode as it is when the child is spawned; a parent without an approver
    /// passes none.
    #[tokio::test]
    async fn a_child_inherits_the_parents_current_mode() {
        use spidair_approve::Mode;
        let approver = Arc::new(Approver::new("/w", Mode::Write));
        let agent = AgentDef::default();
        let hook = child_hook(Vec::new(), Some(Arc::clone(&approver)));
        let env = hook(&agent).await.env;
        assert_eq!(env, [(INHERITED_MODE_ENV.to_owned(), "write".to_owned())]);
        approver.set_mode(Mode::Ask);
        let env = hook(&agent).await.env;
        assert_eq!(
            env,
            [(INHERITED_MODE_ENV.to_owned(), "ask".to_owned())],
            "the mode at the spawn, not the start"
        );
        assert_eq!(child_hook(Vec::new(), None)(&agent).await.env, []);
    }

    /// Each child gets the parent's resolved profile, after the hook's own variables; a parent with no profile adds none.
    #[tokio::test]
    async fn a_child_gets_the_parents_resolved_profile() {
        let agent = AgentDef::default();
        let hook = with_profile(child_hook(Vec::new(), None), Some("interactive".to_owned()));
        assert_eq!(
            hook(&agent).await.env,
            [(PROFILE_VAR.to_owned(), "interactive".to_owned())]
        );
        let approver = Arc::new(Approver::new("/w", Mode::Write));
        let hook = with_profile(child_hook(Vec::new(), Some(approver)), Some("headless".to_owned()));
        assert_eq!(
            hook(&agent).await.env,
            [
                (INHERITED_MODE_ENV.to_owned(), "write".to_owned()),
                (PROFILE_VAR.to_owned(), "headless".to_owned()),
            ]
        );
        assert_eq!(with_profile(child_hook(Vec::new(), None), None)(&agent).await.env, []);
    }

    /// Looks every 10 ms until `done`.
    #[cfg(unix)]
    async fn until(done: impl Fn() -> bool) {
        while !done() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// The runner's own child, a script here, starts with the parent's profile in its environment.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_runners_child_starts_with_the_parents_resolved_profile() {
        use spidair_subagents::runner::LaunchRequest;
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::compact_host::tests::config(dir.path());
        config.set_profile(Some("headless".to_owned()));
        let seen = dir.path().join("profile");
        // Written beside and renamed, so the file is whole when it is there. The child's arguments are ignored.
        let script = format!(
            "printf %s \"$SPIDAIR_PROFILE\" > '{0}.tmp' && mv '{0}.tmp' '{0}'",
            seen.display()
        );
        let settings = Settings {
            child_command: vec!["/bin/sh".to_owned(), "-c".to_owned(), script],
            ..Settings::default()
        };
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let (runner, _) = subagent_runner(&config, &env, dir.path(), settings, 0, child_hook(Vec::new(), None));
        runner
            .launch(LaunchRequest {
                agent: None,
                task: "report".to_owned(),
                cwd: dir.path().to_path_buf(),
                worktree: false,
                model: None,
                thinking: None,
                budget: None,
            })
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), until(|| seen.is_file()))
            .await
            .expect("the child ran");
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "headless");
    }

    /// The subagent check reads `models.json` at each call (see `model_reader`): a mark the operator writes after the
    /// engine started is what the next call sees, and so is a mark taken off.
    #[test]
    fn the_subagent_marks_are_read_from_models_json_at_each_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            json!({"anthropic": {"type": "api_key", "key": "k"}}).to_string(),
        )
        .unwrap();
        let config = Arc::new(crate::compact_host::tests::config(dir.path()));
        let read = model_reader(&config);
        let marked = |read: &ModelReader| -> Vec<String> {
            read()
                .expect("the files read")
                .iter()
                .filter(|m| m.subagent_capable())
                .map(spidair_types::Model::full_id)
                .collect()
        };
        let models_json = dir.path().join("models.json");
        let sonnet = "anthropic/claude-sonnet-4-5".to_owned();
        std::fs::write(
            &models_json,
            json!({"providers": {"anthropic": {"modelOverrides": {"claude-sonnet-4-5": {"subagent": true}}}}})
                .to_string(),
        )
        .unwrap();
        assert!(
            marked(&read).contains(&sonnet),
            "marked by the file: {:?}",
            marked(&read)
        );
        std::fs::write(&models_json, json!({}).to_string()).unwrap();
        assert!(
            !marked(&read).contains(&sonnet),
            "unmarked by the file: {:?}",
            marked(&read)
        );
    }

    /// A provider that never answers: these tests start no model turn.
    #[cfg(unix)]
    pub(crate) struct Silent;

    #[cfg(unix)]
    impl spidair_types::Provider for Silent {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            rx
        }
    }

    /// `/bin/sh -c script`, as a child command.
    #[cfg(unix)]
    pub(crate) fn sh(script: &str) -> Vec<String> {
        vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()]
    }

    /// A session in `dir`, and the agent that belongs to it.
    #[cfg(unix)]
    pub(crate) fn session_and_agent(dir: &Path) -> (SharedSession, Agent) {
        let session = spidair_session::Session::create(dir, dir).unwrap();
        let mut cfg = spidair_agent::AgentConfig::new(Arc::new(Silent), spidair_types::Model::default());
        cfg.session_id = Some(session.id().to_owned());
        (Arc::new(std::sync::Mutex::new(session)), Agent::new(cfg))
    }

    /// An engine of `session` over `dir` after a restart that ended its working run `id`: the run was held for the next
    /// engine, whose children run `child` and which has adopted the run. Returns that engine's runner and the run's id.
    #[cfg(unix)]
    pub(crate) async fn engine_after_restart(
        config: &Config,
        dir: &Path,
        session: &str,
        child: Vec<String>,
    ) -> (Arc<Runner>, String) {
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let engine = |command: Vec<String>| {
            let settings = Settings {
                child_command: command,
                ..Settings::default()
            };
            subagent_runner(config, &env, dir, settings, 0, child_hook(Vec::new(), None)).0
        };
        let first = engine(sh("sleep 60"));
        first.set_session(Some(session));
        let id = first
            .launch(runner::LaunchRequest {
                agent: None,
                task: "work".to_owned(),
                cwd: dir.to_path_buf(),
                worktree: false,
                model: None,
                thinking: None,
                budget: None,
            })
            .unwrap();
        let mut rx = first.registry().subscribe();
        let working = rx.wait_for(|_| {
            first
                .registry()
                .get(&id)
                .is_some_and(|n| n.status == RunStatus::Running)
        });
        tokio::time::timeout(std::time::Duration::from_secs(20), working)
            .await
            .expect("the run works")
            .unwrap();
        // The run's session file is what a revival resumes from: a run that has not made its first model call has none.
        std::fs::write(first.registry().session_path(&id), "").unwrap();
        first.registry().hold_for_resume();
        first.stop_all().await;
        let next = engine(child);
        next.set_session(Some(session));
        next.registry().adopt_after_restart(spidair_subagents::tree::Scope {
            session: Some(session),
            top_level: true,
            cwd: dir,
        });
        (next, id)
    }

    /// Everything the agent has been given, as text.
    #[cfg(unix)]
    pub(crate) fn told(agent: &Agent) -> String {
        format!("{:?}", agent.messages())
    }

    /// The parent's budget does not limit a revived run.
    #[cfg(unix)]
    fn unlimited() -> Remaining {
        Arc::new(|| spidair_budget::Limits::NONE)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_restarted_engine_revives_the_runs_of_its_session_and_says_which() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::compact_host::tests::config(dir.path()));
        let (shared, agent) = session_and_agent(dir.path());
        let session = lock(&shared).id().to_owned();
        let (next, id) = engine_after_restart(&config, dir.path(), &session, sh("sleep 60")).await;
        resume_owned_runs(Some(&next), &config, unlimited(), Some(&shared), &agent).await;
        let told = told(&agent);
        assert!(
            told.contains("Resumed from their sessions") && told.contains(&id),
            "{told}"
        );
        assert!(!told.contains("NOT resumed"), "{told}");
        next.stop_all().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_that_cannot_be_revived_is_said_to_be_not_resumed_and_why() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::compact_host::tests::config(dir.path()));
        let (shared, agent) = session_and_agent(dir.path());
        let session = lock(&shared).id().to_owned();
        let missing = vec!["/nonexistent/spidair-child".to_owned()];
        let (next, id) = engine_after_restart(&config, dir.path(), &session, missing).await;
        resume_owned_runs(Some(&next), &config, unlimited(), Some(&shared), &agent).await;
        let told = told(&agent);
        assert!(told.contains("NOT resumed") && told.contains(&id), "{told}");
        assert!(!told.contains("Resumed from their sessions"), "{told}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_revived_run_that_ends_delivers_its_result_to_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::compact_host::tests::config(dir.path()));
        let (shared, agent) = session_and_agent(dir.path());
        let session = lock(&shared).id().to_owned();
        // Reads the reply, then ends: the run ends with its child.
        let (next, id) = engine_after_restart(&config, dir.path(), &session, sh("read line; exit 0")).await;
        resume_owned_runs(Some(&next), &config, unlimited(), Some(&shared), &agent).await;
        let delivered = format!("Background job {id}");
        let arrived = until(|| told(&agent).contains(&delivered));
        tokio::time::timeout(std::time::Duration::from_secs(20), arrived)
            .await
            .expect("the result reaches the session");
    }
}

#[cfg(test)]
mod inbox_snapshot_tests {
    use super::*;

    /// A run's question recorded through the sink sends the UI the session's inbox at once: the UI refreshes its inbox
    /// only at the parent's own events, so a question from a background run would not show until the parent's next event.
    #[test]
    fn a_recorded_run_question_sends_the_inbox_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let session = spidair_session::Session::create(dir.path(), dir.path()).unwrap();
        let shared: SharedSession = Arc::new(std::sync::Mutex::new(session));
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = inbox_sink(&shared, Some(ui));
        sink(
            "run-bbbb2222",
            "worker",
            &Report::Question {
                text: "which one?".into(),
                options: vec!["left".into(), "right".into()],
                default: None,
                recommended: None,
            },
        );
        let Ok(UiRequest::SetInbox(items)) = rx.try_recv() else {
            panic!("the recorded question sends the UI a SetInbox snapshot");
        };
        let question = items.iter().find_map(|i| match i {
            spidair_session::InboxItem::Question(q) => q.run.clone(),
            _ => None,
        });
        assert_eq!(question.map(|r| r.id), Some("run-bbbb2222".to_owned()));
    }
}

#[cfg(test)]
mod own_settings_tests;
