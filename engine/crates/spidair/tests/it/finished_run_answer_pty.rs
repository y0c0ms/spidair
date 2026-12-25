//! A subagent run asks the operator with `ask`, which does not block, and finishes. The operator answers in the Todo tab: the
//! run is revived with the answer and its report reaches the agent, on the real binary. Before, the answer was recorded as given and reached nobody.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]

use serde_json::{Value, json};

use crate::interactive_pty::{Harness, MODEL};
use crate::support::mock::{Reply, tool_results, user_text};

/// The parent delegates one task and waits; the child records a question and ends.
fn route(body: &Value) -> Reply {
    let results = tool_results(body);
    let child = !user_text(body).contains("delegate this");
    let (name, input) = match (child, results.is_empty()) {
        (true, true) => (
            "ask",
            json!({"question": "Which branch?", "options": ["left", "right"], "default": "left"}),
        ),
        (true, false) if user_text(body).contains("right") => return Reply::Text("CHILD-WENT right".to_owned()),
        (true, false) => return Reply::Text("CHILD-DONE".to_owned()),
        (false, true) => (
            "use_tool",
            json!({"name": "subagent", "arguments": {
                "task": "pick a branch", "thinking": "off", "model": format!("anthropic/{MODEL}")}}),
        ),
        (false, false) if user_text(body).contains("CHILD-WENT") => return Reply::Text("PARENT-HEARD it".to_owned()),
        (false, false) => return Reply::Text("PARENT-DONE".to_owned()),
    };
    Reply::ToolUse {
        name: name.into(),
        input,
    }
}

#[test]
fn an_answer_to_a_run_that_has_finished_revives_it() {
    let h = Harness::new(vec![]);
    let _mock = h.route(route);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 160, 45);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("PARENT-DONE");
    term.send(b"\x1b6");
    term.wait_for("Which branch?");
    term.send(b"\x1b[C");
    term.send(b"\r");
    // The run had the answer, and what it made of it reached the agent.
    term.wait_for("PARENT-HEARD it");
    term.quit();
}
