//! A subagent run asks the operator with `ask`, which does not block, and finishes. The operator answers in the Todo tab: the
//! run is revived with the answer and its report reaches the agent, on the real binary. Before, the answer was recorded as given and reached nobody.
//!
//! Unix only (pseudo-terminals).
#![cfg(unix)]

use std::time::Duration;

use serde_json::{Value, json};

use crate::interactive_pty::{ENTER, Harness, MODEL};
use crate::night_sessions_kill::{complete_lines, the_session_file};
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

/// While the answered run works, the operator starts another session: the run's report went to that one, which knew nothing of
/// it, and its own session never got it.
#[test]
fn the_report_of_an_answered_run_waits_for_the_session_it_was_answered_in() {
    let h = Harness::new(vec![]);
    let gate = h.agent.join("the-child-may-answer");
    let released = gate.clone();
    let mock = h.route(move |body| {
        let reply = route(body);
        if matches!(&reply, Reply::Text(text) if text.starts_with("CHILD-WENT")) {
            while !released.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        reply
    });
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 160, 45);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("PARENT-DONE");
    let file = the_session_file(&h.agent);
    let header: Value = serde_json::from_str(&complete_lines(&file)[0]).expect("a header");
    let id = header["id"].as_str().expect("an id").to_owned();
    term.send(b"\x1b6");
    term.wait_for("Which branch?");
    term.send(b"\x1b[C");
    term.send(b"\r");
    term.wait_until_gone("Which branch?");
    term.send(b"\x1b6");
    term.type_line("/new");
    term.wait_for("New session started");
    std::fs::write(&gate, "").expect("the gate opens");
    term.wait_for("Another session's job ended");
    term.wait_settled(Duration::from_millis(500));
    let heard = |body: &Value| {
        crate::support::mock::first_user_text(body).contains("delegate this") && body.to_string().contains("CHILD-WENT")
    };
    let asked_by_parent = mock
        .requests()
        .iter()
        .filter(|body| body.to_string().contains("CHILD-WENT"))
        .count();
    assert_eq!(asked_by_parent, 0, "the new session starts no run");

    term.type_line(&format!("/resume {id}"));
    term.wait_for("1 of ");
    term.wait_settled(Duration::from_millis(400));
    term.send(ENTER);
    term.wait_for("PARENT-HEARD it");
    assert!(mock.requests().iter().any(heard), "its own session has it");
    term.quit();
}

/// One call runs two tasks. The one that asked has ended and is answered while the other still works: the call waited for it a
/// second time, so the model got its new report twice and its first one never.
#[test]
fn an_answer_while_a_sibling_works_brings_each_report_once() {
    let h = Harness::new(vec![]);
    let gate = h.agent.join("the-slow-one-may-end");
    let wait = format!("while [ ! -e {} ]; do sleep 0.1; done", gate.display());
    let mock = h.route(move |body| {
        let (text, results) = (user_text(body), tool_results(body));
        if text.contains("slow work") {
            if !results.is_empty() {
                return Reply::Text("SLOW-DONE".to_owned());
            }
            return Reply::ToolUse {
                name: "bash".into(),
                input: json!({"command": wait}),
            };
        }
        if text.contains("delegate this") {
            if !results.is_empty() {
                return Reply::Text("PARENT-DONE".to_owned());
            }
            let task = |task: &str| json!({"task": task, "thinking": "off", "model": format!("anthropic/{MODEL}")});
            return Reply::ToolUse {
                name: "use_tool".into(),
                input: json!({"name": "subagent", "arguments": {"tasks": [task("slow work"), task("pick a branch")]}}),
            };
        }
        route(body)
    });
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 160, 45);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("running");
    term.send(b"\x1b6");
    term.wait_for("Which branch?");
    // The one that asked has ended. Answered before that, it goes on with the answer and reports once.
    term.wait_for("swarm 1");
    term.send(b"\x1b[C");
    term.send(b"\r");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !mock.requests().iter().any(|body| user_text(body).contains("right")) {
        assert!(
            std::time::Instant::now() < deadline,
            "the answer reaches the run:\n{}",
            term.screen()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Its new report is there before the slow one ends.
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(&gate, "").expect("the gate opens");
    term.wait_for("PARENT-DONE");
    term.wait_settled(Duration::from_millis(500));
    let last = mock
        .requests()
        .into_iter()
        .rfind(|body| user_text(body).contains("delegate this"))
        .expect("the parent's last request");
    let sent = last["messages"].to_string();
    let times = |report: &str| sent.matches(report).count();
    // A report is in the result's text; the run's own row is not sent.
    assert_eq!(times("CHILD-WENT right"), 1, "{sent}");
    assert_eq!(times("CHILD-DONE"), 1, "{sent}");
    term.quit();
}

/// The answer comes while the run that asked still works on its last reply: the run reads it, and what it says then is its one
/// report.
#[test]
fn an_answer_to_a_run_that_still_works_is_read_by_it() {
    let h = Harness::new(vec![]);
    let gate = h.agent.join("the-child-may-end");
    let released = gate.clone();
    let mock = h.route(move |body| {
        let reply = route(body);
        if matches!(&reply, Reply::Text(text) if text == "CHILD-DONE") {
            while !released.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        reply
    });
    let mut term = h.spawn_sized(&[], &[("SPIDAIR_GLYPHS", "unicode")], 160, 45);
    term.wait_for(MODEL);
    term.type_line("delegate this to a subagent");
    term.wait_for("running");
    term.send(b"\x1b6");
    term.wait_for("Which branch?");
    term.send(b"\x1b[C");
    term.send(b"\r");
    term.wait_until_gone("Which branch?");
    std::fs::write(&gate, "").expect("the gate opens");
    term.wait_for("PARENT-HEARD it");
    let last = mock.requests().pop().expect("a request")["messages"].to_string();
    assert_eq!(last.matches("CHILD-WENT right").count(), 1, "{last}");
    term.quit();
}
