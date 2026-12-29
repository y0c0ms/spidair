//! [`ShellHooks`]: the configured commands, run at the agent's tool and lifecycle points.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Map, Value, json};
use spidair_agent::{LifecycleHook, ToolHook};
use spidair_types::{ContentBlock, ToolOutput, Usage};

use crate::config::{Group, HookCommand, HooksConfig};
use crate::process;
use crate::reply::{self, Problem, Reply};

/// Receives the problems that do not stop a turn: a hook that fails, times out or prints bad output.
pub type Notifier = Arc<dyn Fn(String) + Send + Sync>;

/// Claude Code's hook events, as far as this crate fires them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    PreToolUse,
    PostToolUse,
    UserPromptSubmit,
    Stop,
    SessionStart,
    SessionEnd,
    Notification,
}

impl Event {
    /// The name in the settings and in `hook_event_name`.
    fn name(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::Stop => "Stop",
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::Notification => "Notification",
        }
    }

    fn groups(self, config: &HooksConfig) -> &[Group] {
        match self {
            Self::PreToolUse => &config.pre_tool_use,
            Self::PostToolUse => &config.post_tool_use,
            Self::UserPromptSubmit => &config.user_prompt_submit,
            Self::Stop => &config.stop,
            Self::SessionStart => &config.session_start,
            Self::SessionEnd => &config.session_end,
            Self::Notification => &config.notification,
        }
    }

    /// Events a hook can refuse: a blocking hook ends the list (the hooks after it do not run), and a hook whose answer cannot
    /// be read refuses.
    fn refusable(self) -> bool {
        matches!(self, Self::PreToolUse | Self::UserPromptSubmit)
    }
}

/// The configured hook commands, as a tool hook and a lifecycle hook. Without any configured command every call is
/// a no-op: nothing is spawned.
pub struct ShellHooks {
    config: HooksConfig,
    cwd: RwLock<PathBuf>,
    session_id: RwLock<String>,
    notifier: Notifier,
    /// Set by a `continue: false` at a tool event: the run ends before its next request.
    stop: Mutex<Option<String>>,
    /// The call id, tool and input of the latest calls that have a `PostToolUse` hook, oldest first: the result comes
    /// without the arguments, and calls of one tool run at the same time.
    inputs: Mutex<VecDeque<(String, String, Value)>>,
}

/// The inputs kept for `PostToolUse`: enough for the calls of a turn and the background jobs that outlive it. The oldest go
/// first, and a result without its input gets `null`.
const KEPT_INPUTS: usize = 1024;

impl ShellHooks {
    /// Hooks from `config`, run with `cwd` as their working directory and `session_id` in their input.
    pub fn new(
        config: HooksConfig,
        cwd: impl Into<PathBuf>,
        session_id: impl Into<String>,
        notifier: Notifier,
    ) -> Self {
        Self {
            config,
            cwd: RwLock::new(cwd.into()),
            session_id: RwLock::new(session_id.into()),
            notifier,
            stop: Mutex::new(None),
            inputs: Mutex::new(VecDeque::new()),
        }
    }

    /// Another session is in place: the hooks' input names it from the next event on.
    pub fn set_session_id(&self, id: impl Into<String>) {
        *self.session_id.write().unwrap_or_else(PoisonError::into_inner) = id.into();
    }

    /// Moves the hooks to `cwd`: the commands run there from the next event on, and their input names it.
    pub fn set_cwd(&self, cwd: impl Into<PathBuf>) {
        *self.cwd.write().unwrap_or_else(PoisonError::into_inner) = cwd.into();
    }

    fn cwd(&self) -> PathBuf {
        self.cwd.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Runs the `SessionStart` hooks. The app layer calls it when the session starts (the same as
    /// [`LifecycleHook::session_start`]); their output is not used.
    pub fn fire_session_start(&self) {
        self.fire(Event::SessionStart, None, json!({}));
    }

    /// Runs the `Notification` hooks with `message` as their input. Their output is not used; a problem with a hook
    /// goes to the notifier, as for every event.
    pub fn fire_notification(&self, message: &str) {
        self.fire(Event::Notification, None, json!({"message": message}));
    }

    /// Runs the commands of `event` (those whose matcher selects `tool`) with `fields` added to the input. Returns
    /// the replies in order; an event that can be refused stops at its first refusing reply.
    fn fire(&self, event: Event, tool: Option<&str>, fields: Value) -> Vec<Reply> {
        let mut input = Map::new();
        let session_id = self.session_id.read().unwrap_or_else(PoisonError::into_inner).clone();
        input.insert("session_id".to_owned(), json!(session_id));
        input.insert("transcript_path".to_owned(), json!(""));
        input.insert("cwd".to_owned(), json!(self.cwd().display().to_string()));
        input.insert("hook_event_name".to_owned(), json!(event.name()));
        if let Value::Object(fields) = fields {
            input.extend(fields);
        }
        let bytes = Value::Object(input).to_string().into_bytes();
        let hooks = event
            .groups(&self.config)
            .iter()
            .filter(|g| g.selects(tool))
            .flat_map(|g| &g.hooks);
        let mut replies = Vec::new();
        for hook in hooks {
            let reply = self.run_one(event, hook, &bytes);
            let halt = event.refusable() && reply.refuses();
            replies.push(reply);
            if halt {
                break;
            }
        }
        replies
    }

    /// Runs one command. A problem is reported; when the hook's answer is not known because of it, the reply refuses an event
    /// that can be refused.
    fn run_one(&self, event: Event, hook: &HookCommand, input: &[u8]) -> Reply {
        if hook.kind != "command" {
            self.report(event, &format!("type \"{}\" is not supported; skipped", hook.kind));
            return Reply::default();
        }
        if hook.command.trim().is_empty() {
            self.report(event, "a hook has no \"command\"; skipped");
            return Reply::default();
        }
        let timeout = Duration::from_secs(hook.timeout.max(1));
        let reply = match process::run(&hook.command, &self.cwd(), input, timeout) {
            Ok(done) => reply::read(&done, timeout),
            Err(e) => Err(Problem::Unreadable(format!("could not start: {e}"))),
        };
        let (problem, unreadable) = match reply {
            Ok(reply) => return reply,
            Err(Problem::Failed(problem)) => (problem, false),
            Err(Problem::Unreadable(problem)) => (problem, true),
        };
        self.report(event, &problem);
        let block = (unreadable && event.refusable()).then(|| {
            format!(
                "refused: the answer of a {} hook could not be read ({problem})",
                event.name()
            )
        });
        Reply {
            block,
            ..Reply::default()
        }
    }

    fn report(&self, event: Event, problem: &str) {
        (self.notifier)(format!("hook {}: {problem}", event.name()));
    }

    /// Keeps the stop for the next `before_turn`.
    fn pend_stop(&self, reason: &str) {
        locked(&self.stop).get_or_insert_with(|| reason.to_owned());
    }

    /// The refusal of a tool event: the first stop or block; a stop also ends the run.
    fn refusal(&self, replies: Vec<Reply>) -> Option<String> {
        let mut refusal = None;
        for reply in replies {
            if let Some(stop) = reply.stop {
                self.pend_stop(&stop);
                refusal = refusal.or(Some(stop));
            }
            refusal = refusal.or(reply.block);
        }
        refusal
    }
}

impl ShellHooks {
    /// The `PreToolUse` hooks of the call `call` (empty when the caller names none), whose input is kept for its result.
    fn check(&self, call: &str, tool: &str, args: &Value) -> Result<(), String> {
        let answered = Event::PostToolUse
            .groups(&self.config)
            .iter()
            .any(|g| g.selects(Some(tool)));
        if answered {
            let mut inputs = locked(&self.inputs);
            if inputs.len() == KEPT_INPUTS {
                inputs.pop_front();
            }
            inputs.push_back((call.to_owned(), tool.to_owned(), args.clone()));
        }
        let replies = self.fire(
            Event::PreToolUse,
            Some(tool),
            json!({"tool_name": tool, "tool_input": args}),
        );
        self.refusal(replies).map_or(Ok(()), Err)
    }

    /// The `PostToolUse` hooks of a result of the call `call`, with that call's input. The tool is compared too: a tool that
    /// runs another one (`use_tool`) asks about both under one id.
    fn answer(&self, call: &str, tool: &str, mut out: ToolOutput) -> ToolOutput {
        let input = locked(&self.inputs)
            .iter()
            .rev()
            .find(|(id, name, _)| id == call && name == tool)
            .map_or(Value::Null, |(_, _, input)| input.clone());
        let response = serde_json::to_value(&out).unwrap_or(Value::Null);
        let fields = json!({"tool_name": tool, "tool_input": input, "tool_response": response});
        for reply in self.fire(Event::PostToolUse, Some(tool), fields) {
            if let Some(stop) = reply.stop {
                self.pend_stop(&stop);
            }
            if let Some(block) = reply.block {
                out.content.push(ContentBlock::text(format!("[hook] {block}")));
            }
            if let Some(context) = reply.context {
                out.content.push(ContentBlock::text(context));
            }
        }
        out
    }
}

impl ToolHook for ShellHooks {
    fn before(&self, tool: &str, args: &Value) -> Result<(), String> {
        self.check("", tool, args)
    }

    fn before_call(&self, tool_call_id: &str, tool: &str, args: &Value) -> Result<(), String> {
        self.check(tool_call_id, tool, args)
    }

    fn after(&self, tool: &str, out: ToolOutput) -> ToolOutput {
        self.answer("", tool, out)
    }

    fn after_result(&self, tool_call_id: &str, tool: &str, out: ToolOutput) -> ToolOutput {
        self.answer(tool_call_id, tool, out)
    }
}

impl LifecycleHook for ShellHooks {
    fn session_start(&self) {
        self.fire_session_start();
    }

    fn prompt_submit(&self, prompt: &str) -> Result<(), String> {
        let replies = self.fire(Event::UserPromptSubmit, None, json!({"prompt": prompt}));
        if replies.iter().any(|r| r.context.is_some()) {
            self.report(
                Event::UserPromptSubmit,
                "additionalContext is not delivered to the model yet",
            );
        }
        replies.into_iter().find_map(|r| r.stop.or(r.block)).map_or(Ok(()), Err)
    }

    fn before_turn(&self, _turn: u32) -> Result<(), String> {
        locked(&self.stop).take().map_or(Ok(()), Err)
    }

    fn turn_end(&self, _turn: u32, _usage: &Usage) {
        for reply in self.fire(Event::Stop, None, json!({"stop_hook_active": false})) {
            if reply.block.is_some() {
                self.report(Event::Stop, "block ignored: the run cannot continue from Stop yet");
            }
            if reply.stop.is_some() {
                self.report(Event::Stop, "continue: false ignored: the run is already ending");
            }
        }
    }

    fn session_end(&self) {
        self.fire(Event::SessionEnd, None, json!({}));
    }
}

/// The guarded value; a poisoned lock (a panicked hook thread) is still usable.
fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
