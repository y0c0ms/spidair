//! The plan gate: refusals while planning, passes when off, and the prompt section.

use serde_json::{Value, json};
use spidair_agent::ToolHook;
use spidair_plan::{PLAN_PROMPT_SECTION, PlanGate, PlanMode, READ_ONLY_TOOLS};
use spidair_types::ToolOutput;

fn planning() -> (PlanMode, PlanGate) {
    let mode = PlanMode::default();
    mode.set(true);
    let gate = PlanGate::new(mode.clone());
    (mode, gate)
}

#[test]
fn plan_mode_is_off_by_default() {
    assert!(!PlanMode::default().enabled());
}

#[test]
fn toggle_flips_and_clones_share_the_flag() {
    let mode = PlanMode::default();
    let other = mode.clone();
    assert!(mode.toggle());
    assert!(other.enabled());
    assert!(!other.toggle());
    assert!(!mode.enabled());
    other.set(true);
    assert!(mode.enabled());
}

#[test]
fn edit_and_write_are_refused_while_planning() {
    let (_mode, gate) = planning();
    for tool in ["edit", "write"] {
        let err = gate.before(tool, &json!({})).expect_err(tool);
        assert!(
            err.starts_with(&format!("plan mode: \"{tool}\" is refused while planning (read-only)")),
            "{err}"
        );
        assert!(err.contains("propose_plan"), "{err}");
    }
}

#[test]
fn mutating_bash_is_refused_with_the_reason() {
    let (_mode, gate) = planning();
    let err = gate
        .before("bash", &json!({"command": "rm -rf target"}))
        .expect_err("rm");
    assert!(err.contains("\"bash\" is refused while planning (read-only)"), "{err}");
    assert!(err.contains("`rm`"), "{err}");
    assert!(err.contains("propose_plan"), "{err}");
}

#[test]
fn read_only_bash_passes() {
    let (_mode, gate) = planning();
    assert!(gate.before("bash", &json!({"command": "git status && ls"})).is_ok());
}

#[test]
fn bash_without_a_command_string_is_refused() {
    let (_mode, gate) = planning();
    assert!(gate.before("bash", &json!({"cmd": "ls"})).is_err());
}

#[test]
fn read_tools_pass_while_planning() {
    let (_mode, gate) = planning();
    for tool in [
        "read",
        "grep",
        "find",
        "ls",
        "web_search",
        "fetch_content",
        "get_search_content",
        "propose_plan",
    ] {
        assert!(READ_ONLY_TOOLS.contains(&tool), "{tool} missing from READ_ONLY_TOOLS");
        assert!(gate.before(tool, &json!({})).is_ok(), "{tool} should pass");
    }
}

#[test]
fn unknown_tools_are_refused_while_planning() {
    let (_mode, gate) = planning();
    for tool in ["mcp__github__create_issue", "some_extension_tool"] {
        let err = gate.before(tool, &json!({})).expect_err(tool);
        assert!(err.contains(&format!("\"{tool}\" is refused while planning")), "{err}");
        assert!(err.contains("not on the read-only tool list"), "{err}");
    }
}

#[test]
fn disabled_gate_passes_everything() {
    let mode = PlanMode::default();
    let gate = PlanGate::new(mode);
    let calls: [(&str, Value); 4] = [
        ("edit", json!({})),
        ("write", json!({})),
        ("bash", json!({"command": "rm -rf /"})),
        ("mcp__x", json!({})),
    ];
    for (tool, args) in calls {
        assert!(
            gate.before(tool, &args).is_ok(),
            "{tool} should pass when plan mode is off"
        );
    }
}

#[test]
fn gate_follows_the_shared_mode() {
    let mode = PlanMode::default();
    let gate = PlanGate::new(mode.clone());
    assert!(gate.before("edit", &json!({})).is_ok());
    mode.toggle();
    assert!(gate.before("edit", &json!({})).is_err());
    mode.toggle();
    assert!(gate.before("edit", &json!({})).is_ok());
}

#[test]
fn after_passes_the_output_through() {
    let (_mode, gate) = planning();
    let out = gate.after("bash", ToolOutput::text("kept"));
    assert_eq!(out, ToolOutput::text("kept"));
}

#[test]
fn prompt_section_is_short_and_says_what_to_do() {
    assert!(PLAN_PROMPT_SECTION.lines().count() < 15);
    assert!(PLAN_PROMPT_SECTION.contains("read-only"));
    assert!(PLAN_PROMPT_SECTION.contains("propose_plan"));
    assert!(PLAN_PROMPT_SECTION.contains("do not edit") || PLAN_PROMPT_SECTION.contains("Do not edit"));
}

/// The refusal is the gate's (awaited before any approval prompt), not only `before`'s: a plan refusal never reaches
/// the user as an approval request.
#[tokio::test]
async fn refusal_comes_from_the_gate_before_any_approval() {
    let (_mode, gate) = planning();
    let args = json!({"path": "a.txt", "content": "x"});
    let refused = ToolHook::gate(&gate, "call-1", "write", &args).await;
    assert!(refused.is_err_and(|text| text.contains("\"write\" is refused while planning")));
    let read = json!({"path": "a.txt"});
    assert!(ToolHook::gate(&gate, "call-2", "read", &read).await.is_ok());
}
