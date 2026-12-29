//! The `bash` tool (Pi's `bash.js` and `output-accumulator.js`): runs a command in the user's bash, merges stdout
//! and stderr, keeps the tail for the model and the full output in a temp file, and can run in the background.

use std::fs::File;
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_proctree::{ProcessTree, output};
use spidair_types::{
    BoxFuture, CancelToken, ConstrainedSampling, ContentBlock, Job, JobProgress, Result, StrictMode, Tool, ToolContext,
    ToolDef, ToolOutcome, ToolOutput, ToolUpdates,
};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until};

use crate::leftover::{Purpose, purpose};
use crate::platform;
use crate::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, Limits, TruncatedBy, format_size, truncate_tail};

/// Minimum time between two partial output updates (Pi's `BASH_UPDATE_THROTTLE_MS`).
const UPDATE_THROTTLE: Duration = Duration::from_millis(100);
/// After the shell exits, output is read until the pipes are idle this long (Pi's `EXIT_STDIO_GRACE_MS`).
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
/// Largest timeout, in seconds (Node's timer limit, kept for the same error text).
const MAX_TIMEOUT_SECS: f64 = 2_147_483.647;
/// How long a foreground command runs before it moves to the background (Node's bg-jobs `thresholdSec`).
const DEFAULT_GRACE: Duration = Duration::from_secs(30);
/// The result of a job whose run ended without one (it panicked).
const ENDED_WITHOUT_RESULT: &str = "Command ended without a result";

/// The `bash` tool: Pi's name, description and schema, plus an optional `background` flag.
///
/// The description names `ls`, `grep` and `find` because the Node fork offers no such tools: bash is the only way
/// for the model to list or search files, and the description is the one place where it is told so. A command still
/// running after the grace moves to the background as Node's bg-jobs does (see [`start`]).
#[derive(Debug, Clone, Copy)]
pub struct BashTool {
    /// How long a foreground command runs before it moves to the background.
    grace: Duration,
}

impl Default for BashTool {
    fn default() -> Self {
        Self { grace: DEFAULT_GRACE }
    }
}

impl BashTool {
    /// The tool with a foreground grace of `grace` (the tests use a short one).
    pub fn with_grace(grace: Duration) -> Self {
        Self { grace }
    }
}

#[derive(Deserialize)]
struct Args {
    command: String,
    #[serde(default)]
    timeout: Option<f64>,
    background: Option<bool>,
}

impl Tool for BashTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "bash".into(),
            description: format!(
                "Execute bash commands (ls, grep, find, etc.) in the current working directory. Returns stdout and \
                 stderr. Output is truncated to last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). If \
                 truncated, full output is saved to a temp file. Optionally provide a timeout in seconds. A command \
                 still running after {}s moves to the background: the call returns with a job id, and the result \
                 arrives later as a message. Set background: true to background it at once. pkill -f and pgrep -f \
                 match whole command lines, including the shell running your command and your other background jobs: \
                 prefer kill <PID> after pgrep -af, or a bracketed pattern; never kill and start the same process in one \
                 batch of parallel tool calls.",
                DEFAULT_MAX_BYTES / 1024,
                self.grace.as_secs()
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "timeout": {"type": "number", "description": "Timeout in seconds (optional, no default timeout)"},
                    "background": {
                        "type": "boolean",
                        "description": "Move the command to the background at once: the call returns a job id, and \
                                        the result arrives later as a message"
                    }
                },
                "required": ["command"]
            }),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let grace = self.grace;
        Box::pin(async move { Ok(start(args, grace, ctx).await) })
    }
}

/// Validates the arguments, then runs the command. It is waited for in the foreground until it ends, or until the
/// grace is over, or until the operator sends a message or presses Esc, and then it is a background job: the call returns the job's
/// notice (Node's bg-jobs), and the command's result is delivered as a message when it ends. Its output so far goes to
/// a log file, which the notice names.
async fn start(args: Value, grace: Duration, ctx: ToolContext) -> ToolOutcome {
    let args: Args = match serde_json::from_value(args) {
        Ok(a) => a,
        Err(e) => return ToolOutcome::Done(ToolOutput::error(format!("Invalid arguments: {e}"))),
    };
    // A call the operator interrupted, or an aborted run, does not start its command.
    if ctx.cancel.is_cancelled() {
        return ToolOutcome::Done(ToolOutput::error("Command aborted"));
    }
    if let Err(msg) = check_timeout(args.timeout) {
        return ToolOutcome::Done(ToolOutput::error(msg));
    }
    let grace = foreground_grace(&args, grace);
    let timeout = args.timeout;
    let started = Instant::now();
    let mut preempt = ctx.updates.preempt();
    let mut arrival = ctx.updates.input_arrives();
    let (mut job, completer) = Job::new(String::new());
    // The command outlives this call once it is a job; a call dropped before that (the turn is aborted) stops it, as
    // when the command ran in this call. Disarmed when the call returns the job.
    let stop_on_drop = job.cancel.clone().drop_guard();
    let (run_updates, mut partials) = ToolUpdates::channel();
    // What the job reports (its process id, its last output line); the job takes the receiving end when it is one.
    let (progress, lines) = mpsc::unbounded_channel();
    let cwd = ctx.cwd;
    let report = progress.clone();
    tokio::spawn(async move {
        let output = execute(&args, &cwd, &completer.cancel, &run_updates, report).await;
        completer.complete(output);
    });

    // The partial output of the foreground part goes to the call; `last` is what the log starts from.
    let mut last = String::new();
    // An operator message (a steer, a follow-up or a prompt) or Esc ends the foreground part at once: the command goes on
    // as a job, which the notice says was interrupted by the operator.
    let mut interrupted = false;
    if !grace.is_zero() {
        let deadline = sleep(grace);
        tokio::pin!(deadline);
        let mut cancel_sent = false;
        loop {
            tokio::select! {
                biased;
                result = &mut job.result => {
                    // The partial updates of the run come before its result: pass on those still queued.
                    while let Ok(partial) = partials.try_recv() {
                        ctx.updates.send(partial);
                    }
                    return ToolOutcome::Done(result.unwrap_or_else(|_| ToolOutput::error(ENDED_WITHOUT_RESULT)));
                }
                Some(partial) = partials.recv() => {
                    last = output_text(&partial);
                    ctx.updates.send(partial);
                }
                () = &mut deadline => break,
                () = preempt.requested() => { interrupted = true; break }
                () = arrival.requested() => { interrupted = true; break }
                () = ctx.cancel.cancelled(), if !cancel_sent => {
                    // Esc (the operator's interrupt) leaves the command running as a job. An abort of the run stops
                    // it; once it is a job, only `job cancel` does.
                    if ctx.updates.interrupted() {
                        interrupted = true;
                        break;
                    }
                    cancel_sent = true;
                    job.cancel.cancel();
                }
            }
        }
    }
    let log = open_log(&job.id, &last);
    let path = log.as_ref().map(|(path, _)| path.as_path());
    job.receipt = notice(&job.id, started.elapsed(), timeout, path, interrupted);
    // The job's last output line goes to the agent as it changes (`Job::progress`), whether or not a log was made.
    progress.send(JobProgress::LastLine(last_line(&last))).ok();
    job.progress = Some(lines);
    let file = log.map(|(path, file)| {
        job.logs.push(path);
        file
    });
    tokio::spawn(follow_log(partials, file, progress));
    stop_on_drop.disarm();
    ToolOutcome::Pending(job)
}

/// How long a call waits in the foreground: the tool's grace, cut to the timeout less a second (Node: a command with a
/// timeout moves to the background before it is killed), and not at all for `background: true`.
fn foreground_grace(args: &Args, grace: Duration) -> Duration {
    if args.background.unwrap_or(false) {
        return Duration::ZERO;
    }
    match args.timeout {
        Some(t) => grace.min(Duration::from_secs_f64((t - 1.0).max(0.0))),
        None => grace,
    }
}

/// The notice of a command that moved to the background (Node's `backgroundNotice`): its id, how long it ran in the
/// foreground, its deadline and log, and that its result arrives by itself, so it is not polled.
fn notice(id: &str, after: Duration, timeout: Option<f64>, log: Option<&Path>, interrupted: bool) -> String {
    let why = if interrupted {
        "Interrupted by the operator. "
    } else {
        ""
    };
    let deadline = timeout.map_or_else(String::new, |t| format!(" It is still killed after {t}s in total."));
    let log = log.map_or_else(String::new, |path| format!(" Output so far: {}.", path.display()));
    format!(
        "{why}Moved to background as job {id} after {}; it keeps running.{deadline}{log} Its result arrives as a message by \
         itself when it ends: do not poll (no sleep, tail or ps loops). Do other independent work, or end your reply.",
        fmt_elapsed(after)
    )
}

/// Node's `fmtElapsed`: `45s`, then `1m05s`.
fn fmt_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

/// The text of a tool output (its text blocks).
fn output_text(out: &ToolOutput) -> String {
    out.content.iter().filter_map(ContentBlock::as_text).collect()
}

/// Creates the log of background job `id` holding `so_far`: a private file in this process's `spidair-jobs` folder.
/// None when it cannot be made, and the notice then names no log.
fn open_log(id: &str, so_far: &str) -> Option<(PathBuf, File)> {
    let dir = std::env::temp_dir()
        .join("spidair-jobs")
        .join(std::process::id().to_string());
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{id}.log"));
    let mut file = platform::create_private(&path).ok()?;
    overwrite(&mut file, so_far).ok()?;
    Some((path, file))
}

/// Longest last line of a job that the progress event carries, in characters.
const LAST_LINE_MAX: usize = 200;

/// Writes each partial update over the log (a partial is the whole output so far) and sends its last line on when it
/// changed. A log that stops taking writes is no longer written; the lines still go on. Ends with the command.
async fn follow_log(
    mut partials: mpsc::UnboundedReceiver<ToolOutput>,
    mut file: Option<File>,
    progress: mpsc::UnboundedSender<JobProgress>,
) {
    let mut shown = String::new();
    while let Some(partial) = partials.recv().await {
        let text = output_text(&partial);
        if let Some(log) = file.as_mut()
            && overwrite(log, &text).is_err()
        {
            file = None;
        }
        let line = last_line(&text);
        if line != shown {
            progress.send(JobProgress::LastLine(line.clone())).ok();
            shown = line;
        }
    }
}

/// The last non-blank line of `text`, trimmed and cut to [`LAST_LINE_MAX`] characters (empty when there is none).
fn last_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim_end().chars().take(LAST_LINE_MAX).collect())
        .unwrap_or_default()
}

fn overwrite(file: &mut File, text: &str) -> std::io::Result<()> {
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(text.as_bytes())
}

fn check_timeout(timeout: Option<f64>) -> std::result::Result<(), String> {
    match timeout {
        Some(t) if !t.is_finite() || t <= 0.0 => Err("Invalid timeout: must be a finite number of seconds".into()),
        Some(t) if t > MAX_TIMEOUT_SECS => Err(format!("Invalid timeout: maximum is {MAX_TIMEOUT_SECS} seconds")),
        _ => Ok(()),
    }
}

/// Runs `args.command` in `cwd` and formats the result like Pi.
async fn execute(
    args: &Args,
    cwd: &Path,
    cancel: &CancelToken,
    updates: &ToolUpdates,
    progress: mpsc::UnboundedSender<JobProgress>,
) -> ToolOutput {
    if cancel.is_cancelled() {
        return ToolOutput::error("Command aborted");
    }
    let timeout = args.timeout.map(Duration::from_secs_f64);
    match run_command(&args.command, cwd, timeout, cancel, updates, progress).await {
        Ok((out, end)) => finish(&out, end, args.timeout.unwrap_or_default()),
        Err(why) => ToolOutput::error(why),
    }
}

/// Runs `command` in `cwd` until it ends, its time is up or it is cancelled: its output and how it ended, or why it could not
/// be started.
async fn run_command(
    command: &str,
    cwd: &Path,
    timeout: Option<Duration>,
    cancel: &CancelToken,
    updates: &ToolUpdates,
    progress: mpsc::UnboundedSender<JobProgress>,
) -> std::result::Result<(Output, End), String> {
    if !cwd.is_dir() {
        return Err(format!(
            "Working directory does not exist: {}\nCannot execute bash commands.",
            cwd.display()
        ));
    }
    let Some(shell) = platform::find_shell() else {
        return Err("No bash shell found. Install Git for Windows or add bash to PATH.".to_owned());
    };
    updates.send(ToolOutput::default());
    // The script is removed when this returns, after the command has ended (or been killed).
    let script = platform::Script::write(command).map_err(|e| format!("Could not write the command script: {e}"))?;
    let mut run = Run::new(updates, progress, purpose(command));
    let end = run
        .go(&shell, script.path(), cwd, timeout, cancel)
        .await
        .map_err(|e| format!("Could not start {}: {e}", shell.display()))?;
    run.out.finish();
    run.emit();
    Ok((run.out, end))
}

/// How a command the user typed ended (see [`run_user`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserRun {
    /// The merged output, or its tail when it is over the tool's limits.
    pub output: String,
    /// The shell's exit code; `None` when it has none (the command was stopped, or never started).
    pub exit_code: Option<i32>,
    /// The user stopped it.
    pub cancelled: bool,
    /// `output` is only the tail.
    pub truncated: bool,
    /// Where the whole output of a truncated run is.
    pub full_output_path: Option<String>,
    /// Why the whole output of a truncated run could not be saved.
    pub full_output_error: Option<String>,
}

/// Runs a command the user typed (`!command` in the prompt) in `cwd`, with the shell, the process group and the output limits
/// of the `bash` tool. It has no time limit and never moves to the background: `cancel` is what stops it, with everything it
/// started. `updates` gets the output so far as it grows. The guard and the approval gate are not asked: the command is the
/// user's own, as one typed into the Jobs tab's shell is.
///
/// # Errors
/// The command could not be started; the text says why.
pub async fn run_user(
    command: &str,
    cwd: &Path,
    cancel: &CancelToken,
    updates: &ToolUpdates,
) -> std::result::Result<UserRun, String> {
    // Nobody reads the reports of a job here.
    let (progress, _) = mpsc::unbounded_channel();
    let (out, end) = run_command(command, cwd, None, cancel, updates, progress).await?;
    let (_, details) = out.render(None);
    let text = |key: &str| Some(details.as_ref()?.get(key)?.as_str()?.to_owned());
    let output = truncate_tail(&out.retained(), Limits::default()).content;
    Ok(UserRun {
        output: output.trim_end_matches('\n').to_owned(),
        exit_code: match end {
            End::Exited(code) => code,
            End::TimedOut(_) | End::Aborted => None,
        },
        cancelled: end == End::Aborted,
        truncated: out.is_truncated(),
        full_output_path: text("fullOutputPath"),
        full_output_error: text("fullOutputError"),
    })
}

/// How the command ended.
#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    /// The shell exited (exit code, or `None` when it has none).
    Exited(Option<i32>),
    /// The timeout hit; when the shell had exited already: its code and after how many seconds.
    TimedOut(Option<(Option<i32>, f64)>),
    /// Cancelled.
    Aborted,
}

/// One running command: its output and update throttle.
struct Run<'a> {
    out: Output,
    updates: &'a ToolUpdates,
    /// The job's reports: the process id once it is started.
    progress: mpsc::UnboundedSender<JobProgress>,
    /// What the command means with a program it leaves running.
    purpose: Purpose,
    emit_at: Option<Instant>,
    last_emit: Option<Instant>,
}

/// Ends the process tree if the run is dropped before the command ended.
struct GroupGuard {
    /// The group to kill; `None` once the run ended on its own.
    pid: Option<u32>,
    /// The child's Job Object (Windows); a no-op on unix.
    tree: ProcessTree,
}

impl GroupGuard {
    /// Takes the child's tree right after the spawn, before any await, and holds it until the run ends.
    fn new(pid: Option<u32>) -> Self {
        if let Some(pid) = pid {
            platform::group_started(pid);
        }
        Self {
            pid,
            tree: ProcessTree::assign(pid),
        }
    }

    /// Ends the command and everything it started (time limit or cancel).
    fn kill(&mut self) {
        if let Some(pid) = self.pid.take() {
            platform::kill_group(pid, &self.tree);
        }
    }

    /// The command ended on its own: nothing is killed here, so what it left behind keeps running, at least until the engine
    /// ends.
    fn release(&mut self, purpose: Purpose) {
        if let Some(pid) = self.pid.take() {
            let tree = std::mem::replace(&mut self.tree, ProcessTree::assign(None));
            platform::group_ended(pid, tree, purpose);
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            platform::kill_group(pid, &self.tree);
        }
    }
}

impl<'a> Run<'a> {
    fn new(updates: &'a ToolUpdates, progress: mpsc::UnboundedSender<JobProgress>, purpose: Purpose) -> Self {
        Self {
            out: Output::default(),
            updates,
            progress,
            purpose,
            emit_at: None,
            last_emit: None,
        }
    }

    /// Spawns the command and collects its merged output until it ends (Pi's `waitForChildProcess`). After a time limit or a
    /// cancel, what is left in the pipes is read for [`EXIT_STDIO_GRACE`] at most: a process that left the group (`setsid`)
    /// survives the kill, and its output would hold the call for as long as it writes.
    async fn go(
        &mut self,
        shell: &Path,
        script: &Path,
        cwd: &Path,
        timeout: Option<Duration>,
        cancel: &CancelToken,
    ) -> std::io::Result<End> {
        let mut child = platform::shell_command(shell, script, cwd).spawn()?;
        if let Some(pid) = child.id() {
            self.progress.send(JobProgress::Pid(pid)).ok();
        }
        let mut guard = GroupGuard::new(child.id());
        let (tx, mut rx) = mpsc::channel(16);
        let pumps = [
            child.stdout.take().map(|r| tokio::spawn(pump(r, tx.clone()))),
            child.stderr.take().map(|r| tokio::spawn(pump(r, tx.clone()))),
        ];
        drop(tx);
        let started = Instant::now();
        let deadline = timeout.map(|t| started + t);
        let (mut exit, mut killed, mut idle, mut pipes_open) = (None, None, None, true);
        loop {
            tokio::select! {
                biased;
                chunk = rx.recv(), if pipes_open => match chunk {
                    Some(chunk) => {
                        self.append(&chunk);
                        if exit.is_some() && killed.is_none() {
                            idle = Some(Instant::now() + EXIT_STDIO_GRACE);
                        }
                    }
                    None if exit.is_some() => break,
                    None => pipes_open = false,
                },
                status = child.wait(), if exit.is_none() => {
                    exit = Some((status.ok().and_then(platform::exit_code), started.elapsed()));
                    if !pipes_open {
                        break;
                    }
                    idle = Some(Instant::now() + EXIT_STDIO_GRACE);
                }
                () = sleep_until(idle.unwrap_or(started)), if idle.is_some() => break,
                () = sleep_until(deadline.unwrap_or(started)), if deadline.is_some() && killed.is_none() => {
                    let shell_exit = exit.map(|(code, after): (_, Duration)| {
                        (code, (after.as_secs_f64() * 10.0).round() / 10.0)
                    });
                    killed = Some(End::TimedOut(shell_exit));
                    guard.kill();
                    idle = exit.map(|_| Instant::now() + EXIT_STDIO_GRACE);
                }
                () = cancel.cancelled(), if killed.is_none() => {
                    killed = Some(End::Aborted);
                    guard.kill();
                    idle = exit.map(|_| Instant::now() + EXIT_STDIO_GRACE);
                }
                () = sleep_until(self.emit_at.unwrap_or(started)), if self.emit_at.is_some() => self.emit(),
            }
        }
        guard.release(self.purpose);
        for pump in pumps.into_iter().flatten() {
            pump.abort();
        }
        Ok(killed.unwrap_or(End::Exited(exit.and_then(|(code, _)| code))))
    }

    fn append(&mut self, chunk: &[u8]) {
        self.out.append(chunk);
        if self.emit_at.is_none() {
            let now = Instant::now();
            self.emit_at = Some(self.last_emit.map_or(now, |t| (t + UPDATE_THROTTLE).max(now)));
        }
    }

    /// Sends the pending partial output (Pi: the tail without the notice, truncation and file in details).
    fn emit(&mut self) {
        if self.emit_at.take().is_none() {
            return;
        }
        self.last_emit = Some(Instant::now());
        let (text, details) = self.out.render(None);
        self.updates.send(ToolOutput {
            content: vec![ContentBlock::text(text)],
            details,
            is_error: false,
        });
    }
}

async fn pump(mut reader: impl AsyncRead + Unpin, tx: mpsc::Sender<Vec<u8>>) {
    let mut buf = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = reader.read(&mut buf).await {
        if tx.send(buf[..n].to_vec()).await.is_err() {
            break;
        }
    }
}

/// Shown for a non-zero exit with no output; the reason is often a redirect such as `2>/dev/null`.
const NO_OUTPUT_FAILED: &str = "(no output; stderr may have been redirected, e.g. 2>/dev/null)";

/// The tool result for a finished run, with the shell's exit code in its details (`exitCode`) when it exited.
fn finish(out: &Output, end: End, timeout: f64) -> ToolOutput {
    let code = match end {
        End::Exited(code) | End::TimedOut(Some((code, _))) => code,
        End::TimedOut(None) | End::Aborted => None,
    };
    let mut result = finish_output(out, end, timeout);
    if let Some(code) = code {
        let mut details = result.details.take().unwrap_or_else(|| json!({}));
        if let Some(map) = details.as_object_mut() {
            map.insert("exitCode".into(), json!(code));
        }
        result.details = Some(details);
    }
    result
}

/// The output and status of a finished run (see [`finish`]).
fn finish_output(out: &Output, end: End, timeout: f64) -> ToolOutput {
    let with_status = |status: String| {
        let (text, _) = out.render(Some(""));
        ToolOutput::error(if text.is_empty() {
            status
        } else {
            format!("{text}\n\n{status}")
        })
    };
    match end {
        End::Aborted => with_status("Command aborted".into()),
        End::TimedOut(shell_exit) => {
            let status = format!("Command timed out after {timeout} seconds");
            with_status(match shell_exit {
                None => status,
                Some((code, after)) => format!(
                    "{status}. The shell exited with code {} after {after} seconds, but background processes it \
                     started kept writing output until the timeout.",
                    code.map_or_else(|| "none".into(), |c| c.to_string())
                ),
            })
        }
        End::Exited(None) => with_status("Command terminated without an exit code".into()),
        End::Exited(Some(code)) => {
            let (text, details) = out.render(Some(""));
            let mut result = if code == 0 {
                ToolOutput::text(if text.is_empty() { "(no output)".into() } else { text })
            } else {
                // The output stays the result; the status is one line. Empty output on failure: say why there may be
                // nothing to read (stderr redirected). The code is the last command's, as the shell reports it.
                let text = text.trim_end_matches('\n');
                let text = if text.is_empty() { NO_OUTPUT_FAILED } else { text };
                ToolOutput::error(format!("{text}\n{}", exit_status_line(code)))
            };
            result.details = details;
            result
        }
    }
}

/// The status line of a finished command that exited non-zero: `exit 1 (last command)`.
fn exit_status_line(code: i32) -> String {
    format!("exit {code} (last command)")
}

/// Where the full output goes once it is too long to show.
#[derive(Debug, Default)]
enum FullOutput {
    /// Not needed yet.
    #[default]
    None,
    /// Saved at `path`; `file` is open while output arrives.
    Saved { path: PathBuf, file: Option<File> },
    /// Could not be saved.
    Failed(String),
}

/// Merged output with bounded memory (Pi's `OutputAccumulator`): a rolling tail for display, and the full bytes in
/// memory until the limits are crossed, then in a temp file.
#[derive(Debug, Default)]
struct Output {
    head: Vec<u8>,
    tail: Vec<u8>,
    total_bytes: usize,
    completed_lines: usize,
    line_bytes: usize,
    file: FullOutput,
    /// No more output comes.
    ended: bool,
}

impl Output {
    fn append(&mut self, data: &[u8]) {
        self.total_bytes += data.len();
        match data.iter().rposition(|&b| b == b'\n') {
            Some(last) => {
                self.completed_lines += data.split(|&b| b == b'\n').count() - 1;
                self.line_bytes = data.len() - last - 1;
            }
            None => self.line_bytes += data.len(),
        }
        self.tail.extend_from_slice(data);
        if self.tail.len() > 8 * DEFAULT_MAX_BYTES {
            self.trim_tail();
        }
        match &mut self.file {
            FullOutput::None => {
                self.head.extend_from_slice(data);
                if self.is_truncated() {
                    self.open_file();
                }
            }
            FullOutput::Saved { file: Some(f), .. } => {
                if let Err(e) = f.write_all(data) {
                    self.fail_file(&e);
                }
            }
            _ => {}
        }
    }

    /// Keeps the last `2 * max bytes` of the tail. The cut may fall inside a character: at most the last `max bytes` are shown,
    /// so the character never is.
    fn trim_tail(&mut self) {
        self.tail.drain(..self.tail.len() - 2 * DEFAULT_MAX_BYTES);
    }

    fn total_lines(&self) -> usize {
        self.completed_lines + usize::from(self.line_bytes > 0)
    }

    fn is_truncated(&self) -> bool {
        self.total_bytes > DEFAULT_MAX_BYTES || self.total_lines() > DEFAULT_MAX_LINES
    }

    fn open_file(&mut self) {
        let id = spidair_types::ids::new_uuid_v4().replace('-', "");
        let path = std::env::temp_dir().join(format!("spidair-bash-{}.log", &id[..16]));
        let file = platform::create_private(&path).and_then(|mut f| f.write_all(&self.head).map(|()| f));
        self.head = Vec::new();
        self.file = match file {
            Ok(f) => FullOutput::Saved { path, file: Some(f) },
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                FullOutput::Failed(e.to_string())
            }
        };
    }

    fn fail_file(&mut self, e: &std::io::Error) {
        if let FullOutput::Saved { path, .. } = &self.file {
            let _ = std::fs::remove_file(path);
        }
        self.file = FullOutput::Failed(e.to_string());
    }

    /// The output is complete. Closes the temp file; a failed flush marks the full output as not saved.
    fn finish(&mut self) {
        self.ended = true;
        if let FullOutput::Saved { file, .. } = &mut self.file
            && let Some(Err(e)) = file.take().map(|f| f.sync_all())
        {
            self.fail_file(&e);
        }
    }

    /// The retained tail as text. After a trim its first line counts as cut and is left out, unless that leaves nothing.
    fn retained(&self) -> String {
        let text = if self.ended {
            output::decode(&self.tail)
        } else {
            output::decode_so_far(&self.tail)
        };
        if self.total_bytes > self.tail.len()
            && let Some((_, rest)) = text.split_once('\n')
            && !rest.trim().is_empty()
        {
            return rest.to_owned();
        }
        text
    }

    /// The text to show and the UI details. With `empty` (final result), an empty text becomes `empty` and a
    /// truncated text gets Pi's notice; without (partial update), the plain tail.
    fn render(&self, empty: Option<&str>) -> (String, Option<Value>) {
        let mut tr = truncate_tail(&self.retained(), Limits::default());
        let mut text = match empty {
            Some(e) if tr.content.is_empty() => e.to_string(),
            _ => tr.content.clone(),
        };
        if !self.is_truncated() {
            return (text, None);
        }
        // Pi's snapshot: the totals of the whole output, not of the retained tail.
        let by = tr.truncated_by.unwrap_or(if self.total_bytes > DEFAULT_MAX_BYTES {
            TruncatedBy::Bytes
        } else {
            TruncatedBy::Lines
        });
        (tr.truncated, tr.truncated_by) = (true, Some(by));
        (tr.total_lines, tr.total_bytes) = (self.total_lines(), self.total_bytes);
        let mut details = json!({ "truncation": tr });
        let full = match &self.file {
            FullOutput::Saved { path, .. } => {
                details["fullOutputPath"] = json!(path);
                format!("Full output: {}", path.display())
            }
            FullOutput::Failed(e) => {
                details["fullOutputError"] = json!(e);
                format!("Could not save the full output: {e}")
            }
            FullOutput::None => String::new(),
        };
        if empty.is_some() {
            let total = self.total_lines();
            let start = total + 1 - tr.output_lines.min(total);
            let notice = if tr.last_line_partial {
                format!(
                    "\n\n[Showing last {} of line {start} (line is {}). {full}]",
                    format_size(tr.output_bytes),
                    format_size(self.line_bytes)
                )
            } else if by == TruncatedBy::Lines {
                format!("\n\n[Showing lines {start}-{total} of {total}. {full}]")
            } else {
                format!(
                    "\n\n[Showing lines {start}-{total} of {total} ({} limit). {full}]",
                    format_size(DEFAULT_MAX_BYTES)
                )
            };
            text.push_str(&notice);
        }
        (text, Some(details))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_goes_to_the_background_a_second_before_its_timeout() {
        let grace = |timeout, background| {
            let args = Args {
                command: String::new(),
                timeout,
                background,
            };
            foreground_grace(&args, Duration::from_secs(30)).as_secs_f64()
        };
        assert!((grace(Some(20.0), None) - 19.0).abs() < 1e-9);
        assert!(
            (grace(Some(600.0), None) - 30.0).abs() < 1e-9,
            "the tool's grace is the longest"
        );
        assert!(grace(Some(0.5), None).abs() < 1e-9);
        assert!(grace(None, Some(true)).abs() < 1e-9);
    }

    /// Output that is no text at all (`head -c 420000 /dev/zero | tr '\\0' '\\200'`): its end was thrown away while a place to cut was
    /// looked for, and the result showed nothing.
    #[test]
    fn a_huge_output_of_bytes_that_start_no_character_still_shows_its_end() {
        let mut out = Output::default();
        out.append(&vec![0x80; 420_000]);
        let (text, details) = out.render(Some("(no output)"));
        // `U+FFFD`, or what the bytes are in the code page of a Windows.
        assert!(
            text.starts_with(|c: char| !c.is_ascii()),
            "{}",
            &text.chars().take(80).collect::<String>()
        );
        assert_eq!(details.unwrap()["truncation"]["totalBytes"], 420_000);
        if let FullOutput::Saved { path, .. } = &out.file {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// A read ends anywhere, also inside a character: the output so far shows the character once it is whole. What is left at
    /// the end is shown as it is.
    #[test]
    fn a_character_split_between_two_reads_is_shown_once_it_is_whole() {
        let mut out = Output::default();
        let shown = |out: &Output| out.render(None).0;
        out.append("10 €".as_bytes().split_last().unwrap().1);
        assert_eq!(shown(&out), "10 ");
        out.append(b"\xac\xe2");
        assert_eq!(shown(&out), "10 €");
        out.finish();
        assert_ne!(shown(&out), "10 €", "the lone byte at the end is not hidden");
    }

    #[test]
    fn a_minute_is_written_as_minutes() {
        let text = |secs| fmt_elapsed(Duration::from_secs(secs));
        assert_eq!([text(59), text(60), text(65)], ["59s", "1m00s", "1m05s"]);
    }

    /// An output whose full text goes to `sink`, saved as the file `path`, after 60,000 bytes came in.
    #[cfg(target_os = "linux")]
    fn output_saved_to(sink: &str, path: &Path) -> Output {
        std::fs::write(path, "what was saved so far").unwrap();
        let mut out = Output {
            file: FullOutput::Saved {
                path: path.to_path_buf(),
                file: Some(File::options().write(true).open(sink).unwrap()),
            },
            ..Output::default()
        };
        out.append("x".repeat(60_000).as_bytes());
        out
    }

    /// The result must not name a file that holds a part of the output only.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_said_and_the_partial_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("full.log");
        let (text, details) = output_saved_to("/dev/full", &path).render(Some(""));
        assert!(
            text.ends_with("Could not save the full output: No space left on device (os error 28)]"),
            "{}",
            &text[text.len() - 120..]
        );
        assert!(details.unwrap().get("fullOutputPath").is_none());
        assert!(!path.exists());
    }

    /// Some file systems report a full disk only when the file is synced.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_cannot_be_synced_is_not_named_as_the_full_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("full.log");
        // `/dev/null` takes the bytes and refuses the sync.
        let mut out = output_saved_to("/dev/null", &path);
        out.finish();
        let (text, _) = out.render(Some(""));
        assert!(
            text.contains("Could not save the full output: "),
            "{}",
            &text[text.len() - 120..]
        );
        assert!(!path.exists());
    }
}
