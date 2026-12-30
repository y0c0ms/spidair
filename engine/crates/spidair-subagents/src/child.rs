//! One child `spidair` process speaking Pi's RPC JSON-lines protocol.
//!
//! Commands go to the child's stdin as JSON lines; events and responses come back on stdout. A reader task turns them
//! into [`ChildEvent`]s, answers extension dialogs with "cancelled" (a child has no user to ask) and reports the exit.
//! A writer task owns stdin, so no caller ever blocks on a child that does not read.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Deserialize as _;
use serde_json::{Value, json};
use spidair_budget::Limits;
use spidair_proctree::ProcessTree;
use spidair_types::{RequestWait, ThinkingLevel, ids};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::model::{AgentDef, ChildEvent, Error, PromptMode, Report, Result, RunNode};
use crate::platform;

/// Bytes of stderr kept for [`ChildEvent::Exited`].
const STDERR_TAIL: usize = 2048;
/// How long [`Child::stop`] waits for a clean exit before it sends SIGTERM to the process group.
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How long [`Child::stop`] waits after SIGTERM before it kills the process group.
const TERM_GRACE: Duration = Duration::from_secs(1);
/// How long stdout and stderr are still read after the process exited (a descendant may hold them open).
const DRAIN: Duration = Duration::from_millis(200);
/// Extension UI methods that wait for an answer; all others are fire-and-forget.
const DIALOGS: [&str; 4] = ["select", "confirm", "input", "editor"];

/// How to start a child: program, arguments, extra environment and working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildCommand {
    /// The executable.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Working directory.
    pub cwd: PathBuf,
}

/// Whether `name` is one of herdr's pane variables (`HERDR_ENV`, `HERDR_PANE_ID`, `HERDR_BIN_PATH`, ...).
fn is_herdr_var(name: &str) -> bool {
    name.starts_with("HERDR_")
}

/// The command line for a child running `agent` in RPC mode.
///
/// `program` is the executable followed by leading arguments (e.g. `["node", "cli.js"]`); empty means this
/// executable. `model` overrides the agent's model. Project context files are disabled with Pi's `--no-context-files`.
/// The child keeps its conversation in `session` (`--session`, created on first use, reopened on a later run), so a
/// finished run can be revived from it.
#[expect(
    clippy::too_many_arguments,
    reason = "the child's command line is its agent, model, thinking level, cwd, environment and session"
)]
pub fn command_for(
    program: &[String],
    agent: &AgentDef,
    model: Option<&str>,
    thinking: Option<ThinkingLevel>,
    cwd: &Path,
    env: Vec<(String, String)>,
    session: &Path,
) -> Result<ChildCommand> {
    let (program, mut args) = match program.split_first() {
        Some((first, rest)) => (PathBuf::from(first), rest.to_vec()),
        None => (spidair_types::self_exe()?, Vec::new()),
    };
    args.extend(["--mode", "rpc"].map(String::from));
    let mut flag = |name: &str, value: &str| args.extend([name.to_owned(), value.to_owned()]);
    flag("--session", &session.to_string_lossy());
    if let Some(model) = model.or(agent.model.as_deref()) {
        flag("--model", model);
    }
    if let Some(thinking) = thinking {
        flag("--thinking", thinking.as_str());
    }
    if let Some(tools) = &agent.tools {
        flag("--tools", &tools.join(","));
    }
    // Every child's prompt starts with the `<active_agent>` tag (Node's `taggedPrompt`); the role-bash guard reads it.
    let tagged = format!(
        "<active_agent name=\"{}\"/>\n\n{}",
        escape_xml_attr(&agent.name),
        agent.prompt
    );
    match agent.system_prompt_mode {
        PromptMode::Replace => flag("--system-prompt", &tagged),
        PromptMode::Append => flag("--append-system-prompt", &tagged),
    }
    if !agent.inherit_skills {
        args.push("--no-skills".into());
    }
    if !agent.inherit_project_context {
        args.push("--no-context-files".into());
    }
    Ok(ChildCommand {
        program,
        args,
        env,
        cwd: cwd.to_path_buf(),
    })
}

/// Escapes an attribute value exactly as Node's `escapeXmlAttr` (pi-subagents `child-launch.js`) does.
fn escape_xml_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Exit code once the process has exited (`Some(None)` when killed by a signal).
type ExitState = Option<Option<i32>>;

/// A running child process. Dropping it kills the child's process group.
#[derive(Debug)]
pub struct Child {
    /// Lines for the writer task; `None` once stdin is closed.
    commands: Mutex<Option<mpsc::UnboundedSender<String>>>,
    pid: u32,
    exit: watch::Receiver<ExitState>,
    /// The child's process tree: killed on stop or drop, released when the child exits on its own.
    tree: Arc<Mutex<ProcessTree>>,
    /// Dropped with the `Child`: tells the wait task to kill the group.
    _kill: oneshot::Sender<()>,
    /// Shared with the reader (see [`Turn`]).
    turn: Arc<Mutex<Turn>>,
    /// Tells the reader to give up the wait for the child's jobs (see [`Child::abort`]).
    interrupt: mpsc::UnboundedSender<()>,
}

/// What a [`Child`] and its reader both decide by. A line to the child that depends on it is queued while it is locked, so
/// the child reads the lines in the order they were decided.
#[derive(Debug, Default)]
struct Turn {
    /// Set while the child ended its reply and a run of it is still to come (a job of its own runs, or a steer is on its
    /// way): its agent is idle then.
    held: Option<Held>,
    /// Steers written to the child that it has not read yet.
    steers: u32,
    /// The first prompt was written: a steer before it would be the child's first run, and its task refused as a second.
    prompted: bool,
    /// Steers that came before the first prompt; they go right after it.
    early: Vec<String>,
    /// The end of the child's turn was reported, and nobody has prompted it since: it takes no steer.
    ended: bool,
    /// What became of the last interrupt.
    interrupt: Interrupt,
}

impl Turn {
    /// Notes an interrupt; returns whether the child waits for its jobs. An idle child has no turn to end: nothing is
    /// noted, or the run that a job of its own starts later would be aborted as if it had been asked for.
    fn ask_to_end(&mut self) -> bool {
        if !self.ended {
            self.interrupt = Interrupt::Asked;
        }
        self.held.is_some()
    }

    /// A steer was written at `now`. A child that waits is given the time to read it from then.
    fn steered(&mut self, now: Instant) {
        self.steers += 1;
        if let Some(held) = &mut self.held {
            held.until = held.until.max(now + STEER_UNREAD);
        }
    }

    /// The end is reported now. With the check that led to it under one lock, no steer comes in between.
    fn end(&mut self) {
        self.ended = true;
        self.steers = 0;
        if self.interrupt == Interrupt::Asked {
            self.interrupt = Interrupt::Reported;
        }
    }
}

/// What became of an interrupt of the child. An abort does not end the child's background jobs, and the result of one
/// starts a run in an idle child: after an interrupt, nobody asked for that run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    /// None since the last reply: the runs the child starts are its work.
    #[default]
    None,
    /// The child was told to abort, and the end of its turn is still to come.
    Asked,
    /// That end was reported: a run the child starts from here on is aborted, and its end says nothing.
    Reported,
}

/// A settled child whose next run is still to come.
#[derive(Debug)]
struct Held {
    /// The last message of its reply: its report, if no run follows.
    last: Option<Value>,
    /// When the wait is given up, unless the child says something before.
    until: Instant,
}

fn lock(turn: &Mutex<Turn>) -> MutexGuard<'_, Turn> {
    turn.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Child {
    /// Starts the child in its own process group. Events arrive on the returned receiver, ending with
    /// [`ChildEvent::Exited`]. Every stdout line is appended to `events_log` when given.
    pub async fn spawn(
        cmd: ChildCommand,
        events_log: Option<PathBuf>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ChildEvent>)> {
        Self::start(cmd, events_log, None).await
    }

    /// [`Child::spawn`] in `place`, a run's only place for a process on its session file. The task that waits for the process
    /// keeps it, so it is free when the process has exited and not before, whoever stops or drops the child.
    pub(crate) async fn spawn_in(
        place: OwnedSemaphorePermit,
        cmd: ChildCommand,
        events_log: Option<PathBuf>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ChildEvent>)> {
        Self::start(cmd, events_log, Some(place)).await
    }

    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "spawns tasks, so callers must be on a tokio runtime"
    )]
    async fn start(
        cmd: ChildCommand,
        events_log: Option<PathBuf>,
        place: Option<OwnedSemaphorePermit>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ChildEvent>)> {
        #[cfg(test)]
        if spidair_testkit::race::exploring() {
            return Ok(pretend::child(&cmd, place));
        }
        // A missing working directory fails the spawn with the OS error on the binary, which blames the wrong file.
        if !cmd.cwd.is_dir() {
            return Err(Error::Child(format!(
                "working directory does not exist: {}",
                cmd.cwd.display()
            )));
        }
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .envs(cmd.env.iter().filter(|(k, _)| !is_herdr_var(k)).map(|(k, v)| (k, v)))
            .current_dir(&cmd.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The inherited HERDR_* variables name the parent's pane: a child must not report to it or release it.
        for (key, _) in std::env::vars_os().filter(|(k, _)| k.to_str().is_some_and(is_herdr_var)) {
            command.env_remove(key);
        }
        platform::own_group(&mut command);
        let mut process = command
            .spawn()
            .map_err(|e| Error::Child(format!("cannot start {}: {e}", cmd.program.display())))?;
        let (Some(pid), Some(stdin), Some(stdout), Some(stderr)) = (
            process.id(),
            process.stdin.take(),
            process.stdout.take(),
            process.stderr.take(),
        ) else {
            return Err(Error::Child("child has no pid or stdio".into()));
        };
        let tree = Arc::new(Mutex::new(ProcessTree::assign(Some(pid))));
        let log = events_log.map(|path| platform::EventLog::open(&path)).transpose()?;
        let (commands, lines) = mpsc::unbounded_channel();
        tokio::spawn(write(stdin, lines));
        let (exit_tx, exit) = watch::channel(None);
        let (kill, killed) = oneshot::channel();
        tokio::spawn(wait(process, pid, killed, exit_tx, Arc::clone(&tree), place));
        let (tail_tx, tail) = watch::channel(Vec::new());
        tokio::spawn(stderr_tail(stderr, tail_tx));
        let (tx, rx) = mpsc::unbounded_channel();
        let turn = Arc::new(Mutex::default());
        let (interrupt, interrupts) = mpsc::unbounded_channel();
        let reader = Reader {
            replies: commands.downgrade(),
            log,
            tx,
            last: None,
            jobs: BTreeSet::new(),
            asked: false,
            turn: Arc::clone(&turn),
            unasked: false,
            interrupts,
            heard: Instant::now(),
        };
        tokio::spawn(reader.run(stdout, tail, exit.clone()));
        let child = Self {
            commands: Mutex::new(Some(commands)),
            pid,
            exit,
            tree,
            _kill: kill,
            turn,
            interrupt,
        };
        Ok((child, rx))
    }

    /// Kills the child's process group now, without waiting: the engine is about to `exec` over itself (a restart), so
    /// nothing may keep writing the session the new engine resumes.
    pub fn kill_now(&self) {
        platform::kill_group(self.pid, &self.tree.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// Stops the child: abort, close stdin and wait up to [`STOP_GRACE`] for it to exit; then SIGTERM its process
    /// group, and SIGKILL it after another [`TERM_GRACE`].
    pub async fn stop(&self) {
        let _ = self.send(&json!({"type": "abort"}));
        self.commands.lock().unwrap_or_else(PoisonError::into_inner).take();
        let mut exit = self.exit.clone();
        if exited(&mut exit, STOP_GRACE).await {
            return;
        }
        signal(platform::term_group, self.pid).await;
        if exited(&mut exit, TERM_GRACE).await {
            return;
        }
        kill_tree(self.pid, &self.tree).await;
        let _ = exit.wait_for(Option::is_some).await;
    }

    /// Process id (also the process group id on unix).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Queues one JSON line for the child's stdin.
    fn send(&self, value: &Value) -> Result<()> {
        self.send_line(line(value))
    }

    fn send_line(&self, line: String) -> Result<()> {
        let commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = commands.as_ref().map(|c| c.send(line));
        sent.and_then(std::result::Result::ok)
            .ok_or_else(|| Error::Child("stdin is closed".into()))
    }
}

#[expect(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "async API: commands are queued, callers await them"
)]
impl Child {
    /// Sends a prompt.
    pub async fn prompt(&self, text: &str) -> Result<()> {
        let mut turn = lock(&self.turn);
        turn.ended = false;
        self.send(&prompt_command(text))?;
        turn.prompted = true;
        for steer in std::mem::take(&mut turn.early) {
            self.send_line(steer)?;
        }
        Ok(())
    }

    /// Sends a steering message for the running turn: `false` when the end of that turn has been reported, and nothing is
    /// sent. It goes as a prompt. The child may have ended its reply a moment ago (or wait for its jobs), and a `steer` would
    /// stay in the queue of its idle agent: the operator's answer was lost that way. A prompt starts a run then, and is a
    /// steer for a busy agent.
    pub async fn steer(&self, text: &str) -> Result<bool> {
        let mut turn = lock(&self.turn);
        if turn.ended {
            return Ok(false);
        }
        let steer = json!({"type": "prompt", "id": STEER_ID, "message": text, "streamingBehavior": "steer"});
        if turn.prompted {
            self.send(&steer)?;
        } else {
            turn.early.push(line(&steer));
        }
        turn.steered(Instant::now());
        Ok(true)
    }

    /// Resumes a paused child: the run limits its allocation leaves now, then the prompt. A paused child can be at work (a
    /// job of its own ended after it asked, say): the prompt is a steer then, and it starts a run in an idle one. Never
    /// waits, so the caller may hold a lock over it.
    pub(crate) fn resume(&self, left: &Limits, text: &str) -> Result<()> {
        self.budget(left)?;
        let mut turn = lock(&self.turn);
        turn.interrupt = Interrupt::None;
        turn.ended = false;
        self.send(&json!({"type": "prompt", "message": text, "streamingBehavior": "steer"}))
    }

    /// Aborts the running turn; the child stays alive. A child that waits for its jobs has no turn to abort: the reader
    /// ends the wait.
    pub async fn abort(&self) -> Result<()> {
        let held = lock(&self.turn).ask_to_end();
        if held && self.interrupt.send(()).is_ok() {
            return Ok(());
        }
        self.send(&json!({"type": "abort"}))
    }

    /// What a child that waits for its jobs said last. It is in no event yet: an end of the run from outside takes it
    /// with it (see [`crate::runner`]).
    pub(crate) fn held_reply(&self) -> Option<String> {
        let turn = lock(&self.turn);
        let last = turn.held.as_ref().and_then(|held| held.last.as_ref());
        last.map(text).filter(|reply| !reply.is_empty())
    }

    /// Tells the child a hidden notice: it joins the child's conversation without a turn of its own.
    pub async fn notice(&self, text: &str) -> Result<()> {
        self.send(&json!({"type": "notice", "message": text}))
    }

    /// Gives the child the run limits its allocation leaves for its current prompt; the child keeps at most its own. Never
    /// waits, as [`Child::resume`].
    pub(crate) fn budget(&self, left: &Limits) -> Result<()> {
        self.send(&budget_command(left))
    }
}

fn prompt_command(text: &str) -> Value {
    json!({"type": "prompt", "message": text})
}

fn budget_command(left: &Limits) -> Value {
    json!({
        "type": "budget",
        "maxTurns": left.max_turns,
        "maxTokens": left.max_tokens,
        "maxCost": left.max_cost_usd,
    })
}

#[cfg(test)]
pub(crate) mod pretend;

/// `value` as one JSON line.
fn line(value: &Value) -> String {
    let mut line = value.to_string();
    line.push('\n');
    line
}

/// Writes queued lines to the child's stdin; closes it when all senders are gone or a write fails.
async fn write(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
}

/// Runs a blocking group signal off the async runtime.
async fn signal(send: fn(u32), pid: u32) {
    let _ = tokio::task::spawn_blocking(move || send(pid)).await;
}

/// Kills the child's tree off the async runtime (unix: SIGKILL to the group; Windows: the Job Object).
async fn kill_tree(pid: u32, tree: &Arc<Mutex<ProcessTree>>) {
    let tree = Arc::clone(tree);
    let _ = tokio::task::spawn_blocking(move || {
        platform::kill_group(pid, &tree.lock().unwrap_or_else(PoisonError::into_inner));
    })
    .await;
}

/// The child exited on its own: what it left behind keeps running, as on unix.
fn release(tree: &Mutex<ProcessTree>) {
    tree.lock().unwrap_or_else(PoisonError::into_inner).release();
}

/// Waits for the process to exit, or kills its group when the [`Child`] is dropped first. Frees its `place` then.
async fn wait(
    mut process: tokio::process::Child,
    pid: u32,
    killed: oneshot::Receiver<()>,
    exit: watch::Sender<ExitState>,
    tree: Arc<Mutex<ProcessTree>>,
    place: Option<OwnedSemaphorePermit>,
) {
    let status = tokio::select! {
        status = process.wait() => {
            release(&tree);
            status
        }
        _ = killed => {
            kill_tree(pid, &tree).await;
            process.wait().await
        }
    };
    drop(place);
    exit.send_replace(Some(status.ok().and_then(|s| s.code())));
}

/// Reads stderr to the end, keeping its last [`STDERR_TAIL`] bytes in `tail`.
async fn stderr_tail(mut stderr: ChildStderr, tail: watch::Sender<Vec<u8>>) {
    let mut buf = [0u8; 4096];
    while let Ok(n @ 1..) = stderr.read(&mut buf).await {
        tail.send_modify(|tail| {
            tail.extend_from_slice(&buf[..n]);
            let excess = tail.len().saturating_sub(STDERR_TAIL);
            tail.drain(..excess);
        });
    }
}

/// Whether the process exits within `grace`.
async fn exited(exit: &mut watch::Receiver<ExitState>, grace: Duration) -> bool {
    tokio::time::timeout(grace, exit.wait_for(Option::is_some))
        .await
        .is_ok()
}

/// Waits until `until`, or for ever without one.
async fn give_up(until: Option<Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until).await,
        None => std::future::pending().await,
    }
}

/// The exit code once the process has exited.
async fn exit_code(exit: &mut watch::Receiver<ExitState>) -> Option<i32> {
    exit.wait_for(Option::is_some).await.ok().and_then(|s| (*s).flatten())
}

/// Turns the child's stdout into events.
struct Reader {
    /// Queue to the child's stdin; weak, so that it does not keep stdin open.
    replies: mpsc::WeakUnboundedSender<String>,
    log: Option<platform::EventLog>,
    tx: mpsc::UnboundedSender<ChildEvent>,
    /// Last assistant message of the run's final `agent_end`, reported on `agent_settled`.
    last: Option<Value>,
    /// The child's background jobs that have not ended.
    jobs: BTreeSet<String>,
    /// The child asked its supervisor something that is not answered yet.
    asked: bool,
    /// Shared with the [`Child`].
    turn: Arc<Mutex<Turn>>,
    /// The child's current run is one nobody asked for (see [`Interrupt::Reported`]): its end says nothing.
    unasked: bool,
    /// Interrupts of the child while it is held (see [`Child::abort`]).
    interrupts: mpsc::UnboundedReceiver<()>,
    /// When the child was last reported as heard (see [`ChildEvent::Heard`]), at first its start.
    heard: Instant,
}

/// How long a settled child may be silent while its jobs run. A build that waits for a lock prints nothing for a long time;
/// a server the child forgot never ends, and its report must not wait for ever.
const JOBS_SILENT: Duration = Duration::from_mins(30);
/// How long the run that an ended job or a steer starts may take to begin, once no other job is left.
const NEXT_RUN: Duration = Duration::from_secs(10);
/// How long a settled child may be silent with a steer unread. A loaded machine takes longer than [`NEXT_RUN`], and the
/// run's end stops the child: what the operator answered would be lost with it.
const STEER_UNREAD: Duration = Duration::from_mins(5);
/// How often at most a child that prints is reported as heard.
const HEARD_EVERY: Duration = Duration::from_mins(1);
/// The id of a steer sent as a prompt: a refusal of it, or a prompt handled at once, ends no run.
const STEER_ID: &str = "steer";

impl Reader {
    /// Reads stdout until EOF, or until the process exited and [`DRAIN`] passed (a descendant may keep stdout open),
    /// then reports the exit.
    async fn run(
        mut self,
        stdout: ChildStdout,
        mut tail: watch::Receiver<Vec<u8>>,
        mut exit: watch::Receiver<ExitState>,
    ) {
        let mut stdout = BufReader::new(stdout);
        let code = {
            let mut read = std::pin::pin!(self.read(&mut stdout));
            let exited = tokio::select! {
                () = &mut read => None,
                code = exit_code(&mut exit) => Some(code),
            };
            match exited {
                Some(code) => {
                    let _ = tokio::time::timeout(DRAIN, read).await;
                    code
                }
                None => exit_code(&mut exit).await,
            }
        };
        let _ = tokio::time::timeout(DRAIN, async { while tail.changed().await.is_ok() {} }).await;
        let stderr_tail = String::from_utf8_lossy(&tail.borrow()).into_owned();
        self.emit(ChildEvent::Exited { code, stderr_tail });
    }

    async fn read(&mut self, stdout: &mut BufReader<ChildStdout>) {
        let mut line = Vec::new();
        loop {
            let until = lock(&self.turn).held.as_ref().map(|held| held.until);
            tokio::select! {
                read = stdout.read_until(b'\n', &mut line) => {
                    if !read.is_ok_and(|n| n > 0) {
                        return;
                    }
                    self.line(&line);
                    line.clear();
                }
                // A line cut by this branch stays in `line`, and the next read goes on with it.
                // A steer may have moved the time meanwhile.
                () = give_up(until) => if self.overdue() {
                    self.release_held();
                },
                Some(()) = self.interrupts.recv() => self.interrupted(),
            }
        }
    }

    /// The child settled. That ends its run, unless jobs of its own are still running: the engine told it to end its reply
    /// and wait for their results. A question and an error end the run at once. None of them does while a steer is on its
    /// way: the child goes on with that. An abort ends the run always.
    fn settled(&mut self, aborted: bool) {
        let last = self.last.take();
        if std::mem::take(&mut self.unasked) {
            return;
        }
        let mut turn = lock(&self.turn);
        if aborted || (turn.steers == 0 && self.is_report(last.as_ref())) {
            turn.end();
            drop(turn);
            return self.emit(idle(last));
        }
        let until = Instant::now() + self.silence(turn.steers);
        turn.held = Some(Held { last, until });
        drop(turn);
        if !self.jobs.is_empty() {
            self.emit(ChildEvent::Activity(format!("waiting for {}", self.job_names())));
        }
    }

    /// Whether `last` ends the run when no steer is on its way.
    fn is_report(&self, last: Option<&Value>) -> bool {
        let failed = last.is_some_and(|m| m["stopReason"] == "error" || m["stopReason"] == "aborted");
        self.jobs.is_empty() || self.asked || failed
    }

    /// How long a settled child may say nothing before its last reply is the report.
    fn silence(&self, steers: u32) -> Duration {
        match (self.jobs.is_empty(), steers) {
            (false, _) => JOBS_SILENT,
            (true, 0) => NEXT_RUN,
            (true, _) => STEER_UNREAD,
        }
    }

    /// Whether the wait for a settled child is over.
    fn overdue(&self) -> bool {
        lock(&self.turn)
            .held
            .as_ref()
            .is_some_and(|held| held.until <= Instant::now())
    }

    /// Reports the end of the child's turn, with `last` as what it said.
    fn end_segment(&self, last: Option<Value>) {
        self.report_end(idle(last));
    }

    fn report_end(&self, end: ChildEvent) {
        lock(&self.turn).end();
        self.emit(end);
    }

    /// Ends the turn of a child that waits, if `over` says so: the end to report, with what it said last.
    fn end_wait(&self, over: impl FnOnce(&Turn, &Held) -> bool) -> Option<ChildEvent> {
        let mut turn = lock(&self.turn);
        if !turn.held.as_ref().is_some_and(|held| over(&turn, held)) {
            return None;
        }
        turn.end();
        turn.held.take().map(|held| idle(held.last))
    }

    fn send_abort(&self) {
        if let Some(replies) = self.replies.upgrade() {
            let _ = replies.send(line(&json!({"type": "abort"})));
        }
    }

    /// An interrupt of a held child: what it said last ends the segment, and its jobs go on. When a job's end has started a
    /// run meanwhile, or a steer is about to, that run is aborted as any other.
    fn interrupted(&mut self) {
        match self.end_wait(|turn, _| turn.steers == 0) {
            Some(end) => self.emit(end),
            None => self.send_abort(),
        }
    }

    /// The child has read a steer.
    fn steer_read(&self) {
        let mut turn = lock(&self.turn);
        turn.steers = turn.steers.saturating_sub(1);
    }

    /// A steer that starts no run (refused, or handled at once). A held child waits for its jobs as before it, or has ended
    /// when only the steer was waited for. An interrupt that came behind the steer ends the wait.
    fn steer_dropped(&mut self) {
        self.steer_read();
        if lock(&self.turn).interrupt == Interrupt::Asked {
            return self.interrupted();
        }
        let over = |turn: &Turn, held: &Held| turn.steers == 0 && self.is_report(held.last.as_ref());
        if let Some(end) = self.end_wait(over) {
            self.emit(end);
        }
    }

    /// Ends the wait for the child's jobs: what it said last is its report, with a word about the jobs that end with it.
    fn release_held(&mut self) {
        let unread = lock(&self.turn).steers > 0;
        let Some(mut event) = self.end_wait(|_, _| true) else {
            return;
        };
        if let ChildEvent::Idle { text, .. } = &mut event
            && !self.jobs.is_empty()
        {
            let minutes = JOBS_SILENT.as_secs() / 60;
            let _ = write!(
                text,
                "\n\n[{} still ran after {minutes} silent minutes and was stopped with the run]",
                self.job_names()
            );
        }
        if unread && let ChildEvent::Idle { text, .. } = &mut event {
            text.push_str(
                "\n\n[A message sent to this run was never read, so it was not given to it. Send it again with a reply.]",
            );
        }
        self.emit(event);
    }

    /// A run of the child begins: there is no wait any more. One that nobody asked for is aborted.
    fn run_began(&mut self) {
        let mut turn = lock(&self.turn);
        turn.held = None;
        if turn.interrupt != Interrupt::None {
            // A run that goes straight into another, with no settle between, is still the one that was asked to end.
            self.unasked = turn.interrupt == Interrupt::Reported;
            self.send_abort();
        }
    }

    fn job_names(&self) -> String {
        let names: Vec<&str> = self.jobs.iter().map(String::as_str).collect();
        format!("background job {}", names.join(", "))
    }

    /// Follows the child's jobs, and the wait for them. Only a change of the jobs or a new run moves the wait for a
    /// held child: a job that prints progress lines (`job_progress` and the like) does not keep its report for ever.
    fn follow_jobs(&mut self, v: &Value) {
        let id = || v["jobId"].as_str().unwrap_or_default().to_owned();
        let changed = match v["type"].as_str() {
            Some("job_started") => {
                self.jobs.insert(id());
                true
            }
            Some("job_finished") => {
                self.jobs.remove(&id());
                true
            }
            // The result of a job (or a steer) goes on with the conversation: a new report comes.
            Some("agent_start") => {
                self.run_began();
                true
            }
            _ => false,
        };
        if !changed {
            return;
        }
        let mut turn = lock(&self.turn);
        let until = Instant::now() + self.silence(turn.steers);
        if let Some(held) = &mut turn.held {
            held.until = until;
        }
    }

    fn line(&mut self, raw: &[u8]) {
        if self.heard.elapsed() >= HEARD_EVERY {
            self.heard = Instant::now();
            self.emit(ChildEvent::Heard);
        }
        let value = serde_json::from_slice::<Value>(raw).ok();
        // A progress snapshot holds everything the call has printed so far, several times a second: nine tenths of a log. The
        // event that ends the call or the message has the same text once.
        let snapshot = |v: &Value| matches!(v["type"].as_str(), Some("tool_execution_update" | "message_update"));
        if let Some(log) = self.log.as_mut().filter(|_| !value.as_ref().is_some_and(snapshot)) {
            let _ = log.write_line(raw);
        }
        let Some(value) = value else { return };
        if let (Some(reply), Some(replies)) = (self.handle(&value), self.replies.upgrade()) {
            let _ = replies.send(line(&reply));
        }
    }

    fn emit(&self, event: ChildEvent) {
        let _ = self.tx.send(event);
    }

    /// Emits the events for one stdout message; returns the reply to send, if any.
    fn handle(&mut self, v: &Value) -> Option<Value> {
        self.follow_jobs(v);
        match v["type"].as_str()? {
            "tool_execution_start" => self.tool_start(v["toolName"].as_str().unwrap_or_default(), &v["args"]),
            "tool_execution_update" if v["toolName"] == "subagent" => self.subtree(&v["partialResult"]),
            "tool_execution_end" if v["toolName"] == "subagent" => self.subtree(&v["result"]),
            // Runs started in the background are reported by their job's result only (a receipt names none).
            "job_finished" => self.subtree(&v["result"]),
            "message_end" if v["message"]["role"] == "assistant" => {
                // This message's tokens: the tree adds them up (a running total here was added again there). The cost
                // is output, fresh input and cache writes; cache reads are counted apart.
                let usage = &v["message"]["usage"];
                let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                let tokens = count("output") + count("input") + count("cacheWrite");
                self.emit(ChildEvent::Usage {
                    tokens,
                    cache_read: count("cacheRead"),
                    cost_usd: usage["cost"]["total"].as_f64().unwrap_or(0.0),
                });
                let text = text(&v["message"]);
                if let Some(first) = text.lines().find(|l| !l.trim().is_empty()) {
                    self.emit(ChildEvent::Activity(clip(first, 120)));
                }
            }
            // A user message of a child is its supervisor's (its task, a reply, a steer): an open question is answered.
            "message_end" if v["message"]["role"] == "user" => {
                self.asked = false;
                self.steer_read();
                self.emit(ChildEvent::Answered);
            }
            // The child's request waits for a usage window or a refusal: its owner sees why it does not move.
            "request_wait" => {
                if let Ok(wait) = RequestWait::deserialize(&v["wait"]) {
                    let line = format!("waiting: {}", wait.status_line(ids::now_ms()));
                    self.emit(ChildEvent::Activity(line));
                }
            }
            "request_wait_end" if v["resumed"] == true => {
                self.emit(ChildEvent::Activity("the wait is over, going on".to_owned()));
            }
            "turn_end" => self.emit(ChildEvent::TurnEnd),
            // One prompt can end several agent runs (auto-retry, compaction, queued messages); the last one counts.
            "agent_end" if v["willRetry"] != true => self.last = last_assistant(&v["messages"]),
            "agent_settled" => self.settled(v["aborted"] == true),
            "response" => self.response(v),
            "extension_ui_request" if DIALOGS.contains(&v["method"].as_str().unwrap_or_default()) => {
                return Some(json!({"type": "extension_ui_response", "id": v["id"], "cancelled": true}));
            }
            _ => {}
        }
        None
    }

    /// The answer to a command: a prompt that was refused, or handled without a run, ends the turn it was to start.
    fn response(&mut self, v: &Value) {
        if v["success"] == false {
            let error = v["error"].as_str().unwrap_or_default();
            match v["command"].as_str() {
                Some("prompt") if v["id"] != STEER_ID => self.report_end(ChildEvent::Idle {
                    text: error.to_owned(),
                    is_error: true,
                }),
                Some("prompt") => {
                    self.emit(ChildEvent::Activity(format!("steer rejected: {error}")));
                    self.steer_dropped();
                }
                _ => {}
            }
        } else if v["command"] == "prompt" && v["data"]["disposition"] == "handled" {
            // A prompt handled at once (e.g. an extension command) starts no run, so no agent_settled follows.
            if v["id"] == STEER_ID {
                self.steer_dropped();
            } else {
                self.end_segment(None);
            }
        }
    }

    /// Emits the run tree in the `details.runs` of a `subagent` tool result, if any.
    fn subtree(&self, result: &Value) {
        let Some(runs) = result["details"]["runs"].as_array() else {
            return;
        };
        // One node that does not read (a field of a newer engine, a corrupt write) costs that node only, not the tree.
        let mut nodes = Vec::with_capacity(runs.len());
        for value in runs {
            match serde_json::from_value::<RunNode>(value.clone()) {
                Ok(node) => nodes.push(node),
                Err(e) => spidair_types::log_line(&format!("subagent subtree node not read: {e}")),
            }
        }
        self.emit(ChildEvent::Subtree(nodes));
    }

    fn tool_start(&mut self, tool: &str, args: &Value) {
        self.emit(ChildEvent::ToolCall);
        self.emit(ChildEvent::Activity(format!("{tool} {}", clip(&args.to_string(), 80))));
        if let Some(report) = report_of(tool, args) {
            self.emit(ChildEvent::Report(report));
        }
        let asks = matches!(
            args["reason"].as_str(),
            Some("need_decision" | "interview_request" | "budget_request")
        );
        if tool == "contact_supervisor" && asks {
            let message = args["message"].as_str().unwrap_or_default();
            let question = if args["reason"] == "budget_request" {
                format!("budget request {}: {message}", args["amount"])
            } else {
                message.to_owned()
            };
            self.asked = true;
            self.emit(ChildEvent::Question(question));
        }
    }
}

/// What a child's tool call reports to its owner's inbox, if it reports anything (see [`Report`]). The arguments are the
/// call's: `contact_supervisor` (`reason`, `message`, `amount`), `ask` (`question`, `options`, `default`, `recommended`)
/// and `progress` (`text`, `track`).
fn report_of(tool: &str, args: &Value) -> Option<Report> {
    let text = |name: &str| {
        args[name]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
    };
    match tool {
        "contact_supervisor" => {
            let message = text("message")?;
            match args["reason"].as_str()? {
                "need_decision" | "interview_request" => Some(Report::Question {
                    text: message,
                    options: Vec::new(),
                    default: None,
                    recommended: None,
                }),
                "budget_request" => Some(Report::Question {
                    text: format!("budget request {}: {message}", args["amount"]),
                    options: Vec::new(),
                    default: None,
                    recommended: None,
                }),
                "progress_update" => Some(Report::Progress {
                    text: message,
                    track: None,
                }),
                _ => None,
            }
        }
        "ask" => Some(Report::Question {
            text: text("question")?,
            options: args["options"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default(),
            default: text("default"),
            recommended: text("recommended"),
        }),
        "progress" => Some(Report::Progress {
            text: text("text")?,
            track: text("track"),
        }),
        _ => None,
    }
}

/// The last assistant message in an `agent_end`'s messages.
fn last_assistant(messages: &Value) -> Option<Value> {
    let messages = messages.as_array()?;
    messages.iter().rev().find(|m| m["role"] == "assistant").cloned()
}

/// The idle event for a settled run: the last assistant message's text and whether it ended in an error.
fn idle(last: Option<Value>) -> ChildEvent {
    let Some(last) = last else {
        return ChildEvent::Idle {
            text: String::new(),
            is_error: false,
        };
    };
    let is_error = last["stopReason"] == "error";
    let mut text = text(&last);
    if is_error && text.is_empty() {
        last["errorMessage"].as_str().unwrap_or_default().clone_into(&mut text);
    }
    ChildEvent::Idle { text, is_error }
}

/// Text blocks of a message, joined with newlines.
fn text(message: &Value) -> String {
    let blocks = message["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    let texts: Vec<&str> = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    texts.join("\n")
}

/// At most `max` chars of `s`.
fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    use std::io::BufRead as _;
    use std::time::Instant;

    fn agent() -> AgentDef {
        AgentDef {
            name: "w".into(),
            prompt: "be brief".into(),
            inherit_project_context: true,
            inherit_skills: true,
            ..AgentDef::default()
        }
    }

    fn args(program: &[&str], agent: &AgentDef, model: Option<&str>, thinking: Option<ThinkingLevel>) -> Vec<String> {
        let program: Vec<String> = program.iter().map(|s| (*s).to_owned()).collect();
        command_for(
            &program,
            agent,
            model,
            thinking,
            Path::new("/w"),
            vec![],
            Path::new("/s.jsonl"),
        )
        .unwrap()
        .args
    }

    #[test]
    fn command_for_default_agent() {
        let cmd = command_for(
            &[],
            &agent(),
            None,
            None,
            Path::new("/w"),
            vec![("A".into(), "1".into())],
            Path::new("/s.jsonl"),
        )
        .unwrap();
        assert_eq!(cmd.program, std::env::current_exe().unwrap());
        assert_eq!(cmd.cwd, PathBuf::from("/w"));
        assert_eq!(cmd.env, vec![("A".to_owned(), "1".to_owned())]);
        assert_eq!(
            cmd.args,
            [
                "--mode",
                "rpc",
                "--session",
                "/s.jsonl",
                "--append-system-prompt",
                "<active_agent name=\"w\"/>\n\nbe brief"
            ]
        );
    }

    #[test]
    fn command_for_all_flags() {
        let a = AgentDef {
            model: Some("a/m1".into()),
            tools: Some(vec!["read".into(), "bash".into()]),
            system_prompt_mode: PromptMode::Replace,
            inherit_project_context: false,
            inherit_skills: false,
            ..agent()
        };
        let got = args(&["node", "cli.js"], &a, None, Some(ThinkingLevel::High));
        let want = [
            "cli.js",
            "--mode",
            "rpc",
            "--session",
            "/s.jsonl",
            "--model",
            "a/m1",
            "--thinking",
            "high",
            "--tools",
            "read,bash",
            "--system-prompt",
            "<active_agent name=\"w\"/>\n\nbe brief",
            "--no-skills",
            "--no-context-files",
        ];
        assert_eq!(got, want);
        let cmd = command_for(
            &["node".into()],
            &a,
            None,
            None,
            Path::new("/w"),
            vec![],
            Path::new("/s.jsonl"),
        )
        .unwrap();
        assert_eq!(cmd.program, PathBuf::from("node"));
        assert_eq!(args(&["x"], &a, Some("b/m2"), None)[5], "b/m2", "explicit model wins");
    }

    #[test]
    fn command_for_append_with_prompt_tags_it() {
        let got = args(&["x"], &agent(), None, None);
        let value = &got[got.len() - 1];
        assert_eq!(got[got.len() - 2], "--append-system-prompt");
        assert!(value.starts_with("<active_agent name=\"w\"/>\n\n"), "{value}");
        assert!(value.ends_with("be brief"), "{value}");
    }

    #[test]
    fn command_for_append_with_empty_prompt_still_passes_the_tag() {
        let a = AgentDef {
            prompt: String::new(),
            ..agent()
        };
        assert_eq!(
            args(&["x"], &a, None, None),
            [
                "--mode",
                "rpc",
                "--session",
                "/s.jsonl",
                "--append-system-prompt",
                "<active_agent name=\"w\"/>\n\n"
            ]
        );
    }

    #[test]
    fn command_for_replace_tags_the_prompt() {
        let a = AgentDef {
            system_prompt_mode: PromptMode::Replace,
            ..agent()
        };
        let got = args(&["x"], &a, None, None);
        assert_eq!(got[4], "--system-prompt");
        assert!(got[5].starts_with("<active_agent name=\"w\"/>\n\n"), "{}", got[5]);
        assert!(got[5].ends_with("be brief"));
    }

    #[test]
    fn command_for_escapes_the_agent_name_like_node() {
        let a = AgentDef {
            name: "a&b\"c<d>e".into(),
            ..agent()
        };
        assert_eq!(
            args(&["x"], &a, None, None)[5],
            "<active_agent name=\"a&amp;b&quot;c&lt;d&gt;e\"/>\n\nbe brief"
        );
    }

    pub(super) fn reader() -> (Reader, mpsc::UnboundedReceiver<ChildEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = Reader {
            replies: mpsc::unbounded_channel().0.downgrade(),
            log: None,
            tx,
            last: None,
            jobs: BTreeSet::new(),
            asked: false,
            turn: Arc::default(),
            unasked: false,
            interrupts: mpsc::unbounded_channel().1,
            heard: tokio::time::Instant::now(),
        };
        (reader, rx)
    }

    fn events(lines: &[Value]) -> (Vec<ChildEvent>, Vec<Value>) {
        let (mut r, mut rx) = reader();
        let replies = lines.iter().filter_map(|l| r.handle(l)).collect();
        drop(r);
        let mut got = vec![];
        while let Ok(e) = rx.try_recv() {
            got.push(e);
        }
        (got, replies)
    }

    fn assistant(text: &str, stop: &str, tokens: u64) -> Value {
        json!({"role": "assistant", "content": [{"type": "thinking", "thinking": "hm"}, {"type": "text", "text": text}],
               "usage": {"output": tokens}, "stopReason": stop, "errorMessage": "boom"})
    }

    #[test]
    fn maps_events() {
        let long = "y".repeat(200);
        let runs = json!([{"id": "run-1", "agent": "a", "task": "t", "status": "running", "depth": 1, "cwd": "/",
                           "output": "/o", "startedMs": 1, "turns": 0, "toolCalls": 0, "tokens": 0, "activity": ""}]);
        let (got, replies) = events(&[
            json!({"type": "message_end", "message": assistant(&format!("\n{long}\nmore"), "toolUse", 10)}),
            json!({"type": "message_end", "message": {"role": "user", "content": "hi"}}),
            json!({"type": "message_end", "message": assistant("", "stop", 5)}),
            json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                   "args": {"reason": "progress_update", "message": "fyi"}}),
            json!({"type": "tool_execution_update", "toolName": "subagent",
                   "partialResult": {"details": {"runs": runs}}}),
            json!({"type": "tool_execution_update", "toolName": "subagent", "partialResult": {"details": {}}}),
            json!({"type": "tool_execution_update", "toolName": "bash", "partialResult": {"details": {"runs": []}}}),
            json!({"type": "tool_execution_end", "toolName": "subagent", "result": {"details": {"runs": []}}}),
            json!({"type": "tool_execution_end", "toolName": "bash", "result": {"details": {"runs": []}}}),
            json!({"type": "turn_end"}),
            json!({"type": "response", "command": "prompt", "success": true, "data": {"disposition": "started"}}),
            json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": false, "error": "x"}),
            json!({"type": "response", "command": "abort", "success": false, "error": "y"}),
            json!({"type": "response", "command": "prompt", "id": STEER_ID, "success": true, "data": {"disposition": "handled"}}),
            json!({"type": "response", "command": "prompt", "success": true, "data": {"disposition": "handled"}}),
            json!({"no": "type"}),
        ]);
        let ChildEvent::Subtree(nodes) = &got[7] else {
            panic!("{got:?}")
        };
        assert_eq!(nodes[0].id, "run-1");
        let want = vec![
            ChildEvent::Usage {
                tokens: 10,
                cache_read: 0,
                cost_usd: 0.0,
            },
            ChildEvent::Activity("y".repeat(120)),
            ChildEvent::Answered,
            ChildEvent::Usage {
                tokens: 5,
                cache_read: 0,
                cost_usd: 0.0,
            },
            ChildEvent::ToolCall,
            ChildEvent::Activity(r#"contact_supervisor {"message":"fyi","reason":"progress_update"}"#.into()),
            ChildEvent::Report(Report::Progress {
                text: "fyi".into(),
                track: None,
            }),
            got[7].clone(),
            ChildEvent::Subtree(vec![]),
            ChildEvent::TurnEnd,
            ChildEvent::Activity("steer rejected: x".into()),
            idle("", false),
        ];
        assert_eq!(got, want);
        assert_eq!(replies, Vec::<Value>::new());
    }

    #[test]
    fn agent_end_variants() {
        let settled = json!({"type": "agent_settled", "aborted": false});
        let idle = |messages: Value| events(&[json!({"type": "agent_end", "messages": messages}), settled.clone()]).0;
        let one = |text: &str, is_error| {
            vec![ChildEvent::Idle {
                text: text.into(),
                is_error,
            }]
        };
        assert_eq!(
            idle(json!([assistant("a", "stop", 1), {"role": "user"}])),
            one("a", false)
        );
        assert_eq!(idle(json!([assistant("", "error", 1)])), one("boom", true));
        assert_eq!(idle(json!([assistant("partial", "error", 1)])), one("partial", true));
        assert_eq!(idle(json!([assistant("", "aborted", 1)])), one("", false));
        assert_eq!(idle(json!([])), one("", false));
        assert_eq!(idle(json!(null)), one("", false));
        assert_eq!(
            events(std::slice::from_ref(&settled)).0,
            one("", false),
            "settled without a run"
        );
        let end = |text: &str, stop: &str, retry: bool| json!({"type": "agent_end", "messages": [assistant(text, stop, 0)], "willRetry": retry});
        let (got, _) = events(&[end("a", "stop", false), end("", "error", true), end("b", "stop", false)]);
        assert_eq!(got, [], "agent_end alone ends no run");
        let (got, _) = events(&[
            end("", "error", true),
            end("ok", "stop", false),
            settled.clone(),
            settled,
        ]);
        assert_eq!(
            got,
            [one("ok", false), one("", false)].concat(),
            "the last agent_end counts once"
        );
    }

    /// "Its result arrives as a message by itself when it ends: [...] end your reply", says the engine, and the worker did.
    /// It was taken for done, and its job was killed with it.
    #[test]
    fn a_child_that_ended_its_reply_while_its_job_runs_is_not_done() {
        let end = |text: &str| json!({"type": "agent_end", "messages": [assistant(text, "stop", 0)]});
        let settled = |aborted: bool| json!({"type": "agent_settled", "aborted": aborted});
        let started = json!({"type": "job_started", "jobId": "job-1"});
        let finished = json!({"type": "job_finished", "jobId": "job-1"});
        let ends = |lines: &[Value]| -> Vec<String> {
            let ended = events(lines).0.into_iter().filter_map(|e| match e {
                ChildEvent::Idle { text, .. } => Some(text),
                _ => None,
            });
            ended.collect()
        };
        let waits = [started.clone(), end("I will report when they end."), settled(false)];
        assert_eq!(ends(&waits), Vec::<String>::new());
        let resumed = [
            finished,
            json!({"type": "agent_start"}),
            end("All pass."),
            settled(false),
        ];
        assert_eq!(ends(&[&waits[..], &resumed[..]].concat()), ["All pass."]);
        // A question and an abort end the turn, job or not.
        let asks = json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                          "args": {"reason": "need_decision", "message": "which?"}});
        assert_eq!(ends(&[started.clone(), asks, end("asked"), settled(false)]), ["asked"]);
        assert_eq!(ends(&[started, end("cut"), settled(true)]), ["cut"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_settled_child_does_not_wait_for_ever() {
        let (mut r, mut rx) = reader();
        r.handle(&json!({"type": "job_started", "jobId": "job-1"}));
        r.handle(&json!({"type": "agent_end", "messages": [assistant("the server is up", "stop", 0)]}));
        r.handle(&json!({"type": "agent_settled", "aborted": false}));
        assert!(matches!(rx.try_recv(), Ok(ChildEvent::Activity(a)) if a == "waiting for background job job-1"));
        let held = lock(&r.turn).held.as_ref().unwrap().until;
        assert_eq!(held.duration_since(tokio::time::Instant::now()), JOBS_SILENT);
        give_up(Some(held)).await;
        r.release_held();
        let Ok(ChildEvent::Idle { text, is_error: false }) = rx.try_recv() else {
            panic!("the run ends")
        };
        assert!(
            text.starts_with("the server is up\n\n[background job job-1 still ran after 30"),
            "{text}"
        );
        // The job ended, and no run came of it.
        r.handle(&json!({"type": "agent_settled", "aborted": false}));
        r.handle(&json!({"type": "job_finished", "jobId": "job-1"}));
        assert_eq!(
            lock(&r.turn)
                .held
                .as_ref()
                .unwrap()
                .until
                .duration_since(tokio::time::Instant::now()),
            NEXT_RUN
        );
    }

    /// 4.8 GB of the operator's disk were these: each holds all the output so far.
    #[test]
    fn progress_snapshots_are_not_logged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let (mut r, _rx) = reader();
        r.log = Some(platform::EventLog::open(&path).unwrap());
        for n in 0..100 {
            r.line(format!("{{\"type\":\"tool_execution_update\",\"n\":{n}}}\n").as_bytes());
            r.line(b"{\"type\":\"message_update\"}\n");
        }
        r.line(b"{\"type\":\"tool_execution_end\"}\n");
        r.line(b"not json\n");
        let log = std::fs::read_to_string(&path).unwrap();
        assert_eq!(log, "{\"type\":\"tool_execution_end\"}\nnot json\n");
    }

    #[test]
    fn long_tool_args_are_clipped() {
        let (got, _) = events(&[json!({"type": "tool_execution_start", "toolName": "bash",
                                       "args": {"command": "z".repeat(300)}})]);
        let ChildEvent::Activity(a) = &got[1] else { panic!() };
        assert_eq!(a.chars().count(), "bash ".len() + 80);
    }

    #[test]
    fn dialogs_get_cancelled_others_ignored() {
        let req = |method: &str| json!({"type": "extension_ui_request", "id": method, "method": method});
        let (got, replies) = events(&["select", "confirm", "input", "editor", "notify", "setStatus"].map(req));
        assert_eq!(got, []);
        let ids: Vec<&str> = replies.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["select", "confirm", "input", "editor"]);
        assert_eq!(
            replies[0],
            json!({"type": "extension_ui_response", "id": "select", "cancelled": true})
        );
    }

    // ---- process tests: the test binary re-executes itself as a scripted RPC child ----

    /// Slack over the grace periods for the kill and its teardown on a busy machine.
    const KILL_SLACK: Duration = Duration::from_secs(2);

    /// The child program for [`command_for`]: this test binary running only [`fake_child_main`] with `scenario`.
    /// The flags `command_for` appends land after `--`, where libtest takes them as name filters that match nothing.
    pub(crate) fn fake_program(scenario: &str) -> Vec<String> {
        let exe = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let args = [
            "child::tests::fake_child_main",
            "--exact",
            "--nocapture",
            "--ignored",
            // With one thread (libtest's default on one CPU) `test <name> ... ` stands before the child's first line.
            "--test-threads=2",
            "--",
        ];
        let mut program = vec![exe];
        program.extend(args.map(String::from));
        program.push(format!("fake-child={scenario}"));
        program
    }

    fn fake(scenario: &str) -> ChildCommand {
        let session = std::env::temp_dir().join("spidair-fake-child.jsonl");
        command_for(
            &fake_program(scenario),
            &agent(),
            None,
            None,
            &std::env::temp_dir(),
            vec![],
            &session,
        )
        .unwrap()
    }

    /// Events up to and including the next `Idle` or `Exited`.
    async fn until_idle(rx: &mut mpsc::UnboundedReceiver<ChildEvent>) -> Vec<ChildEvent> {
        let mut got = vec![];
        loop {
            let e = tokio::time::timeout(Duration::from_secs(20), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let end = matches!(e, ChildEvent::Idle { .. } | ChildEvent::Exited { .. });
            got.push(e);
            if end {
                return got;
            }
        }
    }

    fn last(events: &[ChildEvent]) -> &ChildEvent {
        events.last().unwrap()
    }

    fn idle(text: &str, is_error: bool) -> ChildEvent {
        ChildEvent::Idle {
            text: text.into(),
            is_error,
        }
    }

    #[tokio::test]
    async fn prompt_reports_usage_question_and_idle() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let (child, mut rx) = Child::spawn(fake("rpc"), Some(log.clone())).await.unwrap();
        assert!(child.pid() > 0);
        child.prompt("ask").await.unwrap();
        let got = until_idle(&mut rx).await;
        assert!(
            got.contains(&ChildEvent::Usage {
                tokens: 100,
                cache_read: 0,
                cost_usd: 0.0
            }),
            "{got:?}"
        );
        assert!(got.contains(&ChildEvent::Activity("hello".into())));
        assert!(got.contains(&ChildEvent::Question("which one?".into())));
        assert!(got.contains(&ChildEvent::TurnEnd));
        assert_eq!(last(&got), &idle("asking", false));
        let start = Instant::now();
        child.stop().await;
        assert!(start.elapsed() < STOP_GRACE, "a cooperative child exits on EOF");
        assert_eq!(until_idle(&mut rx).await, [idle("", false)], "stop aborts first");
        assert!(matches!(
            last(&until_idle(&mut rx).await),
            ChildEvent::Exited { code: Some(0), .. }
        ));
        assert!(child.prompt("again").await.is_err(), "stdin is closed");
        let log = std::fs::read_to_string(log).unwrap();
        assert!(log.contains("running 1 test"), "non-JSON lines are logged raw");
        assert!(log.lines().any(|l| l.contains("\"agent_end\"")));
    }

    /// The operator answers a run the moment it shows as working, before its task is written: the child must read the
    /// task first, or it runs the answer as its task and refuses the task as a second prompt.
    #[tokio::test]
    async fn a_steer_before_the_first_prompt_goes_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let (child, mut rx) = Child::spawn(fake("rpc"), Some(log)).await.unwrap();
        assert!(child.steer("left").await.unwrap());
        child.prompt("slow").await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("steered: left", false));
        child.stop().await;
    }

    #[tokio::test]
    async fn steer_abort_and_failed_prompt() {
        let (child, mut rx) = Child::spawn(fake("rpc"), None).await.unwrap();
        child.abort().await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("", false));
        assert!(!child.steer("late").await.unwrap(), "that turn has ended");
        child.prompt("slow").await.unwrap();
        assert!(child.steer("left").await.unwrap());
        assert_eq!(last(&until_idle(&mut rx).await), &idle("steered: left", false));
        assert!(!child.steer("late").await.unwrap());
        // A prompt to the paused child: it works, and takes steers.
        child.resume(&Limits::default(), "slow").unwrap();
        assert!(child.steer("right").await.unwrap());
        assert_eq!(last(&until_idle(&mut rx).await), &idle("steered: right", false));
        child.prompt("reject").await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("no model", true));
        child.prompt("fail").await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("boom", true));
        child.prompt("retry").await.unwrap();
        assert_eq!(
            until_idle(&mut rx).await,
            [idle("recovered", false)],
            "a retried error is no error"
        );
        child.prompt("handled").await.unwrap();
        assert_eq!(
            until_idle(&mut rx).await,
            [idle("", false)],
            "a handled prompt starts no run"
        );
        child.prompt("go").await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("done: go", false));
    }

    #[tokio::test]
    async fn extension_dialog_is_cancelled() {
        let (child, mut rx) = Child::spawn(fake("rpc"), None).await.unwrap();
        child.prompt("ui").await.unwrap();
        let ChildEvent::Idle { text, .. } = last(&until_idle(&mut rx).await).clone() else {
            panic!()
        };
        let reply: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            reply,
            json!({"type": "extension_ui_response", "id": "u1", "cancelled": true})
        );
    }

    #[tokio::test]
    async fn exit_code_and_stderr_tail() {
        let (child, mut rx) = Child::spawn(fake("rpc"), None).await.unwrap();
        child.prompt("exit").await.unwrap();
        let ChildEvent::Exited { code, stderr_tail } = last(&until_idle(&mut rx).await).clone() else {
            panic!()
        };
        assert_eq!(code, Some(3));
        assert_eq!(stderr_tail.len(), STDERR_TAIL);
        assert!(stderr_tail.ends_with("xTAIL"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_leads_its_own_session_and_stop_still_ends_it() {
        let (child, mut rx) = Child::spawn(fake("session"), None).await.unwrap();
        assert_eq!(until_idle(&mut rx).await, [idle("session leader: true", false)]);
        child.stop().await;
        assert!(matches!(last(&until_idle(&mut rx).await), ChildEvent::Exited { .. }));
    }

    #[tokio::test]
    async fn stop_kills_a_child_that_ignores_eof() {
        let (child, mut rx) = Child::spawn(fake("stubborn"), None).await.unwrap();
        assert_eq!(until_idle(&mut rx).await, [idle("ready", false)]);
        child.prompt(&"x".repeat(1 << 20)).await.unwrap();
        let start = Instant::now();
        child.stop().await;
        assert!(start.elapsed() >= STOP_GRACE);
        // A full stdin pipe does not block stop. Unix ends the child with SIGTERM; Windows has no signals, so the
        // child is killed after the same grace (a console child ignores the close request).
        assert!(
            start.elapsed() < STOP_GRACE + TERM_GRACE + KILL_SLACK,
            "stop took {:?}",
            start.elapsed()
        );
        let ChildEvent::Exited { code, .. } = last(&until_idle(&mut rx).await).clone() else {
            panic!()
        };
        if cfg!(unix) {
            assert_eq!(code, None, "SIGTERM ends the child, no exit code");
        }
    }

    #[tokio::test]
    async fn exit_is_reported_while_a_grandchild_holds_stdout() {
        let (child, mut rx) = Child::spawn(fake("rpc"), None).await.unwrap();
        let start = Instant::now();
        child.prompt("orphan").await.unwrap();
        let got = until_idle(&mut rx).await;
        let tree = ProcessTree::assign(Some(child.pid()));
        platform::kill_group(child.pid(), &tree);
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        assert!(got.contains(&ChildEvent::Activity("before exit".into())), "{got:?}");
        assert!(
            matches!(last(&got), ChildEvent::Exited { code: Some(5), .. }),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn dropping_the_child_kills_it() {
        let (child, mut rx) = Child::spawn(fake("stubborn"), None).await.unwrap();
        until_idle(&mut rx).await;
        drop(child);
        let ChildEvent::Exited { code, .. } = last(&until_idle(&mut rx).await).clone() else {
            panic!()
        };
        // A kill is SIGKILL on Unix (no exit code) and TerminateProcess on Windows (an exit code).
        assert_eq!(code.is_none(), cfg!(unix), "{code:?}");
    }

    #[tokio::test]
    async fn a_child_gets_no_herdr_variables() {
        // The parent's pane is not the child's: a HERDR_* variable given to the child, or inherited from this process,
        // must not reach it.
        // This process inherited none for sure (CI has none), so the test runs again in a process that did.
        if std::env::var_os("SPIDAIR_TEST_HERDR_PARENT").is_none() {
            let run = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["child::tests::a_child_gets_no_herdr_variables", "--exact"])
                .env("SPIDAIR_TEST_HERDR_PARENT", "1")
                .env("HERDR_PANE_ID", "w1:p1")
                .env("HERDR_ENV", "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&run.stdout);
            assert!(run.status.success() && text.contains("1 passed"), "{text}");
            return;
        }
        let mut cmd = fake("env");
        cmd.env = vec![
            ("HERDR_PANE_ID".into(), "w5:p2J".into()),
            ("HERDR_ENV".into(), "1".into()),
            ("SPIDAIR_TEST".into(), "1".into()),
        ];
        let (child, mut rx) = Child::spawn(cmd, None).await.unwrap();
        child.prompt("env").await.unwrap();
        assert_eq!(last(&until_idle(&mut rx).await), &idle("env:PATH,SPIDAIR_TEST", false));
    }

    #[tokio::test]
    async fn spawn_error_names_the_program() {
        let mut cmd = fake("rpc");
        cmd.program = PathBuf::from("/nonexistent/spidair");
        let err = Child::spawn(cmd, None).await.unwrap_err();
        assert!(err.to_string().contains("/nonexistent/spidair"), "{err}");
    }

    #[tokio::test]
    async fn a_missing_working_directory_is_named_not_the_binary() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("worktree-not-created");
        let mut cmd = fake("rpc");
        cmd.cwd = gone.clone();
        let err = Child::spawn(cmd, None).await.unwrap_err();
        let text = err.to_string();
        assert_eq!(
            text,
            format!("child: working directory does not exist: {}", gone.display())
        );
        assert!(!text.contains("cannot start"), "{text}");
    }

    fn out(v: &Value) {
        println!("{v}");
    }

    /// One run ending with `text`: `agent_end`, then `agent_settled`.
    fn agent_end(text: &str, stop: &str) {
        out(&json!({"type": "agent_end", "messages": [{"role": "user", "content": "x"}, assistant(text, stop, 0)]}));
        out(&json!({"type": "agent_settled", "aborted": stop == "aborted"}));
    }

    /// A steer of a busy agent. `late`: its reply had just ended, and nobody has read that yet: the prompt starts a run.
    fn take_steer(message: &str, late: bool) {
        if late {
            agent_end("the reply before the steer", "stop");
            out(&json!({"type": "agent_start"}));
        }
        out(&json!({"type": "message_end", "message": {"role": "user", "content": message}}));
        agent_end(&format!("steered: {message}"), "stop");
    }

    /// Starts a `sleeper` fake child that inherits stdin, stdout and stderr and outlives its parent. It ends when its
    /// stdin closes, which happens when the test drops its [`Child`]. A sleep would instead hold the test's inherited
    /// stdio for the whole sleep.
    #[expect(clippy::zombie_processes, reason = "the grandchild must outlive its parent")]
    fn spawn_sleeper() {
        let scenario = |a: String| {
            if a.starts_with("fake-child=") {
                "fake-child=sleeper".to_owned()
            } else {
                a
            }
        };
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(std::env::args().skip(1).map(scenario))
            .spawn()
            .unwrap();
    }

    /// The prompt on which the fake child starts a background job and ends its reply.
    pub(crate) const WAIT_FOR_JOB: &str = "wait for a job";
    /// The prompt on which it starts a job and works until aborted; the job's end then starts a run of its own.
    pub(crate) const LEAVE_A_JOB: &str = "leave a job";
    /// A prompt whose reply ends just before the steer of it arrives.
    pub(crate) const LATE_STEER: &str = "end as the steer comes";

    fn job_ended() {
        out(&json!({"type": "job_finished", "jobId": "job-1"}));
    }

    /// The fake child's answer to a prompt, chosen by its text.
    #[expect(clippy::exit, reason = "the fake child must exit with a chosen code")]
    #[expect(
        clippy::too_many_lines,
        reason = "the fake child's scenarios are one match, one arm each"
    )]
    fn fake_prompt(message: &str) {
        match message {
            "reject" => out(&json!({"type": "response", "command": "prompt", "success": false, "error": "no model"})),
            "ui" => {
                out(&json!({"type": "extension_ui_request", "id": "n1", "method": "notify", "message": "hi"}));
                out(
                    &json!({"type": "extension_ui_request", "id": "u1", "method": "select", "title": "?",
                            "options": ["a"]}),
                );
            }
            "where" => agent_end(&std::env::current_dir().unwrap().display().to_string(), "stop"),
            // reports the system prompt it was started with
            "system prompt" => {
                let mut args = std::env::args().skip_while(|a| !a.ends_with("system-prompt"));
                agent_end(&args.nth(1).unwrap_or_default(), "stop");
            }
            "exit" => {
                eprint!("{}TAIL", "x".repeat(3000));
                std::process::exit(3);
            }
            // a milestone by the `progress` tool, one by `progress_update`, then a question that ends the turn
            "report" => {
                out(&json!({"type": "tool_execution_start", "toolName": "progress",
                            "args": {"text": "tests pass", "track": "fix"}}));
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "progress_update", "message": "halfway"}}),
                );
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "need_decision", "message": "which one?"}}),
                );
                out(&json!({"type": "turn_end"}));
                agent_end("reporting", "stop");
            }
            "ask" => {
                out(&json!({"type": "message_end", "message": assistant("hello\nworld", "toolUse", 100)}));
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "need_decision", "message": "which one?"}}),
                );
                out(&json!({"type": "turn_end"}));
                agent_end("asking", "stop");
            }
            // asks its supervisor and goes on working (no end of the turn): only a steer ends it
            "ask and work on" => out(
                &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                        "args": {"reason": "need_decision", "message": "which one?"}}),
            ),
            "fail" => agent_end("", "error"),
            // spends 100 tokens a message up to the total its test allows (see `allow_spending`); the commands it reads
            // are echoed by the command loop (`budget_seen`, `notice_seen`)
            "watch" => {
                std::thread::spawn(spend_to_the_mark);
            }
            "retry" => {
                out(&json!({"type": "agent_end", "messages": [assistant("", "error", 0)], "willRetry": true}));
                agent_end("recovered", "stop");
            }
            "handled" => out(&json!({"type": "response", "command": "prompt", "success": true,
                                      "data": {"disposition": "handled"}})),
            "orphan" => {
                spawn_sleeper();
                out(&json!({"type": "message_end", "message": assistant("before exit", "stop", 0)}));
                std::process::exit(5);
            }
            // reports which of the watched variables it sees, sorted and comma-joined: PATH and SPIDAIR_TEST must reach
            // it, the HERDR_* ones must not
            "env" => {
                let mut keys: Vec<String> = std::env::vars()
                    .map(|(k, _)| k)
                    .filter(|k| matches!(k.as_str(), "PATH" | "SPIDAIR_TEST" | "HERDR_ENV" | "HERDR_PANE_ID"))
                    .collect();
                keys.sort();
                agent_end(&format!("env:{}", keys.join(",")), "stop");
            }
            WAIT_FOR_JOB => {
                out(&json!({"type": "job_started", "jobId": "job-1"}));
                agent_end("I will report when it ends.", "stop");
            }
            "die while waiting for a job" => {
                out(&json!({"type": "job_started", "jobId": "job-1"}));
                agent_end("The report before the crash.", "stop");
                std::process::exit(3);
            }
            // asks, ends its turn, and settles once more
            "ask and settle again" => {
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "need_decision", "message": "which one?"}}),
                );
                agent_end("asking", "stop");
                agent_end("asking again", "stop");
                out(&json!({"type": "message_end", "message": assistant("read it all", "stop", 0)}));
            }
            // works until it is aborted; its job ends after that
            LEAVE_A_JOB => {
                out(&json!({"type": "job_started", "jobId": "job-1"}));
                out(&json!({"type": "message_end", "message": assistant("working beside a job", "toolUse", 7)}));
            }
            // asks, ends its turn, and works on by itself when its job ends
            "ask beside a job" => {
                out(&json!({"type": "job_started", "jobId": "job-1"}));
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "need_decision", "message": "which one?"}}),
                );
                agent_end("asking", "stop");
                job_ended();
                out(&json!({"type": "agent_start"}));
            }
            // reports the spawn depth it was given and the prompt its parent appended
            "level" => {
                let args: Vec<String> = std::env::args().collect();
                let prompt = args.windows(2).find(|w| w[0] == "--append-system-prompt");
                let prompt = prompt.map(|w| w[1].as_str()).unwrap_or_default();
                let depth = std::env::var("SPIDAIR_SUBAGENT_DEPTH").unwrap_or_default();
                agent_end(&format!("depth {depth}: {prompt}"), "stop");
            }
            // works until steered or aborted; the second one is about to end when the steer comes
            LATE_STEER | "slow" => out(&json!({"type": "message_end", "message": assistant("thinking", "toolUse", 7)})),
            // asks its supervisor for 500 more tokens, and ends its turn
            "budget" => {
                out(
                    &json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                            "args": {"reason": "budget_request", "message": "need more for the sweep",
                                     "amount": {"tokens": 500}}}),
                );
                out(&json!({"type": "turn_end"}));
                agent_end("asking for budget", "stop");
            }
            // a looping child: 100 tokens a message, until its parent stops it (or 1000 messages)
            "loop" => {
                for _ in 0..1000 {
                    out(&json!({"type": "message_end", "message": assistant("again", "toolUse", 100)}));
                    std::thread::sleep(Duration::from_millis(5));
                }
                agent_end("the loop ended", "stop");
            }
            _ => {
                out(&json!({"type": "response", "command": "prompt", "success": true}));
                out(&json!({"type": "message_end", "message": assistant(&format!("done: {message}"), "stop", 10)}));
                out(&json!({"type": "turn_end"}));
                agent_end(&format!("done: {message}"), "stop");
            }
        }
    }

    /// The file in the child's folder that says how many tokens the `watch` scenario may have spent in total.
    const SPENDING_MARK: &str = "spend-to";

    /// Lets the `watch` child that runs in `cwd` spend up to `tokens` in total. It waits there for the next call. (It spent
    /// on its own before, 100 tokens every 50 ms: on a loaded runner the test raised the allocation after the child had
    /// passed the old one and was stopped by it, and then waited 60 s for a notice of a stopped run.)
    pub(crate) fn allow_spending(cwd: &Path, tokens: u64) {
        let next = cwd.join("spend-to.next");
        std::fs::write(&next, tokens.to_string()).unwrap();
        std::fs::rename(&next, cwd.join(SPENDING_MARK)).unwrap();
    }

    /// The `watch` scenario's spending: messages of 100 tokens up to the mark, until the process ends with its stdin.
    fn spend_to_the_mark() {
        let mut spent = 0;
        loop {
            let mark = std::fs::read_to_string(SPENDING_MARK)
                .ok()
                .and_then(|t| t.parse::<u64>().ok());
            if mark.is_some_and(|mark| spent < mark) {
                spent += 100;
                out(&json!({"type": "message_end", "message": assistant("again", "toolUse", 100)}));
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn touch(path: Option<&str>) {
        if let Some(path) = path {
            let _ = std::fs::OpenOptions::new().create(true).append(true).open(path);
        }
    }

    /// The scripted RPC child. Runs only when started by [`fake_program`] (argument `fake-child=<scenario>`):
    /// `stubborn` ignores stdin and EOF, `sleeper` exits at EOF of stdin, any other scenario answers commands, prompts
    /// by their text. `deaf` answers them too, but ignores an abort and EOF: a stop takes its whole grace.
    #[test]
    #[ignore = "fake RPC child for the process tests"]
    #[expect(
        clippy::too_many_lines,
        reason = "the fake child's commands are one match, one arm each"
    )]
    fn fake_child_main() {
        let Some(scenario) = std::env::args().find_map(|a| a.strip_prefix("fake-child=").map(str::to_owned)) else {
            return;
        };
        if scenario == "session" {
            // A child in its own session: its session id is its own pid, so it leads a new session.
            // Windows has no sessions; the session test itself only runs on unix.
            #[cfg(unix)]
            let leader = nix::unistd::getsid(None).is_ok_and(|sid| sid == nix::unistd::getpid());
            #[cfg(not(unix))]
            let leader = false;
            agent_end(&format!("session leader: {leader}"), "stop");
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            return;
        }
        if scenario == "sleeper" {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            return;
        }
        if scenario == "stubborn" {
            agent_end("ready", "stop");
            loop {
                std::thread::sleep(Duration::from_mins(1));
            }
        }
        // The session file a real child writes on its first prompt (`--session <path>`): created here so a run can be
        // revived from it.
        let args: Vec<String> = std::env::args().collect();
        let session = args.windows(2).find(|w| w[0] == "--session").map(|w| w[1].clone());
        // Set by the `wait for a job` prompt: the engine's agent is idle then, so a steer only queues and an abort does
        // nothing. A prompt with `streamingBehavior` starts a run.
        let mut waits_for_job = false;
        // A steer of that kind whose run has not begun: the abort that follows it comes after the run's start.
        let mut starting = false;
        let mut leaves_job = false;
        // The run the job's end started after an abort; it has no end unless another abort comes.
        let mut went_on = false;
        let mut at_work = false;
        let mut ends_late = false;
        for line in std::io::stdin().lock().lines() {
            let line = line.unwrap();
            let cmd: Value = serde_json::from_str(&line).unwrap();
            let message = cmd["message"].as_str().unwrap_or_default();
            match cmd["type"].as_str().unwrap() {
                "abort" if waits_for_job || scenario == "deaf" => {}
                "abort" if starting => {
                    starting = false;
                    out(&json!({"type": "agent_start"}));
                    job_ended();
                    agent_end("", "aborted");
                }
                "prompt" if waits_for_job && message == "slow to start" => {
                    waits_for_job = false;
                    starting = true;
                }
                "abort" if leaves_job => {
                    leaves_job = false;
                    went_on = true;
                    agent_end("", "aborted");
                    job_ended();
                    out(&json!({"type": "agent_start"}));
                    agent_end("worked on by itself", "stop");
                }
                // Only a sign that the abort came: the run it was for has settled above, and an idle agent says no more.
                "abort" if went_on => {
                    went_on = false;
                    out(&json!({"type": "message_end", "message": assistant("aborted again", "aborted", 0)}));
                }
                // A busy agent refuses a prompt that does not say what to do with it.
                "prompt" if at_work && cmd["streamingBehavior"].is_null() => out(
                    &json!({"type": "response", "command": "prompt", "success": false, "error": "already processing"}),
                ),
                "prompt" if at_work => {
                    at_work = false;
                    out(&json!({"type": "response", "command": "prompt", "success": true}));
                    out(&json!({"type": "message_end", "message": {"role": "user", "content": message}}));
                    agent_end(&format!("answered: {message}"), "stop");
                }
                // The run a steer starts stops the job (its end is told) and reports.
                "prompt" if waits_for_job && cmd["id"] == STEER_ID && cmd["streamingBehavior"] == "steer" => {
                    waits_for_job = false;
                    out(&json!({"type": "agent_start"}));
                    out(&json!({"type": "message_end", "message": {"role": "user", "content": message}}));
                    job_ended();
                    agent_end(&format!("steered: {message}"), "stop");
                }
                "prompt" if cmd["id"] == STEER_ID => take_steer(message, std::mem::take(&mut ends_late)),
                "prompt" => {
                    touch(session.as_deref());
                    // A later prompt finds the job ended.
                    waits_for_job.then(job_ended);
                    waits_for_job = message == WAIT_FOR_JOB;
                    leaves_job = message == LEAVE_A_JOB;
                    at_work = message == "ask beside a job";
                    ends_late = message == LATE_STEER;
                    fake_prompt(message);
                }
                "abort" => agent_end("", "aborted"),
                "extension_ui_response" => agent_end(&line, "stop"),
                "budget" => out(&json!({"type": "budget_seen", "line": cmd})),
                "notice" => out(&json!({"type": "notice_seen", "message": cmd["message"]})),
                _ => {}
            }
        }
        if scenario == "deaf" {
            std::thread::sleep(Duration::from_mins(1));
        }
    }

    /// A child whose standard output is known to the byte: `sh` running `script`.
    #[cfg(unix)]
    fn sh(script: &str) -> ChildCommand {
        ChildCommand {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![],
            cwd: std::env::temp_dir(),
        }
    }

    #[test]
    fn a_messages_usage_is_what_it_cost_with_cache_reads_apart() {
        let usage = json!({"output": 100, "input": 20, "cacheWrite": 3, "cacheRead": 5000, "cost": {"total": 0.25}});
        let (got, _) = events(&[json!({"type": "message_end", "message": {"role": "assistant", "usage": usage}})]);
        assert_eq!(
            got,
            [ChildEvent::Usage {
                tokens: 123,
                cache_read: 5000,
                cost_usd: 0.25
            }]
        );
    }

    #[test]
    fn the_run_tree_is_read_from_the_end_of_a_subagent_call_only() {
        let end = |tool: &str| {
            let run = json!({"id": "run-1", "agent": "a", "task": "t", "status": "done", "depth": 1, "cwd": "/",
                             "output": "/o", "startedMs": 1, "turns": 0, "toolCalls": 0, "tokens": 0, "activity": ""});
            events(&[json!({"type": "tool_execution_end", "toolName": tool, "result": {"details": {"runs": [run]}}})]).0
        };
        let got = end("subagent");
        assert!(
            matches!(&got[..], [ChildEvent::Subtree(runs)] if runs[0].id == "run-1"),
            "{got:?}"
        );
        assert_eq!(end("bash"), []);
    }

    #[test]
    fn a_retry_that_never_ran_does_not_replace_the_last_result() {
        let end = |text: &str, stop: &str, retry: bool| json!({"type": "agent_end", "messages": [assistant(text, stop, 0)], "willRetry": retry});
        let settled = json!({"type": "agent_settled", "aborted": true});
        let (got, _) = events(&[
            end("the report", "stop", false),
            end("", "error", true),
            settled.clone(),
        ]);
        assert_eq!(got, [idle("the report", false)]);
        let (got, _) = events(&[end("", "error", true), settled]);
        assert_eq!(got, [idle("", false)], "the user cancelled the retry: no error");
    }

    #[test]
    fn a_question_and_a_budget_request_reach_the_owners_inbox() {
        let report = |tool: &str, args: Value| {
            let (got, _) = events(&[json!({"type": "tool_execution_start", "toolName": tool, "args": args})]);
            got.into_iter()
                .filter_map(|e| match e {
                    ChildEvent::Report(report) => Some(report),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let ask = json!({"question": " Which one? ", "options": ["left", "right"], "default": "left", "recommended": "right"});
        assert_eq!(
            report("ask", ask),
            [Report::Question {
                text: "Which one?".into(),
                options: vec!["left".into(), "right".into()],
                default: Some("left".into()),
                recommended: Some("right".into()),
            }]
        );
        let more = json!({"reason": "budget_request", "message": "for the sweep", "amount": {"tokens": 500}});
        assert_eq!(
            report("contact_supervisor", more),
            [Report::Question {
                text: "budget request {\"tokens\":500}: for the sweep".into(),
                options: vec![],
                default: None,
                recommended: None,
            }]
        );
    }

    #[tokio::test]
    async fn kill_now_ends_a_child_that_is_still_held() {
        let (child, mut rx) = Child::spawn(fake("stubborn"), None).await.unwrap();
        until_idle(&mut rx).await;
        child.kill_now();
        let ChildEvent::Exited { code, .. } = last(&until_idle(&mut rx).await).clone() else {
            panic!()
        };
        // SIGKILL on Unix (no exit code), TerminateProcess on Windows (an exit code).
        assert_eq!(code.is_none(), cfg!(unix), "{code:?}");
        drop(child);
    }

    /// The place of a run is kept while the process lives, and is free by the time `stop` returns, or once a dropped child has
    /// been killed.
    #[tokio::test]
    async fn a_place_is_free_when_its_process_has_exited_and_not_before() {
        let places = Arc::new(tokio::sync::Semaphore::new(1));
        let place = Arc::clone(&places).acquire_owned().await.unwrap();
        let (child, mut rx) = Child::spawn_in(place, fake("rpc"), None).await.unwrap();
        child.prompt("go").await.unwrap();
        until_idle(&mut rx).await;
        assert_eq!(places.available_permits(), 0, "the process lives");
        child.stop().await;
        let place = Arc::clone(&places).try_acquire_owned().expect("the process has exited");

        let (child, mut rx) = Child::spawn_in(place, fake("stubborn"), None).await.unwrap();
        until_idle(&mut rx).await;
        drop(child);
        assert_eq!(places.available_permits(), 0, "a dropped child is still to be killed");
        let freed = tokio::time::timeout(Duration::from_secs(20), places.acquire()).await;
        assert!(freed.is_ok(), "the place of a dropped child is not freed");
    }

    /// A child that ignores the end of its stdin is asked with SIGTERM before it is killed, so it can clean up.
    #[cfg(unix)]
    #[tokio::test]
    async fn stop_lets_a_child_clean_up_on_sigterm() {
        let script = r#"trap 'exit 7' TERM; echo '{"type":"agent_settled"}'; while :; do sleep 60 & wait; done"#;
        let (child, mut rx) = Child::spawn(sh(script), None).await.unwrap();
        assert_eq!(until_idle(&mut rx).await, [idle("", false)]);
        child.stop().await;
        let got = until_idle(&mut rx).await;
        assert!(
            matches!(last(&got), ChildEvent::Exited { code: Some(7), .. }),
            "the exit code of its own handler: {got:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_event_log_ends_with_the_last_line_of_the_child() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        // The process goes on for a moment after it closed its output.
        let script = r#"echo '{"type":"turn_end"}'; exec >&-; sleep 0.1"#;
        let (_child, mut rx) = Child::spawn(sh(script), Some(log.clone())).await.unwrap();
        let got = until_idle(&mut rx).await;
        assert!(
            matches!(last(&got), ChildEvent::Exited { code: Some(0), .. }),
            "{got:?}"
        );
        assert_eq!(std::fs::read_to_string(log).unwrap(), "{\"type\":\"turn_end\"}\n");
    }

    /// Prompts `child` until it refuses one.
    async fn until_refused(child: &Child) {
        while child.prompt("more").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn a_child_that_has_exited_refuses_prompts() {
        let (child, mut rx) = Child::spawn(fake("rpc"), None).await.unwrap();
        child.prompt("exit").await.unwrap();
        assert!(matches!(last(&until_idle(&mut rx).await), ChildEvent::Exited { .. }));
        // The first write to the closed pipe is what tells the writer; from then on a prompt is an error.
        tokio::time::timeout(Duration::from_secs(20), until_refused(&child))
            .await
            .unwrap();
        let error = child.prompt("more").await.unwrap_err();
        assert_eq!(error.to_string(), "child: stdin is closed");
    }

    /// The error ends the reply, so no result of the job will go on with it.
    #[test]
    fn a_reply_that_failed_ends_the_run_although_a_job_runs() {
        for (stop, is_error) in [("error", true), ("aborted", false)] {
            let (got, _) = events(&[
                json!({"type": "job_started", "jobId": "job-1"}),
                json!({"type": "agent_end", "messages": [assistant("cut", stop, 0)]}),
                json!({"type": "agent_settled", "aborted": false}),
            ]);
            assert_eq!(got, [idle("cut", is_error)], "{stop}");
        }
    }

    /// The job's result starts the next reply, which may think for longer than the wait for its start.
    #[tokio::test(start_paused = true)]
    async fn the_wait_for_a_job_is_over_when_the_next_reply_starts() {
        let (mut r, _rx) = reader();
        for line in [
            json!({"type": "job_started", "jobId": "job-1"}),
            json!({"type": "agent_end", "messages": [assistant("I wait.", "stop", 0)]}),
            json!({"type": "agent_settled", "aborted": false}),
            json!({"type": "job_finished", "jobId": "job-1"}),
            json!({"type": "agent_start"}),
        ] {
            r.handle(&line);
        }
        let until = lock(&r.turn).held.as_ref().map(|held| held.until);
        let given_up = tokio::time::timeout(Duration::from_hours(1), give_up(until)).await;
        assert!(given_up.is_err(), "the old report ended a working run");
    }

    /// Only the supervisor's words answer a question, not the result of the tool that asked it.
    #[test]
    fn a_tool_result_does_not_answer_the_question_of_a_child() {
        let (got, _) = events(&[
            json!({"type": "job_started", "jobId": "job-1"}),
            json!({"type": "tool_execution_start", "toolName": "contact_supervisor",
                   "args": {"reason": "need_decision", "message": "which?"}}),
            json!({"type": "message_end", "message": {"role": "toolResult", "content": []}}),
            json!({"type": "agent_end", "messages": [assistant("asked", "stop", 0)]}),
            json!({"type": "agent_settled", "aborted": false}),
        ]);
        assert!(got.contains(&ChildEvent::Question("which?".into())), "{got:?}");
        assert!(!got.contains(&ChildEvent::Answered), "{got:?}");
        assert_eq!(
            last(&got),
            &idle("asked", false),
            "the question ends the turn, job or not"
        );
    }

    #[test]
    fn the_wait_of_a_child_for_a_usage_window_and_its_end_are_shown() {
        // The next try is in the past, so the line holds no time.
        let wait = json!({"reason": "usageLimit", "attempt": 1, "since": 1, "nextTry": 2, "window": "5-hour",
                          "message": "limit reached"});
        let ended = |resumed: bool| json!({"type": "request_wait_end", "resumed": resumed});
        let (got, _) = events(&[json!({"type": "request_wait", "wait": wait}), ended(true)]);
        assert_eq!(
            got,
            [
                ChildEvent::Activity("waiting: 5-hour usage limit · trying again now".into()),
                ChildEvent::Activity("the wait is over, going on".into()),
            ]
        );
        assert_eq!(events(&[ended(false)]).0, [], "a cancelled wait goes on with nothing");
    }
}

#[cfg(test)]
#[path = "child/held_tests.rs"]
mod held_tests;
