// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/tools/plan-mode-guard.ts @ v18.20.0
// (refusal wording and the rule that the working tree stays read-only while planning).

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_types::{BoxFuture, ToolOutput};

use crate::PlanMode;
use crate::classify::{Verdict, classify_bash};

/// Tools that never change the working tree and pass while planning. Extension and MCP tools are refused unless
/// listed here: add a tool only when it cannot write files or run commands.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "grep",
    "find",
    "ls",
    "web_search",
    "fetch_content",
    "get_search_content",
    "propose_plan",
];

/// Checks tool calls while plan mode is on: `edit` and `write` are refused, `bash` only when its classifier says it is
/// read-only, the [`READ_ONLY_TOOLS`] pass, and any other tool is refused. With plan mode off every call passes.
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
            _ if READ_ONLY_TOOLS.contains(&tool) => Ok(()),
            _ => Err(refusal(&format!(
                "\"{tool}\" is refused while planning (read-only): not on the read-only tool list"
            ))),
        }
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
