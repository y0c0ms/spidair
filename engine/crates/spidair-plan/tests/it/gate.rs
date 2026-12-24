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

/// The loaders pass while planning: `enable_tools` and `tool_search` only load tools into the registry, so a plan
/// that needs `propose_plan` (or a read-only bundle) can load it. The tools they load are gated when they run.
#[test]
fn the_loaders_pass_while_planning() {
    let (_mode, gate) = planning();
    assert!(READ_ONLY_TOOLS.contains(&"enable_tools"));
    assert!(READ_ONLY_TOOLS.contains(&"tool_search"));
    assert!(gate.before("enable_tools", &json!({"bundle": "plan"})).is_ok());
    assert!(gate.before("tool_search", &json!({"query": "web search"})).is_ok());
}

/// `use_tool` is judged by the tool it runs: a read-only dormant tool passes, a write or a mutating command is refused
/// with the refusal of that tool, and a call without a tool name is refused.
#[test]
fn use_tool_is_judged_by_the_tool_it_runs() {
    let (_mode, gate) = planning();
    let call = |name: &str, arguments: Value| json!({"name": name, "arguments": arguments});
    assert!(
        gate.before("use_tool", &call("web_search", json!({"query": "x"})))
            .is_ok()
    );
    assert!(
        gate.before("use_tool", &call("propose_plan", json!({"plan": "1. go"})))
            .is_ok()
    );
    assert!(
        gate.before("use_tool", &call("bash", json!({"command": "git status"})))
            .is_ok()
    );
    // A JSON object string is the same arguments (the registry accepts both forms).
    assert!(
        gate.before("use_tool", &call("bash", json!("{\"command\": \"git status\"}")))
            .is_ok()
    );
    let err = gate
        .before("use_tool", &call("edit", json!({"path": "a.txt"})))
        .expect_err("edit");
    assert!(err.contains("\"edit\" is refused while planning (read-only)"), "{err}");
    let err = gate
        .before("use_tool", &call("bash", json!({"command": "rm -rf target"})))
        .expect_err("rm");
    assert!(err.contains("\"bash\" is refused while planning (read-only)"), "{err}");
    let err = gate
        .before("use_tool", &call("mcp__github__create_issue", json!({})))
        .expect_err("mcp");
    assert!(
        err.contains("\"mcp__github__create_issue\" is refused while planning"),
        "{err}"
    );
    let err = gate.before("use_tool", &json!({"arguments": {}})).expect_err("no name");
    assert!(err.contains("\"use_tool\" call has no tool name"), "{err}");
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
    // propose_plan is declared while planning: the section does not tell the model to load it first.
    assert!(!PLAN_PROMPT_SECTION.contains("enable_tools"));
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

/// The session tools pass while planning: `todo`, `afk`, `feedback`, `answer`, `ask`, `progress` and `ask_user_question`
/// change the session's state (the task list, a note, the questions asked), not files or processes.
#[test]
fn session_tools_pass_while_planning() {
    let (_mode, gate) = planning();
    for tool in [
        "todo",
        "afk",
        "feedback",
        "answer",
        "ask",
        "progress",
        "ask_user_question",
    ] {
        assert!(READ_ONLY_TOOLS.contains(&tool), "{tool} missing from READ_ONLY_TOOLS");
        assert!(gate.before(tool, &json!({})).is_ok(), "{tool} should pass");
    }
}

/// The lookups pass while planning: `recall` (the session's history), `describe_image`, and the web and model answers
/// (`gemini_answer`, `codex_answer`, `source_check`), which only read.
#[test]
fn lookup_tools_pass_while_planning() {
    let (_mode, gate) = planning();
    for tool in [
        "recall",
        "describe_image",
        "gemini_answer",
        "codex_answer",
        "source_check",
    ] {
        assert!(READ_ONLY_TOOLS.contains(&tool), "{tool} missing from READ_ONLY_TOOLS");
        assert!(gate.before(tool, &json!({})).is_ok(), "{tool} should pass");
    }
}

/// A session Node compacted tells the model to use `vcc_recall`, which runs the engine's `recall`: it was refused by its name.
#[test]
fn the_names_a_node_summary_gives_the_lookups_pass_while_planning() {
    let (_mode, gate) = planning();
    for tool in ["vcc_recall", "tuck_recall"] {
        assert!(gate.before(tool, &json!({"query": "x"})).is_ok(), "{tool}");
        let dispatched = json!({"name": tool, "arguments": {"query": "x"}});
        assert!(gate.before("use_tool", &dispatched).is_ok(), "{tool}");
    }
    assert!(
        gate.before("vcc_search", &json!({})).is_err(),
        "a name the engine has no tool for"
    );
}

/// `job` is judged by its action: `wait` and `status` pass, `cancel` is refused (it stops a running job), and a call
/// without an action is refused. `use_tool` judges the job it dispatches the same way.
#[test]
fn job_waits_and_reports_but_does_not_cancel_while_planning() {
    let (_mode, gate) = planning();
    assert!(
        !READ_ONLY_TOOLS.contains(&"job"),
        "job is judged by its action, not listed"
    );
    for action in ["wait", "status"] {
        assert!(
            gate.before("job", &json!({"action": action, "id": "j1"})).is_ok(),
            "{action}"
        );
    }
    let err = gate
        .before("job", &json!({"action": "cancel", "id": "j1"}))
        .expect_err("cancel");
    assert!(err.contains("\"job\" cancel is refused while planning"), "{err}");
    let err = gate.before("job", &json!({"id": "j1"})).expect_err("no action");
    assert!(
        err.contains("\"job\" call needs action \"wait\" or \"status\""),
        "{err}"
    );
    assert!(
        gate.before(
            "use_tool",
            &json!({"name": "job", "arguments": {"action": "status", "id": "j1"}})
        )
        .is_ok()
    );
    let err = gate
        .before(
            "use_tool",
            &json!({"name": "job", "arguments": {"action": "cancel", "id": "j1"}}),
        )
        .expect_err("dispatched cancel");
    assert!(err.contains("cancel is refused"), "{err}");
}

/// What stays refused while planning: `subagent` and `restart_engine` (a child can write; a restart replaces the
/// engine), `write` and `edit`, also when dispatched through `use_tool`.
#[test]
fn subagent_restart_and_writers_stay_refused_while_planning() {
    let (_mode, gate) = planning();
    for tool in ["subagent", "restart_engine", "write", "edit"] {
        assert!(!READ_ONLY_TOOLS.contains(&tool), "{tool} must not be listed");
        let err = gate.before(tool, &json!({})).expect_err(tool);
        assert!(err.contains(&format!("\"{tool}\" is refused while planning")), "{err}");
        let err = gate
            .before("use_tool", &json!({"name": tool, "arguments": {}}))
            .expect_err(tool);
        assert!(err.contains(&format!("\"{tool}\" is refused while planning")), "{err}");
    }
}
