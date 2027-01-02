//! The default-on native extensions, hosted in print mode.
//!
//! [`ExtHost`] holds one [`Registry`] per extension that `ext-builtin` builds and `nativeExtensions.disabled` in
//! `settings.json` does not switch off. Each registry holds one extension, so every effect can be labelled with
//! the extension that asked for it (`[ext <name>] ...`). Agent events are mapped to host events and dispatched in
//! load order; the effects they push are queued and applied by the caller through [`ExtHost::apply`]. The same
//! value is the agent's [`ToolHook`]: the command guard runs first, then the extensions' `tool_call` answers.
//!
//! Effects applied in print and line mode: `notify` (a stderr line), `log` (`spidair.log` only), `send_message` (steer,
//! or start a run when it triggers a turn), `append_entry` (a custom session entry, when a session is open), `abort` and
//! `run_process` (herdr's pane reports, run by `ext_effects`: a failure is logged to `spidair.log`, not shown).
//! `set_status` and `set_widget` are ignored (neither mode has a status line or widget; the line mode has no screen
//! area for them either), and so are the name-only registrations (`register_tool`, `register_command`) and
//! `events_emit` (no consumer of extension events exists yet), and `unsupported`, a replay-parity record the port
//! answers another way. Every other effect (`file_issue`, `send_user_message` in print mode) is noted on stderr as not
//! applied, once per kind per process.
//!
//! The interactive TUI ([`ExtHost::for_tui`]) applies the same effects as print mode, except: `send_user_message`
//! starts a run when idle or queues a follow-up when busy (`Agent::start`, as in rpc mode), and `set_status` goes to
//! the footer's status line through [`Output::set_status`]. `set_widget` is still dropped: the TUI's widget area takes
//! ratatui lines, which this crate does not build.
//!
//! A quarantine notice (see `Registry::take_notices`) is queued with the effects of the dispatch that caused it and
//! shown once on stderr as `[ext] <message>`, in every mode.
//!
//! The rpc host ([`ExtHost::for_rpc`]) applies the same effects, except: `notify`, `set_status` and `set_widget`
//! are dropped (the RPC protocol has no extension UI event, see `docs/engine/rpc.md`), and `send_user_message`
//! starts a run when idle or queues a follow-up when busy (`Agent::start`).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use tokio::runtime::{Handle, RuntimeFlavor};

use serde::Serialize;
use serde_json::{Value, json};
use spidair_agent::{Agent, JobStatus, ToolHook};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Extension, Registry, RunningJob, ToolCall as ExtToolCall};
use spidair_extmgr::{Scanned, builtin_manifests, held_off_by_requires};
use spidair_rpc::system_notice;
use spidair_todo::TodoStore;
use spidair_types::{
    AgentEvent, BoxFuture, ContentBlock, Error, Message, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
    UserMessage,
};

use crate::ext_effects::{Notes, failure_log_line, run_process};
use crate::ext_settings::SettingsFeed;

/// Where applied effects write: the screen (stderr) and the session. Implemented by the print-mode sink and the TUI.
pub trait Output {
    /// One line for the user, on stderr.
    fn note(&mut self, line: &str);
    /// Appends a custom entry of `entry_type` with `data` to the session. Does nothing without a session.
    fn append_entry(&mut self, entry_type: &str, data: Value) -> Result<()>;
    /// Sets the status entry `key` to `text`, or clears it for `None`. Only the TUI has a status line; others drop it.
    fn set_status(&mut self, _key: &str, _text: Option<&str>) {}
}

/// One queued item, in push order: an effect with the name of the extension that asked for it, or a notice.
pub(crate) enum Queued {
    Effect { extension: String, effect: Effect },
    Notice(String),
}

/// One default-on extension and its registry.
struct Slot {
    name: String,
    registry: Registry,
}

/// Which host runs the extensions: decides how `notify`, `send_user_message`, `set_status` and the not-applied notes
/// are handled.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Print,
    Rpc,
    Tui,
}

/// The extensions of one run (print, line or rpc: the default-on ones, then the user ones), and the agent's tool hook.
pub struct ExtHost {
    /// The command guard, which runs before any extension sees a tool call.
    guard: Arc<dyn ToolHook>,
    mode: Mode,
    slots: Mutex<Vec<Slot>>,
    pub(crate) pending: Mutex<Vec<Queued>>,
    /// The notes already written this process, so each unapplied kind is shown once.
    notes: Mutex<Notes>,
    /// The session's task list, once the host hands it over (`set_todo_store`): delivered to the extensions before each
    /// event, since an extension cannot read the session branch itself.
    todo: Mutex<Option<TodoStore>>,
    /// The settings the extensions are handed (`None` for a host built without an agent directory).
    settings: Mutex<Option<SettingsFeed>>,
    /// The session's id and file as the extensions read them (`Extension::set_session`), delivered before each event.
    session: Mutex<Value>,
    /// Shows the timer's notices on the screen (`set_timer_notices`, the TUI); `None` in print, line and rpc modes.
    timer_notices: Mutex<Option<spidair_agent::Notifier>>,
}

impl ExtHost {
    /// The extensions of `ext-builtin` except those named in `disabled`, then the user extensions `extra` in the
    /// order given, except those named in `disabled` too. A name in `disabled` that is neither default-on nor a user
    /// extension is reported on stderr once and otherwise ignored. A user extension whose name is a built-in's or
    /// another user extension's is reported and not dispatched.
    pub fn new(guard: Arc<dyn ToolHook>, disabled: &[String], extra: Vec<Box<dyn Extension>>) -> Self {
        Self::with_mode(guard, disabled, &Value::Null, extra, Mode::Print)
    }

    /// [`ExtHost::new`] for the rpc host: the same extensions, with the rpc rules of the module docs.
    pub fn for_rpc(guard: Arc<dyn ToolHook>, disabled: &[String], extra: Vec<Box<dyn Extension>>) -> Self {
        Self::with_mode(guard, disabled, &Value::Null, extra, Mode::Rpc)
    }

    /// [`ExtHost::new`] for the interactive TUI, with the TUI rules of the module docs.
    pub fn for_tui(guard: Arc<dyn ToolHook>, disabled: &[String], extra: Vec<Box<dyn Extension>>) -> Self {
        Self::with_mode(guard, disabled, &Value::Null, extra, Mode::Tui)
    }

    #[expect(
        clippy::print_stderr,
        reason = "construction of the extension host, before any screen opens (startup of every mode)"
    )]
    fn with_mode(
        guard: Arc<dyn ToolHook>,
        disabled: &[String],
        saved: &Value,
        extra: Vec<Box<dyn Extension>>,
        mode: Mode,
    ) -> Self {
        // herdr reports the pane its process runs in. Only modes with a terminal pane of their own have one: an rpc
        // child (a subagent) inherits its parent's HERDR_* variables and would report and release the parent's pane.
        let mut disabled = disabled.to_vec();
        if mode == Mode::Rpc {
            disabled.push("herdr".to_owned());
        }
        // An extension whose `requires` is not met is not dispatched either.
        let held = held_off_by_requires(
            &builtin_manifests(),
            USER_MANIFESTS.get().map_or(&[], Vec::as_slice),
            &disabled,
            &crate::ext_cli::host_version(),
        );
        // The unknown names are the config's, so they are counted before the held ones join `disabled`.
        let extra_names: Vec<&str> = extra.iter().map(|e| e.name()).collect();
        let unknown: Vec<String> = ext_builtin::unknown_names(&disabled)
            .into_iter()
            .filter(|name| !extra_names.contains(&name.as_str()))
            .collect();
        for (id, why) in held {
            eprintln!("[ext] {id} {why}: not loaded");
            disabled.push(id);
        }
        if !unknown.is_empty() {
            eprintln!(
                "[ext] unknown extension in nativeExtensions.disabled (ignored): {}",
                unknown.join(", ")
            );
        }
        let mut taken: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        let mut slots: Vec<Slot> = ext_builtin::builtin_extensions(&disabled, saved)
            .into_iter()
            .map(slot)
            .collect();
        for extension in extra {
            let name = extension.name().to_owned();
            if disabled.contains(&name) {
                continue;
            }
            if taken.contains(&name) {
                eprintln!("[ext] user extension {name} has the name of another extension (not dispatched)");
                continue;
            }
            taken.push(name);
            slots.push(slot(extension));
        }
        Self {
            guard,
            mode,
            slots: Mutex::new(slots),
            pending: Mutex::new(Vec::new()),
            notes: Mutex::new(Notes::default()),
            todo: Mutex::new(None),
            settings: Mutex::new(None),
            timer_notices: Mutex::new(None),
            session: Mutex::new(json!({"id": null, "file": null})),
        }
    }

    /// The extensions of `mode` as the `nativeExtensions` of `agent_dir`'s `settings.json` wants them: which are off, and the
    /// settings `spidair ext` and the Settings tab saved for each.
    fn with_saved(
        guard: Arc<dyn ToolHook>,
        agent_dir: &Path,
        extra: Vec<Box<dyn Extension>>,
        mode: Mode,
    ) -> Result<Self> {
        let disabled = disabled_from_settings(agent_dir)?;
        let settings = settings_json(agent_dir)?;
        let saved = settings.pointer("/nativeExtensions/settings").unwrap_or(&Value::Null);
        Ok(Self::with_mode(guard, &disabled, saved, extra, mode))
    }

    /// The extensions for the agent directory `agent_dir`: `nativeExtensions.disabled` and the extensions' saved settings are read from its
    /// `settings.json`.
    pub fn from_settings(guard: Arc<dyn ToolHook>, agent_dir: &Path, extra: Vec<Box<dyn Extension>>) -> Result<Self> {
        Ok(Self::with_saved(guard, agent_dir, extra, Mode::Print)?.with_settings(agent_dir))
    }

    /// [`ExtHost::from_settings`] for the interactive TUI.
    pub fn tui_from_settings(
        guard: Arc<dyn ToolHook>,
        agent_dir: &Path,
        extra: Vec<Box<dyn Extension>>,
    ) -> Result<Self> {
        Ok(Self::with_saved(guard, agent_dir, extra, Mode::Tui)?.with_settings(agent_dir))
    }

    /// [`ExtHost::from_settings`] for the rpc host.
    pub fn rpc_from_settings(
        guard: Arc<dyn ToolHook>,
        agent_dir: &Path,
        extra: Vec<Box<dyn Extension>>,
    ) -> Result<Self> {
        Ok(Self::with_saved(guard, agent_dir, extra, Mode::Rpc)?.with_settings(agent_dir))
    }

    /// Hands the extensions their settings from `agent_dir` now, and on each change before the next call into them.
    fn with_settings(self, agent_dir: &Path) -> Self {
        *lock(&self.settings) = Some(SettingsFeed::new(agent_dir));
        self.feed_settings(&mut lock(&self.slots));
        self
    }

    fn feed_settings(&self, slots: &mut [Slot]) {
        let Some(feed) = lock(&self.settings)
            .as_mut()
            .map(|feed| feed.changes(slots.iter().map(|s| s.name.as_str())))
        else {
            return;
        };
        for (name, settings) in feed {
            if let Some(slot) = slots.iter_mut().find(|s| s.name == name) {
                slot.registry.set_settings(&settings);
            }
        }
    }

    /// Delivers `name` with `payload` to every extension that handles it, in load order. Answers are returned
    /// with the extension name; the effects are queued for [`ExtHost::apply`].
    ///
    /// A handler runs as long as it likes, so it does not run as one of the runtime's workers: held by one, the worker
    /// kept the tasks only it could wake, and the agent's wait for a slow subscriber did not end after its 2 s but with
    /// the handler. Not for the one event per token, where the hand-over would cost more than it gives.
    pub fn emit(&self, name: EventName, payload: Value) -> Vec<(String, Value)> {
        match Handle::try_current().map(|runtime| runtime.runtime_flavor()) {
            Ok(RuntimeFlavor::MultiThread) if name != EventName::MessageUpdate => {
                tokio::task::block_in_place(|| self.dispatch(name, payload))
            }
            _ => self.dispatch(name, payload),
        }
    }

    fn dispatch(&self, name: EventName, payload: Value) -> Vec<(String, Value)> {
        let event = HostEvent::new(name, payload);
        let todo = self.todo_list();
        let session = lock(&self.session).clone();
        let mut answers = Vec::new();
        let mut fresh = Vec::new();
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        for slot in slots.iter_mut() {
            if let Some(list) = &todo {
                slot.registry.set_todo_list(list);
            }
            slot.registry.set_session(&session);
            answers.extend(slot.registry.dispatch(&event));
            fresh.extend(slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
                extension: slot.name.clone(),
                effect,
            }));
            fresh.extend(
                slot.registry
                    .take_notices()
                    .into_iter()
                    .map(|notice| Queued::Notice(notice.message)),
            );
        }
        drop(slots);
        lock(&self.pending).extend(fresh);
        answers
    }

    /// Gives the extensions the session's id and file (`None` when the run has no session file), before each event. The
    /// herdr port reports them to herdr: the pane file and the resume command read them. The model stays as
    /// [`ExtHost::set_agent_model`] left it.
    pub fn set_session(&self, session: Option<(&str, &Path)>) {
        let mut slot = lock(&self.session);
        let (id, file) = session.unzip();
        slot["id"] = json!(id);
        slot["file"] = json!(file.map(Path::to_string_lossy));
    }

    /// Gives the extensions the away latch (`Extension::set_away_latch`): set while away mode is on, read by the command
    /// guard, which then refuses its questions instead of asking.
    pub fn set_away_latch(&self, latch: &Arc<AtomicBool>) {
        for slot in lock(&self.slots).iter_mut() {
            slot.registry.set_away_latch(latch);
        }
    }

    /// Gives the extensions the agent's model as `provider/id`, with the session (the herdr port reports it as the
    /// pane's display name), and its working directory (away watches the commits there). Call it after
    /// [`ExtHost::set_session`] and when one of them changes.
    pub fn set_agent_model(&self, agent: &Agent) {
        let cfg = agent.config();
        let mut session = lock(&self.session);
        session["model"] = json!(format!("{}/{}", cfg.model.provider, cfg.model.id));
        session["cwd"] = json!(cfg.cwd.to_string_lossy());
    }

    /// The session's task list as the extensions read it (`Extension::set_todo_list`), or `None` until the host hands
    /// one over. Node's extensions read the same list from `ctx.sessionManager.getBranch()`.
    fn todo_list(&self) -> Option<Value> {
        lock(&self.todo).as_ref().map(|store| to_json(&store.snapshot()))
    }

    /// Shows the extension timer's notices on the screen from now on, as warnings (the TUI sets it before the timer starts).
    /// Without it they go to stderr.
    pub fn set_timer_notices(&self, show: spidair_agent::Notifier) {
        *lock(&self.timer_notices) = Some(show);
    }

    /// Gives the extensions the session's task list: from now on each event carries it. away reads it to decide whether
    /// planned work can still move (the removed HOST-READ 1 of `crates/ext/away/README.md`).
    pub fn set_todo_store(&self, store: TodoStore) {
        *lock(&self.todo) = Some(store);
    }

    /// The state the extensions keep across a hand-over to a rebuilt binary (`Extension::carried_state`), as an object
    /// of extension name to state: the restart writes it into the session before the `exec`. Empty when none has any.
    pub fn carried_state(&self) -> Value {
        let mut state = serde_json::Map::new();
        for slot in lock(&self.slots).iter_mut() {
            for (name, value) in slot.registry.carried_state() {
                state.insert(name, value);
            }
        }
        Value::Object(state)
    }

    /// Hands the extensions what the engine that handed the session over kept (`restore_carried`, from the session
    /// entry the old engine wrote): an object of extension name to state, as [`ExtHost::carried_state`] made it. A name
    /// no extension has any more is skipped, and so is an extension that was quarantined. What the restore queued is
    /// applied by the next [`ExtHost::apply`] (the session start right after it).
    pub fn restore_state(&self, state: &Value) {
        let Some(state) = state.as_object() else {
            return;
        };
        let mut fresh = Vec::new();
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        for slot in slots.iter_mut() {
            let Some(value) = state.get(&slot.name) else {
                continue;
            };
            slot.registry.restore_carried(&slot.name, value);
            fresh.extend(slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
                extension: slot.name.clone(),
                effect,
            }));
        }
        lock(&self.pending).extend(fresh);
    }

    /// Tells the extensions what the host itself did (`Extension::note`): away keeps it in its report, and wakes the
    /// agent for a hand-over that failed. What it queued is applied by the next [`ExtHost::apply`].
    pub fn note(&self, kind: &str, text: &str) {
        let mut fresh = Vec::new();
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        for slot in slots.iter_mut() {
            slot.registry.note(kind, text);
            fresh.extend(slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
                extension: slot.name.clone(),
                effect,
            }));
        }
        lock(&self.pending).extend(fresh);
    }

    /// The tools the extensions offer the model, in load order, one [`Tool`] per `Extension::tools` entry. A call runs
    /// in the extension that offers it, and its effects are queued for the next [`ExtHost::apply`].
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        lock(&self.slots)
            .iter()
            .flat_map(|slot| {
                slot.registry
                    .tools()
                    .into_iter()
                    .filter_map(|(extension, spec)| Some((extension, tool_def(&spec)?)))
                    .collect::<Vec<_>>()
            })
            .map(|(extension, def)| {
                Arc::new(ExtTool {
                    extension,
                    definition: def,
                    host: Arc::downgrade(self),
                }) as Arc<dyn Tool>
            })
            .collect()
    }

    /// Runs the tool `name` of extension `extension` with `args` and the session's `cwd`, queueing its effects and
    /// showing its quarantine notices the next time the host applies them. `None` when the extension is gone or no
    /// longer offers that tool.
    fn call_tool(&self, extension: &str, name: &str, args: &Value, cwd: &str) -> Option<ToolOutput> {
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        let slot = slots.iter_mut().find(|slot| slot.name == extension)?;
        let answer = slot.registry.call_tool(name, &ExtToolCall { args, cwd })?;
        let effects = slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
            extension: slot.name.clone(),
            effect,
        });
        let notices = slot
            .registry
            .take_notices()
            .into_iter()
            .map(|notice| Queued::Notice(notice.message));
        lock(&self.pending).extend(effects.chain(notices));
        Some(tool_output(&answer))
    }

    /// Runs the slash command `name` with `args` (`/afk off`): each extension's `Extension::command` gets it, and what
    /// it queued is applied by the next [`ExtHost::apply`].
    pub fn command(&self, name: &str, args: &str) {
        let mut fresh = Vec::new();
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        for slot in slots.iter_mut() {
            // The answers are the extensions' own (`Option<Value>`); an `afk` command answers nothing, it only acts.
            slot.registry.command(name, args);
            fresh.extend(slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
                extension: slot.name.clone(),
                effect,
            }));
            fresh.extend(
                slot.registry
                    .take_notices()
                    .into_iter()
                    .map(|notice| Queued::Notice(notice.message)),
            );
        }
        lock(&self.pending).extend(fresh);
    }

    /// Shows a notice of the extension timer (see [`ExtHost::set_timer_notices`]) and logs it.
    fn timer_notice(&self, text: &str) {
        log_line(text);
        match lock(&self.timer_notices).as_ref() {
            Some(show) => show(text),
            None => crate::wiring::print_notice(text),
        }
    }

    /// Gives the extensions what `agent` waits for now: its running background jobs and its provider. Read when it is needed: away
    /// decides by it whether a settled run is woken by itself, and the last tick can be minutes old.
    fn set_agent_facts(&self, agent: &Agent) {
        let jobs = running_jobs(agent);
        let waiting = agent.request_wait().is_some() || agent.pending_resume().is_some();
        let mut slots = lock(&self.slots);
        self.feed_settings(&mut slots);
        for slot in slots.iter_mut() {
            slot.registry.set_running_jobs(&jobs);
            slot.registry.set_usage_waiting(waiting);
        }
    }

    /// One tick of the extension timer ([`ExtHost::spawn_tick`]): each extension gets `Extension::tick`, and what it
    /// queued is applied at once, because a reminder that starts a turn has nothing else to apply it while the session
    /// is idle. A tick's effects and session entries are dropped: the timer belongs to no mode's screen. What others have
    /// queued (a tool call, an event) is left for the mode's own [`ExtHost::apply`], which can show and save it.
    pub fn tick(&self, agent: &Agent) {
        self.set_agent_facts(agent);
        let mut fresh = Vec::new();
        for slot in lock(&self.slots).iter_mut() {
            slot.registry.tick();
            fresh.extend(slot.registry.take_effects().into_iter().map(|effect| Queued::Effect {
                extension: slot.name.clone(),
                effect,
            }));
            // A quarantine notice of the tick is shown on the screen when there is one, else on stderr.
            for notice in slot.registry.take_notices() {
                self.timer_notice(&format!("[ext {}] {}", notice.extension, notice.message));
            }
        }
        self.apply_batch(fresh, agent, &mut Ticking);
    }

    /// Starts the extension timer: every [`TICK`] each extension gets a tick, and its effects are applied. The task
    /// stops when the host is gone or the runtime shuts down, so a mode that has no watchdogs pays one no-op timer.
    pub fn spawn_tick(self: &Arc<Self>, agent: &Agent) {
        let host = Arc::downgrade(self);
        let agent = agent.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(TICK);
            every.tick().await;
            while let Some(host) = next_tick(&mut every, &host).await {
                host.tick(&agent);
            }
        });
    }

    /// Watches for the moment the session waits for the operator, for the extensions that ask (herdr, whose `idle`
    /// notifies them): until then a settled run does not count. Call it before the session start. `pending` answers for
    /// what the agent does not know (subagent runs, `/loop`). `restarted`: this engine took a session over, so its
    /// start claims no state yet (`Extension::defer_idle`). `asking`: a dialog of the agent's waits for the operator,
    /// which the extensions get as a UI prompt (`ui_prompt_start`, `ui_prompt_end`). Without such an extension nothing
    /// is started. The task stops when the host is gone.
    pub fn watch_quiet(
        self: &Arc<Self>,
        agent: &Agent,
        restarted: bool,
        pending: impl Fn() -> bool + Send + 'static,
        asking: impl Fn() -> bool + Send + 'static,
    ) {
        let mut wanted = false;
        for slot in lock(&self.slots).iter_mut() {
            wanted |= slot.registry.defer_idle(restarted);
        }
        if !wanted {
            return;
        }
        tokio::spawn(watch_until_gone(Arc::downgrade(self), agent.clone(), pending, asking));
    }

    /// Gives the extensions the verdict of [`ExtHost::watch_quiet`] and runs what they ask at once. Print mode calls it
    /// with `true` when its jobs are done, before the session ends.
    pub(crate) fn set_quiet(&self, quiet: bool) {
        self.run_now(|registry| registry.set_quiet(quiet));
    }

    /// A dialog of the agent's opened or closed (see [`ExtHost::watch_quiet`]).
    fn set_asking(&self, asking: bool) {
        let event = if asking {
            HostEvent::new(EventName::UiPromptStart, json!({"title": "your answer"}))
        } else {
            HostEvent::new(EventName::UiPromptEnd, json!({}))
        };
        self.run_now(|registry| {
            registry.dispatch(&event);
        });
    }

    /// Calls `deliver` on each extension and runs the processes it asked for at once: the watcher's calls come while
    /// no agent event is there to apply them. Anything else waits for the mode that can show it.
    fn run_now(&self, mut deliver: impl FnMut(&mut Registry)) {
        let mut run = Vec::new();
        for slot in lock(&self.slots).iter_mut() {
            deliver(&mut slot.registry);
            run.extend(
                slot.registry
                    .take_effects()
                    .into_iter()
                    .map(|effect| (slot.name.clone(), effect)),
            );
        }
        for (extension, effect) in run {
            match effect {
                Effect::RunProcess {
                    program,
                    args,
                    env,
                    timeout_ms,
                } => run_logged(&extension, &program, &args, &env, timeout_ms),
                effect => lock(&self.pending).push(Queued::Effect { extension, effect }),
            }
        }
    }

    /// Maps one agent event to the host events the default-on extensions subscribe to, and delivers them.
    /// `agent_settled` is the agent's own event (see [`AgentEvent::AgentSettled`]), so every host that delivers all
    /// events delivers the same settle as its `agent_end`.
    pub fn on_agent_event(&self, agent: &Agent, event: &AgentEvent) {
        match event {
            AgentEvent::AgentStart => {
                self.emit(EventName::AgentStart, json!({}));
            }
            AgentEvent::TurnEnd { message, tool_results } => {
                self.emit(
                    EventName::TurnEnd,
                    json!({"message": to_json(message), "toolResults": to_json(tool_results)}),
                );
            }
            AgentEvent::MessageStart { message } => {
                // Pi's `before_agent_start`, in every mode: each user message as it joins the conversation, whoever sent it. An
                // extension's own steer comes this way too, so the extension can tell it from the user's.
                if let Message::User(user) = message.as_ref() {
                    self.emit(
                        EventName::BeforeAgentStart,
                        json!({"prompt": user.content.text(), "messageType": "user"}),
                    );
                }
                self.emit(EventName::MessageStart, json!({"message": to_json(message)}));
            }
            AgentEvent::MessageUpdate {
                assistant_message_event,
            } => {
                self.emit(
                    EventName::MessageUpdate,
                    json!({"assistantMessageEvent": to_json(assistant_message_event)}),
                );
            }
            AgentEvent::MessageEnd { message } => {
                self.emit(EventName::MessageEnd, json!({"message": to_json(message)}));
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                self.emit(
                    EventName::ToolExecutionStart,
                    json!({"toolCallId": tool_call_id, "toolName": tool_name, "args": args}),
                );
            }
            // tool_result is not dispatched here: it is delivered by `after_call`, synchronously, before the next call.
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                ..
            } => {
                self.emit(
                    EventName::ToolExecutionEnd,
                    json!({"toolCallId": tool_call_id, "toolName": tool_name, "result": to_json(result)}),
                );
            }
            AgentEvent::AgentEnd { messages } => {
                self.emit(EventName::AgentEnd, json!({"messages": to_json(messages)}));
            }
            AgentEvent::AgentSettled { aborted } => {
                self.set_agent_facts(agent);
                self.emit(EventName::AgentSettled, json!({"aborted": aborted}));
            }
            // TurnStart is not dispatched here: `ToolHook::turn_start` dispatches it in the agent's turn, before the
            // turn's calls. This event arrives later on the relay, and a loop guard that reset its turn state here would
            // clear the calls of the turn already running.
            _ => {}
        }
    }

    /// Applies the queued items in push order (see the module docs for what each kind does). Items queued while
    /// this runs are left for the next call.
    pub fn apply(&self, agent: &Agent, out: &mut dyn Output) {
        let batch: Vec<Queued> = std::mem::take(&mut *lock(&self.pending));
        self.apply_batch(batch, agent, out);
    }

    fn apply_batch(&self, batch: Vec<Queued>, agent: &Agent, out: &mut dyn Output) {
        for item in batch {
            match item {
                Queued::Effect { extension, effect } => {
                    apply_one(agent, out, self.mode, &self.notes, &extension, effect);
                }
                Queued::Notice(message) => out.note(&format!("[ext] {message}")),
            }
        }
    }

    /// The quarantine notices of the extensions since the last call, as `[ext <name>] ...` lines. Print mode does
    /// not take them.
    pub fn take_notices(&self) -> Vec<String> {
        lock(&self.slots)
            .iter_mut()
            .flat_map(|slot| slot.registry.take_notices())
            .map(|n| format!("[ext {}] {}", n.extension, n.message))
            .collect()
    }

    /// Queues a `[ext <name>]` line for a block, so it is written in order with the events around it.
    fn note_block(&self, extension: &str, tool_call_id: &str, reason: &str) {
        lock(&self.pending).push(Queued::Effect {
            extension: extension.to_owned(),
            effect: Effect::Notify {
                level: "warning".to_owned(),
                message: format!("blocked tool call {tool_call_id}: {reason}"),
            },
        });
    }
}

/// Waits for the next tick, then for a host that is still alive: `None` once the host is gone, which ends the timer.
async fn next_tick(every: &mut tokio::time::Interval, host: &Weak<ExtHost>) -> Option<Arc<ExtHost>> {
    every.tick().await;
    host.upgrade()
}

/// The task of [`ExtHost::watch_quiet`].
async fn watch_until_gone(
    host: Weak<ExtHost>,
    agent: Agent,
    pending: impl Fn() -> bool + Send + 'static,
    asking: impl Fn() -> bool + Send + 'static,
) {
    let mut calm: u32 = 0;
    let mut asked = false;
    loop {
        tokio::time::sleep(if calm < QUIET_POLLS { QUIET_POLL } else { CALM_POLL }).await;
        let Some(host) = host.upgrade() else {
            break;
        };
        // A stopped agent is a restart's hand-over or a quit: whose turn comes next is not this engine's to say.
        if agent.is_stopped() {
            continue;
        }
        if asking() != asked {
            asked = !asked;
            host.set_asking(asked);
        }
        calm = if agent.work_pending() || pending() {
            0
        } else {
            calm.saturating_add(1)
        };
        // Between two steps nothing may be pending for a moment (a resume not yet scheduled, the next `/loop` round
        // not yet sent): only a calm that lasts is the operator's turn.
        if calm == 0 {
            host.set_quiet(false);
        } else if calm >= QUIET_POLLS {
            host.set_quiet(true);
        }
    }
}

/// One registry holding one extension, labelled with the extension's name.
fn slot(extension: Box<dyn Extension>) -> Slot {
    let name = extension.name().to_owned();
    let mut registry = Registry::new();
    registry.register(extension);
    Slot { name, registry }
}

/// How often the extension timer ticks. away's watchdog looks every `WATCH_INTERVAL_MS` (5 min, `away/index.ts`), so a
/// tick at that pace is what its port expects from the host.
pub const TICK: Duration = Duration::from_mins(5);

/// How often [`ExtHost::watch_quiet`] looks, and how many calm looks in a row make the session wait for the operator.
const QUIET_POLL: Duration = Duration::from_millis(500);
const QUIET_POLLS: u32 = 3;
/// The pace once the session waits for the operator (`docs/engine/design/lazy-quiet.md`: an idle session wakes rarely).
/// No dialog opens and no run comes without the agent working first, so nothing is urgent then.
const CALM_POLL: Duration = Duration::from_secs(2);

/// A tool an extension registered (`Extension::tools`), as the model's [`Tool`]. The call goes back to the extension
/// that offers it, in the host that holds it.
struct ExtTool {
    /// The extension that offers the tool (`Extension::name`).
    extension: String,
    /// What the model sees.
    definition: ToolDef,
    /// The host the extension lives in. Weak, so a tool in the agent's list does not keep the host alive.
    host: Weak<ExtHost>,
}

impl Tool for ExtTool {
    fn definition(&self) -> ToolDef {
        self.definition.clone()
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let cwd = ctx.cwd.to_string_lossy().into_owned();
        let answer = self
            .host
            .upgrade()
            .and_then(|host| host.call_tool(&self.extension, &self.definition.name, &args, &cwd));
        // A host or an extension that is gone answers as a failed call, so the model sees why and does not retry blind.
        let out = answer.unwrap_or_else(|| {
            ToolOutput::error(format!(
                "the {} extension is not running, so {} cannot run",
                self.extension, self.definition.name
            ))
        });
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(out))))
    }
}

/// The [`ToolDef`] of one `Extension::tools` entry, or `None` when the entry names no tool.
/// The background jobs of `agent` that are still running, as the extensions read them (`Extension::set_running_jobs`).
fn running_jobs(agent: &Agent) -> Vec<RunningJob> {
    agent
        .jobs()
        .into_iter()
        .filter(|job| job.status == JobStatus::Running)
        .map(|job| RunningJob {
            id: job.id,
            tool: job.tool_name,
            summary: job.summary,
            logs: job.logs,
        })
        .collect()
}

fn tool_def(spec: &Value) -> Option<ToolDef> {
    Some(ToolDef {
        name: spec.get("name")?.as_str()?.to_owned(),
        description: spec
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        parameters: spec
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object"})),
        constrained_sampling: None,
    })
}

/// An extension tool's answer (`{"content": [{"type": "text", "text": ...}], "isError": bool}`) as a tool result:
/// its text blocks, and its error flag. Content an extension tool does not use (an image) is left out.
fn tool_output(answer: &Value) -> ToolOutput {
    let content: Vec<ContentBlock> = answer
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .map(ContentBlock::text)
                .collect()
        })
        .unwrap_or_default();
    ToolOutput {
        content,
        details: answer.get("details").filter(|d| !d.is_null()).cloned(),
        is_error: answer.get("isError").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// The output of a timer tick: the effects that reach the agent apply as usual, and a notice or a session entry is
/// dropped (no mode's screen or session is open on the timer's thread).
struct Ticking;

impl Output for Ticking {
    fn note(&mut self, _line: &str) {}

    fn append_entry(&mut self, _entry_type: &str, _data: Value) -> Result<()> {
        Ok(())
    }
}

/// The file `spidair.log`: away-mode activations and extension warnings are appended to it. Set once at startup (see
/// [`set_spidair_log`]).
static SPIDAIR_LOG: OnceLock<PathBuf> = OnceLock::new();

/// Sets the file that away-mode activations and extension warnings are logged to, so an activation nobody asked for
/// and a warning shown once in the chat are explained there. The first call wins.
pub fn set_spidair_log(path: PathBuf) {
    SPIDAIR_LOG.set(path).ok();
    spidair_types::set_log_hook(log_line);
}

/// Sends the lines of refused requests to the log of [`set_spidair_log`]. It reads the credential files of the folder and of the
/// home folder, to redact what they hold, so it comes after those folders have answered.
pub fn log_refusals() {
    // A refused request's line carries the start of the request body (the user's text): redacted like every other output.
    let redactor = spidair_guard::Redactor::from_env();
    spidair_provider::set_refusal_log_hook(move |line| log_line(&redactor.redact(line)));
}

/// Appends one line to the `spidair.log` set by [`set_spidair_log`]. Without one, or when it cannot be written, nothing
/// happens.
pub(crate) fn log_line(line: &str) {
    let Some(path) = SPIDAIR_LOG.get() else { return };
    spidair_types::append_log_line(path, &format!("spidair: {line}")).ok();
}

/// Logs one away-mode activation (its `text`, from the entry the extension wrote) to the activation log.
fn log_activation(data: &Value) {
    log_line(data.get("text").and_then(Value::as_str).unwrap_or("away on"));
}

/// The `spidair.log` line of an extension's `ctx.abort()`: the run ends, and this line is the only trace of why it ended.
fn abort_log_line(extension: &str) -> String {
    format!("[ext {extension}] aborted the run (ctx.abort)")
}

/// Applies one queued effect of `extension`.
fn apply_one(agent: &Agent, out: &mut dyn Output, mode: Mode, notes: &Mutex<Notes>, extension: &str, effect: Effect) {
    match effect {
        Effect::Notify { level, message } => {
            if level == "warning" {
                log_line(&format!("[ext {extension}] {message}"));
            }
            if mode != Mode::Rpc {
                out.note(&format!("[ext {extension}] {message}"));
            }
        }
        Effect::Log { message } => log_line(&format!("[ext {extension}] {message}")),
        Effect::SendMessage { text, trigger_turn } => send(agent, text, trigger_turn),
        Effect::SystemNotice { text } => agent.tell(system_notice(text)),
        Effect::WithdrawQueued { texts } => {
            agent.withdraw(&texts);
        }
        Effect::SendUserMessage { text, .. } if mode != Mode::Print => {
            agent.start(UserMessage::new(text));
        }
        Effect::SetStatus { key, text } if mode == Mode::Tui => out.set_status(&key, text.as_deref()),
        Effect::AppendEntry { entry_type, data } => {
            if entry_type == ext_builtin::AWAY_ACTIVATION_ENTRY {
                log_activation(&data);
            }
            if let Err(e) = out.append_entry(&entry_type, data) {
                out.note(&format!("[ext {extension}] entry not saved: {e}"));
            }
        }
        Effect::Abort {} => {
            log_line(&abort_log_line(extension));
            agent.abort();
        }
        Effect::RunProcess {
            program,
            args,
            env,
            timeout_ms,
        } => {
            run_logged(extension, &program, &args, &env, timeout_ms);
        }
        // A tool or command registration is a name only; no mode has a tool list or command menu for it.
        // The rpc protocol has no extension UI event (docs/engine/rpc.md), so in rpc mode a notify, a status line
        // and a widget have nowhere to go. events_emit: no spidair code consumes extension events yet (`pi.events`
        // has no subscriber here), so an emit has nowhere to go; thinking-guard emits one per block, and a note for
        // each would only repeat.
        // unsupported: a replay-parity record of a host call the port answers another way (`pi.events.on` is served
        // by `on_bus`, `getBranch` by the todo list the host sets), so it names nothing the operator can act on and
        // is not shown (the effect's own contract: the host only logs it).
        Effect::Unsupported { .. }
        | Effect::SetStatus { .. }
        | Effect::SetWidget { .. }
        | Effect::RegisterTool { .. }
        | Effect::RegisterCommand { .. }
        | Effect::EventsEmit { .. } => {}
        other => {
            let kind = to_json(&other)["kind"].as_str().unwrap_or("effect").to_owned();
            let note = if mode == Mode::Rpc { " in rpc mode" } else { "" };
            if lock(notes).first(&format!("not-applied:{kind}")) {
                out.note(&format!("[ext {extension}] not applied{note}: {kind}"));
            }
        }
    }
}

/// Runs an extension's process. An optional integration's failure is logged, not shown: the operator reads it in
/// spidair.log.
fn run_logged(
    extension: &str,
    program: &str,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
    timeout_ms: u64,
) {
    if let Err(reason) = run_process(program, args, env, timeout_ms) {
        log_line(&failure_log_line(extension, program, args, &reason));
    }
}

/// The message of an [`Effect::SendMessage`]: a turn when `trigger_turn` and the agent is idle, else a steer. A steer is
/// listed in the queue and read at the next tool boundary. `start` on a busy agent would queue a follow-up, which waits
/// for the whole turn to end (#24).
fn send(agent: &Agent, text: String, trigger_turn: bool) {
    let message = UserMessage::new(text);
    if trigger_turn {
        agent.steer_or_start(message);
    } else {
        agent.steer(message);
    }
}

impl ToolHook for ExtHost {
    /// The guard's `gate` (the approval gate, which runs before any extension sees the call).
    fn gate(&self, tool_call_id: &str, tool: &str, args: &Value) -> BoxFuture<'_, std::result::Result<(), String>> {
        self.guard.gate(tool_call_id, tool, args)
    }

    /// The command guard only: the agent calls [`ToolHook::before_call`], which also asks the extensions.
    fn before(&self, tool: &str, args: &Value) -> std::result::Result<(), String> {
        self.guard.before(tool, args)
    }

    /// The turn starts: the extensions get `turn_start`, in the agent's turn and before the turn's first `tool_call`.
    fn turn_start(&self) {
        self.guard.turn_start();
        self.emit(EventName::TurnStart, json!({}));
    }

    /// The command guard, then the extensions' `tool_call` answers: the first `{block: true, reason}` refuses the
    /// call with `reason`, which the model gets as the tool error.
    fn before_call(&self, tool_call_id: &str, tool: &str, args: &Value) -> std::result::Result<(), String> {
        self.guard.before_call(tool_call_id, tool, args)?;
        let payload = json!({"toolCallId": tool_call_id, "toolName": tool, "input": args});
        for (extension, answer) in self.emit(EventName::ToolCall, payload) {
            if answer.get("block").and_then(Value::as_bool) == Some(true) {
                let reason = answer["reason"]
                    .as_str()
                    .unwrap_or("blocked by an extension")
                    .to_owned();
                self.note_block(&extension, tool_call_id, &reason);
                return Err(reason);
            }
        }
        Ok(())
    }

    fn after(&self, tool: &str, out: ToolOutput) -> ToolOutput {
        self.guard.after(tool, out)
    }

    /// Pi's `tool_result`, dispatched in the agent's turn: the result's fields, with the call's id and name. Dispatching
    /// it here, not from the event channel, means a loop-guard count sees every result before the next `before_call`.
    fn after_call(&self, tool_call_id: &str, tool: &str, output: &ToolOutput) {
        let mut payload = to_json(output);
        if let Value::Object(map) = &mut payload {
            map.insert("toolCallId".into(), json!(tool_call_id));
            map.insert("toolName".into(), json!(tool));
        }
        self.emit(EventName::ToolResult, payload);
    }
}

/// The manifests of the compiled-in user extensions, for their `requires`.
static USER_MANIFESTS: OnceLock<Vec<Scanned>> = OnceLock::new();

/// Gives every [`ExtHost`] of this process the compiled-in user extensions' manifests. The first call counts.
pub fn set_user_manifests(manifests: Vec<Scanned>) {
    let _ = USER_MANIFESTS.set(manifests);
}

/// `nativeExtensions.disabled` from `settings.json` in `agent_dir`: the strings of the array; none when the file or the key
/// is missing, or the file is not valid JSON (the config load reports that as a startup notice). Non-string entries are
/// skipped.
pub fn disabled_from_settings(agent_dir: &Path) -> Result<Vec<String>> {
    let settings = settings_json(agent_dir)?;
    let Some(list) = settings.pointer("/nativeExtensions/disabled") else {
        return Ok(Vec::new());
    };
    let names = list
        .as_array()
        .ok_or_else(|| Error::Config("nativeExtensions.disabled must be an array".into()))?;
    Ok(names.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// `settings.json` in `agent_dir`; null when it is missing or is not valid JSON.
fn settings_json(agent_dir: &Path) -> Result<Value> {
    let text = match std::fs::read_to_string(agent_dir.join("settings.json")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(e) => return Err(e.into()),
    };
    Ok(serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default())
}

/// Serialises a value for an extension payload. Serialisation of these types does not fail; `null` if it did.
fn to_json<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    #[cfg(test)]
    spidair_testkit::race::before_lock(mutex);
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod race;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    mod guards;
    mod waits;
    use spidair_ext::event::HostEvent;
    use spidair_ext::registry::{Cx, Extension, QUARANTINE_AFTER};
    use std::sync::atomic::Ordering;

    fn settings(text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.json"), text).unwrap();
        dir
    }

    /// The log the tests read. [`set_spidair_log`] takes the first path of the process only, so every test shares it.
    pub(crate) fn test_log() -> PathBuf {
        static FRESH: std::sync::Once = std::sync::Once::new();
        FRESH.call_once(|| {
            let path = std::env::temp_dir().join(format!("spidair-test-{}.log", std::process::id()));
            // A file left by an earlier process with this id would hold the lines the tests look for.
            std::fs::remove_file(&path).ok();
            set_spidair_log(path);
        });
        SPIDAIR_LOG.get().expect("set above").clone()
    }

    /// A guard that refuses every call, to see that it runs before the extensions.
    struct RefuseAll;

    impl ToolHook for RefuseAll {
        fn before(&self, tool: &str, _args: &Value) -> std::result::Result<(), String> {
            Err(format!("guard refused {tool}"))
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    #[test]
    fn disabled_is_read_from_extensions_in_settings() {
        let dir = settings(r#"{"nativeExtensions": {"disabled": ["loop-guard", 3, "herdr"]}}"#);
        assert_eq!(disabled_from_settings(dir.path()).unwrap(), ["loop-guard", "herdr"]);
    }

    #[test]
    fn pis_extensions_array_in_settings_is_ignored_without_error() {
        let dir = settings(r#"{"extensions": ["-builtin:mcp"]}"#);
        assert_eq!(disabled_from_settings(dir.path()).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn disabled_is_empty_without_the_file_or_the_key() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(disabled_from_settings(empty.path()).unwrap(), Vec::<String>::new());
        let dir = settings(r#"{"defaultModel": "x"}"#);
        assert_eq!(disabled_from_settings(dir.path()).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn disabled_that_is_not_an_array_is_an_error() {
        let dir = settings(r#"{"nativeExtensions": {"disabled": "loop-guard"}}"#);
        assert!(disabled_from_settings(dir.path()).is_err());
    }

    /// Records every settings object it is handed.
    struct KeepsSettings(Arc<Mutex<Vec<Value>>>);

    impl Extension for KeepsSettings {
        fn name(&self) -> &'static str {
            "keeps"
        }

        fn handles(&self, _name: EventName) -> bool {
            false
        }

        fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            Value::Null
        }

        fn set_settings(&mut self, settings: &Value) {
            lock(&self.0).push(settings.clone());
        }
    }

    #[test]
    fn settings_are_handed_over_at_start_and_on_each_change() {
        let dir = settings(r#"{"nativeExtensions": {"settings": {"keeps": {"n": 1}}}}"#);
        let write = |text: &str| std::fs::write(dir.path().join("settings.json"), text).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let extra: Vec<Box<dyn Extension>> = vec![Box::new(KeepsSettings(Arc::clone(&seen)))];
        let host = ExtHost::from_settings(Arc::new(RefuseAll), dir.path(), extra).unwrap();
        assert_eq!(*lock(&seen), [json!({"n": 1})], "at start");
        host.emit(EventName::TurnStart, json!({}));
        // Another key of the file changes: not a change of this extension's settings.
        write(r#"{"theme": "x", "nativeExtensions": {"settings": {"keeps": {"n": 1}}}}"#);
        host.emit(EventName::TurnStart, json!({}));
        assert_eq!(lock(&seen).len(), 1);
        write(r#"{"nativeExtensions": {"settings": {"keeps": {"n": 22}}}}"#);
        host.emit(EventName::TurnStart, json!({}));
        write("{ half written");
        host.emit(EventName::TurnStart, json!({}));
        assert_eq!(lock(&seen).len(), 2, "an unreadable file changes nothing");
        write("{}");
        host.command("anything", "");
        assert_eq!(*lock(&seen), [json!({"n": 1}), json!({"n": 22}), json!({})]);
    }

    struct Named(&'static str);

    impl Extension for Named {
        fn name(&self) -> &'static str {
            self.0
        }

        fn handles(&self, _name: EventName) -> bool {
            false
        }

        fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            Value::Null
        }
    }

    #[test]
    fn an_extension_whose_requirement_is_off_is_not_dispatched() {
        let manifest = |id: &str, requires: &str| {
            let text = format!(
                "id = \"{id}\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\n{requires}"
            );
            Scanned {
                dir: id.to_owned(),
                file: id.to_owned(),
                loaded: spidair_extmgr::Manifest::parse(&text, id)
                    .map(|manifest| spidair_extmgr::Loaded { manifest, schema: None }),
            }
        };
        set_user_manifests(vec![
            manifest("base", ""),
            manifest("needs-base", "requires = [\"base\"]\n"),
        ]);
        let names = |disabled: &[String]| -> Vec<String> {
            let extra: Vec<Box<dyn Extension>> = vec![Box::new(Named("base")), Box::new(Named("needs-base"))];
            let host = ExtHost::new(Arc::new(RefuseAll), disabled, extra);
            let slots = lock(&host.slots);
            slots
                .iter()
                .map(|s| s.name.clone())
                .filter(|n| n.contains("base"))
                .collect()
        };
        assert_eq!(names(&[]), ["base", "needs-base"]);
        assert_eq!(names(&["base".to_owned()]), Vec::<String>::new());
    }

    #[test]
    fn the_command_guard_runs_before_the_extensions() {
        let host = ExtHost::new(Arc::new(RefuseAll), &[], Vec::new());
        let reason = host
            .before_call("c1", "read", &json!({"path": "x"}))
            .expect_err("the guard refuses first");
        assert_eq!(reason, "guard refused read");
        assert!(lock(&host.pending).is_empty(), "no extension saw the refused call");
    }

    /// Its handler for `event` waits up to `wait` for a word that only a timer of the runtime gives, and notes whether
    /// it came.
    struct WaitsForATimer {
        event: EventName,
        wait: Duration,
        word: Mutex<std::sync::mpsc::Receiver<()>>,
        came: Arc<Mutex<Option<bool>>>,
    }

    impl Extension for WaitsForATimer {
        fn name(&self) -> &'static str {
            "waits-for-a-timer"
        }

        fn handles(&self, name: EventName) -> bool {
            name == self.event
        }

        fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            let came = lock(&self.word).recv_timeout(self.wait).is_ok();
            *lock(&self.came) = Some(came);
            Value::Null
        }
    }

    /// One worker of the runtime, an extension whose handler of `event` waits for the timer's word, and whether the word
    /// came to it while it waited.
    async fn slow_handler_and_a_timer(event: EventName, wait: Duration) -> Option<bool> {
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        let host = Arc::new(ExtHost::new(Arc::new(RefuseAll), &all, Vec::new()));
        let (give, word) = std::sync::mpsc::channel();
        let came = Arc::new(Mutex::new(None));
        let mut registry = Registry::new();
        registry.register(Box::new(WaitsForATimer {
            event,
            wait,
            word: Mutex::new(word),
            came: Arc::clone(&came),
        }));
        lock(&host.slots).push(Slot {
            name: "waits-for-a-timer".to_owned(),
            registry,
        });
        let timer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            give.send(()).ok();
        });
        let emit = tokio::spawn(async move {
            host.emit(event, json!({}));
        });
        emit.await.unwrap();
        timer.await.unwrap();
        *lock(&came)
    }

    /// One worker, and a handler that holds it: the timers and the other tasks still run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_slow_handler_does_not_hold_the_runtimes_timers() {
        let came = slow_handler_and_a_timer(EventName::TurnEnd, Duration::from_secs(10)).await;
        assert_eq!(came, Some(true), "the timer ran while the handler waited for it");
    }

    /// The event sent for every token stays on the worker: its slow handler holds the only worker, so the timer's word
    /// does not reach it (unlike a handler of another event, above).
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_slow_handler_of_the_per_token_event_holds_the_worker() {
        let came = slow_handler_and_a_timer(EventName::MessageUpdate, Duration::from_secs(1)).await;
        assert_eq!(came, Some(false), "the MessageUpdate handler did not let the timer run");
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

    #[test]
    fn a_quarantine_notice_is_queued_once_after_the_dispatch_that_caused_it() {
        let all: Vec<String> = ext_builtin::DEFAULT_ON.iter().map(|s| (*s).to_owned()).collect();
        let host = ExtHost::new(Arc::new(RefuseAll), &all, Vec::new());
        let mut registry = Registry::new();
        registry.register(Box::new(Panics));
        lock(&host.slots).push(Slot {
            name: "panics".to_owned(),
            registry,
        });
        let notices = || {
            lock(&host.pending)
                .iter()
                .filter_map(|item| match item {
                    Queued::Notice(message) => Some(message.clone()),
                    Queued::Effect { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        for _ in 0..QUARANTINE_AFTER {
            host.emit(EventName::SessionStart, json!({}));
        }
        let queued = notices();
        assert_eq!(queued.len(), 1, "one notice at the third panic: {queued:?}");
        assert!(queued[0].contains("extension panics quarantined") && queued[0].contains("boom"));
        host.emit(EventName::SessionStart, json!({}));
        assert_eq!(notices().len(), 1, "the notice is taken, not queued again");
    }

    /// A provider that never answers: a tool call under test starts no run.
    pub(super) struct Silent;

    impl spidair_types::Provider for Silent {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            _cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            tokio::sync::mpsc::channel(1).1
        }
    }

    #[test]
    fn an_extension_abort_is_logged_with_the_extension_name() {
        assert_eq!(
            abort_log_line("loop-guard"),
            "[ext loop-guard] aborted the run (ctx.abort)"
        );
        // Applying an abort effect writes that line to the log.
        let log = test_log();
        let host = Arc::new(ExtHost::new(Arc::new(RefuseAll), &[], Vec::new()));
        lock(&host.pending).push(Queued::Effect {
            extension: "loop-guard".to_owned(),
            effect: Effect::Abort {},
        });
        apply_pending(&host, &quiet_agent());
        let logged = std::fs::read_to_string(&log).expect("the log");
        assert!(
            logged.contains("spidair: [ext loop-guard] aborted the run (ctx.abort)"),
            "{logged}"
        );
    }

    /// Notes what the host says of the agent's wait before each tick.
    struct WaitProbe(Arc<Mutex<Vec<bool>>>);

    impl Extension for WaitProbe {
        fn name(&self) -> &'static str {
            "wait-probe"
        }

        fn handles(&self, _name: EventName) -> bool {
            false
        }

        fn on_event(&mut self, _event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            Value::Null
        }

        fn set_usage_waiting(&mut self, waiting: bool) {
            lock(&self.0).push(waiting);
        }
    }

    /// A provider whose request waits until it is aborted.
    struct Waits;

    impl spidair_types::Provider for Waits {
        fn stream(
            &self,
            _req: spidair_types::StreamRequest,
            cancel: spidair_types::CancelToken,
        ) -> tokio::sync::mpsc::Receiver<spidair_types::AssistantEvent> {
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tokio::spawn(async move {
                let wait = spidair_types::RequestWait {
                    reason: spidair_types::WaitReason::UsageLimit,
                    attempt: 1,
                    since: 0,
                    next_try: 0,
                    until: None,
                    window: None,
                    status: Some(429),
                    message: String::new(),
                };
                let _ = tx.send(spidair_types::AssistantEvent::Waiting { wait }).await;
                cancel.cancelled().await;
            });
            rx
        }
    }

    #[tokio::test]
    async fn a_tick_tells_the_extensions_whether_the_agent_waits_for_its_provider() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let host = ExtHost::new(Arc::new(RefuseAll), &[], vec![Box::new(WaitProbe(told.clone()))]);
        let agent = Agent::new(spidair_agent::AgentConfig::new(
            Arc::new(Waits),
            spidair_types::Model::default(),
        ));
        host.tick(&agent);
        let mut events = agent.subscribe();
        agent.start(UserMessage::new("go"));
        while !matches!(events.recv().await, Some(AgentEvent::RequestWait { .. }) | None) {}
        host.tick(&agent);
        agent.abort();
        agent.wait_idle().await;
        host.tick(&agent);
        assert_eq!(*lock(&told), [false, true, false]);
    }

    fn quiet_agent() -> Agent {
        Agent::new(spidair_agent::AgentConfig::new(
            Arc::new(Silent),
            spidair_types::Model::default(),
        ))
    }

    /// The default-on extensions reach the model as tools: away's `afk` and `feedback`, in load order. This is what
    /// makes a model that knows `afk` from Node able to call it here.
    #[test]
    fn the_default_extensions_offer_their_tools_to_the_model() {
        let host = Arc::new(ExtHost::new(Arc::new(RefuseAll), &[], Vec::new()));
        let names: Vec<String> = host.tools().iter().map(|t| t.definition().name).collect();
        assert_eq!(names, ["afk", "feedback"]);
        let afk = host.tools()[0].definition();
        assert_eq!(afk.name, "afk");
        assert_eq!(afk.parameters["type"], "object");
        assert!(
            afk.description
                .starts_with("Turn on away mode when the user says they are leaving")
        );
        // The disabled list takes the tool with the extension: nothing is offered from an extension that is off.
        let off = Arc::new(ExtHost::new(Arc::new(RefuseAll), &["away".to_owned()], Vec::new()));
        assert_eq!(
            off.tools().iter().map(|t| t.definition().name).collect::<Vec<_>>(),
            ["feedback"]
        );
    }

    /// A guard that lets every call through (the tests below are about what the extensions do with a call).
    struct Allow;

    impl ToolHook for Allow {
        fn before(&self, _tool: &str, _args: &Value) -> std::result::Result<(), String> {
            Ok(())
        }

        fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
            out
        }
    }

    /// An extension that takes the watcher's verdicts and writes down what reaches it.
    struct Watching {
        seen: Arc<Mutex<Vec<&'static str>>>,
        /// The last verdict: it comes on every look, and is written down when it changes.
        verdict: Option<bool>,
    }

    impl Watching {
        fn write(&self, what: &'static str) {
            lock(&self.seen).push(what);
        }
    }

    fn word(quiet: bool) -> &'static str {
        if quiet { "quiet" } else { "busy" }
    }

    impl Extension for Watching {
        fn name(&self) -> &'static str {
            "watching"
        }

        fn handles(&self, name: EventName) -> bool {
            matches!(name, EventName::UiPromptStart | EventName::UiPromptEnd)
        }

        fn on_event(&mut self, event: &HostEvent, _cx: &mut Cx<'_>) -> Value {
            let open = event.name == EventName::UiPromptStart;
            self.write(if open { "asking" } else { "answered" });
            Value::Null
        }

        fn defer_idle(&mut self, _hold_start: bool) -> bool {
            true
        }

        fn set_quiet(&mut self, quiet: bool, _cx: &mut Cx<'_>) {
            if self.verdict.replace(quiet) != Some(quiet) {
                self.write(word(quiet));
            }
        }
    }

    async fn reaches(seen: &Mutex<Vec<&'static str>>, last: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while lock(seen).last() != Some(&last) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {last:?}: {:?}", lock(seen)));
    }

    #[tokio::test]
    async fn the_watcher_says_quiet_only_when_nothing_is_pending_and_reports_open_dialogs() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let watching = Watching {
            seen: Arc::clone(&seen),
            verdict: None,
        };
        let extra: Vec<Box<dyn Extension>> = vec![Box::new(watching)];
        let host = Arc::new(ExtHost::new(Arc::new(Allow), &[], extra));
        let pending = Arc::new(AtomicBool::new(true));
        let asking = Arc::new(AtomicBool::new(false));
        let (subagents, dialog) = (Arc::clone(&pending), Arc::clone(&asking));
        host.watch_quiet(
            &quiet_agent(),
            false,
            move || subagents.load(Ordering::SeqCst),
            move || dialog.load(Ordering::SeqCst),
        );
        reaches(&seen, "busy").await;
        asking.store(true, Ordering::SeqCst);
        reaches(&seen, "asking").await;
        asking.store(false, Ordering::SeqCst);
        reaches(&seen, "answered").await;
        pending.store(false, Ordering::SeqCst);
        reaches(&seen, "quiet").await;
        assert_eq!(*lock(&seen), ["busy", "asking", "answered", "quiet"]);
    }

    /// The `afk` call turns away mode on (the answer is Node's rules text), and the status line effect it queued is
    /// applied by the host like any other effect.
    #[tokio::test]
    async fn an_afk_call_from_the_model_turns_away_mode_on() {
        // The terminal host: the other modes have no status line.
        let host = Arc::new(ExtHost::for_tui(Arc::new(Allow), &[], Vec::new()));
        let latch = Arc::new(AtomicBool::new(false));
        host.set_away_latch(&latch);
        let afk = host.tools().into_iter().next().expect("the afk tool");
        let agent = quiet_agent();
        let out = match afk
            .execute("c1".into(), json!({}), ToolContext::default())
            .await
            .expect("a finished call")
        {
            ToolOutcome::Done(out) => out,
            ToolOutcome::Pending(_) => panic!("afk does not run in the background"),
        };
        assert!(!out.is_error);
        assert!(latch.load(Ordering::SeqCst), "the command guard sees away mode");
        let text = spidair_types::blocks_text(&out.content);
        assert!(text.starts_with("Away mode is on."), "{text}");
        assert!(text.contains("The user is away (away mode)."), "{text}");
        assert!(lock(&host.pending).iter().any(|item| matches!(
            item,
            Queued::Effect {
                effect: Effect::SetStatus { key, .. },
                ..
            } if key == spidair_loop::AWAY_STATUS
        )));
        // While away, the question tool is refused with the reason away gives, through the same host.
        let reason = host
            .before_call("c2", "ask_user_question", &json!({"questions": []}))
            .expect_err("away blocks the question");
        assert!(reason.contains("The user is away (away mode)"), "{reason}");
        let reason = host
            .before_call("c3", "propose_plan", &json!({"plan": "x"}))
            .expect_err("nobody can approve it");
        assert!(reason.contains("nobody can approve a plan"), "{reason}");
        // The agent's settle is read against the task list the host handed over: an open item continues the run.
        let store = TodoStore::new(spidair_todo::TodoState::default());
        store.apply(&spidair_todo::TodoParams {
            action: spidair_todo::Action::Set,
            items: Some(vec![spidair_todo::NewItem {
                text: "ship it".to_owned(),
                status: None,
            }]),
            id: None,
            text: None,
            status: None,
        });
        host.set_todo_store(store);
        let mut shown = Statuses::default();
        host.apply(&agent, &mut shown);
        assert!(
            shown
                .0
                .iter()
                .any(|(key, text)| key == spidair_loop::AWAY_STATUS && text.is_some()),
            "the away status is set: {:?}",
            shown.0
        );
        host.emit(EventName::AgentSettled, json!({"aborted": false}));
        assert!(
            lock(&host.pending).iter().any(|item| matches!(
                item,
                Queued::Effect {
                    effect: Effect::SendMessage { text, trigger_turn: true },
                    ..
                } if text.contains("the user is still away")
            )),
            "the settle reminder reads the list the host handed over"
        );
        apply_pending(&host, &agent);
    }

    /// The extensions' state goes over to the new engine through the host and comes back in it: away is still away,
    /// with the same events, so the report at the end counts both engines' work.
    #[tokio::test]
    async fn an_away_run_survives_a_restart_through_the_hosts_carried_state() {
        let old = Arc::new(ExtHost::new(Arc::new(Allow), &[], Vec::new()));
        let agent = quiet_agent();
        let out = old.tools()[0]
            .execute("c1".into(), json!({}), ToolContext::default())
            .await
            .expect("a finished call");
        let ToolOutcome::Done(out) = out else {
            panic!("afk does not run in the background")
        };
        let rules = spidair_types::blocks_text(&out.content);
        assert!(rules.starts_with("Away mode is on."), "{rules}");
        apply_pending(&old, &agent);
        let carried = old.carried_state();
        assert_eq!(carried.as_object().map(serde_json::Map::len), Some(1), "{carried}");
        assert!(carried.get("away").is_some(), "{carried}");

        // Nothing else is in it: the extensions without state carry none.
        assert!(old.carried_state().get("thinking-guard").is_none());

        // The new engine: a fresh host, away off, given what the old one wrote.
        let new = Arc::new(ExtHost::new(Arc::new(Allow), &[], Vec::new()));
        assert_eq!(
            new.carried_state().get("away").and_then(|a| a.get("awayOff")),
            Some(&json!(true)),
            "away is off before the restore: the off state is what it carries"
        );
        new.restore_state(&carried);
        let again = new.carried_state();
        assert_eq!(
            again.get("away").and_then(|a| a.get("since")),
            carried.get("away").and_then(|a| a.get("since")),
            "the same since: {again}"
        );
        apply_pending(&new, &agent);
        // Away is on in the new host: the question is refused with away's reason, not asked.
        let reason = new
            .before_call("c2", "ask_user_question", &json!({"questions": []}))
            .expect_err("away blocks the question");
        assert!(reason.contains("The user is away (away mode)"), "{reason}");
        // A state naming an extension this build no longer has is skipped, and one that is not an object too.
        new.restore_state(&json!({"gone-extension": {"x": 1}}));
        new.restore_state(&json!("not an object"));
        assert!(new.carried_state().get("away").is_some(), "away was not touched");
    }

    /// The host's own events reach the extensions: away records them for its report, and a hand-over that failed
    /// starts the turn that keeps an unattended agent working.
    #[tokio::test]
    async fn a_failed_hand_over_wakes_the_agent_while_away() {
        let host = Arc::new(ExtHost::new(Arc::new(Allow), &[], Vec::new()));
        let agent = quiet_agent();
        // Away off first: the note is away's, and away is not on, so nothing happens.
        host.note(spidair_ext::registry::NOTE_RESTART_FAILED, "restart failed: exec: gone");
        assert!(lock(&host.pending).is_empty());
        // Away on: the failure is a message that starts a turn.
        host.tools()[0]
            .execute("c1".into(), json!({}), ToolContext::default())
            .await
            .expect("a finished call");
        apply_pending(&host, &agent);
        host.note(spidair_ext::registry::NOTE_RESTART_FAILED, "restart failed: exec: gone");
        let queued = lock(&host.pending);
        assert!(
            queued.iter().any(|item| matches!(
                item,
                Queued::Effect {
                    effect: Effect::SendMessage { text, trigger_turn: true },
                    ..
                } if text.contains("restart failed: exec: gone") && text.contains("Go on with the work")
            )),
            "the agent is woken with the failure"
        );
    }

    /// Applies what the host queued, so a test can drive a call without a mode's event loop.
    fn apply_pending(host: &Arc<ExtHost>, agent: &Agent) {
        let mut out = Quiet;
        host.apply(agent, &mut out);
    }

    /// An output that keeps nothing: the effects under test reach the agent, not a screen.
    struct Quiet;

    impl Output for Quiet {
        fn note(&mut self, _line: &str) {}

        fn append_entry(&mut self, _entry_type: &str, _data: Value) -> Result<()> {
            Ok(())
        }
    }

    /// Keeps the status lines it is asked to set, as (key, text).
    #[derive(Default)]
    struct Statuses(Vec<(String, Option<String>)>);

    impl Output for Statuses {
        fn note(&mut self, _line: &str) {}

        fn set_status(&mut self, key: &str, text: Option<&str>) {
            self.0.push((key.to_owned(), text.map(str::to_owned)));
        }

        fn append_entry(&mut self, _entry_type: &str, _data: Value) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_default_extensions_are_one_registry_each_in_order() {
        let host = ExtHost::new(Arc::new(RefuseAll), &["herdr".to_owned()], Vec::new());
        let names: Vec<String> = lock(&host.slots).iter().map(|s| s.name.clone()).collect();
        assert_eq!(names, ["away", "thinking-guard", "loop-guard", "feedback"]);
    }

    #[test]
    fn rpc_mode_registers_no_herdr_handler_and_print_mode_does() {
        // A subagent child runs in rpc mode with its parent's HERDR_* variables: herdr must not be registered there.
        let names = |host: ExtHost| -> Vec<String> { lock(&host.slots).iter().map(|s| s.name.clone()).collect() };
        assert_eq!(
            names(ExtHost::for_rpc(Arc::new(RefuseAll), &[], Vec::new())),
            ["away", "thinking-guard", "loop-guard", "feedback"]
        );
        assert_eq!(
            names(ExtHost::new(Arc::new(RefuseAll), &[], Vec::new()))
                .last()
                .map(String::as_str),
            Some("herdr")
        );
    }
}
