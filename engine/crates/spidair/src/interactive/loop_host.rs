//! `/loop`: omp's loop mode in the host. A run that yields is submitted again — the same prompt, or the operator's —
//! until a bound is spent, a `--while` / `--until` command says stop, the work stops moving, or the operator does.
//!
//! The grammar is `[count|duration] [--while|--until '<cmd>'] [prompt]`, plus the two arguments the host owns (`/loop
//! off`, `/loop resume`). What an operator types, what a bound is worth, and whether a round continues are all decided
//! in `spidair_loop`: [`parse`](fn@spidair_loop::parse), [`Engine::decide_after_yield`], [`Condition`]'s verdict, the stall rule. This file is
//! the I/O those decisions need and the wording the operator sees:
//!
//! - submitting the next round (through [`Controls::prepare`] and `Agent::start`, exactly like a typed prompt, so the
//!   skill, brief and checkpoint preparation of a prompt applies to every round);
//! - running the condition command ([`run_condition`]: a shell in this directory, killed after the timeout);
//! - the footer segment ([`Loop::status`], sent as `UiRequest::SetStatus` under the key [`LOOP_STATUS`]);
//! - the notices ([`Loop::command`], [`Loop::after_yield`], [`Loop::pause`], [`Loop::stand_aside`] all return theirs).
//!
//! # State
//!
//! One [`Loop`] per session, in `Controls::looping`:
//!
//! - `active`: loop mode is on (omp's `loopModeEnabled`);
//! - `paused`: esc, or away, is holding the loop; the state stands and nothing is submitted;
//! - `prompt`: what each round submits — the inline prompt, [`LOOP_PROMPT`], or the last prompt the operator typed
//!   while the loop ran (omp's `setLoopPrompt`);
//! - `engine`: the bound and the round count of this loop (one engine per loop, so a pause keeps the count);
//! - `condition`: the `--until` / `--while` command, run at each yield;
//! - `mode` and `timeout_ms`: `loop.mode` (prompt, or compact first) and `loop.conditionTimeoutMs` of settings.json,
//!   read once at startup by [`Loop::new`];
//! - `generation`: bumped on every state change. A continuation decided for an older state does nothing (omp's
//!   `loopPrompt !== o`): the condition command and a compaction take time, and the operator may turn the loop off in
//!   the middle of either;
//! - `stood_aside`: the loop already paused for away, so it says so once and not at every yield.
//!
//! The order a yield is decided in is `spidair_loop`'s: aborted, paused, the condition, the caller's own stop rule (the
//! host has none), the bound, the stall rule, then continue.
//!
//! # away
//!
//! Away mode's rules win while it is on: a loop that would continue stands aside instead (paused, with a notice that
//! says so) and submits nothing. The host does not read the extension's state; away's own footer line
//! ([`AWAY_STATUS`]) is the signal, recorded by `ext_screen` as the extensions set it.
//!
//! # Not wired
//!
//! `-p` (print) and rpc mode have no `/loop`: the command is an interactive one (the TUI's command table sends
//! `AppCommand::Loop`), and neither mode has a footer to show the loop's state on, an esc key to pause it with, or an
//! operator to answer the questions [`LOOP_PROMPT`] tells the agent to ask. Only the interactive mode builds a
//! `Controls`, so there is nothing else to guard.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use spidair_loop::condition::evaluate;
use spidair_loop::{
    Condition, ConditionRun, Decision, Engine, Facts, LOOP_PROMPT, LoopArgs, Mode, Settings, Verdict, parse,
};
use spidair_todo::TodoState;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::{Message, StopReason, UserMessage};

use super::{Controls, cache_idle};

/// The footer key of the `/loop` segment (`UiRequest::SetStatus`).
const LOOP_STATUS: &str = "loop";

/// The footer key the away extension sets its own line under: a non-empty line there means away mode is on.
use spidair_loop::AWAY_STATUS;

/// The footer segment while the loop runs, before the bound and the condition: `↻ loop on`, `↻ loop 3/10`.
const RUNNING: &str = "↻ loop";

/// The footer segment while the loop is held (esc, or away): the state stands as it is.
const HELD: &str = "↻ loop paused";

/// Why no bound and no condition is shown: the loop just keeps going.
const FOOTER_NONE: &str = "on";

/// The notice of `/loop off`, and of a second `/loop` while the loop runs (omp: `/loop` again turns it off).
const DISABLED: &str = "Loop mode disabled.";

/// `/loop off` when the loop is not on.
const NOT_ON: &str = "Loop mode is not on.";

/// `/loop resume` when the loop is not on.
const NOT_ON_RESUME: &str = "Loop mode is not on; /loop starts it.";

/// `/loop resume` when the loop is on and running.
const NOT_PAUSED: &str = "The loop is not paused.";

/// `/loop resume` when the loop was paused.
const RESUMED: &str = "Loop resumed.";

/// esc paused the loop: how to get it back, and how to end it.
const PAUSED: &str = "Loop paused: esc suspends the ongoing loop. /loop resume continues it, /loop turns it off.";

/// Another conversation takes the place of the one the loop works on. Short enough for one line of a 60-column screen.
const SESSION_LEFT: &str = "Loop paused: chat changed. /loop resume continues it.";

/// away paused the loop: away's instructions outrank the loop's.
const AWAY_PAUSED: &str =
    "Loop paused: away mode is on, and away's rules win while it is. /loop resume once it is off.";

/// The run itself failed: repeating a broken run would only fail again.
const FAILED: &str = "The run failed. Loop mode disabled.";

/// The longest prompt the enable notice quotes.
const PROMPT_QUOTE_CHARS: usize = 80;

/// The most of the last message the progress fingerprint keeps.
const FINGERPRINT_CHARS: usize = 200;

/// What the driver does with a decision: submit the text, compact first and then submit it, or nothing at all.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    /// Submit this text as a run start.
    Submit(String),
    /// Compact the conversation (`loop.mode = compact`), then submit this text.
    CompactThenSubmit(String),
    /// The run ends here: wait for something outside to wake the agent.
    Nothing,
}

/// The `/loop` state of one session; the module docs say what each field means.
struct State {
    active: bool,
    paused: bool,
    prompt: Option<String>,
    engine: Engine,
    condition: Option<Condition>,
    mode: Mode,
    timeout_ms: u64,
    generation: u64,
    stood_aside: bool,
}

/// One session's loop: the state plus the decisions (`spidair_loop`) and the wording the operator sees.
pub(super) struct Loop(State);

impl Loop {
    /// The loop will send another round: it is on and not paused. A paused one waits for the operator.
    pub(super) fn going(&self) -> bool {
        self.0.active && !self.0.paused
    }

    /// A loop that is off, over the `loop` block of settings.json (`{"mode": "compact", "conditionTimeoutMs": 5000}`,
    /// read by [`spidair_loop::Settings::from_json`]; a missing or malformed field keeps the engine's default).
    pub(super) fn new(settings: &serde_json::Value) -> Self {
        let settings = Settings::from_json(settings);
        Self(State {
            active: false,
            paused: false,
            prompt: None,
            engine: Engine::new(None),
            condition: None,
            mode: settings.mode,
            timeout_ms: settings.condition_timeout_ms,
            generation: 0,
            stood_aside: false,
        })
    }

    /// The footer segment: `↻ loop on`, `↻ loop 3/10`, `↻ loop 4m left`, `↻ loop until cargo test`, `↻ loop 3/10 ·
    /// until cargo test`, `↻ loop paused`; `None` while the loop is off.
    fn status(&self, now_ms: f64) -> Option<String> {
        if !self.0.active {
            return None;
        }
        if self.0.paused {
            return Some(HELD.to_owned());
        }
        let parts: Vec<String> = self
            .0
            .engine
            .label(now_ms)
            .into_iter()
            .chain(self.0.condition.as_ref().map(Condition::label))
            .collect();
        if parts.is_empty() {
            return Some(format!("{RUNNING} {FOOTER_NONE}"));
        }
        Some(format!("{RUNNING} {}", parts.join(" · ")))
    }

    /// `/loop …`: enable (and submit at once), turn off, resume, or the parser's own error.
    fn command(&mut self, args: &str, now_ms: f64) -> (Option<String>, Action) {
        let args = args.trim();
        if args == "off" {
            return if self.0.active {
                self.disable();
                (Some(DISABLED.to_owned()), Action::Nothing)
            } else {
                (Some(NOT_ON.to_owned()), Action::Nothing)
            };
        }
        if args == "resume" {
            return self.resume();
        }
        // A second `/loop` while the loop runs turns it off (omp: `/loop` again disables).
        if self.0.active {
            self.disable();
            return (Some(DISABLED.to_owned()), Action::Nothing);
        }
        match parse(args) {
            Err(message) => (Some(message), Action::Nothing),
            Ok(parsed) => {
                self.enable(&parsed, now_ms);
                let notice = enabled_notice(&parsed);
                (Some(notice), Action::Submit(self.prompt()))
            }
        }
    }

    /// `/loop resume`: a paused loop picks up where it stood, and submits the loop prompt again.
    fn resume(&mut self) -> (Option<String>, Action) {
        if !self.0.active {
            return (Some(NOT_ON_RESUME.to_owned()), Action::Nothing);
        }
        if !self.0.paused {
            return (Some(NOT_PAUSED.to_owned()), Action::Nothing);
        }
        self.0.paused = false;
        self.0.stood_aside = false;
        self.0.generation += 1;
        let prompt = self.prompt();
        (Some(RESUMED.to_owned()), Action::Submit(prompt))
    }

    /// A loop is on from here: the parsed bound (started at `now_ms`), the condition, and the prompt every round
    /// submits.
    fn enable(&mut self, args: &LoopArgs, now_ms: f64) {
        self.0.active = true;
        self.0.paused = false;
        self.0.stood_aside = false;
        self.0.prompt = Some(args.prompt.clone().unwrap_or_else(|| LOOP_PROMPT.to_owned()));
        // `/loop N` is N rounds in all: the first, submitted now, takes one. omp counts only the re-submissions, so its
        // `/loop 2` runs three times while its notice says "Limited to 2 iterations"; here the notice is the truth, and
        // the footer reads `1/2` during the first round instead of `0/2`.
        self.0.engine = Engine::new(args.limit.map(|limit| {
            let mut bound = limit.start(now_ms);
            bound.take_round(now_ms);
            bound
        }));
        self.0.condition.clone_from(&args.condition);
        self.0.generation += 1;
    }

    /// Loop mode is off, and its state with it: the next `/loop` starts from a fresh bound, condition and prompt.
    fn disable(&mut self) {
        self.0.active = false;
        self.0.paused = false;
        self.0.prompt = None;
        self.0.engine = Engine::new(None);
        self.0.condition = None;
        self.0.stood_aside = false;
        self.0.generation += 1;
    }

    /// What a round submits: the loop prompt, which is the last prompt the operator typed while the loop ran when there
    /// was one.
    fn prompt(&self) -> String {
        self.0.prompt.clone().unwrap_or_else(|| LOOP_PROMPT.to_owned())
    }

    /// One yield: `spidair_loop` decides whether another round runs, and the host gets the notice and the action.
    /// `condition` is this round's verdict, `fingerprint` its progress signal.
    fn after_yield(
        &mut self,
        aborted: bool,
        condition: Option<Verdict>,
        fingerprint: &str,
        now_ms: f64,
    ) -> (Option<String>, Action) {
        if !self.0.active || self.0.paused {
            return (None, Action::Nothing);
        }
        let facts = Facts {
            aborted,
            paused: false,
            // The host has no stop rule of its own: the todo list is the stall rule's input, not a plan.
            plan: None,
            condition,
            fingerprint,
            next: self.prompt(),
        };
        match self.0.engine.decide_after_yield(facts, now_ms) {
            Decision::Continue(text) => {
                self.0.generation += 1;
                let action = match self.0.mode {
                    Mode::Prompt => Action::Submit(text),
                    Mode::Compact => Action::CompactThenSubmit(text),
                };
                (None, action)
            }
            Decision::Wait(_) => (None, Action::Nothing),
            Decision::Stop(stop) => {
                self.disable();
                (Some(stop.text), Action::Nothing)
            }
        }
    }

    /// esc (any abort) suspends a running loop; the notice comes back once, and nothing comes back when there was no
    /// loop to pause.
    fn pause(&mut self, why: &str) -> Option<String> {
        if !self.0.active || self.0.paused {
            return None;
        }
        self.0.paused = true;
        self.0.generation += 1;
        Some(why.to_owned())
    }

    /// A prompt the operator typed while a loop runs becomes the loop prompt (omp's `setLoopPrompt`), silently.
    fn typed_prompt(&mut self, text: &str) {
        if !self.0.active || self.0.paused {
            return;
        }
        self.0.prompt = Some(text.to_owned());
        self.0.generation += 1;
    }

    /// away mode is on: the loop stands aside (once), and away's rules rule.
    fn stand_aside(&mut self) -> Option<String> {
        if !self.0.active || self.0.stood_aside {
            return None;
        }
        self.0.stood_aside = true;
        self.0.paused = true;
        self.0.generation += 1;
        Some(AWAY_PAUSED.to_owned())
    }
}

/// What one yield reads of the loop before it runs the condition command: a loop that is off or paused does nothing,
/// and `generation` says whether the state is still the one the yield saw.
struct Round {
    condition: Option<Condition>,
    timeout_ms: u64,
    generation: u64,
}

/// `/loop …` from the app: enable (and submit at once), disable, resume, or show the parser's error.
pub(super) async fn command(controls: &Controls, args: &str) {
    let now = now_ms();
    let (notice, action, generation) = {
        let mut looping = lock_loop(controls);
        let (notice, action) = looping.command(args, now);
        (notice, action, looping.0.generation)
    };
    show(controls, notice, now);
    // The loop's first message can be the session's first request, or come after a long idle time: the cost is asked as for a
    // typed prompt. Its later rounds follow a request of its own.
    if let Action::Submit(text) = &action
        && controls.agent.is_idle()
        && !cache_idle::before_prompt(controls, None).await
    {
        controls.ui.send(UiRequest::ReturnPrompt(text.clone())).ok();
        return pause(controls);
    }
    act(controls, action, generation).await;
}

/// Whether a loop is on at all. The relay asks before it hands a run's end over: cloning the run's messages for a
/// driver that is not looping would cost every run of the session.
pub(super) fn running(controls: &Controls) -> bool {
    lock_loop(controls).0.active
}

/// The run ended: the loop's next round. Runs the condition command off the UI thread and compacts first when
/// `loop.mode = compact`. Called in a task of its own (it settles for compaction), never on the relay task.
pub(super) async fn after_run(controls: &Controls, messages: &[Message], todo: Option<&TodoState>) {
    let Some(round) = round(controls) else {
        return;
    };
    // away's rules win while away is on: the loop stands aside instead of submitting.
    if controls.away_on() {
        let now = now_ms();
        let notice = lock_loop(controls).stand_aside();
        return show(controls, notice, now);
    }
    // A run that failed says so and ends the loop: repeating a broken run would only fail again. An aborted run is
    // `spidair_loop`'s own stop (its wording says so), handed over with the other facts.
    let stop_reason = last_stop_reason(messages);
    if stop_reason == Some(StopReason::Error) {
        let now = now_ms();
        lock_loop(controls).disable();
        return show(controls, Some(FAILED.to_owned()), now);
    }
    let verdict = match &round.condition {
        Some(condition) => {
            let run = run_condition(&controls.cwd(), condition, round.timeout_ms).await;
            Some(evaluate(condition, &run, round.timeout_ms))
        }
        None => None,
    };
    let fingerprint = fingerprint(todo, messages);
    let now = now_ms();
    let aborted = stop_reason == Some(StopReason::Aborted);
    let (notice, action, generation) = {
        let mut looping = lock_loop(controls);
        if looping.0.generation != round.generation {
            // The loop changed while the condition ran (`/loop off`, esc, a typed prompt): this round is stale.
            return;
        }
        let (notice, action) = looping.after_yield(aborted, verdict, &fingerprint, now);
        (notice, action, looping.0.generation)
    };
    show(controls, notice, now);
    act(controls, action, generation).await;
}

/// esc (any abort) while a loop runs pauses it.
pub(super) fn pause(controls: &Controls) {
    let now = now_ms();
    let notice = lock_loop(controls).pause(PAUSED);
    show(controls, notice, now);
}

/// The conversation is about to be replaced by another one (`/new`, `/resume`, `/fork`, `/clone`, `/tree`, `/revert`): the
/// loop is paused before that, or its next round would be sent there.
pub(super) fn leave_session(controls: &Controls) {
    let now = now_ms();
    let notice = lock_loop(controls).pause(SESSION_LEFT);
    show(controls, notice, now);
}

/// A prompt the operator typed while a loop runs becomes the loop prompt (omp's `setLoopPrompt`). No notice: the
/// prompt they typed is on the screen already.
pub(super) fn typed_prompt(controls: &Controls, text: &str) {
    lock_loop(controls).typed_prompt(text);
}

impl Controls {
    /// Whether away mode is on. The extension's own state is private to it, so the line it puts on the board is the
    /// signal the host has: a `spidair-away` entry with text in it.
    fn away_on(&self) -> bool {
        let statuses = self.ext.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        statuses
            .get(AWAY_STATUS)
            .is_some_and(|text| text.as_ref().is_some_and(|text| !text.trim().is_empty()))
    }
}

/// What a yield reads of the loop, or `None` when it is off or held: then nothing is submitted and the condition
/// command does not even run.
fn round(controls: &Controls) -> Option<Round> {
    let looping = lock_loop(controls);
    let state = &looping.0;
    (state.active && !state.paused).then(|| Round {
        condition: state.condition.clone(),
        timeout_ms: state.timeout_ms,
        generation: state.generation,
    })
}

/// Submits what a decision asked for. `generation` is the state the decision was made for: a compaction takes time, and
/// a loop turned off or paused meanwhile must not submit anything (omp's `loopPrompt !== o`). A prompt typed during the
/// compaction has its own run then (see `Agent::compact`).
async fn act(controls: &Controls, action: Action, generation: u64) {
    match action {
        Action::Nothing => {}
        Action::Submit(text) => submit(controls, &text, generation),
        Action::CompactThenSubmit(text) => {
            // A run that started while the condition ran (a job's result) goes on: the compaction would abort it, and its own
            // end makes the next round.
            if !controls.agent.is_idle() {
                return;
            }
            controls.compact().await;
            submit(controls, &text, generation);
        }
    }
}

/// Starts a run with `text`, the way a typed prompt does: the prompt preparation first (skills, brief, checkpoint),
/// then the agent's start, which queues the message behind a run that is still active instead of waiting for it. Nothing
/// is prepared or started for a loop that is no longer at `generation`.
fn submit(controls: &Controls, text: &str, generation: u64) {
    if lock(&controls.looping).0.generation != generation {
        return;
    }
    let text = controls.prepare(text);
    // The hooks may take a while, so they are asked before the loop's lock is held.
    if controls.agent.check_prompt(&text).is_err() {
        return;
    }
    start_if_current(&controls.looping, generation, || {
        controls.agent.start_checked(UserMessage::new(text), |_| {});
    });
}

/// Calls `start` when the loop is still at `generation`. The check and the start share the loop's lock: whoever pauses the
/// loop before it ends the run in progress and opens another session ([`leave_session`]) finds the round either started,
/// and ends it, or never sees it.
fn start_if_current(looping: &Mutex<Loop>, generation: u64, start: impl FnOnce()) {
    let looping = lock(looping);
    if looping.0.generation == generation {
        start();
    }
}

/// Shows what a change did: its notice (when it has one) and the footer segment as the loop now reads.
fn show(controls: &Controls, notice: Option<String>, now_ms: f64) {
    let status = lock_loop(controls).status(now_ms);
    if let Some(text) = notice {
        controls.notify(text, Level::Info);
    }
    controls
        .ui
        .send(UiRequest::SetStatus {
            key: LOOP_STATUS.to_owned(),
            text: status,
        })
        .ok();
}

/// The loop's state under its lock; a task that panicked holding it leaves a consistent state behind, so poison is not
/// fatal.
fn lock_loop(controls: &Controls) -> MutexGuard<'_, Loop> {
    lock(&controls.looping)
}

fn lock(looping: &Mutex<Loop>) -> MutexGuard<'_, Loop> {
    #[cfg(test)]
    spidair_testkit::race::before_lock(looping);
    looping.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stop reason of the run's last assistant message: `Aborted` and `Error` are what the loop reads, everything else
/// is a run that finished its turn.
fn last_stop_reason(messages: &[Message]) -> Option<StopReason> {
    messages.iter().rev().find_map(|message| match message {
        Message::Assistant(assistant) => Some(assistant.stop_reason),
        _ => None,
    })
}

/// The progress signal the stall rule compares: the todo list (`id:status:text`, joined by `|`) and the first
/// [`FINGERPRINT_CHARS`] characters of the run's last assistant message. Two rounds that leave both alike are a loop
/// that is repeating itself — away's unchanged-nudge rule, on the signals the host has.
fn fingerprint(todo: Option<&TodoState>, messages: &[Message]) -> String {
    let mut print = todo.map_or_else(String::new, |state| {
        let items: Vec<String> = state
            .items
            .iter()
            .map(|item| format!("{}:{}:{}", item.id, item.status.words(), item.text))
            .collect();
        items.join("|")
    });
    print.push('|');
    if let Some(message) = messages.iter().rev().find_map(|message| match message {
        Message::Assistant(assistant) => Some(assistant.text()),
        _ => None,
    }) {
        print.extend(message.trim().chars().take(FINGERPRINT_CHARS));
    }
    print
}

/// Runs a `--until` / `--while` command in `cwd` (`sh -c`, and on Windows Git Bash when it is installed: the shell the
/// bash tool uses, see [`shell`]), killed after `timeout_ms`. The facts [`evaluate`] reads: an exit status (or none),
/// whether the deadline passed, the output of a failed command, and why a command could not start at all.
async fn run_condition(cwd: &Path, condition: &Condition, timeout_ms: u64) -> ConditionRun {
    use spidair_proctree::output::decode;
    use spidair_tools::process;
    let mut shell = shell(&condition.command);
    shell
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The command leads its own group, so a deadline ends what it started too (a `cargo test` under `sh -c`), not
    // only the shell: `kill_on_drop` alone reaches the shell and nothing below it.
    process::own_group(&mut shell);
    let spawned = shell.spawn();
    let child = match spawned {
        Ok(child) => child,
        Err(e) => {
            return ConditionRun {
                start_error: Some(e.to_string()),
                ..ConditionRun::default()
            };
        }
    };
    // `wait_with_output` owns the child and reads both pipes while it waits, so a chatty command cannot fill one and
    // block. A deadline that passes ends the command's whole process group (the shell and what it started).
    // `loop.conditionTimeoutMs = 0` is omp's "wait as long as it takes".
    let pid = child.id();
    let tree = process::ProcessTree::assign(pid);
    let waited = if timeout_ms > 0 {
        let Ok(output) = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await else {
            if let Some(pid) = pid {
                process::kill_group(pid, &tree);
            }
            return ConditionRun {
                timed_out: true,
                ..ConditionRun::default()
            };
        };
        output
    } else {
        child.wait_with_output().await
    };
    match waited {
        Ok(output) => ConditionRun {
            exit_code: output.status.code(),
            output: format!("{}{}", decode(&output.stdout), decode(&output.stderr)),
            ..ConditionRun::default()
        },
        Err(e) => ConditionRun {
            start_error: Some(e.to_string()),
            ..ConditionRun::default()
        },
    }
}

/// The shell a condition command runs in: on Windows the shell the bash tool runs commands in
/// ([`spidair_tools::process::find_shell`]: Git Bash when it is installed), so a `--until '/loop …'` condition reads the
/// same command line a bash tool call does; `cmd /C` when Git Bash is absent (there the bash tool refuses to run at
/// all). On unix `sh -c`, as before (the bash tool's `/bin/bash` would change what an existing condition means).
fn shell(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    let shell = if let Some(bash) = spidair_tools::process::find_shell() {
        let mut shell = tokio::process::Command::new(bash);
        shell
            .arg("-c")
            .arg(format!("{}\n{command}", spidair_proctree::utf8_console()));
        shell
    } else {
        let mut shell = tokio::process::Command::new("cmd");
        shell.arg("/C").arg(command);
        shell
    };
    #[cfg(not(windows))]
    let shell = {
        let mut shell = tokio::process::Command::new("sh");
        shell.arg("-c").arg(command);
        shell
    };
    shell
}

/// The notice `/loop …` gives when a loop starts: what was enabled, and how to end it (omp's wording).
fn enabled_notice(args: &LoopArgs) -> String {
    let mut notice = String::from("Loop mode enabled.");
    if let Some(limit) = args.limit {
        let _ = write!(notice, " Limited to {}.", limit.describe());
    }
    if let Some(condition) = &args.condition {
        let _ = write!(notice, " Continuing {}.", condition.describe());
    }
    match &args.prompt {
        Some(prompt) => {
            let _ = write!(notice, " Prompt: `{}`.", one_line(prompt));
        }
        None => notice.push_str(" Prompt: keep working on the current task."),
    }
    notice.push_str(" esc suspends the ongoing loop; /loop again disables.");
    notice
}

/// The inline prompt as the notice quotes it: one line, its runs of whitespace collapsed, at most [`PROMPT_QUOTE_CHARS`]
/// characters (a notice is one line of the transcript).
fn one_line(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(PROMPT_QUOTE_CHARS)
        .collect()
}

/// The clock every loop millisecond comes from: epoch milliseconds, the same clock for the bound's start, its deadline
/// and the footer's `4m left`.
fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod race;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use spidair_agent::{Agent, AgentConfig};
    use spidair_loop::MAX_UNCHANGED_ROUNDS;
    use spidair_todo::{TodoItem, TodoStatus};
    use spidair_tui::app::AppCommand;
    use spidair_types::{AssistantMessage, ContentBlock, Model};
    use tokio::sync::Semaphore;
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use tokio::sync::oneshot;

    use super::super::apply;
    use super::super::relay::relay_until_stopped;
    use super::super::tests::{Gated, Shrinker, controls, drain, next_request, test_relay, user_texts};
    use super::*;

    /// A loop over the `loop` block `settings` (settings.json's `loop` value), over the mock provider: the requests it
    /// gets, and the screen messages it is sent.
    struct Harness {
        controls: Controls,
        gate: Arc<Semaphore>,
        requests: UnboundedReceiver<Vec<Message>>,
        ui: UnboundedReceiver<UiRequest>,
    }

    impl Harness {
        fn new(settings: &Value) -> Self {
            let gate = Arc::new(Semaphore::new(0));
            let (started, requests) = unbounded_channel();
            let provider = Arc::new(Gated {
                gate: gate.clone(),
                started,
            });
            let mut config = AgentConfig::new(provider, Model::default());
            config.compaction = Some(Arc::new(Shrinker));
            let agent = Agent::new(config);
            let (base, ui) = controls(agent, Vec::new());
            let controls = Controls {
                looping: Arc::new(Mutex::new(Loop::new(settings))),
                ..base
            };
            Self {
                controls,
                gate,
                requests,
                ui,
            }
        }

        /// The condition command runs in `dir`.
        fn in_dir(mut self, dir: &Path) -> Self {
            self.controls = Controls {
                location: Arc::new(Mutex::new(super::super::folder::Location {
                    cwd: dir.to_path_buf(),
                    sessions_dir: None,
                })),
                ..self.controls.clone()
            };
            self
        }

        /// One round: the answer to the run in flight, then the relay's hand-off at its end.
        async fn round(&self, answer: &str) {
            self.gate.add_permits(1);
            after_run(&self.controls, &[ended(answer, StopReason::Stop)], None).await;
        }

        /// What the loop told the screen since the last check.
        fn said(&mut self) -> Said {
            said(&mut self.ui)
        }
    }

    /// What the loop told the screen: the notices it showed, and the footer segment it last set (`None` when it sent
    /// none).
    #[derive(Debug, Default, PartialEq, Eq)]
    struct Said {
        notices: Vec<String>,
        footer: Footer,
    }

    /// The `/loop` footer segment as the screen got it: `Set(None)` cleared it.
    #[derive(Debug, Default, PartialEq, Eq)]
    enum Footer {
        /// The loop sent no segment.
        #[default]
        Untold,
        /// It sent this text (`None`: it cleared the segment).
        Set(Option<String>),
    }

    impl Said {
        /// The one notice that contains `needle`.
        fn notice(&self, needle: &str) -> &str {
            self.notices
                .iter()
                .find(|notice| notice.contains(needle))
                .unwrap_or_else(|| panic!("no notice with {needle:?}: {:?}", self.notices))
        }
    }

    fn said(ui: &mut UnboundedReceiver<UiRequest>) -> Said {
        let mut said = Said::default();
        for request in drain(ui) {
            match request {
                UiRequest::Notify { text, .. } => said.notices.push(text),
                UiRequest::SetStatus { key, text } if key == LOOP_STATUS => said.footer = Footer::Set(text),
                _ => {}
            }
        }
        said
    }

    /// The end of a run, as the relay reports it: one assistant message.
    fn ended(text: &str, reason: StopReason) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(text)],
            stop_reason: reason,
            ..AssistantMessage::default()
        })
    }

    /// away's own footer line, as the away extension sets it while it is on.
    fn away(controls: &Controls, on: bool) {
        let text = on.then(|| "afk since 22:13 UTC".to_owned());
        controls
            .ext
            .statuses
            .lock()
            .unwrap()
            .insert(AWAY_STATUS.to_owned(), text);
    }

    /// A loop just enabled with `args`, at clock 0.
    fn started(args: &str) -> Loop {
        let mut looping = Loop::new(&Value::Null);
        let (notice, action) = looping.command(args, 0.0);
        assert!(notice.is_some(), "{args}: a loop starts");
        assert!(
            matches!(action, Action::Submit(_)),
            "{args}: a bare `/loop` starts at once"
        );
        looping
    }

    /// A condition command in the syntax of the shell [`super::shell`] runs it in: `sh` where a bash is installed
    /// (unix, and Windows with Git Bash), `cmd` on a Windows box without one.
    fn in_the_condition_shell(sh: &'static str, cmd: &'static str) -> &'static str {
        if spidair_tools::process::find_shell().is_some() {
            sh
        } else {
            cmd
        }
    }

    /// The next notice the screen shows that contains `needle`; the screen closing first fails the test.
    async fn notice_from_screen(h: &mut Harness, needle: &str) -> String {
        let mut notices: Vec<String> = Vec::new();
        loop {
            let request = tokio::time::timeout(Duration::from_secs(5), h.ui.recv()).await;
            match request {
                Ok(Some(UiRequest::Notify { text, .. })) if text.contains(needle) => return text,
                Ok(Some(UiRequest::Notify { text, .. })) => notices.push(text),
                Ok(Some(_)) => {}
                Ok(None) => panic!("the screen closed before {needle:?}: {notices:?}"),
                Err(elapsed) => panic!("no notice with {needle:?} in {notices:?}: {elapsed}"),
            }
        }
    }

    /// Nothing is submitted: no request reaches the provider.
    async fn quiet(requests: &mut UnboundedReceiver<Vec<Message>>) {
        let late = tokio::time::timeout(Duration::from_millis(200), requests.recv()).await;
        assert!(
            late.is_err(),
            "the loop submitted again: {:?}",
            late.ok().flatten().map(|m| user_texts(&m))
        );
    }

    #[tokio::test]
    async fn bare_loop_runs_at_least_two_rounds_and_loop_turns_it_off() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        // The provider sees the loop prompt at once: a bare `/loop` starts now.
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let said = h.said();
        assert!(
            said.notice("Loop mode enabled").contains("/loop again disables"),
            "{:?}",
            said.notices
        );
        assert_eq!(said.footer, Footer::Set(Some("↻ loop on".to_owned())));
        // Each yield submits it again.
        h.round("the first answer").await;
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT, LOOP_PROMPT]);
        h.round("another answer").await;
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT; 3]);
        // A second `/loop` turns it off: the notice, and the footer segment cleared.
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        let said = h.said();
        assert_eq!(said.notices, [DISABLED]);
        assert_eq!(said.footer, Footer::Set(None));
        // The round in flight ends, and the loop asks for nothing more.
        h.round("the last answer").await;
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn a_count_stops_the_loop() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop("2".into())).await);
        // `/loop 2` is two rounds in all, and the first counts: the footer says which round of two is running.
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        assert_eq!(h.said().footer, Footer::Set(Some("\u{21bb} loop 1/2".to_owned())));
        h.round("round one").await;
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT, LOOP_PROMPT]);
        assert_eq!(h.said().footer, Footer::Set(Some("\u{21bb} loop 2/2".to_owned())));
        // The count is spent: the second yield stops instead of submitting a third round (omp's own count would run a
        // third here: it counts only the re-submissions).
        h.round("round two").await;
        let said = h.said();
        assert_eq!(said.notices, ["Loop limit reached. Loop mode disabled."]);
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn until_stops_when_a_temp_file_command_flips() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::new(&Value::Null).in_dir(dir.path());
        // `test -f` reads the condition's shell (`cmd` has `type` for the same answer).
        let condition = in_the_condition_shell("test -f gate-ok", "type gate-ok >nul");
        assert!(apply(&h.controls, AppCommand::Loop(format!("--until '{condition}'"))).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        // The gate file is missing: the condition says keep going.
        h.round("round one").await;
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT, LOOP_PROMPT]);
        let said = h.said();
        assert!(said.notices.is_empty(), "{:?}", said.notices);
        assert_eq!(said.footer, Footer::Set(Some(format!("↻ loop until {condition}"))));
        // The file appears: the condition is satisfied, and the loop ends saying so.
        std::fs::write(dir.path().join("gate-ok"), "").unwrap();
        h.round("round two").await;
        let said = h.said();
        let notice = said.notice("is now satisfied");
        assert!(notice.contains(&format!("`{condition}`")), "{notice}");
        assert!(notice.ends_with("Loop mode disabled."), "{notice}");
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn a_broken_condition_stops_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::new(&Value::Null).in_dir(dir.path());
        // Only exit 1 answers "no": exit 2 is a broken command, never a condition that is still false.
        assert!(apply(&h.controls, AppCommand::Loop("--until 'exit 2'".into())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        h.round("round one").await;
        let said = h.said();
        assert!(said.notice("failed (exit 2)").contains("`exit 2`"));
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;

        // A condition that does not answer before `loop.conditionTimeoutMs` is broken too.
        let mut h = Harness::new(&json!({"conditionTimeoutMs": 50})).in_dir(dir.path());
        // About two seconds in the condition's shell (`ping` where there is no `sleep`, i.e. `cmd`).
        let condition = in_the_condition_shell("sleep 2", "ping -n 3 127.0.0.1 >nul");
        assert!(apply(&h.controls, AppCommand::Loop(format!("--until '{condition}'"))).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        h.round("round one").await;
        let said = h.said();
        assert!(
            said.notice("timed out after 50ms").contains(&format!("`{condition}`")),
            "{:?}",
            said.notices
        );
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn esc_pauses_and_loop_resume_continues() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        // esc: the loop stands, and the notice names both ways out of it.
        assert!(apply(&h.controls, AppCommand::Abort).await);
        let said = h.said();
        let notice = said.notice("Loop paused");
        assert!(
            notice.contains("/loop resume") && notice.contains("/loop turns it off"),
            "{notice}"
        );
        assert_eq!(said.footer, Footer::Set(Some("↻ loop paused".to_owned())));
        // A yield while the loop is paused submits nothing.
        h.round("the answer esc cut short").await;
        quiet(&mut h.requests).await;
        // `/loop resume` picks it up again, and submits at once.
        assert!(apply(&h.controls, AppCommand::Loop("resume".into())).await);
        let said = h.said();
        assert_eq!(said.notices, [RESUMED]);
        assert_eq!(said.footer, Footer::Set(Some("↻ loop on".to_owned())));
        assert_eq!(
            next_request(&mut h.requests).await.last().map(String::as_str),
            Some(LOOP_PROMPT)
        );
    }

    #[tokio::test]
    async fn a_typed_prompt_replaces_the_loop_prompt() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        // A prompt typed while the loop runs is also what the next round submits (omp's `setLoopPrompt`).
        let typed = "carry on with the failing tests";
        assert!(apply(&h.controls, AppCommand::Prompt(typed.into())).await);
        h.round("round one").await;
        // The typed prompt runs as its own turn first: it was queued behind the run in flight.
        assert_eq!(
            next_request(&mut h.requests).await.last().map(String::as_str),
            Some(typed)
        );
        h.round("round two").await;
        let continuation = next_request(&mut h.requests).await;
        assert_eq!(continuation.last().map(String::as_str), Some(typed));
        // The one loop prompt in the conversation is the first round's: every round since carries the typed text.
        assert_eq!(
            continuation.iter().filter(|text| *text == LOOP_PROMPT).count(),
            1,
            "the loop prompt was replaced: {continuation:?}"
        );
    }

    /// `/new` while the condition command of a round runs: the round was decided for the conversation before, and its prompt
    /// went into the new one.
    #[tokio::test]
    async fn a_round_is_not_sent_into_a_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::new(&Value::Null).in_dir(dir.path());
        let again = in_the_condition_shell("sleep 1; exit 1", "ping -n 2 127.0.0.1 >nul & exit 1");
        let start = AppCommand::Loop(format!("--until '{again}' keep going"));
        assert!(apply(&h.controls, start).await);
        assert_eq!(next_request(&mut h.requests).await, ["keep going"]);
        h.gate.add_permits(1);
        h.controls.agent.wait_idle().await;
        let controls = h.controls.clone();
        let round = tokio::spawn(async move {
            after_run(&controls, &[ended("not yet", StopReason::Stop)], None).await;
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(apply(&h.controls, AppCommand::NewSession).await);
        round.await.unwrap();
        quiet(&mut h.requests).await;
        assert!(h.controls.agent.messages().is_empty(), "the new session is empty");
        let said = h.said();
        said.notice(SESSION_LEFT);
        assert_eq!(said.footer, Footer::Set(Some(HELD.to_owned())));
    }

    #[tokio::test]
    async fn away_wins_while_it_is_on() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        away(&h.controls, true);
        h.round("round one").await;
        let said = h.said();
        let notice = said.notice("away mode is on");
        assert!(notice.contains("away's rules win"), "{notice}");
        assert!(notice.contains("/loop resume once it is off"), "{notice}");
        assert_eq!(said.footer, Footer::Set(Some("↻ loop paused".to_owned())));
        quiet(&mut h.requests).await;
        // The loop stands aside from here on: no submission, and nothing new to say.
        h.round("round two").await;
        assert_eq!(h.said(), Said::default());
        quiet(&mut h.requests).await;
        // Away off: `/loop resume` submits again.
        away(&h.controls, false);
        assert!(apply(&h.controls, AppCommand::Loop("resume".into())).await);
        let said = h.said();
        assert_eq!(said.notices, [RESUMED]);
        assert_eq!(said.footer, Footer::Set(Some("↻ loop on".to_owned())));
        assert_eq!(
            next_request(&mut h.requests).await.last().map(String::as_str),
            Some(LOOP_PROMPT)
        );
    }

    #[tokio::test]
    async fn a_failed_run_stops_the_loop() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        after_run(&h.controls, &[ended("", StopReason::Error)], None).await;
        let said = h.said();
        assert_eq!(said.notices, [FAILED]);
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn an_aborted_run_stops_the_loop() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        // An abort the driver did not pause for (esc pauses first) ends the loop, in the engine's own words.
        after_run(&h.controls, &[ended("", StopReason::Aborted)], None).await;
        let said = h.said();
        assert_eq!(said.notices, ["The run was aborted. Loop mode disabled."]);
        assert_eq!(said.footer, Footer::Set(None));
        quiet(&mut h.requests).await;
    }

    /// `loop.mode = compact`: the compaction of a round aborted the run that a job's result had started meanwhile, and the loop
    /// took that abort for the operator's and ended.
    #[tokio::test]
    async fn a_round_that_compacts_leaves_a_run_that_started_meanwhile_alone() {
        let mut h = Harness::new(&json!({"mode": "compact"}));
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        next_request(&mut h.requests).await;
        h.gate.add_permits(1);
        h.controls.agent.wait_idle().await;
        h.controls.agent.start(UserMessage::new("a job's result"));
        next_request(&mut h.requests).await;
        after_run(&h.controls, &[ended("ok", StopReason::Stop)], None).await;
        assert!(!h.controls.agent.is_idle(), "its run goes on");
        assert!(running(&h.controls), "and the loop with it");
        h.gate.add_permits(1);
        h.controls.agent.wait_idle().await;
        let last = h.controls.agent.messages().pop().expect("an answer");
        assert!(matches!(last, Message::Assistant(a) if a.stop_reason == StopReason::Stop));
    }

    #[tokio::test]
    async fn a_bad_argument_is_the_parsers_notice() {
        let mut h = Harness::new(&Value::Null);
        assert!(apply(&h.controls, AppCommand::Loop("0".into())).await);
        let said = h.said();
        assert_eq!(said.notices.len(), 1, "{:?}", said.notices);
        assert!(said.notices[0].contains("positive integer"), "{}", said.notices[0]);
        assert_eq!(said.footer, Footer::Set(None), "the loop stayed off");
        quiet(&mut h.requests).await;
        assert!(apply(&h.controls, AppCommand::Loop("--nope".into())).await);
        let said = h.said();
        assert_eq!(said.notices.len(), 1, "{:?}", said.notices);
        assert!(said.notices[0].contains("Usage: /loop"), "{}", said.notices[0]);
        quiet(&mut h.requests).await;
    }

    #[tokio::test]
    async fn a_condition_command_runs_in_the_directory_and_keeps_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let condition = Condition {
            command: "echo 'boom: cannot find crate'".to_owned(),
            until: true,
        };
        let run = run_condition(dir.path(), &condition, 5_000).await;
        assert_eq!(run.exit_code, Some(0), "{run:?}");
        assert!(run.output.contains("cannot find crate"), "{run:?}");
        assert!(!run.timed_out && run.start_error.is_none());
        // A relative file name is read in the given directory.
        std::fs::write(dir.path().join("marker.txt"), "only-in-that-dir").unwrap();
        let read = Condition {
            command: in_the_condition_shell("cat marker.txt", "type marker.txt").to_owned(),
            until: true,
        };
        let run = run_condition(dir.path(), &read, 5_000).await;
        assert_eq!(run.output, "only-in-that-dir", "{run:?}");
        // `loop.conditionTimeoutMs = 0` waits as long as the command takes.
        let slow = Condition {
            command: "sleep 0.2; exit 1".to_owned(),
            until: true,
        };
        let run = run_condition(dir.path(), &slow, 0).await;
        assert_eq!(run.exit_code, Some(1), "{run:?}");
        #[cfg(windows)]
        {
            let accents = Condition {
                command: "powershell -NoProfile -Command \"Write-Output 'ação €'\"".to_owned(),
                until: true,
            };
            let run = run_condition(dir.path(), &accents, 60_000).await;
            assert_eq!(run.output.trim_end(), "ação €", "{run:?}");
        }
        assert!(!run.timed_out, "no deadline");
    }

    /// A deadline ends what the command started, not only its shell: a `--until 'cargo test'` that times out must
    /// not leave cargo and its test binaries running behind the loop. The grandchild here is a `sleep` the shell
    /// backgrounds; `kill_on_drop` alone reached the shell and left it alive.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_condition_ends_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let condition = Condition {
            command: format!("sleep 30 & echo $! > {}; wait", pid_file.display()),
            until: true,
        };
        let run = run_condition(dir.path(), &condition, 300).await;
        assert!(run.timed_out, "{run:?}");
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let alive = || nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok();
        // SIGTERM goes out at once; a sleep ends on it. Give the kernel a moment to reap it.
        let mut checks = 0;
        while alive() && checks < 50 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            checks += 1;
        }
        assert!(
            !alive(),
            "the backgrounded grandchild {pid} outlived the condition's deadline"
        );
    }

    #[tokio::test]
    async fn the_relay_hands_each_run_end_to_the_loop() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = Harness::new(&Value::Null);
        // The relay as `run` starts it: nothing here calls the driver, the run's end does.
        let (app_tx, _shown) = unbounded_channel();
        let (sync_tx, sync_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        h.controls.relay_sync = sync_tx;
        let (relay, usage_rx) = test_relay(&h.controls, app_tx, dir.path());
        let relaying = tokio::spawn(relay_until_stopped(
            h.controls.agent.subscribe(),
            relay,
            usage_rx,
            stop_rx,
            sync_rx,
        ));

        assert!(apply(&h.controls, AppCommand::Loop("2".into())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        // The answer ends the run, and the relay's hand-off submits the next round by itself.
        h.gate.add_permits(1);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT, LOOP_PROMPT]);
        // Two rounds in all are spent: the second hand-off stops the loop instead of submitting a third.
        h.gate.add_permits(1);
        let stopped = notice_from_screen(&mut h, "Loop limit reached").await;
        assert_eq!(stopped, "Loop limit reached. Loop mode disabled.");
        quiet(&mut h.requests).await;
        stop_tx.send(()).unwrap();
        relaying.await.unwrap();
    }

    #[test]
    fn the_footer_segment_per_state() {
        assert_eq!(Loop::new(&Value::Null).status(0.0), None, "off has no segment");
        assert_eq!(started("").status(0.0).as_deref(), Some("↻ loop on"));
        let mut counted = started("10");
        assert_eq!(
            counted.status(0.0).as_deref(),
            Some("↻ loop 1/10"),
            "the first round counts"
        );
        let (notice, action) = counted.after_yield(false, None, "", 0.0);
        assert_eq!(notice, None);
        assert!(matches!(action, Action::Submit(_)));
        assert_eq!(counted.status(0.0).as_deref(), Some("↻ loop 2/10"));
        // A ten-minute bound, six minutes in: four minutes left.
        assert_eq!(started("10m").status(360_000.0).as_deref(), Some("↻ loop 4m left"));
        assert_eq!(
            started("--until 'cargo test'").status(0.0).as_deref(),
            Some("↻ loop until cargo test")
        );
        assert_eq!(
            started("10 --until 'cargo test'").status(0.0).as_deref(),
            Some("↻ loop 1/10 · until cargo test")
        );
        let mut held = started("");
        assert!(held.pause(PAUSED).is_some());
        assert_eq!(held.status(0.0).as_deref(), Some("↻ loop paused"));
    }

    #[test]
    fn the_enable_notice_names_the_bound_the_condition_and_the_escape() {
        let mut bare = Loop::new(&Value::Null);
        assert_eq!(
            bare.command("", 0.0).0.as_deref(),
            Some(
                "Loop mode enabled. Prompt: keep working on the current task. esc suspends the ongoing loop; /loop \
                 again disables."
            )
        );
        let mut full = Loop::new(&Value::Null);
        assert_eq!(
            full.command("10m --until 'cargo test' fix the failing tests", 0.0)
                .0
                .as_deref(),
            Some(
                "Loop mode enabled. Limited to 10 minutes. Continuing until `cargo test` succeeds. Prompt: `fix the \
                 failing tests`. esc suspends the ongoing loop; /loop again disables."
            )
        );
    }

    #[test]
    fn off_resume_and_pause_say_what_they_did() {
        let mut looping = Loop::new(&Value::Null);
        assert_eq!(looping.command("off", 0.0).0.as_deref(), Some(NOT_ON));
        assert_eq!(looping.command("resume", 0.0).0.as_deref(), Some(NOT_ON_RESUME));
        let _ = looping.command("", 0.0);
        assert_eq!(looping.command("resume", 0.0).0.as_deref(), Some(NOT_PAUSED));
        assert!(looping.pause(PAUSED).is_some());
        assert_eq!(looping.pause(PAUSED), None, "pausing a paused loop says nothing");
        assert_eq!(looping.command("resume", 0.0).0.as_deref(), Some(RESUMED));
        assert_eq!(looping.command("off", 0.0).0.as_deref(), Some(DISABLED));
        assert_eq!(looping.status(0.0), None);
        assert_eq!(looping.command("resume", 0.0).0.as_deref(), Some(NOT_ON_RESUME));
    }

    #[test]
    fn a_typed_prompt_is_the_loop_prompt_only_while_the_loop_runs() {
        let mut looping = Loop::new(&Value::Null);
        looping.typed_prompt("before the loop");
        assert_eq!(
            looping.command("", 0.0).1,
            Action::Submit(LOOP_PROMPT.to_owned()),
            "no loop was running"
        );
        looping.typed_prompt("carry on");
        assert_eq!(looping.prompt(), "carry on");
        assert!(looping.pause(PAUSED).is_some());
        looping.typed_prompt("typed while paused");
        assert_eq!(looping.prompt(), "carry on", "a paused loop keeps its prompt");
    }

    #[test]
    fn standing_aside_is_said_once_and_follows_the_loop() {
        assert_eq!(Loop::new(&Value::Null).stand_aside(), None, "no loop to hold");
        let mut looping = started("");
        assert!(looping.stand_aside().is_some());
        assert_eq!(looping.stand_aside(), None, "already aside");
        assert_eq!(looping.status(0.0).as_deref(), Some("↻ loop paused"));
        // Resumed while away is still on (the board is not read here): the next yield stands aside again, and says why.
        let (notice, action) = looping.command("resume", 0.0);
        assert_eq!(notice.as_deref(), Some(RESUMED));
        assert!(matches!(action, Action::Submit(_)));
        assert!(looping.stand_aside().is_some());
    }

    #[tokio::test]
    async fn compact_mode_compacts_before_it_submits() {
        let mut looping = Loop::new(&json!({"mode": "compact"}));
        let (notice, action) = looping.command("", 0.0);
        assert!(notice.is_some());
        assert_eq!(
            action,
            Action::Submit(LOOP_PROMPT.to_owned()),
            "the first round is the operator's own start"
        );
        let (notice, action) = looping.after_yield(false, None, "", 0.0);
        assert_eq!(notice, None);
        assert_eq!(action, Action::CompactThenSubmit(LOOP_PROMPT.to_owned()));

        // The host does as the action says: the next round goes out over the compacted conversation.
        let mut h = Harness::new(&json!({"mode": "compact"}));
        assert!(apply(&h.controls, AppCommand::Loop(String::new())).await);
        assert_eq!(next_request(&mut h.requests).await, [LOOP_PROMPT]);
        let _ = h.said();
        h.gate.add_permits(1);
        h.controls.agent.wait_idle().await;
        after_run(&h.controls, &[ended("round one", StopReason::Stop)], None).await;
        assert_eq!(next_request(&mut h.requests).await, ["summary", "tail", LOOP_PROMPT]);
        assert_eq!(h.said().notices, ["Compacted from 360000 tokens"]);
    }

    #[test]
    fn the_stall_rule_stops_a_loop_that_repeats_itself() {
        // The fingerprint recipe: the todo list, then the run's last message.
        let todo = TodoState {
            items: vec![TodoItem {
                id: 1,
                text: "fix the tests".to_owned(),
                status: TodoStatus::InProgress,
            }],
            next_id: 2,
        };
        let same = fingerprint(Some(&todo), &[ended("still the same", StopReason::Stop)]);
        assert_eq!(same, "1:in progress:fix the tests|still the same");
        assert_ne!(same, fingerprint(Some(&todo), &[ended("moved on", StopReason::Stop)]));
        assert_ne!(same, fingerprint(None, &[ended("still the same", StopReason::Stop)]));

        // Two rounds that repeat each other still nudge; the third stops the loop instead.
        let mut looping = started("10");
        for _ in 0..MAX_UNCHANGED_ROUNDS {
            let (notice, action) = looping.after_yield(false, None, &same, 0.0);
            assert_eq!(notice, None);
            assert_eq!(action, Action::Submit(LOOP_PROMPT.to_owned()));
        }
        let (notice, action) = looping.after_yield(false, None, &same, 0.0);
        assert_eq!(
            notice.as_deref(),
            Some(format!("No progress across {MAX_UNCHANGED_ROUNDS} rounds. Loop mode disabled.").as_str())
        );
        assert_eq!(action, Action::Nothing);
        assert_eq!(looping.status(0.0), None);
    }
}
