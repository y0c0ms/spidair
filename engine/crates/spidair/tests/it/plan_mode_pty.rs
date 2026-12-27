//! Plan mode in the built binary, in a pty, against the Anthropic mock: `/plan`, a prompt that names no bundle, and the
//! model reaches `propose_plan` the way a model without native tool changes does: it loads the plan bundle with
//! `enable_tools` and calls the loaded tool through `use_tool`. The plan opens on the Plan tab with Accept, Deny and
//! Comment; accepting it answers the proposal with "plan mode is off".
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]

use std::time::Instant;

use serde_json::{Value, json};

use crate::interactive_pty::{Harness, MODEL, WAIT};
use crate::support::mock as loop_mock;

/// The plan the model proposes.
const PLAN: &str = "1. Read the migration files.\n2. Add the column in migrate.rs.\n3. Run the migration tests.";

/// The prompt typed after the plan is accepted; the model answers it with a write.
const WRITE_PROMPT: &str = "NOTE-AFTER-PLAN";
/// The file that write makes.
const NOTE: &str = "after-plan.txt";

/// The model's answers by the request: the bundle's `enable_tools` call, then the loaded tool through `use_tool`, then
/// the text after the user accepted the plan (the proposal's answer is in that request), then a write for the next
/// prompt and a text after its result.
fn plan_route(body: &Value) -> loop_mock::Reply {
    let asked_to_write = body["messages"].to_string().contains(WRITE_PROMPT);
    match loop_mock::tool_results(body).len() {
        2 if asked_to_write => loop_mock::Reply::ToolUse {
            name: "write".to_owned(),
            input: json!({"path": NOTE, "content": "written after the plan"}),
        },
        0 => loop_mock::Reply::ToolUse {
            name: "enable_tools".to_owned(),
            input: json!({"bundle": "plan"}),
        },
        1 => loop_mock::Reply::ToolUse {
            name: "use_tool".to_owned(),
            input: json!({"name": "propose_plan", "arguments": {"plan": PLAN}}),
        },
        _ => loop_mock::Reply::Text("Plan accepted, proceeding.".to_owned()),
    }
}

#[test]
fn a_plan_proposed_in_plan_mode_opens_on_the_plan_tab_and_accepting_it_leaves_plan_mode() {
    let h = Harness::new(vec![]);
    let mock = h.route(plan_route);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("/plan");
    term.wait_for("Plan mode on");
    term.type_line("sketch the migration");
    term.wait_for("Accept");
    let shown = term.screen();
    assert!(shown.contains("Deny") && shown.contains("Comment"), "{shown}");
    assert!(
        shown.contains("Add the column in migrate.rs"),
        "the plan is on the tab: {shown}"
    );
    // `a` accepts (the dialog's key for Accept). The tab keeps the decision, and the answer to the proposal goes to the
    // Agent tab, which is behind the Plan tab: the mock's requests show that the answer was sent.
    term.send(b"a");
    term.wait_for("accepted");
    let deadline = Instant::now() + WAIT;
    while mock.requests().len() < 3 {
        assert!(
            Instant::now() < deadline,
            "the answer to the proposal was not sent: {}",
            term.screen()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Plan mode refuses writes, so a write that lands shows that accepting the plan left it.
    term.type_line(WRITE_PROMPT);
    let note = h.cwd.join(NOTE);
    let deadline = Instant::now() + WAIT;
    while !note.exists() || mock.requests().len() < 5 {
        assert!(
            Instant::now() < deadline,
            "the write after the plan did not land:\n{}\n{:?}",
            term.screen(),
            mock.requests().last().map(loop_mock::tool_results)
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    term.quit();

    let requests = mock.requests();
    assert_eq!(
        requests.len(),
        5,
        "enable_tools, use_tool, the answer, the write, then its result: {requests:?}"
    );
    let loaded = loop_mock::tool_results(&requests[1]);
    assert!(loaded.iter().any(|r| r.contains("propose_plan")), "{loaded:?}");
    let answered = loop_mock::tool_results(&requests[2]);
    assert!(
        answered
            .iter()
            .any(|r| r == "Plan approved; plan mode is off. Proceed."),
        "{answered:?}"
    );
}
