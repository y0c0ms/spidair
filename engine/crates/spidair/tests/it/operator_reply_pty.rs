//! The operator answers a subagent run's question from the Jobs tab, on the real binary: the run goes on, and the agent that
//! started it gets the rest of its work. The agent's own call returned with the question, so without a delivery of its own
//! the run's report reached nobody.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use serde_json::{Value, json};

use crate::interactive_pty::{Harness, MODEL, Term};
use crate::support::mock::{Reply, tool_results, user_text};

/// The parent delegates one task; the child asks which branch, and reports once it has the operator's answer.
fn route(body: &Value) -> Reply {
    let sent = user_text(body);
    let child = body["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["name"] == "contact_supervisor"));
    match (child, tool_results(body).is_empty()) {
        (true, _) if sent.contains("take the left one") => Reply::Text("CHILD-REPORT: went left".to_owned()),
        (true, true) => Reply::ToolUse {
            name: "contact_supervisor".into(),
            input: json!({"reason": "need_decision", "message": "CHILD-QUESTION: which branch?"}),
        },
        (true, false) => Reply::Text("asked".to_owned()),
        (false, _) if sent.contains("CHILD-REPORT") => Reply::Text("PARENT-HEARD the report".to_owned()),
        (false, true) => Reply::ToolUse {
            name: "use_tool".into(),
            input: json!({"name": "subagent", "arguments": {
                "task": "pick a branch", "thinking": "off", "model": format!("anthropic/{MODEL}"), "async": true}}),
        },
        (false, false) => Reply::Text("PARENT-WAITS for the operator".to_owned()),
    }
}

/// Clicks the character `offset` columns after the start of the last `text` on the screen line that `line` picks.
fn click(term: &mut Term, text: &str, line: impl Fn(&str) -> bool) {
    let screen = term.screen();
    let found = screen.lines().enumerate().find(|(_, l)| line(l));
    let (row, found) = found.unwrap_or_else(|| panic!("nothing to click on for {text:?}:\n{screen}"));
    let column = found[..found.rfind(text).unwrap()].chars().count() + 1;
    let row = row + 1;
    term.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
}

#[test]
fn the_report_of_a_run_the_operator_answered_reaches_the_agent() {
    let h = Harness::new(vec![]);
    let _mock = h.route(route);
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 160, 45);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("PARENT-WAITS for the operator");
    // Every `subagent` call is a job: it ends with the question, and until then the badge counts it beside the run.
    term.wait_for("[job_result]");
    click(&mut term, "J1", |l| l.trim_end().ends_with("J1"));
    term.wait_for("shell · ");
    click(&mut term, "run-", |l| {
        let panel = l.split_once('┃');
        panel.is_some_and(|(_, panel)| panel.contains("run-") && panel.contains(" waiting "))
    });
    // The waiting run is selected: the legend offers the answer.
    term.wait_for("s reply");
    term.send(b"s");
    term.wait_for("Message to run run-");
    term.type_line("take the left one");
    term.wait_for("PARENT-HEARD the report");
    term.quit();
}
