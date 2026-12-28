//! The role-bash gate: a 1:1 port of the Node `index.test.ts`. Every case keeps its prompt, command and expected
//! refusal text. Node's `run(prompt, command)` returning undefined is `Ok(())`; returning `{ block, reason }` is
//! `Err(reason)`.

use serde_json::{Value, json};
use spidair_agent::ToolHook;
use spidair_rolebash::RoleBashGate;

const LEAD_PROMPT: &str = "<active_agent name=\"spidair-lead\"/>\n\nYou lead one area.";
const MANAGER_PROMPT: &str = "<active_agent name=\"spidair-manager\"/>\n\nYou are the manager.";
const WORKER_PROMPT: &str = "<active_agent name=\"spidair-worker\"/>\n\nYou edit files.";
const MAIN_PROMPT: &str = "You are Claude Code, a coding assistant.";

/// The outcome of a bash call with `command` under `prompt`, through `before` (Node's `run`). No gate (the prompt is
/// not a restricted role) is `Ok`.
fn outcome(prompt: Option<&str>, command: &Value) -> Result<(), String> {
    match RoleBashGate::for_prompt(prompt) {
        None => Ok(()),
        Some(gate) => gate.before("bash", &json!({"command": command})),
    }
}

/// The outcome through `gate` (the approval-prompt path), with the same mapping as [`outcome`].
async fn gated(prompt: Option<&str>, args: &Value) -> Result<(), String> {
    match RoleBashGate::for_prompt(prompt) {
        None => Ok(()),
        Some(gate) => gate.gate("id", "bash", args).await,
    }
}

#[tokio::test]
async fn lead_refuses_in_gate_and_before_with_the_same_text() {
    // Node registers one tool_call handler. A ToolHook is not registered, so the port checks the two refusal paths
    // instead: `gate` (before the approval prompt) and `before` both refuse with the same text.
    let gate = RoleBashGate::for_prompt(Some(LEAD_PROMPT)).expect("lead is restricted");
    let args = json!({"command": "echo x > f"});
    let from_before = gate.before("bash", &args).expect_err("before refuses");
    let from_gate = gate.gate("t1", "bash", &args).await.expect_err("gate refuses");
    assert_eq!(from_gate, from_before);
    assert!(
        from_gate.starts_with("bash is restricted for role spidair-lead: redirect: '> f'"),
        "{from_gate}"
    );
}

#[tokio::test]
async fn lead_git_status_passes() {
    assert_eq!(outcome(Some(LEAD_PROMPT), &json!("git status")), Ok(()));
    assert_eq!(
        gated(Some(LEAD_PROMPT), &json!({"command": "git status"})).await,
        Ok(())
    );
}

#[test]
fn lead_echo_redirect_is_refused_with_the_rule_and_the_delegate_text() {
    let reason = outcome(Some(LEAD_PROMPT), &json!("echo x > f")).expect_err("refused");
    assert_eq!(
        reason,
        "bash is restricted for role spidair-lead: redirect: '> f' writes outside /tmp and /dev/null. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.",
    );
    assert!(reason.contains("delegate file edits to a worker"), "{reason}");
}

#[test]
fn manager_gets_the_same_restriction_and_names_itself_in_the_refusal() {
    assert_eq!(outcome(Some(MANAGER_PROMPT), &json!("git merge origin/x")), Ok(()));
    let reason = outcome(Some(MANAGER_PROMPT), &json!("rm -rf x")).expect_err("refused");
    assert!(
        reason.starts_with("bash is restricted for role spidair-manager: program: rm is not an allowed command."),
        "{reason}"
    );
}

#[test]
fn lead_compound_line_is_refused_if_any_command_fails() {
    assert!(outcome(Some(LEAD_PROMPT), &json!("git status && rm -rf x")).is_err());
    assert_eq!(outcome(Some(LEAD_PROMPT), &json!("git status && git diff")), Ok(()));
}

#[test]
fn lead_git_push_to_main_is_refused_a_feature_branch_passes() {
    let reason = outcome(Some(LEAD_PROMPT), &json!("git push origin main")).expect_err("refused");
    assert!(reason.contains("push-main"), "{reason}");
    assert_eq!(outcome(Some(LEAD_PROMPT), &json!("git push origin lead-bash")), Ok(()));
}

#[test]
fn lead_eb_wrapping_a_disallowed_command_is_refused_eb_git_status_passes() {
    assert!(outcome(Some(LEAD_PROMPT), &json!("eb rm -rf x")).is_err());
    assert_eq!(outcome(Some(LEAD_PROMPT), &json!("eb git status")), Ok(()));
}

#[test]
fn workers_keep_normal_bash_nothing_is_refused() {
    assert_eq!(outcome(Some(WORKER_PROMPT), &json!("echo x > f")), Ok(()));
    assert_eq!(outcome(Some(WORKER_PROMPT), &json!("rm -rf x")), Ok(()));
}

#[test]
fn the_main_session_no_role_tag_keeps_normal_bash() {
    assert_eq!(outcome(Some(MAIN_PROMPT), &json!("echo x > f")), Ok(()));
    assert_eq!(outcome(Some(MAIN_PROMPT), &json!("rm -rf x")), Ok(()));
}

#[test]
fn unknown_roles_keep_normal_bash_including_a_made_up_role_that_looks_restricted() {
    assert_eq!(
        outcome(Some("<active_agent name=\"spidair-reviewer\"/>"), &json!("rm -rf x")),
        Ok(())
    );
    assert_eq!(
        outcome(Some("<active_agent name=\"spidair-lead-x\"/>"), &json!("rm -rf x")),
        Ok(())
    );
}

#[test]
fn a_prompt_that_cannot_be_read_is_not_a_restricted_role_no_change_in_behaviour() {
    // Node's broken `getSystemPrompt` throws; in Rust an unreadable prompt is `None`.
    assert!(RoleBashGate::for_prompt(None).is_none());
    assert_eq!(outcome(None, &json!("echo x > f")), Ok(()));
}

#[test]
fn only_the_bash_tool_is_restricted() {
    let gate = RoleBashGate::for_prompt(Some(LEAD_PROMPT)).expect("lead is restricted");
    assert_eq!(gate.before("write", &json!({"path": "f"})), Ok(()));
}

#[test]
fn fail_closed_a_restricted_role_with_a_missing_command_is_refused() {
    let gate = RoleBashGate::for_prompt(Some(LEAD_PROMPT)).expect("lead is restricted");
    let reason = gate.before("bash", &json!({})).expect_err("refused");
    assert_eq!(
        reason,
        "bash is restricted for role spidair-lead: program: no command. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker.",
    );
}

#[test]
fn fail_closed_a_restricted_role_with_a_non_string_command_is_refused() {
    // Node's "a parse that throws" test has no Rust form: a JSON value cannot throw on read. The closest case is a
    // command that is not a string, which the gate refuses for a restricted role.
    assert!(outcome(Some(LEAD_PROMPT), &json!(42)).is_err());
}

#[tokio::test]
async fn gate_refuses_a_missing_command_before_the_approval_prompt() {
    let reason = gated(Some(LEAD_PROMPT), &json!({})).await.expect_err("refused");
    assert!(
        reason.starts_with("bash is restricted for role spidair-lead: program: no command."),
        "{reason}"
    );
}
