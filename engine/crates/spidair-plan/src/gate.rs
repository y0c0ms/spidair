// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/tools/plan-mode-guard.ts @ v18.20.0
// (refusal wording and the rule that the working tree stays read-only while planning).

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_types::{BoxFuture, ToolOutput};

use crate::PlanMode;
use crate::classify::{Verdict, classify_bash};

/// Tools that never change the working tree and pass while planning. Extension and MCP tools are refused unless
/// listed here: add a tool only when it cannot write files or run commands. The loaders (`enable_tools`, `tool_search`)
/// only load tools into the registry, and the tools they load are gated when they run. `use_tool` is not listed: it is
/// judged by the tool it runs (see [`PlanGate`]).
///
/// The session tools (`todo`, `afk`, `feedback`, `answer`, `ask`, `progress`, `ask_user_question`) change the session's
/// state, not files or processes; `recall`, `describe_image` and the web and model answers only read. `job` is judged by
/// its action (see [`PlanGate`]): `wait` and `status` pass, `cancel` is refused, since it stops a process. `subagent`
/// and `restart_engine` are not listed (a child can write; a restart replaces the engine).
pub const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "web_search",
    "fetch_content",
    "get_search_content",
    "propose_plan",
    "enable_tools",
    "tool_search",
    "todo",
    // The operator's own list, outside the project: plan mode keeps the project as it is.
    "reminders",
    "afk",
    "feedback",
    "answer",
    "ask",
    "progress",
    "ask_user_question",
    "recall",
    "describe_image",
    "gemini_answer",
    "codex_answer",
    "source_check",
    "reuse_scout",
];

/// Checks tool calls while plan mode is on: `edit` and `write` are refused, `bash` only when its classifier says it is
/// read-only, `use_tool` runs the tool it names only when that tool passes, the [`READ_ONLY_TOOLS`] pass, and any other
/// tool is refused. With plan mode off every call passes.
#[derive(Debug, Clone)]
pub struct PlanGate {
    mode: PlanMode,
}

impl PlanGate {
    /// A gate that reads `mode`.
    pub fn new(mode: PlanMode) -> Self {
        Self { mode }
    }
}

/// The refusal text: what was refused, then how to leave plan mode.
fn refusal(what: &str) -> String {
    format!("plan mode: {what}. Propose a plan with propose_plan; the user approves it to leave plan mode.")
}

impl PlanGate {
    /// The refusal for the call while planning, or `Ok` (plan mode off, or a read-only call).
    fn check(&self, tool: &str, args: &Value) -> Result<(), String> {
        if !self.mode.enabled() {
            return Ok(());
        }
        match tool {
            "edit" | "write" => Err(refusal(&format!("\"{tool}\" is refused while planning (read-only)"))),
            "bash" => match args.get("command").and_then(Value::as_str) {
                None => Err(refusal("\"bash\" call has no command string")),
                Some(command) => match classify_bash(command) {
                    Verdict::ReadOnly => Ok(()),
                    Verdict::Mutating(reason) => Err(refusal(&format!(
                        "\"bash\" is refused while planning (read-only): {reason}"
                    ))),
                },
            },
            // The registry's dispatcher (spidair-lazy's `USE_TOOL`): the call is the tool it names, with its arguments.
            "use_tool" => match args.get("name").and_then(Value::as_str) {
                None => Err(refusal("\"use_tool\" call has no tool name")),
                Some(name) => self.check(name, &dispatched_arguments(args)),
            },
            // The name Node gave a tool, which a session's summary still says (`vcc_recall`): the engine's own tool runs.
            _ if spidair_lazy::engine_tool(tool).is_some_and(|engine| READ_ONLY_TOOLS.contains(&engine)) => Ok(()),
            // `job` is judged by its action: waiting for or reading a job is read-only, stopping one is not.
            "job" => match args.get("action").and_then(Value::as_str) {
                Some("wait" | "status") => Ok(()),
                Some("cancel") => Err(refusal(
                    "\"job\" cancel is refused while planning (it stops a running job)",
                )),
                _ => Err(refusal(
                    "\"job\" call needs action \"wait\" or \"status\" while planning",
                )),
            },
            _ if READ_ONLY_TOOLS.contains(&tool) => Ok(()),
            _ => Err(refusal(&format!(
                "\"{tool}\" is refused while planning (read-only): not on the read-only tool list"
            ))),
        }
    }
}

/// The `arguments` of a `use_tool` call as the tool it runs sees them: an object, or a JSON object string (the registry
/// takes both). Anything else is `null`, which a bash call refuses for having no command.
fn dispatched_arguments(args: &Value) -> Value {
    match args.get("arguments") {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(Value::Null),
        Some(value) => value.clone(),
        None => Value::Null,
    }
}

impl ToolHook for PlanGate {
    /// Refuses in `gate` (the agent awaits every gate before any `before`, and the approval prompt is a gate), so a
    /// plan refusal never reaches the user as an approval request.
    fn gate(&self, _tool_call_id: &str, tool: &str, args: &Value) -> BoxFuture<'_, Result<(), String>> {
        let verdict = self.check(tool, args);
        Box::pin(async move { verdict })
    }

    fn before(&self, tool: &str, args: &Value) -> Result<(), String> {
        self.check(tool, args)
    }

    fn after(&self, _tool: &str, out: ToolOutput) -> ToolOutput {
        out
    }
}
