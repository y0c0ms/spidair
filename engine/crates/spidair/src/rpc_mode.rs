//! `spidair --mode rpc`: the agent of print mode served as JSON lines on stdin and stdout (`spidair_rpc::serve`).

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use spidair::config::{AgentDir, Config, Env};
use spidair::ext_host::ExtHost;
use spidair_agent::{Agent, AgentEvents, ToolHook};
use spidair_ext::event::EventName;
use spidair_ext::registry::Extension;
use spidair_rpc::ServeInfo;
use spidair_session::{Saver, new_session_id};
use spidair_types::{AgentEvent, Error, Result, Tool};
use tokio::io::BufReader;
use tokio::sync::{mpsc, oneshot};

use crate::app::{Built, build_with, register_llama_swap};
use crate::approve;
use crate::args::Args;
use crate::compact_host::{SharedSession, lock, session_facts};
use crate::rewind::Rewind;
use crate::rpc_host::{RpcHost, RpcOutput};
use crate::signals;
use crate::subagents;
use crate::usage_host;
use crate::wiring::{BudgetLink, Links, print_startup_notices, stderr_notifier};

/// Serves RPC commands until stdin ends. Only the protocol goes to stdout; errors go to stderr.
///
/// The default-on and user extensions run as in print mode: `session_start` before the first command, and each agent event is
/// delivered to them by a task of its own (`ext_pump`), so their effects never block the protocol.
///
/// `ask_user_question` is offered only at the top level (spawn depth 0): a subagent child has no user to ask, and its
/// questions would wait forever. The tool's questions reach `serve`, which writes them as dialogs on stdout.
#[expect(
    clippy::too_many_lines,
    reason = "startup assembly (agent, tools, extensions, budget, then the protocol loop); each part needs the ones before it"
)]
pub(crate) async fn run(args: &Args, extra: Vec<Box<dyn Extension>>) -> Result<u8> {
    let cwd = std::env::current_dir()?;
    let env = Env::process();
    let mut config = Config::load(AgentDir::locate()?, env.clone())?;
    config.set_profile(args.profile.clone());
    config.discover_models().await;
    register_llama_swap(&mut config, &env).await;
    crate::external_host::register_external(&mut config, &env).await;
    let config = Arc::new(config);
    // The approver of this process: its children start in the mode it has when they are spawned (see `subagents`).
    let approver = approve::approver(args, config.dir().path(), &env, &cwd)?;
    let grants = Arc::clone(&approver);
    let budget = BudgetLink::new(&config.settings().budget, &args.budget, &env)?;
    let host_budget = budget.clone();
    let (mut tools, runner) =
        subagents::tools_for_approver(&config, &env, &cwd, Some(&approver), &budget, approve::bridge(args)).await;
    let ask_rx = if subagents::spawn_depth(&env) == 0 {
        let (ask_tx, ask_rx) = mpsc::unbounded_channel();
        tools.push(Arc::new(spidair_ask::tool(ask_tx)) as Arc<dyn Tool>);
        ask_rx
    } else {
        // A child has no sender: its channel is closed, so serve has no questions to wait for.
        mpsc::unbounded_channel().1
    };
    // The extensions run after the approval gate, checkpoints and command guard, in front of the user hooks (see
    // `wiring`).
    let mut ext = None;
    let away = approver.away_latch();
    let remaining = budget.remaining();
    let Built {
        agent,
        session,
        rewind,
        wiring,
        todo,
        base_prompt,
        ..
    } = build_with(
        args,
        &config,
        &cwd,
        &env,
        tools,
        approver,
        |guard| {
            let host = Arc::new(ExtHost::rpc_from_settings(guard, config.dir().path(), extra)?);
            host.set_away_latch(&away);
            ext = Some(host.clone());
            Ok((host.clone() as Arc<dyn ToolHook>, host.tools()))
        },
        Links {
            plan_approver: None,
            budget,
            approval: None,
            bust: None,
            cache_stats: spidair_provider::CacheStats::default(),
            edit_baselines: None,
            notify: Some(stderr_notifier()),
            mcp_late: false,
            first_login: false,
        },
    )?;
    subagents::serve_session(runner.as_ref(), session.as_ref(), &agent, None);
    let Some(ext) = ext else {
        return Err(Error::Config("the extensions did not start".into()));
    };
    let info = ServeInfo {
        session_id: session
            .as_ref()
            .map_or_else(new_session_id, |s| lock(s).id().to_owned()),
        session_file: session.as_ref().map(|s| lock(s).path().to_owned()),
        session_name: session.as_ref().and_then(|s| lock(s).session_name().ok().flatten()),
    };
    ext.set_todo_store(todo.clone());
    ext.spawn_tick(&agent);
    print_startup_notices();
    // Subscribed before serve starts, so every event of every run reaches the saver and the extensions.
    let saver = Saver::start(agent.subscribe(), session.clone());
    // A run's first request goes out once its prompt is written: a child killed during that request is resumable.
    let written = saver.handle();
    agent.set_request_barrier(Arc::new(move || {
        let written = written.clone();
        Box::pin(async move {
            let _ = written.saved().await;
        })
    }));
    let ext_events = agent.subscribe_effects();
    let facts = session_facts(session.as_ref());
    ext.set_session(facts.as_ref().map(|(id, file)| (id.as_str(), file.as_path())));
    ext.set_agent_model(&agent);
    ext.emit(EventName::SessionStart, json!({}));
    ext.apply(&agent, &mut RpcOutput::new(session.clone()));
    let (ext_stop_tx, ext_stop_rx) = oneshot::channel();
    let pump = tokio::spawn(ext_pump(
        ext.clone(),
        agent.clone(),
        ext_events,
        RpcOutput::new(session.clone()),
        ext_stop_rx,
    ));
    // Everything that saves or answers the agent's events listens now.
    subagents::deliver_owed_runs(runner.as_ref(), session.as_ref(), &agent);
    subagents::resume_owned_runs(runner.as_ref(), &config, remaining, session.as_ref(), &agent).await;
    // What `/new` moves to the new session on the screen (`Controls::session_switched`), `new_session` moves here.
    let switched = {
        let (runner, session, agent, ext) = (runner.clone(), session.clone(), agent.clone(), ext.clone());
        let wiring = wiring.clone();
        let cwd = cwd.clone();
        move |id: &str| {
            grants.clear_grants();
            follow_session_state(rewind.as_ref(), session.as_ref(), &agent, &cwd);
            subagents::set_runs_session(runner.as_ref(), session.as_ref(), None);
            if let Some(runner) = &runner {
                let leads = session.as_ref().is_some_and(|s| lock(s).leads_mode());
                runner.swarm_leads().store(leads, std::sync::atomic::Ordering::SeqCst);
            }
            wiring.session_changed(id);
            todo.replace(
                session
                    .as_ref()
                    .map_or_else(Default::default, |s| crate::todo::session_state(&lock(s))),
            );
            let facts = session_facts(session.as_ref());
            ext.set_session(facts.as_ref().map(|(id, file)| (id.as_str(), file.as_path())));
            ext.emit(EventName::SessionSwitch, json!({}));
            ext.apply(&agent, &mut RpcOutput::new(session.clone()));
        }
    };
    let host = Arc::new(
        RpcHost::new(
            config.clone(),
            usage_host::service(config.dir().path()).map_err(|e| Error::Config(format!("http client: {e}")))?,
            &env,
            &cwd,
        )
        .with_saver(saver.handle())
        .with_session_switched(Arc::new(switched))
        .with_base_prompt(base_prompt)
        .with_budget(host_budget),
    );
    spidair_types::startup_steps::started();
    let mut stops = signals::stop_requests()?;
    let served = tokio::select! {
        served = spidair_rpc::serve(
            agent.clone(),
            info,
            host,
            ask_rx,
            BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
        ) => served,
        // A stop request ends the process here: the runs (and their children) go first, the saver is cut short.
        Some(code) = stops.recv() => {
            spidair_subagents::runner::hold_live_for_resume();
            spidair_subagents::runner::stop_live().await;
            return Ok(code);
        }
    };
    // serve has shut the agent down, so no event follows: the saver writes what is queued, then ends.
    spidair_subagents::runner::stop_live().await;
    wiring.session_end();
    if let Err(e) = saver.finish().await {
        eprintln!("spidair: session saver stopped: {e}");
    }
    let _ = ext_stop_tx.send(());
    if let Err(e) = pump.await {
        eprintln!("spidair: extension events stopped: {e}");
    }
    ext.emit(EventName::SessionShutdown, json!({}));
    ext.apply(&agent, &mut RpcOutput::new(session));
    served?;
    Ok(0)
}

/// Delivers the agent events to the default-on extensions, in order. On `stop` it delivers what is already queued
/// and ends.
async fn ext_pump(
    ext: Arc<ExtHost>,
    agent: Agent,
    mut events: AgentEvents,
    mut out: RpcOutput,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => {
                while let Ok(event) = events.try_recv() {
                    deliver(&ext, &agent, &mut out, &event);
                }
                break;
            }
            event = events.recv() => match event {
                Some(event) => deliver(&ext, &agent, &mut out, &event),
                None => break,
            },
        }
    }
}

/// Hands one agent event to the extensions, applies the effects they queue, and writes their quarantine notices to
/// stderr.
fn deliver(ext: &ExtHost, agent: &Agent, out: &mut RpcOutput, event: &AgentEvent) {
    ext.on_agent_event(agent, event);
    ext.apply(agent, out);
    for line in ext.take_notices() {
        eprintln!("{line}");
    }
}

/// Moves what holds a copy of the session's state to the session now in place after `new_session`, as
/// `Controls::session_switched` does on the screen: the file checkpoints, and the tools loaded (the new session has
/// loaded none). A failure is said on stderr, as the other notices of this mode.
fn follow_session_state(rewind: Option<&Rewind>, session: Option<&SharedSession>, agent: &Agent, cwd: &Path) {
    let Some(shared) = session else {
        return;
    };
    if let Some(rewind) = rewind {
        let path = lock(shared).path().to_owned();
        if let Err(e) = crate::cmd_rewind::follow(rewind, &path, cwd) {
            eprintln!("spidair: checkpoints not moved to the session: {e}");
        }
    }
    if let Some(registry) = agent.config().lazy_tools
        && let Err(e) = crate::setup::restore_loads(&registry, agent, shared, None)
    {
        eprintln!("spidair: the session's loaded tools were not restored: {e}");
    }
}

#[cfg(test)]
mod switch_tests;
