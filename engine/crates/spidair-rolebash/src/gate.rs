//! The role-bash `ToolHook` gate: refuses a restricted role's bash calls the policy does not allow, before the approval
//! prompt. Port of the Node `role-bash` extension's `tool_call` handler (index.ts).

use serde_json::Value;
use spidair_agent::ToolHook;
use spidair_types::{BoxFuture, ToolOutput};

use crate::policy::{Verdict, decide_bash, is_restricted_role, refusal_message, role_of};

/// Refuses the bash calls of a restricted role (lead, manager) that the policy does not allow. Other tools, and bash
/// for any other role, pass unchanged.
#[derive(Debug, Clone)]
pub struct RoleBashGate {
    role: String,
}

impl RoleBashGate {
    /// The gate for a session whose system prompt names a restricted role, or `None` when the session is not
    /// restricted. A prompt that cannot be read (`None`) is not restricted.
    pub fn for_prompt(system_prompt: Option<&str>) -> Option<Self> {
        let role = role_of(system_prompt)?;
        is_restricted_role(role).then(|| Self { role: role.to_owned() })
    }

    /// The restricted role this gate enforces.
    pub fn role(&self) -> &str {
        &self.role
    }

    /// The refusal for the call, or `Ok` when it may run.
    fn check(&self, tool: &str, args: &Value) -> Result<(), String> {
        if tool != "bash" {
            return Ok(());
        }
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        if command.is_empty() {
            return Err(refusal_message(&self.role, "program", "no command"));
        }
        match decide_bash(command) {
            Verdict::Allowed => Ok(()),
            Verdict::Refused { rule, detail } => Err(refusal_message(&self.role, &rule, &detail)),
        }
    }
}

impl ToolHook for RoleBashGate {
    /// Refuses in `gate` (the agent awaits every gate before any `before`, and the approval prompt is a gate), so a
    /// refused call never reaches the approval prompt. The chain position is set by the wiring, not here.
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
