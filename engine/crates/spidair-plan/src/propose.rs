// Adapted from oh-my-pi (MIT, Copyright (c) 2025 Mario Zechner), packages/coding-agent/src/plan-mode/approved-plan.ts
// and plan-handoff.ts @ v18.20.0 (the plan proposal and approval handoff; the file and title handling is not ported).

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::PlanMode;

/// Name of the tool the model calls to propose its plan.
pub const PROPOSE_PLAN: &str = "propose_plan";

/// The user's answer to a proposed plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// Leave plan mode and proceed.
    Approved,
    /// Stay in plan mode; the text is the user's feedback for the model.
    Rejected(String),
    /// Nobody can answer (headless run): the plan is kept for the caller to show.
    Unavailable,
}

/// Asks the user to approve a plan (the TUI popup, or a headless policy).
pub trait PlanApproval: Send + Sync {
    /// Blocks until the user answers for `plan` (the full plan text).
    fn approve(&self, plan: &str) -> Approval;
}

/// The `propose_plan` tool: records the plan, asks for approval, and turns plan mode off when approved.
pub struct ProposePlan {
    mode: PlanMode,
    approver: Arc<dyn PlanApproval>,
    last: Mutex<Option<String>>,
}

impl ProposePlan {
    /// The tool for `mode`, asking `approver` for each plan.
    pub fn new(mode: PlanMode, approver: Arc<dyn PlanApproval>) -> Self {
        Self {
            mode,
            approver,
            last: Mutex::new(None),
        }
    }

    /// The most recent plan proposed, kept for the caller to print when no approver was available.
    pub fn last_plan(&self) -> Option<String> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Records the plan, asks for approval and answers the model.
    fn propose(&self, args: &Value) -> ToolOutput {
        let Some(plan) = args.get("plan").and_then(Value::as_str) else {
            return ToolOutput::error("propose_plan needs a \"plan\" string");
        };
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(plan.to_owned());
        match self.approver.approve(plan) {
            Approval::Approved => {
                self.mode.set(false);
                ToolOutput::text("Plan approved; plan mode is off. Proceed.")
            }
            Approval::Rejected(feedback) => ToolOutput::text(feedback),
            Approval::Unavailable => ToolOutput::text("no approver available: plan recorded, plan mode stays on"),
        }
    }
}

impl Tool for ProposePlan {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: PROPOSE_PLAN.into(),
            description:
                "Propose the plan for the task while plan mode is on. The user approves it to leave plan mode, \
                          or sends feedback to revise it."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {"plan": {"type": "string", "description": "The full plan, in markdown."}},
                "required": ["plan"],
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        let out = self.propose(&args);
        Box::pin(std::future::ready(Ok(ToolOutcome::Done(out))))
    }
}
