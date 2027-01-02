//! Interactive mode: the terminal UI (`spidair_tui`) driven by the real agent. The UI's commands go to the agent; the
//! agent's events go to the UI, and the finished messages to the session. The slash commands run here too: the ones
//! that change the conversation or the agent's settings are applied by [`Controls`], the rest by `cmd_io` and
//! `cmd_session`.

use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use model_info::model_info;
pub(crate) use prompts::has_brief;
use prompts::{Prompts, prompts_for};
use relay::{Relay, relay_until_stopped};
use serde_json::{Value, json};
use spidair::config::{AgentDir, Config, Env};
use spidair::ext_host::ExtHost;
use spidair::mcp_tools;
use spidair::rewind::Rewind;
use spidair_agent::{Agent, Held, ToolHook};
use spidair_approve::{Approver, AskBridge};
use spidair_ext::event::EventName;
use spidair_ext::registry::Extension;
use spidair_plan::PlanMode;
use spidair_provider::model_switch_warning;
use spidair_rpc::Host;
pub(crate) use trust::is_trusted;

use crate::SideViewsFn;
use crate::resume_hint;
use crate::resume_host;
use crate::signals;
use spidair_subagents::runner::Runner;
use spidair_subagents::tool::SubagentTool;
use spidair_todo::TodoStore;
use spidair_tui::app::{App, AppCommand, PlanLink, Presence, UiRequest, approval_bridge, is_program_notice, plan_link};
use spidair_tui::commands::{CommandData, ModelInfo, ModelRefresh, SwarmMode};
use spidair_tui::footer::FooterData;
use spidair_tui::keys::Keymap;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::run_panel::show_until_stopped;
use spidair_tui::settings::{SaveKey, SessionKey};
use spidair_tui::theme::Theme;
use spidair_tui::widgets::Level;
use spidair_types::startup_steps::{behind, waiting};
use spidair_types::{Error, InputModality, Result, ThinkingLevel, Tool, UserMessage};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::approval_forward;
use crate::approve;
use crate::args::Args;
use crate::cache_notice;
use crate::cmd_auto_compact::user_settings_path;
use crate::cmd_io;
use crate::cmd_login;
use crate::cmd_session::{self, Branch};
use crate::compact_host::{SharedSession, lock};
use crate::settings_rows::{self, SessionValues};

use crate::edit_baseline::EditBaselineHook;
use crate::ext_screen::Ext;
use crate::footer_data;
use crate::guard_settings;
use crate::panel_host;
use crate::prompt;
use crate::rpc_host::RpcHost;
use crate::setup::{self, Built, build_with, cache_options, long_cache_retention, register_llama_swap};
use crate::subagents::{append_log, child_hook, on_screen, serve_session, subagent_runner, subagent_settings_found};
use crate::swarm_tool;
use crate::usage_host;
use crate::welcome_recent::{self, welcome_info};
use crate::wiring::{BudgetLink, Links};

mod cache_idle;
mod capability;
mod favorites;
mod feed;
mod first_login;
mod folder;
pub(crate) mod icon_mode;
mod images;
mod import_panel;
pub(crate) mod inbox_host;
mod jobs_host;
mod loop_host;
mod mail;
mod mcp_late;
pub(crate) mod model_info;
mod money_question;
pub(crate) mod opening;
mod predicted_bust;
mod prompts;
mod relay;
mod restart_host;
pub(crate) mod scope;
mod sessions;
mod small;
mod trust;
pub(crate) mod user_shell;
mod voice_host;
pub(crate) mod waiting;

use self::folder::Location;
use self::jobs_host::{reply_run, stop_run};
use self::money_question::{Attendance, keep_unsent, may_send};
use self::opening::while_loading;
use self::restart_host::{restart_command, restart_failed};
use self::sessions::{delete_sesync_session, rename_session, resume_reads};

/// How often the footer's live values are fed when nothing else changed them (the usage wait note, the swarm count).
const FEED_PERIOD: std::time::Duration = std::time::Duration::from_secs(1);

/// The prefix every models.dev failure line carries (the source's `offline`, `503` or `parse`, see
/// `spidair_models::models_dev::SourceError`).
const MODELS_DEV_PREFIX: &str = "models.dev: ";

/// The footer status key of the models.dev source: the start's fetch, when it fails, says so there (once, and quietly)
/// instead of in a dialog nobody asked for.
const MODELS_DEV_STATUS: &str = "models.dev";

/// Who asked for a model refresh: the start itself (when nothing was cached) or the operator's Ctrl+R. It decides
/// where a failure is said: the footer for the start's, the panel for the operator's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// The start fetched, because there was no usable models.dev cache ([`Config::wants_models_dev_fetch`]).
    Startup,
    /// Ctrl+R in the `/model` panel asked.
    Asked,
}

/// True when the arguments ask for the interactive mode: no `-p` or `--mode json`, and a terminal on stdin and
/// on stdout. Rpc mode is checked before this.
pub(crate) fn wanted(args: &Args) -> bool {
    !args.print_mode() && io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Runs the terminal UI until the user quits, then stops the agent. The terminal is restored by [`App::run`]. `extra` are
/// the compiled-in user extensions, hosted as in print and line mode; `side_views` gives the tabs a binary adds.
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "startup assembly (agent, plan approver, subagents, footer, relays); each part needs the ones before it"
)]
pub(crate) async fn run(
    args: &Args,
    extra: Vec<Box<dyn Extension>>,
    side_views: SideViewsFn,
    opening: Option<Arc<spidair_tui::app::Opening>>,
) -> Result<u8> {
    let cwd = std::env::current_dir()?;
    let env = Env::process();
    let agent_dir = AgentDir::locate()?;
    // The picture draws on its own thread: the engine loads while the boot animation plays, or, where that is off, under the
    // loading bar of a big session.
    opening::animate(opening.as_ref(), agent_dir.path(), &env);
    let mut config = Config::load(agent_dir, env.clone())?;
    config.set_profile(args.profile.clone());
    opening::with_session(opening.as_ref(), args, &config, &cwd);
    // An external provider's approval question is asked on the normal screen, not over the opening.
    crate::external_host::set_asking_screen(opening.clone());
    {
        let _step = waiting("the model servers' lists of models");
        config.discover_models().await;
    }
    register_llama_swap(&mut config, &env).await;
    let needs = |config: &Config, name: &str, known: bool| {
        if known {
            asks_for_an_unknown_model(args, config, name)
        } else {
            needs_provider(args, config, name)
        }
    };
    let late_providers = crate::external_host::register_external_behind(&mut config, &env, &needs).await;
    crate::external_host::set_asking_screen(None);
    spidair_types::startup_mark("models");
    // A bad `panel` value stops the start here, before the agent is built.
    let panel = panel_host::panel_settings(config.settings())?;
    // Whether this start fetches models.dev itself, once and in the background: a fresh agent dir (no cache, or one
    // that holds no model) fills its catalogue without the operator pressing Ctrl+R. Read before the config is shared.
    let fill_the_catalog = config.wants_models_dev_fetch();
    let config = Arc::new(config);
    let approver = approve::approver(args, config.dir().path(), &env, &cwd)?;
    // The plan approver goes to `propose_plan` now; the app that answers it is built on the UI thread below.
    let (plan_ui, link) = plan_link();
    // What the agent waits for the operator on: herdr says `blocked` while one of these dialogs is open.
    let waits = approval_forward::Waits::default();
    let plan_ui = waits.plans(plan_ui);
    let budget = BudgetLink::new(&config.settings().budget, &args.budget, &env)?;
    // The approval questions go to the app's dialog (the same UI channel the extensions use, made here). The subagent tool
    // asks on it too, so the channel and the bridge exist before the tools are built.
    let (ui_tx, ui_rx) = unbounded_channel();
    // The voice runtime is made here, as the approval bridge takes it: a question is also asked by voice while voice is on
    // (`voice_host::with_voice`). The same runtime goes to the controls below.
    let voice_runtime = Arc::<voice_host::Voice>::default();
    let approval = waits.approvals(voice_host::with_voice(
        approval_bridge(ui_tx.clone()),
        &voice_runtime,
        approver.away_latch(),
        crate::voice_answer::sink(),
    ));
    // `--tools` declares its tools with the first request, so it waits for the servers that have them.
    let behind_the_screen = args.tools.is_none();
    let (runner, mut tools, problems, mcp) =
        runner_and_tools(&config, &env, &cwd, &approver, &budget, &approval, behind_the_screen).await;
    let mcp_bundles = mcp.bundles;
    spidair_types::startup_mark("agents");
    // The restart tool and the state the hand-over shares: the handle is filled once the agent, the run registry and
    // the session exist, and the tool rides the lazy `restart_engine` bundle (only this TUI registers it).
    let restart = Arc::new(crate::restart::Handle::default());
    tools.push(Arc::new(crate::restart::RestartTool::new(Arc::clone(&restart))));
    // The `open_view` tool of the lazy `ui-navigation` bundle (VM-66): the side panel shows the view it names.
    tools.push(Arc::new(crate::navigation_tool::OpenViewTool::new(ui_tx.clone())));
    // The `document` tool (pdf-agent): dormant and unlisted (`setup::UNLISTED_TOOLS`), so no declaration changes for it.
    tools.push(Arc::new(crate::document_tool::DocumentTool::new(ui_tx.clone())));
    tools.push(Arc::new(crate::document_tool::ProposeTool::new(ui_tx.clone())));
    // The questionnaire tool: this process has a terminal to ask on, so the top level always offers it (`--tools`
    // still filters it).
    let (ask_tx, ask_rx) = unbounded_channel();
    tools.push(Arc::new(spidair_ask::tool(ask_tx)));
    // The swarm tool: its switches go to the command loop below, which sets the mode as `/swarm` does.
    let (swarm_tx, swarm_rx) = unbounded_channel();
    tools.push(Arc::new(spidair_subagents::swarm::SetSwarmModeTool::new(swarm_tx)));
    let desk = panel
        .browser_tab
        .then(|| crate::browser_desk::DeskHost::new(crate::browser_desk::dir(config.dir().path()), ui_tx.clone()));
    // One browser for the top level: `browser_view` and the browser MCP tool share it, and the first MCP call starts it.
    let browser = crate::browser_tool::shared_host(env.home().ok(), desk);
    tools.push(crate::browser_tool::tool(ui_tx.clone(), browser.clone()));
    crate::browser_tool::guard_browser_mcp(&mut tools, browser.clone());
    // `mcp__spidair__login`: the model signs the user in to an MCP server that needs OAuth (the user confirms, the
    // browser opens). Offered when an HTTP server is configured; it adds the server's tools to the registry built below.
    let lazy_slot = Arc::new(std::sync::OnceLock::new());
    let http = mcp_bundles
        .iter()
        .any(|b| matches!(b.server().spec(), spidair_mcp::config::ServerSpec::Http { .. }));
    let login: Option<Arc<dyn Tool>> = http.then(|| {
        Arc::new(crate::mcp_login::McpLoginTool::new(
            config.dir().path().to_path_buf(),
            mcp_bundles.clone(),
            ui_tx.clone(),
            Arc::clone(&lazy_slot),
        )) as Arc<dyn Tool>
    });
    tools.extend(login.clone());
    let mcp_host = Arc::new(crate::mcp_host::McpHost::new(
        config.dir().path(),
        mcp_bundles.clone(),
        ui_tx.clone(),
    ));
    let controls_approver = Arc::clone(&approver);
    // The prompt-cache stats and bust warning the first provider and a model switch's provider share (see `setup`).
    let bust_agent: cache_notice::AgentSlot = Arc::default();
    let bust = cache_notice::with_agent_notice(cache_notice::warning(&env, &ui_tx), Arc::clone(&bust_agent));
    let cache_stats = spidair_provider::CacheStats::default();
    // The files the agent edits, kept before their first change for the Files tab outside a git repo.
    let baselines = spidair_tui::EditBaselines::default();
    let edit_hook = Arc::new(EditBaselineHook::new(baselines.clone(), cwd.clone()));
    let (
        Built {
            agent,
            session,
            rewind,
            wiring,
            base_prompt,
            base,
            todo,
            control,
        },
        host,
    ) = while_loading(opening.as_ref(), || {
        build_hosted(
            args,
            &config,
            &cwd,
            tools,
            approver,
            extra,
            Links {
                plan_approver: Some(plan_ui),
                budget: budget.clone(),
                approval: Some(Arc::clone(&approval)),
                bust: bust.clone(),
                cache_stats: cache_stats.clone(),
                edit_baselines: Some(Arc::clone(&edit_hook) as Arc<dyn ToolHook>),
                notify: Some(notice_notifier(ui_tx.clone(), Level::Info)),
                mcp_late: !mcp.late.is_empty(),
                first_login: true,
            },
        )
    })?;
    let _ = bust_agent.set(agent.clone());
    host.set_todo_store(todo.clone());
    if let Some(session) = &session {
        restart.attach(args, agent.clone(), Arc::clone(runner.registry()), Arc::clone(session));
    }
    restart.follow_plan(wiring.plan_mode());
    let shell: Arc<user_shell::UserShell> = Arc::default();
    restart.follow_shell(Arc::clone(&shell));
    let restarting = Arc::clone(&restart);
    host.set_timer_notices(notice_notifier(ui_tx.clone(), Level::Warning));
    host.spawn_tick(&agent);
    let looping = Arc::new(Mutex::new(loop_host::Loop::new(&config.settings().loop_settings)));
    // Before the session start: from then on herdr says `idle` (which notifies the operator) only when nothing here
    // will go on by itself.
    let (runs, rounds) = (Arc::clone(runner.registry()), Arc::clone(&looping));
    let asked = waits.clone();
    host.watch_quiet(
        &agent,
        crate::restart::report().is_some(),
        move || crate::subagents::runs_working(&runs) || rounds.lock().unwrap_or_else(PoisonError::into_inner).going(),
        move || asked.any(),
    );
    let plan = wiring.plan_mode();
    let rewind = rewind.map(Arc::new);
    let cfg = agent.config();
    if let Some(registry) = cfg.lazy_tools.clone() {
        lazy_slot.set(registry).ok();
    }
    let messages = agent.messages();
    let late = cfg.lazy_tools.clone().filter(|_| !mcp.late.is_empty()).map(|registry| {
        let (agent, browser) = (agent.clone(), browser.clone());
        let session = session.clone();
        let loads = registry.clone();
        let place = mcp_late::Place {
            registry,
            all: Box::new(move |mut tools| {
                crate::browser_tool::guard_browser_mcp(&mut tools, browser.clone());
                tools.extend(login.clone());
                tools
            }),
            restore: Box::new(move || {
                // Looked at when the tools come: a `/resume` may have put another conversation in place since the start.
                if let Some(session) = &session
                    && !agent.messages().is_empty()
                    && let Err(e) = setup::restore_loads(&loads, &agent, session, None)
                {
                    crate::ext_host::log_line(&format!("the tools the session had loaded are not back: {e}"));
                }
            }),
        };
        mcp_late::LateServers::ask(mcp.late, mcp.known, place, ui_tx.clone(), &mcp_host)
    });
    let mut footer = footer_data::startup(&cwd, &cfg.model, cfg.thinking, &messages);
    follow_context_edit(&mut footer, session.as_ref());

    let (app_tx, app_rx) = unbounded_channel();
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let presence = Presence::default();
    tokio::spawn(swarm_tool::forward_switches(swarm_rx, cmd_tx.downgrade()));
    let (sync_tx, sync_rx) = unbounded_channel();
    let ext = Ext {
        host,
        ui: ui_tx.clone(),
        session: session.clone(),
        statuses: Arc::new(Mutex::new(BTreeMap::new())),
    };
    // The earlier conversation of a resumed session is shown before anything else: its branch is read and sent in
    // chunks while the UI thread draws, so the first frame does not wait for the whole file.
    if let Some(shared) = &session
        && !messages.is_empty()
    {
        while_loading(opening.as_ref(), || cmd_session::replay_session(shared, &ui_tx));
    }
    // A restart hands this session the state of the engine that started it (away mode with its events, the approval
    // mode): give it back before the session start, so the first frame and the continuation run are what the operator
    // left. An ordinary start of the session restores nothing.
    crate::restart::restore_carried_state(&ext, &agent);
    ui_tx.send(UiRequest::SetFooterData(Box::new(footer.clone()))).ok();
    let (theme, theme_problem) = start_theme(config.dir().path());
    report_problems(
        &ui_tx,
        config.dir().path(),
        &theme_problem.into_iter().chain(problems).collect::<Vec<String>>(),
    );
    show_startup_notices(&ui_tx, spidair_types::take_startup_notices());
    if let Some(text) = &args.folder_notice {
        ui_tx
            .send(UiRequest::Notify {
                text: text.clone(),
                level: Level::Info,
            })
            .ok();
    }
    ext.set_session(session.as_ref());
    ext.set_agent_model(&agent);
    {
        let _step = waiting("the extensions (the programs they start)");
        ext.emit(&agent, EventName::SessionStart, json!({}));
    }
    // Prompt words given on the command line start the conversation, as in Pi.
    if let Some(text) = args.initial_prompt(None) {
        cmd_tx.send(AppCommand::Prompt(text)).ok();
    }

    predicted_bust::process_start();
    let leads = session.as_ref().is_some_and(|s| lock(s).leads_mode());
    let session_long = session.as_ref().and_then(|s| lock(s).cache_retention());
    runner.swarm_leads().store(leads, Ordering::SeqCst);
    serve_session(Some(&runner), session.as_ref(), &agent, Some(&ui_tx));
    let scope = scope::initial(&config.settings().enabled_models, &config.available());
    let state = Arc::new(Mutex::new(Shared {
        footer,
        leads,
        scope,
        idle_asked: None,
        app_run: "none",
        connection: if config.available().is_empty() {
            first_login::Connection::None { asked: false }
        } else {
            first_login::Connection::Connected
        },
    }));
    let usage = usage_host::service(config.dir().path()).map_err(|e| Error::Config(format!("http client: {e}")))?;
    let skills_host = crate::skills_host::SkillsHost::new(
        &env,
        config.dir().path(),
        crate::skills::current_root(&env),
        Arc::clone(&control),
    );
    let prompts = prompts_for(&config, &env, &cwd, rewind.clone(), ui_tx.clone(), &control)
        .with_plan(wiring.clone(), base_prompt, base)
        .with_skills_host(skills_host);
    let controls = Controls {
        voice: Arc::clone(&voice_runtime),
        agent: agent.clone(),
        host: Arc::new(
            RpcHost::new(Arc::clone(&config), Arc::clone(&usage), &env, &cwd).with_cache(cache_options(
                config.dir().path(),
                session_long,
                cache_stats.clone(),
                bust.clone(),
            )),
        ),
        ui: ui_tx.clone(),
        approver: controls_approver,
        session: session.clone(),
        location: Arc::new(Mutex::new(Location {
            cwd: cwd.clone(),
            sessions_dir: config.sessions_dir(&cwd).ok(),
        })),
        config: Arc::clone(&config),
        edit_hook: Some(Arc::clone(&edit_hook)),
        commands: cmd_tx.downgrade(),
        relay_sync: sync_tx,
        state: Arc::clone(&state),
        agent_dir: config.dir().path().to_path_buf(),
        ext: ext.clone(),
        prompts: Arc::new(Mutex::new(prompts)),
        rewind: rewind.clone(),
        browser,
        looping,
        restart,
        todo,
        runner: Some(Arc::clone(&runner)),
        mcp: Some(Arc::clone(&mcp_host)),
        late,
        attendance: Attendance {
            presence: presence.clone(),
            waits: waits.clone(),
            patience: cache_notice::unattended_after(&env),
        },
        mail: Arc::default(),
        shell: Arc::clone(&shell),
        guard: Some(wiring.guard()),
    };
    controls.mail.follow(&controls);
    controls.refresh_commands();
    controls.welcome_without_a_provider();
    for provider in late_providers {
        tokio::spawn(ask_provider(controls.clone(), provider));
    }
    controls.restart.follow_voice({
        let voice = Arc::clone(&controls.voice);
        move || voice.carried()
    });
    voice_host::start_with_voice(&controls, crate::restart::carried_voice(session.as_ref()));
    // A restart that just happened says so and writes its session entry; an agent-requested one continues the run
    // once the relay is subscribed (below), so no event of the continuation is lost. The messages the old engine's
    // queues held are put back in the agent's queues and sent with that continuation or in a run of their own.
    let restart_start = crate::restart::after_restart(session.as_ref(), &ui_tx);
    if let (None, Some(session)) = (&restart_start, &session) {
        crate::restart::offer_unsent(session, &ui_tx);
    }
    let restart_queued = restart_start.as_ref().is_some_and(|start| !start.queued.is_empty());
    // The start fills the models.dev catalogue itself when there was nothing to read (see `wants_models_dev_fetch`):
    // one fetch, off the UI thread, the same path Ctrl+R takes, its answer arriving as `UiRequest::ModelsRefreshed`.
    // The first frame does not wait for it, a dead endpoint is one quiet footer line, and nothing retries it.
    if fill_the_catalog {
        controls.refresh_models(Refresh::Startup);
    }

    // The welcome's reads (Resume and Todo lists, counts, usage) run in the background; the UI shows them when they arrive.
    if let Ok(dir) = config.sessions_dir(&cwd) {
        let reads = welcome_recent::Reads {
            dir,
            cwd: cwd.clone(),
            current: session.as_ref().map(|s| lock(s).path().to_owned()),
            agent_dir: config.dir().path().to_owned(),
            no_context_files: args.child.no_context_files,
            providers: welcome_recent::reached(&config),
            append_system_prompt: args.append_system_prompt.is_some(),
        };
        controls.prompts.lock().unwrap_or_else(PoisonError::into_inner).welcome = Some(reads.clone());
        welcome_recent::spawn(reads, ui_tx.clone());
    }
    let (stop_tx, stop_rx) = oneshot::channel();
    let (usage_tx, usage_rx) = unbounded_channel();
    let relay = Relay {
        controls: controls.clone(),
        saves: spidair_session::SaveWatch::default(),
        app: app_tx,
        rewind: rewind.clone(),
        budget,
        runs: Arc::clone(runner.registry()),
        usage,
        usage_tx,
        usage_fetching: false,
        last_todo: None,
    };
    let relaying = tokio::spawn(relay_until_stopped(
        agent.subscribe_effects(),
        relay,
        usage_rx,
        stop_rx,
        sync_rx,
    ));
    let (stop_runs_tx, stop_runs_rx) = oneshot::channel();
    let showing = tokio::spawn(show_until_stopped(
        Arc::clone(runner.registry()),
        ui_tx.clone(),
        stop_runs_rx,
    ));
    if let Some(start) = &restart_start {
        agent.requeue(start.queued.steering.clone(), start.queued.follow_up.clone());
    }
    inbox_host::start(&controls);
    // The results an earlier engine did not get to deliver, now that the relay saves and shows what the agent does.
    let owed = crate::subagents::owed_runs(Some(&runner), session.as_ref());
    let folder_question = args.folder_question.clone();
    let commands = tokio::spawn(async move {
        if let Some(folder) = folder_question {
            controls.ask_start_folder(&folder).await;
        }
        deliver_owed(&controls, owed).await;
        controls.resume_runs().await;
        apply_commands(controls, cmd_rx).await
    });
    if let Some(start) = restart_start {
        if let Some(text) = start.continuation {
            cmd_tx.send(AppCommand::Continuation(text)).ok();
        }
        if restart_queued {
            cmd_tx.send(AppCommand::StartQueued).ok();
        }
    }
    let (stop_asks_tx, stop_asks_rx) = oneshot::channel();
    tokio::spawn(approval_forward::forward_asks(
        ask_rx,
        ui_tx.clone(),
        waits,
        stop_asks_rx,
    ));
    // A local model that is starting or stopping says so in the prompt frame (llama-swap's `GET /running`).
    crate::local_state::watch(ui_tx.clone(), agent.clone(), &env);
    // A dev build behind main says so once (off the hot path: a background git read, see `behind_main`).
    crate::behind_main::watch(ui_tx.clone(), &env);
    // The Jobs tab's shell: the program `jobs.shell` names when it exists, else the detected default, said once.
    let shell_settings =
        cmd_io::read_settings(&config.dir().path().join("settings.json")).unwrap_or_else(|_| json!({}));
    let pins: Vec<PathBuf> = spidair_tui::settings::pins::pins_of(&shell_settings)
        .into_iter()
        .map(PathBuf::from)
        .collect();
    {
        let (ui, named) = (ui_tx.clone(), env.get("SPIDAIR_SHELL"));
        // The detection asks for a file in every folder of PATH, and one of them can be on a network drive.
        let find = move || {
            let _step = behind("the shells of this machine (the folders of PATH)");
            let shell = crate::jobs_shell::startup(&shell_settings, named.as_deref());
            if let Some(text) = spidair_tui::panel::side::jobs::shell_detect::missing_notice(&shell) {
                ui.send(UiRequest::Notice { text }).ok();
            }
            ui.send(UiRequest::SetJobsShell(shell.program)).ok();
        };
        std::thread::Builder::new()
            .name("spidair-shells".into())
            .spawn(find)
            .ok();
    }

    let keys_file = config.dir().path().join("keybindings.json");
    let welcome = welcome_info(&agent.config().model);
    // The boot animation's decision, read here at startup (before the UI thread detects the terminal).
    let boot = cmd_io::boot_animation_on(config.dir().path(), env.get("SPIDAIR_BOOT").as_deref());
    let feed = env.home().ok().and_then(|home| panel_host::browser_feed(&home, &panel));
    // The icon mode from `status-line.icons`, read here at startup (the same file as the subagent settings).
    let icons = icon_mode::load(&env, std::env::current_exe().ok().as_deref());
    let prefs_dir = config.dir().path().to_path_buf();
    // A stop request (SIGTERM or SIGHUP) ends the UI as Ctrl+C does, so the terminal is restored; the exit code is the
    // request's (see `signals`).
    let stop_code = Arc::new(AtomicU8::new(0));
    let mut stops = signals::stop_requests()?;
    {
        let stop_code = Arc::clone(&stop_code);
        let ui_tx = ui_tx.clone();
        tokio::spawn(async move {
            if let Some(code) = stops.recv().await {
                stop_code.store(code, Ordering::SeqCst);
                ui_tx.send(UiRequest::Stop).ok();
            }
        });
    }
    // A launcher's restart candidate is up: its session is open and its UI starts now. The launcher starts the previous build
    // when this build exits non-zero before the file exists (see `launcher`).
    if let Some(file) = args.launcher_handover.as_deref() {
        std::fs::write(spidair_tui::app::ready_marker(file), b"").ok();
    }
    let ui = App::run_after(
        opening,
        move || {
            let app = ui_app(&keys_file, plan, link, icons, theme, &config, &cwd)
                .starting_in(cwd.clone())
                .with_file_pins(pins.clone())
                .with_edit_baselines(baselines.clone())
                .with_boot_animation(boot)
                .with_presence(presence)
                .with_welcome_info(welcome);
            panel_host::mount(app, panel, feed, prefs_dir, side_views())
        },
        app_rx,
        ui_rx,
        cmd_tx,
    )
    .await;
    // The app dropped its command sender on return: the command loop ends once it has taken the last commands.
    let exit_session = match commands.await {
        Ok(session) => session,
        Err(e) => {
            crate::ext_host::log_line(&format!("command loop stopped: {e}"));
            None
        }
    };
    // The operator quit (a successful restart execs inside `App::run`, so it never reaches this line): herdr releases
    // the pane and its pane file is removed (the herdr port acts on `reason: "quit"` only).
    ext.emit(&agent, EventName::SessionShutdown, json!({"reason": "quit"}));
    // Ended from outside (a closed terminal, a stop signal), not by the operator's quit: the working runs are revived
    // with the session. Before the shutdown, whose cancels suspend them.
    if ended_from_outside(stop_code.load(Ordering::SeqCst), ui.is_err()) {
        spidair_subagents::runner::hold_live_for_resume();
    }
    agent.shutdown().await;
    wiring.session_end();
    runner.stop_all().await;
    stop_tx.send(()).ok();
    stop_runs_tx.send(()).ok();
    stop_asks_tx.send(()).ok();
    if let Err(e) = relaying.await {
        crate::ext_host::log_line(&format!("event relay stopped: {e}"));
    }
    if let Err(e) = showing.await {
        crate::ext_host::log_line(&format!("run panel stopped: {e}"));
    }
    ui?;
    // `App::run` returned, so the terminal is back on the normal screen. A `/restart` never gets here: its hand-over
    // execs the new engine (or, on Windows, exits with its status) inside `App::run`.
    if let Some(why) = restarting.failure() {
        // The screen it was shown on is gone, and it never got a frame there.
        writeln!(io::stdout(), "{why}").ok();
    }
    resume_hint::print_on_exit(exit_session.as_ref());
    Ok(stop_code.load(Ordering::SeqCst))
}

/// Whether this start cannot go on without the models of the external provider `name`, which nobody knows yet: a model was
/// asked for on the command line or by the session that is resumed (it can be one of these), the settings name the
/// provider, or there is no other model.
fn needs_provider(args: &Args, config: &Config, name: &str) -> bool {
    let settings = config.settings();
    let asked = args.model.is_some() || args.provider.is_some() || args.resume || args.session.is_some();
    asked
        || settings.default_provider.as_deref() == Some(name)
        || settings.enabled_models.iter().any(|pattern| pattern.contains(name))
        || config.available().is_empty()
}

/// Whether the command line names a model of the provider `name` that the list of its last start does not have: only the
/// program can say whether it has it by now, and without it this start would end, as every later one.
fn asks_for_an_unknown_model(args: &Args, config: &Config, name: &str) -> bool {
    let named = setup::model_pattern(args, None).ok().flatten();
    named.is_some_and(|pattern| {
        pattern.strip_prefix(name).is_some_and(|rest| rest.starts_with('/')) && config.resolve(Some(&pattern)).is_err()
    })
}

/// Asks an external provider for its models behind the screen; the `/model` list follows when they are others than before.
async fn ask_provider(controls: Controls, provider: crate::external_host::LateProvider) {
    let name = provider.name().to_owned();
    let step = behind(crate::external_host::asked_for(&name));
    let answer = provider.ask(&controls.agent_dir).await;
    drop(step);
    match answer {
        Ok(None) => {}
        Ok(Some(models)) => {
            controls.config.external_answered(&name, models);
            match controls.host.reread_models() {
                Ok(_) => controls.refresh_commands(),
                Err(e) => controls.notify(format!("{name}: the model list was not re-read: {e}"), Level::Warning),
            }
        }
        Err(e) => {
            let text = format!("external provider: {e}");
            crate::ext_host::log_line(&text);
            controls.notify(text, Level::Warning);
        }
    }
}

/// The footer's context percent follows Pi's usage after a context edit, when the resumed session says so.
fn follow_context_edit(footer: &mut FooterData, session: Option<&SharedSession>) {
    if let Some(session) = session {
        footer.set_context_edited(lock(session).context_edit_follows_usage());
    }
}

/// The UI's app: the plan mode of the agent, and Pi's key defaults with the user's `keybindings.json` applied (read
/// here, on the UI thread), and the `paste-file` settings of the session of `cwd`.
#[expect(
    clippy::too_many_arguments,
    reason = "the UI's app is built from the keys, the plan, the icons, the theme and the session's folder"
)]
fn ui_app(
    keys_file: &Path,
    plan: PlanMode,
    link: PlanLink,
    icons: IconMode,
    theme: Theme,
    config: &Config,
    cwd: &Path,
) -> App {
    let themes = config.dir().path().join(spidair_tui::theme::USER_THEMES_DIR);
    let voice = crate::settings_voice::configured(&config.settings().voice);
    let restart_draft = crate::restart::start_value(spidair_tui::app::RESTART_DRAFT_ENV);
    let restart_draft_file = crate::restart::start_value(spidair_tui::app::RESTART_DRAFT_FILE_ENV);
    let app = App::new(theme)
        .with_themes_dir(themes)
        .with_reminders(spidair_todo::RemindersFile::in_dir(config.dir().path()))
        .with_plan_mode(plan, link)
        .with_voice_configured(voice)
        .with_restart_draft(restart_draft)
        .with_restart_draft_file(restart_draft_file);
    let mut app = crate::paste_file_host::apply(app, config, cwd);
    app.set_icon_mode(icons);
    app.set_keybindings(Keymap::load(keys_file), Instant::now());
    app.set_runs_dir(spidair_subagents::runner::runs_dir(config.dir().path()));
    app
}

/// The agent's runner and the tools it offers at the top level: `subagent` when the depth allows it, and the MCP tools.
/// This process is the top-level session (children run in rpc mode), so it has no supervisor to contact. The problems
/// of the agent definitions come back for [`report_problems`].
#[expect(
    clippy::too_many_arguments,
    reason = "what the runner and the tools are built from, and whether the MCP servers may answer later"
)]
async fn runner_and_tools(
    config: &Arc<Config>,
    env: &Env,
    cwd: &Path,
    approver: &Arc<Approver>,
    budget: &BudgetLink,
    approval: &Arc<dyn AskBridge>,
    behind_the_screen: bool,
) -> (Arc<Runner>, Vec<Arc<dyn Tool>>, Vec<String>, mcp_tools::Asked) {
    let depth = crate::subagents::spawn_depth(env);
    let (settings, searched) = subagent_settings_found(env, std::env::current_exe().ok().as_deref());
    // The notice of a searched config file goes to the log: the terminal is the UI's from the alternate screen on.
    if let Some(path) = searched {
        let line = format!("subagent settings from {}", path.display());
        append_log(config.dir().path(), &[line]);
    }
    // The headless profile forces subagents and MCP off: no subagent tool, and no MCP server starts.
    let headless = prompt::is_headless(config.profile().as_deref());
    let subagent = !headless && settings.offered(depth).0;
    // The servers are asked for their tools behind the screen: only what their caches hold is there now.
    let asked = if headless || !behind_the_screen {
        None
    } else {
        mcp_tools::setup_late(env, config.dir().path())
    };
    let (mcp_tools, asked) = if let Some(asked) = asked {
        (asked.known.values().flatten().cloned().collect(), asked)
    } else {
        let mcp = if headless {
            mcp_tools::Mcp::none()
        } else {
            mcp_tools::setup(env, config.dir().path()).await
        };
        let asked = mcp_tools::Asked {
            bundles: mcp.bundles,
            known: BTreeMap::new(),
            late: Vec::new(),
        };
        (mcp.tools, asked)
    };
    let child = child_hook(asked.bundles.clone(), Some(Arc::clone(approver)));
    let (runner, problems) = subagent_runner(config, env, cwd, settings, depth, child);
    runner.track_commitments(&budget.commitments());
    let mut tools: Vec<Arc<dyn Tool>> = if subagent {
        let tool = SubagentTool::with_budget(Arc::clone(&runner), budget.remaining())
            .with_model_reader(crate::subagents::model_reader(config))
            .with_model_approval(crate::subagents::model_approval(approver, Some(Arc::clone(approval))));
        let mut offered: Vec<Arc<dyn Tool>> = vec![Arc::new(tool)];
        // The state of the runs of this session (Node's `swarm_status`), as `subagent_tools` offers it in the other
        // modes. The top level only: Node's subagents-tree skips children.
        if depth == 0 {
            offered.push(Arc::new(spidair_subagents::swarm_status::SwarmStatusTool::new(
                Arc::clone(runner.registry()),
            )));
        }
        offered
    } else {
        Vec::new()
    };
    tools.extend(mcp_tools);
    (runner, tools, problems, asked)
}

/// Notices on the screen at `level`: the agent's notices are info notices that fade (see
/// `spidair_agent::AgentConfig::notify`), the extension timer's are warnings.
fn notice_notifier(ui: UnboundedSender<UiRequest>, level: Level) -> spidair_agent::Notifier {
    Arc::new(move |text: &str| {
        ui.send(UiRequest::Notify {
            text: text.to_owned(),
            level,
        })
        .ok();
    })
}

/// The startup notices (see `spidair_types::startup_notice`) as warnings on the screen. The UI thread reads them once it
/// has the terminal; the messages wait in its channel until then.
fn show_startup_notices(ui: &UnboundedSender<UiRequest>, notices: Vec<String>) {
    for text in notices {
        ui.send(UiRequest::Notify {
            text,
            level: Level::Warning,
        })
        .ok();
    }
}

/// The theme `settings.json` names (`theme`), from the built-ins or the agent's themes folder. Absent, it is the default;
/// a name that does not load is the default too, and the reason is the notice.
fn start_theme(agent_dir: &Path) -> (Theme, Option<String>) {
    let name = cmd_io::read_settings(&agent_dir.join("settings.json"))
        .ok()
        .and_then(|settings| settings.get("theme").and_then(Value::as_str).map(str::to_owned));
    let Some(name) = name else {
        return (Theme::default(), None);
    };
    match spidair_tui::theme::named(&name, &agent_dir.join(spidair_tui::theme::USER_THEMES_DIR)) {
        Ok(theme) => (theme, None),
        Err(e) => (
            Theme::default(),
            Some(format!("theme {name} does not load: {e}; the default theme is used")),
        ),
    }
}

/// The problems of the agent definitions, in the log and as warnings on the screen: the terminal is the UI's from the
/// alternate screen on, so nothing goes to stderr here.
fn report_problems(ui: &UnboundedSender<UiRequest>, agent_dir: &Path, problems: &[String]) {
    append_log(agent_dir, problems);
    for text in on_screen(problems) {
        ui.send(UiRequest::Notify {
            text: text.clone(),
            level: Level::Warning,
        })
        .ok();
    }
}

/// What the relay and the command loop both change: the footer's values and the session's swarm mode.
struct Shared {
    footer: FooterData,
    leads: bool,
    /// The timestamp of the response whose idle period the cache question was asked for (or logged): one question per
    /// idle period, so a new response (a new timestamp) asks again.
    idle_asked: Option<u64>,
    /// The models Ctrl+P cycles and `/model` lists, as `provider/id`; `None` is all of them (the favourites set it).
    scope: Option<Vec<String>>,
    /// The last run event the app was sent (`AgentStart` or `AgentEnd`; `none` before any): where the app's running flag
    /// stands. A prompt that meets a busy agent logs it (see the `Prompt` arm of `apply`).
    app_run: &'static str,
    /// Whether a provider is connected (see [`first_login`]).
    connection: first_login::Connection,
}

fn lock_state(state: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The host side of the slash commands: the agent, the catalogue and providers (the rpc host's), the UI, the session
/// (and the directory its files are in), and the state shared with the relay. `commands` is weak: a strong sender
/// here would keep the command loop from ending when the app quits.
/// How long an Esc waits for the aborted run to end before its queued messages are left queued.
const ABANDON_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Clone)]
pub(crate) struct Controls {
    agent: Agent,
    host: Arc<dyn Host>,
    pub(crate) ui: UnboundedSender<UiRequest>,
    /// The session's approval grants: `/new` and `/resume` forget them.
    approver: Arc<Approver>,
    pub(crate) session: Option<SharedSession>,
    /// Where the run works: its folder and the folder's session files (see [`folder::Location`]).
    location: Arc<Mutex<Location>>,
    /// The config the folder's session directory is read from when the run moves to another folder.
    config: Arc<Config>,
    /// The edit baselines' hook, which follows the run's folder (`None` in tests).
    edit_hook: Option<Arc<EditBaselineHook>>,
    commands: WeakUnboundedSender<AppCommand>,
    /// Asks the relay to pass on the events queued so far, then acks (see [`Controls::settle`]).
    relay_sync: UnboundedSender<oneshot::Sender<()>>,
    state: Arc<Mutex<Shared>>,
    /// The agent dir (`settings.json`).
    agent_dir: PathBuf,
    /// The default-on and user extensions: they see each prompt, and the events the relay passes on.
    ext: Ext,
    /// The skill, brief and checkpoint preparation of the prompts, with the plan wiring (see [`Prompts`]).
    prompts: Arc<Mutex<Prompts>>,
    /// The session's checkpoints for `/rewind` (see `cmd_rewind::follow_session`).
    pub(crate) rewind: Option<Arc<Rewind>>,
    /// The browser the `browser_view` tool shares: the Browser tab's URL bar opens it too.
    browser: Option<crate::browser_tool::SharedHost>,
    /// The `/loop` state and its driver (see `loop_host`).
    looping: Arc<Mutex<loop_host::Loop>>,
    /// The restart the engine accepted and has not handed over yet, and the state its tool and the hand-over share
    /// (see [`crate::restart`]).
    restart: Arc<crate::restart::Handle>,
    /// The task list the `todo` tool writes, replaced by the session's branch on a switch (`Controls::session_switched`).
    todo: TodoStore,
    /// The subagent runner the Jobs tab stops and replies to; `None` where no runs are started (tests).
    runner: Option<Arc<Runner>>,
    /// The voice runtime: the helper process while voice is on (see `voice_host`).
    voice: Arc<voice_host::Voice>,
    /// The MCP servers `/mcp` lists and acts on; `None` where no servers are set up (tests).
    mcp: Option<Arc<crate::mcp_host::McpHost>>,
    /// The MCP servers asked behind the screen, when the start had to ask any.
    late: Option<Arc<mcp_late::LateServers>>,
    /// Whether the operator is there to be asked (see [`money_question`]).
    attendance: Attendance,
    /// The messages of `spidair send`.
    mail: Arc<mail::Mail>,
    /// The user's own command that runs (`!command`, see [`user_shell`]).
    shell: Arc<user_shell::UserShell>,
    /// The guard that hides the secrets of the user's own commands; `None` in tests.
    guard: Option<Arc<spidair::guard::GuardHook>>,
}

impl Controls {
    /// Ends the answer in progress, if any, and waits until the relay has passed on every event the agent emitted so
    /// far, before the conversation changes (Pi aborts first). Without this, the tail of the old answer could be saved
    /// to, or shown in, the session that replaces it. No run starts while the returned value is held (a background job that
    /// ends starts one otherwise): hold it until the other conversation is in place.
    pub(crate) async fn settle(&self) -> Held {
        let held = self.agent.take_over().await;
        let (ack, relayed) = oneshot::channel();
        // A relay that has stopped drops the ack: nothing is left to wait for.
        if self.relay_sync.send(ack).is_ok() {
            relayed.await.ok();
        }
        held
    }

    /// The text the agent gets for a user prompt (see [`Prompts::prepare`]).
    fn prepare(&self, text: &str) -> String {
        let mut prompts = self.prompts.lock().unwrap_or_else(PoisonError::into_inner);
        prompts.prepare(&self.agent, text)
    }

    /// The conversation was replaced (see [`Prompts::conversation_replaced`]): the tools loaded are the new one's (see
    /// [`setup::restore_loads`]). `cut_from` is the session it was cut out of, when it is a part of the one before.
    fn conversation_replaced(&self, cut_from: Option<String>) {
        if let (Some(registry), Some(session)) = (self.agent.config().lazy_tools, &self.session)
            && let Err(e) = setup::restore_loads(&registry, &self.agent, session, cut_from)
        {
            self.notify(
                format!("The session's loaded tools were not restored: {e}"),
                Level::Warning,
            );
        }
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .conversation_replaced();
    }

    fn notify(&self, text: String, level: Level) {
        self.ui.send(UiRequest::Notify { text, level }).ok();
    }

    /// The agent did not take the operator's `text`: it is stopping for a restart. The text goes back to the editor, whose draft
    /// the new engine starts with, and a notice says so.
    fn say_if_not_sent(&self, taken: bool, text: String) {
        if taken {
            return;
        }
        self.voice.off_note_taken_back();
        let notice = format!("not sent, the engine is stopping for a restart: {text}");
        self.ui.send(UiRequest::Dequeued(vec![text])).ok();
        self.notify(notice, Level::Warning);
    }

    /// The cache warning of a switch that makes the next prompt re-read the context (`cache-control.warn`: false turns
    /// it off). `warning` gets the context of the last response, in tokens. It is shown at the switch, not at the next
    /// prompt.
    fn warn_cache_switch(&self, warning: impl FnOnce(u64) -> Option<String>) {
        if !cache_notice::warn_enabled(&Env::process()) {
            return;
        }
        let context = cache_idle::last_response(&self.agent.messages()).map_or(0, |(_, tokens)| tokens);
        if let Some(text) = warning(context) {
            self.ui.send(UiRequest::CacheBust { text }).ok();
        }
    }

    /// Esc while the agent runs (Node's `abortAndSendQueued`): the queued messages leave the queue and the run is
    /// aborted. They go out as the next run once the aborted one has ended. The aborted run does not take them itself
    /// (see `Agent::abort`).
    fn abort_and_send_queued(&self) {
        if self.end_wait() {
            return;
        }
        let controls = self.clone();
        tokio::spawn(async move {
            let takes_images = controls.takes_images();
            let sent = controls
                .agent
                .abort_and_send_queued(ABANDON_WAIT, |text| {
                    let images = images::image_blocks(&text, takes_images);
                    images::message(text, images)
                })
                .await;
            if !sent {
                controls
                    .ui
                    .send(UiRequest::Notify {
                        text: "esc did not stop the running tool; the queued messages stay queued. Esc again to retry."
                            .into(),
                        level: Level::Warning,
                    })
                    .ok();
            }
        });
    }

    /// Ends the wait of the run's request for a usage window or a refusal; false when nothing waits. A new run would only
    /// wait again, so the messages typed meanwhile go back to the editor.
    fn end_wait(&self) -> bool {
        if self.agent.request_wait().is_none() {
            return false;
        }
        let texts = self.take_queued();
        self.agent.abort();
        if !texts.is_empty() {
            self.ui.send(UiRequest::Dequeued(texts)).ok();
        }
        true
    }

    /// Whether the model takes images in a prompt (its `input` lists them).
    fn takes_images(&self) -> bool {
        self.agent.config().model.input.contains(&InputModality::Image)
    }

    /// The message of a prompt the operator typed: the image files its words name are sent with the text. `prepare` adds
    /// what the prompts add to a user prompt (the brief, a skill's text); steering is sent as it was typed.
    fn prompt_message(&self, typed: &str, prepare: bool) -> UserMessage {
        let images = images::image_blocks(typed, self.takes_images());
        let text = if prepare { self.prepare(typed) } else { typed.to_owned() };
        images::message(text, images)
    }

    /// [`Self::prompt_message`] of what was typed (or the restart's own message): the first one after voice ended tells the
    /// agent so, in front of the words.
    fn typed_message(&self, typed: &str, prepare: bool) -> UserMessage {
        let mut message = self.prompt_message(typed, prepare);
        if self.voice.off_note_due(&self.agent, typed) {
            images::put_in_front(&mut message, spidair_types::VOICE_OFF_NOTE);
        }
        message
    }

    /// Alt+Up (Node's restore of queued messages): the queued texts leave the queue and go to the app's editor.
    fn dequeue(&self) {
        self.ui.send(UiRequest::Dequeued(self.take_queued())).ok();
    }

    /// The queued steering and follow-up messages, taken out of the queues: they are not sent by the agent any more.
    fn take_queued(&self) -> Vec<String> {
        let (steering, follow_up) = self.agent.clear_queues();
        self.voice.off_note_taken_back();
        steering
            .into_iter()
            .chain(follow_up)
            .filter(|text| !text.is_empty())
            .map(|text| spidair_types::without_voice_note(&text).to_owned())
            .collect()
    }

    /// Where `/fork` and `/clone` send the branch they made: taken on in a task of its own (the choice comes back
    /// from a dialog, which the command loop does not wait for).
    fn branching(&self) -> impl FnOnce(Branch) + Send + 'static {
        let controls = self.clone();
        move |branch| {
            tokio::spawn(async move { controls.take_branch(branch).await });
        }
    }

    /// Changes the footer's values and shows them.
    fn footer(&self, change: impl FnOnce(&mut FooterData)) {
        let mut state = lock_state(&self.state);
        change(&mut state.footer);
        self.ui
            .send(UiRequest::SetFooterData(Box::new(state.footer.clone())))
            .ok();
    }

    /// What a finished `/login` does: the host re-reads `auth.json`, and the current model is switched to again, so its
    /// provider is rebuilt with the new credentials and the model list shows the newly usable models.
    fn on_login(&self) -> cmd_login::OnStored {
        let host = Arc::clone(&self.host);
        let agent = self.agent.clone();
        let commands = self.commands.clone();
        let (state, config) = (Arc::clone(&self.state), Arc::clone(&self.config));
        Arc::new(move |_provider: &str| {
            if host.reload_credentials().is_err() {
                return;
            }
            let (provider, model_id) = first_login::model_after_login(&state, &config).unwrap_or_else(|| {
                let model = agent.config().model;
                (model.provider, model.id)
            });
            if let Some(tx) = commands.upgrade() {
                tx.send(AppCommand::SetModel { provider, model_id }).ok();
            }
        })
    }

    /// Tells the extensions the model the agent has now (herdr shows it, and its resume command names it).
    fn model_changed(&self) {
        let model = self.agent.config().model;
        self.ext.set_agent_model(&self.agent);
        let named = json!({"model": {"provider": model.provider, "id": model.id}});
        self.ext.emit(&self.agent, EventName::ModelSelect, named);
    }

    /// `/model`: the rpc `set_model` switch, then the footer and the success notice. The switch is recorded in the
    /// session (`model_change`), which is what a resume reads back: without the entry, resuming the session reverts to
    /// the model the session last recorded.
    fn set_model(&self, provider: &str, model_id: &str) {
        let from = self.agent.config().model;
        match spidair_rpc::switch_model(&self.agent, self.host.as_ref(), provider, model_id) {
            Ok(model) => {
                lock_state(&self.state).connection = first_login::Connection::Connected;
                // The session keeps the level the operator chose. A model that lacks it sends another, which the footer
                // shows (`spidair_rpc::sent_level`): not a choice, so it is not recorded, and a resume works it out again.
                let thinking = self.agent.config().thinking;
                let recorded = match &self.session {
                    Some(session) => lock(session)
                        .append_model_change(&model.provider, &model.id)
                        .map(|_| ())
                        .map_err(|e| e.to_string()),
                    None => Ok(()),
                };
                self.footer(|f| {
                    f.model = Some(model.id.clone());
                    f.provider = Some(model.provider.clone());
                    f.context_window = model.context_window;
                    f.thinking_level = model.reasoning.then(|| thinking.as_str().to_owned());
                });
                match recorded {
                    Ok(()) => self.notify(format!("Model: {}/{}", model.provider, model.id), Level::Info),
                    Err(e) => self.notify(
                        format!(
                            "Model: {}/{} (the session could not record it, a resume will use the configured model: {e})",
                            model.provider, model.id
                        ),
                        Level::Error,
                    ),
                }
                self.model_changed();
                let long_retention = self.long_retention();
                self.warn_cache_switch(|tokens| model_switch_warning(&from, &model, tokens, long_retention));
            }
            Err(message) => self.notify(message, Level::Error),
        }
        self.refresh_commands();
    }

    /// The Settings tab: saves one setting where its row says (settings.json, web-search.json for a search provider, or
    /// the session), says when it takes effect, and sends the rows again.
    async fn save_setting(&self, save: &SaveKey, value: &Value) {
        let result = match save {
            SaveKey::Setting { path } => cmd_io::save_setting(&self.agent_dir, path, value.clone()),
            SaveKey::Pins { before } => cmd_io::save_pins(&self.agent_dir, before, value),
            SaveKey::UserSetting { path } => {
                let saved = cmd_io::save_setting_in(&user_settings_path(&Env::process()), path, value.clone());
                if saved.is_ok() {
                    self.send_icon_mode();
                }
                // The secret guard follows its settings at once, whichever user setting was saved.
                let follow = |wiring: &crate::wiring::Wiring| wiring.follow_secret_guard(&Env::process(), &self.cwd());
                let prompts = self.prompts.lock().unwrap_or_else(PoisonError::into_inner);
                for problem in prompts.wiring.as_ref().map(follow).unwrap_or_default() {
                    self.notify(problem, Level::Warning);
                }
                saved
            }
            SaveKey::SearchProvider { id } => {
                spidair_search::set_provider_enabled(&self.agent_dir, id, value.as_bool().unwrap_or(false)).map(|_| ())
            }
            SaveKey::Session {
                key: SessionKey::CacheRetention,
            } => self.save_cache_retention(value),
            // The thinking level is `/thinking`'s own change: it clamps, records, shows the footer and the cache warning,
            // and says so itself.
            SaveKey::Session {
                key: SessionKey::Thinking,
            } => {
                match value.as_str().and_then(|text| text.parse::<ThinkingLevel>().ok()) {
                    Some(level) => self.set_thinking(level).await,
                    None => self.notify(
                        format!("Settings not saved: {value} is not a thinking level"),
                        Level::Error,
                    ),
                }
                return self.refresh_commands();
            }
        };
        match result {
            Ok(()) => self.notify(settings_rows::saved_notice(save, value), Level::Info),
            Err(e) => self.notify(format!("Settings not saved: {e}"), Level::Error),
        }
        self.refresh_commands();
    }

    /// The `/model` panel's subagent list: the model subagents run on when neither the call nor their agent names one,
    /// written to the config file's `subagents.defaultModel`. Takes effect at the next session.
    fn set_subagent_model(&self, provider: &str, model_id: &str) {
        let id = format!("{provider}/{model_id}");
        let exe = std::env::current_exe().ok();
        let path = crate::subagents::config_file(&Env::process(), exe.as_deref());
        match crate::subagents::save_default_model(&path, &id) {
            Ok(()) => self.notify(
                format!("Subagent model: {id}. Takes effect at the next session."),
                Level::Info,
            ),
            Err(e) => self.notify(format!("Subagent model not saved: {e}"), Level::Error),
        }
    }

    /// Ctrl+R in the `/model` panel, and the start's own fill when nothing was cached ([`Refresh`] says which): re-read
    /// the model sources (the discovery providers' `/models` and `models.json`) on its own task, so the relay loop keeps
    /// running, and hand the answer to the panel on the UI channel. The panel says `refreshing…` until then; a source
    /// that failed is named in the panel instead of one generic error. The start's fetch is quiet: models.dev failing it
    /// is one footer line (`models.dev: offline · catalog only`) and no dialog, since nobody asked for it; a later
    /// fetch that answers takes the line away again.
    fn refresh_models(&self, why: Refresh) {
        let ui = self.ui.clone();
        let host = Arc::clone(&self.host);
        let scope = lock_state(&self.state).scope.clone();
        tokio::spawn(async move {
            let answer = host.refresh_models().await;
            let sources = host.model_sources();
            let models: Vec<ModelInfo> = scope::panel_models(answer.models, scope.as_deref())
                .iter()
                .map(model_info)
                .collect();
            // The models.dev line of the errors, when that source is what failed (`models.dev: offline|503|parse`).
            let failed = answer
                .errors
                .iter()
                .find(|e| e.starts_with(MODELS_DEV_PREFIX))
                .map(|e| format!("{e} · catalog only"));
            let status: Option<Option<String>> = match (why, failed) {
                // The start's own fetch failing: one quiet footer line, and never a dialog. It answered: nothing to say.
                (Refresh::Startup, line) => Some(line),
                // A fetch the operator asked for names its errors in the panel they are looking at; when one answers,
                // it takes away the line a failed start left behind.
                (Refresh::Asked, Some(_)) => None,
                (Refresh::Asked, None) => Some(None),
            };
            if let Some(text) = status {
                ui.send(UiRequest::SetStatus {
                    key: MODELS_DEV_STATUS.to_owned(),
                    text,
                })
                .ok();
            }
            let refresh = ModelRefresh {
                // The read's own generation: two refreshes may answer in either order, and the panel keeps the newer.
                generation: answer.generation,
                models,
                errors: answer.errors,
                sources,
            };
            ui.send(UiRequest::ModelsRefreshed(Box::new(refresh))).ok();
        });
    }

    /// `/thinking`: the chosen level, clamped to the model as the rpc command does, then the footer. A change is recorded
    /// in the session (`thinking_level_change`), which is what a resume reads back. A change that re-reads the cached
    /// prompt (another level on a model without a cache-safe switch, thinking off or on) is put to the operator first (see `predicted_bust`): switch now, compact and then switch, or keep the level.
    async fn set_thinking(&self, level: ThinkingLevel) {
        let config = self.agent.config();
        let (model, before) = (config.model, config.thinking);
        let target = spidair_rpc::clamp(&model, level);
        let chosen = self.agent.chosen_thinking();
        let mut switch_now = false;
        let fixed = self.agent.request_thinking();
        let asks = |effort: &ThinkingLevel| spidair_provider::rereads_the_cache(&model, Some(*effort), before, target);
        if let Some(effort) = fixed.filter(asks) {
            // Not changed yet: the question is read over the level in force.
            self.show_level_in_force();
            match predicted_bust::ask_level(self, effort, target).await {
                // Switch now: the next request sends the level, and re-reads the prompt.
                Some(0) => switch_now = true,
                // Compact, then switch: the level rides on the compaction's rewrite.
                Some(1) if self.compact().await => {}
                Some(1) => return,
                _ => {
                    self.notify(format!("Thinking level: {} (kept)", before.as_str()), Level::Info);
                    return;
                }
            }
        }
        // Not asked, so nothing was fixed a moment ago: a run whose first request went out since then refuses the change, which
        // is asked when the level is chosen again.
        let applied = if switch_now {
            // The next request sends the level as its fixed effort. Its re-read was agreed to: it is no bust to report.
            let applied = spidair_rpc::set_thinking(&self.agent, target);
            self.agent.set_request_thinking(Some(applied));
            self.host.expect_rewrite();
            applied
        } else {
            match spidair_rpc::set_thinking_unless_fixed(&self.agent, target) {
                Ok(applied) => applied,
                Err(refusal) => {
                    self.show_level_in_force();
                    self.notify(refusal, Level::Error);
                    return;
                }
            }
        };
        let recorded = match &self.session {
            Some(session) if applied != chosen => lock(session)
                .append_thinking_level_change(applied)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            _ => Ok(()),
        };
        let reasoning = self.agent.config().model.reasoning;
        self.footer(|f| f.thinking_level = reasoning.then(|| applied.as_str().to_owned()));
        let text = if applied == before {
            format!("Thinking level: {}", applied.as_str())
        } else {
            format!(
                "Thinking level: {}. It applies from your next request.",
                applied.as_str()
            )
        };
        match recorded {
            Ok(()) => self.notify(text, Level::Info),
            Err(e) => self.notify(
                format!(
                    "Thinking level: {} (the session could not record it, a resume will not keep it: {e})",
                    applied.as_str()
                ),
                Level::Error,
            ),
        }
        self.refresh_commands();
    }

    /// The level in force, sent to the screen when a chosen one is not (or not yet) set: the screen shows a chosen level
    /// from the key press on.
    fn show_level_in_force(&self) {
        let config = self.agent.config();
        self.footer(|f| f.thinking_level = config.model.reasoning.then(|| config.thinking.as_str().to_owned()));
        self.refresh_commands();
    }

    /// The session's prompt-cache lifetime: `long` (1 h) or `short` (5 min), stored on the session file; the running
    /// provider follows at once (see [`Controls::apply_retention`]).
    fn save_cache_retention(&self, value: &Value) -> std::result::Result<(), String> {
        let long = match value.as_str() {
            Some("long") => true,
            Some("short") => false,
            _ => return Err(format!("{value} is not long or short")),
        };
        let Some(session) = &self.session else {
            return Err("no session is open".to_owned());
        };
        lock(session).set_cache_retention(long).map_err(|e| e.to_string())?;
        self.apply_retention();
        Ok(())
    }

    /// `/swarm`, `/leads`: stored on the session (see `spidair_session::swarm`) and set on the runner, so the children
    /// started from now on get the depth limit of this mode. The running agent keeps the subagent tool it was started
    /// with.
    fn set_swarm(&self, mode: SwarmMode) {
        let leads = mode == SwarmMode::Leads;
        lock_state(&self.state).leads = leads;
        if let Some(runner) = &self.runner {
            runner.swarm_leads().store(leads, Ordering::SeqCst);
        }
        let saved = self.session.as_ref().map(|s| lock(s).set_leads_mode(leads));
        let name = mode.name();
        let next = "Subagents started from now on use its depth limit; the running agent's subagent tool stays.";
        match saved {
            Some(Ok(_)) => self.notify(format!("Swarm mode: {name}. {next}"), Level::Info),
            None => self.notify(
                format!("Swarm mode: {name} (not saved: this session has no file). {next}"),
                Level::Info,
            ),
            Some(Err(e)) => self.notify(format!("Swarm mode not saved: {e}"), Level::Error),
        }
        self.refresh_commands();
    }

    /// The prompt-cache lifetime of the main session now (`true` is 1 h): the session's own choice, else the environment
    /// and settings.json (see `setup::long_cache_retention`).
    fn long_retention(&self) -> bool {
        let session = self.session.as_ref().and_then(|s| lock(s).cache_retention());
        long_cache_retention(&self.agent_dir, session)
    }

    /// Brings the running provider to the lifetime the session uses now. The host builds its providers with the new one
    /// from then on, and the running one is rebuilt for the same model only when the lifetime changed: a rebuild sends no
    /// switch warning, and the conversation's prefix is the same, so the next request reads the cache as before.
    fn apply_retention(&self) {
        if !self.host.set_long_retention(self.long_retention()) {
            return;
        }
        let model = self.agent.config().model;
        if let Err(message) = spidair_rpc::switch_model(&self.agent, self.host.as_ref(), &model.provider, &model.id) {
            self.notify(message, Level::Error);
        }
    }

    /// The glyph set in force now (`icon_mode::load`: `SPIDAIR_GLYPHS`, else the saved value, else auto), sent to the screen
    /// so a change in the Settings tab draws at once.
    fn send_icon_mode(&self) {
        let mode = icon_mode::load(&Env::process(), std::env::current_exe().ok().as_deref());
        self.ui.send(UiRequest::SetIconMode(mode)).ok();
    }

    /// Sends the data `/model`, `/thinking`, `/swarm`, `/resume`, `/login` and the Settings tab show: the models with
    /// credentials, the model and level in use, the levels the model supports, the swarm mode, the signed-in `/login`
    /// entries, and the settings rows.
    fn refresh_commands(&self) {
        let cfg = self.agent.config();
        let scope = lock_state(&self.state).scope.clone();
        let session = SessionValues {
            model: format!("{}/{}", cfg.model.provider, cfg.model.id),
            thinking: cfg.thinking,
            levels: spidair_rpc::supported_thinking_levels(&cfg.model),
            cache_long: self.session.as_ref().and_then(|s| lock(s).cache_retention()),
        };
        let icons = icon_mode::load(&Env::process(), std::env::current_exe().ok().as_deref());
        let available = self.host.available_models();
        let models = scope::panel_models(available.clone(), scope.as_deref());
        let cycle = scope::in_scope(available, scope.as_deref());
        let mut settings = settings_rows::for_agent_dir(
            &self.agent_dir,
            &crate::ext_cli::extensions_dir().unwrap_or_default(),
            &session,
            icons,
        );
        settings.push(guard_settings::row(&guard_settings::load(&Env::process(), &self.cwd())));
        let data = CommandData {
            models: models.iter().map(model_info).collect(),
            cycle_models: cycle.iter().map(model_info).collect(),
            favorites: favorites::starred(&self.agent_dir),
            current_model: Some(model_info(&cfg.model)),
            thinking: Some(cfg.thinking.as_str().to_owned()),
            thinking_levels: spidair_rpc::supported_thinking_levels(&cfg.model),
            leads_mode: lock_state(&self.state).leads,
            login_signed_in: {
                let env = Env::process();
                cmd_login::signed_in(&self.agent_dir, &crate::skills::config_path(&env), &env)
            },
            login_external: crate::external_host::login_names(),
            settings,
            provider_errors: Vec::new(),
            model_sources: self.host.model_sources(),
        };
        self.ui.send(UiRequest::SetCommandData(Box::new(data))).ok();
    }

    /// The footer's context is the agent's messages as they stand: after a compaction the usage from before it no longer
    /// counts. Shared by `compact` and the compactions inside a run (`AgentEvent::Compacted`, see `Relay::relay`).
    fn refresh_context(&self) {
        let messages = self.agent.messages();
        self.footer(|f| {
            f.set_context(&messages);
            follow_context_edit(f, self.session.as_ref());
        });
    }

    /// `/compact`: the conversation is compacted now, and the footer shows the compacted context's estimate at once. `true`
    /// when it was compacted. Every compaction the operator starts goes through here (`/compact`, the cache-idle and
    /// predicted-bust questions, the loop host).
    async fn compact(&self) -> bool {
        let held = self.settle().await;
        match held.compact().await {
            Ok(outcome) => {
                self.refresh_context();
                self.notify(format!("Compacted from {} tokens", outcome.tokens_before), Level::Info);
                true
            }
            Err(e) => {
                self.notify(format!("Compaction failed: {e}"), Level::Error);
                false
            }
        }
    }
}

/// The `/skills` popup's commands: the host's answer comes back as `UiRequest::SetSkills` (see `skills_host::command`).
fn skills_command(controls: &Controls, command: &AppCommand) {
    let host = controls
        .prompts
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .skills_host
        .clone();
    let Some(host) = host else {
        return;
    };
    let cwd = controls
        .location
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .cwd
        .clone();
    crate::skills_host::command(&host, &cwd, &controls.ui, command);
}

/// Notice of the session commands when this run keeps no session file (`--no-session`).
const NO_FILE: &str = "Not available: this run has no session file (--no-session).";

/// `/import`: the sesync session at `path` is brought into the store and opened. What the import could not bring up to date
/// is said first.
async fn resume_import(controls: &Controls, path: &Path, tool: &str) {
    match resume_host::import(&controls.agent_dir, &controls.cwd(), path, tool) {
        Ok(imported) => {
            if let Some(notice) = imported.notice {
                controls.notify(notice, Level::Warning);
            }
            controls.open_session(&imported.path).await;
        }
        Err(e) => controls.notify(format!("Import failed: {e}"), Level::Error),
    }
}

/// Carries out one UI command; false when the user quit.
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "one arm per host command; the Inbox tab adds four to the table; the `/thinking` command and the Settings tab's thinking row each await the level question"
)]
async fn apply(controls: &Controls, command: AppCommand) -> bool {
    if controls.kept_until_login(&command) {
        return true;
    }
    let _waiting = waiting::reason(&command).map(|reason| waiting::Waiting::start(controls.ui.clone(), reason));
    match command {
        // Agent::start starts a run when idle and queues the message as a follow-up while one is active. Unlike
        // Agent::prompt it does not wait for the run to end, which the command loop must not do.
        AppCommand::Prompt(text) => {
            // A prompt typed while a loop runs becomes the loop prompt (omp's `setLoopPrompt`).
            loop_host::typed_prompt(controls, &text);
            // The app sends a prompt when its own running flag says the agent is idle, and that flag can lag the engine
            // (after a restart the continuation run is the engine's). A prompt that meets a run is a steer: a follow-up
            // would wait for the whole run to end, the next tool boundary is where it belongs.
            let message = controls.typed_message(&text, true);
            let taken = if controls.agent.is_idle() {
                controls.agent.start(message)
            } else {
                let app_run = lock_state(&controls.state).app_run;
                crate::ext_host::log_line(&format!(
                    "queue: prompt met a busy agent (the app thought it idle; its last run event: {app_run})"
                ));
                controls.agent.steer_or_start(message)
            };
            controls.say_if_not_sent(taken, text);
        }
        AppCommand::FollowUp(text) => {
            let taken = controls.agent.start(controls.typed_message(&text, true));
            controls.say_if_not_sent(taken, text);
        }
        // A continuation is the restart's message, not the operator's (away mode and a running command ignore it), but it
        // starts a run the same way.
        AppCommand::Continuation(text) => {
            controls.agent.start(controls.typed_message(&text, true));
        }
        // The messages a restart carried are already in the agent's queues; a run with the next batch starts here,
        // unless the continuation's run (or another) is already active.
        AppCommand::StartQueued => {
            controls.agent.start_queued();
        }
        // A message typed while the agent is idle (the run ended after the app last heard so) starts a run: a steer
        // queued to an idle agent would wait for the next event.
        AppCommand::Steer(text) => {
            let taken = controls.agent.steer_or_start(controls.typed_message(&text, false));
            controls.say_if_not_sent(taken, text);
        }
        // As a prompt when idle and as a steer during a run, but it is no loop prompt: nobody typed it.
        AppCommand::FromProgram(text) => {
            let idle = controls.agent.is_idle();
            let taken = controls.agent.steer_or_start(controls.prompt_message(&text, idle));
            controls.say_if_not_sent(taken, text);
        }
        AppCommand::Shell { command, hidden } => {
            let line = format!("{}{command}", if hidden { "!!" } else { "!" });
            if !user_shell::run(controls, command, hidden) {
                controls.ui.send(UiRequest::ReturnPrompt(line)).ok();
                controls.notify(spidair_tui::app::SHELL_BUSY.to_owned(), Level::Warning);
            }
        }
        AppCommand::StopShell => controls.shell.cancel(),
        AppCommand::InterruptTools => controls.agent.interrupt_tools(),
        AppCommand::Abort => {
            // esc suspends a running loop before the run is aborted: the abort is the loop's yield, not its end.
            loop_host::pause(controls);
            controls.voice.run_aborted();
            controls.abort_and_send_queued();
        }
        // The wait may have ended while the key was on its way: then the turn goes on, and this Esc does nothing.
        AppCommand::EndWait => {
            if controls.agent.request_wait().is_some() {
                loop_host::pause(controls);
                controls.end_wait();
            } else if controls.agent.cancel_usage_wait() {
                controls.notify("The planned resume is cancelled.".to_owned(), Level::Info);
            }
        }
        AppCommand::Dequeue => controls.dequeue(),
        AppCommand::Loop(args) => loop_host::command(controls, &args).await,
        AppCommand::Voice(command) => voice_host::command(controls, command),
        AppCommand::SpokenQuote(quote) => controls.voice.set_quote(quote),
        AppCommand::SetModel { provider, model_id } => controls.set_model(&provider, &model_id),
        AppCommand::SetSubagentModel { provider, model_id } => controls.set_subagent_model(&provider, &model_id),
        AppCommand::RefreshModels => controls.refresh_models(Refresh::Asked),
        AppCommand::SetThinking(level) => controls.set_thinking(level).await,
        AppCommand::SetSwarm(mode) => controls.set_swarm(mode),
        AppCommand::Restart(path) => restart_command(controls, path).await,
        // The hand-over failed after the turn ended: this engine and this session are still here.
        AppCommand::RestartFailed(error) => restart_failed(controls, &error),
        AppCommand::Fork => cmd_session::fork(&controls.ui, controls.session.as_ref(), controls.branching()),
        AppCommand::Clone => match controls.session.as_ref() {
            Some(session) if controls.is_ahead_of(session) => controls.save_copy().await,
            _ => cmd_session::clone_session(&controls.ui, controls.session.as_ref(), controls.branching()),
        },
        AppCommand::Name(name) => cmd_session::name(&controls.ui, controls.session.as_ref(), &name),
        AppCommand::CancelJob(id) => {
            controls.agent.cancel_job(&id);
        }
        AppCommand::StopRun(id) => stop_run(controls, &id).await,
        // A reply can wait for the run's active-run slot: in a task of its own, so the commands behind it (an Esc, a steer)
        // are applied meanwhile.
        AppCommand::ReplyRun { id, text } => {
            let controls = controls.clone();
            tokio::spawn(async move { reply_run(&controls, &id, &text).await });
        }
        AppCommand::AnswerQuestion { .. } | AppCommand::InboxDone(_) => inbox_host::command(controls, command).await,
        AppCommand::Reload => cmd_session::reload(&controls.ui),
        AppCommand::SessionInfo => cmd_session::session_info(&controls.ui, controls.session.as_ref()),
        AppCommand::Login(provider) => cmd_login::login(&controls.ui, &provider, controls.on_login()),
        AppCommand::Logout(provider) => {
            cmd_session::logout(&controls.ui, &provider);
            // The `/login` panel and the next command see what is signed in now.
            controls.refresh_commands();
        }
        AppCommand::Export(path) => cmd_io::export(&controls.ui, controls.session.as_ref(), &path),
        AppCommand::Share => cmd_io::share(&controls.ui, controls.session.as_ref()),
        AppCommand::SaveSetting { save, value } => controls.save_setting(&save, &value).await,
        // The UI does these itself (see `app::run`); they never reach the host.
        AppCommand::ImportProviders(request) => import_panel::handle(controls, request),
        // Loop(_) is the host's `/loop` driver (interactive::loop_host); its arm is above.
        AppCommand::Copy
        | AppCommand::ExternalEditor
        | AppCommand::SetPanelWidth(_)
        | AppCommand::OpenSettingsTab
        | AppCommand::OpenEditView { .. } => {}
        // The URL bar with no browser running: the view navigates to the URL itself once the feed's hello arrives.
        AppCommand::OpenBrowser(_url) => {
            crate::browser_tool::open_for_user(controls.browser.clone(), controls.ui.clone());
        }
        AppCommand::CloseBrowser => crate::browser_tool::close_for_user(controls.browser.clone(), controls.ui.clone()),
        AppCommand::NewSession => controls.new_session().await,
        AppCommand::Resume(id) => controls.resume(&id).await,
        AppCommand::ResumeFile(path) => controls.open_session(&path).await,
        AppCommand::ResumeData => resume_host::spawn(resume_reads(controls), controls.ui.clone()),
        AppCommand::SkillsData
        | AppCommand::SkillsSet { .. }
        | AppCommand::SkillsRefresh
        | AppCommand::SkillsInstall { .. } => skills_command(controls, &command),
        AppCommand::DeleteSession { id, path } => {
            let result = resume_host::delete(&controls.agent_dir, controls.sessions_dir().as_deref(), &id, &path);
            controls.ui.send(UiRequest::ResumeDeleted { path, result }).ok();
        }
        AppCommand::RenameSession { id, path, name } => rename_session(controls, id, path, name),
        AppCommand::ResumePreview { path, tool } => {
            crate::resume_preview::spawn(path, tool, controls.ui.clone());
        }
        AppCommand::DeleteSesyncSession { path } => delete_sesync_session(controls, path),
        AppCommand::ResumeImport { path, tool } => resume_import(controls, &path, &tool).await,
        AppCommand::Tree => controls.tree_menu(),
        AppCommand::TreeTo(id) => controls.tree_to(&id).await,
        AppCommand::Revert => controls.revert().await,
        AppCommand::Compact => {
            controls.compact().await;
        }
        AppCommand::Rewind => crate::cmd_rewind::spawn_rewind(controls.clone()),
        AppCommand::Trust
        | AppCommand::Changelog
        | AppCommand::Bug(_)
        | AppCommand::Todo(_)
        | AppCommand::Afk(_)
        | AppCommand::AfkInline(_)
        | AppCommand::AutoCompact(_)
        | AppCommand::SetFavorite { .. }
        | AppCommand::SetSubagentCapability { .. } => small::apply(controls, command),
        AppCommand::Usage => crate::cmd_usage::spawn(controls.ui.clone(), usage_host::service(&controls.agent_dir)),
        AppCommand::McpData
        | AppCommand::McpSetEnabled { .. }
        | AppCommand::McpReconnect(_)
        | AppCommand::McpSignIn(_) => crate::mcp_host::command(controls.mcp.as_ref(), &controls.ui, command),
        AppCommand::Update(args) => crate::cmd_update::spawn_tui(controls.ui.clone(), &controls.agent_dir, &args),
        AppCommand::Quit => return false,
    }
    true
}

/// The text of a message the operator typed for the agent (a prompt, a follow-up or a steer), or `None` for any other
/// command (including the engine's own continuation).
fn operator_text(command: &AppCommand) -> Option<&str> {
    match command {
        AppCommand::Prompt(text) | AppCommand::FollowUp(text) | AppCommand::Steer(text) => Some(text),
        _ => None,
    }
}

/// The next command: the app's, else a message a program sent (`spidair send`). `None` once the app is gone.
async fn next_command(controls: &Controls, commands: &mut UnboundedReceiver<AppCommand>) -> Option<AppCommand> {
    tokio::select! {
        biased;
        command = commands.recv() => command.map(told_apart),
        text = controls.mail.next() => Some(AppCommand::FromProgram(text)),
    }
}

/// `command`, as a program's message when its text is a line a program typed (see [`is_program_notice`]).
fn told_apart(command: AppCommand) -> AppCommand {
    match command {
        AppCommand::Prompt(text) | AppCommand::Steer(text) | AppCommand::FollowUp(text) if is_program_notice(&text) => {
            AppCommand::FromProgram(text)
        }
        command => command,
    }
}

/// Whether the engine ends from outside (a stop signal, a closed terminal) and not by the operator's quit: the working runs
/// of its session are then held for the next engine, which revives them.
fn ended_from_outside(stop_code: u8, ui_failed: bool) -> bool {
    stop_code != 0 || ui_failed
}

impl Controls {
    /// Revives the runs that were working when the session's last process ended (see [`crate::subagents::resume_runs`]).
    async fn resume_runs(&self) {
        let Some(runner) = &self.runner else {
            return;
        };
        let tool =
            SubagentTool::new(Arc::clone(runner)).with_model_reader(crate::subagents::model_reader(&self.config));
        crate::subagents::resume_runs(&tool, self.session.as_ref(), &self.agent, |agent| {
            predicted_bust::predicted_of(agent).is_some()
        })
        .await;
    }
}

/// Delivers the results the session is owed: from an earlier engine, or from jobs that ended while another session was open.
/// They start a run, so the operator is asked first when that re-writes the cached prompt; not now leaves them for the next
/// message's run.
async fn deliver_owed(controls: &Controls, owed: Vec<spidair_types::Message>) {
    if owed.is_empty() {
        return;
    }
    // This can be the session's first request, so it waits for the MCP servers as a typed message does.
    if let Some(late) = &controls.late {
        late.before(&AppCommand::StartQueued).await;
    }
    let now = predicted_bust::before_own_run(controls).await;
    for result in owed {
        if now {
            controls.agent.deliver(result);
        } else {
            controls.agent.notice(result);
        }
    }
}

/// Tells the extensions (and voice) of the message `command` sends to the agent, before the agent gets it.
fn announce(controls: &Controls, command: &AppCommand) {
    let (text, source) = if let Some(text) = operator_text(command) {
        // Voice mode reads aloud only what answers spoken words.
        controls.voice.typed(text);
        (text, "interactive")
    } else if let AppCommand::FromProgram(text) = command {
        (text.as_str(), "program")
    } else {
        return;
    };
    let payload = json!({"text": text, "source": source});
    controls.ext.emit(&controls.agent, EventName::Input, payload);
}

/// Applies the UI's commands in order until it quits or closes the channel. An operator message goes to the extensions
/// first, as Pi's `input` event with `source: "interactive"`: the user typed in the editor, which is what away's "the
/// user is back" handler reads. A program's message has `source: "program"`: it is not the user, whether it came through
/// `spidair send` or was typed into the pane. That holds whether the agent is idle (a prompt) or running (a steer, a
/// follow-up, queued and delivered later: the same message, so it is dispatched once, here). A queued steer
/// also reaches the running tool calls (see `Agent::preempt_flag`). It returns the session the run ended in: a `/new` or
/// `/resume` may have replaced the one it started with.
async fn apply_commands(controls: Controls, commands: UnboundedReceiver<AppCommand>) -> Option<SharedSession> {
    let mut commands = voice_host::ahead_of_the_queue(Arc::clone(&controls.voice), commands);
    while let Some(command) = next_command(&controls, &mut commands).await {
        if let Some(late) = &controls.late {
            late.before(&command).await;
        }
        if operator_text(&command).is_some() {
            // Spoken words come here without a key.
            controls.attendance.presence.touch(Instant::now());
        }
        // What costs a re-send of the whole context is first put to the operator (see `money_question`).
        if !may_send(&controls, &command).await {
            keep_unsent(&controls, command);
            continue;
        }
        announce(&controls, &command);
        if !apply(&controls, command).await {
            break;
        }
    }
    // The relay still saves what is said now: what the user's command printed is in the session that is resumed later.
    controls.shell.stop().await;
    controls.session
}

/// The agent and its session, built with the default-on and user extensions after its guard and before its user hooks
/// (see `build_with`), and the host, for the screen's wiring.
#[expect(
    clippy::too_many_arguments,
    reason = "the arguments of build_with, plus the extensions and the links"
)]
fn build_hosted(
    args: &Args,
    config: &Config,
    cwd: &Path,
    tools: Vec<Arc<dyn Tool>>,
    approver: Arc<Approver>,
    extra: Vec<Box<dyn Extension>>,
    links: Links,
) -> Result<(Built, Arc<ExtHost>)> {
    let mut hosted = None;
    let away = approver.away_latch();
    let built = build_with(
        args,
        config,
        cwd,
        &Env::process(),
        tools,
        approver,
        |guard| {
            let host = Arc::new(ExtHost::tui_from_settings(guard, config.dir().path(), extra)?);
            host.set_away_latch(&away);
            hosted = Some(host.clone());
            Ok((host.clone() as Arc<dyn ToolHook>, host.tools()))
        },
        links,
    )?;
    let host = hosted.ok_or_else(|| Error::Config("the extension host was not built".into()))?;
    Ok((built, host))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use std::sync::Arc;

    use spidair_agent::AgentConfig;
    use spidair_ext::effect::Effect;
    use spidair_ext::event::HostEvent;
    use spidair_ext::registry::Cx;
    use spidair_session::{Entry, Session};
    use spidair_subagents::AgentDef;
    use spidair_subagents::tree::Registry;
    use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
    use spidair_tui::overlay::{ModelPanel, Panel as _};
    use spidair_types::AgentEvent;
    use spidair_types::{
        AssistantEvent, AssistantMessage, BoxFuture, CancelToken, ContentBlock, Message, Model, Provider, StopReason,
        StreamRequest,
    };
    use spidair_usage::UsageService;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{Semaphore, mpsc};

    use super::*;
    use spidair_types::UserMessage;

    mod first_request;
    mod switches;
    mod user_shell;

    /// Each request reports its messages, then answers "ok" once the test adds a permit to `gate`.
    pub(crate) struct Gated {
        pub(crate) gate: Arc<Semaphore>,
        pub(crate) started: UnboundedSender<Vec<Message>>,
    }

    impl Provider for Gated {
        fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            self.started.send(req.messages).ok();
            let (tx, rx) = mpsc::channel(4);
            let gate = self.gate.clone();
            tokio::spawn(async move {
                gate.acquire().await.unwrap().forget();
                let message = AssistantMessage {
                    content: vec![ContentBlock::text("ok")],
                    ..AssistantMessage::default()
                };
                let done = AssistantEvent::Done {
                    reason: StopReason::Stop,
                    message: Box::new(message),
                };
                tx.send(done).await.ok();
            });
            rx
        }
    }

    /// The first request waits for `gate` and fails with an error; later requests answer "ok" at once.
    struct FailsOnce {
        gate: Arc<Semaphore>,
        started: UnboundedSender<Vec<Message>>,
        asked: AtomicBool,
    }

    impl Provider for FailsOnce {
        fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            self.started.send(req.messages).ok();
            let first = !self.asked.swap(true, Ordering::SeqCst);
            let gate = self.gate.clone();
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                Self::answer(first, gate, tx).await;
            });
            rx
        }
    }

    impl FailsOnce {
        async fn answer(first: bool, gate: Arc<Semaphore>, tx: mpsc::Sender<AssistantEvent>) {
            let message = if first {
                gate.acquire().await.unwrap().forget();
                AssistantMessage {
                    stop_reason: StopReason::Error,
                    error_message: Some("overloaded".into()),
                    ..AssistantMessage::default()
                }
            } else {
                AssistantMessage {
                    content: vec![ContentBlock::text("ok")],
                    stop_reason: StopReason::Stop,
                    ..AssistantMessage::default()
                }
            };
            let event = if first {
                AssistantEvent::Error {
                    reason: StopReason::Error,
                    message: Box::new(message),
                    retryable: false,
                }
            } else {
                AssistantEvent::Done {
                    reason: StopReason::Stop,
                    message: Box::new(message),
                }
            };
            tx.send(event).await.ok();
        }
    }

    /// The messages of the next request the provider gets; a stall fails the test.
    pub(crate) async fn next_request(requests: &mut UnboundedReceiver<Vec<Message>>) -> Vec<String> {
        let messages = tokio::time::timeout(std::time::Duration::from_secs(5), requests.recv())
            .await
            .expect("the provider got no request")
            .expect("the provider stopped");
        user_texts(&messages)
    }

    /// The user texts of a request, in order.
    pub(crate) fn user_texts(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .filter_map(|m| match m {
                Message::User(u) => Some(u.content.text()),
                // A hidden notice reaches the model as user text (`convert_to_llm`), so a request shows it too.
                Message::Custom(c) => Some(c.content.text()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn open_browser_continues_the_loop_and_tells_the_view_when_there_is_no_host() {
        let (controls, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        assert!(apply(&controls, AppCommand::OpenBrowser("https://example.com/".into())).await);
        let Some(UiRequest::Browser { request, .. }) = ui.recv().await else {
            panic!("a browser request")
        };
        assert!(matches!(
            request,
            spidair_tui::panel::browser_feed::BrowserRequest::OpenFailed(_)
        ));
    }

    /// A session with one open question (recorded the way the `ask` tool's run records it), and the question's id.
    #[test]
    fn each_startup_notice_is_a_warning_on_the_screen_in_the_order_given() {
        let (tx, mut rx) = unbounded_channel();
        show_startup_notices(&tx, vec!["first".into(), "second".into()]);
        for expected in ["first", "second"] {
            match rx.try_recv() {
                Ok(UiRequest::Notify { text, level }) => {
                    assert_eq!(text, expected);
                    assert!(matches!(level, Level::Warning), "a startup notice is a warning");
                }
                _ => panic!("the notice {expected:?} is not on the screen's channel"),
            }
        }
        assert!(rx.try_recv().is_err(), "no other message");
    }

    #[test]
    fn the_saved_theme_starts_the_engine_and_an_unknown_one_falls_back_with_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"theme":"high-contrast"}"#).unwrap();
        assert_eq!(
            start_theme(dir.path()),
            (
                spidair_tui::theme::named("high-contrast", &dir.path().join("themes")).unwrap(),
                None
            )
        );
        std::fs::write(dir.path().join("settings.json"), r#"{"theme":"no-such-theme"}"#).unwrap();
        let (theme, problem) = start_theme(dir.path());
        assert_eq!(theme, Theme::default());
        let problem = problem.unwrap_or_default();
        assert!(
            problem.contains("no-such-theme") && problem.contains("the default theme is used"),
            "{problem}"
        );
    }

    fn session_with_question(name: &str) -> (SharedSession, String) {
        let dir = std::env::temp_dir().join(name);
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::create(&dir, &dir).unwrap();
        let ask = spidair_types::ToolCall::new(
            "q1",
            "ask",
            serde_json::json!({"question": "Ship now?", "options": ["yes", "no"], "default": "no"}),
        );
        let asked = AssistantMessage {
            content: vec![ContentBlock::ToolCall(ask)],
            timestamp: 1,
            stop_reason: StopReason::Stop,
            ..Default::default()
        };
        let recorded = spidair_types::ToolResultMessage {
            tool_call_id: "q1".to_owned(),
            tool_name: "ask".to_owned(),
            content: vec![ContentBlock::text("Question recorded")],
            details: None,
            is_error: false,
            timestamp: 1,
            ..Default::default()
        };
        let events = [
            AgentEvent::AgentStart,
            AgentEvent::MessageEnd {
                message: Box::new(Message::User(UserMessage::new("release"))),
            },
            AgentEvent::MessageEnd {
                message: Box::new(Message::Assistant(asked)),
            },
            AgentEvent::MessageEnd {
                message: Box::new(Message::ToolResult(recorded)),
            },
            AgentEvent::AgentEnd { messages: Vec::new() },
            AgentEvent::AgentSettled { aborted: false },
        ];
        for event in &events {
            spidair_session::save_event(&mut session, event).unwrap();
        }
        let id = session.inbox_items(Some(spidair_session::ItemKind::Question)).unwrap()[0]
            .id()
            .to_owned();
        (Arc::new(Mutex::new(session)), id)
    }

    /// An answer to a question goes out as a run when the agent is idle, and as a steer while a run is in progress,
    /// so the running agent reads it in that run (the same routing as a typed message).
    #[tokio::test]
    async fn an_answer_starts_a_run_when_idle_and_steers_a_running_one() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (session, id) = session_with_question("spidair-answer-idle");
        let (mut controls, _ui) = controls(agent.clone(), Vec::new());
        controls.session = Some(session);
        let answer = AppCommand::AnswerQuestion {
            id,
            answer: "yes".to_owned(),
        };
        assert!(apply(&controls, answer).await);
        let idle = next_request(&mut requests).await;
        assert_eq!(idle.len(), 1, "an idle agent starts a run with the answer");
        assert!(idle[0].ends_with("Answer: yes"), "{idle:?}");
        gate.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");

        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (session, id) = session_with_question("spidair-answer-running");
        let (mut controls, _ui) = self::controls(agent.clone(), Vec::new());
        controls.session = Some(session);
        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        let answer = AppCommand::AnswerQuestion {
            id,
            answer: "yes".to_owned(),
        };
        assert!(apply(&controls, answer).await);
        gate.add_permits(1);
        let steered = next_request(&mut requests).await;
        assert_eq!(
            steered.len(),
            2,
            "the answer is a steer in the running run: {steered:?}"
        );
        assert_eq!(steered[0], "first");
        assert!(steered[1].ends_with("Answer: yes"), "{steered:?}");
        gate.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");
    }

    #[tokio::test]
    async fn commands_follow_the_agents_queue_rules() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, _ui) = controls(agent.clone(), Vec::new());

        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        // While the run is active: a steer and a prompt are both steers, delivered at the next batch boundary in the order
        // typed; a follow-up waits for the run to end. Each request answers when the test adds one permit.
        assert!(apply(&controls, AppCommand::Steer("steer".into())).await);
        assert!(apply(&controls, AppCommand::Prompt("queued".into())).await);
        assert!(apply(&controls, AppCommand::FollowUp("later".into())).await);
        gate.add_permits(1);
        assert_eq!(next_request(&mut requests).await, ["first", "steer", "queued"]);
        gate.add_permits(1);
        assert_eq!(next_request(&mut requests).await, ["first", "steer", "queued", "later"]);
        gate.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");
        assert!(!apply(&controls, AppCommand::Quit).await);
    }

    /// Esc with messages queued (Node's abort-and-send): the queue leaves with the abort and goes out as the next run,
    /// as one prompt in queue order. The aborted run does not take the messages itself.
    #[tokio::test]
    async fn esc_aborts_the_run_and_sends_what_was_queued_as_the_next_run() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, _ui) = controls(agent.clone(), Vec::new());

        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        assert!(apply(&controls, AppCommand::Steer("steer".into())).await);
        assert!(apply(&controls, AppCommand::FollowUp("later".into())).await);
        assert!(apply(&controls, AppCommand::Abort).await);
        assert_eq!(
            next_request(&mut requests).await,
            ["first", "steer\n\nlater"],
            "the queued texts are the next run, and the aborted run did not take them"
        );
        assert_eq!(
            agent.clear_queues(),
            (Vec::new(), Vec::new()),
            "nothing is left queued behind"
        );
    }

    /// An Esc meant for a wait that has just ended by itself does not stop the turn that went on.
    #[tokio::test]
    async fn an_end_of_the_wait_that_comes_too_late_leaves_the_turn_alone() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        assert!(apply(&controls, AppCommand::Steer("steer".into())).await);
        assert!(apply(&controls, AppCommand::EndWait).await);
        assert!(!agent.is_idle(), "the turn goes on");
        gate.add_permits(1);
        assert_eq!(
            next_request(&mut requests).await,
            ["first", "steer"],
            "the same turn goes on with the queued steer"
        );
        gate.add_permits(1);
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");
    }

    /// The texts of the next `Dequeued` the app is sent; a stall or a closed channel fails the test.
    async fn next_dequeued(ui: &mut UnboundedReceiver<UiRequest>) -> Vec<String> {
        loop {
            let request = tokio::time::timeout(std::time::Duration::from_secs(5), ui.recv())
                .await
                .expect("the app got no answer")
                .expect("the UI channel closed");
            if let UiRequest::Dequeued(texts) = request {
                return texts;
            }
        }
    }

    /// Alt+Up (Node's restore): the queued texts leave the agent's queue and reach the app, which puts them in the editor.
    #[tokio::test]
    async fn alt_up_takes_the_queued_messages_back_to_the_app() {
        let agent = idle_agent(Model::default());
        let (controls, mut ui) = controls(agent.clone(), Vec::new());
        agent.steer(UserMessage::new("draft"));
        agent.follow_up(UserMessage::new("later"));

        assert!(apply(&controls, AppCommand::Dequeue).await);
        let texts = next_dequeued(&mut ui).await;
        assert_eq!(texts, ["draft", "later"]);
        assert_eq!(agent.clear_queues(), (Vec::new(), Vec::new()), "the queue is empty now");
    }

    /// The start's own fetch is quiet: a failure is one footer line (`models.dev: offline · catalog only`) and never a
    /// dialog; a fetch the operator asked for leaves the failure to the panel, and one that answers takes the line a
    /// failed start left behind away.
    #[tokio::test]
    async fn a_failed_start_fetch_is_one_footer_line_and_a_later_one_takes_it_away() {
        let (base, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        let failing = Controls {
            voice: Arc::default(),
            host: Arc::new(FailingCatalogue),
            ..base
        };
        failing.refresh_models(Refresh::Startup);
        let seen = until_refreshed(&mut ui).await;
        assert_eq!(
            models_dev_line(&seen),
            Line::Set("models.dev: offline · catalog only".to_owned()),
            "the start says it once, in the footer"
        );
        assert!(
            !seen.iter().any(|r| matches!(r, UiRequest::Notify { .. })),
            "and never as a notice: nobody asked for the fetch"
        );

        // Ctrl+R after it: the panel names the failed source, so the footer is not touched.
        failing.refresh_models(Refresh::Asked);
        let seen = until_refreshed(&mut ui).await;
        assert_eq!(models_dev_line(&seen), Line::Untold, "the panel's error line is enough");

        // A fetch that answers (the cache was there after all) takes the line away.
        let (working, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        working.refresh_models(Refresh::Asked);
        let seen = until_refreshed(&mut ui).await;
        assert_eq!(models_dev_line(&seen), Line::Cleared, "nothing to report");
    }

    #[test]
    fn an_exit_by_a_stop_signal_or_a_closed_terminal_holds_the_runs_for_the_next_engine() {
        assert!(!ended_from_outside(0, false), "the operator's quit");
        assert!(ended_from_outside(2, false), "a stop signal");
        assert!(ended_from_outside(0, true), "a closed terminal");
    }

    /// A session that opens with runs of it working (left by an engine that ended by a restart) revives them.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_opened_revives_the_runs_that_were_working() {
        use crate::subagents::tests::{engine_after_restart, session_and_agent, sh, told};
        let dir = tempfile::tempdir().unwrap();
        let config = Arc::new(crate::compact_host::tests::config(dir.path()));
        let (shared, agent) = session_and_agent(dir.path());
        let session = lock(&shared).id().to_owned();
        let (next, _id) = engine_after_restart(&config, dir.path(), &session, sh("sleep 60")).await;
        let (base, _ui) = controls(agent.clone(), Vec::new());
        let opened = Controls {
            runner: Some(Arc::clone(&next)),
            session: Some(shared),
            ..base
        };
        opened.resume_runs().await;
        assert!(told(&agent).contains("Resumed from their sessions"), "{}", told(&agent));
        next.stop_all().await;
    }

    #[test]
    fn print_flags_are_not_the_interactive_mode() {
        use clap::Parser;
        let args = |v: &[&str]| Args::try_parse_from(std::iter::once("spidair").chain(v.iter().copied())).unwrap();
        assert!(args(&["-p", "x"]).print_mode());
        assert!(args(&["--mode", "json"]).print_mode());
        assert!(!args(&["hi"]).print_mode());
    }

    /// The host of the tests: the models it is given; a model of provider `nokey` has no credentials.
    struct Catalogue(Vec<Model>);

    impl Host for Catalogue {
        fn available_models(&self) -> Vec<Model> {
            self.0.clone()
        }

        fn provider_for(&self, model: &Model) -> std::result::Result<Arc<dyn Provider>, String> {
            if model.provider == "nokey" {
                return Err(format!("no credentials for {}", model.provider));
            }
            Ok(Arc::new(idle_provider()))
        }
    }

    /// The host of the tests whose refresh fails the way a dead endpoint does: one `models.dev` error, no models.
    struct FailingCatalogue;

    impl Host for FailingCatalogue {
        fn available_models(&self) -> Vec<Model> {
            Vec::new()
        }

        fn provider_for(&self, _model: &Model) -> std::result::Result<Arc<dyn Provider>, String> {
            Ok(Arc::new(idle_provider()))
        }

        fn refresh_models(&self) -> BoxFuture<'_, spidair_rpc::Refresh> {
            Box::pin(async {
                spidair_rpc::Refresh {
                    generation: 1,
                    models: Vec::new(),
                    errors: vec!["models.dev: offline".to_owned()],
                }
            })
        }
    }

    /// A provider that is never asked.
    fn idle_provider() -> Gated {
        let (started, _) = unbounded_channel();
        Gated {
            gate: Arc::new(Semaphore::new(0)),
            started,
        }
    }

    /// A provider that answers every request at once.
    fn answering_provider() -> Gated {
        let (started, _) = unbounded_channel();
        Gated {
            gate: Arc::new(Semaphore::new(1000)),
            started,
        }
    }

    /// An agent on `model` whose provider is never asked.
    fn idle_agent(model: Model) -> Agent {
        Agent::new(AgentConfig::new(Arc::new(idle_provider()), model))
    }

    /// A relay over `controls` that sends to `app`, with the usage channel's receiver it fetches on, in `dir`.
    pub(crate) fn test_relay(
        controls: &Controls,
        app: UnboundedSender<AgentEvent>,
        dir: &Path,
    ) -> (Relay, UnboundedReceiver<Option<String>>) {
        let (usage_tx, usage_rx) = unbounded_channel();
        let relay = Relay {
            controls: controls.clone(),
            saves: spidair_session::SaveWatch::default(),
            app,
            rewind: None,
            budget: BudgetLink::new(
                &spidair::config::BudgetSettings::default(),
                &crate::args::BudgetFlags::default(),
                &Env::fixed(std::iter::empty::<(&str, &str)>()),
            )
            .unwrap(),
            runs: Registry::new(dir.join("runs")),
            usage: Arc::new(UsageService::new(reqwest::Client::new(), dir.join("auth.json"), None)),
            usage_tx,
            usage_fetching: false,
            last_todo: None,
        };
        (relay, usage_rx)
    }

    /// The config of a test agent dir `dir` (no settings file, the environment empty).
    fn test_config(dir: &Path) -> Arc<Config> {
        Arc::new(Config::load(AgentDir::new(dir), Env::fixed(std::iter::empty::<(&str, &str)>())).unwrap())
    }

    /// An operator who just pressed a key.
    fn present() -> Attendance {
        Attendance {
            presence: Presence::default(),
            waits: approval_forward::Waits::default(),
            patience: std::time::Duration::from_mins(5),
        }
    }

    /// Controls over `agent` and a host of `models`, with the UI's requests on the returned receiver.
    pub(crate) fn controls(agent: Agent, models: Vec<Model>) -> (Controls, UnboundedReceiver<UiRequest>) {
        let (ui, requests) = unbounded_channel();
        let state = Arc::new(Mutex::new(Shared {
            footer: FooterData::default(),
            leads: false,
            scope: None,
            idle_asked: None,
            app_run: "none",
            connection: first_login::Connection::Connected,
        }));
        let controls = Controls {
            voice: Arc::default(),
            agent,
            host: Arc::new(Catalogue(models)),
            ext: test_ext(&ui),
            prompts: Arc::default(),
            rewind: None,
            browser: None,
            ui,
            approver: Arc::new(Approver::new("/nowhere", spidair_approve::Mode::Yolo)),
            session: None,
            location: Arc::new(Mutex::new(Location {
                cwd: PathBuf::from("/nowhere"),
                sessions_dir: None,
            })),
            config: test_config(&std::env::temp_dir()),
            edit_hook: None,
            commands: unbounded_channel().0.downgrade(),
            relay_sync: unbounded_channel().0,
            state,
            agent_dir: std::env::temp_dir(),
            looping: Arc::new(Mutex::new(loop_host::Loop::new(&Value::Null))),
            restart: Arc::new(crate::restart::Handle::default()),
            todo: TodoStore::new(spidair_todo::TodoState::default()),
            runner: None,
            mcp: None,
            late: None,
            attendance: present(),
            mail: Arc::default(),
            shell: Arc::default(),
            guard: None,
        };
        (controls, requests)
    }

    /// The requests the UI has been sent so far.
    pub(crate) fn drain(requests: &mut UnboundedReceiver<UiRequest>) -> Vec<UiRequest> {
        std::iter::from_fn(|| requests.try_recv().ok()).collect()
    }

    /// What a refresh told the footer about models.dev.
    #[derive(Debug, PartialEq, Eq)]
    enum Line {
        Set(String),
        Cleared,
        Untold,
    }

    /// Drains the UI's requests until the refresh answers, and returns them.
    async fn until_refreshed(requests: &mut UnboundedReceiver<UiRequest>) -> Vec<UiRequest> {
        let mut seen = Vec::new();
        while !seen.iter().any(|r| matches!(r, UiRequest::ModelsRefreshed(_))) {
            let request = tokio::time::timeout(FEED_PERIOD * 5, requests.recv())
                .await
                .expect("the refresh answered")
                .expect("the UI channel is open");
            seen.push(request);
        }
        seen
    }

    /// The models.dev status line the refresh sent, if any.
    fn models_dev_line(seen: &[UiRequest]) -> Line {
        let line = seen.iter().find_map(|r| match r {
            UiRequest::SetStatus { key, text } if key == MODELS_DEV_STATUS => Some(text),
            _ => None,
        });
        match line {
            Some(Some(text)) => Line::Set(text.clone()),
            Some(None) => Line::Cleared,
            None => Line::Untold,
        }
    }

    fn model(provider: &str, id: &str, reasoning: bool) -> Model {
        Model {
            id: id.into(),
            name: format!("{id} name"),
            provider: provider.into(),
            reasoning,
            context_window: 1000,
            ..Model::default()
        }
    }

    #[tokio::test]
    async fn set_model_switches_like_the_rpc_command_and_refreshes_the_footer() {
        let agent = idle_agent(Model::default());
        let models = vec![model("p", "a", false), model("p", "b", true)];
        let (controls, mut ui) = controls(agent.clone(), models);
        assert!(
            apply(
                &controls,
                AppCommand::SetModel {
                    provider: "p".into(),
                    model_id: "b".into(),
                }
            )
            .await
        );
        let cfg = agent.config();
        assert_eq!((cfg.model.provider.as_str(), cfg.model.id.as_str()), ("p", "b"));
        let sent = drain(&mut ui);
        assert!(
            sent.iter().any(|r| matches!(
                r,
                UiRequest::SetFooterData(d) if d.model.as_deref() == Some("b") && d.provider.as_deref() == Some("p")
                    && d.context_window == 1000 && d.thinking_level.as_deref() == Some("off")
            )),
            "footer shows the new model"
        );
        assert!(
            sent.iter().any(|r| matches!(
                r,
                UiRequest::Notify { text, level: Level::Info } if text == "Model: p/b"
            )),
            "the success notice"
        );
        assert!(
            sent.iter().any(|r| matches!(
                r,
                UiRequest::SetCommandData(d) if d.current_model.as_ref().is_some_and(|m| m.id == "b")
            )),
            "the command data follows the model"
        );
    }

    /// The question on the screen, with its answer to give.
    fn asked(sent: Vec<UiRequest>) -> Option<oneshot::Sender<Option<usize>>> {
        sent.into_iter().find_map(|r| match r {
            UiRequest::Select { title, items, reply } => {
                assert!(title.starts_with("No provider is connected yet."), "{title}");
                assert_eq!(items, ["Yes, show the providers", "Not now"]);
                Some(reply)
            }
            _ => None,
        })
    }

    /// What the answer of the question brought: whether the list opened, and the notices.
    async fn after_answer(ui: &mut UnboundedReceiver<UiRequest>) -> (bool, Vec<String>) {
        let request = tokio::time::timeout(std::time::Duration::from_secs(5), ui.recv())
            .await
            .expect("something follows the answer");
        let mut sent: Vec<UiRequest> = request.into_iter().collect();
        sent.extend(drain(ui));
        let opened = sent.iter().any(|r| matches!(r, UiRequest::OpenLogin));
        let said = sent.into_iter().filter_map(|r| match r {
            UiRequest::Notify { text, .. } => Some(text),
            _ => None,
        });
        (opened, said.collect())
    }

    #[tokio::test]
    async fn without_a_provider_the_start_asks_and_a_no_names_the_command() {
        let (controls, mut ui) = controls(idle_agent(Model::default()), vec![model("p", "a", false)]);
        controls.welcome_without_a_provider();
        assert!(drain(&mut ui).is_empty(), "somebody is connected: nothing is asked");

        lock_state(&controls.state).connection = first_login::Connection::None { asked: false };
        controls.welcome_without_a_provider();
        let sent = drain(&mut ui);
        assert!(
            !sent.iter().any(|r| matches!(r, UiRequest::OpenLogin)),
            "not without a yes"
        );
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::SetFooterData(d) if d.model.is_none()))
        );
        asked(sent).expect("a question").send(Some(1)).unwrap();
        let (opened, said) = after_answer(&mut ui).await;
        assert!(!opened && said.len() == 1 && said[0].contains("/login"), "{said:?}");
    }

    #[tokio::test]
    async fn without_a_provider_a_message_goes_back_and_the_question_comes_once() {
        let (controls, mut ui) = controls(idle_agent(Model::default()), vec![model("p", "a", false)]);
        lock_state(&controls.state).connection = first_login::Connection::None { asked: false };
        let mut questions = Vec::new();
        for command in [
            AppCommand::Prompt("hi".into()),
            AppCommand::Steer("hi".into()),
            AppCommand::FollowUp("hi".into()),
        ] {
            assert!(apply(&controls, command).await);
            let sent = drain(&mut ui);
            assert!(sent.iter().any(|r| matches!(r, UiRequest::Dequeued(t) if t == &["hi"])));
            questions.extend(asked(sent));
        }
        assert!(controls.agent.messages().is_empty(), "nothing was sent");
        assert_eq!(questions.len(), 1, "one question at a time");
        questions.remove(0).send(Some(0)).unwrap();
        assert!(after_answer(&mut ui).await.0, "a yes opens the list");
        assert!(apply(&controls, AppCommand::Prompt("hi".into())).await);
        assert!(asked(drain(&mut ui)).is_some(), "the next message asks again");
        controls.set_model("p", "a");
        assert!(!controls.kept_until_login(&AppCommand::Prompt("hi".into())));
    }

    #[tokio::test]
    async fn set_model_records_the_switch_so_a_resume_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        assert!(
            apply(
                &controls,
                AppCommand::SetModel {
                    provider: "p".into(),
                    model_id: "b".into(),
                }
            )
            .await
        );
        let session = lock(controls.session.as_ref().unwrap());
        let entries = session.path_entries().unwrap();
        assert!(
            entries
                .iter()
                .any(|e| matches!(e, Entry::ModelChange(m) if m.provider == "p" && m.model_id == "b")),
            "a resume reads the last model_change: {entries:?}"
        );
    }

    /// A Settings tab's Session row for the cache lifetime, saved on the session.
    fn session_cache_save(value: &str) -> AppCommand {
        AppCommand::SaveSetting {
            save: SaveKey::Session {
                key: SessionKey::CacheRetention,
            },
            value: serde_json::json!(value),
        }
    }

    #[tokio::test]
    async fn a_session_row_is_kept_on_the_session_and_writes_no_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        assert!(apply(&controls, session_cache_save("short")).await);
        assert_eq!(lock(controls.session.as_ref().unwrap()).cache_retention(), Some(false));
        assert!(
            !dir.path().join("settings.json").exists(),
            "the session row writes no settings file"
        );
    }

    #[tokio::test]
    async fn a_harness_row_persists_to_settings_json_and_not_to_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        let harness = AppCommand::SaveSetting {
            save: SaveKey::Setting {
                path: vec!["cache-control".into(), "retention".into()],
            },
            value: serde_json::json!("short"),
        };
        assert!(apply(&controls, harness).await);
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["cache-control"]["retention"], "short");
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).cache_retention(),
            None,
            "the session keeps no choice"
        );
    }

    #[test]
    fn a_session_cache_choice_is_the_main_sessions_lifetime_over_the_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"cache-control":{"retention":"long"}}"#,
        )
        .unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.set_cache_retention(false).unwrap();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        assert!(!controls.long_retention(), "the session's 5 min beats the file's 1 h");
    }

    #[tokio::test]
    async fn a_session_cache_choice_reaches_the_host_that_builds_the_main_provider() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]);
        let config = Arc::new(Config::load(AgentDir::new(dir.path()), env.clone()).unwrap());
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let (base, _ui) = controls(idle_agent(Model::default()), Vec::new());
        let controls = Controls {
            voice: Arc::default(),
            host: Arc::new(RpcHost::new(
                Arc::clone(&config),
                usage_host::service(dir.path()).unwrap(),
                &env,
                dir.path(),
            )),
            agent_dir: dir.path().to_path_buf(),
            session: Some(Arc::new(Mutex::new(session))),
            ..base
        };
        // The save stored the choice and set the host's lifetime: setting the same lifetime again changes nothing.
        controls
            .save_setting(
                &SaveKey::Session {
                    key: SessionKey::CacheRetention,
                },
                &serde_json::json!("short"),
            )
            .await;
        assert!(
            !controls.host.set_long_retention(false),
            "the host builds 5 min providers now"
        );
        assert!(controls.host.set_long_retention(true), "and changes back when asked");
    }

    #[tokio::test]
    async fn set_thinking_records_the_level_so_a_resume_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        assert_eq!(controls.agent.config().thinking, ThinkingLevel::Off);
        apply(&controls, AppCommand::SetThinking(ThinkingLevel::High)).await;
        assert_eq!(controls.agent.config().thinking, ThinkingLevel::High);
        // Choosing the level already in force adds no entry (Pi records only a change).
        apply(&controls, AppCommand::SetThinking(ThinkingLevel::High)).await;
        let session = lock(controls.session.as_ref().unwrap());
        let levels: Vec<Option<String>> = session
            .path_entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::ThinkingLevelChange(t) => Some(t.thinking_level),
                _ => None,
            })
            .collect();
        assert_eq!(levels, [Some("high".to_owned())]);
    }

    #[tokio::test]
    async fn a_visit_to_a_model_without_the_chosen_level_does_not_change_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        // `lows` always thinks and has no `medium` or `off`, as a model whose map has only low and high.
        let mut lows = model("p", "lows", true);
        lows.thinking_level_map = Some(
            ["off", "minimal", "medium"]
                .map(|level| (level.to_owned(), None))
                .into_iter()
                .collect(),
        );
        controls.host = Arc::new(Catalogue(vec![model("p", "b", true), lows]));
        old.append_thinking_level_change(ThinkingLevel::Off).unwrap();
        controls.session = Some(Arc::new(Mutex::new(old)));
        let to = |id: &str| AppCommand::SetModel {
            provider: "p".into(),
            model_id: id.into(),
        };
        let levels = |controls: &Controls| {
            let session = lock(controls.session.as_ref().unwrap());
            let entries = session.path_entries().unwrap();
            entries
                .into_iter()
                .filter_map(|e| match e {
                    Entry::ThinkingLevelChange(t) => t.thinking_level,
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        apply(&controls, to("b")).await;
        for (chosen, sent) in [(ThinkingLevel::Off, "low"), (ThinkingLevel::Medium, "high")] {
            apply(&controls, AppCommand::SetThinking(chosen)).await;
            drain(&mut ui);
            apply(&controls, to("lows")).await;
            assert_eq!(
                controls.agent.config().thinking.as_str(),
                sent,
                "what the requests send"
            );
            apply(&controls, to("b")).await;
            assert_eq!(controls.agent.config().thinking, chosen, "the choice is back");
        }
        assert_eq!(levels(&controls), ["off", "medium"], "only the choices are recorded");
        // A choice made on the model that lacks the old one replaces it, also when it is the level sent already.
        apply(&controls, to("lows")).await;
        apply(&controls, AppCommand::SetThinking(ThinkingLevel::High)).await;
        apply(&controls, to("b")).await;
        assert_eq!(controls.agent.config().thinking, ThinkingLevel::High);
        assert_eq!(levels(&controls), ["off", "medium", "high"]);
    }

    #[tokio::test]
    async fn set_model_failures_keep_the_model_and_say_why() {
        let agent = idle_agent(Model::default());
        let models = vec![model("p", "a", false), model("nokey", "k", false)];
        let (controls, mut ui) = controls(agent.clone(), models);
        apply(
            &controls,
            AppCommand::SetModel {
                provider: "p".into(),
                model_id: "missing".into(),
            },
        )
        .await;
        apply(
            &controls,
            AppCommand::SetModel {
                provider: "nokey".into(),
                model_id: "k".into(),
            },
        )
        .await;
        assert_eq!(agent.config().model.id, "", "the agent keeps its model");
        let errors: Vec<String> = drain(&mut ui)
            .into_iter()
            .filter_map(|r| match r {
                UiRequest::Notify {
                    text,
                    level: Level::Error,
                } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(errors, ["Model not found: p/missing", "no credentials for nokey"]);
    }

    #[tokio::test]
    async fn set_thinking_is_clamped_to_the_model_and_shown_in_the_footer() {
        let mut high_off = model("p", "r", true);
        high_off.thinking_level_map = Some([("high".to_owned(), None)].into_iter().collect());
        let agent = idle_agent(high_off.clone());
        let (controls, mut ui) = controls(agent.clone(), vec![high_off]);
        apply(&controls, AppCommand::SetThinking(ThinkingLevel::High)).await;
        assert_eq!(agent.config().thinking, ThinkingLevel::Medium);
        let sent = drain(&mut ui);
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetFooterData(d) if d.thinking_level.as_deref() == Some("medium")
        )));
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::Notify { text, .. } if text.starts_with("Thinking level: medium.")
        )));
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetCommandData(d) if d.thinking.as_deref() == Some("medium") && d.thinking_levels.len() == 4
        )));
    }

    /// Cancels the first question that comes, which is about `about`; what was sent before it.
    async fn cancel_question(ui: &mut UnboundedReceiver<UiRequest>, about: &str) -> Vec<UiRequest> {
        let mut sent = Vec::new();
        while let Some(request) = ui.recv().await {
            let UiRequest::Select { title, items, reply } = request else {
                sent.push(request);
                continue;
            };
            assert!(title.contains(about), "{title}");
            assert_eq!(items.len(), 3);
            reply.send(None).unwrap();
            break;
        }
        sent
    }

    /// The screen shows a chosen level from the key press on (issue #87), so one that the operator then does not take has to be
    /// taken back, before the question and after it.
    #[tokio::test]
    async fn a_level_that_is_not_taken_sends_the_level_in_force_again() {
        let reasoning = model("p", "r", true);
        let agent = idle_agent(reasoning.clone());
        agent.set_thinking(ThinkingLevel::Medium);
        agent.set_request_thinking(Some(ThinkingLevel::Medium));
        let (controls, mut ui) = controls(agent.clone(), vec![reasoning]);
        let (_, sent) = tokio::join!(
            apply(&controls, AppCommand::SetThinking(ThinkingLevel::Off)),
            cancel_question(&mut ui, "turning thinking off")
        );
        assert_eq!(agent.config().thinking, ThinkingLevel::Medium);
        assert_eq!(agent.request_thinking(), Some(ThinkingLevel::Medium));
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetFooterData(d) if d.thinking_level.as_deref() == Some("medium")
        )));
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetCommandData(d) if d.thinking.as_deref() == Some("medium")
        )));
        assert!(drain(&mut ui).iter().any(|r| matches!(
            r,
            UiRequest::Notify { text, level: Level::Info } if text == "Thinking level: medium (kept)"
        )));
    }

    #[tokio::test]
    async fn set_swarm_without_a_session_says_it_is_not_saved_and_when_it_takes_effect() {
        let (controls, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        apply(&controls, AppCommand::SetSwarm(SwarmMode::Leads)).await;
        assert!(lock_state(&controls.state).leads);
        let sent = drain(&mut ui);
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::Notify { text, .. } if text.starts_with("Swarm mode: Leads (not saved: this session has no file).")
                && text.contains("Subagents started from now on use its depth limit")
        )));
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::SetCommandData(d) if d.leads_mode))
        );
    }

    #[tokio::test]
    async fn a_favourite_is_saved_scopes_the_session_and_marks_the_panel() {
        let dir = tempfile::tempdir().unwrap();
        let models = vec![model("p", "a", false), model("p", "b", false), model("q", "c", false)];
        let (base, mut requests) = controls(idle_agent(Model::default()), models);
        let controls = Controls {
            voice: Arc::default(),
            agent_dir: dir.path().to_path_buf(),
            ..base
        };
        let star = |favorite| AppCommand::SetFavorite {
            provider: "p".into(),
            model_id: "b".into(),
            favorite,
        };
        apply(&controls, star(true)).await;
        assert_eq!(favorites::starred(dir.path()), ["p/b"], "the favourites file keeps it");
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(settings, serde_json::json!({"enabledModels": ["p/b"]}), "Ctrl+P's list");
        assert_eq!(
            lock_state(&controls.state).scope,
            Some(vec!["p/b".to_owned()]),
            "Ctrl+P walks it now"
        );
        let marked = drain(&mut requests)
            .into_iter()
            .any(|r| matches!(r, UiRequest::SetCommandData(d) if d.favorites == ["p/b"]));
        assert!(marked, "the picker's next data carries the star");

        apply(&controls, star(false)).await;
        assert_eq!(favorites::starred(dir.path()), Vec::<String>::new());
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(settings, serde_json::json!({}), "no favourites: the list is removed");
        assert_eq!(lock_state(&controls.state).scope, None, "every model is cycled again");
    }

    /// The `/model` panel's Ctrl+D, end to end: the flag lands in the `models.json` the registry reads, the host then
    /// rebuilds the list it serves from the files (the list it served was built at startup, before the write), and the
    /// data the panel is opened over carries the saved state — so closing and reopening `/model` shows off, not the
    /// value the session started with.
    #[test]
    fn the_subagent_toggle_is_still_there_when_the_panel_reopens() {
        /// The `acme/one` row of the last `/model` data the UI was sent: what reopening the panel is built from.
        fn panel_model(ui: &mut UnboundedReceiver<UiRequest>) -> ModelInfo {
            drain(ui)
                .into_iter()
                .rev()
                .find_map(|r| match r {
                    UiRequest::SetCommandData(data) => Some(data),
                    _ => None,
                })
                .expect("the panel was sent its data")
                .models
                .into_iter()
                .find(|m| m.provider == "acme" && m.id == "one")
                .expect("the model of the fixture")
        }

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(spidair_config::MODELS_JSON),
            r#"{"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://127.0.0.1:1",
                                      "apiKey": "k", "models": [{"id": "one", "name": "One"}]}}}"#,
        )
        .unwrap();
        let env = Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]);
        let config = Arc::new(Config::load(AgentDir::new(dir.path()), env.clone()).unwrap());
        let (base, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        let controls = Controls {
            voice: Arc::default(),
            host: Arc::new(RpcHost::new(
                Arc::clone(&config),
                usage_host::service(dir.path()).unwrap(),
                &env,
                dir.path(),
            )),
            agent_dir: dir.path().to_path_buf(),
            ..base
        };

        // A fresh config says nothing about the model: it is not marked, so no subagent may run on it.
        controls.refresh_commands();
        let before = panel_model(&mut ui);
        assert_eq!(before.subagent, None, "the file said nothing");
        assert!(!before.subagent_capable(), "no mark, no subagent");

        capability::set(&controls, "acme", "one", true);

        let after = panel_model(&mut ui);
        assert_eq!(after.subagent, Some(true), "closing and reopening shows the mark");
        assert!(after.subagent_capable(), "a subagent may run on it now");

        // The write went to the file the registry reads, and a second, process-level read of it agrees.
        let file = controls.agent_dir.join(spidair_config::MODELS_JSON);
        assert_eq!(file, config.models_json(), "the writer's path is the registry's");
        assert_eq!(spidair_config::models_json::subagent(&file, "acme", "one"), Some(true));
        let reopened = Config::load(AgentDir::new(dir.path()), env).unwrap();
        let stored = reopened
            .models()
            .iter()
            .find(|m| m.provider == "acme" && m.id == "one")
            .expect("the model of the fixture");
        assert_eq!(stored.subagent, Some(true), "a new config reads the saved value");

        // Taking the mark off removes the override (no `false` is written): the model reads as unmarked again.
        capability::set(&controls, "acme", "one", false);
        assert_eq!(panel_model(&mut ui).subagent, None, "unmarked, not `no sub`");
        assert_eq!(spidair_config::models_json::subagent(&file, "acme", "one"), None);
    }

    /// `set_swarm_mode` and `/swarm` set the runner's Leads flag: a child started from the top session after a switch
    /// gets the depth limit of the mode it switched to (a worker one level below a lead may spawn only in Leads mode).
    #[tokio::test]
    async fn set_swarm_changes_the_depth_limit_of_the_children_started_after_it() {
        let (mut controls, _ui) = controls(idle_agent(Model::default()), Vec::new());
        let dir = tempfile::tempdir().unwrap();
        let runner = Runner::new(
            spidair_subagents::settings::Settings::default(),
            Vec::new(),
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            1,
            None,
        );
        controls.runner = Some(Arc::clone(&runner));
        assert!(!runner.budget().may_spawn(2), "Simple: a depth-2 worker starts nothing");
        apply(&controls, AppCommand::SetSwarm(SwarmMode::Leads)).await;
        assert!(runner.budget().may_spawn(2), "after the switch to Leads the limit is 3");
        apply(&controls, AppCommand::SetSwarm(SwarmMode::Simple)).await;
        assert!(!runner.budget().may_spawn(2), "and back to Simple it is 2 again");
    }

    /// A session opened in this run brings its swarm mode to the runner too: the screen and the children's depth limit
    /// speak of the same one.
    #[tokio::test]
    async fn a_switch_takes_the_sessions_swarm_mode_to_the_runner() {
        let dir = tempfile::tempdir().unwrap();
        let mut leads = Session::create(dir.path(), dir.path()).unwrap();
        leads.set_leads_mode(true).unwrap();
        chat(&mut leads, &["alpha", "answer"]);
        let id = leads.id().to_owned();
        drop(leads);
        let (mut controls, _ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));
        let runner = Runner::new(
            spidair_subagents::settings::Settings::default(),
            Vec::new(),
            dir.path().join("runs"),
            dir.path().to_path_buf(),
            1,
            None,
        );
        controls.runner = Some(Arc::clone(&runner));
        assert!(apply(&controls, AppCommand::Resume(id)).await);
        assert!(runner.budget().may_spawn(2), "the Leads session's limit");
        assert!(apply(&controls, AppCommand::NewSession).await);
        assert!(!runner.budget().may_spawn(2), "a new session is Simple again");
    }

    /// The ids of the next Resume list the screen is sent.
    async fn recent_sessions(ui: &mut UnboundedReceiver<UiRequest>) -> Vec<String> {
        while let Some(request) = ui.recv().await {
            if let UiRequest::SetRecent(recent) = request {
                return recent.sessions.into_iter().map(|s| s.id).collect();
            }
        }
        Vec::new()
    }

    /// After `/new` the welcome is back: its Resume list is read again, so it has the session just left.
    #[tokio::test]
    async fn a_new_session_reads_the_welcome_list_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut talked = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut talked, &["alpha", "answer"]);
        let left = talked.id().to_owned();
        let current = talked.path().to_owned();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(talked));
        controls.prompts.lock().unwrap_or_else(PoisonError::into_inner).welcome = Some(welcome_recent::Reads {
            dir: dir.path().to_path_buf(),
            cwd: dir.path().to_path_buf(),
            current: Some(current),
            agent_dir: dir.path().to_path_buf(),
            no_context_files: true,
            providers: Vec::new(),
            append_system_prompt: false,
        });
        assert!(apply(&controls, AppCommand::NewSession).await);
        let listed = tokio::time::timeout(std::time::Duration::from_secs(20), recent_sessions(&mut ui))
            .await
            .expect("the welcome is read again");
        assert_eq!(listed, [left]);
    }

    #[tokio::test]
    async fn set_swarm_is_stored_on_the_session_and_takes_effect_at_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let session: SharedSession = Arc::new(Mutex::new(Session::create(dir.path(), dir.path()).unwrap()));
        let (ui, mut requests) = unbounded_channel();
        let controls = Controls {
            voice: Arc::default(),
            agent: idle_agent(Model::default()),
            host: Arc::new(Catalogue(Vec::new())),
            ext: test_ext(&ui),
            prompts: Arc::default(),
            rewind: None,
            browser: None,
            ui,
            approver: Arc::new(Approver::new("/nowhere", spidair_approve::Mode::Yolo)),
            session: Some(Arc::clone(&session)),
            location: Arc::new(Mutex::new(Location {
                cwd: dir.path().to_path_buf(),
                sessions_dir: None,
            })),
            config: test_config(dir.path()),
            edit_hook: None,
            commands: unbounded_channel().0.downgrade(),
            relay_sync: unbounded_channel().0,
            state: Arc::new(Mutex::new(Shared {
                footer: FooterData::default(),
                leads: false,
                scope: None,
                idle_asked: None,
                app_run: "none",
                connection: first_login::Connection::Connected,
            })),
            agent_dir: dir.path().to_path_buf(),
            looping: Arc::new(Mutex::new(loop_host::Loop::new(&Value::Null))),
            restart: Arc::new(crate::restart::Handle::default()),
            todo: TodoStore::new(spidair_todo::TodoState::default()),
            runner: None,
            mcp: None,
            late: None,
            attendance: present(),
            mail: Arc::default(),
            shell: Arc::default(),
            guard: None,
        };
        apply(&controls, AppCommand::SetSwarm(SwarmMode::Leads)).await;
        assert!(lock(&session).leads_mode(), "the mode is on the session");
        let sent = drain(&mut requests);
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::Notify { text, .. } if text.starts_with("Swarm mode: Leads.") && text.contains("Subagents started from now on")
        )));
    }

    /// A conversation of user and assistant messages (the file is written with the first of them).
    fn chat(session: &mut Session, texts: &[&str]) -> Vec<String> {
        chat_as(session, texts, "p", "b")
    }

    /// [`chat`] with the assistant messages made by `provider`/`model` (a resume switches to that model).
    fn chat_as(session: &mut Session, texts: &[&str], provider: &str, model: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            let message = if i % 2 == 0 {
                Message::User(UserMessage::new(*text))
            } else {
                Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::text(*text)],
                    provider: provider.into(),
                    model: model.into(),
                    ..AssistantMessage::default()
                })
            };
            ids.push(session.append_message(message).unwrap());
        }
        ids
    }

    /// Controls over the open `session` (none for `--no-session`) and the session files of `dir`; the UI's requests,
    /// and the command channel (its sender kept alive) the tree choice comes back on.
    fn session_controls(
        dir: &Path,
        session: Option<Session>,
    ) -> (
        Controls,
        UnboundedReceiver<UiRequest>,
        UnboundedSender<AppCommand>,
        UnboundedReceiver<AppCommand>,
    ) {
        session_controls_with(idle_agent(model("p", "a", true)), dir, session)
    }

    /// [`session_controls`] over the `agent` given (for a test that needs its own provider or tools).
    fn session_controls_with(
        agent: Agent,
        dir: &Path,
        session: Option<Session>,
    ) -> (
        Controls,
        UnboundedReceiver<UiRequest>,
        UnboundedSender<AppCommand>,
        UnboundedReceiver<AppCommand>,
    ) {
        let (ui, requests) = unbounded_channel();
        let (cmd_tx, commands) = unbounded_channel();
        let controls = Controls {
            voice: Arc::default(),
            agent,
            host: Arc::new(Catalogue(vec![model("p", "a", true), model("p", "b", true)])),
            ext: test_ext(&ui),
            prompts: Arc::default(),
            rewind: None,
            browser: None,
            ui,
            approver: Arc::new(Approver::new("/nowhere", spidair_approve::Mode::Yolo)),
            session: session.map(|s| Arc::new(Mutex::new(s))),
            location: Arc::new(Mutex::new(Location {
                cwd: dir.to_path_buf(),
                sessions_dir: Some(dir.to_path_buf()),
            })),
            config: test_config(dir),
            edit_hook: None,
            agent_dir: dir.to_path_buf(),
            commands: cmd_tx.downgrade(),
            relay_sync: unbounded_channel().0,
            state: Arc::new(Mutex::new(Shared {
                footer: FooterData::default(),
                leads: false,
                scope: None,
                idle_asked: None,
                app_run: "none",
                connection: first_login::Connection::Connected,
            })),
            looping: Arc::new(Mutex::new(loop_host::Loop::new(&Value::Null))),
            restart: Arc::new(crate::restart::Handle::default()),
            todo: TodoStore::new(spidair_todo::TodoState::default()),
            runner: None,
            mcp: None,
            late: None,
            attendance: present(),
            mail: Arc::default(),
            shell: Arc::default(),
            guard: None,
        };
        (controls, requests, cmd_tx, commands)
    }

    fn notices(requests: &[UiRequest]) -> Vec<(String, Level)> {
        requests
            .iter()
            .filter_map(|r| match r {
                UiRequest::Notify { text, level } => Some((text.clone(), *level)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn new_session_starts_a_file_of_its_own_and_clears_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut old, &["before", "ok"]);
        let old_id = old.id().to_owned();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(old));
        controls
            .agent
            .replace_messages(vec![Message::User(UserMessage::new("before"))]);

        assert!(apply(&controls, AppCommand::NewSession).await);
        assert!(controls.agent.messages().is_empty(), "the agent starts over");
        let fresh = lock(controls.session.as_ref().unwrap());
        assert_ne!(fresh.id(), old_id);
        assert!(!fresh.path().exists(), "the file is written with the first message");
        assert_eq!(fresh.user_messages().unwrap().len(), 0);
        drop(fresh);
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::ReplaceTranscript(e) if e.is_empty()))
        );
        assert_eq!(notices(&sent), [("New session started.".to_owned(), Level::Info)]);
        assert!(
            Session::find(dir.path(), &old_id).unwrap().is_some(),
            "the old session stays on disk for /resume"
        );
    }

    #[tokio::test]
    async fn new_session_without_a_session_file_only_clears() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        controls
            .agent
            .replace_messages(vec![Message::User(UserMessage::new("x"))]);
        controls.agent.set_session_id(Some("start".into()));
        assert!(apply(&controls, AppCommand::NewSession).await);
        assert_eq!(controls.agent.messages().len(), 0);
        assert!(controls.session.is_none());
        // Each conversation has an id of its own also without a file: providers and job results key on it.
        let first = controls.agent.config().session_id;
        assert!(first.as_deref().is_some_and(|id| id != "start"), "{first:?}");
        assert!(apply(&controls, AppCommand::NewSession).await);
        assert_ne!(controls.agent.config().session_id, first);
        assert!(
            notices(&drain(&mut ui))
                .iter()
                .any(|(t, _)| t == "New session started (not saved: this run has no session file)."),
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "no file is created");
    }

    #[tokio::test]
    async fn resume_replaces_the_conversation_with_the_session_and_restores_its_model() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        old.append_model_change("p", "b").unwrap();
        old.append_thinking_level_change(ThinkingLevel::High).unwrap();
        chat(&mut old, &["alpha", "answer"]);
        let old_id = old.id().to_owned();
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        assert!(apply(&controls, AppCommand::Resume(old_id.clone())).await);
        assert_eq!(user_texts(&controls.agent.messages()), ["alpha"]);
        assert_eq!(controls.agent.config().model.id, "b", "the session's model comes back");
        assert_eq!(controls.agent.config().thinking, ThinkingLevel::High);
        assert_eq!(lock(controls.session.as_ref().unwrap()).id(), old_id);
        let sent = drain(&mut ui);
        // The screen is cleared, then the session's branch fills it in chunks read from the file.
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::ReplaceTranscript(e) if e.is_empty()))
        );
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::AppendHistory(e) if !e.is_empty())),
            "the conversation comes from the session file"
        );
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetFooterData(d) if d.model.as_deref() == Some("b")
        )));
        assert_eq!(notices(&sent), [("Resumed session.".to_owned(), Level::Info)]);
    }

    /// The level chosen in the session, the one its last answer was sent at, and what both are after a resume.
    #[tokio::test]
    async fn resume_keeps_the_request_effort_the_session_was_sent_with() {
        use ThinkingLevel::{High, Low, Off};
        for (chosen, sent, level) in [
            (High, Low, High),
            // Sent with thinking off, or on: it goes on so, and the level says it. Another one is for the operator to choose.
            (High, Off, Off),
            (Off, Low, Low),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut old = Session::create(dir.path(), dir.path()).unwrap();
            old.append_thinking_level_change(chosen).unwrap();
            old.append_message(Message::User(UserMessage::new("alpha"))).unwrap();
            old.append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("answer")],
                provider: "p".into(),
                model: "a".into(),
                thinking_level: Some(sent.as_str().to_owned()),
                ..AssistantMessage::default()
            }))
            .unwrap();
            let old_id = old.id().to_owned();
            let (controls, _ui, _tx, _commands) =
                session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

            // The session's model is the current one, so no model switch clears the effort the session was sent with.
            assert!(apply(&controls, AppCommand::Resume(old_id)).await);
            assert_eq!(
                controls.agent.config().thinking,
                level,
                "chosen {chosen:?}, sent {sent:?}"
            );
            assert_eq!(
                controls.agent.request_thinking(),
                Some(sent),
                "the restored level is checked against the effort of the restored requests"
            );
        }
    }

    #[tokio::test]
    async fn resume_of_another_models_session_keeps_the_effort_that_model_was_sent_with() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        old.append_model_change("p", "b").unwrap();
        old.append_thinking_level_change(ThinkingLevel::Low).unwrap();
        old.append_message(Message::User(UserMessage::new("alpha"))).unwrap();
        old.append_message(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text("answer")],
            provider: "p".into(),
            model: "b".into(),
            thinking_level: Some("low".to_owned()),
            ..AssistantMessage::default()
        }))
        .unwrap();
        let old_id = old.id().to_owned();
        let (controls, _ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        assert!(apply(&controls, AppCommand::Resume(old_id)).await);
        assert_eq!(controls.agent.config().model.id, "b");
        assert_eq!(
            controls.agent.request_thinking(),
            Some(ThinkingLevel::Low),
            "its cached prompt is still there: a level change must ask first"
        );
    }

    #[tokio::test]
    async fn resume_says_why_it_does_nothing_for_the_current_or_an_unknown_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut current = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut current, &["hi"]);
        let current_id = current.id().to_owned();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(current));
        apply(&controls, AppCommand::Resume(current_id)).await;
        apply(&controls, AppCommand::Resume("nope".into())).await;
        assert_eq!(
            notices(&drain(&mut ui)),
            [
                ("Already in this session.".to_owned(), Level::Info),
                (
                    "Session not opened: session: no session with id nope".to_owned(),
                    Level::Error
                ),
            ]
        );
    }

    #[tokio::test]
    async fn resume_of_a_session_whose_folder_is_gone_opens_here_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("deleted-project");
        let mut old = Session::create(dir.path(), &gone).unwrap();
        chat(&mut old, &["alpha", "answer"]);
        let old_id = old.id().to_owned();
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        assert!(apply(&controls, AppCommand::Resume(old_id.clone())).await);
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).id(),
            old_id,
            "opened in this folder"
        );
        assert_eq!(
            notices(&drain(&mut ui)),
            [(crate::session_folder::gone_notice(&gone), Level::Info)]
        );
    }

    /// The tests that move the process into another folder hold this, one at a time: the folder is the process's, so a test
    /// running alongside reads the other test's folder.
    static FOLDER_MOVES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn resume_of_a_session_in_another_existing_folder_moves_the_run_there() {
        let _moves = FOLDER_MOVES.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here");
        let there = dir.path().join("there");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        let config = test_config(dir.path());
        let mut old = Session::create(&config.sessions_dir(&there).unwrap(), &there).unwrap();
        chat(&mut old, &["alpha", "answer"]);
        let old_id = old.id().to_owned();
        let here_session = Session::create(&config.sessions_dir(&here).unwrap(), &here).unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(here_session));
        controls.location = Arc::new(Mutex::new(Location {
            cwd: here.clone(),
            sessions_dir: config.sessions_dir(&here).ok(),
        }));
        controls.config = Arc::clone(&config);
        let before = std::env::current_dir().unwrap();

        assert!(apply(&controls, AppCommand::Resume(old_id.clone())).await);
        let there_real = std::fs::canonicalize(&there).unwrap();
        let process_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        std::env::set_current_dir(&before).unwrap();
        assert_eq!(process_cwd, there_real, "the process runs in the session's folder");
        assert_eq!(controls.cwd(), there, "the screen and the sessions follow the folder");
        assert_eq!(
            controls.sessions_dir(),
            config.sessions_dir(&there).ok(),
            "new sessions are written to the folder's directory"
        );
        assert_eq!(
            std::fs::canonicalize(controls.agent.config().cwd).unwrap(),
            there_real,
            "the agent's tools and bash run in the folder"
        );
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).id(),
            old_id,
            "the session in place is the one opened"
        );
        assert_eq!(
            user_texts(&controls.agent.messages()),
            ["alpha"],
            "its conversation is the agent's"
        );
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::SetFolder { cwd, .. } if cwd == &there))
        );
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::AppendHistory(e) if !e.is_empty())),
            "the conversation is drawn from the session file"
        );
        assert!(sent.iter().any(|r| matches!(
            r,
            UiRequest::SetFooterData(d) if d.cwd == there.display().to_string()
        )));
        assert_eq!(
            notices(&sent),
            [(format!("Resumed session in {}.", there.display()), Level::Info)]
        );
    }

    /// A sesync journal of a session that ran in `folder` (`imp-1`): one question and its answer, as sesync writes it.
    fn journal_of(folder: &Path) -> String {
        let cwd = serde_json::to_string(&folder.display().to_string()).expect("json");
        format!(
            concat!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"imp-1\",\"timestamp\":\"2026-11-20T10:00:00.000Z\",\"cwd\":{cwd}}}\n",
                "{{\"type\":\"message\",\"id\":\"u1\",\"parentId\":null,\"timestamp\":\"2026-11-20T10:00:00.000Z\",",
                "\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"from elsewhere\"}}]}}}}\n",
                "{{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"timestamp\":\"2026-11-20T10:00:05.000Z\",",
                "\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}],\"model\":\"m\"}}}}\n",
            ),
            cwd = cwd
        )
    }

    /// The session `imp-1` of [`journal_of`], imported into the store of `dir` from `here`, with the controls of `here`.
    fn imported_session_controls(dir: &Path, here: &Path, there: &Path) -> (Controls, UnboundedReceiver<UiRequest>) {
        let source = dir.join("journal.jsonl");
        std::fs::write(&source, journal_of(there)).unwrap();
        resume_host::import(dir, here, &source, "journal").expect("imported");
        let config = test_config(dir);
        let here_session = Session::create(&config.sessions_dir(here).unwrap(), here).unwrap();
        let (mut controls, ui, _tx, _commands) = session_controls(dir, Some(here_session));
        controls.location = Arc::new(Mutex::new(Location {
            cwd: here.to_path_buf(),
            sessions_dir: config.sessions_dir(here).ok(),
        }));
        controls.config = Arc::clone(&config);
        (controls, ui)
    }

    /// The next yes-or-no the UI is asked: its title and the channel its answer goes back on.
    async fn next_confirm(ui: &mut UnboundedReceiver<UiRequest>) -> Option<(String, oneshot::Sender<bool>)> {
        while let Some(request) = ui.recv().await {
            if let UiRequest::ConfirmDefaultNo { title, reply, .. } = request {
                return Some((title, reply));
            }
        }
        None
    }

    /// Answers the next yes-or-no the UI is asked with `answer`; returns its title.
    async fn answer_next_confirm(ui: &mut UnboundedReceiver<UiRequest>, answer: bool) -> String {
        let asked = tokio::time::timeout(std::time::Duration::from_secs(5), next_confirm(ui)).await;
        let (title, reply) = asked.expect("the run asks before it moves").expect("the UI is open");
        reply.send(answer).ok();
        title
    }

    /// An imported session that names another folder asks before the run moves there: a no keeps the run here.
    #[tokio::test]
    async fn an_imported_session_naming_another_folder_asks_before_the_run_moves() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here");
        let there = dir.path().join("there");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        let (controls, mut ui) = imported_session_controls(dir.path(), &here, &there);

        let (applied, title) = tokio::join!(
            apply(&controls, AppCommand::Resume("imp-1".into())),
            answer_next_confirm(&mut ui, false)
        );
        assert!(applied);
        assert_eq!(title, "Move into the session's folder?");
        assert_eq!(controls.cwd(), here, "the run stays in this folder");
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).id(),
            "imp-1",
            "the session opens here"
        );
        let stay = format!("The run stays in this folder; the session records {}.", there.display());
        assert!(notices(&drain(&mut ui)).contains(&(stay, Level::Warning)));
    }

    /// The same session, with a yes: the run moves into the folder the session names.
    #[tokio::test]
    async fn an_imported_session_naming_another_folder_moves_the_run_when_the_operator_says_yes() {
        let _moves = FOLDER_MOVES.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here");
        let there = dir.path().join("there");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        let (controls, mut ui) = imported_session_controls(dir.path(), &here, &there);
        let before = std::env::current_dir().unwrap();

        let (applied, _title) = tokio::join!(
            apply(&controls, AppCommand::Resume("imp-1".into())),
            answer_next_confirm(&mut ui, true)
        );
        let there_real = std::fs::canonicalize(&there).unwrap();
        let process_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        std::env::set_current_dir(&before).unwrap();
        assert!(applied);
        assert_eq!(process_cwd, there_real, "the process runs in the session's folder");
        assert_eq!(controls.cwd(), there);
        // The fixture's model `m` is not in the catalogue, so the restore says so too: the resume notice is what is checked.
        let resumed = (format!("Resumed session in {}.", there.display()), Level::Info);
        assert!(notices(&drain(&mut ui)).contains(&resumed));
    }

    #[tokio::test]
    async fn a_resume_whose_context_cannot_be_built_leaves_the_run_in_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here");
        let there = dir.path().join("there");
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&there).unwrap();
        let config = test_config(dir.path());
        let mut old = Session::create(&config.sessions_dir(&there).unwrap(), &there).unwrap();
        // The index is written only for a file of a mebibyte or more: the answer is that large.
        chat(&mut old, &["alpha", &"answer ".repeat(1 << 18)]);
        let old_id = old.id().to_owned();
        let old_path = old.path().to_path_buf();
        drop(old);
        // The open writes the index; its last record's length is then cut, so the context cannot be read.
        drop(Session::open(&old_path).unwrap());
        let idx = PathBuf::from(format!("{}.idx", old_path.display()));
        let mut index: Value = serde_json::from_slice(&std::fs::read(&idx).unwrap()).unwrap();
        let last = index["records"].as_array_mut().unwrap().last_mut().unwrap();
        last["len"] = Value::from(last["len"].as_u64().unwrap() / 2);
        std::fs::write(&idx, serde_json::to_vec(&index).unwrap()).unwrap();

        let here_session = Session::create(&config.sessions_dir(&here).unwrap(), &here).unwrap();
        let here_id = here_session.id().to_owned();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(here_session));
        controls.location = Arc::new(Mutex::new(Location {
            cwd: here.clone(),
            sessions_dir: config.sessions_dir(&here).ok(),
        }));
        controls.config = Arc::clone(&config);
        let before = std::env::current_dir().unwrap();
        let sessions_before = controls.sessions_dir();

        assert!(apply(&controls, AppCommand::Resume(old_id)).await);
        let process_cwd = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        std::env::set_current_dir(&before).unwrap();
        assert_eq!(
            process_cwd,
            std::fs::canonicalize(&before).unwrap(),
            "the process does not move, to the session's folder or anywhere"
        );
        assert_eq!(controls.cwd(), here, "the screen and the sessions stay in the folder");
        assert_eq!(controls.sessions_dir(), sessions_before);
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).id(),
            here_id,
            "the session in place is the one it was"
        );
        let sent = notices(&drain(&mut ui));
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].0.starts_with("Session not opened: "), "{sent:?}");
        assert_eq!(sent[0].1, Level::Error);
    }

    /// The entry line `line` with its parent set to an id the file does not hold, when it is the entry `id`.
    fn with_parent_gone(line: &str, id: &str) -> String {
        let mut entry: Value = serde_json::from_str(line).unwrap();
        if entry["id"] == id {
            entry["parentId"] = Value::from("gone");
        }
        entry.to_string()
    }

    #[tokio::test]
    async fn a_resume_on_a_broken_chain_says_how_much_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut old, &["alpha", "answer", "beta", "reply"]);
        let old_path = old.path().to_path_buf();
        let old_id = old.id().to_owned();
        drop(old);
        // The second entry's parent becomes an id the file does not hold: the path from the last entry stops at it.
        let text = std::fs::read_to_string(&old_path).unwrap();
        let broken: Vec<String> = text.lines().map(|line| with_parent_gone(line, &ids[1])).collect();
        std::fs::write(&old_path, format!("{}\n", broken.join("\n"))).unwrap();
        let _ = std::fs::remove_file(PathBuf::from(format!("{}.idx", old_path.display())));
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        assert!(apply(&controls, AppCommand::Resume(old_id.clone())).await);
        assert_eq!(lock(controls.session.as_ref().unwrap()).id(), old_id);
        assert_eq!(
            notices(&drain(&mut ui)),
            [(
                "Resumed session. Its chain does not reach its first entry: its path leaves out 1 of 4 entries."
                    .to_owned(),
                Level::Warning
            )]
        );
    }

    #[tokio::test]
    async fn a_second_spidair_on_an_open_session_is_told_it_is_open_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut old, &["alpha", "answer"]);
        let old_id = old.id().to_owned();
        let old_path = old.path().to_path_buf();
        drop(old);
        // The first spidair keeps the session open while this one resumes it: both may write, and nothing is refused.
        // Its hold is a shared lock on the session's lock file, taken from a handle of another process's own.
        let first = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(format!("{}.lock", old_path.display()))
            .unwrap();
        first.try_lock_shared().unwrap();
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        assert!(apply(&controls, AppCommand::Resume(old_id.clone())).await);
        assert_eq!(
            lock(controls.session.as_ref().unwrap()).id(),
            old_id,
            "the session is opened anyway"
        );
        assert_eq!(
            notices(&drain(&mut ui)),
            [(
                format!("Resumed session. {}", spidair_session::OPEN_ELSEWHERE_MESSAGE),
                Level::Warning
            )]
        );
        drop(first);
    }

    #[tokio::test]
    async fn resume_without_a_session_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        apply(&controls, AppCommand::Resume("any".into())).await;
        assert_eq!(notices(&drain(&mut ui)), [(NO_FILE.to_owned(), Level::Error)]);
    }

    #[tokio::test]
    async fn open_session_switches_to_a_session_file_outside_this_directory_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let mut other = Session::create(elsewhere.path(), dir.path()).unwrap();
        chat(&mut other, &["imported", "answer"]);
        let other_id = other.id().to_owned();
        let other_path = other.path().to_owned();
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));

        controls.open_session(&other_path).await;
        assert_eq!(user_texts(&controls.agent.messages()), ["imported"]);
        assert_eq!(lock(controls.session.as_ref().unwrap()).id(), other_id);
        assert_eq!(notices(&drain(&mut ui)), [("Resumed session.".to_owned(), Level::Info)]);
    }

    #[tokio::test]
    async fn open_session_says_so_for_a_missing_file_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut current = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut current, &["hi"]);
        let current_id = current.id().to_owned();
        let missing = dir.path().join("missing.jsonl");
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(current));

        controls.open_session(&missing).await;
        assert_eq!(
            notices(&drain(&mut ui)),
            [(format!("No session file at {}.", missing.display()), Level::Error)]
        );
        assert_eq!(lock(controls.session.as_ref().unwrap()).id(), current_id);
    }

    #[tokio::test]
    async fn open_session_says_so_for_the_current_session_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut current = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut current, &["hi"]);
        let current_path = current.path().to_owned();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(current));

        controls.open_session(&current_path).await;
        assert_eq!(
            notices(&drain(&mut ui)),
            [("Already in this session.".to_owned(), Level::Info)]
        );
    }

    #[tokio::test]
    async fn tree_menu_offers_the_user_messages_and_continues_from_the_chosen_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut session, &["one", "reply", "two", "reply two"]);
        let (controls, mut ui, _tx, mut commands) = session_controls(dir.path(), Some(session));
        controls.agent.replace_messages(
            lock(controls.session.as_ref().unwrap())
                .build_context()
                .unwrap()
                .messages,
        );

        apply(&controls, AppCommand::Tree).await;
        let request = tokio::time::timeout(std::time::Duration::from_secs(5), ui.recv())
            .await
            .expect("the menu")
            .expect("a request");
        let UiRequest::Select { items, reply, .. } = request else {
            panic!("a choice of messages");
        };
        assert_eq!(items, ["two", "one"], "newest first");
        reply.send(Some(1)).unwrap();
        let chosen = tokio::time::timeout(std::time::Duration::from_secs(5), commands.recv())
            .await
            .expect("the choice comes back")
            .expect("a command");
        assert_eq!(chosen, AppCommand::TreeTo(ids[0].clone()));

        assert!(apply(&controls, chosen).await);
        assert!(
            controls.agent.messages().is_empty(),
            "the branch now starts before 'one'"
        );
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "one"))
        );
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::ReplaceTranscript(e) if e.is_empty()))
        );
        assert_eq!(
            notices(&sent),
            [("Navigated to selected point.".to_owned(), Level::Info)]
        );
    }

    #[tokio::test]
    async fn tree_without_user_messages_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui, _tx, _commands) =
            session_controls(dir.path(), Some(Session::create(dir.path(), dir.path()).unwrap()));
        apply(&controls, AppCommand::Tree).await;
        assert_eq!(
            notices(&drain(&mut ui)),
            [("No user messages to go back to.".to_owned(), Level::Info)]
        );
    }

    #[tokio::test]
    async fn tree_to_an_entry_that_is_not_a_user_message_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut session, &["one", "reply"]);
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        controls
            .agent
            .replace_messages(vec![Message::User(UserMessage::new("one"))]);
        apply(&controls, AppCommand::TreeTo(ids[1].clone())).await;
        assert_eq!(user_texts(&controls.agent.messages()), ["one"]);
        assert!(
            notices(&drain(&mut ui))
                .iter()
                .any(|(t, l)| *l == Level::Error && t.starts_with("Navigation failed"))
        );
    }

    #[tokio::test]
    async fn revert_takes_back_the_last_sent_prompt_and_then_one_more_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        let session_id = session.id().to_owned();
        let mock = MockAnthropic::start(vec![Reply::Text("answer one".into()), Reply::Text("answer two".into())]).await;
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        mock_agent(&mut controls, mock.base_url(), Some(session_id));
        // The relay as `run` starts it: the sent prompts and their answers are saved to the session.
        let (app_tx, _shown) = unbounded_channel();
        let (sync_tx, sync_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        controls.relay_sync = sync_tx;
        let (relay, usage_rx) = test_relay(&controls, app_tx, dir.path());
        let relaying = tokio::spawn(relay_until_stopped(
            controls.agent.subscribe(),
            relay,
            usage_rx,
            stop_rx,
            sync_rx,
        ));
        for text in ["one", "two"] {
            assert!(apply(&controls, AppCommand::Prompt(text.into())).await);
            controls.agent.wait_idle().await;
        }

        assert!(apply(&controls, AppCommand::Revert).await);
        assert_eq!(
            user_texts(&controls.agent.messages()),
            ["one"],
            "before the last prompt"
        );
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "two"))
        );
        assert!(
            notices(&sent)
                .iter()
                .any(|(t, l)| t.starts_with("Reverted to before your last prompt") && *l == Level::Info)
        );

        assert!(apply(&controls, AppCommand::Revert).await);
        assert!(controls.agent.messages().is_empty(), "one prompt further back");
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "one"))
        );

        assert!(apply(&controls, AppCommand::Revert).await);
        assert!(notices(&drain(&mut ui)).contains(&("Nothing to revert.".to_owned(), Level::Info)));
        assert_eq!(mock.requests().len(), 2, "reverting sends nothing to the model");
        stop_tx.send(()).unwrap();
        relaying.await.unwrap();
    }

    #[tokio::test]
    async fn revert_says_that_files_are_not_restored_only_when_the_reverted_turn_changed_some() {
        const NOT_RESTORED: &str = "Files the agent changed are not restored: /rewind does that.";
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut session, &["one", "reply", "two", "reply two"]);
        let rewind = spidair::rewind::open(session.path(), dir.path()).unwrap();
        rewind.begin_turn("one").unwrap();
        rewind.tag_turn(&ids[0]).unwrap();
        rewind.finish_turn().unwrap();
        rewind.begin_turn("two").unwrap();
        rewind.tag_turn(&ids[2]).unwrap();
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        rewind.finish_turn().unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        controls.rewind = Some(Arc::new(rewind));
        controls.agent.replace_messages(
            lock(controls.session.as_ref().unwrap())
                .build_context()
                .unwrap()
                .messages,
        );

        apply(&controls, AppCommand::Revert).await;
        assert!(notices(&drain(&mut ui)).iter().any(|(t, _)| t.ends_with(NOT_RESTORED)));
        apply(&controls, AppCommand::Revert).await;
        assert!(
            notices(&drain(&mut ui)).iter().all(|(t, _)| !t.contains(NOT_RESTORED)),
            "the turn of 'one' changed no files"
        );
    }

    #[tokio::test]
    async fn revert_puts_the_prompt_back_without_the_workspace_brief() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut session, &["one\n\n<workspace>\nmain.rs\n</workspace>", "reply"]);
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        controls.agent.replace_messages(
            lock(controls.session.as_ref().unwrap())
                .build_context()
                .unwrap()
                .messages,
        );
        apply(&controls, AppCommand::Revert).await;
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "one")),
            "{sent:?}"
        );
    }

    #[tokio::test]
    async fn revert_during_a_run_aborts_it_and_moves_the_queued_messages_to_the_editor() {
        const NOT_RESTORED: &str = "Files the agent changed are not restored: /rewind does that.";
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut session, &["one", "reply"]);
        let session_id = session.id().to_owned();
        let rewind = Arc::new(spidair::rewind::open(session.path(), dir.path()).unwrap());
        // Long enough to stream past the queueing below: a run that ends first takes the queue at its turn boundary.
        let mock = MockAnthropic::start(vec![Reply::Slow {
            text: "partial answer ".repeat(200),
            chunk_delay: std::time::Duration::from_millis(100),
        }])
        .await;
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        mock_agent(&mut controls, mock.base_url(), Some(session_id));
        controls.rewind = Some(rewind.clone());
        controls.prompts = Arc::new(Mutex::new(Prompts {
            rewind: Some(rewind.clone()),
            ..Prompts::default()
        }));
        // The relay as `run` starts it: the prompt's user message is saved, and its turn tagged with that entry.
        let (app_tx, mut shown) = unbounded_channel();
        let (sync_tx, sync_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        controls.relay_sync = sync_tx;
        let (mut relay, usage_rx) = test_relay(&controls, app_tx, dir.path());
        relay.rewind = Some(rewind.clone());
        let relaying = tokio::spawn(relay_until_stopped(
            controls.agent.subscribe(),
            relay,
            usage_rx,
            stop_rx,
            sync_rx,
        ));

        assert!(apply(&controls, AppCommand::Prompt("two".into())).await);
        // The mock sends 4-character pieces: the first one shows the answer is streaming.
        tokio::time::timeout(std::time::Duration::from_secs(5), shown_until(&mut shown, "part"))
            .await
            .expect("the answer streams");
        // What the agent's `write` does before it changes a file: the open turn of "two" holds the file.
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        assert!(apply(&controls, AppCommand::Steer("steer me".into())).await);
        assert!(apply(&controls, AppCommand::FollowUp("then this".into())).await);
        assert!(
            !controls.agent.is_idle(),
            "the run is still streaming when the revert lands"
        );
        assert!(apply(&controls, AppCommand::Revert).await);
        assert_eq!(
            controls.agent.clear_queues(),
            (Vec::new(), Vec::new()),
            "the queued messages left the queues"
        );
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "two\n\nsteer me\n\nthen this")),
            "{sent:?}"
        );
        let notes = notices(&sent);
        assert!(
            notes.contains(&("2 queued messages moved to the editor".to_owned(), Level::Info)),
            "{notes:?}"
        );
        assert!(notes.iter().any(|(t, _)| t.ends_with(NOT_RESTORED)), "{notes:?}");
        // Nothing ran after the revert: the one scripted answer is the only request the model got.
        assert_eq!(mock.requests().len(), 1, "a queued message must not start a run");
        assert!(controls.agent.is_idle());
        stop_tx.send(()).unwrap();
        relaying.await.unwrap();
    }

    #[tokio::test]
    async fn tree_moves_the_queued_messages_to_the_editor_below_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut session, &["one", "reply", "two", "reply two"]);
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        controls.agent.replace_messages(
            lock(controls.session.as_ref().unwrap())
                .build_context()
                .unwrap()
                .messages,
        );
        controls.agent.steer(UserMessage::new("queued"));

        apply(&controls, AppCommand::TreeTo(ids[0].clone())).await;
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "one\n\nqueued")),
            "{sent:?}"
        );
        assert_eq!(controls.agent.clear_queues(), (Vec::new(), Vec::new()));
        assert!(notices(&sent).contains(&("1 queued message moved to the editor".to_owned(), Level::Info)));
    }

    #[tokio::test]
    async fn tree_puts_the_prompt_back_without_the_workspace_brief() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let ids = chat(&mut session, &["one\n\n<workspace>\nmain.rs\n</workspace>", "reply"]);
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        apply(&controls, AppCommand::TreeTo(ids[0].clone())).await;
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "one")),
            "{sent:?}"
        );
    }

    #[tokio::test]
    async fn revert_finds_the_turn_of_the_reverted_prompt_by_its_entry_not_its_text() {
        const NOT_RESTORED: &str = "Files the agent changed are not restored: /rewind does that.";
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        // The same prompt text twice: the first one changed a file, the second one did not.
        let ids = chat(&mut session, &["two", "reply", "two", "reply two"]);
        let rewind = spidair::rewind::open(session.path(), dir.path()).unwrap();
        rewind.begin_turn("two").unwrap();
        rewind.tag_turn(&ids[0]).unwrap();
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        rewind.finish_turn().unwrap();
        rewind.begin_turn("two").unwrap();
        rewind.tag_turn(&ids[2]).unwrap();
        rewind.finish_turn().unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(session));
        controls.rewind = Some(Arc::new(rewind));
        controls.agent.replace_messages(
            lock(controls.session.as_ref().unwrap())
                .build_context()
                .unwrap()
                .messages,
        );

        // The newest "two" is the second turn: no files, no note.
        apply(&controls, AppCommand::Revert).await;
        assert!(notices(&drain(&mut ui)).iter().all(|(t, _)| !t.contains(NOT_RESTORED)));
        // The older "two" is the turn that changed a file.
        apply(&controls, AppCommand::Revert).await;
        assert!(notices(&drain(&mut ui)).iter().any(|(t, _)| t.ends_with(NOT_RESTORED)));
    }

    /// A compaction that keeps nothing and reports 1234 tokens before.
    struct Summarizer;

    impl spidair_agent::Compaction for Summarizer {
        fn threshold(&self, _model: &Model) -> Option<u64> {
            None
        }

        fn compact<'a>(
            &'a self,
            _messages: &'a [Message],
            _cancel: CancelToken,
        ) -> BoxFuture<'a, Result<spidair_agent::CompactOutcome>> {
            Box::pin(async {
                Ok(spidair_agent::CompactOutcome {
                    messages: Vec::new(),
                    summary: "summary".into(),
                    tokens_before: 1234,
                    first_kept_entry_id: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn compact_reports_the_tokens_it_summarized() {
        let dir = tempfile::tempdir().unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        let mut cfg = AgentConfig::new(Arc::new(idle_provider()), model("p", "a", true));
        cfg.compaction = Some(Arc::new(Summarizer));
        controls.agent = Agent::new(cfg);
        controls.state.lock().unwrap().footer.context_used = Some(9);

        assert!(apply(&controls, AppCommand::Compact).await);
        assert_eq!(
            notices(&drain(&mut ui)),
            [("Compacted from 1234 tokens".to_owned(), Level::Info)]
        );
        assert_eq!(
            controls.state.lock().unwrap().footer.context_used,
            Some(0),
            "no messages are left"
        );
    }

    /// A compaction that keeps a summary and one short user message, and reports 360 000 tokens before.
    pub(crate) struct Shrinker;

    impl spidair_agent::Compaction for Shrinker {
        fn threshold(&self, _model: &Model) -> Option<u64> {
            None
        }

        fn compact<'a>(
            &'a self,
            _messages: &'a [Message],
            _cancel: CancelToken,
        ) -> BoxFuture<'a, Result<spidair_agent::CompactOutcome>> {
            Box::pin(async {
                Ok(spidair_agent::CompactOutcome {
                    messages: vec![
                        Message::User(UserMessage::new("summary")),
                        Message::User(UserMessage::new("tail")),
                    ],
                    summary: "summary".into(),
                    tokens_before: 360_000,
                    first_kept_entry_id: None,
                })
            })
        }
    }

    /// A prompt queued behind a running answer: `/compact` ends the answer, compacts the conversation, and only then
    /// sends the queued prompt, once.
    #[tokio::test]
    async fn a_prompt_queued_behind_an_answer_is_sent_once_after_compact() {
        let dir = tempfile::tempdir().unwrap();
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let mut cfg = AgentConfig::new(provider, model("p", "a", true));
        cfg.compaction = Some(Arc::new(Summarizer));
        let agent = Agent::new(cfg);
        let (controls, mut ui, _tx, _commands) = session_controls_with(agent.clone(), dir.path(), None);

        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        assert!(apply(&controls, AppCommand::Prompt("second".into())).await);
        assert!(apply(&controls, AppCommand::Compact).await);
        let sent = notices(&drain(&mut ui));
        assert!(sent.iter().any(|(t, _)| t == "Compacted from 1234 tokens"), "{sent:?}");
        assert!(
            !sent.iter().any(|(t, _)| t.starts_with("Compaction failed")),
            "{sent:?}"
        );
        assert_eq!(
            next_request(&mut requests).await,
            ["second"],
            "the queued prompt is sent after the compaction"
        );
        gate.add_permits(2);
        agent.wait_idle().await;
        assert!(requests.try_recv().is_err(), "the queued prompt was sent once");
    }

    #[tokio::test]
    async fn compact_shows_the_compacted_context_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        let mut cfg = AgentConfig::new(Arc::new(idle_provider()), model("p", "a", true));
        cfg.compaction = Some(Arc::new(Shrinker));
        controls.agent = Agent::new(cfg);
        let before = AssistantMessage {
            usage: spidair_types::Usage {
                input: 360_000,
                total_tokens: 360_000,
                ..spidair_types::Usage::default()
            },
            ..AssistantMessage::default()
        };
        controls
            .state
            .lock()
            .unwrap()
            .footer
            .add_event(&AgentEvent::MessageEnd {
                message: Box::new(Message::Assistant(before)),
            });
        assert_eq!(controls.state.lock().unwrap().footer.context_used, Some(360_000));

        assert!(apply(&controls, AppCommand::Compact).await);
        // "summary" and "tail" are 2 and 1 estimated tokens: the footer's last frame shows the compacted context.
        let footer = drain(&mut ui)
            .into_iter()
            .filter_map(|r| match r {
                UiRequest::SetFooterData(f) => Some(f),
                _ => None,
            })
            .last()
            .expect("the footer was sent");
        assert_eq!(footer.context_used, Some(3));
        assert_eq!(controls.state.lock().unwrap().footer.context_used, Some(3));
    }

    #[tokio::test]
    async fn compact_without_a_compaction_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui, _tx, _commands) = session_controls(dir.path(), None);
        apply(&controls, AppCommand::Compact).await;
        let notes = notices(&drain(&mut ui));
        assert_eq!(
            notes,
            [(
                "Compaction failed: config: compaction is not configured".to_owned(),
                Level::Error
            )]
        );
    }

    /// An Anthropic model on the mock server at `base_url`, sending the session id as the affinity header.
    fn mock_model(base_url: String) -> Model {
        Model {
            id: "claude-test".into(),
            name: "claude test".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url,
            context_window: 100_000,
            max_tokens: 1000,
            compat: Some(serde_json::json!({"sendSessionAffinityHeaders": true})),
            ..Model::default()
        }
    }

    /// Replaces the agent of `controls` with one on the mock server, started with `session_id` like startup does.
    fn mock_agent(controls: &mut Controls, base_url: String, session_id: Option<String>) {
        let model = mock_model(base_url);
        let auth = spidair_provider::Auth::ApiKey(spidair_types::Secret("test-key".into()));
        let provider = spidair_provider::provider_for(&model, auth).unwrap();
        let mut cfg = AgentConfig::new(provider, model);
        cfg.session_id = session_id;
        controls.agent = Agent::new(cfg);
    }

    /// The `x-session-affinity` header of each request the mock served, in order.
    fn affinity(mock: &MockAnthropic) -> Vec<String> {
        mock.headers()
            .iter()
            .map(|h| {
                h.iter()
                    .find(|(name, _)| name == "x-session-affinity")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            })
            .collect()
    }

    #[tokio::test]
    async fn the_provider_sees_the_session_in_place_after_new_and_after_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        // The mock's model: a resume that finds another model would switch to it (the test catalogue has no answer).
        chat_as(&mut first, &["before", "ok"], "anthropic", "claude-test");
        let first_id = first.id().to_owned();
        let mock = MockAnthropic::start(vec![Reply::Text("one".into()), Reply::Text("two".into())]).await;
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(first));
        mock_agent(&mut controls, mock.base_url(), Some(first_id.clone()));

        controls.agent.prompt(UserMessage::new("hi")).await;
        assert_eq!(
            affinity(&mock).as_slice(),
            std::slice::from_ref(&first_id),
            "the session the agent started with"
        );

        assert!(apply(&controls, AppCommand::NewSession).await);
        let new_id = lock(controls.session.as_ref().unwrap()).id().to_owned();
        assert_ne!(new_id, first_id);
        controls.agent.prompt(UserMessage::new("after new")).await;
        assert_eq!(
            affinity(&mock)[1],
            new_id,
            "/new: the next request carries the new session"
        );

        assert!(apply(&controls, AppCommand::Resume(first_id.clone())).await);
        // The resumed conversation is not the one the first request of its session id belonged to: a new conversation.
        mock.new_session();
        controls.agent.prompt(UserMessage::new("after resume")).await;
        assert_eq!(
            affinity(&mock)[2],
            first_id,
            "/resume: the next request carries the resumed session"
        );
        drain(&mut ui);
    }

    /// Waits until the session in place is no longer `old` (the branch is taken on in a task of its own).
    async fn session_moves_from(controls: &Controls, old: &str) -> String {
        let current = || lock(controls.session.as_ref().unwrap()).id().to_owned();
        let moved = async {
            while current() == old {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            current()
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), moved)
            .await
            .expect("the branch is taken on")
    }

    #[tokio::test]
    async fn clone_of_a_session_whose_file_was_deleted_saves_the_conversation_to_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        chat_as(&mut first, &["before", "ok"], "anthropic", "claude-test");
        let first_path = first.path().to_owned();
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(first));
        // Another program deletes the file: the next save fails and the session is detached.
        std::fs::remove_file(&first_path).unwrap();
        let shared = controls.session.clone().unwrap();
        let lost = shared
            .lock()
            .unwrap()
            .append_message(Message::User(UserMessage::new("after")))
            .unwrap_err();
        assert!(lost.to_string().contains("append to"), "{lost}");
        assert!(shared.lock().unwrap().is_detached());
        controls.agent.replace_messages(vec![
            Message::User(UserMessage::new("before")),
            Message::User(UserMessage::new("ok")),
        ]);

        assert!(apply(&controls, AppCommand::Clone).await);
        let saved = shared.lock().unwrap();
        assert!(!saved.is_detached(), "the new file takes the saves");
        assert_ne!(saved.path(), first_path);
        let copied = Session::open(saved.path()).unwrap().build_context().unwrap();
        assert_eq!(copied.messages.len(), 2, "the conversation is in the new file");
        assert!(!first_path.exists(), "the lost file is not written back");
    }

    /// The notice of a read-only session says `/clone` saves it; the copy of its file has nothing of the run.
    #[tokio::test]
    async fn clone_of_a_read_only_session_saves_the_messages_its_file_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        chat_as(&mut first, &["before", "ok"], "anthropic", "claude-test");
        let path = first.path().to_owned();
        drop(first);
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"type\":\"future_kind\",\"payload\":1}\n");
        std::fs::write(&path, &text).unwrap();
        let first = Session::open(&path).unwrap();
        assert!(first.is_read_only());
        let mut messages = first.build_context().unwrap().messages;
        messages.push(Message::User(UserMessage::new("said in this run")));
        let (controls, _ui, _tx, _commands) = session_controls(dir.path(), Some(first));
        controls.agent.replace_messages(messages);

        assert!(apply(&controls, AppCommand::Clone).await);
        let shared = controls.session.clone().unwrap();
        let saved = shared.lock().unwrap();
        assert_ne!(saved.path(), path);
        let copied = Session::open(saved.path()).unwrap().build_context().unwrap();
        assert_eq!(copied.messages.len(), 3, "the run's message is in the new file");
        assert_eq!(controls.agent.messages().len(), 3, "and still in the conversation");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "the read-only file is as it was"
        );
    }

    #[tokio::test]
    async fn clone_and_fork_go_on_in_the_branch_as_new_does() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Session::create(dir.path(), dir.path()).unwrap();
        chat_as(&mut first, &["before", "ok"], "anthropic", "claude-test");
        let first_id = first.id().to_owned();
        let mock = MockAnthropic::start(vec![
            Reply::Text("one".into()),
            Reply::Text("two".into()),
            Reply::Text("three".into()),
        ])
        .await;
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(first));
        mock_agent(&mut controls, mock.base_url(), Some(first_id.clone()));

        assert!(apply(&controls, AppCommand::Clone).await);
        let clone_id = session_moves_from(&controls, &first_id).await;
        assert_ne!(clone_id, first_id, "/clone is a file of its own");
        controls.agent.prompt(UserMessage::new("after clone")).await;
        assert_eq!(
            affinity(&mock)[0],
            clone_id,
            "/clone: the next request carries the clone"
        );
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::ReplaceTranscript(e) if !e.is_empty())),
            "the clone's conversation is shown"
        );
        assert_eq!(
            controls.agent.messages().len(),
            4,
            "the clone's two messages, the new prompt and its answer"
        );

        assert!(apply(&controls, AppCommand::Fork).await);
        let choose = std::iter::from_fn(|| ui.try_recv().ok())
            .find_map(|r| match r {
                UiRequest::Select { reply, .. } => Some(reply),
                _ => None,
            })
            .expect("the fork's message list");
        choose.send(Some(0)).unwrap();
        let fork_id = session_moves_from(&controls, &clone_id).await;
        assert_ne!(fork_id, clone_id, "/fork is a file of its own");
        controls.agent.prompt(UserMessage::new("after fork")).await;
        assert_eq!(affinity(&mock)[1], fork_id, "/fork: the next request carries the fork");
        let sent = drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::PrefillEditor(t) if t == "before")),
            "/fork puts the chosen message back in the editor"
        );
    }

    /// The events the UI was shown, read until one holds `text` and returned in order: a fixed sleep loses that race on
    /// a busy machine, a polled condition does not.
    async fn shown_until(shown: &mut UnboundedReceiver<AgentEvent>, text: &str) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        while !seen.iter().any(|event| event.contains(text)) {
            match shown.try_recv() {
                Ok(event) => seen.push(serde_json::to_string(&event).unwrap()),
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
        seen
    }

    #[tokio::test]
    async fn the_tail_of_an_aborted_answer_stays_in_the_old_session_after_new() {
        let dir = tempfile::tempdir().unwrap();
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        chat(&mut old, &["before", "ok"]);
        let old_path = old.path().to_owned();
        let old_id = old.id().to_owned();
        let mock = MockAnthropic::start(vec![
            Reply::Slow {
                text: "partial answer ".repeat(40),
                chunk_delay: std::time::Duration::from_millis(20),
            },
            Reply::Text("fresh answer".into()),
        ])
        .await;
        let (mut controls, mut ui, _tx, _commands) = session_controls(dir.path(), Some(old));
        mock_agent(&mut controls, mock.base_url(), Some(old_id));
        // The relay as `run` starts it: events are saved to the session in place and shown.
        let (app_tx, mut shown) = unbounded_channel();
        let (sync_tx, sync_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        controls.relay_sync = sync_tx;
        let (relay, usage_rx) = test_relay(&controls, app_tx, dir.path());
        let relaying = tokio::spawn(relay_until_stopped(
            controls.agent.subscribe(),
            relay,
            usage_rx,
            stop_rx,
            sync_rx,
        ));

        controls.agent.start(UserMessage::new("long question"));
        // Wait until the answer streams: a few deltas are out when the user types /new. A fixed sleep is what a busy
        // machine loses, so the shown events are read until the first delta of the answer is among them.
        let mut before = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            shown_until(&mut shown, "partial answer"),
        )
        .await
        .expect("the answer streams to the screen");
        assert!(apply(&controls, AppCommand::NewSession).await);
        // Whatever the aborted run had already queued belongs to the old session too: only what comes after /new counts.
        before.extend(std::iter::from_fn(|| shown.try_recv().ok()).map(|e| serde_json::to_string(&e).unwrap()));
        assert!(
            before.iter().any(|e| e.contains("partial answer")),
            "the aborted answer was shown and saved before /new"
        );

        // The run after /new: its own answer only.
        assert!(apply(&controls, AppCommand::Prompt("next".into())).await);
        controls.agent.wait_idle().await;
        stop_tx.send(()).unwrap();
        relaying.await.unwrap();
        let after: Vec<String> = std::iter::from_fn(|| shown.try_recv().ok())
            .map(|e| serde_json::to_string(&e).unwrap())
            .collect();
        assert!(
            after.iter().all(|e| !e.contains("partial answer")),
            "nothing of the old answer after /new"
        );
        let new_text = std::fs::read_to_string(lock(controls.session.as_ref().unwrap()).path()).unwrap();
        assert!(new_text.contains("fresh answer"), "the new session has its own answer");
        assert!(
            !new_text.contains("partial answer"),
            "the new session file has no tail of the old one"
        );
        let old_text = std::fs::read_to_string(&old_path).unwrap();
        assert!(
            old_text.contains("partial answer"),
            "the old session keeps the aborted answer"
        );
        drain(&mut ui);
    }

    /// A compaction inside a run (`AgentEvent::Compacted`) refreshes the footer from the compacted messages, as
    /// `Controls::compact` does: the run has not ended, so `run_ended` has not run.
    #[test]
    fn a_compaction_inside_a_run_shows_the_compacted_context_before_the_run_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        let (mut relay, _usage_rx) = test_relay(&controls, unbounded_channel().0, dir.path());
        let before = AssistantMessage {
            usage: spidair_types::Usage {
                input: 360_000,
                total_tokens: 360_000,
                ..spidair_types::Usage::default()
            },
            ..AssistantMessage::default()
        };
        relay.relay(AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(before)),
        });
        assert_eq!(controls.state.lock().unwrap().footer.context_used, Some(360_000));
        // The overflow retry replaced the conversation with a summary and a short tail, and the run goes on.
        controls.agent.replace_messages(vec![
            UserMessage::new("summary").into(),
            UserMessage::new("tail").into(),
        ]);
        drain(&mut ui);

        relay.relay(AgentEvent::Compacted);

        let footer = drain(&mut ui)
            .into_iter()
            .filter_map(|r| match r {
                UiRequest::SetFooterData(f) => Some(f),
                _ => None,
            })
            .last()
            .expect("the footer was sent");
        // "summary" and "tail" are 2 and 1 estimated tokens.
        assert_eq!(footer.context_used, Some(3));
    }

    #[test]
    fn the_host_values_reach_the_footer_once_they_change() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        let (mut relay, _usage_rx) = test_relay(&controls, unbounded_channel().0, dir.path());
        drain(&mut ui);
        // Nothing has changed: no footer is sent.
        relay.feed();
        assert!(drain(&mut ui).is_empty());
        relay.set_usage(Some("Anthropic 5h window 82%".into()));
        let sent = drain(&mut ui);
        let [UiRequest::SetFooterData(data)] = sent.as_slice() else {
            panic!("the usage text is not shown: {sent:?}")
        };
        assert_eq!(data.usage.as_deref(), Some("Anthropic 5h window 82%"));
        relay.set_usage(Some("Anthropic 5h window 82%".into()));
        assert!(drain(&mut ui).is_empty(), "the same text changes nothing");
        // A subagent run goes live: the next tick shows the count, once.
        relay
            .runs
            .add(None, "worker", "task", 1, dir.path().to_path_buf(), None, None, false)
            .unwrap();
        relay.feed();
        let sent = drain(&mut ui);
        let [UiRequest::SetFooterData(data)] = sent.as_slice() else {
            panic!("the swarm count is not shown: {sent:?}")
        };
        assert_eq!(data.swarm, 1);
        relay.feed();
        assert!(drain(&mut ui).is_empty(), "the same count changes nothing");
    }

    /// The notice of a lost session lasts until a key is pressed; the footer says it for as long as it is true.
    #[test]
    fn the_footer_says_so_for_as_long_as_the_session_is_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut session = Session::create_at(&path, dir.path()).unwrap();
        session.append_message(UserMessage::new("one").into()).unwrap();
        let (mut controls, mut ui) = controls(idle_agent(Model::default()), Vec::new());
        controls.session = Some(Arc::new(Mutex::new(session)));
        let (mut relay, _usage_rx) = test_relay(&controls, unbounded_channel().0, dir.path());
        relay.feed();
        assert!(drain(&mut ui).is_empty(), "a saved session changes nothing");

        std::fs::remove_file(&path).unwrap();
        relay.relay(AgentEvent::MessageEnd {
            message: Box::new(UserMessage::new("two").into()),
        });
        let said = drain(&mut ui)
            .into_iter()
            .any(|r| matches!(r, UiRequest::Notify { text, level: Level::Error } if text.contains("/clone")));
        assert!(said, "the notice names the way out");
        for _ in 0..3 {
            relay.feed();
            assert!(lock_state(&controls.state).footer.not_saved);
        }
        let sent = drain(&mut ui);
        let [UiRequest::SetFooterData(data)] = sent.as_slice() else {
            panic!("the footer is sent once: {sent:?}")
        };
        assert!(data.not_saved);

        let fresh = Session::create_at(&dir.path().join("fresh.jsonl"), dir.path()).unwrap();
        *lock(controls.session.as_ref().unwrap()) = fresh;
        relay.feed();
        assert!(
            !lock_state(&controls.state).footer.not_saved,
            "another session is saved"
        );
    }

    #[test]
    fn the_footer_names_the_current_provider_then_those_of_live_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (controls, _ui) = controls(idle_agent(model("anthropic", "claude", false)), Vec::new());
        let (relay, _usage_rx) = test_relay(&controls, unbounded_channel().0, dir.path());
        let run = |model: Option<&str>| {
            let node = relay
                .runs
                .add(
                    None,
                    "worker",
                    "task",
                    1,
                    dir.path().into(),
                    model.map(str::to_owned),
                    None,
                    false,
                )
                .unwrap();
            // Distinct start times keep the runs' order (the footer's) deterministic.
            std::thread::sleep(std::time::Duration::from_millis(2));
            node
        };
        assert_eq!(relay.usage_providers(), ["anthropic"], "the current model's provider");
        // A live run on another provider adds exactly one entry, whatever its model of that provider.
        let go = run(Some("opencode-go/deepseek-v4.1-flash"));
        let twin = run(Some("opencode-go/some-other"));
        // A run with no model of its own inherits this process's model: it adds nothing.
        let inherited = run(None);
        assert_eq!(relay.usage_providers(), ["anthropic", "opencode-go"]);
        // The footer text keeps that order and drops a provider that is not in use.
        let results = [
            usage("anthropic", "Anthropic", 100),
            usage("opencode-go", "OpenCode Go", 2),
            usage("unused", "Unused", 50),
        ];
        assert_eq!(
            spidair_usage::footer_text(&results, &relay.usage_providers()).as_deref(),
            Some("Anthropic 5h window 100% · OpenCode Go 5h window 2%")
        );
        // Two more providers are cut at three in total.
        run(Some("p2/m"));
        run(Some("p3/m"));
        run(Some("p4/m"));
        assert_eq!(relay.usage_providers(), ["anthropic", "opencode-go", "p2"]);
        // A finished run no longer counts; the inheriting one never did.
        for id in [&go.id, &twin.id] {
            relay.runs.set_status(id, spidair_subagents::RunStatus::Done).unwrap();
        }
        assert_eq!(relay.usage_providers(), ["anthropic", "p2", "p3"]);
        relay
            .runs
            .set_status(&inherited.id, spidair_subagents::RunStatus::Done)
            .unwrap();
        assert_eq!(
            spidair_usage::footer_text(&results, &relay.usage_providers()).as_deref(),
            Some("Anthropic 5h window 100%"),
            "no entry for a provider no run uses"
        );
    }

    /// A usage result with one window at `pct`.
    fn usage(id: &str, label: &str, pct: u8) -> spidair_usage::ProviderUsage {
        spidair_usage::ProviderUsage {
            id: id.to_owned(),
            label: label.to_owned(),
            status: spidair_usage::Status::Ok,
            windows: vec![spidair_usage::UsageWindow {
                label: "5h window".to_owned(),
                utilization_pct: pct,
                resets_at: None,
                detail: None,
            }],
            balance: None,
            note: None,
            error: None,
            cached_at_ms: None,
        }
    }

    /// An extension that panics on every session start.
    struct Panics;

    impl Extension for Panics {
        fn name(&self) -> &'static str {
            "panics"
        }

        fn handles(&self, name: EventName) -> bool {
            name == EventName::SessionStart
        }

        fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            panic!("boom")
        }
    }

    /// An extension that sets one status entry on session start.
    struct Status;

    impl Extension for Status {
        fn name(&self) -> &'static str {
            "status"
        }

        fn handles(&self, name: EventName) -> bool {
            name == EventName::SessionStart
        }

        fn on_event(&mut self, _event: &HostEvent, cx: &mut Cx<'_>) -> Value {
            cx.effects.push(Effect::SetStatus {
                key: "build".into(),
                text: Some("ok".into()),
            });
            json!({})
        }
    }

    /// Refuses nothing: the TUI's command guard in these tests.
    struct PassAll;

    impl ToolHook for PassAll {
        fn before(&self, _tool: &str, _args: &Value) -> std::result::Result<(), String> {
            Ok(())
        }

        fn after(&self, _tool: &str, out: spidair_types::ToolOutput) -> spidair_types::ToolOutput {
            out
        }
    }

    /// The default-on extensions switched off, so only `extra` is hosted. The screen is `ui`.
    fn host_with(extra: Box<dyn Extension>, ui: UnboundedSender<UiRequest>) -> Ext {
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        let host = Arc::new(ExtHost::for_tui(Arc::new(PassAll), &all, vec![extra]));
        Ext {
            host,
            ui,
            session: None,
            statuses: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// The extensions of a test screen: the default-on ones switched off, none extra.
    fn test_ext(ui: &UnboundedSender<UiRequest>) -> Ext {
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        Ext {
            host: Arc::new(ExtHost::for_tui(Arc::new(PassAll), &all, Vec::new())),
            ui: ui.clone(),
            session: None,
            statuses: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// The controls with the builtin away extension hosted and away mode off: what a restarted engine starts with.
    fn away_hosted(agent: Agent) -> (Controls, UnboundedReceiver<UiRequest>) {
        let (mut controls, requests) = controls(agent, Vec::new());
        let others: Vec<String> = ext_builtin::DEFAULT_ON
            .iter()
            .filter(|name| **name != "away")
            .map(|name| (*name).to_owned())
            .collect();
        controls.ext = Ext {
            host: Arc::new(ExtHost::for_tui(Arc::new(PassAll), &others, Vec::new())),
            ui: controls.ui.clone(),
            session: None,
            statuses: Arc::new(Mutex::new(BTreeMap::new())),
        };
        (controls, requests)
    }

    /// Controls over `agent` with away mode on: the builtin extension, switched on by `/afk` as the operator would.
    fn away_controls(agent: Agent) -> (Controls, UnboundedReceiver<UiRequest>) {
        let (controls, requests) = away_hosted(agent);
        controls.ext.command(&controls.agent, "afk", "");
        (controls, requests)
    }

    /// How many "Away mode off" notices reached the screen (the TUI prefixes an extension's notice with its name).
    fn away_off_notices(ui: &mut UnboundedReceiver<UiRequest>) -> usize {
        let mut count = 0;
        while let Ok(request) = ui.try_recv() {
            if matches!(&request, UiRequest::Notify { text, .. } if text.contains("Away mode off")) {
                count += 1;
            }
        }
        count
    }

    #[tokio::test]
    async fn an_operator_prompt_ends_away_mode_once() {
        let agent = Agent::new(AgentConfig::new(Arc::new(answering_provider()), Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        tx.send(AppCommand::Prompt("back".into())).unwrap();
        // The second prompt lands while the first run is active: a follow-up, and no second report.
        tx.send(AppCommand::Prompt("again".into())).unwrap();
        drop(tx);
        apply_commands(controls, rx).await;
        agent.wait_idle().await;
        assert_eq!(away_off_notices(&mut ui), 1);
    }

    #[tokio::test]
    async fn a_steer_or_follow_up_ends_away_mode_once_and_the_report_reaches_the_agent() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Continuation("first".into())).unwrap();
        // The run is going: its first request has the prompt (the report is not due yet: the operator is still away).
        assert_eq!(next_request(&mut requests).await[0], "first");
        // Typed while the run is active: a steer, then a follow-up that waits in the queue.
        tx.send(AppCommand::Steer("steer".into())).unwrap();
        tx.send(AppCommand::FollowUp("later".into())).unwrap();
        gate.add_permits(1);
        // The report is a hidden notice of the next request, queued behind the steer (the rules of `/afk` are there too).
        let texts = next_request(&mut requests).await;
        let n = texts.len();
        assert_eq!(texts[n - 2], "steer", "{texts:?}");
        assert!(texts[n - 1].starts_with("Away mode off"), "{texts:?}");
        drop(tx);
        command_loop.await.unwrap();
        // The queued follow-up is delivered in a later run: its delivery does not report again.
        gate.add_permits(10);
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");
        assert_eq!(away_off_notices(&mut ui), 1);
    }

    /// After a restart that carried away mode over, an operator's message ends away mode, and the agent is told so: the
    /// report is in the request that carries the message (the first request of the new engine's run).
    #[tokio::test]
    async fn after_a_restart_a_typed_message_ends_away_mode_and_the_agent_is_told() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (old, _old_ui) = away_controls(agent.clone());
        let carried = old.ext.host.carried_state();
        let (controls, mut ui) = away_controls(agent.clone());
        controls.ext.restore_state(&agent, &carried);
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Prompt("back".into())).unwrap();
        let texts = next_request(&mut requests).await;
        gate.add_permits(10);
        drop(tx);
        command_loop.await.unwrap();
        assert_eq!(away_off_notices(&mut ui), 1);
        assert!(
            texts.iter().any(|t| t.starts_with("Away mode off")),
            "the agent was not told: {texts:?}"
        );
    }

    /// The restart's continuation run is still going when the operator's message arrives: the message is a steer.
    #[tokio::test]
    async fn after_a_restart_a_steer_during_the_continuation_ends_away_mode_and_the_agent_is_told() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (old, _old_ui) = away_controls(agent.clone());
        let carried = old.ext.host.carried_state();
        let (controls, mut ui) = away_controls(agent.clone());
        controls.ext.restore_state(&agent, &carried);
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Continuation("the engine restarted".into()))
            .unwrap();
        assert_eq!(next_request(&mut requests).await[0], "the engine restarted");
        tx.send(AppCommand::Steer("back".into())).unwrap();
        gate.add_permits(1);
        let texts = next_request(&mut requests).await;
        gate.add_permits(10);
        drop(tx);
        command_loop.await.unwrap();
        assert_eq!(away_off_notices(&mut ui), 1);
        assert!(
            texts.iter().any(|t| t.starts_with("Away mode off")),
            "the agent was not told: {texts:?}"
        );
    }

    /// Alt+Up while the run is active takes the queued steer back into the editor, and the report stays with the agent:
    /// the report is no queued message, so it is in the next request.
    #[tokio::test]
    async fn alt_up_after_away_ends_leaves_the_report_for_the_agent() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Continuation("the run goes on".into())).unwrap();
        assert_eq!(next_request(&mut requests).await[0], "the run goes on");
        // The operator comes back while the run is active: the steer waits in the queue, and the report with it.
        tx.send(AppCommand::Steer("back".into())).unwrap();
        tx.send(AppCommand::Dequeue).unwrap();
        gate.add_permits(1);
        // Nothing is queued any more, so the run ends after its answer: the report waits in the agent, and no request is
        // sent for it on its own (a hidden notice starts no turn).
        tokio::time::timeout(std::time::Duration::from_secs(5), agent.wait_idle())
            .await
            .expect("the run did not end");
        tx.send(AppCommand::Prompt("next".into())).unwrap();
        let texts = next_request(&mut requests).await;
        gate.add_permits(10);
        drop(tx);
        command_loop.await.unwrap();
        let shown: Vec<UiRequest> = std::iter::from_fn(|| ui.try_recv().ok()).collect();
        let restored: Vec<String> = shown
            .iter()
            .filter_map(|request| match request {
                UiRequest::Dequeued(texts) => Some(texts.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        let away_off = shown
            .iter()
            .filter(|request| matches!(request, UiRequest::Notify { text, .. } if text.contains("Away mode off")))
            .count();
        assert_eq!(restored, vec!["back".to_string()], "Alt+Up takes the steer back");
        assert_eq!(away_off, 1, "the report notice is shown once");
        let report_at = texts.iter().position(|t| t.starts_with("Away mode off"));
        assert!(report_at.is_some(), "Alt+Up took the report back: {texts:?}");
    }

    /// The report that was still waiting when the engine restarted reaches the new engine's agent once: at its session
    /// start, before the operator's next prompt, and not again after it.
    #[tokio::test]
    async fn a_report_pending_across_a_restart_reaches_the_new_agent_once() {
        // The old engine: away is on, a run is active, and the operator's message ends away mode while it runs.
        let old_gate = Arc::new(Semaphore::new(0));
        let (old_started, _old_requests) = unbounded_channel();
        let old_agent = Agent::new(AgentConfig::new(
            Arc::new(Gated {
                gate: old_gate.clone(),
                started: old_started,
            }),
            Model::default(),
        ));
        let (old, _old_ui) = away_controls(old_agent.clone());
        old_agent.start(UserMessage::new("the run"));
        old.ext.emit(
            &old_agent,
            EventName::Input,
            json!({"text": "back", "source": "interactive"}),
        );
        let carried = old.ext.host.carried_state();
        old_gate.add_permits(10);
        old_agent.wait_idle().await;

        // The new engine: the carried state is restored, the session starts, and then the operator prompts.
        let new_gate = Arc::new(Semaphore::new(10));
        let (new_started, mut requests) = unbounded_channel();
        let new_agent = Agent::new(AgentConfig::new(
            Arc::new(Gated {
                gate: new_gate,
                started: new_started,
            }),
            Model::default(),
        ));
        let (new, _new_ui) = away_hosted(new_agent.clone());
        new.ext.restore_state(&new_agent, &carried);
        new.ext.emit(&new_agent, EventName::SessionStart, json!({}));
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(new, rx));
        tx.send(AppCommand::Prompt("next".into())).unwrap();
        let texts = next_request(&mut requests).await;
        drop(tx);
        command_loop.await.unwrap();
        new_agent.wait_idle().await;
        let reports = texts.iter().filter(|t| t.starts_with("Away mode off")).count();
        assert_eq!(reports, 1, "the report is sent once: {texts:?}");
        assert_eq!(texts.last().map(String::as_str), Some("next"), "{texts:?}");
    }

    /// A gh-bridge notice typed into the pane while away mode is on: it reaches the agent as the message it is, and it
    /// ends nothing (no away-off report, away stays on for the next typed message).
    #[tokio::test]
    async fn a_gh_bridge_notice_does_not_end_away_mode() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Prompt(
            "[gh-bridge] 2 new on GitHub y0c0ms/spidair-private".into(),
        ))
        .unwrap();
        let texts = next_request(&mut requests).await;
        gate.add_permits(10);
        drop(tx);
        command_loop.await.unwrap();
        assert_eq!(away_off_notices(&mut ui), 0, "a notice ended away mode");
        assert!(
            texts
                .iter()
                .any(|t| t == "[gh-bridge] 2 new on GitHub y0c0ms/spidair-private"),
            "the agent gets the notice: {texts:?}"
        );
    }

    /// An agent-bridge notice typed while the agent runs (a steer): the same rule as a prompt.
    #[tokio::test]
    async fn an_agent_bridge_notice_steered_into_a_run_does_not_end_away_mode() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::Continuation("the run goes on".into())).unwrap();
        assert_eq!(next_request(&mut requests).await[0], "the run goes on");
        tx.send(AppCommand::Steer("[agent-bridge] 1 new from the work PC".into()))
            .unwrap();
        gate.add_permits(1);
        let texts = next_request(&mut requests).await;
        gate.add_permits(10);
        drop(tx);
        command_loop.await.unwrap();
        assert_eq!(away_off_notices(&mut ui), 0, "a notice ended away mode");
        assert!(
            texts.iter().any(|t| t == "[agent-bridge] 1 new from the work PC"),
            "{texts:?}"
        );
    }

    /// A typed message still ends away mode, and a bridge notice that follows it finds away mode off, not on.
    #[tokio::test]
    async fn the_operator_still_ends_away_mode_and_a_later_notice_changes_nothing() {
        let agent = Agent::new(AgentConfig::new(Arc::new(answering_provider()), Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        tx.send(AppCommand::Prompt("back".into())).unwrap();
        tx.send(AppCommand::Prompt("[gh-bridge] 1 new on GitHub".into()))
            .unwrap();
        drop(tx);
        apply_commands(controls, rx).await;
        agent.wait_idle().await;
        assert_eq!(away_off_notices(&mut ui), 1);
    }

    /// A job result or a subagent result is delivered to the agent by the agent itself, not typed: it raises no `input`
    /// event, so it ends no away mode.
    #[tokio::test]
    async fn a_job_or_child_result_does_not_end_away_mode() {
        let agent = Agent::new(AgentConfig::new(Arc::new(answering_provider()), Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        // The relay as `run` starts it: it hands the run's events to the extensions.
        let dir = tempfile::tempdir().unwrap();
        let (relay, usage_rx) = test_relay(&controls, unbounded_channel().0, dir.path());
        let (stop_tx, stop_rx) = oneshot::channel();
        let (_sync_tx, sync_rx) = unbounded_channel();
        let relaying = tokio::spawn(relay_until_stopped(
            agent.subscribe(),
            relay,
            usage_rx,
            stop_rx,
            sync_rx,
        ));
        agent.start(UserMessage::new("[job] build finished (job-1)"));
        agent.wait_idle().await;
        stop_tx.send(()).unwrap();
        relaying.await.unwrap();
        controls
            .ext
            .emit(&agent, EventName::AgentSettled, json!({"aborted": false}));
        assert_eq!(away_off_notices(&mut ui), 0);
    }

    #[tokio::test]
    async fn the_restart_continuation_does_not_end_away_mode() {
        // The provider never answers: away mode would nudge after every settled run, so only the notices are read.
        let agent = Agent::new(AgentConfig::new(Arc::new(idle_provider()), Model::default()));
        let (controls, mut ui) = away_controls(agent.clone());
        let (tx, rx) = unbounded_channel();
        tx.send(AppCommand::Continuation("the engine restarted".into()))
            .unwrap();
        drop(tx);
        apply_commands(controls, rx).await;
        assert_eq!(away_off_notices(&mut ui), 0);
    }

    /// Notes who each `input` event is from.
    struct Heard(Arc<Mutex<Vec<String>>>);

    impl Extension for Heard {
        fn name(&self) -> &'static str {
            "heard"
        }

        fn handles(&self, name: EventName) -> bool {
            name == EventName::Input
        }

        fn on_event(&mut self, event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            let what = event.payload.get("source").and_then(Value::as_str).unwrap_or("nobody");
            self.0.lock().unwrap().push(what.to_owned());
            Value::Null
        }
    }

    #[tokio::test]
    async fn the_extensions_hear_who_a_message_is_from() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = Arc::new(Gated {
            gate: gate.clone(),
            started,
        });
        let agent = Agent::new(AgentConfig::new(provider, Model::default()));
        let (mut controls, _ui) = controls(agent.clone(), Vec::new());
        let heard = Arc::new(Mutex::new(Vec::new()));
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        controls.ext.host = Arc::new(ExtHost::for_tui(
            Arc::new(PassAll),
            &all,
            vec![Box::new(Heard(Arc::clone(&heard)))],
        ));
        let (tx, rx) = unbounded_channel();
        let command_loop = tokio::spawn(apply_commands(controls, rx));
        tx.send(AppCommand::FromProgram("an alarm".into())).unwrap();
        next_request(&mut requests).await;
        tx.send(AppCommand::FromProgram("another in the run".into())).unwrap();
        tx.send(AppCommand::Steer("typed in the run".into())).unwrap();
        drop(tx);
        command_loop.await.unwrap();
        assert_eq!(*heard.lock().unwrap(), ["program", "program", "interactive"]);
        gate.add_permits(10);
        agent.wait_idle().await;
    }

    /// The next question the screen is asked: its title and where the answer goes.
    async fn question(ui: &mut UnboundedReceiver<UiRequest>) -> (String, oneshot::Sender<Option<usize>>) {
        loop {
            if let UiRequest::Select { title, reply, .. } = ui.recv().await.expect("a question") {
                return (title, reply);
            }
        }
    }

    /// A restart into another build re-writes the cached prompt with the message it goes on with. Nobody was asked: only a
    /// typed prompt was put to the operator.
    #[tokio::test]
    async fn a_run_the_engine_starts_after_a_restart_asks_before_it_rewrites_the_prompt() {
        let model = Model {
            provider: "anthropic".into(),
            id: "claude-haiku-5-5".into(),
            api: "anthropic-messages".into(),
            compat: Some(json!({"supportsMidConvoEffort": true})),
            ..Model::default()
        };
        let answer = AssistantMessage {
            provider: model.provider.clone(),
            model: model.id.clone(),
            timestamp: 10,
            usage: spidair_types::Usage {
                cache_read: 50_000,
                ..spidair_types::Usage::default()
            },
            request_settings: Some("mid-convo-effort-1/0000000000000000".into()),
            ..AssistantMessage::default()
        };
        for (choice, sent) in [(Some(0), 1), (Some(2), 0), (None, 0)] {
            let gate = Arc::new(Semaphore::new(10));
            let (started, mut requests) = unbounded_channel();
            let agent = Agent::new(AgentConfig::new(Arc::new(Gated { gate, started }), model.clone()));
            agent.replace_messages(vec![UserMessage::new("hi").into(), Message::Assistant(answer.clone())]);
            let (controls, mut ui) = controls(agent.clone(), Vec::new());
            let (tx, rx) = unbounded_channel();
            let command_loop = tokio::spawn(apply_commands(controls, rx));
            tx.send(AppCommand::Continuation("the engine restarted".into()))
                .unwrap();
            let (title, reply) = question(&mut ui).await;
            assert!(
                title.contains("reads the conversation again, about 50,000 tokens"),
                "{title}"
            );
            assert!(requests.try_recv().is_err(), "nothing is sent before the answer");
            reply.send(choice).unwrap();
            drop(tx);
            command_loop.await.unwrap();
            agent.wait_idle().await;
            assert_eq!(
                std::iter::from_fn(|| requests.try_recv().ok()).count(),
                sent,
                "{choice:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_quarantine_notice_reaches_the_screen_once() {
        let (ui, mut screen) = unbounded_channel();
        let ext = host_with(Box::new(Panics), ui);
        let agent = Agent::new(AgentConfig::new(Arc::new(idle_provider()), Model::default()));
        for _ in 0..spidair_ext::registry::QUARANTINE_AFTER {
            ext.emit(&agent, EventName::SessionStart, json!({}));
        }
        let notices = |requests: Vec<UiRequest>| -> Vec<String> {
            requests
                .into_iter()
                .filter_map(|r| match r {
                    UiRequest::Notify { text, .. } if text.contains("quarantined") => Some(text),
                    _ => None,
                })
                .collect()
        };
        let shown = notices(drain(&mut screen));
        assert_eq!(shown.len(), 1, "one notice at the third panic: {shown:?}");
        assert!(shown[0].contains("panics") && shown[0].contains("boom"), "{shown:?}");
        ext.emit(&agent, EventName::SessionStart, json!({}));
        assert!(notices(drain(&mut screen)).is_empty(), "the notice is shown once");
    }

    #[tokio::test]
    async fn an_extension_status_reaches_the_footers_status_line() {
        let (ui, mut screen) = unbounded_channel();
        let ext = host_with(Box::new(Status), ui);
        let agent = Agent::new(AgentConfig::new(Arc::new(idle_provider()), Model::default()));
        ext.emit(&agent, EventName::SessionStart, json!({}));
        let statuses: Vec<(String, Option<String>)> = drain(&mut screen)
            .into_iter()
            .filter_map(|r| match r {
                UiRequest::SetStatus { key, text } => Some((key, text)),
                _ => None,
            })
            .collect();
        assert_eq!(statuses, [("build".to_owned(), Some("ok".to_owned()))]);
    }

    /// A host that records every move back it is told about (`Host::rewind_cache`).
    struct RecordingHost(Arc<Mutex<Vec<Vec<Message>>>>);

    impl Host for RecordingHost {
        fn available_models(&self) -> Vec<Model> {
            Vec::new()
        }

        fn provider_for(&self, _model: &Model) -> std::result::Result<Arc<dyn Provider>, String> {
            Err("no provider in the recording host".into())
        }

        fn rewind_cache(&self, kept: &[Message]) {
            self.0.lock().unwrap().push(kept.to_vec());
        }
    }

    #[test]
    fn remember_cache_prefix_tells_the_host_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let (mut controls, _ui, _tx, _commands) = session_controls(dir.path(), None);
        let rewinds = Arc::new(Mutex::new(Vec::new()));
        controls.host = Arc::new(RecordingHost(Arc::clone(&rewinds)));
        controls.remember_cache_prefix();
        assert_eq!(&*rewinds.lock().unwrap(), &[controls.agent.messages()]);
    }

    #[test]
    fn a_dropped_prompt_tells_the_host_the_kept_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let (mut controls, _ui, _tx, _commands) = session_controls(dir.path(), None);
        let rewinds = Arc::new(Mutex::new(Vec::new()));
        controls.host = Arc::new(RecordingHost(Arc::clone(&rewinds)));
        let (app_tx, _app_rx) = unbounded_channel::<AgentEvent>();
        let (mut relay, _usage_rx) = test_relay(&controls, app_tx, dir.path());
        relay.relay(AgentEvent::SessionDrop { first: 0 });
        assert_eq!(&*rewinds.lock().unwrap(), &[controls.agent.messages()]);
    }

    /// A host whose models are all served by the mock server.
    struct MockHost(Vec<Model>);

    impl Host for MockHost {
        fn available_models(&self) -> Vec<Model> {
            self.0.clone()
        }

        fn provider_for(&self, model: &Model) -> std::result::Result<Arc<dyn Provider>, String> {
            let auth = spidair_provider::Auth::ApiKey(spidair_types::Secret("test-key".into()));
            spidair_provider::provider_for(model, auth).map_err(|e| e.to_string())
        }
    }

    /// A workspace of one file, and controls on the mock whose prompts brief that workspace.
    fn briefing(dir: &Path, workspace: &Path, replies: usize, session: Option<Session>) -> (Controls, MockAnthropic) {
        std::fs::write(workspace.join("main.rs"), "fn main() {}").unwrap();
        let script = (0..replies).map(|i| Reply::Text(format!("answer {i}"))).collect();
        let mock =
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(MockAnthropic::start(script)));
        let id = session.as_ref().map(|s| s.id().to_owned());
        let (mut controls, _ui, _tx, _commands) = session_controls(dir, session);
        mock_agent(&mut controls, mock.base_url(), id);
        let other = Model {
            id: "claude-other".into(),
            ..mock_model(mock.base_url())
        };
        controls.host = Arc::new(MockHost(vec![mock_model(mock.base_url()), other]));
        controls.prompts = Arc::new(Mutex::new(Prompts {
            brief_root: Some(workspace.to_path_buf()),
            ..Prompts::default()
        }));
        // The UI receiver is dropped: notices go nowhere, which these tests do not need.
        (controls, mock)
    }

    /// Sends `text` as a prompt and waits for the answer.
    async fn ask(controls: &Controls, command: fn(String) -> AppCommand, text: &str) {
        assert!(apply(controls, command(text.into())).await);
        controls.agent.wait_idle().await;
    }

    /// How many user messages of the conversation in place carry a workspace block.
    fn briefs(controls: &Controls) -> usize {
        controls.agent.messages().iter().filter(|m| has_brief(m)).count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn brief_goes_on_the_first_of_three_prompts_only() {
        let (dir, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (controls, _mock) = briefing(dir.path(), workspace.path(), 3, None);
        for text in ["one", "two", "three"] {
            ask(&controls, AppCommand::Prompt, text).await;
        }
        let texts = user_texts(&controls.agent.messages());
        assert_eq!(texts.len(), 3);
        assert!(texts[0].starts_with("one\n\n<workspace>"), "{}", texts[0]);
        assert_eq!((texts[1].as_str(), texts[2].as_str()), ("two", "three"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn follow_up_and_model_change_do_not_add_a_second_brief() {
        let (dir, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (controls, mock) = briefing(dir.path(), workspace.path(), 4, None);
        ask(&controls, AppCommand::Prompt, "one").await;
        ask(&controls, AppCommand::FollowUp, "two").await;
        let (provider, model_id) = ("anthropic".to_owned(), "claude-other".to_owned());
        assert!(apply(&controls, AppCommand::SetModel { provider, model_id }).await);
        mock.expect_bust("model switch");
        ask(&controls, AppCommand::Prompt, "three").await;
        assert!(apply(&controls, AppCommand::Steer("four".into())).await);
        assert_eq!(briefs(&controls), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn new_session_gets_the_brief_once_again() {
        let (dir, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let first = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _mock) = briefing(dir.path(), workspace.path(), 4, Some(first));
        ask(&controls, AppCommand::Prompt, "one").await;
        assert!(apply(&controls, AppCommand::NewSession).await);
        ask(&controls, AppCommand::Prompt, "two").await;
        ask(&controls, AppCommand::Prompt, "three").await;
        let texts = user_texts(&controls.agent.messages());
        assert_eq!(texts.len(), 2, "/new cleared the first conversation");
        assert!(texts[0].starts_with("two\n\n<workspace>"), "{}", texts[0]);
        assert_eq!(texts[1], "three");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resumed_session_with_a_brief_gets_no_second_one() {
        let (dir, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut old = Session::create(dir.path(), dir.path()).unwrap();
        chat_as(
            &mut old,
            &["earlier\n\n<workspace>\nmain.rs\n</workspace>", "ok"],
            "anthropic",
            "claude-test",
        );
        let old_id = old.id().to_owned();
        let current = Session::create(dir.path(), dir.path()).unwrap();
        let (controls, _mock) = briefing(dir.path(), workspace.path(), 3, Some(current));
        // Mid-session resume: the history decides.
        assert!(apply(&controls, AppCommand::Resume(old_id)).await);
        ask(&controls, AppCommand::Prompt, "after resume").await;
        assert_eq!(briefs(&controls), 1, "only the one the session already had");
        // A session whose history has no brief gets one.
        assert!(apply(&controls, AppCommand::NewSession).await);
        ask(&controls, AppCommand::Prompt, "fresh").await;
        assert_eq!(briefs(&controls), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_process_started_on_a_briefed_session_adds_no_second_brief() {
        let (dir, workspace) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (controls, _mock) = briefing(dir.path(), workspace.path(), 2, None);
        controls.agent.replace_messages(vec![Message::User(UserMessage::new(
            "old\n\n<workspace>\nx\n</workspace>",
        ))]);
        ask(&controls, AppCommand::Prompt, "again").await;
        assert_eq!(briefs(&controls), 1);
    }

    /// The two halves of the operator's rule against one catalogue and one fixture: the models the `subagent` tool
    /// accepts are exactly the ones `/model --subagent` offers, and the panel's "N hidden" is the rest. Both sides read
    /// [`spidair_types::subagent_may_run`] now; this is the test that says so from the outside, through the panel's own
    /// list and the tool's own acceptance.
    #[test]
    fn the_subagent_tool_accepts_exactly_the_models_the_panel_offers() {
        /// The `provider/id` keys of `models`, sorted, for comparing the two sets.
        fn keys(models: &[&Model]) -> Vec<String> {
            let mut keys: Vec<String> = models.iter().map(|m| m.full_id()).collect();
            keys.sort();
            keys
        }

        let dir = tempfile::tempdir().unwrap();
        // Three models: one whose metadata says nothing (capable), one refused on its own entry, one made incapable by
        // the operator's override — the flag the panel's Ctrl+D writes.
        std::fs::write(
            dir.path().join(spidair_config::MODELS_JSON),
            r#"{"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://127.0.0.1:1", "apiKey": "k",
                 "models": [{"id": "plain", "name": "Plain"}, {"id": "off", "name": "Off", "subagent": false},
                            {"id": "on", "name": "On", "subagent": true}],
                 "modelOverrides": {"plain": {"subagent": true}}}}}"#,
        )
        .unwrap();
        let env = Env::fixed([(spidair_config::MODELS_DEV_URL, "off")]);
        let config = Config::load(AgentDir::new(dir.path()), env).unwrap();
        let models: Vec<Model> = config.available().into_iter().cloned().collect();
        assert_eq!(models.len(), 3, "the fixture's three models are all signed in");
        // The operator's override is applied by the registry: `acme/plain` (whose entry says nothing) is turned on,
        // and the two explicit entries keep what they say.
        let flags: Vec<(String, Option<bool>)> = models.iter().map(|m| (m.full_id(), m.subagent)).collect();
        assert_eq!(
            flags,
            [
                ("acme/plain".to_owned(), Some(true)),
                ("acme/off".to_owned(), Some(false)),
                ("acme/on".to_owned(), Some(true)),
            ]
        );

        let data = CommandData {
            models: models.iter().map(model_info).collect(),
            current_model: Some(model_info(&models[0])),
            ..CommandData::default()
        };
        let panel = ModelPanel::subagent(&data, "");
        let offered: Vec<String> = {
            let mut keys: Vec<String> = panel
                .listed()
                .iter()
                .map(|m| format!("{}/{}", m.provider, m.id))
                .collect();
            keys.sort();
            keys
        };
        let accepted = keys(&spidair_subagents::tool::allowed_models(&models, None));
        assert_eq!(accepted, ["acme/on", "acme/plain"], "two of the three are capable here");
        assert_eq!(offered, accepted, "the panel offers what the tool accepts");
        assert_eq!(
            panel.filter_count().as_deref(),
            Some("2 matches · 1 hidden (not subagent-capable)"),
            "and counts the rest"
        );
        assert_eq!(panel.hidden(), 1);

        // An agent's `subagentModels:` narrows both sides the same way, including the empty list (no model at all).
        for (list, expected) in [
            (vec!["acme/on".to_owned()], vec!["acme/on".to_owned()]),
            (vec!["acme/plain".to_owned()], vec!["acme/plain".to_owned()]),
            (vec!["acme/off".to_owned()], Vec::<String>::new()),
            (Vec::new(), Vec::<String>::new()),
        ] {
            let agent = AgentDef {
                name: "picky".into(),
                subagent_models: Some(list.clone()),
                ..AgentDef::default()
            };
            let narrowed = ModelPanel::subagent(&data, "").with_allowed(Some(list.clone()));
            let mut narrow_offered: Vec<String> = narrowed
                .listed()
                .iter()
                .map(|m| format!("{}/{}", m.provider, m.id))
                .collect();
            narrow_offered.sort();
            let narrow_accepted = keys(&spidair_subagents::tool::allowed_models(&models, Some(&agent)));
            assert_eq!(narrow_offered, narrow_accepted, "agent list {list:?}");
            assert_eq!(narrow_accepted, expected, "agent list {list:?}");
        }
    }

    /// Keeps a job's completer alive until the job is cancelled: its result sender must stay open for the job to run.
    async fn hold_until_cancelled(done: spidair_types::JobCompleter) {
        done.cancel.cancelled().await;
    }

    /// A tool that starts a background job: the job is never finished here, it runs until it is cancelled.
    struct StartsJob;

    impl Tool for StartsJob {
        fn definition(&self) -> spidair_types::ToolDef {
            spidair_types::ToolDef {
                name: "start_job".into(),
                description: "Starts a background job.".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            }
        }

        fn execute(
            &self,
            _id: String,
            _args: Value,
            _ctx: spidair_types::ToolContext,
        ) -> BoxFuture<'_, Result<spidair_types::ToolOutcome>> {
            Box::pin(async move {
                let (job, done) = spidair_types::Job::new("sleeping");
                tokio::spawn(hold_until_cancelled(done));
                Ok(spidair_types::ToolOutcome::Pending(job))
            })
        }
    }

    /// Asks for `start_job` in its first request and answers "ok" in the rest; each request's messages go to `requests`.
    struct JobThenAnswer {
        requests: UnboundedSender<Vec<Message>>,
        asked: AtomicBool,
    }

    impl Provider for JobThenAnswer {
        fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            self.requests.send(req.messages).ok();
            let first = !self.asked.swap(true, Ordering::SeqCst);
            let message = if first {
                AssistantMessage {
                    content: vec![ContentBlock::ToolCall(spidair_types::ToolCall::new(
                        "c1",
                        "start_job",
                        json!({}),
                    ))],
                    ..AssistantMessage::default()
                }
            } else {
                AssistantMessage {
                    content: vec![ContentBlock::text("ok")],
                    ..AssistantMessage::default()
                }
            };
            let reason = if first { StopReason::ToolUse } else { StopReason::Stop };
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                tx.send(AssistantEvent::Done {
                    reason,
                    message: Box::new(message),
                })
                .await
                .ok();
            });
            rx
        }
    }

    /// The operator's message typed after the run has ended reaches the agent as the next prompt at once. The app
    /// still shows the run as running (its `agent_end` has not reached it), so the message is sent as a steer. Before
    /// the fix a steer to the idle agent waited in the queue for the next event: no request came.
    #[tokio::test]
    async fn a_message_typed_after_the_run_ended_is_sent_at_once() {
        let (started, mut requests) = unbounded_channel();
        let provider = Gated {
            gate: Arc::new(Semaphore::new(1000)),
            started,
        };
        let agent = Agent::new(AgentConfig::new(Arc::new(provider), Model::default()));
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        agent.wait_idle().await;
        assert!(apply(&controls, AppCommand::Steer("typed late".into())).await);
        let texts = next_request(&mut requests).await;
        assert_eq!(texts.last().map(String::as_str), Some("typed late"), "{texts:?}");
        agent.wait_idle().await;
    }

    /// The same with a background job of the session still running: the run ends with a plain answer, the job goes on,
    /// and the message typed then is sent at once. Before the fix nothing sent it until the job's result.
    #[tokio::test]
    async fn a_message_typed_after_the_run_ended_is_sent_at_once_while_a_job_runs() {
        let (requests_tx, mut requests) = unbounded_channel();
        let provider = JobThenAnswer {
            requests: requests_tx,
            asked: AtomicBool::new(false),
        };
        let mut cfg = AgentConfig::new(Arc::new(provider), Model::default());
        cfg.tools = vec![Arc::new(StartsJob)];
        let agent = Agent::new(cfg);
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Prompt("start".into())).await);
        assert_eq!(next_request(&mut requests).await, ["start"]);
        // The job's receipt is the tool's answer; the model's "ok" ends the run.
        next_request(&mut requests).await;
        agent.wait_idle().await;
        assert!(
            agent
                .jobs()
                .iter()
                .any(|j| j.status == spidair_agent::JobStatus::Running),
            "the job still runs when the run has ended"
        );
        assert!(apply(&controls, AppCommand::Steer("typed late".into())).await);
        let texts = next_request(&mut requests).await;
        assert_eq!(texts.last().map(String::as_str), Some("typed late"), "{texts:?}");
        agent.wait_idle().await;
    }

    /// Messages queued during a run reach the agent in the order they were typed, whatever their kind: A typed as a
    /// follow-up, then B as a steer, reach the model as A then B. Before the fix the steer came first and A at the run's
    /// end.
    #[tokio::test]
    async fn queued_messages_reach_the_agent_in_the_order_typed() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let agent = Agent::new(AgentConfig::new(
            Arc::new(Gated {
                gate: gate.clone(),
                started,
            }),
            Model::default(),
        ));
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        assert!(apply(&controls, AppCommand::FollowUp("A".into())).await);
        assert!(apply(&controls, AppCommand::Steer("B".into())).await);
        gate.add_permits(10);
        let texts = next_request(&mut requests).await;
        let at = |t: &str| texts.iter().position(|x| x == t);
        assert!(
            at("A").is_some() && at("A") < at("B"),
            "typed A then B, the model got {texts:?}"
        );
        agent.wait_idle().await;
    }

    /// A steer queued during a run that fails on an error reaches the agent as the next prompt without another
    /// command or event; the error stays in the conversation.
    #[tokio::test]
    async fn a_steer_queued_during_a_failed_run_reaches_the_agent_without_another_command() {
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let provider = FailsOnce {
            gate: gate.clone(),
            started,
            asked: AtomicBool::new(false),
        };
        let agent = Agent::new(AgentConfig::new(Arc::new(provider), Model::default()));
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Prompt("first".into())).await);
        assert_eq!(next_request(&mut requests).await, ["first"]);
        assert!(apply(&controls, AppCommand::Steer("queued before the error".into())).await);
        gate.add_permits(1);
        let texts = next_request(&mut requests).await;
        assert_eq!(
            texts.last().map(String::as_str),
            Some("queued before the error"),
            "{texts:?}"
        );
        gate.add_permits(1);
        agent.wait_idle().await;
        assert!(
            agent.messages().iter().any(|m| matches!(
                m,
                Message::Assistant(a) if a.stop_reason == StopReason::Error
            )),
            "the error stays in the conversation"
        );
    }

    /// A message queued before a restart is carried through the session and reaches the new engine's agent as a
    /// prompt right after it resumes; a steer and a follow-up keep their order.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_message_queued_before_a_restart_is_delivered_after_it() {
        use clap::Parser as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("candidate-spidair");
        std::fs::write(&candidate, "#!/bin/sh\necho 'spidair 0.2.0 (cafe)'\n").unwrap();
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::restart::remember_exe();

        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.flush_pending().unwrap();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let old_agent = idle_agent(Model::default());
        let args = Args::try_parse_from(["spidair"]).unwrap();
        let handle = Arc::new(crate::restart::Handle::default());
        handle.attach(
            &args,
            old_agent.clone(),
            Registry::new(dir.path().join("runs")),
            Arc::clone(&shared),
        );
        old_agent.steer(UserMessage::new("queued before the restart"));
        old_agent.follow_up(UserMessage::new("queued follow-up"));
        handle
            .request(
                Some(candidate.to_str().unwrap()),
                None,
                false,
                crate::restart::Who::Operator,
            )
            .unwrap();
        let (ui, mut ui_rx) = unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let host = ExtHost::new(Arc::new(PassAll), &[], Vec::new());
        assert!(crate::restart::hand_over(&handle, &ui, Some(&shared), &approver, &host));
        assert!(
            matches!(ui_rx.recv().await, Some(UiRequest::Handover(_))),
            "the hand-over starts the new build"
        );
        assert_eq!(
            old_agent.clear_queues(),
            (Vec::new(), Vec::new()),
            "the old engine's queue went into the carried state"
        );
        let commit = crate::build_identity::build_commit().to_owned();
        let report = crate::restart::Report {
            from: commit.clone(),
            to: commit,
            from_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            preflight_secs: 0.0,
            reason: None,
            agent: false,
        };
        let start = crate::restart::after_restart_from(Some(&shared), &ui, &report);
        let gate = Arc::new(Semaphore::new(0));
        let (started, mut requests) = unbounded_channel();
        let new_agent = Agent::new(AgentConfig::new(
            Arc::new(Gated {
                gate: gate.clone(),
                started,
            }),
            Model::default(),
        ));
        let (new_controls, _new_ui) = controls(new_agent.clone(), Vec::new());
        new_agent.requeue(start.queued.steering, start.queued.follow_up);
        assert!(apply(&new_controls, AppCommand::StartQueued).await);
        let first = next_request(&mut requests).await;
        assert_eq!(
            first.last().map(String::as_str),
            Some("queued before the restart"),
            "{first:?}"
        );
        gate.add_permits(1);
        let second = next_request(&mut requests).await;
        assert_eq!(
            second.last().map(String::as_str),
            Some("queued follow-up"),
            "{second:?}"
        );
        gate.add_permits(1);
        new_agent.wait_idle().await;
    }

    /// A subscriber that never pulls the agent's events does not hold the hand-over for ever: after the wait the
    /// hand-over goes on and logs what may be missing.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hand_over_does_not_wait_for_ever_for_a_subscriber_that_never_pulls() {
        use clap::Parser as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("candidate-spidair");
        std::fs::write(&candidate, "#!/bin/sh\necho 'spidair 0.2.0 (cafe)'\n").unwrap();
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::restart::remember_exe();

        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.flush_pending().unwrap();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let agent = Agent::new(AgentConfig::new(Arc::new(idle_provider()), Model::default()));
        let _never_pulls = agent.subscribe();
        let args = Args::try_parse_from(["spidair"]).unwrap();
        let handle = Arc::new(crate::restart::Handle::default());
        handle.attach(
            &args,
            agent.clone(),
            Registry::new(dir.path().join("runs")),
            Arc::clone(&shared),
        );
        handle
            .request(
                Some(candidate.to_str().unwrap()),
                None,
                false,
                crate::restart::Who::Operator,
            )
            .unwrap();
        let (ui, mut ui_rx) = unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let host = ExtHost::new(Arc::new(PassAll), &[], Vec::new());
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        spidair_types::set_log_hook(move |line| sink.lock().unwrap().push(line.to_owned()));
        let begun = Instant::now();
        assert!(crate::restart::hand_over(&handle, &ui, Some(&shared), &approver, &host));
        let got = tokio::time::timeout(std::time::Duration::from_secs(15), ui_rx.recv()).await;
        assert!(
            got.is_ok_and(|request| request.is_some()),
            "the hand-over did not go on past the subscriber that never pulls"
        );
        assert!(
            begun.elapsed() >= std::time::Duration::from_secs(4),
            "the hand-over did not wait for the subscriber: {:?}",
            begun.elapsed()
        );
        let lines = log.lock().unwrap().clone();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("did not pull within 5 s") && line.contains("missing")),
            "the hand-over did not log what may be missing: {lines:?}"
        );
    }

    /// Saves the agent's events into `shared` like the relay; holds the command's message until `gate` opens, and says
    /// when it has it.
    async fn save_commands(
        mut events: spidair_agent::AgentEvents,
        shared: SharedSession,
        gate_rx: oneshot::Receiver<()>,
        got_tx: oneshot::Sender<()>,
    ) {
        let (mut gate, mut got) = (Some(gate_rx), Some(got_tx));
        while let Some(event) = events.recv().await {
            let holds = matches!(
                &event,
                AgentEvent::MessageEnd { message }
                    if matches!(&**message, Message::BashExecution(b) if b.output.contains("saved"))
            );
            if !holds {
                let _ = spidair_session::save_event(&mut lock(&shared), &event);
                continue;
            }
            if let Some(got) = got.take() {
                let _ = got.send(());
            }
            if let Some(gate) = gate.take() {
                let _ = gate.await;
            }
            let _ = spidair_session::save_event(&mut lock(&shared), &event);
        }
    }

    /// The result of the user's command is in the session file before the hand-over gives the file away: a hand-over
    /// waits for the subscriber that saves the agent's events.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hand_over_waits_for_the_commands_result_to_be_saved() {
        use clap::Parser as _;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let candidate = dir.path().join("candidate-spidair");
        std::fs::write(&candidate, "#!/bin/sh\necho 'spidair 0.2.0 (cafe)'\n").unwrap();
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        crate::restart::remember_exe();

        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.flush_pending().unwrap();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let agent = Agent::new(AgentConfig::new(Arc::new(idle_provider()), Model::default()));
        let args = Args::try_parse_from(["spidair"]).unwrap();
        let handle = Arc::new(crate::restart::Handle::default());
        handle.attach(
            &args,
            agent.clone(),
            Registry::new(dir.path().join("runs")),
            Arc::clone(&shared),
        );

        let (ui, mut ui_rx) = unbounded_channel();
        let (gate_tx, gate_rx) = oneshot::channel::<()>();
        let (got_tx, got_rx) = oneshot::channel::<()>();
        let events = agent.subscribe();
        let saving = tokio::spawn(save_commands(events, Arc::clone(&shared), gate_rx, got_tx));

        let (mut controls, _ui, _tx, _commands) = session_controls_with(agent.clone(), dir.path(), None);
        controls.session = Some(Arc::clone(&shared));
        handle.follow_shell(Arc::clone(&controls.shell));
        assert!(
            apply(
                &controls,
                AppCommand::Shell {
                    command: "echo saved".into(),
                    hidden: false,
                }
            )
            .await
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), got_rx)
            .await
            .expect("the command's message reached the subscriber")
            .unwrap();

        handle
            .request(
                Some(candidate.to_str().unwrap()),
                None,
                false,
                crate::restart::Who::Operator,
            )
            .unwrap();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let host = ExtHost::new(Arc::new(PassAll), &[], Vec::new());
        assert!(crate::restart::hand_over(&handle, &ui, Some(&shared), &approver, &host));
        let early = tokio::time::timeout(std::time::Duration::from_secs(2), ui_rx.recv()).await;
        assert!(
            early.is_err(),
            "the hand-over went on before the command's result was saved: {early:?}"
        );
        gate_tx.send(()).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(10), ui_rx.recv())
                .await
                .expect("the hand-over starts the new build")
                .is_some()
        );
        let saved = std::fs::read_to_string(lock(&shared).path()).unwrap();
        assert!(saved.contains("echo saved"), "{saved:.200}");
        saving.abort();
    }

    /// A tool call that starts, says so, and finishes when the test opens `gate`.
    struct WaitsForGate {
        gate: Arc<Semaphore>,
        entered: UnboundedSender<()>,
    }

    impl Tool for WaitsForGate {
        fn definition(&self) -> spidair_types::ToolDef {
            spidair_types::ToolDef {
                name: "wait_for_gate".into(),
                description: "Waits until the test lets it finish.".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            }
        }

        fn execute(
            &self,
            _id: String,
            _args: Value,
            _ctx: spidair_types::ToolContext,
        ) -> BoxFuture<'_, Result<spidair_types::ToolOutcome>> {
            Box::pin(async move {
                self.entered.send(()).ok();
                self.gate.acquire().await.unwrap().forget();
                Ok(spidair_types::ToolOutcome::Done(spidair_types::ToolOutput::text(
                    "waited",
                )))
            })
        }
    }

    /// Asks for `wait_for_gate` in its first request and answers "done" in the rest; each request's messages go to
    /// `requests`.
    struct WaitThenAnswer {
        requests: UnboundedSender<Vec<Message>>,
        asked: AtomicBool,
    }

    impl Provider for WaitThenAnswer {
        fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            self.requests.send(req.messages).ok();
            let first = !self.asked.swap(true, Ordering::SeqCst);
            let message = if first {
                AssistantMessage {
                    content: vec![ContentBlock::ToolCall(spidair_types::ToolCall::new(
                        "c1",
                        "wait_for_gate",
                        json!({}),
                    ))],
                    ..AssistantMessage::default()
                }
            } else {
                AssistantMessage {
                    content: vec![ContentBlock::text("done")],
                    ..AssistantMessage::default()
                }
            };
            let reason = if first { StopReason::ToolUse } else { StopReason::Stop };
            let (tx, rx) = mpsc::channel(4);
            tokio::spawn(async move {
                tx.send(AssistantEvent::Done {
                    reason,
                    message: Box::new(message),
                })
                .await
                .ok();
            });
            rx
        }
    }

    /// The restart's continuation is a normal run: an operator's steer typed while its tool call runs reaches the model
    /// at that tool boundary, in the next request, before the run ends.
    #[tokio::test]
    async fn a_steer_typed_during_the_restart_continuation_is_taken_at_its_tool_boundary() {
        let (requests_tx, mut requests) = unbounded_channel();
        let gate = Arc::new(Semaphore::new(0));
        let (entered_tx, mut entered) = unbounded_channel();
        let mut cfg = AgentConfig::new(
            Arc::new(WaitThenAnswer {
                requests: requests_tx,
                asked: AtomicBool::new(false),
            }),
            Model::default(),
        );
        cfg.tools = vec![Arc::new(WaitsForGate {
            gate: gate.clone(),
            entered: entered_tx,
        })];
        let agent = Agent::new(cfg);
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Continuation("the engine restarted".into())).await);
        assert_eq!(next_request(&mut requests).await, ["the engine restarted"]);
        entered.recv().await.expect("the tool call started");
        assert!(apply(&controls, AppCommand::Steer("typed during the tool call".into())).await);
        gate.add_permits(1);
        let texts = next_request(&mut requests).await;
        assert_eq!(
            texts.last().map(String::as_str),
            Some("typed during the tool call"),
            "the steer waited past the tool boundary: {texts:?}"
        );
        agent.wait_idle().await;
    }

    /// The same message sent as a prompt: the app sends a prompt when its running flag says the agent is idle, and the
    /// flag lags after a restart. The agent still has a run, so the message must join it at the tool boundary; a
    /// follow-up would wait for the whole run to end.
    #[tokio::test]
    async fn a_prompt_typed_during_the_restart_continuation_is_taken_at_its_tool_boundary() {
        let (requests_tx, mut requests) = unbounded_channel();
        let gate = Arc::new(Semaphore::new(0));
        let (entered_tx, mut entered) = unbounded_channel();
        let mut cfg = AgentConfig::new(
            Arc::new(WaitThenAnswer {
                requests: requests_tx,
                asked: AtomicBool::new(false),
            }),
            Model::default(),
        );
        cfg.tools = vec![Arc::new(WaitsForGate {
            gate: gate.clone(),
            entered: entered_tx,
        })];
        let agent = Agent::new(cfg);
        let (controls, _ui) = controls(agent.clone(), Vec::new());
        assert!(apply(&controls, AppCommand::Continuation("the engine restarted".into())).await);
        assert_eq!(next_request(&mut requests).await, ["the engine restarted"]);
        entered.recv().await.expect("the tool call started");
        assert!(apply(&controls, AppCommand::Prompt("typed during the tool call".into())).await);
        gate.add_permits(1);
        let texts = next_request(&mut requests).await;
        assert_eq!(
            texts.last().map(String::as_str),
            Some("typed during the tool call"),
            "the prompt waited for the run to end: {texts:?}"
        );
        agent.wait_idle().await;
    }
}
