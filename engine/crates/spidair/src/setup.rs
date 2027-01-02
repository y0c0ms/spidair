//! Startup shared by every mode: the session (open, create or resume), the model with its provider and credentials,
//! the tools, the system prompt and the agent with the earlier messages of a resumed session.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use spidair::config::{AuthSource, Config, Env, ResolvedModel};
use spidair::guard::{InboxSink, composed_hook};
use spidair::inbox;
use spidair::todo::todo_tool;
use spidair::tools::web_tools;
use spidair_agent::{Agent, AgentConfig, Compaction, JOB_TOOL_NAME, ToolHook};
use spidair_approve::Approver;
use spidair_compact::RecallTool;
use spidair_lazy::{Bundle, CallGate, Registry, STANDARD_BUNDLES, is_core};
use spidair_provider::BearerToken;
use spidair_provider::{Auth, BustCause, BustNotifier, CacheOptions, CacheStats};
use spidair_rolebash::RoleBashGate;
use spidair_session::{Context, SaveNotice, Session};
use spidair_todo::TodoStore;
use spidair_types::{
    BoxFuture, Error, Model, Provider, Result, Secret, ThinkingLevel, Tool, ToolContext, ToolDef, ToolOutcome,
    ToolOutput, ids,
};

use crate::approve;
use crate::args::{Args, Mode};
use crate::cache_notice;
use crate::compact_headless::HeadlessCompaction;
use crate::compact_host::{HostCompaction, SharedSession, lock};
use crate::prompt;
use crate::resumed_effort::resumed_effort;
use crate::session_lookup;
use crate::skills;
use crate::usage_host;
use crate::wiring::{Links, Parts, VerifyParts, Wiring, known_price, read_verify_settings};
use spidair::rewind::{self, Rewind};

/// Subagent tool names. The rpc process offers them by its depth (`rpc_mode`); `--tools` always accepts them.
pub(crate) const SUBAGENT_TOOL: &str = "subagent";
pub(crate) const CONTACT_SUPERVISOR_TOOL: &str = "contact_supervisor";

/// The line a run says for a notice of the saving of its session (see `spidair_session::SaveWatch`). What matters comes first:
/// the screen shows a notice on one line and cuts it at its width.
pub(crate) fn save_notice(notice: &SaveNotice) -> String {
    match notice {
        SaveNotice::Lost => {
            "Not saved any more: the session file is gone or taken. /clone saves to a new one.".to_owned()
        }
        SaveNotice::ReadOnly(why) => {
            format!("Not saved: this session is read-only. /clone saves to a new file. ({why})")
        }
        SaveNotice::Waiting(why) => {
            format!("The session file takes no writes now: messages are kept and saved later. ({why})")
        }
        SaveNotice::SavedAgain => "The session is saved again, with every message kept meanwhile.".to_owned(),
        SaveNotice::Failed(why) => format!("Not saved in the session: {why}"),
    }
}

/// Whether the session has stopped being saved, its file having failed to take a write (see
/// `spidair_session::Session::is_detached`).
pub(crate) fn session_detached(session: &SharedSession) -> bool {
    lock(session).is_detached()
}

/// What startup builds: the agent (with the earlier messages of a resumed session), the session it saves to, and the
/// checkpoints of that session (`/rewind`; `None` without a session, or when they could not be opened). The hooks,
/// plan mode and budget wired into the agent, and the system prompt without the plan section (what the wiring adds it
/// to on every prompt).
pub(crate) struct Built {
    pub(crate) agent: Agent,
    pub(crate) session: Option<SharedSession>,
    pub(crate) rewind: Option<Rewind>,
    pub(crate) wiring: Wiring,
    pub(crate) base_prompt: String,
    /// What the system prompt is made of besides the folder: a folder switch rebuilds it for the folder it moves to.
    pub(crate) base: BasePrompt,
    /// The task list the `todo` tool writes, for the extensions (`ExtHost::set_todo_store`).
    pub(crate) todo: TodoStore,
    /// The run's skill switches (`/skills`), shared with the prompt and the injection.
    pub(crate) control: Arc<spidair_skills::Control>,
}

/// The resumed context of `session` (see `Session::build_context`): none without a session, or with an empty one.
fn read_resume(session: Option<&Session>) -> Result<Option<Context>> {
    session
        .filter(|s| !s.is_empty())
        .map(Session::build_context)
        .transpose()
}

/// The session file a start loads before its first frame, when it loads one: the `--session` file, or the most recent one
/// for `--resume`. `None` for a new session, a session id (its file is looked up on open) or no session.
pub(crate) fn session_to_load(args: &Args, config: &Config, cwd: &Path) -> Option<PathBuf> {
    if args.no_session {
        return None;
    }
    match &args.session {
        Some(path) => path.is_file().then(|| path.clone()),
        None if args.resume => Session::most_recent(&config.sessions_dir(cwd).ok()?).ok().flatten(),
        None => None,
    }
}

/// The session the arguments ask for: none, a given file or session id (see `--session`), the most recent one, or a new
/// one.
fn open_session(args: &Args, config: &Config, cwd: &Path) -> Result<Option<Session>> {
    if args.no_session {
        return Ok(None);
    }
    let dir = config.sessions_dir(cwd)?;
    let session = match &args.session {
        // `--session <path>` opens the file, or creates it when it is missing (a subagent child's first run). `--session
        // <id>` opens the session with that id (or a unique prefix); an unknown id is an error, not a new session.
        Some(path) if path.exists() => Session::open(path)?,
        Some(arg) if session_lookup::is_session_id(arg) => {
            let root = config.dir().path().join("sessions");
            let file = session_lookup::find(&dir, &root, &arg.to_string_lossy())?;
            Session::open(&file)?
        }
        Some(path) => Session::create_at(path, cwd)?,
        None if args.resume => Session::continue_recent(&dir, cwd)?,
        None => Session::create(&dir, cwd)?,
    };
    if session.is_open_elsewhere() {
        spidair_types::startup_notice(spidair_session::OPEN_ELSEWHERE_MESSAGE);
    }
    Ok(Some(session))
}

/// The model pattern: `--provider`/`--model`, else the resumed session's model, else the default. A model id can hold a `/` of
/// its own (a gateway's `anthropic/...`), so only the named provider's own prefix is taken for one.
pub(crate) fn model_pattern(args: &Args, resumed: Option<&Context>) -> Result<Option<String>> {
    Ok(match (&args.provider, &args.model) {
        (Some(p), Some(m)) if m.strip_prefix(p.as_str()).is_none_or(|rest| !rest.starts_with('/')) => {
            Some(format!("{p}/{m}"))
        }
        (_, Some(m)) => Some(m.clone()),
        (Some(_), None) => return Err(Error::Config("--provider needs --model".into())),
        (None, None) => resumed
            .and_then(|c| c.model.as_ref())
            .map(|m| format!("{}/{}", m.provider, m.model_id)),
    })
}

/// The four file, shell and edit tools, in Pi's order: read, bash, write, edit.
///
/// `ls`, `grep` and `find` are folded into `bash`, exactly as in Node, whose tool list offers no such tools (its bash
/// snippet reads "Execute bash commands (ls, grep, find, etc.)"). Their implementations stay in [`spidair_tools`] for
/// its tests and for the `--tools` lists that still name them: the name is accepted (see [`select_tools`]) but no such
/// tool is ever built, so none reaches the model.
pub(crate) fn tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(spidair_tools::ReadTool) as Arc<dyn Tool>,
        Arc::new(spidair_tools::BashTool::default()),
        Arc::new(spidair_tools::WriteTool),
        Arc::new(spidair_tools::EditTool),
    ]
}

/// The tools `--tools` allows, built-in and `extra` (all when absent). `job`, `subagent`, `contact_supervisor` and
/// `ask_user_question` are always accepted: the engine may not offer them at this depth (only the interactive and the
/// rpc top level pass `ask_user_question` in `extra`, so a child that names it gets no such tool, silently). So is any
/// `mcp__` name: a child's MCP tools depend on its broker, and a child whose broker gave it none must still start.
///
/// `ls`, `grep` and `find` are accepted but never built: they are folded into `bash` (see [`tools`]), and the agent
/// definitions (the fixtures in `spidair-subagents` and the operator's real agent dirs) still list them, so a child
/// that names them must start rather than fail; they are simply dropped from its set.
fn select_tools(only: Option<&[String]>, extra: Vec<Arc<dyn Tool>>) -> Result<Vec<Arc<dyn Tool>>> {
    let tools: Vec<Arc<dyn Tool>> = tools().into_iter().chain(extra).collect();
    let Some(only) = only else {
        return Ok(tools);
    };
    let engine = [
        JOB_TOOL_NAME,
        SUBAGENT_TOOL,
        CONTACT_SUPERVISOR_TOOL,
        spidair_ask::TOOL_NAME,
        // Folded into `bash`: accepted by name, never built (see the doc comment).
        "ls",
        "grep",
        "find",
    ];
    let known = |name: &str| {
        engine.contains(&name) || name.starts_with("mcp__") || tools.iter().any(|t| t.definition().name == name)
    };
    if let Some(name) = only.iter().find(|name| !known(name)) {
        return Err(Error::Config(format!("unknown tool in --tools: {name}")));
    }
    Ok(tools
        .into_iter()
        .filter(|t| only.contains(&t.definition().name))
        .collect())
}

/// The tools a headless run offers, in this order (Node's headless profile: `config/profiles.json` loads no other
/// tool). `propose_plan` is kept only when plan mode is on.
///
/// `todo` is here for the same reason it is always declared in an interactive run: without it a headless run — a
/// subagent child, a lead's worker, `-p` — cannot record a task list, and the Todo tab of the session that spawned it
/// has nothing to show. The four file, shell and edit tools stay first, so a caller reading this order sees the same
/// prefix it always did.
pub(crate) const HEADLESS_TOOLS: [&str; 6] = ["read", "bash", "edit", "write", "todo", "usage"];

/// Keeps the headless tools of `tools` (see [`HEADLESS_TOOLS`]) and `propose_plan` when `plan_on`; the rest are dropped
/// before the agent, the registry and the prompt see them. Interactive runs do not call this.
pub(crate) fn headless_tools(tools: Vec<Arc<dyn Tool>>, plan_on: bool) -> Vec<Arc<dyn Tool>> {
    let rank = |name: &str| HEADLESS_TOOLS.iter().position(|t| *t == name);
    let mut kept: Vec<(usize, Arc<dyn Tool>)> = tools
        .into_iter()
        .filter_map(|tool| {
            let name = tool.definition().name;
            match rank(&name) {
                Some(at) => Some((at, tool)),
                None if plan_on && name == spidair_plan::PROPOSE_PLAN => Some((HEADLESS_TOOLS.len(), tool)),
                None => None,
            }
        })
        .collect();
    kept.sort_by_key(|(at, _)| *at);
    kept.into_iter().map(|(_, tool)| tool).collect()
}

/// The prompt-cache lifetime of the main session (`true` is 1 h): `session` is the session's own choice (the Settings
/// tab's Session row, see [`long_retention`]), the rest is read from the environment and settings.json.
pub(crate) fn long_cache_retention(agent_dir: &Path, session: Option<bool>) -> bool {
    let settings = crate::cmd_io::read_settings(&agent_dir.join("settings.json")).unwrap_or(Value::Null);
    long_retention(std::env::var("PI_CACHE_RETENTION").ok().as_deref(), session, &settings)
}

/// The prompt-cache lifetime's rule, first match wins:
/// 1. `PI_CACHE_RETENTION=short` pins 5 min: the subagent runner gives every child it starts this, and a child's turns
///    come seconds apart; no session choice or setting overrides it;
/// 2. the session's own choice (`session`), when it has one;
/// 3. `PI_CACHE_RETENTION=long` (the launcher sets it from settings at start, so it mirrors them);
/// 4. `cache-control.retention` in settings.json (`short` or long; absent is long, Node's default).
fn long_retention(env: Option<&str>, session: Option<bool>, settings: &Value) -> bool {
    match (env, session) {
        (Some("short"), _) => false,
        (_, Some(long)) => long,
        (Some(value), None) => value == "long",
        (None, None) => settings.pointer("/cache-control/retention").and_then(Value::as_str) != Some("short"),
    }
}

/// The standard bundle that owns the tool `name` (Node `BUNDLES`), or `None` when no standard bundle names it. Every
/// MCP tool is `mcp__<server>__<tool>` and belongs to `mcp` (the sign-in tool `mcp__spidair__login` too); the Rust
/// recall tool is `recall`, which the `vcc_recall` bundle names beside Node's `vcc_recall`.
fn standard_bundle_of(name: &str) -> Option<&'static str> {
    if name.starts_with("mcp__") {
        return Some("mcp");
    }
    STANDARD_BUNDLES
        .iter()
        .find(|bundle| bundle.tools.contains(&name))
        .map(|bundle| bundle.id)
}

/// The dormant bundle a tool belongs to, or `None` for a core tool that is always declared.
///
/// The core tools are the four file, shell and edit tools ([`spidair_lazy::CORE_TOOLS`]: read, bash, edit, write):
/// none of them may become dormant. `ls`, `grep` and `find` are not offered at all (folded into `bash`, see [`tools`]).
/// Everything else is dormant: a tool of a standard bundle rides that bundle, and every other tool (`job`,
/// `set_swarm_mode`, a future tool, ...) gets a bundle of its own, whose id is the tool name, so that the tool's own
/// name loads it.
fn bundle_of(name: &str) -> Option<String> {
    if is_core(name) {
        return None;
    }
    Some(standard_bundle_of(name).map_or_else(|| name.to_owned(), str::to_owned))
}

/// Tools that get a bundle `enable_tools` does not name, with the phrases of a prompt that load it (`tool_search` finds it
/// too): adding one changes no declaration a session has already sent, so no session re-reads its cached prompt for it.
/// `document` (pdf-agent, 2026-12-30): the operator asked for a tool that costs no cache.
const UNLISTED_TOOLS: &[(&str, &[&str])] = &[
    (
        "document",
        &[
            "docx",
            "pdf",
            "canvas",
            "highlight",
            "zoom",
            "my thesis",
            "the thesis",
            "open the report",
            "open my report",
            "in the report",
            "in the document",
            "this sentence",
            "the sentence",
            "next sentence",
            "mark it",
            "mark this",
            "mark that",
            "mark the",
        ],
    ),
    (
        // Proposing changes to a source written together: beside `document`, never in it, whose declaration does not change.
        "propose_edit",
        &[
            "docx",
            "latex",
            "my thesis",
            "the thesis",
            "open the report",
            "open my report",
            "in the report",
            "in the document",
            "this sentence",
            "the sentence",
            "next sentence",
        ],
    ),
];

/// The tools a mode may not offer. The bundle table (and so the `enable_tools` menu) lists the same bundles in every mode:
/// a mode that lacks one of these gets a stand-in for it (see [`ModeGated`]).
const MODE_GATED_TOOLS: &[&str] = &["ask_user_question"];

/// The mode a top-level run is in, for the mode-gated tools: rpc and print (`-p`, `--mode json`), else the interactive
/// screen.
fn run_mode(args: &Args) -> &'static str {
    if args.mode == Some(Mode::Rpc) {
        "rpc"
    } else if args.print_mode() {
        "print"
    } else {
        "interactive"
    }
}

/// `tools` with a [`ModeGated`] stand-in for each mode-gated tool the run's mode does not offer.
fn with_mode_gated(mut tools: Vec<Arc<dyn Tool>>, mode: &str) -> Vec<Arc<dyn Tool>> {
    for name in MODE_GATED_TOOLS {
        if !tools.iter().any(|tool| tool.definition().name == *name) {
            tools.push(Arc::new(ModeGated {
                name,
                reason: format!("not available in {mode} mode"),
            }));
        }
    }
    tools
}

/// A tool that the run's mode does not offer (`ask_user_question` in print mode: there is no terminal to ask on). It rides
/// its bundle like the real tool, so the menu is the same in every mode; loading it is refused with the mode's reason
/// (see [`Tool::unavailable`]), and it is never declared or run.
struct ModeGated {
    name: &'static str,
    reason: String,
}

impl Tool for ModeGated {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: self.name.to_owned(),
            description: "Not available in this mode.".to_owned(),
            parameters: json!({"type": "object"}),
            ..ToolDef::default()
        }
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let text = format!("{} is {}", self.name, self.reason);
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::error(text))) })
    }

    fn unavailable(&self) -> Option<String> {
        Some(self.reason.clone())
    }

    fn listed_when_unavailable(&self) -> bool {
        true
    }
}

/// Splits the top-level tools into the eager ones (the core tools: read, bash, edit, write, in their incoming order)
/// and the bundles of every other tool.
///
/// The bundles come in two waves: the standard bundles that own at least one tool here, in [`STANDARD_BUNDLES`] table
/// order (each tool keeps its incoming order inside its bundle); then one single-tool bundle per leftover dormant tool,
/// in incoming order, with the tool name as the bundle id (see [`bundle_of`]). A standard bundle that owns no tool
/// here is not built; `mcp` keeps its place when its tools are still being asked for (`mcp_late`).
fn split_dormant(tools: Vec<Arc<dyn Tool>>, mcp_late: bool) -> (Vec<Arc<dyn Tool>>, Vec<Bundle>) {
    let (eager, dormant): (Vec<_>, Vec<_>) = tools
        .into_iter()
        .partition(|tool| bundle_of(&tool.definition().name).is_none());
    let mut bundles: Vec<Bundle> = Vec::new();
    for standard in STANDARD_BUNDLES {
        let owned: Vec<Arc<dyn Tool>> = dormant
            .iter()
            .filter(|tool| standard_bundle_of(&tool.definition().name) == Some(standard.id))
            .cloned()
            .collect();
        if !owned.is_empty() {
            bundles.extend(Bundle::standard(standard.id, owned));
        } else if mcp_late && standard.id == "mcp" {
            bundles.extend(Bundle::reserved(standard.id));
        }
    }
    for tool in dormant {
        if standard_bundle_of(&tool.definition().name).is_some() {
            continue;
        }
        let name = tool.definition().name;
        match UNLISTED_TOOLS.iter().find(|(unlisted, _)| *unlisted == name) {
            Some((_, phrases)) => bundles.push(Bundle::unlisted(name, phrases, vec![tool])),
            None => bundles.push(Bundle::new(name, &[], vec![tool])),
        }
    }
    (eager, bundles)
}

/// The registry's call gate: a dormant tool that `use_tool` runs is checked as a model-issued call of its own name,
/// through the agent's tool hook (its `gate`, then its `before_call`, the order the agent uses). The outer `use_tool`
/// call is checked by the agent as usual, so a dispatched call is prompted twice when the approval mode asks.
struct HookGate(Arc<dyn ToolHook>);

impl CallGate for HookGate {
    fn before_call<'a>(
        &'a self,
        call_id: &'a str,
        name: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            self.0.gate(call_id, name, args).await?;
            self.0.before_call(call_id, name, args)
        })
    }
}

/// Whether `job` is offered: with `--tools` only when the list names it.
fn job_offered(only: Option<&[String]>) -> bool {
    only.is_none_or(|only| only.iter().any(|name| name == JOB_TOOL_NAME))
}

/// The operator's reminders (`spidair_todo::reminders`, the file the Todo tab shows) for the model of a top-level run.
///
/// Dormant, and unlisted: a prompt that speaks of reminders loads it (so does `tool_search`), and nothing that a request
/// declared before changes because this tool exists, so no session re-reads its cached prompt for it.
fn reminders_bundle(agent_dir: &Path) -> Bundle {
    let tool = spidair_todo::RemindersTool::new(spidair_todo::RemindersFile::in_dir(agent_dir));
    Bundle::unlisted(
        spidair_todo::REMINDERS_TOOL,
        &["reminder", "remind me"],
        vec![Arc::new(tool)],
    )
}

/// Gives the registry of a top-level run the dormant `job` bundle, bound to `agent`, and restores what a resumed branch
/// loaded.
///
/// `job` is dormant: the run declares no eager `job` tool (Rust's bash has no auto-background threshold, so only an
/// explicit `background: true` starts a job and the tool is rarely needed). `Bundle::new` appends the id as a trigger,
/// so the bare word `job` loads it, beside the phrases of a status check or a cancellation.
///
/// The `reminders` tool is dormant too, in a bundle `enable_tools` does not name (see [`reminders_bundle`]).
///
/// The restore of a resumed session runs after the bundles exist, so a branch that loaded `job` keeps it. It replays the
/// registry over the whole active path (see [`crate::resume_loads`]): the loads the earlier processes made, by prompt,
/// `enable_tools`, `tool_search` and compaction, in order. The agent then sends the tool changes of those loads with its
/// requests, so the first request of this process places them where the earlier process did.
fn register_job_and_restore(
    registry: &Registry,
    agent: &Agent,
    session: Option<&SharedSession>,
    agent_dir: &Path,
) -> Result<()> {
    let tool = spidair_agent::job_tool(agent);
    registry.add_bundle(Bundle::new(
        JOB_TOOL_NAME,
        &["job status", "cancel the job", "job list"],
        vec![tool],
    ));
    registry.add_bundle(reminders_bundle(agent_dir));
    match session {
        Some(shared) => restore_loads(registry, agent, shared, None),
        None => Ok(()),
    }
}

/// Brings `registry` and the tool changes `agent` sends to the state the conversation of `session` left: what it loaded, by
/// prompt, `enable_tools`, `tool_search` and compaction, each at the turn it was loaded on. Used at the start, and when the
/// running process replaces its conversation (`/new`, `/resume`, `/fork`, `/clone`, `/tree`): the loads of the conversation
/// before it are forgotten, or they would be declared in the fixed tool list of this one and move its whole cached prefix.
/// `cut_from` is the session whose conversation this one is a part of (`/tree`, `/fork`, `/clone`): what was sent for it
/// still holds (see [`spidair_types::ToolLoads::part_of`]).
pub(crate) fn restore_loads(
    registry: &Registry,
    agent: &Agent,
    session: &SharedSession,
    cut_from: Option<String>,
) -> Result<()> {
    let (id, path) = {
        let session = lock(session);
        // The outline, not the whole path: parsing every answer and output of a long session was most of its start, and the
        // largest thing a resume ever held.
        let outline = session.path_outline(&crate::resume_loads::READ_RESULTS)?;
        (session.id().to_owned(), outline)
    };
    registry.forget_loads();
    let config = agent.config();
    let native = spidair_agent::declares_mid_conversation(&config.model);
    let mut core: Vec<String> = config.tools.iter().map(|tool| tool.definition().name).collect();
    if config.job_tool {
        core.push(JOB_TOOL_NAME.into());
    }
    // The conversation it was cut from may itself be a part of an earlier one no request followed since.
    let part_of: Vec<String> = cut_from.map_or_else(Vec::new, |from| {
        let before = config.tool_loads.iter().flat_map(|loads| &loads.part_of);
        let mut ids: Vec<String> = before.filter(|id| **id != from).cloned().collect();
        ids.insert(0, from);
        ids
    });
    let mut loads = crate::resume_loads::tool_loads(&id, &path, registry, native, &core, part_of);
    if let Some(record) = &mut loads {
        crate::resume_loads::name_calls(record, &lock(session))?;
    }
    agent.set_tool_loads(loads);
    Ok(())
}

/// The refusal of the thinking level `chosen` at startup on a resumed session whose recorded level is `recorded` and whose
/// requests are fixed at `effort` on `model` (see [`resumed_effort`]; `None`: nothing is cached, any level goes). A startup
/// change has no question to ask, so one that re-reads the cached prompt is refused in every mode
/// (`spidair_rpc::level_refusal`).
fn startup_thinking_refusal(
    effort: Option<ThinkingLevel>,
    model: &Model,
    recorded: ThinkingLevel,
    chosen: ThinkingLevel,
) -> Option<String> {
    let effort = effort.filter(|_| chosen != recorded)?;
    spidair_rpc::level_refusal(model, Some(effort), recorded, chosen)
}

/// Records the model and the chosen thinking level (which the model may lack, see `spidair_rpc::sent_level`) in the session:
/// always for a new one, on change for a resumed one.
fn record_settings(
    session: &mut Session,
    resumed: Option<&Context>,
    resolved: &ResolvedModel,
    thinking: ThinkingLevel,
) -> Result<()> {
    let model = &resolved.model;
    let same_model = resumed
        .and_then(|c| c.model.as_ref())
        .is_some_and(|m| m.provider == model.provider && m.model_id == model.id);
    if !same_model {
        session.append_model_change(&model.provider, &model.id)?;
    }
    if resumed.is_none_or(|c| c.thinking_level.as_deref() != Some(thinking.as_str())) {
        session.append_thinking_level_change(thinking)?;
    }
    Ok(())
}

/// Registers the saved llama-swap entry of the spidair config file (`SPIDAIR_CONFIG`, else the usual path) and
/// refreshes its models from the server's own `GET /v1/models`, keeping the list the setup saved when it does not
/// answer (see [`Config::refresh_llama_swap`]). A broken file is logged and llama-swap is skipped.
pub(crate) async fn register_llama_swap(config: &mut Config, env: &Env) {
    let _step = spidair_types::startup_steps::waiting("the model list of the llama-swap server");
    if let Err(e) = config.refresh_llama_swap(&skills::config_path(env)).await {
        crate::external_host::say_early(&format!("llama-swap skipped: {e}"));
    }
}

/// The prompt-cache options of a run's providers: the stats they all share (the previous request, the compactions'
/// forgetting), the bust warning, and the cache retention the config asks for. A model switch builds its provider with
/// the same options, so the switched model's first request is compared with the last one before it.
pub(crate) fn cache_options(
    agent_dir: &Path,
    session: Option<bool>,
    stats: CacheStats,
    notify: Option<BustNotifier>,
) -> CacheOptions {
    CacheOptions {
        stats,
        notify: Some(logged_bust(notify, crate::ext_host::log_line)),
        long_retention: Some(long_cache_retention(agent_dir, session)),
        ..CacheOptions::default()
    }
}

/// A resumed session whose history starts with a local summary (step 4 of the self-heal ladder) sends its tools again on its
/// first request, which the process that made the summary did not send. The bust is predicted, so it is announced before that
/// request, like any predicted bust: the session was unusable before, so no question is asked.
fn announce_local_summary(notify: &BustNotifier, context: &Context) {
    // A compaction keeps the system state before its summary, so the summary is not always the first message.
    let summarised = context.messages.iter().any(
        |m| matches!(m, spidair_types::Message::CompactionSummary(c) if c.summary == spidair_types::LOCAL_SUMMARY),
    );
    if !summarised {
        return;
    }
    let chars: usize = context
        .messages
        .iter()
        .map(|m| serde_json::to_string(m).map_or(0, |s| s.len()))
        .sum();
    notify(
        &format!(
            "Prompt cache will be busted: the session was summarised locally, so its first request sends its tools again (about {} tokens will be reprocessed).",
            chars / 4
        ),
        BustCause::PrefixChange,
    );
}

/// The bust notifier of a run: every bust is appended to `spidair.log` as `cache bust: <warning text>` (the warning
/// names the cause), then shown through `notify` when there is one. The log keeps the bust where no warning is shown.
fn logged_bust(notify: Option<BustNotifier>, log: impl Fn(&str) + Send + Sync + 'static) -> BustNotifier {
    Arc::new(move |text: &str, cause: BustCause| {
        log(&format!("cache bust: {text}"));
        if let Some(notify) = &notify {
            notify(text, cause);
        }
    })
}

/// The provider for `model` with its credentials and the prompt-cache options: the bust warning and the stats the
/// compactions update. A keyless provider gets an empty key; models.json `authHeader` is not needed: OpenAI-compatible
/// APIs always get the key as a bearer token.
pub(crate) fn build_provider_with(
    model: &Model,
    auth: Option<&AuthSource>,
    cache: CacheOptions,
) -> Result<Arc<dyn Provider>> {
    build_provider_in(model, auth, cache, &crate::google_oauth::Endpoints::default(), || {
        crate::google_adc::AdcSource::from_env()
    })
}

/// [`build_provider_with`] with the Google endpoints and the ADC source it uses (tests point them at fakes). The ADC
/// source is made only for a Vertex model.
fn build_provider_in(
    model: &Model,
    auth: Option<&AuthSource>,
    cache: CacheOptions,
    google: &crate::google_oauth::Endpoints,
    adc: impl FnOnce() -> crate::google_adc::AdcSource,
) -> Result<Arc<dyn Provider>> {
    let auth = match auth {
        Some(AuthSource::ApiKey(key)) => Auth::ApiKey(key.clone()),
        Some(AuthSource::OAuthAccess { store, .. }) if model.provider == crate::google_oauth::PROVIDER => {
            Auth::Bearer(google_token(store, google)?)
        }
        Some(AuthSource::OAuthAccess {
            token,
            expires_ms,
            store,
        }) => Auth::Bearer(oauth_token(&model.provider, token, *expires_ms, store)),
        None if model.api == "google-vertex" => Auth::Bearer(adc_token(adc())?),
        None => Auth::ApiKey(Secret::default()),
    };
    spidair_provider::provider_with_cache(model, auth, cache)
}

/// Runs `future` to its end on a thread of its own with a small runtime: startup is synchronous and may run inside any
/// kind of runtime (or none), and a Google token call must finish before the first request.
fn block_on_thread<F>(future: F) -> Result<F::Output>
where
    F: Future + Send,
    F::Output: Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map(|rt| rt.block_on(future))
                    .map_err(|e| Error::Config(format!("runtime: {e}")))
            })
            .join()
            .map_err(|_| Error::Config("token task panicked".into()))?
    })
}

/// The bearer credential of the stored `google-antigravity` login: the JSON `{token, projectId}` the Code Assist
/// transport reads. An expired or expiring login is refreshed before the first request (under the store's lock); a
/// background task keeps it fresh while the process runs. No stored login is a Config error naming `/login`.
fn google_token(store: &Path, ep: &crate::google_oauth::Endpoints) -> Result<BearerToken> {
    use crate::google_oauth as g;
    let stored = g::stored(store)?
        .ok_or_else(|| Error::Config(format!("no {} login stored; run /login {}", g::PROVIDER, g::PROVIDER)))?;
    // The OAuth client is looked up once. An expired login cannot be refreshed without it (the line says what to set);
    // a valid one is used as it is and just not kept fresh.
    let google = ep.client();
    let login = if stored.tokens.expires_ms <= crate::oauth::now_ms() + 5 * 60 * 1000 {
        let google = google.as_ref().map_err(|e| Error::Config(e.to_string()))?;
        // A failed refresh keeps the stored token: the request then answers 401 with the sign-in message.
        let client = spidair_http::client().map_err(|e| Error::Config(format!("http client: {e}")))?;
        block_on_thread(g::fresh_login(&client, ep, google, store))?.unwrap_or(stored)
    } else {
        stored
    };
    let bearer = BearerToken::new(g::bearer_secret(&login));
    if let Ok(google) = google {
        g::spawn_refresher(bearer.clone(), store.to_owned(), ep.clone(), google);
    }
    Ok(bearer)
}

/// The bearer credential of the machine's Application Default Credentials, for a Vertex model: the token now (a failure
/// is an error that names `gcloud auth application-default login`), kept fresh by a background task.
fn adc_token(source: crate::google_adc::AdcSource) -> Result<BearerToken> {
    const LOGIN: &str = "gcloud auth application-default login";
    let secret = block_on_thread(source.token())?.map_err(|e| {
        let text = match e {
            Error::Config(text) => text,
            other => other.to_string(),
        };
        if text.contains(LOGIN) {
            Error::Config(format!("google-vertex: {text}"))
        } else {
            Error::Config(format!("google-vertex: {text}; run `{LOGIN}`"))
        }
    })?;
    let bearer = BearerToken::new(secret);
    crate::google_adc::spawn_adc_refresher(bearer.clone(), source);
    Ok(bearer)
}

/// The bearer token of a stored OAuth login of `provider`, kept valid while the process runs: an expired or expiring
/// login is refreshed before the first request (blocking, when a multi-thread runtime runs this), and a background
/// task refreshes it before it expires (`oauth::spawn_refresher`; also picks up a login another process refreshed).
fn oauth_token(provider: &str, token: &Secret, expires_ms: i64, store: &Path) -> BearerToken {
    let bearer = match spidair_http::client() {
        Ok(client) => BearerToken::with_renewer(
            token.clone(),
            Arc::new(crate::oauth::Renewal::new(
                client,
                store.to_owned(),
                provider.to_owned(),
                crate::oauth::TOKEN_URL.to_owned(),
            )),
        ),
        Err(_) => BearerToken::new(token.clone()),
    };
    let soon = crate::oauth::now_ms() + 5 * 60 * 1000 >= expires_ms;
    let multi = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if soon && multi {
        let fresh = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let client = spidair_http::client().map_err(|e| Error::Config(format!("http client: {e}")))?;
                crate::oauth::fresh_login(&client, crate::oauth::TOKEN_URL, store, provider).await
            })
        });
        if let Ok(login) = fresh {
            bearer.set(login.access);
        }
    }
    crate::oauth::spawn_refresher(
        bearer.clone(),
        store.to_owned(),
        provider.to_owned(),
        crate::oauth::TOKEN_URL.to_owned(),
    );
    bearer
}

/// The checkpoints of the session at `session`, for the workspace `cwd`. A store that cannot be opened costs the run its
/// `/rewind` only; the error is one line on stderr (stdout may be the rpc protocol).
fn open_rewind(session: Option<&SharedSession>, cwd: &Path) -> Option<Rewind> {
    let path = lock(session?).path().to_owned();
    match rewind::open(&path, cwd) {
        Ok(rewind) => Some(rewind),
        Err(e) => {
            crate::ext_host::log_line(&format!("checkpoints off: {e}"));
            None
        }
    }
}

/// The `swarm` prompt section of this run, or `None` when it offers no `set_swarm_mode`. Node's `subagents-tree` adds
/// the section wherever it registers the tool: it names a tool the model may only load later, so this reads `tools`
/// before they are split into the eager ones and the bundles. `leads` is the mode the session started with, as
/// `/swarm` stores it (a switch made during the session takes effect at the next start).
fn swarm_section(tools: &[Arc<dyn Tool>], leads: bool) -> Option<String> {
    tools
        .iter()
        .any(|t| t.definition().name == spidair_subagents::swarm::TOOL_NAME)
        .then(|| spidair_subagents::swarm::prompt_section(leads))
}

/// Builds the agent the arguments ask for, with its session, in the approval mode the arguments and settings give.
/// `extra` are tools besides the built-in ones (empty when there are none). `env` is the environment the build reads, a
/// fixed one for the tests. The modes call [`build_with`] with the approver they made; the restart preflight does not
/// build (it checks the session file's tail, see `restart::preflight_startup`).
#[cfg(test)]
pub(crate) fn build(args: &Args, config: &Config, cwd: &Path, extra: Vec<Arc<dyn Tool>>, env: &Env) -> Result<Built> {
    let approver = approve::approver(args, config.dir().path(), env, cwd)?;
    let budget = crate::wiring::BudgetLink::new(&config.settings().budget, &args.budget, env)?;
    build_with(
        args,
        config,
        cwd,
        env,
        extra,
        approver,
        |hook| Ok((hook, Vec::new())),
        Links {
            plan_approver: None,
            budget,
            approval: None,
            bust: None,
            cache_stats: CacheStats::default(),
            edit_baselines: None,
            notify: None,
            mcp_late: false,
            first_login: false,
        },
    )
}

/// Builds the agent with the approver the caller made (the line mode keeps it for `/approve` and passes it to its
/// children; print, line, interactive and rpc modes all start here). `extra` are the subagent and MCP tools (see
/// `subagents::tools_for_approver`). The session's checkpoints are opened here, before the agent, and their tool hook is
/// a member of the agent's hook after the approval gate. `wrap` gets the composed hook (approval gate, checkpoints,
/// command guard) and returns the hook that the plan gate calls next, in front of the user hooks: print, line,
/// interactive and rpc mode put the extensions in front of them this way (`ExtHost` forwards `gate` to the composed
/// hook, so approvals still run first). The tools `wrap` returns beside the hook are the ones the extensions offer the
/// model (`ExtHost::tools`); they join `extra`, so `--tools`, the headless filter and the bundles treat them like any
/// other tool. `links` are what the caller shares with the agent (see [`Links`]).
#[expect(
    clippy::too_many_lines,
    reason = "startup assembly: each step needs the one before it (session, checkpoints, hooks, tools, then the prompt)"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the caller's pieces (args, config, cwd, tools, approver), then the hook wrap and the links it shares"
)]
pub(crate) fn build_with(
    args: &Args,
    config: &Config,
    cwd: &Path,
    env: &Env,
    extra: Vec<Arc<dyn Tool>>,
    approver: Arc<Approver>,
    wrap: impl FnOnce(Arc<dyn ToolHook>) -> Result<(Arc<dyn ToolHook>, Vec<Arc<dyn Tool>>)>,
    links: Links,
) -> Result<Built> {
    let web = web_tools(config.dir().path(), |k| env.get(k));
    let mut session = open_session(args, config, cwd)?;
    spidair_types::startup_mark("session_open");
    let todo = todo_tool(session.as_ref())?;
    spidair_types::startup_mark("todo_state");
    // The extensions get the same list (`ExtHost::set_todo_store`), as Node's extensions read it from the branch.
    let todo_store = todo.store().clone();
    let extra: Vec<Arc<dyn Tool>> = extra
        .into_iter()
        .chain(web)
        .chain([Arc::clone(&todo) as Arc<dyn Tool>])
        .collect();
    let resumed = read_resume(session.as_ref())?;
    spidair_types::startup_mark("build_context");
    let pattern = model_pattern(args, resumed.as_ref())?;
    // The interactive screen starts without credentials too: `/login` is in it.
    let unconnected = (links.first_login && pattern.is_none())
        .then(|| config.unconnected())
        .flatten();
    let connected = unconnected.is_none();
    let resolved = match unconnected {
        Some(resolved) => resolved,
        None => config.resolve(pattern.as_deref())?,
    };
    let resumed_thinking = resumed.as_ref().and_then(|c| c.thinking_level.as_deref()?.parse().ok());
    // The levels as the model sends them: `off` on a model that always thinks is its lowest level, and a session that said
    // `off` would refuse every later change as one that turns thinking on.
    let sent = |level| spidair_rpc::sent_level(&resolved.model, level);
    let chosen = args.thinking.or(resumed_thinking).unwrap_or(resolved.thinking);
    let thinking = sent(chosen);
    let recorded = sent(resumed_thinking.unwrap_or(resolved.thinking));
    // Read before `record_settings` below adds this start's own entries.
    let effort = resumed
        .as_ref()
        .zip(session.as_ref())
        .and_then(|(context, s)| resumed_effort(context, s.after_last_reply(), &resolved.model));
    if let Some(message) = startup_thinking_refusal(effort, &resolved.model, recorded, thinking) {
        return Err(Error::Config(message));
    }
    let session_id = session.as_ref().map_or_else(ids::new_session_id, |s| s.id().to_owned());
    let mut extra = extra;
    // Nobody chose the model of a start without credentials: a resume must not find it.
    if let Some(s) = session.as_mut().filter(|_| connected) {
        record_settings(s, resumed.as_ref(), &resolved, chosen)?;
    }
    spidair_types::startup_mark("settings");
    let session = session.map(|s| Arc::new(Mutex::new(s)));
    extra.extend(inbox::tools(session.as_ref()));
    // The recall tool reads the session the conversation is in now: a switch in the process moves it too.
    if let Some(shared) = &session {
        let source = Arc::clone(shared);
        extra.push(Arc::new(RecallTool::following(Arc::new(move || {
            lock(&source).path().to_owned()
        }))));
    }
    spidair_types::startup_mark("inbox_tools");
    let rewind = open_rewind(session.as_ref(), cwd);
    spidair_types::startup_mark("rewind");
    let mut checkpoints: Vec<Arc<dyn ToolHook>> = rewind.as_ref().map(|r| r.hook.clone()).into_iter().collect();
    checkpoints.extend(links.edit_baselines);
    // The interactive screen's dialog answers the gate when the caller gives one; otherwise the line bridge or none.
    let approval = links.approval.or_else(|| approve::bridge(args));
    // The guard's questions that nobody can answer (away mode) are filed in the session's Inbox.
    let inbox = session.as_ref().map(|shared| {
        let shared = Arc::clone(shared);
        Arc::new(move |text: String| lock(&shared).record_question(text)) as InboxSink
    });
    // A subagent child (spawn depth above 0) may not start a whole test suite (`test.unfiltered-suite`).
    let child = crate::subagents::spawn_depth(env) > 0;
    let command = composed_hook(cwd, child, approver, approval, inbox, checkpoints);
    // The secret guard's settings, and once what is wrong with their files.
    for problem in crate::guard_settings::follow(&command, env, cwd) {
        spidair_types::startup_notice(&problem);
    }
    let (guard, hook_tools) = wrap(Arc::clone(&command) as Arc<dyn ToolHook>)?;
    extra.extend(hook_tools);
    let settings = config.settings();
    // The restricted role comes from the `<active_agent>` tag in the prompt the runner passed: the same text that
    // `base_prompt` replaces the default with (see below).
    let role_gate = RoleBashGate::for_prompt(args.system_prompt.as_deref().or(args.append_system_prompt.as_deref()))
        .map(|gate| Arc::new(gate) as Arc<dyn ToolHook>);
    let wiring = Wiring::new(Parts {
        screen: links.notify.clone(),
        hooks: settings.hooks.clone(),
        cwd: cwd.to_path_buf(),
        session_id: session_id.clone(),
        plan_on: crate::restart::plan_at_start(crate::restart::start_value).unwrap_or(args.plan || settings.plan_mode),
        guard,
        command,
        role_gate,
        plan_approver: links.plan_approver,
        link: links.budget,
        price: known_price(&resolved.model.cost),
        verify: VerifyParts {
            headless: prompt::is_headless(config.profile().as_deref()),
            // Print and json runs have no UI; rpc has one (its dialogs go over RPC), as in Node's `hasUI`.
            has_ui: !args.print_mode(),
            settings: read_verify_settings(config.dir().path()),
            session: session.clone(),
        },
    });
    extra.push(Arc::clone(&wiring.propose));
    spidair_types::startup_mark("wiring");
    // The usage service answers `usage-wait` and now also backs the `usage` tool: the model reads the same report
    // `/usage` shows (the view itself stays the user's).
    let usage_service =
        usage_host::service(config.dir().path()).map_err(|e| Error::Config(format!("http client: {e}")))?;
    extra.push(Arc::new(crate::usage_tool::UsageTool::new(Arc::clone(&usage_service))));
    let tools = select_tools(args.tools.as_deref(), extra)?;
    // The headless profile offers only its tools and loads no registry (Node: lazy tools are not loaded there).
    let headless = prompt::is_headless(config.profile().as_deref());
    let tools = if headless {
        headless_tools(tools, wiring.plan_mode().enabled())
    } else {
        tools
    };
    // Dormant bundles apply to a top-level run only. `--tools` runs and subagent children (depth from the environment)
    // declare every tool they are offered, as before, so they get no registry.
    let top = !headless && args.tools.is_none() && crate::subagents::spawn_depth(env) == 0;
    let swarm = swarm_section(&tools, session.as_ref().is_some_and(|s| lock(s).leads_mode()));
    let tools = if top {
        with_mode_gated(tools, run_mode(args))
    } else {
        tools
    };
    let (tools, bundles) = if top {
        split_dormant(tools, links.mcp_late)
    } else {
        (tools, Vec::new())
    };
    let lazy = top.then(|| {
        let gate: Arc<dyn CallGate> = Arc::new(HookGate(Arc::clone(&wiring.tool_hook)));
        let registry = Registry::new(Vec::new(), bundles, Some(gate));
        // Plan mode declares `propose_plan` while it is on: from the first request when it starts on (--plan, the setting),
        // and from the next request when it is turned on later. Its bundle counts as loaded while planning.
        let plan = wiring.plan_mode();
        if let Some(id) = standard_bundle_of(spidair_plan::PROPOSE_PLAN) {
            registry.declare_while(id, Arc::new(move || plan.enabled()));
        }
        registry
    });
    // A run with a lazy registry declares no `job` tool of its own: `job` is dormant there (see below). `--tools` runs
    // and subagent children (no registry) still get it eagerly, as before.
    let job_tool = !headless && lazy.is_none() && job_offered(args.tools.as_deref());
    let mut names: Vec<String> = tools.iter().map(|t| t.definition().name).collect();
    if job_tool {
        names.push(JOB_TOOL_NAME.to_owned());
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    // The stats are shared with the compactions below: a compaction forgets the previous request (see `cache_notice`).
    let cache = links.cache_stats.clone();
    let session_long = session.as_ref().and_then(|s| lock(s).cache_retention());
    if let Some(context) = resumed.as_ref() {
        announce_local_summary(&logged_bust(links.bust.clone(), crate::ext_host::log_line), context);
    }
    let provider = build_provider_with(
        &resolved.model,
        resolved.auth.as_ref(),
        cache_options(config.dir().path(), session_long, cache.clone(), links.bust.clone()),
    )?;
    let mut cfg = AgentConfig::new(provider, resolved.model.clone());
    // Off: a limit ends the run at once, inside the request and after it.
    cfg.longest_wait = config.settings().longest_wait();
    cfg.usage_wait = cfg.longest_wait.is_some();
    cfg.usage_source = Some(Arc::new(usage_host::Windows(usage_service)));
    let control = Arc::new(spidair_skills::Control::open(config.dir().path()));
    let base = BasePrompt {
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        headless,
        swarm,
        no_context_files: args.child.no_context_files,
        agent_dir: config.dir().path().to_path_buf(),
        env: env.clone(),
        replaced: args.system_prompt.clone(),
        appended: args.append_system_prompt.clone(),
        control: Arc::clone(&control),
        built: Arc::new(Mutex::new(None)),
    };
    let base_prompt = base.text(cwd);
    cfg.lazy_tools.clone_from(&lazy);
    cfg.system_prompt = wiring.system_prompt(&base_prompt, &cfg);
    wiring.tools_chosen(&tools);
    cfg.tools = tools;
    cfg.job_tool = job_tool;
    // A job that ends this soon (a search whose backends all refuse at once, a short browser script) is answered
    // inline: the receipt, then a `job wait` and a delivery cost the model two steps for a result it could have had.
    // SPIDAIR_JOB_GRACE_MS overrides it (0: every job returns its receipt at once, as the job tests need).
    cfg.job_grace = std::time::Duration::from_millis(
        env.get("SPIDAIR_JOB_GRACE_MS")
            .and_then(|v| v.parse().ok())
            .unwrap_or(1500),
    );
    cfg.thinking = thinking;
    // The session id the providers key on (`x-opencode-session`, cache affinity). Without a session file (--no-session,
    // print runs) `session` is None, and taking None here dropped the header OpenCode's router requires — the run then
    // failed with `400 MissingSessionID`. The id already exists (it is generated above); keep it.
    cfg.session_id = Some(
        session
            .as_ref()
            .map_or_else(|| session_id.clone(), |s| lock(s).id().to_owned()),
    );
    // Set with the id: a run without a session file has nothing to `/resume`, and its jobs' notices say so.
    cfg.saved = session.is_some();
    cfg.cwd = cwd.to_path_buf();
    cfg.tool_hook = Some(Arc::clone(&wiring.tool_hook));
    cfg.lifecycle_hooks.clone_from(&wiring.lifecycle);
    // Compaction needs a session file. The headless profile gets the compaction-guard port (no model, Pi's threshold,
    // the 4-response churn guard: `compact_headless`); the interactive profile keeps pi-vcc (`HostCompaction`).
    if let Some(shared) = session.as_ref() {
        let settings = config.settings().compaction.clone();
        let host = if headless {
            let guard = HeadlessCompaction::new(shared.clone(), settings);
            cfg.lifecycle_hooks.push(guard.hook());
            Arc::new(guard) as Arc<dyn Compaction>
        } else {
            Arc::new(HostCompaction::new(shared.clone(), settings)) as Arc<dyn Compaction>
        };
        cfg.compaction = Some(skills::after_compaction(
            cache_notice::after_compaction(host, cache),
            Arc::clone(&control),
        ));
    }
    cfg.notify = links.notify;
    let agent = Agent::new(cfg);
    agent.set_thinking_as(chosen, thinking);
    if let Some(registry) = &lazy {
        register_job_and_restore(registry, &agent, session.as_ref(), config.dir().path())?;
    }
    spidair_types::startup_mark("job_restore");
    if let Some(ctx) = resumed {
        // The request effort the resumed conversation's last request sent: its cached prefix holds on the next request.
        agent.replace_messages(ctx.messages);
        agent.set_request_thinking(effort);
    }
    spidair_types::startup_mark("agent_messages");
    wiring.session_start();
    Ok(Built {
        agent,
        session,
        rewind,
        wiring,
        base_prompt,
        base,
        todo: todo_store,
        control,
    })
}

/// The system prompt of this run: Pi's default sections for `tools` in `cwd`, the headless profile's edits, and the
/// skills listing the launcher's Pi would carry.
fn prompt_sections(
    tools: &[&str],
    cwd: &Path,
    context: &[prompt::ContextFile],
    date: &str,
    headless: bool,
    listing: Option<String>,
) -> prompt::SystemPrompt {
    let mut sections = prompt::default_prompt(tools, cwd, context, date);
    if headless {
        // Node's headless profile loads no rich-markdown extension (config/profiles.json), so it gets no diagram hint
        // (extensions/rich-markdown/index.ts:3-4, :8: the hint is interactive only).
        sections = prompt::lean(sections);
    } else {
        sections.set_section("diagrams", spidair_tui::panel::diagram::PROMPT_HINT);
    }
    // With skill injection off, the prompt lists the skills the launcher gives Pi (`<skills>`, Pi's
    // `formatSkillsForPrompt`): a model that sees no list has to guess one exists. Node's skill-inject empties the
    // listing when it is on, and the matched skill's text then follows the prompt instead (`skills::Skills`).
    if let Some(listing) = listing {
        sections.set_section("skills", listing);
    }
    // The operator's rules go into every run's prompt, the headless one included (see `prompt::OPERATOR_RULES`).
    sections.set_section(prompt::OPERATOR_RULES_SECTION, prompt::OPERATOR_RULES);
    sections
}

/// What the run's system prompt is made of besides the folder: the tool names, the swarm section, the context files
/// (read from the folder), and the prompt the arguments replace or extend. A switch to another folder rebuilds the text
/// for that folder with [`BasePrompt::text`].
#[derive(Clone)]
pub(crate) struct BasePrompt {
    names: Vec<String>,
    headless: bool,
    swarm: Option<String>,
    no_context_files: bool,
    agent_dir: PathBuf,
    env: Env,
    replaced: Option<String>,
    appended: Option<String>,
    /// The run's skill switches: the listing of the system prompt follows them.
    control: Arc<spidair_skills::Control>,
    /// The folder the last text was built for, with the date and context files it was built from.
    built: Arc<Mutex<Option<PromptInputs>>>,
}

/// The inputs of a base prompt read from the disk or the clock, as the last build read them.
#[derive(Clone)]
struct PromptInputs {
    folder: PathBuf,
    today: String,
    context: Vec<prompt::ContextFile>,
}

impl BasePrompt {
    /// The date and the context files of a prompt in `cwd`: those of the last build for `cwd`, else read now and kept.
    fn inputs(&self, cwd: &Path) -> (String, Vec<prompt::ContextFile>) {
        let mut built = self.built.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(last) = built.as_ref().filter(|last| last.folder == cwd) {
            return (last.today.clone(), last.context.clone());
        }
        let context = if self.no_context_files {
            Vec::new()
        } else {
            prompt::load_context_files(cwd, &self.agent_dir)
        };
        let fresh = PromptInputs {
            folder: cwd.to_path_buf(),
            today: ids::now_iso()[..10].to_owned(),
            context,
        };
        let inputs = (fresh.today.clone(), fresh.context.clone());
        *built = Some(fresh);
        inputs
    }

    /// The run's skill switches (`/skills`).
    pub(crate) fn control(&self) -> &Arc<spidair_skills::Control> {
        &self.control
    }

    /// The skills a run in `cwd` injects (see `Skills::for_profile`).
    pub(crate) fn skills(&self, cwd: &Path) -> Option<skills::Skills> {
        skills::Skills::for_profile(
            &self.env,
            cwd,
            skills::current_root(&self.env).as_deref(),
            self.headless,
            &self.control,
        )
    }

    /// The system prompt for a run in `cwd`: Pi's default sections for the folder, or the prompt the arguments give.
    ///
    /// A rebuild for the folder of the last build keeps that build's date and context files, so a compaction's rebuild
    /// changes the skills listing and nothing else. An edited `AGENTS.md` or a new day is read at the next session or
    /// folder change.
    pub(crate) fn text(&self, cwd: &Path) -> String {
        let (today, context) = self.inputs(cwd);
        let names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        let listing = skills::prompt_listing(
            &self.env,
            cwd,
            skills::current_root(&self.env).as_deref(),
            &self.control,
        );
        let mut sections = prompt_sections(&names, cwd, &context, &today, self.headless, listing);
        if let Some(swarm) = &self.swarm {
            sections.set_section("swarm", swarm.clone());
        }
        let default = sections.text();
        match (&self.replaced, &self.appended) {
            // A prompt that replaces the default sections still carries the operator rules.
            (Some(replaced), _) => format!("{replaced}\n\n{}", prompt::operator_rules_text()),
            (None, Some(extra)) => format!("{default}\n\n{extra}"),
            (None, None) => default,
        }
    }
}

#[cfg(test)]
mod google_tests;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;
    use serde_json::json;
    use spidair_lazy::{ENABLE_TOOL, TOOL_SEARCH, argument_problems};
    use spidair_subagents::runner::Runner;
    use spidair_subagents::settings::Settings;
    use spidair_types::{ToolDef, without_nulls};

    use super::*;

    #[test]
    fn a_startup_level_change_the_resumed_effort_cannot_take_is_refused() {
        let model = Model {
            provider: "deepseek".into(),
            id: "deepseek-v4".into(),
            reasoning: true,
            ..Model::default()
        };
        let refusal = |effort, chosen| startup_thinking_refusal(effort, &model, ThinkingLevel::Medium, chosen);
        let sent = Some(ThinkingLevel::Medium);
        let refused = refusal(sent, ThinkingLevel::High);
        assert!(
            refused
                .as_deref()
                .is_some_and(|m| m.contains("cannot change the thinking level mid-session")),
            "{refused:?}"
        );
        assert_eq!(
            refusal(sent, ThinkingLevel::Medium),
            None,
            "the same level is not a change"
        );
        assert_eq!(refusal(None, ThinkingLevel::High), None, "no request fixed the effort");
        // Off removes the reasoning parameter: refused on a model that takes any other change too.
        let mut markers = model.clone();
        markers.api = "anthropic-messages".into();
        markers.compat = Some(serde_json::json!({"supportsMidConvoEffort": true}));
        let on_markers = |chosen| startup_thinking_refusal(sent, &markers, ThinkingLevel::Medium, chosen);
        assert_eq!(on_markers(ThinkingLevel::High), None);
        assert!(on_markers(ThinkingLevel::Off).is_some_and(|m| m.contains("turned off")));
    }

    #[test]
    fn a_bust_is_logged_as_a_cache_bust_line_with_or_without_a_warning() {
        let logged: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink = Arc::clone(&logged);
        let warned: Arc<Mutex<Vec<String>>> = Arc::default();
        let shown = Arc::clone(&warned);
        let text =
            "Prompt cache will be busted: message 4 of 6 (system) changed. About 900 tokens will be reprocessed.";
        let with_warning = logged_bust(
            Some(Arc::new(move |t: &str, _: BustCause| {
                shown.lock().unwrap().push(t.to_owned());
            })),
            move |line: &str| sink.lock().unwrap().push(line.to_owned()),
        );
        with_warning(text, BustCause::PrefixChange);
        assert_eq!(*warned.lock().unwrap(), [text.to_owned()], "the warning is still shown");
        let sink = Arc::clone(&logged);
        let without_warning = logged_bust(None, move |line: &str| sink.lock().unwrap().push(line.to_owned()));
        without_warning(text, BustCause::PrefixChange);
        let expected = format!("cache bust: {text}");
        assert_eq!(*logged.lock().unwrap(), [expected.clone(), expected]);
    }

    #[test]
    fn the_main_session_caches_for_an_hour_unless_told_otherwise() {
        assert!(long_retention(None, None, &Value::Null), "absent: 1 h");
        assert!(long_retention(
            None,
            None,
            &json!({"cache-control": {"retention": "long"}})
        ));
        assert!(!long_retention(
            None,
            None,
            &json!({"cache-control": {"retention": "short"}})
        ));
        // `long` in the environment (the launcher's copy of the setting, or the operator's) goes before the file.
        assert!(long_retention(
            Some("long"),
            None,
            &json!({"cache-control": {"retention": "short"}})
        ));
        assert!(long_retention(Some("long"), None, &Value::Null));
        assert!(!long_retention(Some("short"), None, &Value::Null));
    }

    #[test]
    fn a_session_choice_beats_the_setting_but_not_the_short_pin() {
        let short = json!({"cache-control": {"retention": "short"}});
        let long = json!({"cache-control": {"retention": "long"}});
        assert!(long_retention(None, Some(true), &short), "the session's 1 h");
        assert!(!long_retention(None, Some(false), &long), "the session's 5 min");
        assert!(
            !long_retention(Some("long"), Some(false), &long),
            "the launcher's long is not a pin"
        );
        assert!(
            !long_retention(Some("short"), Some(true), &long),
            "the child's pin holds over a session choice"
        );
    }

    /// The names of the tools `--tools` leaves (`only`), with the mode's `subagent` tool offered.
    fn names(only: Option<&[String]>) -> Result<Vec<String>> {
        let runner = Runner::new(
            Settings::default(),
            Vec::new(),
            PathBuf::from("runs"),
            PathBuf::from("."),
            0,
            None,
        );
        let extra = spidair_subagents::tool::tools(runner, false);
        Ok(select_tools(only, extra)?.iter().map(|t| t.definition().name).collect())
    }

    #[test]
    fn the_mode_tools_are_offered_unless_tools_leaves_them_out() {
        let all = names(None).unwrap();
        assert!(
            all.contains(&"read".to_owned()) && all.contains(&"subagent".to_owned()),
            "{all:?}"
        );

        let only_read = names(Some(&["read".to_owned()])).unwrap();
        assert_eq!(only_read, ["read"], "--tools without subagent leaves it out");

        let only_subagent = names(Some(&["subagent".to_owned()])).unwrap();
        assert_eq!(only_subagent, ["subagent"]);
    }

    #[test]
    fn without_mode_tools_subagent_is_accepted_but_not_offered() {
        let tools = select_tools(None, Vec::new()).unwrap();
        assert!(tools.iter().all(|t| t.definition().name != SUBAGENT_TOOL));
        assert!(
            select_tools(Some(&[SUBAGENT_TOOL.to_owned()]), Vec::new())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn tools_flag_accepts_mcp_names_whether_or_not_a_broker_offers_them() {
        let only = ["read".to_owned(), "mcp__gone__echo".to_owned()];
        let names: Vec<String> = select_tools(Some(&only), Vec::new())
            .unwrap()
            .iter()
            .map(|t| t.definition().name)
            .collect();
        assert_eq!(names, ["read"], "the MCP name is kept out but does not fail the child");
        let bad = ["teleport".to_owned()];
        assert!(select_tools(Some(&bad), Vec::new()).is_err());
    }

    #[test]
    fn ask_user_question_is_accepted_and_offered_only_when_passed() {
        use tokio::sync::mpsc::unbounded_channel;
        let only = ["ask_user_question".to_owned()];
        assert!(
            select_tools(Some(&only), Vec::new()).unwrap().is_empty(),
            "a child drops it silently"
        );
        let all = select_tools(None, Vec::new()).unwrap();
        assert!(all.iter().all(|t| t.definition().name != spidair_ask::TOOL_NAME));
        let ask = Arc::new(spidair_ask::tool(unbounded_channel().0)) as Arc<dyn Tool>;
        let offered = select_tools(Some(&only), vec![ask]).unwrap();
        assert_eq!(offered.len(), 1);
    }

    /// One anthropic-messages model `anth/claude-test`: the config the tests build agents with (no request is sent).
    const MODELS_JSON: &str = r#"{"providers": {
        "anth": {"baseUrl": "http://127.0.0.1:9", "api": "anthropic-messages", "apiKey": "[REDACTED:Generic Password Field]",
                 "models": [{"id": "claude-test", "name": "Claude test", "contextWindow": 200000}]}}}"#;

    /// The built agent of a headless run that passes `flag prompt` (no session, so nothing is written). The temp dir
    /// is returned so that it lives as long as the agent.
    fn built_with_prompt(flag: &str, prompt: &str) -> (Built, tempfile::TempDir) {
        use spidair::config::{AgentDir, Config, Env};
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("models.json"), MODELS_JSON).expect("models.json");
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let config = Config::load(AgentDir::new(dir.path()), env.clone()).expect("config");
        let args = Args::try_parse_from(["spidair", "--no-session", flag, prompt]).expect("args");
        let built = build(&args, &config, dir.path(), Vec::new(), &env).expect("build");
        (built, dir)
    }

    #[tokio::test]
    async fn a_lead_child_is_refused_the_bash_its_policy_does_not_allow() {
        let lead = "<active_agent name=\"spidair-lead\"/>\n\nYou lead one area.";
        let (built, _dir) = built_with_prompt("--append-system-prompt", lead);
        let hook = &built.wiring.tool_hook;
        let sed = json!({"command": "sed -i s/a/b/ f"});
        let refusal = "bash is restricted for role spidair-lead: program: sed is not an allowed command.";
        let err = hook.before("bash", &sed).expect_err("the role gate refuses in before");
        assert!(err.contains(refusal), "{err}");
        let err = hook
            .gate("id", "bash", &sed)
            .await
            .expect_err("and in gate, before the approval prompt");
        assert!(err.contains(refusal), "{err}");
        assert!(hook.before("bash", &json!({"command": "git status"})).is_ok());
        assert!(hook.before("write", &json!({"path": "f", "content": "x"})).is_ok());
    }

    #[test]
    fn a_worker_child_is_not_refused_by_the_role_gate() {
        let worker = "<active_agent name=\"spidair-worker\"/>\n\nYou do one task.";
        let (built, _dir) = built_with_prompt("--append-system-prompt", worker);
        assert!(
            built
                .wiring
                .tool_hook
                .before("bash", &json!({"command": "sed -i s/a/b/ f"}))
                .is_ok()
        );
    }

    /// The agent `build` makes in an environment of `vars` (print mode, no session), and the temp dir it lives in.
    fn built_in_env(vars: &[(&str, &str)]) -> (Built, tempfile::TempDir) {
        use spidair::config::{AgentDir, Config, Env};
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("models.json"), MODELS_JSON).expect("models.json");
        let env = Env::fixed(vars.iter().copied());
        let config = Config::load(AgentDir::new(dir.path()), env.clone()).expect("config");
        let args = Args::try_parse_from(["spidair", "--no-session", "--print", "hi"]).expect("args");
        let built = build(&args, &config, dir.path(), Vec::new(), &env).expect("build");
        (built, dir)
    }

    #[test]
    fn a_subagent_child_is_blocked_from_a_whole_suite_run() {
        let suite = json!({"command": "cargo test"});
        let (child, _child_dir) = built_in_env(&[("SPIDAIR_SUBAGENT_DEPTH", "1")]);
        let err = child
            .wiring
            .tool_hook
            .before("bash", &suite)
            .expect_err("a child at depth 1 may not start the whole suite");
        assert!(err.contains("test.unfiltered-suite"), "{err}");
        let (main, _main_dir) = built_in_env(&[]);
        assert!(main.wiring.tool_hook.before("bash", &suite).is_ok());
    }

    /// The agent `build` makes for `profile` (None: unset) with the arguments `args`, and the temp dir it lives in.
    fn built_for(profile: Option<&str>, args: &[&str]) -> (Built, tempfile::TempDir) {
        use spidair::config::{AgentDir, Config, Env};
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("models.json"), MODELS_JSON).expect("models.json");
        let env = Env::fixed(std::iter::empty::<(&str, &str)>());
        let mut config = Config::load(AgentDir::new(dir.path()), env.clone()).expect("config");
        config.set_profile(profile.map(str::to_owned));
        let args = Args::try_parse_from(std::iter::once("spidair").chain(args.iter().copied())).expect("args");
        let built = build(&args, &config, dir.path(), Vec::new(), &env).expect("build");
        (built, dir)
    }

    /// The names of the tools the agent of `built` offers the model (its `job` tool included).
    fn offered(built: &Built) -> Vec<String> {
        let cfg = built.agent.config();
        let mut names: Vec<String> = cfg.tools.iter().map(|t| t.definition().name).collect();
        if cfg.job_tool {
            names.push(JOB_TOOL_NAME.to_owned());
        }
        names
    }

    /// The session file arguments: a new session in `dir`, so the agent gets a session (and compaction).
    fn session_args(dir: &Path) -> [String; 2] {
        ["--session".to_owned(), dir.join("s.jsonl").display().to_string()]
    }

    #[test]
    fn headless_offers_exactly_read_bash_edit_write() {
        let (built, _dir) = built_for(Some("headless"), &["--no-session", "-p", "hi"]);
        // `todo` rides along: a headless run keeps its task list, so its parent's Todo tab has something to show.
        assert_eq!(offered(&built), ["read", "bash", "edit", "write", "todo", "usage"]);
        let cfg = built.agent.config();
        assert!(cfg.lazy_tools.is_none(), "no lazy registry in headless");
        assert!(!cfg.job_tool, "no job tool in headless");
        assert!(
            !cfg.system_prompt.contains("- grep:"),
            "the prompt lists only the offered tools"
        );
        assert!(!cfg.system_prompt.contains("- ls:"));
    }

    #[test]
    fn headless_with_a_session_keeps_todo_and_drops_recall() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = session_args(dir.path());
        let args = ["-p", "hi", session[0].as_str(), session[1].as_str()];
        let (built, _dir) = built_for(Some("headless"), &args);
        // `todo` stays (a headless run records its own task list); `recall` does not (it is an interactive tool).
        assert_eq!(offered(&built), ["read", "bash", "edit", "write", "todo", "usage"]);
        assert!(
            built.agent.config().compaction.is_some(),
            "the headless guard runs with a session"
        );
    }

    #[test]
    fn headless_without_a_session_has_no_compaction() {
        let (built, _dir) = built_for(Some("headless"), &["--no-session", "-p", "hi"]);
        assert!(
            built.agent.config().compaction.is_none(),
            "no session file, no compaction"
        );
    }

    #[test]
    fn headless_keeps_propose_plan_only_when_plan_mode_is_on() {
        let (off, _dir) = built_for(Some("headless"), &["--no-session", "-p", "hi"]);
        assert!(!offered(&off).contains(&spidair_plan::PROPOSE_PLAN.to_owned()));
        let (on, _dir) = built_for(Some("headless"), &["--no-session", "-p", "hi", "--plan"]);
        assert_eq!(
            offered(&on),
            ["read", "bash", "edit", "write", "todo", "usage", "propose_plan"]
        );
    }

    #[test]
    fn the_interactive_request_is_the_four_core_tools_and_the_entry_points() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = session_args(dir.path());
        let args = [session[0].as_str(), session[1].as_str()];
        for profile in [None, Some("interactive")] {
            let (built, _dir) = built_for(profile, &args);
            // The offered list is the core tools plus the always-declared ones: `ls`, `grep` and `find` are folded into
            // `bash`, `todo` is always declared as in Node, the inbox tools are always declared with a session, and `job`
            // is dormant in a run with a registry.
            assert_eq!(
                offered(&built),
                ["read", "bash", "write", "edit", "todo", "answer", "ask", "progress"],
                "{profile:?}"
            );
            // The request carries the eager tools of the agent plus what the registry declares: the two lazy tools
            // (`use_tool` too, unless the model takes native tool changes), and nothing dormant.
            let cfg = built.agent.config();
            assert!(!cfg.job_tool, "{profile:?}: job is dormant, not eager");
            let registry = cfg.lazy_tools.as_ref().expect("the lazy registry stays");
            // The request is the eager tools of the agent (`todo` among them: always declared, as in Node), then what
            // the registry declares: the two entry points and `use_tool` (a registry whose core is empty; the tools
            // above are the agent's own).
            let mut declared: Vec<String> = names_of(&cfg.tools);
            declared.extend(registry.declared_tools(false).iter().map(|t| t.definition().name));
            assert_eq!(
                declared,
                [
                    "read",
                    "bash",
                    "write",
                    "edit",
                    "todo",
                    "answer",
                    "ask",
                    "progress",
                    TOOL_SEARCH,
                    ENABLE_TOOL,
                    spidair_lazy::USE_TOOL
                ],
                "{profile:?}"
            );
            for name in [
                "ls",
                "grep",
                "find",
                JOB_TOOL_NAME,
                "propose_plan",
                "ask_user_question",
                "gemini_answer",
                "codex_answer",
                "recall",
                "set_swarm_mode",
            ] {
                assert!(
                    !declared.iter().any(|n| n == name),
                    "{profile:?}: {name} is declared in {declared:?}"
                );
            }
            assert!(
                cfg.compaction.is_some(),
                "{profile:?}: compaction stays on with a session"
            );
        }
    }

    #[test]
    fn headless_tool_filter_keeps_the_four_in_order() {
        let all = named(&[
            "grep",
            "write",
            "read",
            "todo",
            "edit",
            "bash",
            "ls",
            "propose_plan",
            "web_search",
        ]);
        // The four file, shell and edit tools, then `todo`: a headless run records a task list too, so the session
        // that spawned it (a lead, the TUI) has one to show.
        assert_eq!(
            names_of(&headless_tools(all, false)),
            ["read", "bash", "edit", "write", "todo"]
        );
        let with_plan = headless_tools(named(&["propose_plan", "read"]), true);
        assert_eq!(names_of(&with_plan), ["read", "propose_plan"]);
    }

    /// A tool that only has a name (the split and the gate do not run it).
    struct Named(&'static str);

    impl Tool for Named {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: self.0.into(),
                ..Default::default()
            }
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(std::future::ready(Ok(ToolOutcome::Done(ToolOutput::text(
                String::new(),
            )))))
        }
    }

    fn named(names: &[&'static str]) -> Vec<Arc<dyn Tool>> {
        names
            .iter()
            .map(|name| Arc::new(Named(name)) as Arc<dyn Tool>)
            .collect()
    }

    fn names_of(tools: &[Arc<dyn Tool>]) -> Vec<String> {
        tools.iter().map(|t| t.definition().name).collect()
    }

    /// Node's `subagents-tree` writes the `swarm` prompt section wherever it registers `set_swarm_mode`; a run that
    /// offers no such tool (a headless one, `--tools read`) has no section, so it never names a switch it cannot make.
    #[test]
    fn the_swarm_section_follows_the_tool_and_names_the_mode_the_session_started_with() {
        let with = swarm_section(&named(&["read", "set_swarm_mode"]), false).expect("a section");
        assert_eq!(
            with,
            spidair_subagents::swarm::prompt_section(false),
            "the section is Node's hint and the mode, unchanged"
        );
        assert!(with.contains("Subagent topology for this session is configurable via set_swarm_mode"));
        assert!(with.ends_with("Current session swarm mode: Simple (3 layers, no leads)."));
        assert!(
            swarm_section(&named(&["read", "set_swarm_mode"]), true)
                .expect("a section")
                .ends_with("Current session swarm mode: Leads ON (4 layers).")
        );
        assert_eq!(swarm_section(&named(&["read", "bash"]), false), None);
    }

    /// The `document` tool (pdf-agent) costs no cache: it is dormant, `enable_tools` does not name it (so no declaration a
    /// session sent changes for it), and a prompt that speaks of a PDF loads it.
    #[test]
    fn the_document_tool_is_on_no_menu_and_a_prompt_about_a_pdf_loads_it() {
        let (eager, bundles) = split_dormant(named(&["read", "bash", "job", "document"]), false);
        assert_eq!(names_of(&eager), ["read", "bash"]);
        let registry = Registry::new(eager, bundles, None);
        let menu = registry
            .declared_tools(false)
            .iter()
            .map(|tool| tool.definition())
            .find(|def| def.name == "enable_tools")
            .expect("enable_tools");
        let menu = serde_json::to_string(&menu).expect("json");
        assert!(menu.contains("job") && !menu.contains("document"), "{menu}");
        registry.on_prompt("open the PDF of chapter 2").expect("a load");
        assert_eq!(registry.loaded_bundles(), ["document"]);
    }

    /// `propose_edit` is not on the menu either, and loading it leaves what `document` declares as it was.
    #[test]
    fn the_propose_tool_is_on_no_menu_and_a_prompt_about_a_thesis_loads_it_beside_document() {
        let (eager, bundles) = split_dormant(named(&["read", "job", "document", "propose_edit"]), false);
        let registry = Registry::new(eager, bundles, None);
        let menu = registry
            .declared_tools(false)
            .iter()
            .map(|tool| tool.definition())
            .find(|def| def.name == "enable_tools");
        let menu = serde_json::to_string(&menu).expect("json");
        assert!(!menu.contains("propose_edit"), "{menu}");
        registry.on_prompt("fix this sentence in my thesis").expect("a load");
        assert_eq!(registry.loaded_bundles(), ["document", "propose_edit"]);
    }

    /// Review of 30 Dec, M4: his own words did not load the tool.
    #[test]
    fn the_operators_everyday_words_load_the_document_tool_and_talk_of_code_does_not() {
        let loads = |prompt: &str| {
            let (eager, bundles) = split_dormant(named(&["read", "document"]), false);
            Registry::new(eager, bundles, None).on_prompt(prompt).is_some()
        };
        for said in [
            "open the report in the canvas tab",
            "highlight the sentence about energy in my thesis",
            "mark this sentence in the report and zoom to it",
            "Open my thesis and go to page 4",
            "Can you highlight this sentence?",
            "mark that in green",
            "show me the next sentence",
            "zoom out a bit",
        ] {
            assert!(loads(said), "{said}");
        }
        for said in [
            "fix the failing test",
            "write a report on the build",
            "rename the function",
        ] {
            assert!(!loads(said), "{said}");
        }
    }

    #[test]
    fn bundle_of_names_the_table_bundles_and_every_other_tool_its_own() {
        for (name, bundle) in [
            // The four file, shell and edit tools: never dormant. `ls`, `grep` and `find` are folded into `bash` and
            // never offered, so only the offered names are asserted here.
            ("read", None),
            ("bash", None),
            ("edit", None),
            ("write", None),
            // `job` is dormant now: Rust's bash has no auto-background threshold (Node's `bg-jobs` backgrounds a
            // command still running after 30 s; the port only on an explicit `background: true`), so the agent's
            // own `job` tool rides a bundle of its own, whose id is the bare word `job`.
            ("job", Some("job")),
            // The standard bundles of the lazy table.
            ("subagent", Some("subagent")),
            ("contact_supervisor", Some("subagent")),
            ("web_search", Some("web")),
            ("gemini_answer", Some("web")),
            ("codex_answer", Some("web")),
            ("fetch_content", Some("web")),
            ("get_search_content", Some("web")),
            // `todo` is always declared (Node keeps it out of its bundles), so it is never dormant.
            ("todo", None),
            ("propose_plan", Some("plan")),
            ("ask_user_question", Some("ask_user")),
            ("recall", Some("vcc_recall")),
            ("describe_image", Some("describe_image")),
            ("mcp__github__issues", Some("mcp")),
            ("mcp__spidair__login", Some("mcp")),
            // Everything the table does not name gets a bundle of its own, whose id is the tool name.
            ("set_swarm_mode", Some("set_swarm_mode")),
            ("a_future_tool", Some("a_future_tool")),
        ] {
            assert_eq!(bundle_of(name).as_deref(), bundle, "{name}");
        }
        // No standard bundle tool is core, and every standard tool is dormant by its bundle id.
        for standard in STANDARD_BUNDLES {
            for name in standard.tools {
                assert_eq!(bundle_of(name).as_deref(), Some(standard.id), "{name}");
            }
        }
    }

    #[test]
    fn the_split_keeps_eager_tools_in_order_and_builds_each_bundle_in_table_order() {
        let tools = named(&[
            "read",
            "subagent",
            "todo",
            "recall",
            "web_search",
            "mcp__github__issues",
            "propose_plan",
            "fetch_content",
            "set_swarm_mode",
            "job",
            "bash",
        ]);
        let (eager, bundles) = split_dormant(tools, false);
        // The core tools stay eager, in their incoming order; `todo` is one of them now (Node keeps it out of the
        // bundles so the agent always has the task list), and `job` is dormant.
        assert_eq!(names_of(&eager), ["read", "todo", "bash"]);
        let ids: Vec<&str> = bundles.iter().map(Bundle::id).collect();
        // The standard bundles in table order (ask_user and describe_image own no tool here), then one single-tool
        // bundle per leftover dormant tool, in incoming order (`set_swarm_mode` before `job`).
        assert_eq!(
            ids,
            ["subagent", "web", "mcp", "plan", "vcc_recall", "set_swarm_mode", "job"]
        );
        let (eager, bundles) = split_dormant(named(&["read", "bash"]), false);
        assert_eq!(names_of(&eager), ["read", "bash"]);
        assert!(bundles.is_empty(), "no bundle owns no tool");
    }

    #[test]
    fn every_non_core_tool_becomes_dormant() {
        // The four core tools (read, bash, edit, write), then `job` (dormant since the port has no auto-background
        // threshold), then everything else: each of those must ride a bundle, whether a standard one names it or not.
        // `ls`, `grep` and `find` are not in the list: they are folded into `bash` and never offered.
        let mut names: Vec<&'static str> = spidair_lazy::CORE_TOOLS.to_vec();
        // The tools that are always declared without being core (`todo`): they must never ride a bundle either.
        names.extend(spidair_lazy::ALWAYS_TOOLS.iter().copied());
        names.push(JOB_TOOL_NAME);
        names.extend([
            "propose_plan",
            "ask_user_question",
            "gemini_answer",
            "codex_answer",
            "web_search",
            "fetch_content",
            "get_search_content",
            "recall",
            "subagent",
            "contact_supervisor",
            "mcp__github__issues",
            "set_swarm_mode",
        ]);
        let (eager, bundles) = split_dormant(named(&names), false);
        let mut want: Vec<&str> = spidair_lazy::CORE_TOOLS.to_vec();
        want.extend(spidair_lazy::ALWAYS_TOOLS.iter().copied());
        assert_eq!(
            names_of(&eager),
            want,
            "the eager list is the core tools plus the always-declared ones, in order"
        );
        let ids: Vec<&str> = bundles.iter().map(Bundle::id).collect();
        assert!(
            ids.contains(&JOB_TOOL_NAME),
            "job gets a dormant bundle of its own: {ids:?}"
        );
        for name in [
            JOB_TOOL_NAME,
            "propose_plan",
            "ask_user_question",
            "gemini_answer",
            "codex_answer",
            "web_search",
            "fetch_content",
            "get_search_content",
            "recall",
            "subagent",
            "contact_supervisor",
            "mcp__github__issues",
            "set_swarm_mode",
        ] {
            assert!(!names_of(&eager).iter().any(|n| n == name), "{name} is still eager");
            assert!(
                !spidair_lazy::ALWAYS_TOOLS.contains(&name),
                "{name} is always declared, not dormant"
            );
            let id = bundle_of(name).expect("a non-core tool is dormant");
            assert!(
                ids.contains(&id.as_str()),
                "{name} rides the {id} bundle, which was not built: {ids:?}"
            );
        }

        // The wiring agrees: a top-level interactive run has a registry and declares no `job` tool of its own.
        let dir = tempfile::tempdir().expect("temp dir");
        let session = session_args(dir.path());
        let (built, _dir) = built_for(None, &[session[0].as_str(), session[1].as_str()]);
        let cfg = built.agent.config();
        assert!(cfg.lazy_tools.is_some(), "a top-level run has a registry");
        assert!(!cfg.job_tool, "a run with a registry must not declare job eagerly");
    }

    #[test]
    fn a_resumed_compacted_session_loads_recall_as_the_compaction_did() {
        // The dry-run case: a session compacted elsewhere (by Node's pi-vcc, whose summary names `vcc_recall`) is
        // resumed here. Its context starts with that summary, so `recall` must be declared, exactly as the compaction
        // that wrote it declared it; otherwise the model is told to call a tool it does not have.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"r1","timestamp":"2026-12-04T10:00:00.000Z","cwd":"/work"}"#,
                "\n",
                r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-04T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"the codename is heron"}],"timestamp":1}}"#,
                "\n",
                r#"{"type":"compaction","id":"k1","parentId":"m1","timestamp":"2026-12-04T10:05:00.000Z","summary":"[User Messages]\n- the codename is heron (#0)\n\n---\n\nUse `vcc_recall` to search for prior work.","tokensBefore":52000}"#,
                "\n",
                r#"{"type":"message","id":"m2","parentId":"k1","timestamp":"2026-12-04T10:06:00.000Z","message":{"role":"user","content":[{"type":"text","text":"and the test?"}],"timestamp":2}}"#,
                "\n",
            ),
        )
        .expect("session file");
        let resume = ["--session".to_owned(), path.display().to_string()];
        let (built, _dir) = built_for(None, &[resume[0].as_str(), resume[1].as_str()]);
        let config = built.agent.config();
        let registry = config.lazy_tools.as_ref().expect("a registry");
        assert!(
            registry.loaded_bundles().contains(&"vcc_recall".to_owned()),
            "the compaction's bundle loads on resume: {:?}",
            registry.loaded_bundles()
        );
        let declared: Vec<String> = registry
            .declared_tools(true)
            .iter()
            .map(|t| t.definition().name)
            .collect();
        assert!(declared.contains(&"recall".to_owned()), "{declared:?}");
        assert!(
            !declared.contains(&"vcc_recall".to_owned()),
            "Node's name is an alias, never a second tool in the prompt: {declared:?}"
        );
    }

    #[test]
    fn a_resumed_session_without_a_compaction_leaves_recall_dormant() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("s.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"r2","timestamp":"2026-12-04T10:00:00.000Z","cwd":"/work"}"#,
                "\n",
                r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-04T10:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"no compaction here"}],"timestamp":1}}"#,
                "\n",
            ),
        )
        .expect("session file");
        let resume = ["--session".to_owned(), path.display().to_string()];
        let (built, _dir) = built_for(None, &[resume[0].as_str(), resume[1].as_str()]);
        let config = built.agent.config();
        let registry = config.lazy_tools.as_ref().expect("a registry");
        assert!(
            !registry.loaded_bundles().contains(&"vcc_recall".to_owned()),
            "no summary, no recall: {:?}",
            registry.loaded_bundles()
        );
    }

    #[test]
    fn reminders_are_dormant_unlisted_and_a_prompt_about_them_loads_them() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = session_args(dir.path());
        let (built, _dir) = built_for(None, &[session[0].as_str(), session[1].as_str()]);
        let cfg = built.agent.config();
        let registry = cfg.lazy_tools.as_ref().expect("the lazy registry stays");
        // Nothing a request declares, and no line of the system prompt, names the tool: adding it re-reads no session's
        // cached prompt.
        let mut defs: Vec<_> = cfg.tools.iter().map(|t| t.definition()).collect();
        defs.extend(registry.declared_tools(false).iter().map(|t| t.definition()));
        let declared = serde_json::to_string(&defs).expect("definitions");
        assert!(!declared.contains(spidair_todo::REMINDERS_TOOL), "{declared}");
        assert!(!cfg.system_prompt.contains("reminder"), "{}", cfg.system_prompt);

        registry.on_prompt("remind me to call the bank").expect("a load");
        assert_eq!(registry.loaded_bundles(), [spidair_todo::REMINDERS_TOOL]);
        let after: Vec<String> = registry
            .declared_tools(true)
            .iter()
            .map(|t| t.definition().name)
            .collect();
        assert!(after.contains(&spidair_todo::REMINDERS_TOOL.to_owned()), "{after:?}");
    }

    #[test]
    fn job_is_a_dormant_bundle_and_a_prompt_loads_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let session = session_args(dir.path());
        let (built, _dir) = built_for(None, &[session[0].as_str(), session[1].as_str()]);
        let cfg = built.agent.config();
        let registry = cfg.lazy_tools.as_ref().expect("the lazy registry stays");
        assert!(
            registry.loaded_bundles().is_empty(),
            "nothing is loaded before a prompt: {:?}",
            registry.loaded_bundles()
        );
        assert!(
            registry
                .declared_tools(false)
                .iter()
                .all(|t| t.definition().name != JOB_TOOL_NAME),
            "a dormant job is not declared"
        );
        let announcement = registry
            .on_prompt("do this job")
            .expect("the bare word job loads the bundle");
        assert!(announcement.contains("job"), "{announcement}");
        assert!(
            registry.loaded_bundles().contains(&JOB_TOOL_NAME.to_owned()),
            "{:?}",
            registry.loaded_bundles()
        );
        assert!(
            registry
                .declared_tools(true)
                .iter()
                .any(|t| t.definition().name == JOB_TOOL_NAME),
            "a loaded job is declared"
        );
    }

    /// A `PlanApproval` for the measurement: the plan tool is measured, not approved.
    struct NoApproval;

    impl spidair_plan::PlanApproval for NoApproval {
        fn approve(&self, _plan: &str) -> spidair_plan::Approval {
            spidair_plan::Approval::Unavailable
        }
    }

    /// Every engine tool takes a `null` for an optional property as absent. A strict schema requires every property
    /// and allows `null` for the optional ones, so a model fills them with null; the engine drops those nulls before
    /// the schema check, the hook gate and the tool (`spidair_types::without_nulls`), and the check here is the one
    /// `use_tool` runs on the arguments the tool would then see. A tool that refuses one is refused with "invalid
    /// arguments" for an argument the model was told to send (a Haiku session's `subagent` with `action: null`).
    #[test]
    fn no_engine_tool_refuses_a_null_for_an_optional_property() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (mut tools, mut checked) = (0, 0);
        for tool in interactive_tool_list(dir.path()) {
            let def = tool.definition();
            let optional = optional_properties(&def);
            for name in &optional {
                null_is_absent(&def, name);
            }
            checked += optional.len();
            tools += 1;
        }
        assert!(tools >= 15, "the sweep must cover the engine's tools, found {tools}");
        assert!(
            checked >= 20,
            "the sweep must cover the optional properties, found {checked}"
        );
    }

    /// The properties `def`'s schema does not require.
    fn optional_properties(def: &ToolDef) -> Vec<String> {
        let Some(properties) = def.parameters.get("properties").and_then(Value::as_object) else {
            return Vec::new();
        };
        let required: Vec<&str> = def
            .parameters
            .get("required")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        properties
            .keys()
            .filter(|name| !required.contains(&name.as_str()))
            .cloned()
            .collect()
    }

    /// Asserts that `null` for `name` is what the schema refuses and that the engine's normalization means it never
    /// reaches the check.
    fn null_is_absent(def: &ToolDef, name: &str) {
        let problems =
            |args: &Value| argument_problems(&def.parameters, args).expect("the tool's schema is a valid JSON Schema");
        let named = |problems: &[String]| problems.iter().any(|p| p.starts_with(&format!("{name}: ")));
        let arguments = Value::Object([(name.to_owned(), Value::Null)].into_iter().collect());
        assert!(
            named(&problems(&arguments)),
            "{}: the schema already takes null for {name}, so the sweep proves nothing there",
            def.name
        );
        let seen = without_nulls(arguments, &def.parameters);
        assert!(
            !named(&problems(&seen)),
            "{}: a null for {name} is still refused: {:?}",
            def.name,
            problems(&seen)
        );
    }

    /// The top-level interactive tool list, built from the same helpers `build_with` uses: the core tools, the web
    /// tools, todo, recall, ask, plan, swarm mode, the subagent tools, and one MCP tool (its schema comes from its
    /// server, so a bare name is all a measurement here can carry). `ls`, `grep` and `find` are not part of it: they
    /// are folded into `bash`. `job` is added by the measurement, which alone can bind it to a real agent.
    fn interactive_tool_list(dir: &Path) -> Vec<Arc<dyn Tool>> {
        let runner = Runner::new(
            Settings::default(),
            Vec::new(),
            PathBuf::from("runs"),
            dir.to_path_buf(),
            0,
            None,
        );
        let (ask, _ask_rx) = tokio::sync::mpsc::unbounded_channel();
        let (swarm, _swarm_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut all: Vec<Arc<dyn Tool>> = tools();
        all.extend(web_tools(dir, |_: &str| None));
        all.push(todo_tool(None).expect("todo") as Arc<dyn Tool>);
        all.push(Arc::new(RecallTool::new(dir.join("s.jsonl"))) as Arc<dyn Tool>);
        all.push(Arc::new(spidair_ask::tool(ask)) as Arc<dyn Tool>);
        all.push(Arc::new(spidair_plan::ProposePlan::new(
            spidair_plan::PlanMode::default(),
            Arc::new(NoApproval),
        )) as Arc<dyn Tool>);
        all.push(Arc::new(spidair_subagents::swarm::SetSwarmModeTool::new(swarm)) as Arc<dyn Tool>);
        all.extend(spidair_subagents::tool::tools(Arc::clone(&runner), true));
        all.extend(named(&["mcp__github__issues"]));
        all
    }

    /// The schema bytes of each of `tools`, by name: the serialized [`spidair_types::ToolDef`] the request carries.
    fn schema_bytes(tools: &[Arc<dyn Tool>]) -> Vec<(String, usize)> {
        tools
            .iter()
            .map(|tool| {
                let def = tool.definition();
                let json = serde_json::to_string(&def).expect("a tool definition serializes");
                (def.name, json.len())
            })
            .collect()
    }

    /// Prints `label` and one line per `(name, bytes)` row of the schema table, and returns the total bytes.
    fn report(label: &str, rows: &[(String, usize)]) -> usize {
        let total: usize = rows.iter().map(|(_, n)| n).sum();
        eprintln!("\n{label}: {} tools, {total} bytes, ~{} tokens", rows.len(), total / 4);
        for (name, n) in rows {
            eprintln!("  {name:<22} {n:>6} bytes  ~{:>5} tokens", n / 4);
        }
        total
    }

    /// Measures the tools this change moves from eager to dormant for a top-level interactive session (`moved`), whose
    /// schema leaves every request until a trigger or `enable_tools` loads their bundle. `gemini_answer` exists only in
    /// a build with the `gemini` feature, so it is measured only there. Asserts the operator's floor: at least 1,000
    /// estimated tokens (bytes / 4) leave the request, none of the tools stays declared, and each rides a bundle that
    /// the split built.
    fn measure_newly_dormant(all: &[Arc<dyn Tool>], declared: &[String], bundles: &[String]) {
        let newly_dormant = [
            "todo",
            "propose_plan",
            "ask_user_question",
            "gemini_answer",
            "recall",
            "set_swarm_mode",
            JOB_TOOL_NAME,
        ];
        let moved: Vec<(String, usize)> = schema_bytes(all)
            .into_iter()
            .filter(|(name, _)| newly_dormant.contains(&name.as_str()))
            .collect();
        assert_eq!(
            moved.iter().any(|(name, _)| name == "gemini_answer"),
            cfg!(feature = "gemini"),
            "gemini_answer is installed exactly in a gemini build: {moved:?}"
        );
        for name in [
            "propose_plan",
            "ask_user_question",
            "recall",
            "set_swarm_mode",
            JOB_TOOL_NAME,
        ] {
            assert!(
                moved.iter().any(|(tool, _)| tool == name),
                "the interactive list installs {name}, which rides a bundle: {moved:?}"
            );
        }
        let total = report("newly dormant schemas", &moved);
        let tokens = total / 4;
        assert!(
            tokens >= 1000,
            "the newly dormant schemas must free at least 1,000 tokens, measured {tokens} ({total} bytes / 4): \
             {moved:?}"
        );
        for (name, _) in &moved {
            // A tool that is always declared (`todo`) is not dormant at all: it is measured as "moved" because the
            // comparison predates it, and it must neither be required to ride a bundle nor be absent from the list.
            if spidair_lazy::ALWAYS_TOOLS.contains(&name.as_str()) {
                assert!(declared.contains(name), "{name} is always declared: {declared:?}");
                assert!(bundle_of(name).is_none(), "{name} rides no bundle");
                continue;
            }
            assert!(
                !declared.contains(name),
                "newly dormant {name} is still declared: {declared:?}"
            );
            let bundle = bundle_of(name).expect("a newly dormant tool rides a bundle");
            assert!(
                bundles.contains(&bundle),
                "newly dormant {name} rides the {bundle} bundle, which was not built: {bundles:?}"
            );
        }
    }

    #[test]
    fn schema_size_of_the_eager_set_before_and_after() {
        let dir = tempfile::tempdir().expect("temp dir");
        // The real `job` tool (bound to a built agent) and the folded three, which are no longer offered.
        let (built, _config_dir) = built_for(None, &["--no-session"]);
        let job = spidair_agent::job_tool(&built.agent);
        let folded: Vec<Arc<dyn Tool>> = vec![
            Arc::new(spidair_tools::GrepTool),
            Arc::new(spidair_tools::FindTool),
            Arc::new(spidair_tools::LsTool),
        ];
        let mut all = interactive_tool_list(dir.path());
        all.push(Arc::clone(&job));
        let (eager, bundles) = split_dormant(all.clone(), false);
        let ids: Vec<String> = bundles.iter().map(|b| b.id().to_owned()).collect();
        let declared = Registry::new(eager, bundles, None).declared_tools(false);
        // Before: the launch list of the old build, the folded three still declared and `job` eager.
        let mut before = all.clone();
        before.extend(folded.iter().cloned());
        let old_total = report(
            "before (no split: every tool declared, the folded three included)",
            &schema_bytes(&before),
        );
        let new_total = report("after (eager core + the three lazy tools)", &schema_bytes(&declared));
        eprintln!(
            "\nsaved: {} bytes, ~{} tokens; bundles: {ids:?}",
            old_total.saturating_sub(new_total),
            old_total.saturating_sub(new_total) / 4
        );

        // The new declared set may not carry a dormant tool (the lazy tools themselves and the core tools are the
        // only ones left).
        let lazy = [TOOL_SEARCH, ENABLE_TOOL, spidair_lazy::USE_TOOL];
        let declared_names = names_of(&declared);
        for name in &declared_names {
            assert!(
                is_core(name) || lazy.contains(&name.as_str()),
                "dormant {name} is declared: {declared_names:?}"
            );
        }
        // Folded into `bash`: gone from the offered set outright, as is the dormant `job`.
        for name in ["ls", "grep", "find", JOB_TOOL_NAME] {
            assert!(
                !declared_names.iter().any(|n| n == name),
                "{name} is declared: {declared_names:?}"
            );
            assert!(
                !offered(&built).iter().any(|n| n == name),
                "{name} is offered: {:?}",
                offered(&built)
            );
        }
        // `job` is dormant, not gone: it rides the bundle of its own name.
        assert!(
            ids.contains(&JOB_TOOL_NAME.to_owned()),
            "job must ride a dormant bundle: {ids:?}"
        );
        measure_newly_dormant(&all, &declared_names, &ids);
        report(
            "folded into bash (deleted from the offered set)",
            &schema_bytes(&folded),
        );
    }

    /// A hook that refuses `web_search` in `before` and records nothing else.
    struct RefuseSearch;

    impl ToolHook for RefuseSearch {
        fn gate(&self, _call_id: &str, tool: &str, _args: &Value) -> BoxFuture<'_, std::result::Result<(), String>> {
            let answer = if tool == "write" {
                Err("refused by the gate".to_owned())
            } else {
                Ok(())
            };
            Box::pin(std::future::ready(answer))
        }

        fn before(&self, tool: &str, _args: &Value) -> std::result::Result<(), String> {
            if tool == "web_search" {
                return Err("refused by the hook".to_owned());
            }
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    #[tokio::test]
    async fn the_registry_gate_checks_the_inner_call_through_the_hook() {
        let gate = HookGate(Arc::new(RefuseSearch));
        let refused = gate.before_call("c1", "web_search", &json!({})).await;
        assert_eq!(refused, Err("refused by the hook".to_owned()));
        assert_eq!(gate.before_call("c2", "fetch_content", &json!({})).await, Ok(()));
        let asked = gate.before_call("c3", "write", &json!({})).await;
        assert_eq!(
            asked,
            Err("refused by the gate".to_owned()),
            "the approval gate is asked too"
        );
    }
}

#[cfg(test)]
mod base_prompt_tests {
    use spidair::config::Env;

    use super::*;

    /// The base prompt of a run in any folder: the folder's `AGENTS.md` is read, and the folder's path is its cwd section.
    fn base() -> BasePrompt {
        BasePrompt {
            names: vec!["read".to_owned()],
            headless: false,
            swarm: None,
            no_context_files: false,
            agent_dir: std::env::temp_dir().join("spidair-base-prompt-agent"),
            env: Env::fixed(std::iter::empty::<(&str, &str)>()),
            replaced: None,
            appended: None,
            control: Arc::new(spidair_skills::Control::open(
                &std::env::temp_dir().join("spidair-base-prompt-agent"),
            )),
            built: Arc::new(Mutex::new(None)),
        }
    }

    #[test]
    fn a_rebuild_for_the_same_folder_changes_the_listing_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (home, folder) = (dir.path().join("home"), dir.path().join("project"));
        let user_skill = home.join(".config/spidair/skills/pdf");
        std::fs::create_dir_all(&user_skill).unwrap();
        std::fs::write(
            user_skill.join("SKILL.md"),
            "---\nname: pdf\ndescription: Read PDF files.\n---\nBody.\n",
        )
        .unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("AGENTS.md"), "first project rules").unwrap();
        let base = BasePrompt {
            env: Env::fixed(vec![("HOME", home.display().to_string())]),
            ..base()
        };
        let before = base.text(&folder);
        assert!(before.contains("<name>pdf</name>") && before.contains("first project rules"));

        // A switch and an edited AGENTS.md, then the compaction's rebuild for the same folder.
        std::fs::write(folder.join("AGENTS.md"), "edited project rules").unwrap();
        base.control().set_session("pdf", false);
        let rebuilt = base.text(&folder);
        assert!(
            !rebuilt.contains("<name>pdf</name>"),
            "the switch is in the listing: {rebuilt}"
        );
        assert!(
            rebuilt.contains("first project rules") && !rebuilt.contains("edited project rules"),
            "the context files are the ones the prompt was built with: {rebuilt}"
        );
    }

    #[test]
    fn the_operator_rules_are_in_the_main_and_the_subagent_prompts_and_identical_across_requests() {
        // A subagent is a child process started with --system-prompt (replaced) or --append-system-prompt (appended).
        let section = format!("<operator_rules>\n{}\n</operator_rules>", prompt::OPERATOR_RULES);
        let variants = [
            base(),
            BasePrompt {
                headless: true,
                ..base()
            },
            BasePrompt {
                replaced: Some("You are a child.".to_owned()),
                ..base()
            },
            BasePrompt {
                appended: Some("Child rules.".to_owned()),
                ..base()
            },
        ];
        for prompt in &variants {
            let text = prompt.text(Path::new("/p"));
            assert!(text.contains(&section), "the operator rules are in the prompt:\n{text}");
            assert_eq!(
                text,
                prompt.text(Path::new("/p")),
                "the prompt is identical on the next request"
            );
        }
    }

    /// A folder as the cwd section names it: its path with `/` separators (`prompt::default_prompt`), on every platform.
    fn cwd_section(folder: &Path) -> String {
        folder.display().to_string().replace('\\', "/")
    }

    #[test]
    fn the_base_prompt_follows_the_folder_it_is_built_for() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("AGENTS.md"), "B-only project rules").unwrap();
        let base = base();
        let text_b = base.text(&b);
        assert!(
            text_b.contains("B-only project rules"),
            "the folder's context file is read"
        );
        assert!(text_b.contains(&cwd_section(&b)), "the cwd section names the folder");
        let text_a = base.text(&a);
        assert!(!text_a.contains("B-only project rules"));
        assert!(text_a.contains(&cwd_section(&a)));
    }

    #[test]
    fn a_prompt_the_arguments_replace_is_the_same_in_every_folder() {
        let root = tempfile::tempdir().unwrap();
        let mut base = base();
        base.replaced = Some("fixed".to_owned());
        // The arguments' prompt replaces the default sections; the operator rules follow it in every folder.
        let want = format!(
            "fixed\n\n<operator_rules>\n{}\n</operator_rules>",
            prompt::OPERATOR_RULES
        );
        assert_eq!(base.text(root.path()), want);
        let project = root.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("AGENTS.md"), "project rules").unwrap();
        assert_eq!(base.text(&project), want, "no context file is added");
    }
}
