//! Port of `extensions/herdr/index.ts` (with `reporter.ts`, in `reporter.rs`, `agents.rs` and `platform.rs`). Reports
//! spidair state, resume command and presentation to herdr, and writes the pane file the sesync bridge reads.
//!
//! Inside herdr only (`HERDR_ENV=1`, `HERDR_BIN_PATH`, `HERDR_PANE_ID`). Outside it the extension has no handlers, and
//! the host does not register it in rpc mode (a subagent child has no pane of its own).
//!
//! Host reads and calls that spidair-ext cannot give yet are marked `HOST-READ:` and listed in README.md.
//! Herdr commands are `Effect::RunProcess` (the host runs them in push order). The `setTimeout` of the trailing
//! metadata report is `tick()`: the host calls it about once a second. Pane files are written by `platform.rs`.
//!
//! `spoken.rs` follows the answer to a spoken message; its spoken line goes to a second file of the pane.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod agents;
mod platform;
mod reporter;
mod spoken;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension};

pub use agents::{AgentRow, format_agents, parse_agents, percent_of};
use reporter::{
    AgentState, HerdrEnv, Metadata, PaneRecord, clean, herdr_env, metadata_args, pane_dir_for, pane_file_name,
    record_json, release_args, resume_argv, session_args, spoken_dir_for, state_args,
};
use spoken::{Record, Spoken, Todo};

/// Milliseconds on a clock (`Date.now`). The wall clock by default; tests and the host may pass their own.
pub type Clock = Box<dyn Fn() -> u64 + Send>;

/// Kill timeout of one herdr command (`timeoutMs`).
const TIMEOUT_MS: u64 = 2000;
/// Presentation throttle (`metadataIntervalMs`).
const META_INTERVAL_MS: u64 = 5000;
/// Characters of a prompt title or of the first prompt.
const TITLE_MAX: usize = 60;

/// What the host knows about the session. The TypeScript reads `ctx.sessionManager`, `ctx.model` and
/// `pi.getSessionName()` directly; the host sets this before each dispatch (HOST-READ).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostInfo {
    /// `ctx.sessionManager.getSessionId()`.
    pub session_id: Option<String>,
    /// `ctx.sessionManager.getSessionFile()`, empty or absent when there is none.
    pub session_file: Option<String>,
    /// `ctx.model` as `provider/id`.
    pub model: Option<String>,
    /// `pi.getSessionName()`.
    pub session_name: Option<String>,
}

/// The ported `herdr` extension. Register it with `Registry::register(Box::new(PortedExt::default()))`.
pub struct PortedExt {
    /// Present only inside herdr. Without it no handler is subscribed and nothing is sent.
    herdr: Option<HerdrEnv>,
    /// Where pane files go (`paneDirFor`); `None` when the environment has neither `XDG_STATE_HOME` nor `HOME`.
    pane_dir: Option<PathBuf>,
    /// Where the spoken lines go (`spoken_dir_for`).
    spoken_dir: Option<PathBuf>,
    /// The answer to the last spoken message.
    spoken: Spoken,
    /// The pid a pane file names (`process.pid`).
    pid: u32,
    /// `Date.now`, in milliseconds.
    clock: Clock,
    /// What the operating system says about a pid, for the owner check of a pane file (tests inject their own).
    process: Box<dyn Fn(u32) -> platform::Process + Send>,
    /// The host's view of the session, refreshed before each dispatch.
    host: HostInfo,
    /// `sessionId`, `sessionFile` and `model` as the handlers keep them (set at session start and on a session switch,
    /// `model` changed by `model_select`).
    session_id: Option<String>,
    session_file: Option<String>,
    model: Option<String>,
    /// The session the last `pane report-agent-session` named (`id|file`), so an unchanged session is not sent again.
    last_session: Option<String>,
    /// The last value handed to `makeSeq`.
    seq_last: u64,
    /// `runActive`: an agent run is going on.
    run_active: bool,
    /// Present when the host says when the session waits for the operator (`defer_idle`): a settled run alone is then
    /// not `idle`.
    watched: Option<Watched>,
    /// `promptOpen`: how many blocking UI prompts are open.
    prompt_open: usize,
    /// `promptTitle`: the cleaned title of the outermost open prompt.
    prompt_title: Option<String>,
    /// `firstPrompt`: the cleaned first non-blank user input, the title fallback.
    first_prompt: Option<String>,
    /// `ctxPct` and `cachePct`, from the bus.
    ctx_pct: Option<f64>,
    cache_pct: Option<f64>,
    /// `lastSent`: the key of the last state report, so unchanged states are not sent again.
    last_sent: Option<String>,
    /// `lastMetaAt`: when the last metadata report left; `None` before the first.
    last_meta_at: Option<u64>,
    /// The due time of the trailing metadata report (the `setTimeout` of `sendMeta`), `None` when none is armed.
    meta_due: Option<u64>,
    /// `stopped`: set on shutdown, cleared on the next session start.
    stopped: bool,
}

/// What the port keeps for a host that watches for quiet.
#[derive(Debug, Default)]
struct Watched {
    /// The host's last verdict; a new run resets it to `false`. `None` while a held start waits for the first one.
    quiet: Option<bool>,
    /// The next session start follows a restart: it claims no state before the host's first verdict.
    hold_start: bool,
    /// A session report was kept back with the state, and follows the first state report.
    session_held: bool,
}

impl Watched {
    /// Whether a held start still waits for the host's first verdict.
    fn undecided(&self) -> bool {
        self.quiet.is_none()
    }
}

/// Wall-clock milliseconds since the Unix epoch (`Date.now`).
pub fn wall_clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl PortedExt {
    /// Builds the extension from the environment getter `get` (as `herdrEnv(process.env)`), the process id and a clock.
    pub fn new(get: impl Fn(&str) -> Option<String>, pid: u32, clock: Clock) -> Self {
        Self {
            herdr: herdr_env(&get),
            pane_dir: pane_dir_for(&get),
            spoken_dir: spoken_dir_for(&get),
            spoken: Spoken::default(),
            pid,
            clock,
            process: Box::new(platform::process),
            host: HostInfo::default(),
            session_id: None,
            session_file: None,
            model: None,
            last_session: None,
            seq_last: 0,
            run_active: false,
            watched: None,
            prompt_open: 0,
            prompt_title: None,
            first_prompt: None,
            ctx_pct: None,
            cache_pct: None,
            last_sent: None,
            last_meta_at: None,
            meta_due: None,
            stopped: false,
        }
    }

    /// Replaces the host's view of the session. Call it before each dispatch (HOST-READ).
    pub fn set_host(&mut self, info: HostInfo) {
        self.host = info;
    }

    /// Sends `pane report-agent-session` when the session id or file changed, then writes the pane file. Called at
    /// session start and on every session switch.
    fn adopt_session(&mut self, cx: &mut Cx<'_>) {
        let todo = self.spoken.forget();
        self.write_spoken(todo);
        self.session_id = self.host.session_id.clone().filter(|s| !s.is_empty());
        self.session_file = self.host.session_file.clone().filter(|s| !s.is_empty());
        self.report_session(cx);
        self.write_pane_file(cx);
    }

    /// `pane report-agent-session`: the session id and file, with the resume command. Needs a session id; sent once
    /// per distinct session.
    fn report_session(&mut self, cx: &mut Cx<'_>) {
        let Some(pane) = self.pane().filter(|_| !self.stopped) else {
            return;
        };
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        // herdr refuses a session report from a reporter that does not hold the pane, and only a state report takes it.
        // With the state held back at a start, the session follows the first one (see `report_state`).
        if self.last_sent.is_none()
            && let Some(watched) = self.watched.as_mut().filter(|w| w.undecided())
        {
            watched.session_held = true;
            return;
        }
        let file = self.session_file.clone();
        let key = format!("{session_id}|{}", file.as_deref().unwrap_or(""));
        if self.last_session.as_deref() == Some(key.as_str()) {
            return;
        }
        self.last_session = Some(key);
        let resume = resume_argv(&session_id, self.model.as_deref());
        let seq = self.next_seq();
        let args = session_args(&pane, seq, &session_id, file.as_deref(), resume.as_deref());
        self.run_herdr(args, cx);
    }

    /// Fires the trailing metadata report when its window has ended. The host calls this about once a second
    /// (replaces the `setTimeout` of `sendMeta`).
    pub fn tick(&mut self, cx: &mut Cx<'_>) {
        if let Some(due) = self.meta_due
            && (self.clock)() >= due
        {
            self.meta_due = None;
            self.send_meta(true, cx);
        }
        let todo = self.spoken.tick((self.clock)());
        self.write_spoken(todo);
    }

    /// Delivers one `pi.events` bus message (`spidair:ctx` or `spidair:cache-stats`). Other channels are ignored.
    pub fn on_bus(&mut self, channel: &str, data: &Value, cx: &mut Cx<'_>) {
        if self.herdr.is_none() {
            return;
        }
        match channel {
            "spidair:ctx" => {
                if let Some(pct) = percent_of(data) {
                    self.ctx_pct = Some(pct);
                    self.send_meta(false, cx);
                }
            }
            "spidair:cache-stats" => {
                if let Some(pct) = percent_of(data) {
                    self.cache_pct = Some(pct);
                    self.send_meta(false, cx);
                }
            }
            _ => {}
        }
    }

    /// The pane id, when inside herdr.
    fn pane(&self) -> Option<String> {
        self.herdr.as_ref().map(|env| env.pane.clone())
    }

    /// Queues one herdr command for the host to run.
    fn run_herdr(&self, args: Vec<String>, cx: &mut Cx<'_>) {
        if let Some(env) = &self.herdr {
            cx.effects.push(Effect::RunProcess {
                program: env.bin.clone(),
                args,
                env: env.env.clone(),
                timeout_ms: TIMEOUT_MS,
            });
        }
    }

    /// Strictly increasing millisecond sequence numbers for `--seq` (`makeSeq`).
    fn next_seq(&mut self) -> u64 {
        let now = (self.clock)();
        self.seq_last = now.max(self.seq_last.saturating_add(1));
        self.seq_last
    }

    /// `blocked` while a dialog is open, otherwise `working` during a run or while the host says more work is coming,
    /// otherwise `idle`. Herdr's `working` to `idle` is what notifies the operator, so `idle` means it is their turn.
    fn state_now(&self) -> AgentState {
        if self.prompt_open > 0 {
            AgentState::Blocked
        } else if self.run_active || self.watched.as_ref().is_some_and(|w| w.quiet == Some(false)) {
            AgentState::Working
        } else {
            AgentState::Idle
        }
    }

    /// Sends the state on change only, unless `force`. A change in model or session sends the resume command too.
    fn report_state(&mut self, force: bool, cx: &mut Cx<'_>) {
        let Some(pane) = self.pane().filter(|_| !self.stopped) else {
            return;
        };
        let state = self.state_now();
        // A restarted engine may be about to continue the run: an `idle` before the host's first verdict would notify.
        if state == AgentState::Idle && self.watched.as_ref().is_some_and(Watched::undecided) {
            return;
        }
        let message = (state == AgentState::Blocked)
            .then(|| format!("waiting: {}", self.prompt_title.as_deref().unwrap_or("decision")));
        let key = format!(
            "{}|{}|{}|{}",
            state.as_str(),
            message.as_deref().unwrap_or(""),
            self.session_id.as_deref().unwrap_or(""),
            self.model.as_deref().unwrap_or("")
        );
        if !force && self.last_sent.as_deref() == Some(key.as_str()) {
            return;
        }
        self.last_sent = Some(key);
        let resume = self
            .session_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|s| resume_argv(s, self.model.as_deref()));
        let seq = self.next_seq();
        let args = state_args(&pane, state, seq, message.as_deref(), resume.as_deref());
        self.run_herdr(args, cx);
        if self
            .watched
            .as_mut()
            .is_some_and(|w| std::mem::take(&mut w.session_held))
        {
            self.report_session(cx);
        }
    }

    /// Presentation only. Throttled to one report per `META_INTERVAL_MS`; a trailing report is armed for the end of
    /// the window (see `tick`).
    fn send_meta(&mut self, force: bool, cx: &mut Cx<'_>) {
        let Some(pane) = self.pane() else {
            return;
        };
        if self.stopped || self.session_id.as_deref().is_none_or(str::is_empty) {
            return;
        }
        let now = (self.clock)();
        if !force
            && let Some(last) = self.last_meta_at
            && now.saturating_sub(last) < META_INTERVAL_MS
        {
            // inside the window: arm the trailing report at its end, once
            self.meta_due.get_or_insert(last + META_INTERVAL_MS);
            return;
        }
        self.meta_due = None;
        self.last_meta_at = Some(now);
        let title = self
            .host
            .session_name
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| self.first_prompt.clone());
        let display = format!("spidair: {}", self.model.as_deref().unwrap_or("no model"));
        let seq = self.next_seq();
        let args = metadata_args(&Metadata {
            pane: &pane,
            seq,
            title: title.as_deref(),
            display_agent: &display,
            ctx_pct: self.ctx_pct,
            cache_pct: self.cache_pct,
        });
        self.run_herdr(args, cx);
    }

    fn session_start(&mut self, cx: &mut Cx<'_>) {
        self.stopped = false;
        self.last_session = None;
        self.model = self.host.model.clone();
        self.run_active = false;
        if let Some(watched) = &mut self.watched {
            let held = std::mem::take(&mut watched.hold_start);
            watched.quiet = (!held).then_some(true);
            if held {
                self.last_sent = None;
            }
        }
        self.prompt_open = 0;
        self.prompt_title = None;
        self.adopt_session(cx);
        self.report_state(true, cx);
        self.send_meta(true, cx);
    }

    /// The conversation moved to another session file (`/new`, `/fork`, `/clone`, `/resume`, `/tree`): the new session
    /// is reported, and the state too, since its resume command changed.
    fn session_switch(&mut self, cx: &mut Cx<'_>) {
        if self.stopped {
            return;
        }
        self.adopt_session(cx);
        self.report_state(false, cx);
    }

    /// Writes this pane's record for the sesync bridge when there is a pane directory and a session. Without a session
    /// the record of the previous one is removed, so the bridge never maps the pane to a conversation it left. A pane
    /// file that a live spidair other than this one wrote is left alone, and that is logged, not shown. A record of a
    /// dead pid, or of a pid now used by another program, is replaced silently.
    fn write_pane_file(&self, cx: &mut Cx<'_>) {
        let (Some(env), Some(dir)) = (&self.herdr, &self.pane_dir) else {
            return;
        };
        let file = pane_file_name(&env.pane);
        if let Some(owner) = platform::live_foreign_owner(dir, &file, self.pid, &*self.process) {
            cx.effects.push(Effect::Log {
                message: format!(
                    "pane file of {} is kept: live pid {owner} wrote it, this pid {} does not replace it",
                    env.pane, self.pid
                ),
            });
            return;
        }
        let Some(session_id) = self.session_id.as_deref() else {
            platform::remove_pane_file(dir, &file);
            return;
        };
        let record = PaneRecord {
            pane: &env.pane,
            pid: self.pid,
            session_id,
            session_file: self.session_file.as_deref(),
        };
        platform::write_pane_file(dir, &file, self.pid, &record_json(&record));
    }

    /// Brings the pane's file of spoken lines up to date. It holds words of the conversation, so only the user reads it.
    fn write_spoken(&self, todo: Todo) {
        let (Some(env), Some(dir)) = (&self.herdr, &self.spoken_dir) else {
            return;
        };
        let file = pane_file_name(&env.pane);
        match (todo, self.spoken.turn(), self.session_id.as_deref()) {
            (Todo::Nothing, ..) => {}
            (Todo::Write, Some((turn, lines)), Some(session_id)) => {
                let record = Record {
                    v: 1,
                    pane: &env.pane,
                    pid: self.pid,
                    session_id,
                    turn,
                    lines,
                    updated_at: (self.clock)(),
                };
                platform::write_private_file(dir, &file, self.pid, &record_json(&record));
            }
            _ => platform::remove_pane_file_of_pid(dir, &file, self.pid),
        }
    }

    /// Herdr keeps the pane's release for quit only: other reasons start a new session that reports itself.
    fn session_shutdown(&mut self, payload: &Value, cx: &mut Cx<'_>) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.meta_due = None;
        let todo = self.spoken.forget();
        self.write_spoken(todo);
        if payload.get("reason").and_then(Value::as_str) != Some("quit") {
            return;
        }
        let Some(pane) = self.pane() else {
            return;
        };
        if let Some(dir) = &self.pane_dir {
            platform::remove_pane_file_of_pid(dir, &pane_file_name(&pane), self.pid);
        }
        let seq = self.next_seq();
        self.run_herdr(release_args(&pane, seq), cx);
    }

    fn ui_prompt_start(&mut self, payload: &Value, cx: &mut Cx<'_>) {
        self.prompt_open += 1;
        self.prompt_title = payload
            .get("title")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(|t| clean(t, TITLE_MAX));
        self.report_state(false, cx);
    }

    fn ui_prompt_end(&mut self, cx: &mut Cx<'_>) {
        self.prompt_open = self.prompt_open.saturating_sub(1);
        if self.prompt_open == 0 {
            self.prompt_title = None;
        }
        self.report_state(false, cx);
    }

    /// The first non-blank text of the user's input becomes the title fallback.
    fn input(&mut self, payload: &Value, cx: &mut Cx<'_>) {
        self.spoken.input(payload["text"].as_str().unwrap_or_default());
        if self.first_prompt.is_some() {
            return;
        }
        let text = payload.get("text").and_then(Value::as_str).unwrap_or_default();
        if text.trim().is_empty() {
            return;
        }
        self.first_prompt = Some(clean(text, TITLE_MAX));
        self.send_meta(false, cx);
    }

    /// A tool call starts or ends during a run. The state is sent again even when unchanged: herdr can drop the
    /// authority of a reporter it cannot identify while the pane's foreground is not the agent, and no timer runs
    /// between events, so the next tool boundary is the one place the report comes back. The metadata is throttled.
    fn tool_boundary(&mut self, cx: &mut Cx<'_>) {
        if self.run_active {
            self.report_state(true, cx);
        }
        self.send_meta(false, cx);
    }

    fn model_select(&mut self, payload: &Value, cx: &mut Cx<'_>) {
        self.model = payload.get("model").filter(|m| m.is_object()).map(model_label);
        self.report_state(false, cx);
        self.send_meta(false, cx);
    }
}

/// `provider/id` of a model object; a missing part reads `undefined`, as the TypeScript template does.
fn model_label(model: &Value) -> String {
    let part = |key: &str| match model.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "undefined".to_string(),
    };
    format!("{}/{}", part("provider"), part("id"))
}

impl Default for PortedExt {
    fn default() -> Self {
        Self::new(
            |key| std::env::var(key).ok(),
            std::process::id(),
            Box::new(wall_clock_ms),
        )
    }
}

impl Extension for PortedExt {
    fn name(&self) -> &'static str {
        "herdr"
    }

    fn handles(&self, name: EventName) -> bool {
        self.herdr.is_some()
            && matches!(
                name,
                EventName::SessionStart
                    | EventName::SessionShutdown
                    | EventName::SessionSwitch
                    | EventName::AgentStart
                    | EventName::AgentSettled
                    | EventName::ToolExecutionStart
                    | EventName::ToolExecutionEnd
                    | EventName::UiPromptStart
                    | EventName::UiPromptEnd
                    | EventName::Input
                    | EventName::ModelSelect
                    | EventName::MessageStart
                    | EventName::MessageUpdate
                    | EventName::MessageEnd
            )
    }

    fn defer_idle(&mut self, hold_start: bool) -> bool {
        self.watched = self.herdr.is_some().then(|| Watched {
            hold_start,
            ..Watched::default()
        });
        self.watched.is_some()
    }

    fn set_quiet(&mut self, quiet: bool, cx: &mut Cx<'_>) {
        let Some(watched) = &mut self.watched else {
            return;
        };
        watched.quiet = Some(quiet);
        self.report_state(false, cx);
    }

    fn set_session(&mut self, session: &Value) {
        self.host.session_id = session.get("id").and_then(Value::as_str).map(str::to_owned);
        self.host.session_file = session.get("file").and_then(Value::as_str).map(str::to_owned);
        if let Some(model) = session.get("model").and_then(Value::as_str).filter(|m| !m.is_empty()) {
            self.host.model = Some(model.to_owned());
        }
    }

    fn on_event(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        if self.herdr.is_none() {
            return Value::Null;
        }
        match event.name {
            EventName::SessionStart => self.session_start(cx),
            EventName::SessionShutdown => self.session_shutdown(&event.payload, cx),
            EventName::SessionSwitch => self.session_switch(cx),
            EventName::AgentStart => {
                self.run_active = true;
                if let Some(watched) = &mut self.watched {
                    watched.quiet = Some(false);
                }
                self.report_state(false, cx);
            }
            EventName::AgentSettled => {
                self.run_active = false;
                self.report_state(false, cx);
                self.send_meta(false, cx);
            }
            EventName::ToolExecutionStart | EventName::ToolExecutionEnd => self.tool_boundary(cx),
            EventName::UiPromptStart => self.ui_prompt_start(&event.payload, cx),
            EventName::UiPromptEnd => self.ui_prompt_end(cx),
            EventName::Input => self.input(&event.payload, cx),
            EventName::ModelSelect => self.model_select(&event.payload, cx),
            EventName::MessageStart => {
                let todo = self.spoken.message_start(&event.payload["message"], (self.clock)());
                self.write_spoken(todo);
            }
            EventName::MessageUpdate => {
                let todo = self
                    .spoken
                    .message_update(&event.payload["assistantMessageEvent"], (self.clock)());
                self.write_spoken(todo);
            }
            EventName::MessageEnd => {
                let todo = self.spoken.message_end(&event.payload["message"], (self.clock)());
                self.write_spoken(todo);
            }
            _ => {}
        }
        Value::Null
    }
}
