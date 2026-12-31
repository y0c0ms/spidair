//! `propose_plan`: approval outcomes and the mode state after each.

use std::sync::{Arc, Mutex};

use serde_json::json;
use spidair_agent::ToolHook;
use spidair_plan::{Approval, PlanApproval, PlanGate, PlanMode, ProposePlan};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};

/// An approver that answers with a fixed value and records the plans it was shown.
struct Fixed {
    answer: Approval,
    seen: Mutex<Vec<String>>,
}

impl Fixed {
    fn new(answer: Approval) -> Arc<Self> {
        Arc::new(Self {
            answer,
            seen: Mutex::new(Vec::new()),
        })
    }
}

impl PlanApproval for Fixed {
    fn approve(&self, plan: &str) -> Approval {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(plan.to_owned());
        self.answer.clone()
    }
}

/// Runs `propose_plan` with `args` and returns its output.
async fn run(tool: &ProposePlan, args: serde_json::Value) -> ToolOutput {
    match tool.execute("call-1".into(), args, ToolContext::default()).await {
        Ok(ToolOutcome::Done(out)) => out,
        other => panic!("unexpected outcome: {other:?}"),
    }
}

fn planning(answer: Approval) -> (PlanMode, Arc<Fixed>, ProposePlan) {
    let mode = PlanMode::default();
    mode.set(true);
    let approver = Fixed::new(answer);
    let tool = ProposePlan::new(mode.clone(), approver.clone());
    (mode, approver, tool)
}

#[tokio::test]
async fn approved_turns_plan_mode_off() {
    let (mode, approver, tool) = planning(Approval::Approved);
    let out = run(&tool, json!({"plan": "1. edit lib.rs"})).await;
    assert_eq!(blocks_text(&out.content), "Plan approved; plan mode is off. Proceed.");
    assert!(!out.is_error);
    assert!(!mode.enabled());
    assert_eq!(
        approver
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["1. edit lib.rs"]
    );
    assert_eq!(tool.last_plan().as_deref(), Some("1. edit lib.rs"));
}

#[tokio::test]
async fn approval_lets_the_gate_pass_edits() {
    let (mode, _approver, tool) = planning(Approval::Approved);
    let gate = PlanGate::new(mode.clone());
    assert!(gate.before("edit", &json!({})).is_err());
    run(&tool, json!({"plan": "go"})).await;
    assert!(gate.before("edit", &json!({})).is_ok());
}

#[tokio::test]
async fn rejected_keeps_plan_mode_and_returns_feedback() {
    let (mode, _approver, tool) = planning(Approval::Rejected("also cover the error path".into()));
    let out = run(&tool, json!({"plan": "1. draft"})).await;
    assert_eq!(blocks_text(&out.content), "also cover the error path");
    assert!(mode.enabled());
    assert_eq!(tool.last_plan().as_deref(), Some("1. draft"));
}

#[tokio::test]
async fn unavailable_keeps_plan_mode_and_keeps_the_plan() {
    let (mode, _approver, tool) = planning(Approval::Unavailable);
    let out = run(&tool, json!({"plan": "1. headless plan"})).await;
    assert_eq!(
        blocks_text(&out.content),
        "no approver available: plan recorded, plan mode stays on"
    );
    assert!(mode.enabled());
    assert_eq!(tool.last_plan().as_deref(), Some("1. headless plan"));
}

#[tokio::test]
async fn missing_plan_is_an_error_and_changes_nothing() {
    let (mode, approver, tool) = planning(Approval::Approved);
    let out = run(&tool, json!({"text": "wrong key"})).await;
    assert!(out.is_error);
    assert!(mode.enabled());
    assert!(
        approver
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    assert_eq!(tool.last_plan(), None);
}

#[test]
fn definition_takes_a_plan_string() {
    let (_mode, _approver, tool) = planning(Approval::Approved);
    let def = tool.definition();
    assert_eq!(def.name, "propose_plan");
    assert_eq!(def.parameters["required"], json!(["plan"]));
    assert_eq!(def.parameters["properties"]["plan"]["type"], "string");
}
