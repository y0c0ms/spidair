//! The engine restart: `/restart [path]` in the TUI and the `restart_engine` tool for the model.
//!
//! The agent edits and builds the engine, then restarts into the new binary and keeps working in the same session and
//! the same terminal. The pieces:
//!
//! - a candidate binary: the argument, or the binary this process was started from. The path is remembered at startup,
//!   before a rebuild replaces the file: on Linux `/proc/self/exe` turns into `... (deleted)` once that happens, and
//!   the path is what a rebuild in place leaves behind. The candidate must exist, be executable, and be a build other
//!   than the running one (a rebuild changes the file's identity) unless `force`;
//! - a preflight: the candidate runs as a child with [`PREFLIGHT_FLAG`] and `--session <file>`, goes through argument
//!   parsing, the config and models load, and the same session open an interactive resume does, prints its version and
//!   commit and exits 0. Non-zero, a timeout or a garbage line refuses the restart and the old engine keeps running;
//! - a refusal while background jobs or async subagent runs are still going, unless `force`: a restart would kill
//!   them. The operator's `/restart` goes ahead over subagent runs, which the new engine resumes (see [`stops`]);
//! - the hand-over: the request waits for the end of the turn (the tool's result is saved first), then the session is
//!   flushed and the UI thread restores the terminal and `exec`s the candidate with this session, the same arguments
//!   and the restart variables ([`restart_env`]). Windows has no `exec`: the engine writes the hand-over to its
//!   launcher's file and exits, and the launcher starts the candidate on the same console (see `launcher`);
//! - the new engine: [`after_restart`] writes the `engine_restart` session entry, shows the line and, when the agent
//!   asked, starts the continuation run with the reason.
//!
//! Only the interactive TUI registers the tool and loads its bundle (`spidair_lazy::STANDARD_BUNDLES`, id
//! `restart_engine`), so print, rpc and subagent children never offer it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use spidair_agent::{Agent, JobInfo, JobStatus};
use spidair_approve::Approver;
use spidair_ext::registry::NOTE_RESTART;
use spidair_plan::PlanMode;
use spidair_session::{Entry, Session};
use spidair_subagents::model::{RunNode, RunStatus};
use spidair_subagents::tree::Registry;
use spidair_tui::app::{Handover, UiRequest};
use spidair_tui::widgets::Level;
use spidair_types::{BoxFuture, Message, Result, ThinkingLevel, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::args::Args;
use crate::compact_host::{SharedSession, lock};
use crate::ext_host::ExtHost;
use crate::ext_screen::Ext;
use crate::interactive::user_shell::UserShell;
use crate::interactive::waiting::{TICK, seconds};

mod argv;
mod cancel;
mod preflight;
#[cfg(test)]
mod race;
mod unsent;

pub(crate) use self::argv::{folder_at_start, plan_at_start};
use self::argv::{launch_args, restart_env, resume_args};
use self::cancel::{cancel, still_valid};
pub(crate) use self::preflight::preflight_startup;
use self::preflight::{candidate, preflight};
pub(crate) use self::unsent::offer_unsent;

/// Name of the tool the model calls, and of the standard bundle that carries it.
pub(crate) const TOOL_NAME: &str = "restart_engine";
/// The hidden flag the preflight child starts with: open the session, answer the version, exit.
pub(crate) const PREFLIGHT_FLAG: &str = "--restart-preflight";
/// `customType` of the session entry the new engine writes.
pub(crate) const ENTRY_TYPE: &str = "engine_restart";
/// `customType` of the session entry the old engine writes just before the `exec`: the extensions' own state (away's),
/// which nothing in the new process would otherwise have. Read back by [`restore_carried_state`].
pub(crate) const CARRIED_ENTRY: &str = "engine_restart_state";
/// The commit the state entry was written by, and the one `SPIDAIR_RESTARTED` names in the new engine: the entry is
/// this restart's only when the two are the same.
const CARRIED_FROM: &str = "from";
/// How long the candidate may take to answer the preflight. It loads a large session and a provider, so it is not
/// short; a hung or interactive candidate is refused at the deadline and the old engine keeps running.
const PREFLIGHT_TIMEOUT: Duration = Duration::from_mins(1);
/// How long the old engine waits, before the hand-over, for the jobs and the run it cancels to stop (see [`hand_over`]).
/// Each wait is bounded: a job that does not stop in time does not hold the restart, the hand-over goes on.
const HALT_GRACE: Duration = Duration::from_secs(5);
/// How long the hand-over waits for the agent's event subscribers to pull the events emitted so far.
const FLUSH_WAIT: Duration = Duration::from_secs(5);
/// The prefix of the variables a hand-over sets for its candidate: `SPIDAIR_RESTARTED` and the `SPIDAIR_RESTART_*` ones.
const RESTART_ENV_PREFIX: &str = "SPIDAIR_RESTART";
/// The binary this process was started from, remembered once at startup (see [`remember_exe`]).
static ORIGINAL: OnceLock<Option<Original>> = OnceLock::new();
/// The restart variables this process was started with, taken out of its environment at start (see [`take_start_env`]).
static START_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// The binary this process was started from and the file identity it had then.
struct Original {
    path: PathBuf,
    stamp: Stamp,
}

/// A file's identity: two paths with the same stamp are the same build. Unix uses the inode (a rebuild writes a new
/// file, even in place); elsewhere the length and the modification time are what a rebuild changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        }
    }
}

/// Remembers the binary this process was started from, before a rebuild can replace it. Called once at startup; a
/// second call does nothing.
pub(crate) fn remember_exe() {
    ORIGINAL.get_or_init(|| {
        let path = std::env::current_exe().ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        Some(Original {
            path: std::fs::canonicalize(&path).unwrap_or(path),
            stamp: Stamp::of(&meta),
        })
    });
}

/// The binary this process was started from, as it was resolved at startup.
fn original_exe() -> std::result::Result<(&'static Path, Stamp), String> {
    match ORIGINAL.get().and_then(Option::as_ref) {
        Some(original) => Ok((&original.path, original.stamp)),
        None => Err("restart refused: the engine does not know the binary it was started from".to_owned()),
    }
}

/// Takes the restart variables out of this process's environment, once, at its start, before any thread exists and before
/// any child is spawned. This engine reads them from here (see [`start_value`]); no child of it (a bash command, a subagent,
/// an external provider, a spidair started from the agent's shell) inherits them, so none of those can take itself for the
/// restart this engine came from (#72). A restart's engine also tells the subagents it is one.
pub(crate) fn take_start_env() {
    START_ENV.get_or_init(|| spidair_proctree::take_env_prefix(RESTART_ENV_PREFIX));
    if report().is_some() {
        spidair_subagents::settings::mark_restarted();
    }
}

/// The value of the restart variable `key` this process was started with (see [`take_start_env`]); `None` when it was not
/// given one, and always `None` in a process that did not take them (a test).
pub(crate) fn start_value(key: &str) -> Option<String> {
    START_ENV
        .get()?
        .iter()
        .find(|(name, _)| name.to_str() == Some(key))
        .and_then(|(_, value)| value.to_str().map(str::to_owned))
}

/// The line the preflight child prints: `spidair` and the build's version string (see `build_identity`).
pub(crate) fn version_line() -> String {
    format!("spidair {}", crate::build_identity::version_string())
}

/// Who asked for the restart: the model's tool call, or the operator's `/restart`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Who {
    /// The `restart_engine` tool: the new engine continues the run by itself.
    Agent,
    /// `/restart`: the new engine waits for input.
    Operator,
}

/// A restart the engine accepted and has not handed over yet. The tool's result is saved before the turn ends; the
/// hand-over happens then.
#[derive(Debug, Clone, PartialEq)]
struct Pending {
    /// The candidate the preflight accepted, and the file it was then: another build may have replaced it since.
    candidate: PathBuf,
    stamp: Stamp,
    /// The restart may stop running work.
    force: bool,
    meta: Meta,
    /// What the preflight resumed: the hand-over cancels the restart when the live engine has moved since.
    resumed: Resumed,
}

/// What the restart line and the restart variables carry.
#[derive(Debug, Clone, PartialEq)]
struct Meta {
    /// The commit the old engine was built from.
    from: String,
    /// The commit the preflight read from the candidate.
    to: String,
    /// The version the old engine runs (`0.2.7`), and the one the candidate reports; what the operator reads.
    from_version: String,
    to_version: String,
    /// How long the preflight took.
    preflight: Duration,
    reason: Option<String>,
    who: Who,
}

/// What the new engine reads back from its environment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Report {
    /// The old build's commit.
    pub(crate) from: String,
    /// The new build's commit (the preflight's answer).
    pub(crate) to: String,
    /// The old build's version, when the old engine said it (`SPIDAIR_RESTART_FROM_VERSION`).
    pub(crate) from_version: Option<String>,
    /// The preflight duration in seconds.
    pub(crate) preflight_secs: f64,
    /// Why the restart was asked for, when the caller said.
    pub(crate) reason: Option<String>,
    /// The agent asked (the new engine continues the run) rather than the operator.
    pub(crate) agent: bool,
}

/// The messages the engine's queues held when it handed the session over: the steering queue and the follow-up
/// queue, in their order, written into the carried state entry so the new engine sends them again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CarriedQueues {
    #[serde(default)]
    pub(crate) steering: Vec<Message>,
    #[serde(default)]
    pub(crate) follow_up: Vec<Message>,
}

impl CarriedQueues {
    /// Whether the old engine had no queued message to carry.
    pub(crate) fn is_empty(&self) -> bool {
        self.steering.is_empty() && self.follow_up.is_empty()
    }
}

/// What the new engine starts with after a restart that just happened: the agent's continuation when the model asked
/// for the restart, and the messages the old engine had queued at the hand-over.
pub(crate) struct RestartStart {
    pub(crate) continuation: Option<String>,
    pub(crate) queued: CarriedQueues,
}

/// What asks for the state of voice mode (`None`: it is off).
type CarriedVoice = Box<dyn Fn() -> Option<Value> + Send + Sync>;

/// The accepted restart of one session: the session to resume, the command line to resume it with, the agent and runs
/// the refusal reads, and the request waiting for the end of the turn.
pub(crate) struct Handle {
    resume: OnceLock<Resume>,
    /// The user's own command: it ends, and its result is saved, before the session is handed over.
    shell: OnceLock<Arc<UserShell>>,
    agent: OnceLock<Agent>,
    runs: OnceLock<Arc<Registry>>,
    plan: OnceLock<PlanMode>,
    voice: OnceLock<CarriedVoice>,
    pending: Mutex<Option<Pending>>,
    /// Why the hand-over could not start the new build, for the line the engine leaves on the normal screen.
    failed: OnceLock<String>,
}

impl Default for Handle {
    fn default() -> Self {
        Self {
            resume: OnceLock::new(),
            shell: OnceLock::new(),
            agent: OnceLock::new(),
            runs: OnceLock::new(),
            plan: OnceLock::new(),
            voice: OnceLock::new(),
            pending: Mutex::new(None),
            failed: OnceLock::new(),
        }
    }
}

/// The live engine's session (the shared handle an in-process switch replaces the contents of), the arguments of
/// this run that a resume keeps (see [`launch_args`]), and on Windows the launcher's hand-over file (see `launcher`).
struct Resume {
    session: SharedSession,
    launch: Vec<OsString>,
    /// The launcher's hand-over file (`--launcher-handover`), where a Windows hand-over is written.
    launcher_file: Option<PathBuf>,
}

/// What a restart resumes: the session file the running engine writes, its model and thinking level now, and the
/// command line that resumes them.
#[derive(Debug, Clone, PartialEq)]
struct Resumed {
    session: PathBuf,
    provider: String,
    model: String,
    thinking: ThinkingLevel,
    args: Vec<OsString>,
}

/// What the tool reports back to the model.
#[derive(Debug)]
pub(crate) struct Accepted {
    candidate: PathBuf,
    resumed: Resumed,
    meta: Meta,
    /// The working subagent runs the operator's restart goes ahead over: the new engine resumes them.
    resumes: usize,
}

impl Handle {
    /// Gives the handle the session, agent and run registry of this process. A mode without a session file keeps the
    /// handle empty, and a restart asked for there is refused. The session is read at each restart, not here: an
    /// in-process switch (`/resume`, `/new`, `/fork`, `/clone`, `/tree`) replaces what the shared handle holds.
    pub(crate) fn attach(&self, args: &Args, agent: Agent, runs: Arc<Registry>, session: SharedSession) {
        self.resume
            .set(Resume {
                session,
                launch: launch_args(args),
                launcher_file: args.launcher_handover.clone(),
            })
            .ok();
        self.agent.set(agent).ok();
        self.runs.set(runs).ok();
    }

    /// Gives the handle the user's own commands (`!command`), which the hand-over stops.
    pub(crate) fn follow_shell(&self, shell: Arc<UserShell>) {
        self.shell.set(shell).ok();
    }

    /// Gives the handle the plan mode of this run, which the new engine goes on with.
    pub(crate) fn follow_plan(&self, plan: PlanMode) {
        self.plan.set(plan).ok();
    }

    /// Gives the handle what asks for the state of voice mode, which the new engine goes on with.
    pub(crate) fn follow_voice(&self, voice: impl Fn() -> Option<Value> + Send + Sync + 'static) {
        self.voice.set(Box::new(voice)).ok();
    }

    /// The hand-over failed after this engine had stopped, so it ends (see [`Handle::failure`]).
    pub(crate) fn set_failed(&self, text: String) {
        self.failed.set(text).ok();
    }

    /// What [`Handle::set_failed`] got: the engine quits with it, so the screen that would show it is gone.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.failed.get().map(String::as_str)
    }

    /// Checks, preflights and records a restart; the caller hands it over when the turn ends. Blocking: the caller
    /// runs it off the async workers.
    pub(crate) fn request(
        &self,
        path: Option<&str>,
        reason: Option<&str>,
        force: bool,
        who: Who,
    ) -> std::result::Result<Accepted, String> {
        let resume = self
            .resume
            .get()
            .ok_or("restart refused: this run has no session file to resume (--no-session)")?;
        // Windows: the engine hands over through its launcher's file, so an engine started without a launcher cannot restart.
        #[cfg(windows)]
        if resume.launcher_file.is_none() {
            return Err("restart refused: this engine was not started by the spidair launcher".to_owned());
        }
        let agent = self
            .agent
            .get()
            .ok_or("restart refused: the engine is not ready for a restart")?;
        let runs = self
            .runs
            .get()
            .ok_or("restart refused: the engine is not ready for a restart")?;
        let (blockers, going_on) = stops(agent, Some(runs), who);
        if !force && !blockers.is_empty() {
            return Err(refusal(&blockers));
        }
        if self.lock_pending().is_some() {
            return Err(ALREADY_SCHEDULED.to_owned());
        }
        let cfg = agent.config();
        let resumed = resume_of(resume, &cfg.model.provider, &cfg.model.id, agent.chosen_thinking())?;
        let (candidate, same) = candidate(path)?;
        if same && !force {
            return Err(format!(
                "restart refused: {} is the build this engine is running; rebuild it first, or pass force:true to \
                 start it again",
                candidate.display()
            ));
        }
        // Read before the preflight: a file replaced while it runs is not the one it checked.
        let stamp = std::fs::metadata(&candidate)
            .map(|meta| Stamp::of(&meta))
            .map_err(|e| format!("restart refused: {}: {e}", candidate.display()))?;
        let started = Instant::now();
        let answer = preflight(&candidate, &resumed.args, PREFLIGHT_TIMEOUT)?;
        let meta = Meta {
            from: crate::build_identity::build_commit().to_owned(),
            from_version: env!("CARGO_PKG_VERSION").to_owned(),
            to: answer.commit,
            to_version: answer.version,
            preflight: started.elapsed(),
            reason: reason.map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned),
            who,
        };
        // The check above ran before the preflight: another request may have stored its restart meanwhile.
        let stored = store_once(
            &self.pending,
            Pending {
                candidate: candidate.clone(),
                stamp,
                force,
                meta: meta.clone(),
                resumed: resumed.clone(),
            },
        );
        if !stored {
            return Err(ALREADY_SCHEDULED.to_owned());
        }
        // The run ends with this turn's tool results (no request the hand-over would cut off): the hand-over then
        // happens at the run's end, with nothing in flight.
        agent.stop_after_turn();
        Ok(Accepted {
            candidate,
            resumed,
            meta,
            resumes: going_on,
        })
    }

    fn lock_pending(&self) -> MutexGuard<'_, Option<Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the request waiting for the hand-over, if there is one.
    fn take_pending(&self) -> Option<Pending> {
        self.lock_pending().take()
    }
}

/// The refusal of a request while another restart of this turn is scheduled.
const ALREADY_SCHEDULED: &str = "restart refused: a restart is already scheduled for the end of this turn";

/// A slot a value is stored in under its lock. [`store_once`] runs on it; the exploration tests (`restart/race.rs`)
/// run the same function on a model-checked lock.
trait Slot<T> {
    fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R;
}

impl<T> Slot<T> for Mutex<T> {
    fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        change(&mut self.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Stores `value` in an empty slot, and says whether it did. The check and the store are one critical section: a request
/// that found the slot empty before its preflight (which takes seconds) does not overwrite the restart another request
/// stored meanwhile.
fn store_once<V>(slot: &impl Slot<Option<V>>, value: V) -> bool {
    slot.update(|current| {
        if current.is_some() {
            return false;
        }
        *current = Some(value);
        true
    })
}

impl Accepted {
    /// The model's answer: the restart is scheduled, and what the new engine will do.
    fn tool_text(&self, force: bool) -> String {
        let meta = &self.meta;
        let mut text = format!(
            "restart scheduled: {} (preflight {:.1}s, {} -> {})\n\
             It happens when this turn ends, in the same terminal (the run ends there, so no model request is \
             cut off): the new engine resumes this session ({}) on {}/{} (thinking {}).",
            display_path(&self.candidate),
            meta.preflight.as_secs_f64(),
            meta.from_version,
            meta.to_version,
            self.resumed.session.display(),
            self.resumed.provider,
            self.resumed.model,
            self.resumed.thinking.as_str()
        );
        if force {
            text.push_str("\nforce was set: any background jobs or subagent runs still going are stopped.");
        }
        text.push_str(
            "\nThe turn's tool results are saved and the run ends there (no further model request); the new engine \
             continues this run by itself. Nothing else is needed from you.",
        );
        text
    }

    /// The operator's notice: now, or at the end of the run.
    fn operator_text(&self) -> String {
        let resumes = match self.resumes {
            0 => String::new(),
            1 => "; 1 agent will be resumed".to_owned(),
            n => format!("; {n} agents will be resumed"),
        };
        format!(
            "restarting into spidair {} ({} -> {}, preflight {:.1}s){resumes}",
            self.meta.to_version,
            self.meta.from_version,
            self.meta.to_version,
            self.meta.preflight.as_secs_f64()
        )
    }
}

/// The tool the model calls. Created before the agent (the lazy registry needs its definition), attached after it.
pub(crate) struct RestartTool {
    handle: Arc<Handle>,
}

impl RestartTool {
    pub(crate) fn new(handle: Arc<Handle>) -> Self {
        Self { handle }
    }
}

impl Tool for RestartTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: TOOL_NAME.into(),
            description: "Restart the engine into a rebuilt spidair binary and keep working in the same session and \
                terminal. Use it after you changed the engine and built the new binary; `path` is the candidate and \
                defaults to the binary this engine was started from (a rebuild in place replaces that file). The new \
                binary must pass a preflight that starts it, loads this session and prints its version.\n\n\
                DANGER: a restart into a binary that cannot start leaves the operator with no running agent and \
                blocks all progress. Before calling, make sure the new build starts in the operator's terminal: it \
                was built for this host, for this user, with the features this engine was built with, and the same \
                session opens in it (the preflight checks that, but it is not a substitute for a build you know \
                works). Never call it while background jobs or async subagent runs still go: a restart stops them, \
                so wait for them (or pass force:true only when that loss is intended).\n\n\
                Calling it while the user is away is allowed and intended: the preflight guarantees the new build \
                starts and loads this session, the session continues by itself, and away mode (with its events and \
                the todo list) is carried into the new engine, so nothing waits for the user.\n\n\
                The restart happens when this turn ends: the turn's tool results are saved, the run ends there \
                (no further model request is made), and then the terminal is restored and the new engine resumes \
                this session. The new engine continues the run by itself with your `reason`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Candidate binary (default: the binary this engine was started from)"
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why the engine restarts; the new engine carries it into the continuation"
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Restart even while background jobs or subagent runs still go, and even when the candidate is the running build"
                    }
                }
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let handle = Arc::clone(&self.handle);
        Box::pin(async move {
            let string = |key: &str| -> std::result::Result<Option<String>, String> {
                match args.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::String(text)) => Ok(Some(text.clone())),
                    Some(_) => Err(format!("\"{key}\" must be a string")),
                }
            };
            let (path, reason) = match (string("path"), string("reason")) {
                (Ok(path), Ok(reason)) => (path, reason),
                (Err(e), _) | (_, Err(e)) => return Ok(ToolOutcome::Done(ToolOutput::error(e))),
            };
            let force = match args.get("force") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(force)) => *force,
                Some(_) => return Ok(ToolOutcome::Done(ToolOutput::error("\"force\" must be a boolean"))),
            };
            let result = tokio::task::spawn_blocking(move || {
                handle.request(path.as_deref(), reason.as_deref(), force, Who::Agent)
            })
            .await;
            Ok(ToolOutcome::Done(match result {
                Ok(Ok(accepted)) => ToolOutput::text(accepted.tool_text(force)).with_details(json!({
                    "candidate": accepted.candidate.display().to_string(),
                    "session": accepted.resumed.session.display().to_string(),
                    "provider": accepted.resumed.provider,
                    "model": accepted.resumed.model,
                    "thinking": accepted.resumed.thinking.as_str(),
                    "from": accepted.meta.from,
                    "to": accepted.meta.to,
                    "preflightSecs": accepted.meta.preflight.as_secs_f64(),
                })),
                Ok(Err(message)) => ToolOutput::error(message),
                Err(e) => ToolOutput::error(format!("restart failed: {e}")),
            }))
        })
    }
}

/// A path as the operator reads it: the Windows extended-length prefix that `canonicalize` adds (`\\?\`, or `\\?\UNC\`
/// for a share) is dropped.
fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else if let Some(plain) = text.strip_prefix(r"\\?\") {
        plain.to_owned()
    } else {
        text
    }
}

/// What the status line names while the candidate is checked: its path as the operator reads it. The version is only
/// known once the candidate has answered, so the line names the path.
fn candidate_target(path: &str) -> String {
    match candidate((!path.is_empty()).then_some(path)) {
        Ok((candidate, _)) => display_path(&candidate),
        Err(_) => "the new build".to_owned(),
    }
}

/// The footer's status line while a candidate is checked: `Restarting into <target>: checking the new build… 1.2 s`, its
/// time redrawn every [`TICK`]. Dropping it ends the line: the task that draws it removes the line as its
/// last message, so no tick can land after the removal.
struct Checking {
    _stop: oneshot::Sender<()>,
}

impl Checking {
    fn start(ui: UnboundedSender<UiRequest>, target: String) -> Self {
        let started = Instant::now();
        let (stop, mut stopped) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            loop {
                tokio::select! {
                    _ = &mut stopped => {
                        ui.send(UiRequest::RestartCheck { text: None }).ok();
                        return;
                    }
                    _ = tick.tick() => {
                        let text = format!(
                            "Restarting into {target}: checking the new build\u{2026} {}",
                            seconds(started.elapsed())
                        );
                        ui.send(UiRequest::RestartCheck { text: Some(text) }).ok();
                    }
                }
            }
        });
        Self { _stop: stop }
    }
}

/// `/restart [path]`: the operator asks for the same checks, without a continuation and with no way to force. Working
/// subagent runs do not refuse it (see [`stops`]).
/// Answers whether a restart is now waiting for the end of the turn (or the caller's immediate hand-over).
pub(crate) async fn command(ui: &UnboundedSender<UiRequest>, handle: Arc<Handle>, path: String) -> bool {
    let candidate = path.trim().to_owned();
    // The status line is drawn at once: the check of the candidate takes seconds on a long session.
    let target = candidate_target(&candidate);
    let checking = Checking::start(ui.clone(), target);
    let asked = Arc::clone(&handle);
    let result = tokio::task::spawn_blocking(move || {
        let path = (!candidate.is_empty()).then_some(candidate.as_str());
        // No path on the running build: there is nothing to hand over, so it is a notice, not a refusal.
        if path.is_none() && running_default() {
            return Err((Level::Info, already_running_text()));
        }
        asked
            .request(path, None, false, Who::Operator)
            .map_err(|message| (Level::Error, message))
    })
    .await;
    drop(checking);
    match result {
        Ok(Ok(accepted)) => {
            ui.send(UiRequest::Notify {
                text: accepted.operator_text(),
                level: Level::Info,
            })
            .ok();
            true
        }
        Ok(Err((level, text))) => {
            ui.send(UiRequest::Notify { text, level }).ok();
            false
        }
        Err(e) => {
            ui.send(UiRequest::Notify {
                text: format!("restart failed: {e}"),
                level: Level::Error,
            })
            .ok();
            false
        }
    }
}

/// Whether the default candidate (what a `/restart` with no path runs) is the build this engine is running.
fn running_default() -> bool {
    matches!(candidate(None), Ok((_, true)))
}

/// The notice a `/restart` with no path gets on the running build: the way to run another one.
fn already_running_text() -> String {
    format!(
        "already running this build ({}); /restart <path> runs another one",
        crate::build_identity::version_string()
    )
}

/// Writes the carried state entry before the hand-over: the extensions' state and the messages the queues held, under
/// the commit that wrote them. The new engine restores the extensions' state only when its `SPIDAIR_RESTARTED` is that
/// commit and no restart marker follows it (see `carried_state_of`), so a state an earlier restart left in the session
/// is never picked up. On failure the taken queues are put back and the error text is returned for the notice.
fn write_carried(
    session: &SharedSession,
    from: &str,
    host: &ExtHost,
    agent: &Agent,
    voice: Option<Value>,
) -> std::result::Result<(), String> {
    let carried = host.carried_state();
    let (steering, follow_up) = agent.take_for_hand_over();
    let queued = CarriedQueues { steering, follow_up };
    let mut data = json!({"from": from, "extensions": carried});
    data["voice"] = voice.unwrap_or_default();
    if !queued.is_empty() {
        match serde_json::to_value(&queued) {
            Ok(value) => data["queued"] = value,
            Err(e) => {
                agent.keep_running(queued.steering, queued.follow_up);
                return Err(format!(
                    "restart cancelled: the queued messages could not be saved ({e}); the engine keeps running with \
                     this session"
                ));
            }
        }
    }
    if let Err(e) = lock(session).append_custom(CARRIED_ENTRY, Some(data)) {
        agent.keep_running(queued.steering, queued.follow_up);
        return Err(format!(
            "restart cancelled: the restart's state could not be saved ({e}); the engine keeps running with this \
             session"
        ));
    }
    Ok(())
}

/// Hands a waiting request over: the session is flushed first (a new session's first lines may still be pending), then
/// the extensions' state is written into it. Then this engine stops: no run starts again, its background jobs and
/// subagent runs are cancelled and have stopped, and the session file is given to the new build (see [`stop_for_hand_over`]).
/// Only then the UI thread restores the terminal and starts the candidate (on Windows, the launcher starts it once this
/// engine has exited). The writes above come first, so a failure there still leaves the engine running.
/// Answers whether a hand-over was asked for (false when no request waits, or when it had to be cancelled: the run the restart
/// ended then goes on), so the caller can stop feeding the run that is about to end. Must run on the tokio runtime: the stop is a task of its own.
///
/// What goes with the candidate before the `exec` is what lets an operator who is away leave the restart to the agent:
/// the extensions' state in the session (the new engine finds away mode on, with the same `since` and events) and the
/// approval mode and session grants in its environment, so nothing in the new engine waits for a human who is not
/// there.
pub(crate) fn hand_over(
    handle: &Arc<Handle>,
    ui: &UnboundedSender<UiRequest>,
    session: Option<&SharedSession>,
    approver: &Approver,
    host: &ExtHost,
) -> bool {
    let Some(pending) = handle.take_pending() else {
        return false;
    };
    let (Some(resume), Some(agent)) = (handle.resume.get(), handle.agent.get()) else {
        return false;
    };
    let ready = still_valid(&pending, resume, agent, handle.runs.get()).and_then(|()| {
        let Some(session) = session else { return Ok(()) };
        lock(session)
            .flush_pending()
            .map_err(|e| format!("restart cancelled: the session could not be flushed: {e}"))?;
        let voice = handle.voice.get().and_then(|voice| voice());
        write_carried(session, &pending.meta.from, host, agent, voice)
    });
    if let Err(why) = ready {
        cancel(agent, ui, why);
        return false;
    }
    let handover = Handover {
        env: restart_env(
            &pending.meta,
            Some(approver),
            handle.plan.get().map(PlanMode::enabled),
            std::env::current_dir().ok().as_deref(),
        ),
        program: pending.candidate,
        args: pending.resumed.args,
        launcher_file: resume.launcher_file.clone(),
    };
    let candidate = handover.program.clone();
    let stamp = pending.stamp;
    let fail = Arc::clone(handle);
    let agent = agent.clone();
    let session = session.cloned();
    let ui = ui.clone();
    let shell = handle.shell.get().cloned();
    tokio::spawn(async move {
        if let Some(shell) = shell {
            shell.stop().await;
        }
        // The command's result went into the agent's events: let the subscriber that saves the session write it
        // before the session file is handed over. A subscriber that never pulls (a slow extension, a hung screen)
        // does not hold the restart: after the wait it is left behind, and what may be missing is logged.
        if !agent.flush_subscribers_within(FLUSH_WAIT).await {
            log_hand_over(
                "hand-over: an agent event subscriber did not pull within 5 s; the session file is handed over without waiting: an event not yet written, such as a user command's result, may be missing from the new engine's conversation",
            );
        }
        stop_for_hand_over(&agent, session.as_ref()).await;
        // The stop takes seconds when a turn or a job is ending: a rebuild or an install in place may have replaced the
        // candidate since `still_valid` checked it. A file that is now another build is run through the same preflight
        // and checked once more; a broken, missing or still changing file is never started unchecked. The engine had
        // stopped for the restart, so then it ends with the session kept (as when the new build fails to start); the
        // messages it took are offered again at the next start.
        if !confirm_candidate(&candidate, stamp, &handover.args).await {
            let text = format!(
                "restart failed: {} changed, is gone, or failed its preflight before the hand-over; the engine had \
                 stopped for the restart, so it ends here",
                candidate.display()
            );
            log_hand_over(&text);
            fail.set_failed(text.clone());
            ui.send(UiRequest::Notify {
                text,
                level: Level::Error,
            })
            .ok();
            ui.send(UiRequest::Stop).ok();
            return;
        }
        ui.send(UiRequest::Handover(handover)).ok();
    });
    true
}

/// The candidate checked again after the engine stopped: the same file `stamp` names, or another build that passes the
/// same preflight (a rebuild or an install in place during the stop). A file that fails the preflight, is gone, or
/// changes while the preflight reads it is tried up to three times, about a second apart. True only for a file whose
/// stamp was checked after its preflight: the one started is the one checked.
async fn confirm_candidate(candidate: &Path, stamp: Stamp, args: &[OsString]) -> bool {
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let Ok(before) = std::fs::metadata(candidate).map(|meta| Stamp::of(&meta)) else {
            log_hand_over(&format!(
                "hand-over: {} is gone after the stop; checking again",
                candidate.display()
            ));
            continue;
        };
        if before == stamp {
            return true;
        }
        let (path, given) = (candidate.to_path_buf(), args.to_vec());
        let checked = tokio::task::spawn_blocking(move || preflight(&path, &given, PREFLIGHT_TIMEOUT))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(why) = checked {
            log_hand_over(&format!(
                "hand-over: {} failed its preflight after the stop: {why}",
                candidate.display()
            ));
            continue;
        }
        let now = std::fs::metadata(candidate).map(|meta| Stamp::of(&meta));
        if now.is_ok_and(|now| now == before) {
            log_hand_over(&format!(
                "hand-over: {} changed during the stop and passed its preflight",
                candidate.display()
            ));
            return true;
        }
    }
    false
}

/// What the old engine does before the new build takes over, in this order: the agent stops (no run starts from here on,
/// so no job result, queued message or typed prompt starts a turn), its background jobs are cancelled and have stopped
/// (see `Agent::halt`), the subagent runs' children are killed, and the session file is handed over (this engine writes
/// nothing more to it, and the new build opens it). The engine then waits on nothing, and reads no console input (the UI
/// thread parks it before the hand-over starts).
async fn stop_for_hand_over(agent: &Agent, session: Option<&SharedSession>) {
    let running: Vec<String> = agent
        .jobs()
        .into_iter()
        .filter(|job| job.status == JobStatus::Running)
        .map(|job| job.id)
        .collect();
    let busy = !agent.is_idle();
    log_hand_over(&format!(
        "hand-over: stopping: agent loop {}, {} running job(s) {:?}",
        if busy { "running a turn" } else { "idle" },
        running.len(),
        running
    ));
    // Before the jobs are cancelled: that suspends their runs, which the new build revives.
    spidair_subagents::runner::hold_live_for_resume();
    agent.halt(HALT_GRACE).await;
    // The exec that follows ends the tasks that would send a cancelled job's group its SIGKILL.
    tokio::task::spawn_blocking(spidair_tools::process::finish_group_kills)
        .await
        .ok();
    log_hand_over(
        "hand-over: agent loop stopped: no run starts from here on; running jobs cancelled and their tools awaited",
    );
    let subagents = spidair_subagents::runner::kill_children_for_restart();
    log_hand_over(&format!(
        "hand-over: subagent runs: {subagents} child process(es) killed"
    ));
    let providers = spidair_provider::external::names();
    spidair_provider::external::shutdown_all().await;
    log_hand_over(&format!(
        "hand-over: external providers stopped: {} ({:?}); they start again on the next request",
        providers.len(),
        providers
    ));
    // After the agent: no tool call starts a browser from here on. The new build could neither show nor stop this one, and the
    // profile it holds would keep the new build from starting its own.
    tokio::task::spawn_blocking(crate::stop_browsers).await.ok();
    log_hand_over("hand-over: browsers stopped; they start again on the next request");
    log_hand_over("hand-over: MCP servers: not stopped (this build has no MCP shutdown hook)");
    if let Some(session) = session {
        lock(session).release_hold();
        log_hand_over("hand-over: session writer released: this engine writes nothing more to the session file");
    }
    log_hand_over(&threads_line("hand-over: threads the old engine leaves"));
}

/// One line of the hand-over's log: the old engine's steps, the threads it leaves, and the new engine's start (see
/// [`after_restart_from`]), in `spidair.log`.
pub(crate) fn log_hand_over(line: &str) {
    spidair_types::log_line(line);
}

/// The threads of this process as the log names them: the count, and each name with how many threads carry it.
pub(crate) fn threads_line(label: &str) -> String {
    match spidair_proctree::thread_names() {
        None => format!("{label}: threads not listed on this platform"),
        Some(names) => {
            let mut counts: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
            for name in &names {
                *counts.entry(name.as_str()).or_default() += 1;
            }
            let listed: Vec<String> = counts
                .iter()
                .map(|(name, count)| {
                    if *count == 1 {
                        (*name).to_owned()
                    } else {
                        format!("{name} x{count}")
                    }
                })
                .collect();
            format!("{label}: {} thread(s): {}", names.len(), listed.join(", "))
        }
    }
}

/// Hands the new engine the extensions' state the old one wrote before the hand-over, and records the restart in the
/// extensions that keep one (away). Only for a restart this process came from: the state must be the one that restart
/// wrote (see [`carried_state_of`]), so an ordinary start of the session restores nothing.
pub(crate) fn restore_carried_state(ext: &Ext, agent: &Agent) {
    let Some(report) = report() else {
        return;
    };
    let Some(session) = ext.session.as_ref() else {
        return;
    };
    let entries = carried_entries(&lock(session));
    let Some(state) = carried_state_of(&entries, &report.from) else {
        return;
    };
    ext.restore_state(agent, &state);
    ext.note(agent, NOTE_RESTART, &restart_event(&report));
}

/// The restart as the extensions' state records it (away's "while you were away" report): the line the operator sees
/// and the reason the agent gave, so the report says why the engine restarted.
pub(crate) fn restart_event(report: &Report) -> String {
    match &report.reason {
        Some(reason) => format!("{}: {reason}", line(report)),
        None => line(report),
    }
}

/// The restart entries of the session's active path, the only ones the hand-over reads: picked through the index, so a
/// long session's other entries are not parsed.
fn carried_entries(session: &Session) -> Vec<Entry> {
    session
        .path_named(&[], &[CARRIED_ENTRY, ENTRY_TYPE], false)
        .unwrap_or_default()
}

/// The extensions' state the restart this process came from wrote: the newest [`CARRIED_ENTRY`] of the session, if it is
/// the newest of the restart entries (no [`ENTRY_TYPE`] marker comes after it) and its `from` is the commit named by
/// `SPIDAIR_RESTARTED`. The marker of this restart is written by the new engine after this read, so the newest marker is
/// the one of the restart before: a state older than it was restored by that restart's engine, and a state of another
/// commit is not this restart's. Anything else restores nothing.
fn carried_data_of<'a>(entries: &'a [Entry], from: &str) -> Option<&'a Value> {
    let newest = entries.iter().rev().find_map(|entry| match entry {
        Entry::Custom(custom) if custom.custom_type == CARRIED_ENTRY || custom.custom_type == ENTRY_TYPE => {
            Some(custom)
        }
        _ => None,
    })?;
    if newest.custom_type != CARRIED_ENTRY {
        return None;
    }
    let data = newest.data.as_ref()?;
    (data.get(CARRIED_FROM).and_then(Value::as_str) == Some(from)).then_some(data)
}

fn carried_state_of(entries: &[Entry], from: &str) -> Option<Value> {
    carried_data_of(entries, from)?.get("extensions").cloned()
}

/// Voice mode before the restart this process came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceBefore {
    /// An ordinary start, or voice was off.
    Off,
    /// The engine before was a build that does not say.
    Unknown,
    /// It was on, and the mic muted or not.
    On { muted: bool },
}

/// Voice mode before the restart this process came from. Read before [`after_restart`] writes its marker.
pub(crate) fn carried_voice(session: Option<&SharedSession>) -> VoiceBefore {
    let Some(report) = report() else {
        return VoiceBefore::Off;
    };
    let entries = session
        .map(|session| carried_entries(&lock(session)))
        .unwrap_or_default();
    carried_voice_of(&entries, &report.from)
}

pub(crate) fn carried_voice_of(entries: &[Entry], from: &str) -> VoiceBefore {
    match carried_data_of(entries, from).and_then(|data| data.get("voice")) {
        None => VoiceBefore::Unknown,
        Some(Value::Null) => VoiceBefore::Off,
        Some(voice) => VoiceBefore::On {
            muted: voice["muted"].as_bool().unwrap_or(false),
        },
    }
}

/// The queues the hand-over of this restart carried, from the session entries; empty when none were carried or the
/// entry is not this restart's.
fn carried_queue_of(entries: &[Entry], from: &str) -> CarriedQueues {
    carried_data_of(entries, from)
        .and_then(|data| data.get("queued"))
        .and_then(|queued| serde_json::from_value(queued.clone()).ok())
        .unwrap_or_default()
}

/// What a restart asked for by `who` would stop for good, one line each, and how many working subagent runs it stops
/// that the new engine resumes. The model's restart counts every job and run as lost (it says `force` to stop them);
/// the operator's `/restart` goes ahead over the runs of the open session and the jobs that wait for runs.
fn stops(agent: &Agent, runs: Option<&Arc<Registry>>, who: Who) -> (Vec<String>, usize) {
    let mut jobs = agent.jobs();
    let mut nodes = runs.map(|runs| runs.snapshot()).unwrap_or_default();
    let mut resumes = 0;
    if who == Who::Operator
        && let Some(runs) = runs
        && let Some(open) = runs.open_session()
    {
        jobs.retain(|job| !agent.is_delegated_job(&job.id));
        nodes.retain(|run| {
            let own = runs.run_session(&run.id).flatten().as_ref() == Some(&open);
            resumes += usize::from(own && matches!(run.status, RunStatus::Queued | RunStatus::Running));
            !own
        });
    }
    (running(&jobs, &nodes), resumes)
}

/// Refuses a restart while things run: one line per running job and subagent run.
pub(crate) fn running(jobs: &[JobInfo], runs: &[RunNode]) -> Vec<String> {
    let mut lines: Vec<String> = jobs
        .iter()
        .filter(|job| job.status == JobStatus::Running)
        .map(|job| {
            format!(
                "job {} ({}: {})",
                job.id,
                job.tool_name,
                job.summary.lines().next().unwrap_or_default()
            )
        })
        .collect();
    lines.extend(runs.iter().filter(|run| !run.status.is_final()).map(|run| {
        let activity: String = run
            .activity
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(120)
            .collect();
        format!("subagent run {} ({}: {activity})", run.id, run.agent)
    }));
    lines
}

/// The refusal for `blockers`.
fn refusal(blockers: &[String]) -> String {
    format!(
        "restart refused: {} still running; a restart would stop {}:\n{}\nWait for them (job wait, subagent \
         action=status) and call again, or pass force:true when stopping them is intended.",
        count(blockers.len()),
        if blockers.len() == 1 { "it" } else { "them" },
        blockers.join("\n")
    )
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 thing is".to_owned()
    } else {
        format!("{n} things are")
    }
}

/// The session the restart resumes now, with the model and thinking level the live engine runs. The live session's
/// pending lines are written first, as the hand-over writes them: a session whose first message is still in flight has
/// no file yet, and that is the session the engine is writing, not a fresh one. Refused when the file is not there after
/// that (removed while the engine runs): a restart never starts a fresh session.
fn resume_of(
    resume: &Resume,
    provider: &str,
    model: &str,
    thinking: ThinkingLevel,
) -> std::result::Result<Resumed, String> {
    let session = {
        let mut live = lock(&resume.session);
        live.flush_pending()
            .map_err(|e| format!("restart refused: the session could not be written: {e}"))?;
        live.path().to_path_buf()
    };
    if !session.is_file() {
        return Err(format!(
            "restart refused: the session file {} does not exist (it was removed while the engine runs); a restart \
             does not start a fresh session",
            session.display()
        ));
    }
    let args = resume_args(&resume.launch, &session, provider, model, thinking);
    Ok(Resumed {
        session,
        provider: provider.to_owned(),
        model: model.to_owned(),
        thinking,
        args,
    })
}

/// What the new engine was started with: `None` for an ordinary start.
pub(crate) fn report() -> Option<Report> {
    report_from(start_value)
}

pub(crate) fn report_from(env: impl Fn(&str) -> Option<String>) -> Option<Report> {
    let from = env("SPIDAIR_RESTARTED").filter(|value| !value.trim().is_empty())?;
    Some(Report {
        from,
        from_version: env("SPIDAIR_RESTART_FROM_VERSION").filter(|value| !value.trim().is_empty()),
        to: env("SPIDAIR_RESTART_TO")
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| crate::build_identity::build_commit().to_owned()),
        preflight_secs: env("SPIDAIR_RESTART_PREFLIGHT")
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0.0),
        reason: env("SPIDAIR_RESTART_REASON").filter(|value| !value.trim().is_empty()),
        agent: env("SPIDAIR_RESTART_AGENT").as_deref() == Some("1"),
    })
}

/// The line the new engine shows and carries into the continuation: the versions the operator reads (a commit when the
/// old engine did not say its version).
pub(crate) fn line(report: &Report) -> String {
    format!(
        "engine restarted: {} -> {} (preflight {:.1}s)",
        report.from_version.as_deref().unwrap_or(&report.from),
        env!("CARGO_PKG_VERSION"),
        report.preflight_secs
    )
}

/// The new engine's start: the session entry and the line on screen. Answers the continuation the agent's request
/// deserves (`None` for an operator restart): the caller starts that run once the relay is subscribed, so no event of
/// it is lost.
pub(crate) fn after_restart(session: Option<&SharedSession>, ui: &UnboundedSender<UiRequest>) -> Option<RestartStart> {
    let report = report()?;
    Some(after_restart_from(session, ui, &report))
}

/// [`after_restart`] with the report given (tests), writing the marker, saying the line and reading back what the
/// hand-over carried: the agent's continuation (when it asked) and the queues' messages (in order).
pub(crate) fn after_restart_from(
    session: Option<&SharedSession>,
    ui: &UnboundedSender<UiRequest>,
    report: &Report,
) -> RestartStart {
    let text = line(report);
    let queued = session
        .map(|shared| carried_queue_of(&carried_entries(&lock(shared)), &report.from))
        .unwrap_or_default();
    let draft = start_value(spidair_tui::app::RESTART_DRAFT_ENV);
    log_hand_over(&format!(
        "restart: new engine started: from {} to {} ({}); draft: {}; queued steering: {}; queued follow-ups: {}",
        report.from,
        report.to,
        report.from_version.as_deref().unwrap_or("version unknown"),
        draft.as_deref().map_or_else(
            || start_value(spidair_tui::app::RESTART_DRAFT_FILE_ENV)
                .map_or_else(|| "none".to_owned(), |file| format!("in {file}")),
            |text| format!("{} chars {:?}", text.chars().count(), clip(text))
        ),
        queued.steering.iter().map(message_line).collect::<Vec<_>>().join(" | "),
        queued
            .follow_up
            .iter()
            .map(message_line)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    log_hand_over(&threads_line("restart: new engine threads"));
    if let Some(session) = session {
        let details = json!({
            "from": report.from,
            "to": report.to,
            "preflightSecs": report.preflight_secs,
            "reason": report.reason,
            "requestedBy": if report.agent { "agent" } else { "operator" },
        });
        if let Err(e) = lock(session).append_custom(ENTRY_TYPE, Some(details)) {
            ui.send(UiRequest::Notify {
                text: format!("{text} (the session entry could not be written: {e})"),
                level: Level::Warning,
            })
            .ok();
        }
    }
    ui.send(UiRequest::Notify {
        text: text.clone(),
        level: Level::Info,
    })
    .ok();
    RestartStart {
        continuation: report.agent.then(|| continuation(&text, report)),
        queued,
    }
}

/// `text` cut to the length a log line shows.
fn clip(text: &str) -> String {
    let head: String = text.chars().take(60).collect();
    if text.chars().count() > 60 {
        format!("{head}…")
    } else {
        head
    }
}

/// A queued message as a log line: its role and the start of its text.
fn message_line(message: &Message) -> String {
    let text = match message {
        Message::User(user) => user.content.text(),
        Message::Custom(custom) => custom.content.text(),
        other => other.role().to_owned(),
    };
    format!("{}: {:?}", message.role(), clip(&text))
}

/// The continuation message: the model asked for the restart, so the new engine resumes the run itself.
fn continuation(text: &str, report: &Report) -> String {
    let reason = report.reason.as_ref().map_or_else(String::new, |reason| {
        format!("\nYou asked for the restart because: {reason}")
    });
    format!(
        "{text}.\nYou asked to restart the engine in your previous turn. The engine is running again in this same \
         session and terminal, and this conversation is unchanged; continue the work you were doing.{reason}"
    )
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::preflight::managed_default;
    use super::preflight::{Answer, parse_version};
    use super::*;
    use spidair_session::Session;
    use spidair_subagents::model::RunStatus;

    mod hand_over;

    fn args(text: &[&str]) -> Args {
        use clap::Parser as _;
        Args::try_parse_from(std::iter::once("spidair").chain(text.iter().copied())).unwrap()
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn the_version_line_parses_and_garbage_does_not() {
        let answer = |version: &str, commit: &str| {
            Some(Answer {
                version: version.to_owned(),
                commit: commit.to_owned(),
            })
        };
        assert_eq!(parse_version("spidair 0.1.0 (abc123)\n"), answer("0.1.0", "abc123"));
        assert_eq!(
            parse_version("warning: x\nspidair 0.2.9 (abc123, dirty, 2026-12-17)\n"),
            answer("0.2.9", "abc123"),
            "the version is the word after `spidair`, the commit the first of the brackets"
        );
        assert_eq!(parse_version("spidair 0.1.0\n"), None);
        assert_eq!(parse_version("garbage\n"), None);
        assert_eq!(parse_version(""), None);
        assert!(version_line().starts_with("spidair "));
    }

    #[cfg(unix)]
    #[test]
    fn a_candidate_that_fails_its_preflight_is_refused_with_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "bad-spidair", "echo 'models.json: broken' >&2; exit 3");
        let error = preflight(&candidate, &[], Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("preflight"), "{error}");
        assert!(error.contains("failed"), "{error}");
        assert!(
            error.contains("models.json: broken"),
            "the stderr tail is quoted: {error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_candidate_that_hangs_or_prints_garbage_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let hang = script(dir.path(), "hang", "sleep 30");
        let started = Instant::now();
        let error = preflight(&hang, &[], Duration::from_millis(200)).unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the timeout kills the child"
        );
        let garbage = script(dir.path(), "garbage", "echo not-a-version; exit 0");
        let error = preflight(&garbage, &[], Duration::from_secs(5)).unwrap_err();
        assert!(error.contains("no version line"), "{error}");
        assert!(error.contains("not-a-version"), "{error}");
    }

    #[cfg(unix)]
    /// The preflight gives the candidate no terminal to ask on: a build that reads a line (a trust question, a
    /// first-run wizard, a model picker) sees the end of input at once instead of waiting for an operator who may be
    /// away. The old engine keeps running, so nothing at all waits.
    #[cfg(unix)]
    #[test]
    fn the_preflight_child_has_no_terminal_to_ask_on() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        // The preflight runs in a second process of this test binary whose stdin holds a line: an inherited stdin would
        // hand that line to the candidate, whatever this process's own stdin is.
        const SECOND_PROCESS: &str = "SPIDAIR_TEST_PREFLIGHT_ASKER";
        if std::env::var_os(SECOND_PROCESS).is_none() {
            let module = module_path!().split_once("::").expect("a module in the crate").1;
            let name = format!("{module}::the_preflight_child_has_no_terminal_to_ask_on");
            let mut second = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.as_str()])
                .env(SECOND_PROCESS, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            second.stdin.take().unwrap().write_all(b"yes\n").unwrap();
            let out = second.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(stdout.contains("1 passed"), "the second process ran the test: {stdout}");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let asker = script(
            dir.path(),
            "asks",
            "if read -r answer; then echo \"read an answer: $answer\" >&2; exit 9; fi\n\
             if [ -t 0 ]; then echo 'stdin is a terminal' >&2; exit 9; fi\n\
             echo 'spidair 0.1.0 (feedface)'; exit 0",
        );
        assert_eq!(
            preflight(&asker, &[], Duration::from_secs(10)).unwrap().commit,
            "feedface"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_preflight_child_answers_with_the_version_line() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "good", "echo 'spidair 0.1.0 (deadbeef)'; exit 0");
        let answer = preflight(&candidate, &[], Duration::from_secs(5)).unwrap();
        assert_eq!(answer.commit, "deadbeef");
        assert_eq!(answer.version, "0.1.0");
    }

    #[test]
    fn the_resume_arguments_keep_the_engine_and_drop_the_restart_conflicts() {
        let parsed = args(&[
            "-p",
            "the original prompt",
            "--continue",
            "--provider",
            "anthropic",
            "--model",
            "claude",
            "--thinking",
            "high",
            "--approve",
            "write",
            "--tools",
            "read,bash",
            "--plan",
            "--profile",
            "interactive",
            "--max-turns",
            "3",
            "--max-cost",
            "1.5",
        ]);
        // The live engine runs another model and thinking level than the launch's: the resume takes the live ones.
        let line: Vec<String> = resume_args(
            &launch_args(&parsed),
            Path::new("/tmp/session.jsonl"),
            "openai",
            "gpt-live",
            ThinkingLevel::Low,
        )
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
        let joined = line.join(" ");
        for expected in [
            "--model openai/gpt-live",
            "--thinking low",
            "--tools read,bash",
            "--plan",
            "--profile interactive",
            "--max-turns 3",
            "--max-cost 1.5",
            "--session /tmp/session.jsonl",
        ] {
            assert!(joined.contains(expected), "{expected} missing from {joined}");
        }
        for gone in [
            "-p",
            "--continue",
            "the original prompt",
            "--no-session",
            "--restart-preflight",
            "anthropic",
            "claude",
            "high",
            // The approval mode travels in the environment: `/approve` outranks the flag this engine started with.
            "--approve",
        ] {
            assert!(
                !line.iter().any(|value| value == gone),
                "{gone} must not reach the resume: {joined}"
            );
        }
        assert_eq!(line.last().map(String::as_str), Some("/tmp/session.jsonl"));
        assert_eq!(line[line.len() - 2], "--session");
    }

    /// The value after `name` in an argument list.
    fn flag(argv: &[OsString], name: &str) -> Option<String> {
        let at = argv.iter().position(|value| value.to_str() == Some(name))?;
        argv.get(at + 1).map(|value| value.to_string_lossy().into_owned())
    }

    /// A session file on disk (a session gets its file when it is flushed; the engine's first message does that).
    fn session_on_disk(dir: &Path) -> Session {
        let mut session = Session::create(dir, dir).unwrap();
        session.flush_pending().unwrap();
        session
    }

    #[test]
    fn a_restart_resumes_the_session_the_engine_switched_to_with_its_model_and_thinking() {
        let dir = tempfile::tempdir().unwrap();
        let first = session_on_disk(dir.path());
        let second = session_on_disk(dir.path());
        let (first_path, second_path) = (first.path().to_path_buf(), second.path().to_path_buf());
        // Launched with the first session and a Haiku model; the engine then switched in-process to the second session.
        let shared: SharedSession = Arc::new(Mutex::new(first));
        let resume = Resume {
            session: Arc::clone(&shared),
            launch: launch_args(&args(&["--model", "haiku", "--thinking", "off", "--tools", "read"])),
            launcher_file: None,
        };
        let at_start = resume_of(&resume, "anthropic", "opus", ThinkingLevel::High).unwrap();
        assert_eq!(
            flag(&at_start.args, "--session"),
            Some(first_path.to_string_lossy().into_owned())
        );
        assert_eq!(flag(&at_start.args, "--model").as_deref(), Some("anthropic/opus"));

        // `/resume`, `/new`, `/fork`, `/clone` and `/tree` replace what the shared handle holds.
        *lock(&shared) = second;
        let switched = resume_of(&resume, "anthropic", "opus", ThinkingLevel::Medium).unwrap();
        let argv = &switched.args;
        assert_eq!(switched.session, second_path);
        assert_eq!(
            flag(argv, "--session"),
            Some(second_path.to_string_lossy().into_owned())
        );
        assert_eq!(
            flag(argv, "--model").as_deref(),
            Some("anthropic/opus"),
            "the live model, not the launch's haiku"
        );
        assert_eq!(flag(argv, "--thinking").as_deref(), Some("medium"));
        assert!(
            argv.iter().all(|value| value.to_str() != Some("haiku")),
            "the launch's model does not reach the resume"
        );
        assert_eq!(
            flag(argv, "--tools").as_deref(),
            Some("read"),
            "the launch flags are kept"
        );
    }

    #[test]
    fn a_new_sessions_pending_lines_get_their_file_at_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = Session::create(dir.path(), dir.path()).unwrap();
        let path = fresh.path().to_path_buf();
        assert!(!path.exists(), "a new session has no file until its lines are written");
        let resume = Resume {
            session: Arc::new(Mutex::new(fresh)),
            launch: Vec::new(),
            launcher_file: None,
        };
        let resumed = resume_of(&resume, "anthropic", "opus", ThinkingLevel::Off).unwrap();
        assert_eq!(resumed.session, path);
        assert!(
            path.is_file(),
            "the restart writes the live session's pending lines, as the hand-over does"
        );
    }

    #[test]
    fn a_restart_is_refused_when_the_session_file_was_removed() {
        let dir = tempfile::tempdir().unwrap();
        let session = session_on_disk(dir.path());
        let path = session.path().to_path_buf();
        std::fs::remove_file(&path).unwrap();
        let resume = Resume {
            session: Arc::new(Mutex::new(session)),
            launch: Vec::new(),
            launcher_file: None,
        };
        let error = resume_of(&resume, "anthropic", "opus", ThinkingLevel::Off).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        assert!(error.contains("does not start a fresh session"), "{error}");
        assert!(!path.exists(), "the refusal does not write the file back");
    }

    #[test]
    fn the_restart_variables_carry_the_line_the_reason_and_the_requester() {
        let meta = Meta {
            from: "aaaa".into(),
            from_version: "0.2.7".into(),
            to: "bbbb".into(),
            to_version: "0.2.9".into(),
            preflight: Duration::from_millis(1234),
            reason: Some("the parser fix is built".into()),
            who: Who::Agent,
        };
        let env = |key: &str| {
            restart_env(&meta, None, None, None)
                .into_iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        };
        assert_eq!(env("SPIDAIR_RESTARTED").as_deref(), Some("aaaa"));
        assert_eq!(env("SPIDAIR_RESTART_TO").as_deref(), Some("bbbb"));
        assert_eq!(env("SPIDAIR_RESTART_FROM_VERSION").as_deref(), Some("0.2.7"));
        assert_eq!(env("SPIDAIR_RESTART_PREFLIGHT").as_deref(), Some("1.2"));
        assert_eq!(
            env("SPIDAIR_RESTART_REASON").as_deref(),
            Some("the parser fix is built")
        );
        assert_eq!(env("SPIDAIR_RESTART_AGENT").as_deref(), Some("1"));
        let operator = Meta {
            who: Who::Operator,
            reason: None,
            ..meta.clone()
        };
        let report = report_from(|key| {
            restart_env(&operator, None, None, None)
                .into_iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        })
        .unwrap();
        assert!(!report.agent);
        assert_eq!(report.reason, None);
        assert_eq!(
            line(&report),
            format!(
                "engine restarted: 0.2.7 -> {} (preflight 1.2s)",
                env!("CARGO_PKG_VERSION")
            ),
            "the restart variables carry the old version"
        );
        let commit_only = report_from(|key| (key == "SPIDAIR_RESTARTED").then(|| "aaaa".to_owned())).unwrap();
        assert_eq!(
            line(&commit_only),
            format!(
                "engine restarted: aaaa -> {} (preflight 0.0s)",
                env!("CARGO_PKG_VERSION")
            ),
            "no version from the old engine: its commit names it"
        );
        let versioned = report_from(|key| match key {
            "SPIDAIR_RESTARTED" => Some("aaaa".to_owned()),
            "SPIDAIR_RESTART_FROM_VERSION" => Some("0.2.7".to_owned()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            line(&versioned),
            format!(
                "engine restarted: 0.2.7 -> {} (preflight 0.0s)",
                env!("CARGO_PKG_VERSION")
            ),
            "the versions the operator reads, not the commits"
        );
    }

    #[test]
    fn the_restart_variables_carry_the_live_approval_mode_and_the_session_grants() {
        let meta = Meta {
            from: "aaaa".into(),
            from_version: "0.2.7".into(),
            to: "bbbb".into(),
            to_version: "0.2.9".into(),
            preflight: Duration::from_millis(10),
            reason: None,
            who: Who::Agent,
        };
        let approver = Approver::new("/w", spidair_approve::Mode::Write);
        approver.restore_grants(&[("bash".into(), "cargo".into())]);
        let env = restart_env(&meta, Some(&approver), None, None);
        let value = |key: &str| {
            env.iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.clone())
                .map(|value| value.to_string_lossy().into_owned())
        };
        assert_eq!(value(crate::approve::INHERITED_MODE_ENV).as_deref(), Some("write"));
        assert_eq!(
            value(crate::approve::GRANTS_ENV).as_deref(),
            Some(r#"[["bash","cargo"]]"#),
            "the session's grants, in the shape `inherited_grants` reads"
        );
        // Without an approver (a test, or a mode that has none) neither variable is set.
        let bare = restart_env(&meta, None, None, None);
        assert!(
            bare.iter()
                .all(|(name, _)| name != crate::approve::INHERITED_MODE_ENV && name != crate::approve::GRANTS_ENV)
        );
    }

    #[test]
    fn the_restarts_event_carries_the_reason_when_there_is_one() {
        let mut report = report_from(|key| (key == "SPIDAIR_RESTARTED").then(|| "abc".to_owned())).unwrap();
        assert_eq!(
            restart_event(&report),
            line(&report),
            "an operator restart has no reason"
        );
        report.reason = Some("the parser fix is built".into());
        let event = restart_event(&report);
        assert!(event.starts_with("engine restarted: abc -> "), "{event}");
        assert!(event.ends_with(": the parser fix is built"), "{event}");
    }

    #[test]
    fn a_start_without_the_restart_variable_reports_nothing() {
        assert!(report_from(|_| None).is_none());
        let report = report_from(|key| (key == "SPIDAIR_RESTARTED").then(|| "abc".to_owned())).unwrap();
        assert_eq!(report.to, crate::build_identity::build_commit());
        assert!(!report.agent);
    }

    #[test]
    fn the_blockers_are_the_running_jobs_and_subagent_runs() {
        let job = |id: &str, status| JobInfo {
            id: id.into(),
            tool_call_id: "call".into(),
            tool_name: "bash".into(),
            summary: "sleep 60".into(),
            status,
            logs: Vec::new(),
        };
        let run = |id: &str, status| RunNode {
            pid: None,
            id: id.into(),
            parent: None,
            agent: "reviewer".into(),
            model: None,
            thinking: None,
            task: "review".into(),
            status,
            depth: 0,
            cwd: PathBuf::from("/tmp"),
            worktree: None,
            output: PathBuf::from("/tmp/out.md"),
            started_ms: 0,
            ended_ms: None,
            turns: 1,
            tool_calls: 2,
            tokens: 3,
            cache_read: 0,
            cost_usd: 0.0,
            subtree_tokens: 0,
            subtree_cost_usd: 0.0,
            allocation: None,
            activity: "reading files".into(),
            question: None,
            children: Vec::new(),
        };
        let blockers = running(
            &[job("job-1", JobStatus::Running), job("job-2", JobStatus::Done)],
            &[
                run("run-1", RunStatus::Running),
                run("run-2", RunStatus::Done),
                run("run-3", RunStatus::Waiting),
            ],
        );
        assert_eq!(blockers.len(), 3, "{blockers:?}");
        assert!(blockers[0].contains("job-1") && blockers[0].contains("sleep 60"));
        assert!(blockers[1].contains("run-1") && blockers[1].contains("reviewer"));
        assert!(blockers[2].contains("run-3"));
        let text = refusal(&blockers);
        assert!(text.contains("3 things are still running"), "{text}");
        assert!(text.contains("force:true"), "{text}");
        let one = refusal(&blockers[..1]);
        assert!(one.contains("1 thing is still running"), "{one}");
        assert_eq!(running(&[], &[]), Vec::<String>::new());
    }

    #[test]
    fn a_handle_without_a_session_or_an_agent_refuses() {
        let handle = Handle::default();
        let error = handle.request(None, None, true, Who::Agent).unwrap_err();
        assert!(error.contains("no session file"), "{error}");
    }

    /// A session entry of `custom_type` with `data`, as the engine writes it.
    fn custom_entry(custom_type: &str, data: Value) -> Entry {
        Entry::Custom(spidair_session::CustomEntry {
            custom_type: custom_type.to_owned(),
            data: Some(data),
            id: "entry".to_owned(),
            parent_id: None,
            timestamp: String::new(),
            extra: spidair_types::Extra::new(),
        })
    }

    /// The session entry the hand-over writes before the `exec`, as the old engine writes it.
    fn carried_entry(from: &str, away: &Value) -> Entry {
        custom_entry(CARRIED_ENTRY, json!({"from": from, "extensions": {"away": away}}))
    }

    /// The `engine_restart` marker the new engine writes once it is up (`after_restart`).
    fn marker_entry(from: &str) -> Entry {
        custom_entry(ENTRY_TYPE, json!({"from": from}))
    }

    #[test]
    fn the_carried_state_is_restored_only_by_the_restart_that_wrote_it() {
        assert_eq!(
            carried_state_of(
                &[marker_entry("zzzz"), carried_entry("aaaa", &json!({"since": 1.0}))],
                "aaaa"
            ),
            Some(json!({"away": {"since": 1.0}})),
            "the state written after the last marker is this restart's"
        );
        assert_eq!(
            carried_state_of(&[carried_entry("aaaa", &json!({"since": 1.0}))], "bbbb"),
            None,
            "an entry of another build is not this restart's"
        );
        assert_eq!(carried_state_of(&[], "aaaa"), None);
        assert_eq!(
            carried_state_of(&[marker_entry("aaaa")], "aaaa"),
            None,
            "a marker alone carries no extension state"
        );
    }

    /// A state older than the newest marker belongs to an earlier restart, which its own engine restored. A restart that
    /// wrote no state (an engine from before the state was always written) must not bring that one back: away turned
    /// off since would be on again.
    #[test]
    fn a_state_older_than_the_last_restart_marker_restores_nothing() {
        let entries = vec![
            carried_entry("aaaa", &json!({"awayOff": false, "since": 1.0})),
            marker_entry("aaaa"),
            custom_entry("message", json!({})),
        ];
        assert_eq!(
            carried_state_of(&entries, "aaaa"),
            None,
            "the on state of the earlier restart is not restored by a later one"
        );
        // The same state with no marker after it is this restart's, and a later state of this build replaces it.
        let mut written = entries[..1].to_vec();
        written.push(carried_entry("aaaa", &json!({"awayOff": true})));
        assert_eq!(
            carried_state_of(&written, "aaaa"),
            Some(json!({"away": {"awayOff": true}})),
            "the newest state wins"
        );
    }

    #[test]
    fn a_state_entry_without_its_extensions_restores_nothing() {
        let mut entry = carried_entry("aaaa", &json!({"since": 1.0}));
        if let Entry::Custom(custom) = &mut entry {
            custom.data = Some(json!({"from": "aaaa"}));
        }
        assert_eq!(carried_state_of(&[entry], "aaaa"), None);
    }

    /// The hand-over of the engine `host` (the one running now) into `candidate`: it writes the restart's state, then
    /// the `exec` (the new engine is the caller's next step).
    #[cfg(unix)]
    fn hand_over_into(
        handle: &Arc<Handle>,
        ui: &UnboundedSender<UiRequest>,
        shared: &SharedSession,
        approver: &Approver,
        host: &ExtHost,
        candidate: &Path,
    ) {
        handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
        assert!(
            hand_over(handle, ui, Some(shared), approver, host),
            "the restart hands over"
        );
    }

    /// The new engine's marker, written once it is up: after it restored the state (`after_restart` runs during the
    /// session's setup, after `restore_carried_state`).
    #[cfg(unix)]
    fn new_engine_starts(shared: &SharedSession) {
        lock(shared)
            .append_custom(ENTRY_TYPE, Some(json!({"from": crate::build_identity::build_commit()})))
            .unwrap();
    }

    /// What the new engine restores into `host` from the session, as `restore_carried_state` reads it.
    #[cfg(unix)]
    fn restore_into(shared: &SharedSession, host: &ExtHost, from: &str) {
        let entries = lock(shared).path_entries().unwrap_or_default();
        if let Some(state) = carried_state_of(&entries, from) {
            host.restore_state(&state);
        }
    }

    /// A hand-over writes its state entry even when no extension has state: the entry is then the restart's own, and an
    /// older state of the session is never the one the new engine reads.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hand_over_writes_its_state_entry_even_when_no_extension_has_state() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "empty-state-spidair", "echo 'spidair 0.2.0 (0e00)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let host = ExtHost::new(Arc::new(Allow), &["away".to_owned()], Vec::new());
        hand_over_into(&handle, &ui, &shared, &approver, &host, &candidate);
        let entries = lock(&shared).path_entries().unwrap();
        assert_eq!(
            carried_state_of(&entries, crate::build_identity::build_commit()),
            Some(json!({})),
            "the restart wrote its (empty) state"
        );
    }

    /// Away is on across a restart: the new engine restores it with the same `since`.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restart_with_away_on_restores_it_in_the_new_engine() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "away-on-spidair", "echo 'spidair 0.2.0 (a0a0)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let old = ExtHost::new(Arc::new(Allow), &[], Vec::new());
        old.command("afk", "");
        let since = old.carried_state()["away"]["since"].clone();
        hand_over_into(&handle, &ui, &shared, &approver, &old, &candidate);
        let new = ExtHost::new(Arc::new(Allow), &[], Vec::new());
        restore_into(&shared, &new, crate::build_identity::build_commit());
        assert_eq!(
            new.carried_state()["away"]["awayOff"],
            json!(false),
            "away is on in the new engine"
        );
        assert_eq!(new.carried_state()["away"]["since"], since, "the same since");
    }

    /// The regression: away on, the operator turns it off by typing and the agent has the report; the next restart writes
    /// that off state, so the engine after it stays off. Before the fix the restart after the turn-off wrote nothing (the
    /// off state was empty), and the `engine_restart_state` of the earlier restart, away on, was restored instead.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_away_turned_off_by_the_operator_stays_off_across_a_later_restart() {
        use spidair_ext::event::EventName;
        let dir = tempfile::tempdir().unwrap();
        let first_candidate = script(dir.path(), "away-off-first", "echo 'spidair 0.2.0 (0f01)'; exit 0");
        let second_candidate = script(dir.path(), "away-off-second", "echo 'spidair 0.2.0 (0f02)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let build = crate::build_identity::build_commit();

        // The first restart: away is on.
        let first = ExtHost::new(Arc::new(Allow), &[], Vec::new());
        first.command("afk", "");
        hand_over_into(&handle, &ui, &shared, &approver, &first, &first_candidate);

        // The new engine is a process of its own: it opens the session file with a handle of its own (the old engine's
        // handle is given away by the hand-over). It has away on; the operator is back and types, so away is off and the
        // report reaches the agent.
        let path = lock(&shared).path().to_path_buf();
        let (next_handle, next_shared) = attached_to(Session::open(&path).unwrap());
        let second = ExtHost::new(Arc::new(Allow), &[], Vec::new());
        restore_into(&next_shared, &second, build);
        new_engine_starts(&next_shared);
        assert_eq!(second.carried_state()["away"]["awayOff"], json!(false));
        second.emit(EventName::Input, json!({"text": "back", "source": "interactive"}));
        let report = second.carried_state()["away"]["reportNotice"]
            .as_str()
            .expect("the report waits for the agent")
            .to_owned();
        second.emit(
            EventName::MessageEnd,
            json!({"message": {"role": "custom", "customType": "system_notice", "content": report}}),
        );
        assert_eq!(second.carried_state()["away"]["awayOff"], json!(true));

        // The second restart, with away off: the engine after it restores off, not the on state of the first restart.
        hand_over_into(&next_handle, &ui, &next_shared, &approver, &second, &second_candidate);
        let third = ExtHost::new(Arc::new(Allow), &[], Vec::new());
        restore_into(&next_shared, &third, build);
        assert_eq!(
            third.carried_state()["away"]["awayOff"],
            json!(true),
            "away stays off across the restart"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_release_install_restarts_into_the_current_version_and_a_checkout_into_itself() {
        let home = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = spidair_update::Layout::for_home(home.path());
        let old = layout.root().join("versions/0.1.0/spidair");
        let new = layout.root().join("versions/0.1.1/spidair");
        for bin in [&old, &new] {
            std::fs::create_dir_all(bin.parent().unwrap_or_else(|| panic!("parent"))).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(bin, b"#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        }
        std::os::unix::fs::symlink("versions/0.1.1", layout.current_link()).unwrap_or_else(|e| panic!("{e}"));
        let picked = managed_default(&layout, &old);
        assert_eq!(
            std::fs::canonicalize(&picked).ok(),
            std::fs::canonicalize(&new).ok(),
            "the running 0.1.0 restarts into the current 0.1.1"
        );
        let checkout = home.path().join("src/engine/target/release/spidair");
        assert_eq!(
            managed_default(&layout, &checkout),
            checkout,
            "a dev build restarts into itself"
        );
    }

    /// A provider that never answers: the restart tests never start a run.
    struct Silent;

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

    /// A guard that lets every tool call through.
    struct Allow;

    impl spidair_agent::ToolHook for Allow {
        fn before(&self, _tool: &str, _args: &Value) -> std::result::Result<(), String> {
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    /// The handle of a run whose live session is on disk in `dir`, with an agent that never answers: what a restart
    /// is requested through.
    fn attached(dir: &Path) -> (Arc<Handle>, SharedSession) {
        attached_to(session_on_disk(dir))
    }

    /// [`attached`] for the session given: the engine that runs it, with its own handle on the session file.
    fn attached_to(session: Session) -> (Arc<Handle>, SharedSession) {
        let agent = Agent::new(spidair_agent::AgentConfig::new(
            Arc::new(Silent),
            spidair_types::Model::default(),
        ));
        attached_with(session, agent)
    }

    /// [`attached_to`] for the agent given.
    fn attached_with(session: Session, agent: Agent) -> (Arc<Handle>, SharedSession) {
        // The running binary is the test binary: a candidate script is then another build, as a rebuild would be.
        remember_exe();
        let shared: SharedSession = Arc::new(Mutex::new(session));
        let handle = Arc::new(Handle::default());
        handle.attach(
            &args(&[]),
            agent,
            Registry::new(shared_dir(&shared).join("runs")),
            Arc::clone(&shared),
        );
        (handle, shared)
    }

    /// The folder of a shared session's file (its runs folder is next to it in these tests).
    fn shared_dir(shared: &SharedSession) -> PathBuf {
        lock(shared).path().parent().map(Path::to_path_buf).unwrap_or_default()
    }

    fn host() -> ExtHost {
        ExtHost::new(Arc::new(Allow), &[], Vec::new())
    }

    /// The first line a job's command prints.
    #[cfg(unix)]
    async fn first_line(progress: &mut tokio::sync::mpsc::UnboundedReceiver<spidair_types::JobProgress>) -> String {
        loop {
            match progress.recv().await.unwrap() {
                spidair_types::JobProgress::LastLine(line) if !line.is_empty() => return line,
                _ => {}
            }
        }
    }

    /// The exec of a restart ends every task of this engine: a process group that ignores its SIGTERM gets the SIGKILL
    /// before it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hand_over_ends_a_command_that_ignores_sigterm() {
        use spidair_types::{Tool as _, ToolContext, ToolOutcome};
        let dir = tempfile::tempdir().unwrap();
        let (_handle, _shared) = attached(dir.path());
        let agent = Agent::new(spidair_agent::AgentConfig::new(
            Arc::new(Silent),
            spidair_types::Model::default(),
        ));
        let ctx = ToolContext {
            cwd: dir.path().to_path_buf(),
            ..ToolContext::default()
        };
        let command = "trap '' TERM; sleep 30 & echo $!; wait; sleep 30";
        let args = json!({"command": command, "background": true});
        let outcome = spidair_tools::BashTool::default().execute("c".into(), args, ctx).await;
        let Ok(ToolOutcome::Pending(mut job)) = outcome else {
            panic!("expected a job");
        };
        let mut progress = job.progress.take().unwrap();
        let sleeper = first_line(&mut progress).await;
        stop_for_hand_over(&agent, None).await;
        // The SIGKILL is the last thing the hand-over does to it, and the kernel ends the process a moment later. Without one
        // it would sleep for 30 s.
        let runs = || {
            std::fs::read_to_string(format!("/proc/{}/stat", sleeper.trim())).is_ok_and(|stat| !stat.contains(") Z"))
        };
        let sent = Instant::now();
        while runs() {
            assert!(
                sent.elapsed() < Duration::from_secs(5),
                "the job's process {sleeper} still runs"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The text of a tool result, for substring checks (its blocks' debug form).
    fn text_of(out: &ToolOutput) -> String {
        format!("{:?}", out.content)
    }

    #[cfg(unix)]
    #[test]
    fn a_restart_is_scheduled_once_for_the_end_of_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "next-spidair", "echo 'spidair 0.2.0 (cafe)'; exit 0");
        let (handle, _shared) = attached(dir.path());
        let accepted = handle
            .request(candidate.to_str(), Some("  the parser fix  "), false, Who::Operator)
            .unwrap();
        assert_eq!(accepted.meta.to, "cafe");
        assert_eq!(accepted.meta.reason.as_deref(), Some("the parser fix"));
        assert_eq!(accepted.candidate, std::fs::canonicalize(&candidate).unwrap());
        let text = accepted.tool_text(false);
        assert!(
            text.starts_with("restart scheduled:") && text.contains("-> 0.2.0"),
            "{text}"
        );
        assert!(!text.contains("force was set"), "{text}");
        assert!(
            accepted.operator_text().starts_with("restarting into "),
            "{}",
            accepted.operator_text()
        );
        let again = handle.request(candidate.to_str(), None, false, Who::Agent).unwrap_err();
        assert!(again.contains("already scheduled"), "{again}");
        let pending = handle.take_pending().expect("the scheduled restart");
        assert_eq!(pending.meta.who, Who::Operator);
        assert!(handle.take_pending().is_none(), "taken once");
    }

    /// Two requests race through their preflights (each takes half a second): the production `request`, not the model.
    /// One is scheduled and the other is refused; the scheduled one is the one handed over.
    #[cfg(unix)]
    #[test]
    fn two_restart_requests_racing_through_their_preflights_schedule_one() {
        let dir = tempfile::tempdir().unwrap();
        let first = script(dir.path(), "race-a", "sleep 0.5; echo 'spidair 0.2.0 (aaaa)'; exit 0");
        let second = script(dir.path(), "race-b", "sleep 0.5; echo 'spidair 0.2.0 (bbbb)'; exit 0");
        let (handle, _shared) = attached(dir.path());
        let mut requests = Vec::new();
        for candidate in [first, second] {
            let handle = Arc::clone(&handle);
            requests.push(std::thread::spawn(move || {
                handle
                    .request(candidate.to_str(), None, false, Who::Agent)
                    .map(|a| a.meta.to)
            }));
        }
        let answers: Vec<_> = requests.into_iter().map(|r| r.join().unwrap()).collect();
        let scheduled: Vec<&String> = answers.iter().filter_map(|a| a.as_ref().ok()).collect();
        assert_eq!(scheduled.len(), 1, "one restart is scheduled: {answers:?}");
        let pending = handle.take_pending().expect("the scheduled restart");
        assert_eq!(&pending.meta.to, scheduled[0], "the hand-over is the scheduled restart");
        assert!(handle.take_pending().is_none(), "handed over once");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_restart_tool_checks_its_arguments_and_schedules_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "tool-spidair", "echo 'spidair 0.2.0 (f00d)'; exit 0");
        let (handle, _shared) = attached(dir.path());
        let tool = RestartTool::new(Arc::clone(&handle));
        let run = |args: Value| tool.execute("call".into(), args, ToolContext::default());

        let bad_path = run(json!({"path": 5})).await.unwrap();
        let ToolOutcome::Done(out) = bad_path else {
            panic!("a done result")
        };
        assert!(out.is_error && text_of(&out).contains("must be a string"), "{out:?}");

        let bad_reason = run(json!({"reason": ["x"]})).await.unwrap();
        let ToolOutcome::Done(out) = bad_reason else {
            panic!("a done result")
        };
        assert!(
            out.is_error && text_of(&out).contains("reason") && text_of(&out).contains("must be a string"),
            "{out:?}"
        );

        let bad_force = run(json!({"force": "yes"})).await.unwrap();
        let ToolOutcome::Done(out) = bad_force else {
            panic!("a done result")
        };
        assert!(out.is_error && text_of(&out).contains("must be a boolean"), "{out:?}");

        let scheduled = run(json!({"path": candidate, "reason": "fixed", "force": true}))
            .await
            .unwrap();
        let ToolOutcome::Done(out) = scheduled else {
            panic!("a done result")
        };
        assert!(!out.is_error, "{out:?}");
        assert!(text_of(&out).contains("restart scheduled") && text_of(&out).contains("force was set"));
        assert!(
            out.details.as_ref().is_some_and(|d| d["to"] == "f00d"),
            "{:?}",
            out.details
        );

        let twice = run(json!({"path": candidate})).await.unwrap();
        let ToolOutcome::Done(out) = twice else {
            panic!("a done result")
        };
        assert!(out.is_error && text_of(&out).contains("already scheduled"), "{out:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_restart_tool_reports_a_run_without_a_session_as_an_error() {
        let tool = RestartTool::new(Arc::new(Handle::default()));
        let outcome = tool
            .execute("call".into(), json!({}), ToolContext::default())
            .await
            .unwrap();
        let ToolOutcome::Done(out) = outcome else {
            panic!("a done result")
        };
        assert!(out.is_error && text_of(&out).contains("no session file"), "{out:?}");
    }

    /// The next notice, past the status lines of a restart check (they come and go with the check, in any order against
    /// the notice).
    async fn next_notice(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> UiRequest {
        loop {
            let message = rx.recv().await.expect("a message");
            if !matches!(message, UiRequest::RestartCheck { .. }) {
                return message;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_operator_restart_notices_its_refusal_or_its_schedule() {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let bare = Arc::new(Handle::default());
        assert!(!command(&ui, bare, String::new()).await);
        let UiRequest::Notify { text, level, .. } = next_notice(&mut rx).await else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Error);
        assert!(text.contains("no session file"), "{text}");
    }

    #[cfg(unix)]
    /// The working runs of the open session are resumed, so they do not refuse the operator's `/restart`; the model's
    /// restart still needs `force` for them, and a run of another session would not come back by itself.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_operator_restart_goes_ahead_over_working_agents_and_says_how_many_it_resumes() {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "op-spidair", "echo 'spidair 0.2.0 (abcd)'; exit 0");
        let path = candidate.display().to_string();
        let (handle, _shared) = attached(dir.path());
        let runs = Arc::clone(handle.runs.get().unwrap());
        let launch = |session: &str| {
            runs.set_session(Some(session.to_owned()));
            let cwd = dir.path().to_path_buf();
            runs.add(None, "worker", "task", 1, cwd, None, None, false).unwrap().id
        };
        let other = launch("another");
        launch("open");
        launch("open");
        // A run of the open session that has ended is no running thing, and is not resumed.
        let finished = launch("open");
        runs.set_status(&finished, RunStatus::Done).unwrap();
        assert!(!command(&ui, Arc::clone(&handle), path.clone()).await);
        let UiRequest::Notify { text, level, .. } = next_notice(&mut rx).await else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Error);
        assert!(text.contains("1 thing is") && text.contains(&other), "{text}");
        runs.set_status(&other, RunStatus::Done).unwrap();
        let refused = handle.request(Some(&path), None, false, Who::Agent);
        assert!(refused.is_err_and(|text| text.contains("2 things are")));
        assert!(command(&ui, Arc::clone(&handle), path).await);
        let UiRequest::Notify { text, .. } = next_notice(&mut rx).await else {
            panic!("a notice")
        };
        assert!(text.ends_with("; 2 agents will be resumed"), "{text}");
    }

    /// The tool of the delegated job: its call leaves a job that waits for subagent runs and does not end.
    #[cfg(unix)]
    #[derive(Default)]
    struct Delegates {
        kept: Mutex<Vec<spidair_types::JobCompleter>>,
    }

    #[cfg(unix)]
    impl Tool for Delegates {
        fn definition(&self) -> ToolDef {
            ToolDef {
                name: "delegate_work".into(),
                description: "Hands work to subagent runs".into(),
                parameters: json!({"type": "object", "properties": {}}),
                ..Default::default()
            }
        }

        fn execute(&self, _call_id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
            Box::pin(async move {
                let (mut job, completer) = spidair_types::Job::new("waiting for its runs");
                job.delegated = true;
                self.kept.lock().unwrap().push(completer);
                Ok(ToolOutcome::Pending(job))
            })
        }
    }

    /// A job that waits for subagent runs (a delegated job) does not stop the operator's restart, as the runs of the open
    /// session do not: the new engine resumes those runs.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_operator_restart_goes_ahead_over_a_job_that_waits_for_its_runs() {
        let (ui, _rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "op-spidair", "echo 'spidair 0.2.0 (abcd)'; exit 0");
        let path = candidate.display().to_string();
        let mock = spidair_testkit::mock_anthropic::MockAnthropic::start(vec![
            spidair_testkit::mock_anthropic::Reply::ToolUse {
                id: "toolu_1".into(),
                name: "delegate_work".into(),
                input: json!({}),
                then_text: "waiting".into(),
            },
        ])
        .await;
        let model = spidair_types::Model {
            id: "claude-test".into(),
            name: "claude-test".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: mock.base_url(),
            ..spidair_types::Model::default()
        };
        let provider = spidair_provider::provider_for(
            &model,
            spidair_provider::Auth::ApiKey(spidair_types::Secret("test-key".into())),
        )
        .expect("provider");
        let mut cfg = spidair_agent::AgentConfig::new(provider, model);
        cfg.tools = vec![Arc::new(Delegates::default())];
        let agent = Agent::new(cfg);
        let (handle, _shared) = attached_with(session_on_disk(dir.path()), agent.clone());
        handle.runs.get().unwrap().set_session(Some("open".to_owned()));
        agent.prompt(spidair_types::UserMessage::new("go")).await;
        let deadline = Instant::now() + Duration::from_secs(20);
        while agent.jobs().is_empty() {
            assert!(Instant::now() < deadline, "the delegated job is started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(agent.jobs().iter().any(|job| agent.is_delegated_job(&job.id)));
        assert!(command(&ui, Arc::clone(&handle), path).await);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_operator_restart_that_is_scheduled_says_where_it_goes() {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "op-spidair", "echo 'spidair 0.2.0 (abcd)'; exit 0");
        let (handle, _shared) = attached(dir.path());
        assert!(command(&ui, Arc::clone(&handle), candidate.display().to_string()).await);
        let UiRequest::Notify { text, level, .. } = next_notice(&mut rx).await else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Info);
        assert!(
            text.starts_with("restarting into spidair 0.2.0 ") && text.contains("-> 0.2.0"),
            "{text}"
        );
        assert!(
            handle.take_pending().is_some(),
            "the operator's restart waits for the turn's end"
        );
    }

    #[test]
    fn a_windows_path_is_shown_without_its_extended_length_prefix() {
        assert_eq!(
            display_path(Path::new(r"\\?\C:\Users\rt\spidair.exe")),
            r"C:\Users\rt\spidair.exe"
        );
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\share\rt\spidair.exe")),
            r"\\share\rt\spidair.exe"
        );
        assert_eq!(display_path(Path::new("/usr/bin/spidair")), "/usr/bin/spidair");
    }

    /// The next message of a test's channel, within five seconds.
    async fn next_within(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> UiRequest {
        tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("a message in time")
            .expect("a message")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_check_status_is_drawn_at_once_and_removed_last() {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let checking = Checking::start(ui, "/srv/spidair".to_owned());
        let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the first status comes at once")
            .expect("a status");
        let UiRequest::RestartCheck { text: Some(text) } = first else {
            panic!("a status line")
        };
        let counted = text.strip_prefix("Restarting into /srv/spidair: checking the new build\u{2026} ");
        assert!(
            counted.is_some_and(|t| t.starts_with("0.") && t.ends_with(" s")),
            "{text}"
        );
        drop(checking);
        let mut message = next_within(&mut rx).await;
        while matches!(message, UiRequest::RestartCheck { text: Some(_) }) {
            message = next_within(&mut rx).await;
        }
        assert!(
            matches!(message, UiRequest::RestartCheck { text: None }),
            "the status line is removed last"
        );
        assert!(rx.try_recv().is_err(), "nothing after the removal");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hand_over_needs_a_scheduled_restart_and_passes_the_candidate_on() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "handover-spidair", "echo 'spidair 0.2.0 (d00d)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        let host = host();

        assert!(
            !hand_over(&handle, &ui, Some(&shared), &approver, &host),
            "nothing scheduled"
        );
        handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
        assert!(hand_over(&handle, &ui, Some(&shared), &approver, &host));
        let UiRequest::Handover(handover) = next_within(&mut rx).await else {
            panic!("the hand-over request")
        };
        assert_eq!(handover.program, std::fs::canonicalize(&candidate).unwrap());
        assert!(handover.args.iter().any(|a| a == "--session"));
    }

    /// The cut-over of a hand-over (#33): the agent stops and the session is given away before the new build is handed
    /// over. Afterwards no run starts and nothing is appended to the session.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hand_over_stops_the_agent_and_gives_the_session_away_before_the_new_build_starts() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "cutover-spidair", "echo 'spidair 0.2.0 (5707)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
        assert!(hand_over(&handle, &ui, Some(&shared), &approver, &host()));
        let UiRequest::Handover(_) = next_within(&mut rx).await else {
            panic!("the hand-over request")
        };
        assert!(
            lock(&shared).is_detached(),
            "the session is given away before the new build starts"
        );
        assert!(
            lock(&shared).append_custom("after the hand-over", None).is_err(),
            "nothing is appended after the hand-over"
        );
        let agent = handle.agent.get().expect("the agent of the run");
        // The silent provider fails a run at once, so being idle later does not show that none started.
        assert!(agent.is_stopped(), "the agent is stopped before the hand-over");
        agent.start(Message::User(spidair_types::UserMessage::new(
            "typed after the hand-over",
        )));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(agent.is_idle(), "no run starts after the hand-over");
    }

    #[cfg(unix)]
    #[test]
    fn a_hand_over_is_cancelled_when_the_session_moved_after_the_preflight() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "moved-spidair", "echo 'spidair 0.2.0 (feed)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
        *lock(&shared) = session_on_disk(&dir.path().join("second"));
        assert!(!hand_over(&handle, &ui, Some(&shared), &approver, &host()));
        let Ok(UiRequest::Notify { text, level, .. }) = rx.try_recv() else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Error);
        assert!(
            text.starts_with("restart cancelled: the session or its model changed"),
            "{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hand_over_is_refused_when_the_session_file_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let candidate = script(dir.path(), "gone-spidair", "echo 'spidair 0.2.0 (dead)'; exit 0");
        let (handle, shared) = attached(dir.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let approver = Approver::new(dir.path(), spidair_approve::Mode::Write);
        handle.request(candidate.to_str(), None, false, Who::Agent).unwrap();
        let file = lock(&shared).path().to_path_buf();
        std::fs::remove_file(&file).unwrap();
        assert!(!hand_over(&handle, &ui, Some(&shared), &approver, &host()));
        let Ok(UiRequest::Notify { text, level, .. }) = rx.try_recv() else {
            panic!("a notice")
        };
        assert_eq!(level, Level::Error);
        assert!(text.contains("does not exist"), "{text}");
    }
}
