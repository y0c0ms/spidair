//! Extension trait, registry, and event dispatch.
//!
//! Extensions are registered in a fixed order and receive each host event in that same order. Dispatch
//! hands every handler the one shared [`UiState`] through [`Cx`], so a later extension sees what an earlier
//! one changed.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::effect::Effect;
use crate::event::{EventName, HostEvent};
use crate::ui_state::UiState;

/// Context handed to an extension while it handles one event.
pub struct Cx<'a> {
    /// The host UI state, shared by every extension in the same dispatch.
    pub ui: &'a mut UiState,
    /// Effects queued for the host, in push order. Taken with [`Registry::take_effects`].
    pub effects: &'a mut Vec<Effect>,
}

/// A native extension that receives host events.
pub trait Extension: Send {
    /// The stable name of this extension, used to label its answers.
    fn name(&self) -> &str;

    /// Whether this extension wants to receive events with `name`.
    fn handles(&self, name: EventName) -> bool;

    /// Handles one event. Return `Value::Null` for no answer; any other value is an answer.
    fn on_event(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value;

    /// A registered slash command, or a voice phrase, was run with its argument string `args`. Effects are pushed
    /// through `cx`. The returned value follows the same one-answer rule as [`Extension::on_event`]: `None` is no answer
    /// (the `Value::Null` case), `Some` is the answer. The default does nothing, so existing extensions keep compiling.
    /// [`Registry::command`] calls every extension with a name; [`Registry::command_of`] calls only the owner of a phrase.
    fn command(&mut self, name: &str, args: &str, cx: &mut Cx<'_>) -> Option<Value> {
        let _ = (name, args, cx);
        None
    }

    /// The tools this extension offers the model, each a JSON object with `name`, `description` and `parameters`
    /// (Pi's `pi.registerTool`). The host adds one tool per entry to the model's list and sends the call back to
    /// [`Extension::call_tool`]. The default offers none, so an extension that only reacts to events keeps compiling.
    fn tools(&self) -> Vec<Value> {
        Vec::new()
    }

    /// Runs the tool `name` (one named by [`Extension::tools`]) with `call`, queueing its effects through `cx`. The
    /// answer is a tool result, `{"content": [{"type": "text", "text": ...}], "isError": bool}`; `None` says this
    /// extension offers no such tool. The default offers none.
    fn call_tool(&mut self, name: &str, call: &ToolCall<'_>, cx: &mut Cx<'_>) -> Option<Value> {
        let _ = (name, call, cx);
        None
    }

    /// The session's task list, before an event that may read it: `{"items": [{"id", "text", "status"}],
    /// "nextId": n}`, the shape Node's `todo/list.ts` `stateFromBranch` reads from the session branch. The host sets
    /// it, since an extension cannot read the branch. The default does nothing.
    fn set_todo_list(&mut self, list: &Value) {
        let _ = list;
    }

    /// This extension's object under `nativeExtensions.settings` in `settings.json` (`{}` when it has none). The host
    /// gives it at start, and again before the next thing it asks of the extension after the object changed. Defaults
    /// of the settings schema are not filled in. The default does nothing.
    fn set_settings(&mut self, settings: &Value) {
        let _ = settings;
    }

    /// The session's id and file, the agent's model and its working directory, before an event: `{"id": string|null, "file":
    /// string|null, "model": string|null, "cwd": string|null}`. The host sets it for each
    /// event, since an extension cannot read the session manager. The default does nothing.
    fn set_session(&mut self, session: &Value) {
        let _ = session;
    }

    /// The latch that is set while away mode is on, given once by the host before the first event: an extension that
    /// turns away mode on or off stores that state in it, so the command guard can tell that nobody can answer. The
    /// default does nothing.
    fn set_away_latch(&mut self, latch: Arc<AtomicBool>) {
        let _ = latch;
    }

    /// The session's background jobs that are still running (bash commands, async subagents), before a tick and before `agent_settled`. The host
    /// sets them, since an extension cannot see the agent's job list. The default does nothing.
    fn set_running_jobs(&mut self, jobs: &[RunningJob]) {
        let _ = jobs;
    }

    /// Whether the agent waits for its provider, before a tick and before `agent_settled` (a used-up usage window, a refusal): it is busy or idle for
    /// hours with nothing wrong, and nobody can make it go faster. The default does nothing.
    fn set_usage_waiting(&mut self, waiting: bool) {
        let _ = waiting;
    }

    /// Called on the host's periodic tick while it runs. The host ticks every few minutes; an extension that has
    /// nothing to look at returns at once. The default does nothing.
    fn tick(&mut self, cx: &mut Cx<'_>) {
        let _ = cx;
    }

    /// Asked once by a host that watches for the moment the session waits for the operator, before the first event.
    /// `true` means the extension takes [`Extension::set_quiet`], and no longer counts a settled run as waiting by
    /// itself: a background job or subagent run may still bring the next run. With `hold_start` (a restarted engine,
    /// which may be about to continue a run) the next session start claims no state before the first verdict. The
    /// default does not.
    fn defer_idle(&mut self, hold_start: bool) -> bool {
        let _ = hold_start;
        false
    }

    /// The host's verdict for an extension that answered [`Extension::defer_idle`]: `true` when the session waits for
    /// the operator (no run, job, subagent run or scheduled resume), `false` while something will bring a run. The
    /// default does nothing.
    fn set_quiet(&mut self, quiet: bool, cx: &mut Cx<'_>) {
        let _ = (quiet, cx);
    }

    /// The state this extension must not lose when the engine hands the session over to a rebuilt binary (the
    /// `restart_engine` tool: the old process `exec`s the new one, so nothing in memory survives). The host writes it
    /// into the session before the hand-over and hands it back through [`Extension::restore_carried`] before the new
    /// engine's first event. `None` (the default) carries nothing.
    fn carried_state(&self) -> Option<Value> {
        None
    }

    /// Takes back what [`Extension::carried_state`] returned in the engine that handed over, before the first event of
    /// this process. Only ever called for a restart this process came from. The default does nothing.
    fn restore_carried(&mut self, state: &Value) {
        let _ = state;
    }

    /// Something the host's own machinery did that this extension's state has to show: `kind` is the host's name for
    /// it ([`NOTE_RESTART`], [`NOTE_RESTART_FAILED`]) and `text` the one-line description. The default does nothing.
    fn note(&mut self, kind: &str, text: &str, cx: &mut Cx<'_>) {
        let _ = (kind, text, cx);
    }
}

/// [`Extension::note`] kind: the engine handed this session over to a rebuilt binary and this process is that build.
pub const NOTE_RESTART: &str = "restart";
/// [`Extension::note`] kind: the hand-over could not start the new binary, so the engine that asked for it keeps
/// running with the same session.
pub const NOTE_RESTART_FAILED: &str = "restart_failed";

/// A background job of the session that is still running (see [`Extension::set_running_jobs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningJob {
    /// Job id (`job-xxxxxxxx`).
    pub id: String,
    /// The tool that started it (`bash`, `subagent`).
    pub tool: String,
    /// The receipt the job was started with (what runs, or where its output goes).
    pub summary: String,
    /// Files that grow while the job runs (its output log, a subagent run's session file).
    pub logs: Vec<PathBuf>,
}

/// One call of an [`Extension::tools`] tool: the arguments the model sent, and the working directory of the session.
#[derive(Debug, Clone, Copy)]
pub struct ToolCall<'a> {
    /// The call's arguments, as the model sent them (not yet checked against the tool's schema).
    pub args: &'a Value,
    /// Working directory of the session (Pi's `ctx.cwd`).
    pub cwd: &'a str,
}

/// Number of panics after which an extension is quarantined: skipped by later dispatch and by `has_handler`.
pub const QUARANTINE_AFTER: u32 = 3;

/// Emitted once when an extension is quarantined. Taken with [`Registry::take_notices`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Name of the quarantined extension.
    pub extension: String,
    /// Human-readable description, including the last panic payload.
    pub message: String,
}

/// A registered extension and its panic record.
struct Slot {
    extension: Box<dyn Extension>,
    panics: u32,
}

impl Slot {
    fn is_quarantined(&self) -> bool {
        self.panics >= QUARANTINE_AFTER
    }

    /// Counts one panic. Returns the quarantine notice when this panic is the one that quarantines the extension.
    fn record_panic(&mut self, payload: &(dyn Any + Send)) -> Option<Notice> {
        self.panics += 1;
        (self.panics == QUARANTINE_AFTER).then(|| quarantine_notice(self.extension.name(), payload))
    }
}

/// Holds the registered extensions in load order, plus the UI state they share.
#[derive(Default)]
pub struct Registry {
    extensions: Vec<Slot>,
    ui: UiState,
    effects: Vec<Effect>,
    notices: Vec<Notice>,
}

impl Registry {
    /// Creates an empty registry with default UI state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an extension. Extensions run in the order they were registered.
    pub fn register(&mut self, extension: Box<dyn Extension>) {
        self.extensions.push(Slot { extension, panics: 0 });
    }

    /// Whether at least one registered, non-quarantined extension handles `name`. Used as a fast path by input
    /// routing: when this is `false`, no handler runs and nothing needs to wait.
    #[must_use]
    pub fn has_handler(&self, name: EventName) -> bool {
        self.extensions
            .iter()
            .any(|slot| !slot.is_quarantined() && slot.extension.handles(name))
    }

    /// The shared host UI state.
    pub fn ui(&mut self) -> &mut UiState {
        &mut self.ui
    }

    /// Returns the effects queued since the last call, in push order, and clears the queue.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// Returns the notices queued since the last call (one per quarantined extension), and clears them.
    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// Whether the extension called `name` has been quarantined. Unknown names are not quarantined.
    #[must_use]
    pub fn is_quarantined(&self, name: &str) -> bool {
        self.slot(name).is_some_and(Slot::is_quarantined)
    }

    /// How many panics the extension called `name` has raised in this registry. Unknown names give 0.
    #[must_use]
    pub fn panic_count(&self, name: &str) -> u32 {
        self.slot(name).map_or(0, |slot| slot.panics)
    }

    /// The state the registered extensions keep across a hand-over to a rebuilt binary (see
    /// [`Extension::carried_state`]), each with the name of the extension that gave it, in load order. An extension
    /// that has nothing gives none. A panic while a state is made is caught the way [`Registry::dispatch`] catches one.
    pub fn carried_state(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.carried_state()));
            match outcome {
                Ok(Some(state)) => out.push((slot.extension.name().to_string(), state)),
                Ok(None) => {}
                Err(payload) => self.notices.extend(slot.record_panic(payload.as_ref())),
            }
        }
        out
    }

    /// Hands `state` back to the extension called `name` (see [`Extension::restore_carried`]). A name no extension has
    /// any more is skipped: the state was written by another build, which may have had extensions this one has not.
    pub fn restore_carried(&mut self, name: &str, state: &Value) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() || slot.extension.name() != name {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.restore_carried(state)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Tells every extension what the host itself did (see [`Extension::note`]), its effects queued for the host.
    pub fn note(&mut self, kind: &str, text: &str) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let mark = self.effects.len();
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.note(kind, text, &mut cx)));
            if let Err(payload) = outcome {
                self.effects.truncate(mark);
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Gives every extension the away latch (see [`Extension::set_away_latch`]).
    pub fn set_away_latch(&mut self, latch: &Arc<AtomicBool>) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let latch = Arc::clone(latch);
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_away_latch(latch)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Gives every extension its settings (see [`Extension::set_settings`]).
    pub fn set_settings(&mut self, settings: &Value) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_settings(settings)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Writes the session's id and file into every extension (see [`Extension::set_session`]).
    pub fn set_session(&mut self, session: &Value) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_session(session)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Writes `list` into every extension that takes the session's task list (see [`Extension::set_todo_list`]).
    pub fn set_todo_list(&mut self, list: &Value) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_todo_list(list)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// The tools the registered extensions offer the model, each with the name of the extension that offers it, in
    /// load order. A quarantined extension offers none.
    #[must_use]
    pub fn tools(&self) -> Vec<(String, Value)> {
        self.extensions
            .iter()
            .filter(|slot| !slot.is_quarantined())
            .flat_map(|slot| {
                let name = slot.extension.name().to_string();
                slot.extension.tools().into_iter().map(move |tool| (name.clone(), tool))
            })
            .collect()
    }

    /// Runs the tool `name` of the extension that offers it, with its effects queued for the host. `None` when no
    /// extension offers it. A panic in the handler is caught the way [`Registry::dispatch`] catches one: its effects
    /// are dropped, it gives no answer, and its panic count goes up.
    pub fn call_tool(&mut self, name: &str, call: &ToolCall<'_>) -> Option<Value> {
        for slot in &mut self.extensions {
            if slot.is_quarantined() || !slot.extension.tools().iter().any(|t| t["name"] == *name) {
                continue;
            }
            let mark = self.effects.len();
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.call_tool(name, call, &mut cx)));
            return match outcome {
                Ok(answer) => answer,
                Err(payload) => {
                    self.effects.truncate(mark);
                    self.notices.extend(slot.record_panic(payload.as_ref()));
                    None
                }
            };
        }
        None
    }

    /// Runs the slash command `name` with `args` in every extension (`Extension::command`), its effects queued for
    /// the host. Returns `(extension name, answer)` for each extension that answered; `None` answers are dropped.
    pub fn command(&mut self, name: &str, args: &str) -> Vec<(String, Value)> {
        let mut answers = Vec::new();
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let mark = self.effects.len();
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.command(name, args, &mut cx)));
            match outcome {
                Ok(Some(value)) => answers.push((slot.extension.name().to_string(), value)),
                Ok(None) => {}
                Err(payload) => {
                    self.effects.truncate(mark);
                    self.notices.extend(slot.record_panic(payload.as_ref()));
                }
            }
        }
        answers
    }

    /// Runs the command `name` with `args` in the one extension called `owner` (see [`Extension::command`]), its effects
    /// queued for the host. `None` when no such extension is registered, it is quarantined, or it gives no answer. A voice
    /// phrase runs its command this way (VM-69), so no other extension sees it. A panic is caught as in [`Registry::dispatch`].
    pub fn command_of(&mut self, owner: &str, name: &str, args: &str) -> Option<Value> {
        let slot = self.extensions.iter_mut().find(|slot| slot.extension.name() == owner)?;
        if slot.is_quarantined() {
            return None;
        }
        let mark = self.effects.len();
        let mut cx = Cx {
            ui: &mut self.ui,
            effects: &mut self.effects,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.command(name, args, &mut cx)));
        match outcome {
            Ok(answer) => answer,
            Err(payload) => {
                self.effects.truncate(mark);
                self.notices.extend(slot.record_panic(payload.as_ref()));
                None
            }
        }
    }

    /// Tells every extension which background jobs are running (see [`Extension::set_running_jobs`]).
    pub fn set_running_jobs(&mut self, jobs: &[RunningJob]) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_running_jobs(jobs)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// Tells every extension whether the agent waits for its provider (see [`Extension::set_usage_waiting`]).
    pub fn set_usage_waiting(&mut self, waiting: bool) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_usage_waiting(waiting)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// [`Extension::defer_idle`] for every extension; `true` when one of them takes [`Registry::set_quiet`].
    pub fn defer_idle(&mut self, hold_start: bool) -> bool {
        let mut any = false;
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            match catch_unwind(AssertUnwindSafe(|| slot.extension.defer_idle(hold_start))) {
                Ok(wants) => any |= wants,
                Err(payload) => self.notices.extend(slot.record_panic(payload.as_ref())),
            }
        }
        any
    }

    /// Gives every extension the host's verdict (see [`Extension::set_quiet`]), its effects queued for the host.
    pub fn set_quiet(&mut self, quiet: bool) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.set_quiet(quiet, &mut cx)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    /// One tick of the host's timer: every extension gets [`Extension::tick`], its effects queued for the host.
    pub fn tick(&mut self) {
        for slot in &mut self.extensions {
            if slot.is_quarantined() {
                continue;
            }
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.tick(&mut cx)));
            if let Err(payload) = outcome {
                self.notices.extend(slot.record_panic(payload.as_ref()));
            }
        }
    }

    fn slot(&self, name: &str) -> Option<&Slot> {
        self.extensions.iter().find(|slot| slot.extension.name() == name)
    }

    /// Delivers `event` to every extension that handles its name, in load order. Returns
    /// `(extension name, answer)` for each extension that gave a non-null answer; null answers are dropped.
    ///
    /// A panic in `on_event` is caught: the extension's effects pushed during that call are removed, it gives no
    /// answer, and its panic count goes up. At [`QUARANTINE_AFTER`] panics it is quarantined and a [`Notice`]
    /// is queued. Other extensions in the same dispatch still run.
    pub fn dispatch(&mut self, event: &HostEvent) -> Vec<(String, Value)> {
        let mut answers = Vec::new();
        for slot in &mut self.extensions {
            if slot.is_quarantined() || !slot.extension.handles(event.name) {
                continue;
            }
            let mark = self.effects.len();
            let mut cx = Cx {
                ui: &mut self.ui,
                effects: &mut self.effects,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| slot.extension.on_event(event, &mut cx)));
            match outcome {
                Ok(value) if !value.is_null() => answers.push((slot.extension.name().to_string(), value)),
                Ok(_) => {}
                Err(payload) => {
                    self.effects.truncate(mark);
                    self.notices.extend(slot.record_panic(payload.as_ref()));
                }
            }
        }
        answers
    }
}

fn quarantine_notice(name: &str, payload: &(dyn Any + Send)) -> Notice {
    let last = if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_string()
    };
    Notice {
        extension: name.to_string(),
        message: format!(
            "extension {name} quarantined after {QUARANTINE_AFTER} panics; its effects for those events were dropped; last panic: {last}"
        ),
    }
}
