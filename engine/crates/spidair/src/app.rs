//! The two modes that print: print mode and the plain line mode. Startup (config, agent, session) is in `setup`. Both
//! run the default-on extensions and the user ones, in front of the command guard.

use std::io::{IsTerminal, Read, Stderr, Stdout};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair::config::{AgentDir, Config, Env};
use spidair::ext_host::{ExtHost, Output};
use spidair::input::{StdinLines, stdin};
use spidair::rewind::{self, LinePrompt, Rewind};
use spidair_agent::{Agent, AgentEvents, JobStatus, ToolHook};
use spidair_approve::Approver;
use spidair_brief::add_brief;
use spidair_ext::event::EventName;
use spidair_ext::registry::Extension;
use spidair_session::SaveWatch;
use spidair_types::{AgentEvent, Error, Result, UserMessage};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::Instant;

use crate::approve;
use crate::args::Args;
use crate::compact_host::{SharedSession, lock, session_facts};
use crate::prompt;
use crate::render::Renderer;
use crate::signals;
use crate::skills::{self, Skills};
use crate::subagents;
use crate::wiring::{BudgetLink, Links, Wiring, print_startup_notices, stderr_notifier};

/// The startup pieces; the rpc modules and the subagent tools import them from here.
pub(crate) use crate::setup::{
    Built, CONTACT_SUPERVISOR_TOOL, SUBAGENT_TOOL, build_with, register_llama_swap, save_notice, tools,
};

/// Where events go: the screen and the session file. In both modes also the default-on extensions (`ext`), which
/// act on the agent (`agent`) and on the session.
struct Sink {
    renderer: Renderer<Stdout, Stderr>,
    session: Option<SharedSession>,
    /// Saves the events, and knows what was said about it.
    saves: SaveWatch,
    agent: Agent,
    ext: Option<Arc<ExtHost>>,
}

impl Sink {
    /// Shows `event` and records finished messages in the session (Pi's `AgentSession` persistence); then the
    /// extensions see it and their effects are applied.
    fn handle(&mut self, event: &AgentEvent) {
        if let Some(session) = &self.session {
            let notice = self.saves.save(&mut lock(session), event);
            if let Some(notice) = notice {
                self.renderer.note(&save_notice(&notice));
            }
        }
        self.renderer.event(event);
        if let Some(ext) = self.ext.clone() {
            ext.on_agent_event(&self.agent, event);
            self.apply_ext(&ext);
        }
    }

    /// Delivers a host event that is not an agent event (session start and shutdown, the prompt) to the extensions.
    fn emit_ext(&mut self, name: EventName, payload: Value) {
        if let Some(ext) = self.ext.clone() {
            ext.emit(name, payload);
            self.apply_ext(&ext);
        }
    }

    /// Gives the extensions the session in place, then the session start. The herdr port reports the session at start,
    /// so it must hold the id before the event (the screen does the same at startup).
    fn emit_session_start(&mut self) {
        let facts = session_facts(self.session.as_ref());
        if let Some(ext) = &self.ext {
            ext.set_session(facts.as_ref().map(|(id, file)| (id.as_str(), file.as_path())));
            ext.set_agent_model(&self.agent);
        }
        self.emit_ext(EventName::SessionStart, json!({}));
    }

    /// Applies the effects the extensions queued.
    fn apply_ext(&mut self, ext: &ExtHost) {
        let agent = self.agent.clone();
        ext.apply(&agent, self);
    }
}

impl Output for Sink {
    fn note(&mut self, line: &str) {
        self.renderer.note(line);
    }

    fn append_entry(&mut self, entry_type: &str, data: Value) -> Result<()> {
        match &self.session {
            Some(session) => lock(session).append_custom(entry_type, Some(data)).map(|_| ()),
            None => Ok(()),
        }
    }
}

/// How a run ended for the line mode.
#[derive(PartialEq)]
enum Next {
    Continue,
    Quit,
}

/// Environment variable: how many minutes print mode waits for open background jobs (decimal; 0 = no limit).
const PRINT_WAIT_VAR: &str = "SPIDAIR_PRINT_WAIT_MINUTES";
/// The print wait limit when [`PRINT_WAIT_VAR`] is unset.
const PRINT_WAIT_DEFAULT: Duration = Duration::from_mins(10);
/// Exit code when the print wait limit ends the run (as `timeout(1)` uses).
const TIMED_OUT_CODE: u8 = 124;
/// Exit code when Ctrl-C ends print mode before it has its prompt (as a shell reports SIGINT).
const INTERRUPTED_CODE: u8 = 130;

/// A started engine.
pub(crate) struct App {
    agent: Agent,
    /// The approval mode and grants of this run (`/approve` changes the mode).
    approver: Arc<Approver>,
    events: AgentEvents,
    interrupts: UnboundedReceiver<()>,
    /// Exit codes of SIGTERM and SIGHUP (see [`signals`]).
    stops: UnboundedReceiver<u8>,
    /// The longest print mode waits for open jobs; `None` waits without a limit.
    wait_limit: Option<Duration>,
    /// Set by the first stop request: the run is ending, and the process exits with this code.
    stopped: Option<u8>,
    /// The print wait limit ended the wait.
    timed_out: bool,
    sink: Sink,
    /// The skills injected after matching prompts; None when skill injection is off.
    skills: Option<Skills>,
    /// The workspace to brief the first prompt of this run on; `None` once it is used, or when the brief is off.
    brief_root: Option<PathBuf>,
    /// The file checkpoints of the session (`/rewind`); `None` without a session file.
    rewind: Option<Rewind>,
    /// The hooks, plan mode and budget of the agent; the system prompt without the plan section (see `wiring`).
    wiring: Wiring,
    base_prompt: String,
    /// Runs the subagents; `None` when the tool is not offered. It knows the reports the session is still owed.
    runner: Option<Arc<spidair_subagents::runner::Runner>>,
}

/// Forwards every Ctrl-C to a channel (the first aborts a run, the next one quits).
fn interrupts() -> UnboundedReceiver<()> {
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move { while tokio::signal::ctrl_c().await.is_ok() && tx.send(()).is_ok() {} });
    rx
}

/// How long print mode waits for open jobs: `SPIDAIR_PRINT_WAIT_MINUTES` in decimal minutes, 0 for no limit.
fn print_wait_limit(env: &Env) -> Result<Option<Duration>> {
    let limit = match env.get(PRINT_WAIT_VAR) {
        None => PRINT_WAIT_DEFAULT,
        Some(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
            .ok_or_else(|| Error::Config(format!("{PRINT_WAIT_VAR} is not a number of minutes: {text}")))?,
    };
    Ok((!limit.is_zero()).then_some(limit))
}

/// A print run whose `hooks` or `budget` cannot be read whole does not start: nobody sees the notice that says so, and it
/// would go on without what is meant to stop it.
fn refuse_unwatched_without_limits(args: &Args, config: &Config) -> Result<()> {
    match config.unreadable_limit().filter(|_| args.print_mode()) {
        None => Ok(()),
        Some(bad) => Err(Error::Config(format!(
            "settings.json: `{}` cannot be read, and a print run does not start without it. Correct it or take it out: {}",
            bad.key, bad.why
        ))),
    }
}

/// Sleeps until `deadline`, forever without one.
async fn expiry(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

impl App {
    /// Reads the config, builds the agent and its session, and starts the line and print modes on them. `extra` are the
    /// user extensions (none in `spidair`; the generated binary passes its own).
    #[expect(
        clippy::too_many_lines,
        reason = "startup assembly (config, agent, tools, extensions, then the print or line mode); each part needs the ones before it"
    )]
    pub(crate) async fn start(args: &Args, extra: Vec<Box<dyn Extension>>) -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let env = Env::process();
        let mut config = Config::load(AgentDir::locate()?, env.clone())?;
        config.set_profile(args.profile.clone());
        refuse_unwatched_without_limits(args, &config)?;
        config.discover_models().await;
        register_llama_swap(&mut config, &env).await;
        crate::external_host::register_external(&mut config, &env).await;
        let config = Arc::new(config);
        let wait_limit = print_wait_limit(&env)?;
        let approver = approve::approver(args, config.dir().path(), &env, &cwd)?;
        let budget = BudgetLink::new(&config.settings().budget, &args.budget, &env)?;
        let (tools, runner) =
            subagents::tools_for_approver(&config, &env, &cwd, Some(&approver), &budget, approve::bridge(args)).await;
        // The extensions run after the approval gate, checkpoints and command guard, in front of the user hooks (see
        // `wiring`).
        let mut ext = None;
        let away = approver.away_latch();
        let Built {
            agent,
            session,
            rewind,
            wiring,
            base_prompt,
            base: _,
            todo,
            control,
        } = build_with(
            args,
            &config,
            &cwd,
            &env,
            tools,
            approver.clone(),
            |guard| {
                let host = Arc::new(ExtHost::from_settings(guard, config.dir().path(), extra)?);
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
        if let Some(ext) = &ext {
            ext.set_todo_store(todo);
            ext.spawn_tick(&agent);
            let runs = runner.as_ref().map(|runner| Arc::clone(runner.registry()));
            // Line and print modes ask on the terminal they print to: there is no dialog to report.
            let pending = move || runs.as_deref().is_some_and(subagents::runs_working);
            ext.watch_quiet(&agent, false, pending, || false);
        }
        let brief = spidair_brief::brief_enabled_for_print(config.settings().workspace_brief.enabled);
        let events = agent.subscribe_effects();
        let sink = Sink {
            renderer: Renderer::new(args.json(), std::io::stdout(), std::io::stderr()),
            session,
            saves: SaveWatch::default(),
            agent: agent.clone(),
            ext,
        };
        print_startup_notices();
        Ok(Self {
            events,
            agent,
            approver,
            interrupts: interrupts(),
            stops: signals::stop_requests()?,
            wait_limit,
            stopped: None,
            timed_out: false,
            sink,
            skills: Skills::for_profile(
                &env,
                &cwd,
                skills::current_root(&env).as_deref(),
                prompt::is_headless(config.profile().as_deref()),
                &control,
            ),
            brief_root: brief.then_some(cwd),
            rewind,
            wiring,
            base_prompt,
            runner,
        })
    }

    /// Runs one prompt to the end, showing its events; Ctrl-C aborts it, a second Ctrl-C quits.
    async fn run_prompt(&mut self, text: &str) -> Next {
        self.wiring.prompt_starts(&self.agent, &self.base_prompt);
        if let Some(rewind) = &self.rewind
            && let Err(e) = rewind.begin_turn(text)
        {
            self.sink.renderer.note(&format!("checkpoints: {e}"));
        }
        // Queued as steering, so the run starts with the prompt and then the skill text (Node's after-prompt message).
        if let Some(message) = self
            .skills
            .as_ref()
            .and_then(|s| s.message_for(text, &self.agent.messages()))
        {
            self.agent.steer(message);
        }
        // Once per conversation: a resumed session whose history already holds the block gets no second one.
        let root = self.brief_root.take();
        let briefed = root
            .filter(|_| !self.agent.messages().iter().any(crate::interactive::has_brief))
            .map(|root| add_brief(text, &root, &self.base_prompt));
        let text = briefed.as_deref().unwrap_or(text);
        let next = {
            let run = self.agent.prompt(UserMessage::new(text));
            tokio::pin!(run);
            let mut aborted = false;
            loop {
                tokio::select! {
                    Some(event) = self.events.recv() => self.sink.handle(&event),
                    Some(()) = self.interrupts.recv() => {
                        if aborted {
                            break Next::Quit;
                        }
                        self.agent.abort();
                        aborted = true;
                    }
                    Some(code) = self.stops.recv() => {
                        self.stopped.get_or_insert(code);
                        self.agent.abort();
                    }
                    () = &mut run => break Next::Continue,
                }
            }
        };
        // The turn ends with the run, whichever way it ended (answer, error, abort, quit).
        if let Some(rewind) = &self.rewind
            && let Err(e) = rewind.finish_turn()
        {
            self.sink.renderer.note(&format!("checkpoints: {e}"));
        }
        self.drain();
        self.show_plan();
        next
    }

    /// Shows the plan of a `propose_plan` that no approver answered (headless runs: plan mode stays on).
    fn show_plan(&mut self) {
        if let Some(plan) = self.wiring.take_plan() {
            self.sink.renderer.plan(&plan);
        }
    }

    /// Shows and records the events already sent.
    fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.sink.handle(&event);
        }
    }

    /// Waits while background jobs are open or a run is going, so their results are delivered (shutdown would cancel
    /// them). Ctrl-C or a stop request ends the wait; so does the wait limit, which also cancels the jobs. Every sign of
    /// a subagent's job starts the limit again: a `subagent` call returns at once, so this is where print mode waits for
    /// its runs, and one that works is not cut off.
    async fn wait_open_jobs(&mut self) {
        let mut deadline = self.wait_limit.map(|limit| Instant::now() + limit);
        while self.stopped.is_none()
            && (self.agent.jobs().iter().any(|j| j.status == JobStatus::Running) || !self.agent.is_idle())
        {
            tokio::select! {
                Some(event) = self.events.recv() => {
                    self.sink.handle(&event);
                    if let AgentEvent::JobStarted { job_id, .. }
                    | AgentEvent::JobProgress { job_id, .. }
                    | AgentEvent::JobFinished { job_id, .. } = &event
                        && self.agent.is_delegated_job(job_id)
                    {
                        deadline = self.wait_limit.map(|limit| Instant::now() + limit);
                    }
                }
                Some(()) = self.interrupts.recv() => break,
                Some(code) = self.stops.recv() => {
                    self.stopped.get_or_insert(code);
                }
                () = expiry(deadline) => {
                    self.timed_out = true;
                    if let Some(limit) = self.wait_limit {
                        self.sink.renderer.note(&format!(
                            "spidair: background jobs still open after {} min; cancelled them ({PRINT_WAIT_VAR})",
                            limit.as_secs_f64() / 60.0
                        ));
                    }
                    break;
                }
            }
        }
        self.drain();
    }

    /// The one stop path: cancels the agent and its jobs, stops every subagent run (and so every child process) of
    /// this process, and shows the events that are left. Every exit goes through it.
    async fn shutdown(&mut self) {
        // A stop signal, not the operator: a later resume of the session revives the working runs.
        if self.stopped.is_some() {
            spidair_subagents::runner::hold_live_for_resume();
        }
        self.agent.shutdown().await;
        spidair_subagents::runner::stop_live().await;
        self.drain();
        self.wiring.session_end();
    }

    /// The process exit code: a stop request's code, else the timeout's code, else 1 when `failed`, else 0.
    fn exit_code(&self, failed: bool) -> u8 {
        match (self.stopped, self.timed_out) {
            (Some(code), _) => code,
            (None, true) => TIMED_OUT_CODE,
            (None, false) => u8::from(failed),
        }
    }

    /// What was piped to stdin, whole. `Err` is the exit code when it cannot be read or a stop came first: whoever started this
    /// process may hold the pipe open for good, so the read is on a thread of its own.
    async fn piped(&mut self) -> std::result::Result<Option<String>, u8> {
        if std::io::stdin().is_terminal() {
            return Ok(None);
        }
        let read = tokio::task::spawn_blocking(|| {
            let mut bytes = Vec::new();
            std::io::stdin().lock().read_to_end(&mut bytes).map(|_| bytes)
        });
        tokio::select! {
            read = read => match read.map_err(std::io::Error::other).and_then(|read| read) {
                // A log or a file of another encoding is still what the user asked about.
                Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) => {
                    self.sink.renderer.note(&format!("stdin could not be read: {e}"));
                    Err(1)
                }
            },
            Some(code) = self.stops.recv() => Err(code),
            Some(()) = self.interrupts.recv() => Err(INTERRUPTED_CODE),
        }
    }

    /// Print mode: answers the prompt (and piped stdin), then exits; 1 when the run failed or nothing was asked.
    pub(crate) async fn print(mut self, args: &Args) -> u8 {
        let piped = match self.piped().await {
            Ok(piped) => piped,
            Err(code) => {
                self.shutdown().await;
                return code;
            }
        };
        let Some(text) = args.initial_prompt(piped) else {
            self.sink
                .renderer
                .note("no prompt: pass one as an argument or on stdin");
            return 1;
        };
        if let (true, Some(s)) = (args.json(), &self.sink.session) {
            self.sink.renderer.json_line(lock(s).header());
        }
        self.sink.emit_session_start();
        // The reports the session is owed join the prompt's run, so there is one answer. Not before the prompt is known: a
        // report the model was given counts as delivered, and without a prompt this process ends before its file has it.
        for report in subagents::owed_runs(self.runner.as_ref(), self.sink.session.as_ref()) {
            self.agent.notice(report);
        }
        self.run_prompt(&text).await;
        self.wait_open_jobs().await;
        // The answer and its jobs are done: the pane waits for the operator before the session ends.
        if let Some(ext) = &self.sink.ext
            && self.stopped.is_none()
        {
            ext.set_quiet(true);
        }
        self.sink.emit_ext(EventName::SessionShutdown, json!({}));
        self.shutdown().await;
        self.exit_code(self.sink.renderer.failure().is_some())
    }

    /// Waits for the next input line while idle, showing runs that job results start; `None` at end of input
    /// or on Ctrl-C.
    async fn next_line(&mut self) -> Option<String> {
        loop {
            // A stop that came during a run has aborted it: with the run over, nothing more is asked for.
            if self.stopped.is_some() && self.agent.is_idle() {
                return None;
            }
            tokio::select! {
                line = stdin().next_line() => return line,
                Some(event) = self.events.recv() => {
                    self.sink.handle(&event);
                    if matches!(event, AgentEvent::AgentEnd { .. }) {
                        self.sink.renderer.prompt();
                    }
                }
                Some(()) = self.interrupts.recv() => {
                    if self.agent.is_idle() {
                        return None;
                    }
                    self.agent.abort();
                }
                Some(code) = self.stops.recv() => {
                    self.stopped.get_or_insert(code);
                    if self.agent.is_idle() {
                        return None;
                    }
                    self.agent.abort();
                }
            }
        }
    }

    /// `/rewind` on the line input: the checkpoint prompts, answered on the same input (see `rewind`).
    async fn rewind_turns(&mut self, input: &StdinLines) {
        let mut prompter = LinePrompt::new(input, &mut self.interrupts);
        if let Err(e) = rewind::command(self.rewind.as_ref(), &mut prompter, &mut std::io::stdout()).await {
            self.sink.renderer.note(&format!("rewind: {e}"));
        }
    }

    /// Line mode: `> ` prompts until `/quit`, end of input or Ctrl-C while idle. Job results that arrive while
    /// idle are shown. The first line says the approval mode. Words on the command line are the first prompt.
    pub(crate) async fn lines(mut self, args: &Args) -> u8 {
        self.sink.renderer.note(&format!("approval: {}", self.approver.mode()));
        self.sink.emit_session_start();
        subagents::deliver_owed_runs(self.runner.as_ref(), self.sink.session.as_ref(), &self.agent);
        let mut first = args.initial_prompt(None);
        loop {
            self.sink.renderer.prompt();
            let line = match first.take() {
                Some(words) => words,
                None => match self.next_line().await {
                    Some(line) => line,
                    None => break,
                },
            };
            let next = match line.trim() {
                "" => Next::Continue,
                "/quit" => Next::Quit,
                "/rewind" => {
                    self.rewind_turns(stdin()).await;
                    Next::Continue
                }
                cmd if approve::is_command(cmd) => {
                    self.sink.renderer.note(&approve::command(cmd, &self.approver));
                    Next::Continue
                }
                text => self.run_prompt(text).await,
            };
            if next == Next::Quit || self.stopped.is_some() {
                break;
            }
        }
        self.sink.emit_ext(EventName::SessionShutdown, json!({}));
        self.shutdown().await;
        self.exit_code(false)
    }
}
