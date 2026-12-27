//! Port of `away/index.ts` (with `logic.ts`, `watch.ts` and the `away` config namespace in `logic.rs`, `watch.rs`,
//! `config.rs`). Started from `node engine/tools/ext-port/port.mjs`; hand-owned since the first hand edit.
//!
//! DO NOT RE-RUN port.mjs OVER THIS DIRECTORY: it overwrites this file, tests/replay.rs and the fixtures.
//!
//! Host reads that spidair-ext cannot give yet are marked `HOST-READ:` below and listed in README.md. Where a branch
//! needs one of them, the port takes the documented fallback and does not invent a value.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod config;
mod logic;
mod scan;
mod watch;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use spidair_ext::effect::{Effect, SYSTEM_NOTICE_TYPE};
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, RunningJob, ToolCall};

use config::{AwayConfig, ConfigFiles};
use logic::{
    AWAY_RULES, AwayEvent, AwayState, EventKind, FLOOD_NOTICES, JOB_SIGNAL, TodoItem, TodoState, TodoStatus, Watchdog,
    failure_lines, forget_finished_jobs, has_open_items, hhmm, hold_clock, js_num, js_truthy, new_away_state,
    note_message, note_provider, observe, on_settled, provider_text, record_stall, report, signal_ages, stall_due,
    stall_text, todo_fingerprint, with_running_jobs, with_waiting_jobs,
};
use scan::{
    default_subagent_dirs, has_tool_call, is_output_file, is_subagent_file, log_bytes, message_text, newest, put,
    todo_from_json,
};
use watch::WatchFile;

/// The tool of a job that need not end by itself: a command left in the background can be a server.
const OPEN_ENDED_TOOL: &str = "bash";
const FAILURE_SCAN_FILES: usize = 5;
const FAILURE_SCAN_BYTES: u64 = 64 * 1024;
const ASK_REASON: &str = "The user is away (away mode), so nobody can answer. Pick the option you would recommend, state that assumption \
     in one line of your reply, and continue. The question and your choice are shown to the user when they are back.";
const PLAN_REASON: &str = "The user is away (away mode), so nobody can approve a plan. Write its steps as todo items and put it to the user \
     with the ask tool, which does not wait. Set the items that need the approval to blocked with that reason, then go on \
     with work that needs none.";
/// The refusal of a tool that waits for an answer of the user, `None` for any other tool.
fn refusal(tool: &str) -> Option<&'static str> {
    match tool {
        "ask_user_question" => Some(ASK_REASON),
        "propose_plan" => Some(PLAN_REASON),
        _ => None,
    }
}

/// The command name the TUI's inline `/afk` token (a typed single-line prompt) is sent under: the same command as
/// `/afk`, recorded with the source `inline-token`. It is not a command the operator can type on its own.
pub const AFK_INLINE_COMMAND: &str = "afk-inline";

/// The session entry type of an away-mode activation, and the name the host logs it under in `spidair.log`.
pub const AWAY_ACTIVATION_ENTRY: &str = "away-activation";

/// What turned away mode on, recorded with each activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activation {
    /// A leading `/afk` command line.
    CommandLine,
    /// An inline `/afk` token in a typed single-line prompt.
    InlineToken,
    /// The `afk` tool, called by the model.
    Tool,
    /// State carried into this build by a hand-over (the activation happened in the build before it).
    Restored,
}

impl Activation {
    fn as_str(self) -> &'static str {
        match self {
            Self::CommandLine => "command-line",
            Self::InlineToken => "inline-token",
            Self::Tool => "tool",
            Self::Restored => "restored",
        }
    }

    /// What the activation record says started it, for the `/afk` commands (commands are not stored as messages, so
    /// there is no message id to name).
    fn by_line(self) -> &'static str {
        match self {
            Self::InlineToken => "the inline /afk token of the submitted line (not stored as a message)",
            _ => "the /afk command line (not stored as a message)",
        }
    }
}

/// The session entry that records an activation: its source, what started it and when (`since`, in ms).
fn activation_entry(source: Activation, by: &str, since: f64) -> Effect {
    Effect::AppendEntry {
        entry_type: AWAY_ACTIVATION_ENTRY.to_string(),
        data: json!({
            "text": format!("away on: source={}, by {by}", source.as_str()),
            "source": source.as_str(),
            "by": by,
            "since": since,
        }),
    }
}

const AFK_DESCRIPTION: &str = "Turn on away mode when the user says they are leaving or going away (afk, going to sleep, back later, a night run). \
     Never call it on your own initiative. While away you must not ask the user anything and must keep working through the todo list.";
/// The `afk` tool's one-line prompt snippet (`pi.registerTool`), which the system prompt lists.
pub const AFK_PROMPT_SNIPPET: &str = "Turn on away mode when the user says they are leaving";
/// `AWAY_STATUS`: the key of the status line, shared with the `/loop` driver that stands aside while it is set.
use spidair_loop::AWAY_STATUS;

/// The ported `away` extension. Register it with `Registry::register(Box::new(PortedExt::default()))`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the struct mirrors the TypeScript closure state, where each flag is a separate variable"
)]
pub struct PortedExt {
    /// The `since` of away state restored from a hand-over, until the new build's session start records it.
    restored_since: Option<f64>,
    /// Whether `load()` has pushed the factory-body effects.
    loaded: bool,
    /// `Date.now`. Wall clock by default; tests and the replay put their own (see `with_clock`).
    clock: Box<dyn Fn() -> f64 + Send>,
    /// `cfg`: the resolved config, read at load and again on a watchdog look once one of its files changed.
    cfg: AwayConfig,
    /// The files `cfg` is read from (`readAwayConfig`), with the stamps they had when last read.
    cfg_files: ConfigFiles,
    /// `st`: the away state, once away mode was turned on for the first time.
    st: Option<AwayState>,
    /// `ctxRef !== undefined`: a handler that gets a ctx has run. The watchdog tick needs it.
    ctx_ref: bool,
    /// `wd`: the progress watchdog.
    wd: Watchdog,
    /// `ctx.hasUI` for the current call (host input, see `set_has_ui`).
    has_ui: bool,
    /// `watchCwd`. HOST-READ: ctx.cwd is not in the handler context, so this stays `None`.
    /// The session's folder, from the host (`set_session`).
    watch_cwd: Option<String>,
    /// `hook.active`, the flag read by the dialog patch through `globalThis.__spidairAway`. HOST-READ (see README).
    hook_active: bool,
    /// The latch the host gave (`Extension::set_away_latch`): set while away mode is on, read by the command guard.
    away_latch: Option<Arc<AtomicBool>>,
    /// `todoNow(ctx)`. HOST-READ: the list is in the session branch (`ctx.sessionManager.getBranch()`, read by
    /// todo/list.ts `stateFromBranch`). spidair-ext does not give the branch: the host sets it with `set_todo_list`,
    /// and until then it is empty, so no planned work is ever open.
    todo: TodoState,
    /// `usageWaiting`: set by the host before each tick and each settle (`set_usage_waiting`).
    usage_waiting: bool,
    /// The session's background jobs that are running (commands, subagents), as the host gave them before the last tick or
    /// settle (`set_running_jobs`).
    running_jobs: Vec<RunningJob>,
    /// The away report while the agent does not have it yet. It is queued as a hidden notice (`Effect::SystemNotice`), so
    /// the operator's Alt+Up cannot take it back; it is kept across a restart until the notice is in the conversation.
    report_notice: Option<String>,
    /// The prompts away sent to the agent (the rules with the operator's note, the reminders). Taken back by
    /// `Effect::WithdrawQueued` when the operator is back, so one still queued then is never read as "the user is away".
    sent_prompts: Vec<String>,
    /// The report a restart carried over, until the new engine's session start sends it once (see `session_start`).
    restored_report: Option<String>,
}

fn system_clock() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

impl PortedExt {
    /// The initial closure state, from the source's initializers. Uses the wall clock.
    pub fn new() -> Self {
        Self::with_clock(system_clock)
    }

    /// Like `new`, with `clock` in place of `Date.now` (milliseconds since the epoch). The replay sets it per line.
    pub fn with_clock(clock: impl Fn() -> f64 + Send + 'static) -> Self {
        Self {
            restored_since: None,
            loaded: false,
            clock: Box::new(clock),
            cfg: AwayConfig::default(),
            cfg_files: ConfigFiles::from_env(),
            st: None,
            ctx_ref: false,
            wd: Watchdog::default(),
            has_ui: true,
            watch_cwd: None,
            todo: TodoState::default(),
            hook_active: false,
            away_latch: None,
            usage_waiting: false,
            running_jobs: Vec::new(),
            sent_prompts: Vec::new(),
            report_notice: None,
            restored_report: None,
        }
    }

    /// Pushes the factory-body effects (registrations, subscriptions) once. The Node replay gives them to its
    /// first line. `on_event` and command call this too, so the first dispatch carries them.
    pub fn load(&mut self, cx: &mut Cx<'_>) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        // `createAway`: the config namespace is read when the factory loads, and again on a watchdog look when it changed.
        self.cfg = self.cfg_files.read();
        // `pi.events.on` for spidair:jobs, spidair:swarm-count and spidair:usage-wait: the host gives the same facts with
        // `set_running_jobs` and `set_usage_waiting`.
        for _ in 0..3 {
            cx.effects.push(Effect::Unsupported {
                detail: "pi.events.on".to_string(),
            });
        }
        cx.effects.push(Effect::RegisterTool {
            name: "afk".to_string(),
        });
        cx.effects.push(Effect::RegisterCommand {
            name: "afk".to_string(),
        });
    }

    /// The `afk` tool's definition for the host: name, label, description, prompt snippet and parameter schema
    /// (`pi.registerTool`). Only the name reaches the host today (`Effect::RegisterTool`). See README.md.
    pub fn afk_tool_definition() -> Value {
        json!({
            "name": "afk",
            "label": "afk",
            "description": AFK_DESCRIPTION,
            "promptSnippet": AFK_PROMPT_SNIPPET,
            "parameters": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "What the user said, or the plan for while they are away" }
                }
            }
        })
    }

    /// Sends away's prompt `text` (see [`PortedExt::sent_prompts`]); with `trigger_turn` it starts a turn when idle.
    fn send_prompt(&mut self, cx: &mut Cx<'_>, text: String, trigger_turn: bool) {
        self.sent_prompts.push(text.clone());
        cx.effects.push(Effect::SendMessage { text, trigger_turn });
    }

    /// The `afk` tool's `execute`. HOST-READ: spidair-ext has no tool hook, so the host calls this itself. `note` is
    /// not kept (turnOn stores it and never reads it).
    pub fn afk_tool(&mut self, cx: &mut Cx<'_>) -> Value {
        self.ctx_ref = true;
        let fresh = self.turn_on(cx, Activation::Tool, "the afk tool call");
        let head = if fresh {
            "Away mode is on."
        } else {
            "Away mode was already on."
        };
        json!({ "content": [{ "type": "text", "text": format!("{head}\n{AWAY_RULES}") }] })
    }

    /// One watchdog look (the timer callback `runWatch(ctxRef)`). HOST-READ: nothing arms a timer in spidair-ext, so the
    /// host calls this every five minutes while away mode is on.
    pub fn tick(&mut self, cx: &mut Cx<'_>) {
        let has_ctx = self.ctx_ref;
        self.run_watch(has_ctx, cx);
    }

    /// `ctx.hasUI` of the handler context that the next call runs with. A host input, not a read: the host sets it before
    /// each dispatch (the replay sets it from the line's `ctx.hasUI`). `setStatus` writes only while it is true.
    /// Defaults to true (the TypeScript's interactive case). See README.md.
    pub fn set_has_ui(&mut self, has_ui: bool) {
        self.has_ui = has_ui;
    }

    /// The todo list the away rules read, set directly: the test helper for the parsed form the host hands over
    /// (`Extension::set_todo_list` parses the session's JSON with `todo_from_json`).
    #[cfg(test)]
    pub(crate) fn set_todo_list(&mut self, todo: TodoState) {
        self.todo = todo;
    }

    /// `todoNow(ctx)`: the TypeScript reads `ctx.sessionManager.getBranch()` here. The port cannot serve that read, so it
    /// records it as an unsupported effect (as the converter does for other host calls) and uses the todo list the host
    /// set (`set_todo_list`). The replay records the same unsupported effect at the same points.
    fn read_todo(cx: &mut Cx<'_>) {
        cx.effects.push(Effect::Unsupported {
            detail: "ctx.sessionManager.getBranch".to_string(),
        });
    }

    /// The dialog interception flag (`globalThis.__spidairAway.active`). HOST-READ: the dialog patch lives outside the port.
    pub fn dialog_hook_active(&self) -> bool {
        self.hook_active
    }

    /// `hook.record(kind, title)`: a dialog was cancelled for the user. HOST-READ: the host calls this.
    pub fn record_dialog(&mut self, kind: &str, title: Option<&str>) {
        if !self.is_active() {
            return;
        }
        let at = (self.clock)();
        let first: String = title
            .unwrap_or("")
            .split('\n')
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect();
        let text = format!("{kind} \"{first}\": cancelled (the safe answer)");
        if let Some(st) = self.st.as_mut() {
            st.events.push(AwayEvent {
                at,
                kind: EventKind::Dialog,
                text,
            });
        }
    }

    /// The away state the engine carries into the new build when it restarts itself (`Extension::carried_state`): away
    /// on, since when, the events of the "while you were away" report, and the watchdog's counters. While away is off the
    /// state says so (`awayOff`), with the report the agent has not had yet: a restart always carries an off state, so an
    /// older "on" in the session can never be picked up. The JSON is camelCase and every field is optional on the way
    /// back in, so the two builds of a restart may differ.
    pub fn carried_state(&self) -> Option<Value> {
        let Some(st) = self.st.as_ref().filter(|s| s.active) else {
            let state = Snapshot {
                away_off: true,
                report_notice: self.report_notice.clone(),
                ..Snapshot::default()
            };
            return serde_json::to_value(state).ok();
        };
        let state = Snapshot {
            since: st.since,
            events: st
                .events
                .iter()
                .map(|e| SnapshotEvent {
                    at: e.at,
                    kind: e.kind.as_str().to_string(),
                    text: e.text.clone(),
                })
                .collect(),
            asked_for_list: st.asked_for_list,
            resting: st.resting,
            stall: SnapshotStall {
                fingerprint: st.engine.stall().fingerprint().map(str::to_owned),
                unchanged: st.engine.stall().unchanged(),
            },
            watchdog: self.wd.clone(),
            away_off: false,
            report_notice: self.report_notice.clone(),
        };
        serde_json::to_value(state).ok()
    }

    /// Takes back the state of `carried_state` in the engine that took the session over: away stays on with the same
    /// `since` and the same events, so the report counts both engines' work, and the watchdog keeps counting where the
    /// old process left off. The handler context is re-armed (`ctx_ref`), so the timer's reminders go on.
    pub fn restore_carried(&mut self, state: &Value) {
        let Ok(snapshot) = serde_json::from_value::<Snapshot>(state.clone()) else {
            return;
        };
        self.report_notice.clone_from(&snapshot.report_notice);
        self.restored_report.clone_from(&snapshot.report_notice);
        if snapshot.away_off {
            return;
        }
        let events = snapshot
            .events
            .iter()
            .filter_map(|e| {
                Some(AwayEvent {
                    at: e.at,
                    kind: EventKind::parse(&e.kind)?,
                    text: e.text.clone(),
                })
            })
            .collect();
        let mut engine = spidair_loop::Engine::default();
        engine
            .stall_mut()
            .restore(snapshot.stall.fingerprint, snapshot.stall.unchanged);
        self.st = Some(AwayState {
            active: true,
            since: snapshot.since,
            events,
            engine,
            asked_for_list: snapshot.asked_for_list,
            resting: snapshot.resting,
        });
        self.wd = snapshot.watchdog;
        self.hook_active = true;
        self.publish_away();
        self.ctx_ref = true;
        self.restored_since = Some(snapshot.since);
    }

    /// `Extension::note`: what the host itself did enters the report. While away a failed hand-over (the engine could
    /// not start the new build) also starts a turn, so the agent goes on instead of stopping on it.
    fn host_note(&mut self, kind: &str, text: &str, cx: &mut Cx<'_>) {
        if !self.is_active() {
            return;
        }
        let at = self.now();
        if let Some(st) = self.st.as_mut() {
            st.events.push(AwayEvent {
                at,
                kind: EventKind::Host,
                text: text.to_string(),
            });
        }
        if kind == spidair_ext::registry::NOTE_RESTART_FAILED {
            cx.effects.push(Effect::SendMessage {
                text: format!(
                    "Away mode: {text}. The engine is still running with this session and this conversation. Go on with \
                     the work; do not wait for the operator."
                ),
                trigger_turn: true,
            });
        }
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn is_active(&self) -> bool {
        self.st.as_ref().is_some_and(|s| s.active)
    }

    /// Stores whether away mode is on in the latch the host gave, if it gave one.
    fn publish_away(&self) {
        if let Some(latch) = &self.away_latch {
            latch.store(self.is_active(), Ordering::SeqCst);
        }
    }

    fn stall_ms(&self) -> f64 {
        self.cfg.stall_minutes * 60_000.0
    }

    /// `due(ctx)`: a stall reminder is due now.
    fn due(&self, cx: &mut Cx<'_>) -> bool {
        Self::read_todo(cx);
        stall_due(&self.wd, self.now(), self.stall_ms(), has_open_items(&self.todo))
    }

    /// `snapshot(ctx)`: the progress signals as the watchdog reads them now. A read that fails is left out.
    fn snapshot(&self, cx: &mut Cx<'_>) -> Vec<(String, String)> {
        Self::read_todo(cx);
        let mut snap = Vec::new();
        put(&mut snap, "todo list", todo_fingerprint(&self.todo));
        let repos: Vec<String> = if self.cfg.watch_repos.is_empty() {
            self.watch_cwd.iter().cloned().collect()
        } else {
            self.cfg.watch_repos.clone()
        };
        for repo in repos {
            if let Some(heads) = watch::git_heads(&repo) {
                put(&mut snap, &format!("commits in {repo}"), heads);
            }
        }
        for dir in &self.cfg.watch_paths {
            let files = watch::files(Path::new(dir), None);
            if !files.is_empty() {
                put(&mut snap, &format!("files under {dir}"), js_num(newest(&files)));
            }
        }
        let subagent = self.subagent_files(is_subagent_file);
        if !subagent.is_empty() {
            put(&mut snap, "subagent runs", js_num(newest(&subagent)));
        }
        // A running background job is progress while its files grow (a bash command's output, a subagent's session).
        for job in &self.running_jobs {
            put(
                &mut snap,
                &format!("{JOB_SIGNAL}{}", job.id),
                log_bytes(&job.logs).to_string(),
            );
        }
        snap
    }

    /// The running background jobs as the reminder lists them: id, tool, and the first line of what they were started with.
    fn job_lines(&self) -> Vec<String> {
        self.running_jobs
            .iter()
            .map(|job| {
                let first: String = job.summary.lines().next().unwrap_or("").chars().take(160).collect();
                format!("- {} ({}): {first}", job.id, job.tool)
            })
            .collect()
    }

    /// `subagentFiles(keep)`: the configured subagent run folders, or the default ones.
    fn subagent_files(&self, keep: fn(&str) -> bool) -> Vec<WatchFile> {
        let dirs = self
            .cfg
            .watch_subagent_dirs
            .clone()
            .unwrap_or_else(default_subagent_dirs);
        dirs.iter()
            .flat_map(|d| watch::files(Path::new(d), Some(keep)))
            .collect()
    }

    /// `failures()`: failure words in the newest subagent outputs.
    fn failures(&self) -> Vec<String> {
        let mut outputs = self.subagent_files(is_output_file);
        outputs.sort_by(|a, b| b.mtime.total_cmp(&a.mtime));
        outputs.truncate(FAILURE_SCAN_FILES);
        let files: Vec<(String, String)> = outputs
            .iter()
            .map(|f| {
                let folder = f
                    .path
                    .parent()
                    .and_then(Path::file_name)
                    .map(|n| n.to_string_lossy().into_owned());
                (
                    format!("{}/{}", folder.unwrap_or_default(), f.name),
                    watch::tail(&f.path, FAILURE_SCAN_BYTES),
                )
            })
            .collect();
        failure_lines(&files)
    }

    /// `remind(ctx)`: sends the reminder with the facts, the failure words and wording that escalates in a row.
    fn remind(&mut self, cx: &mut Cx<'_>) {
        if self.st.is_none() {
            return;
        }
        let at = self.now();
        let ages = signal_ages(&self.wd, at);
        let quiet_min = ages.iter().map(|a| a.1).fold(f64::INFINITY, f64::min);
        let short_replies = self.wd.short_replies;
        let level = record_stall(&mut self.wd, at);
        let (body, event) = match &self.wd.provider {
            Some(streak) => (
                provider_text(streak),
                format!("the model provider is failing: {} (reminder {level})", streak.error),
            ),
            None => (
                stall_text(level, quiet_min, &ages, short_replies, &self.failures()),
                format!("no progress for {} min (reminder {level})", js_num(quiet_min)),
            ),
        };
        let text = with_running_jobs(body, &self.job_lines());
        if let Some(st) = self.st.as_mut() {
            st.events.push(AwayEvent {
                at,
                kind: EventKind::Watchdog,
                text: event,
            });
        }
        // HOST-READ: ctx.isIdle. The TypeScript falls back to `?? true` when it is absent, so the port takes idle. The
        // steer delivery (deliverAs: "steer") for a busy agent is therefore never sent. Effect::SendMessage has no field.
        self.send_prompt(cx, text, true);
    }

    /// `runWatch(ctx)`: one look at the signals, then a reminder if one is due. While the usage limit holds the run,
    /// the clock restarts instead of counting.
    fn run_watch(&mut self, has_ctx: bool, cx: &mut Cx<'_>) {
        if !self.is_active() || !has_ctx {
            return;
        }
        if let Some(cfg) = self.cfg_files.reread_if_changed() {
            self.cfg = cfg;
        }
        let at = self.now();
        let snap = self.snapshot(cx);
        observe(&mut self.wd, &snap, at);
        forget_finished_jobs(&mut self.wd, &snap);
        if self.usage_waiting {
            hold_clock(&mut self.wd, at);
            return;
        }
        if self.due(cx) {
            self.remind(cx);
        }
    }

    /// `turnOn(ctx, note)`: false when away mode was already on. The activation is recorded as a session entry with
    /// its `source` and what started it (`by`), and logged to `spidair.log` by the host (see [`AWAY_ACTIVATION_ENTRY`]).
    fn turn_on(&mut self, cx: &mut Cx<'_>, source: Activation, by: &str) -> bool {
        if self.is_active() {
            return false;
        }
        let now = self.now();
        self.st = Some(new_away_state(now));
        cx.effects.push(activation_entry(source, by, now));
        self.hook_active = true;
        self.publish_away();
        self.ctx_ref = true;
        self.wd = Watchdog::default();
        let snap = self.snapshot(cx);
        let at = self.now();
        observe(&mut self.wd, &snap, at);
        self.set_status(cx);
        // HOST-READ: the 5-minute watchdog timer (`startTicks`). See `tick` and README.md.
        true
    }

    /// `turnOff(ctx)`: the report text, or `None` when away mode was not on. The report is kept until the agent has it.
    fn turn_off(&mut self, cx: &mut Cx<'_>) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        Self::read_todo(cx);
        let now = self.now();
        let st = self.st.as_mut()?;
        let text = report(st, &self.todo, now);
        st.active = false;
        self.hook_active = false;
        self.publish_away();
        self.report_notice = Some(text.clone());
        self.set_status(cx);
        // After the status: the effects of the turn-off keep their order.
        let sent = std::mem::take(&mut self.sent_prompts);
        if !sent.is_empty() {
            cx.effects.push(Effect::WithdrawQueued { texts: sent });
        }
        // HOST-READ: `stopWatchdog()` (the timer). See README.md.
        Some(text)
    }

    /// `setStatus(ctx)`: the status line, `afk since HH:MM UTC` while away, cleared otherwise. Nothing when `has_ui` is
    /// false (`if (!ctx?.hasUI) return`).
    fn set_status(&self, cx: &mut Cx<'_>) {
        if !self.has_ui {
            return;
        }
        let text = self
            .st
            .as_ref()
            .filter(|s| s.active)
            .map(|s| format!("afk since {} UTC", hhmm(s.since)));
        cx.effects.push(Effect::SetStatus {
            key: AWAY_STATUS.to_string(),
            text,
        });
    }

    fn session_start(&mut self, cx: &mut Cx<'_>) -> Value {
        self.ctx_ref = true;
        if let Some(since) = self.restored_since.take() {
            cx.effects.push(activation_entry(
                Activation::Restored,
                "the state carried into this build",
                since,
            ));
        }
        // A report the restart carried over is sent once, at this session start; a later session start sends nothing.
        if let Some(text) = self.restored_report.take() {
            cx.effects.push(Effect::SystemNotice { text });
        }
        self.set_status(cx);
        Value::Null
    }

    /// `pi.on("message_end")`: each reply is read for the notice flood.
    fn message_end(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        let message = event.payload.get("message").cloned().unwrap_or(Value::Null);
        // The report is in the conversation once its notice is a message: from then on it is not sent again.
        if self
            .report_notice
            .as_deref()
            .is_some_and(|text| is_report_notice(&message, text))
        {
            self.report_notice = None;
        }
        if !self.is_active() {
            return Value::Null;
        }
        let role = message.get("role").and_then(Value::as_str);
        if role == Some("assistant") {
            let at = self.now();
            note_provider(
                &mut self.wd,
                message.get("stopReason").and_then(Value::as_str),
                message.get("errorMessage").and_then(Value::as_str),
                at,
            );
        }
        note_message(&mut self.wd, role, &message_text(&message), has_tool_call(&message));
        if self.wd.short_replies >= FLOOD_NOTICES && self.due(cx) {
            self.run_watch(true, cx);
        }
        Value::Null
    }

    /// `pi.on("tool_call")`: no question reaches a user who is not there.
    fn tool_call(&mut self, event: &HostEvent) -> Value {
        if !self.is_active() {
            return Value::Null;
        }
        let tool = event.payload.get("toolName").and_then(Value::as_str);
        let Some(reason) = tool.and_then(refusal) else {
            return Value::Null;
        };
        let input = event
            .payload
            .get("input")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let q: String = serde_json::to_string(&input)
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        let at = self.now();
        if let Some(st) = self.st.as_mut() {
            st.events.push(AwayEvent {
                at,
                kind: EventKind::Ask,
                text: format!("the agent wanted to ask {q}: blocked, it decided itself"),
            });
        }
        json!({ "block": true, "reason": reason })
    }

    /// Why a run that settles now is let go without a word: something that runs will wake the agent. A command in the background
    /// may never end (a server), so with nothing else running the agent is asked once per state of the list, and held after that.
    fn held(&self) -> Option<String> {
        let jobs = self.running_jobs.len();
        let ends_by_itself = self.running_jobs.iter().any(|job| job.tool != OPEN_ENDED_TOOL);
        let asked = self.st.as_ref().and_then(|st| st.engine.stall().fingerprint());
        if ends_by_itself || (jobs > 0 && asked == Some(todo_fingerprint(&self.todo).as_str())) {
            return Some(format!(
                "held: {jobs} background job(s) still running; their results wake the agent"
            ));
        }
        self.usage_waiting
            .then(|| "held: the provider's usage limit; the work resumes when it resets".to_owned())
    }

    /// `pi.on("agent_settled")`: the run is about to end; keep it going while planned work can still move.
    fn agent_settled(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        if !self.is_active() {
            return Value::Null;
        }
        let at = self.now();
        Self::read_todo(cx);
        let held = self.held();
        if let Some(text) = held {
            if let Some(st) = self.st.as_mut() {
                st.events.push(AwayEvent {
                    at,
                    kind: EventKind::Nudge,
                    text,
                });
            }
            return Value::Null;
        }
        let aborted = js_truthy(event.payload.get("aborted").unwrap_or(&Value::Null));
        let Some(st) = self.st.as_mut() else { return Value::Null };
        if let Some(next) = on_settled(st, &self.todo, at, aborted) {
            let next = with_waiting_jobs(next, &self.job_lines());
            self.send_prompt(cx, next, true);
        }
        Value::Null
    }

    /// `pi.on("input")`: the user typed something, so they are back.
    fn input(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        let interactive = event.payload.get("source").and_then(Value::as_str) == Some("interactive");
        if !self.is_active() || !interactive {
            return Value::Null;
        }
        let typed = event.payload.get("text").and_then(Value::as_str);
        if typed.is_some_and(|t| t.trim().starts_with("/afk")) {
            return Value::Null;
        }
        if let Some(text) = self.turn_off(cx) {
            cx.effects.push(Effect::Notify {
                level: "info".to_string(),
                message: text.clone(),
            });
            cx.effects.push(Effect::SystemNotice { text });
        }
        Value::Null
    }

    /// `/afk [note]` and `/afk off|back` (`pi.registerCommand("afk")`). The handler's answer is undefined: no value.
    fn afk_command(&mut self, args: &str, source: Activation, cx: &mut Cx<'_>) {
        self.ctx_ref = true;
        // The note is what the operator wrote on the `/afk` line: a second line is not part of it, so no more than
        // that line is ever quoted back to the model.
        let a = args.lines().next().unwrap_or_default().trim();
        if a == "off" || a == "back" {
            let text = self.turn_off(cx);
            let notice = text.clone().unwrap_or_else(|| "Away mode is not on.".to_string());
            cx.effects.push(Effect::Notify {
                level: "info".to_string(),
                message: notice,
            });
            if let Some(text) = text {
                cx.effects.push(Effect::SystemNotice { text });
            }
            return;
        }
        if !self.turn_on(cx, source, source.by_line()) {
            cx.effects.push(Effect::Notify {
                level: "info".to_string(),
                message: "Away mode is already on. /afk off when you are back.".into(),
            });
            return;
        }
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: "Away mode on. Type anything (or /afk off) when you are back.".into(),
        });
        // The rules go in as an appended message. A list with open items starts the work right away.
        Self::read_todo(cx);
        let open_items = self
            .todo
            .items
            .iter()
            .any(|t: &TodoItem| t.status == TodoStatus::Pending || t.status == TodoStatus::InProgress);
        let said = if a.is_empty() {
            String::new()
        } else {
            format!("\nThe user said: {a}")
        };
        self.send_prompt(cx, format!("{AWAY_RULES}{said}"), open_items);
    }
}

/// The event `Effect::SystemNotice` makes of the away report `text`: a custom message of the notice type with that text.
fn is_report_notice(message: &Value, text: &str) -> bool {
    message.get("role").and_then(Value::as_str) == Some("custom")
        && message.get("customType").and_then(Value::as_str) == Some(SYSTEM_NOTICE_TYPE)
        && message_text(message) == text
}

impl Default for PortedExt {
    fn default() -> Self {
        Self::new()
    }
}

/// The away state [`PortedExt::carried_state`] writes and [`PortedExt::restore_carried`] reads back: the engine that
/// took the session over is the same away run, so every counter comes along. Every field has a default and nothing is
/// rejected, so the two builds of a restart may differ.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Snapshot {
    since: f64,
    events: Vec<SnapshotEvent>,
    asked_for_list: bool,
    resting: bool,
    stall: SnapshotStall,
    watchdog: Watchdog,
    /// Away was off when the state was carried: only `report_notice` is meaningful then.
    away_off: bool,
    /// The away report the agent had not had yet (see [`PortedExt::report_notice`]).
    report_notice: Option<String>,
}

/// One event of the report, its kind as a name (see [`EventKind::as_str`]).
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SnapshotEvent {
    at: f64,
    kind: String,
    text: String,
}

/// The unchanged-progress counters of the shared loop engine (see `spidair_loop::StallTracker`).
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SnapshotStall {
    fingerprint: Option<String>,
    unchanged: u32,
}

impl Extension for PortedExt {
    fn name(&self) -> &'static str {
        "away"
    }

    fn handles(&self, name: EventName) -> bool {
        matches!(
            name,
            EventName::SessionStart
                | EventName::SessionShutdown
                | EventName::MessageEnd
                | EventName::ToolCall
                | EventName::AgentSettled
                | EventName::Input
        )
    }

    fn on_event(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        self.load(cx);
        match event.name {
            EventName::SessionStart => self.session_start(cx),
            EventName::MessageEnd => self.message_end(event, cx),
            EventName::ToolCall => self.tool_call(event),
            EventName::AgentSettled => self.agent_settled(event, cx),
            EventName::Input => self.input(event, cx),
            // `pi.on("session_shutdown", () => stopWatchdog())` is also a no-op here: the timer part is HOST-READ (README.md).
            _ => Value::Null,
        }
    }

    /// Runs the handler of command `name` (`pi.registerCommand`) with `args`. `None` is no answer: the `afk` handler
    /// returns nothing. Unknown names are not dispatched (the Node replay records an error effect for them; no
    /// scenario has one).
    fn command(&mut self, name: &str, args: &str, cx: &mut Cx<'_>) -> Option<Value> {
        self.load(cx);
        if name == "afk" {
            self.afk_command(args, Activation::CommandLine, cx);
        } else if name == AFK_INLINE_COMMAND {
            self.afk_command(args, Activation::InlineToken, cx);
        }
        None
    }

    /// The `afk` tool (`pi.registerTool`): name, label, description, prompt snippet and schema, so the model's habit
    /// of calling `afk` carries over.
    fn tools(&self) -> Vec<Value> {
        vec![Self::afk_tool_definition()]
    }

    /// The `afk` tool's `execute`: turns away mode on and answers with the rules, as Node's tool does.
    fn call_tool(&mut self, name: &str, call: &ToolCall<'_>, cx: &mut Cx<'_>) -> Option<Value> {
        if name != "afk" {
            return None;
        }
        self.load(cx);
        // Node's `p.note` is passed to `turnOn`, which stores it and never reads it; the port does the same.
        let _ = call.args;
        Some(self.afk_tool(cx))
    }

    /// `todoNow(ctx)`: the session's task list, read by the host from the session branch (HOST-READ 1 in README.md).
    fn set_todo_list(&mut self, list: &Value) {
        self.todo = todo_from_json(list);
    }

    fn set_away_latch(&mut self, latch: Arc<AtomicBool>) {
        self.away_latch = Some(latch);
        self.publish_away();
    }

    /// The host's timer: one watchdog look while away (HOST-READ 2 in README.md).
    fn tick(&mut self, cx: &mut Cx<'_>) {
        PortedExt::tick(self, cx);
    }

    /// The away state the engine carries into a new build: away is the same run across a restart, so the report at the
    /// end counts the work of both engines (see [`PortedExt::carried_state`]).
    fn carried_state(&self) -> Option<Value> {
        PortedExt::carried_state(self)
    }

    fn restore_carried(&mut self, state: &Value) {
        PortedExt::restore_carried(self, state);
    }

    fn set_session(&mut self, session: &Value) {
        self.watch_cwd = session.get("cwd").and_then(Value::as_str).map(str::to_owned);
    }

    fn set_running_jobs(&mut self, jobs: &[RunningJob]) {
        self.running_jobs = jobs.to_vec();
    }

    fn set_usage_waiting(&mut self, waiting: bool) {
        self.usage_waiting = waiting;
    }

    fn note(&mut self, kind: &str, text: &str, cx: &mut Cx<'_>) {
        self.host_note(kind, text, cx);
    }
}

#[cfg(test)]
mod tests;
