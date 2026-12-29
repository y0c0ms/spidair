//! `/clone`, `/resume` and `/tree` in one process keep the cached prefix of the conversation they show: a tool bundle loaded
//! mid-conversation stays the tool change it was, at the turn it was loaded on, and the fixed `tools` list stays the
//! first request's. The real binary in a pty against the mock, on a model with native tool changes.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{ENTER, Harness, MODEL, Term, wait_for_requests};

/// models.json with the harness's model as one that takes native mid-conversation tool changes.
pub(crate) fn native_tool_changes(h: &Harness) {
    let path = h.agent.join("models.json");
    let mut models: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    models["providers"]["anthropic"]["modelOverrides"][MODEL]["compat"] =
        json!({"supportsMidConvoSystemMessages": true, "supportsMidConvoToolChanges": true});
    fs::write(&path, models.to_string()).unwrap();
}

/// The reply that loads the `subagent` bundle, then answers `then`.
fn load_subagent(then: &str) -> Reply {
    Reply::ToolUse {
        id: "toolu_load".into(),
        name: "enable_tools".into(),
        input: json!({"bundle": "subagent"}),
        then_text: then.into(),
    }
}

/// Sends `prompt` and waits for `answer` and the end of the turn.
fn turn(term: &mut Term, prompt: &str, answer: &str) {
    term.type_line(prompt);
    term.wait_for(answer);
    term.wait_settled(Duration::from_millis(400));
}

/// `value` without its cache markers, and a message whose content is one text block as its plain string.
fn unmarked(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(unmarked).collect(),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| *key != "cache_control")
            .map(|(key, value)| (key.clone(), unmarked(value)))
            .collect(),
        other => other.clone(),
    }
}

/// Checks that `next` sends the `tools` and every message of `earlier`, unchanged and first.
pub(crate) fn assert_continues(earlier: &Value, next: &Value) {
    assert_eq!(
        unmarked(&next["tools"]),
        unmarked(&earlier["tools"]),
        "the fixed tool list"
    );
    let (earlier, next) = (unmarked(&earlier["messages"]), unmarked(&next["messages"]));
    let (earlier, next) = (earlier.as_array().unwrap(), next.as_array().unwrap());
    assert_eq!(
        next[..earlier.len().min(next.len())],
        earlier[..],
        "the earlier messages"
    );
}

#[test]
fn a_clone_and_a_resume_back_keep_the_tools_where_they_were_loaded() {
    let h = Harness::new(vec![
        load_subagent("bundle loaded"),
        Reply::Text("cloned answer".into()),
        Reply::Text("original answer".into()),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    turn(&mut term, "first prompt", "bundle loaded");
    let original = fs::read_dir(h.agent.join("sessions"))
        .unwrap()
        .flat_map(|dir| fs::read_dir(dir.unwrap().path()).unwrap())
        .map(|file| file.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "jsonl"))
        .unwrap();
    let header: Value = serde_json::from_str(fs::read_to_string(&original).unwrap().lines().next().unwrap()).unwrap();

    term.type_line("/clone");
    term.wait_for("Cloned");
    turn(&mut term, "asked in the clone", "cloned answer");
    let requests = wait_for_requests(&h.mock, 3);
    assert!(
        requests[1].to_string().contains("tool_addition"),
        "the load is a tool change"
    );
    assert_continues(&requests[1], &requests[2]);

    // Back in the original: its conversation is the clone's without the clone's own turn.
    h.mock
        .expect_bust("the original conversation is shorter than the clone's");
    term.type_line(&format!("/resume {}", header["id"].as_str().unwrap()));
    // The panel opens with the id as its filter: the one row left is the original.
    term.wait_for("1 of 2");
    term.wait_settled(Duration::from_millis(400));
    term.send(ENTER);
    term.wait_for("Resumed session");
    turn(&mut term, "asked in the original", "original answer");
    let requests = wait_for_requests(&h.mock, 4);
    assert_continues(&requests[1], &requests[3]);
}

#[test]
fn going_back_before_a_load_leaves_the_messages_before_it_as_they_were_sent() {
    let h = Harness::new(vec![
        Reply::Text("zero answer".into()),
        Reply::Text("one answer".into()),
        load_subagent("bundle loaded"),
        Reply::Text("other answer".into()),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    turn(&mut term, "zero", "zero answer");
    turn(&mut term, "one", "one answer");
    turn(&mut term, "two", "bundle loaded");
    // The newest user message is the first row: back to before "two", whose text comes back in the editor.
    term.type_line("/tree");
    term.wait_for("Go back to a message");
    term.send(ENTER);
    term.wait_settled(Duration::from_millis(400));
    h.mock.expect_bust("the branch leaves the third turn out");
    term.send(ENTER);
    term.wait_for("other answer");
    let requests = wait_for_requests(&h.mock, 5);
    assert_continues(&requests[1], &requests[4]);
}

/// Goes back to before the newest prompt with `/tree` and sends it again.
fn send_the_last_prompt_again(term: &mut Term, answer: &str) {
    term.type_line("/tree");
    term.wait_for("Go back to a message");
    term.send(ENTER);
    term.wait_settled(Duration::from_millis(400));
    term.send(ENTER);
    term.wait_for(answer);
    term.wait_settled(Duration::from_millis(400));
}

/// The names of the fixed `tools` list of `request`.
fn fixed_tools(request: &Value) -> Vec<String> {
    let tools = request["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn going_back_in_plan_mode_leaves_the_fixed_tools_as_the_first_request_sent_them() {
    let h = Harness::new(vec![
        Reply::Text("zero answer".into()),
        Reply::Text("one answer".into()),
        Reply::Text("planned answer".into()),
        Reply::Text("other answer".into()),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    turn(&mut term, "zero", "zero answer");
    turn(&mut term, "one", "one answer");
    term.type_line("/plan");
    term.wait_for("Plan mode on");
    h.mock.expect_bust("plan mode adds its section to the system prompt");
    turn(&mut term, "two", "planned answer");
    h.mock.expect_bust("the branch leaves the third turn out");
    send_the_last_prompt_again(&mut term, "other answer");
    let requests = wait_for_requests(&h.mock, 4);
    let first = fixed_tools(&requests[0]);
    assert!(!first.contains(&"propose_plan".to_owned()), "{first:?}");
    assert!(
        requests[2]["messages"].to_string().contains("propose_plan"),
        "plan mode declares its tool as a change"
    );
    assert_eq!(fixed_tools(&requests[3]), first, "/tree in plan mode");
    assert_continues(&requests[1], &requests[3]);
}

#[test]
fn a_session_started_in_plan_mode_keeps_its_fixed_tools_after_plan_mode_and_a_switch() {
    let h = Harness::new(vec![
        Reply::Text("zero answer".into()),
        Reply::Text("one answer".into()),
        Reply::Text("other answer".into()),
        Reply::Text("cloned answer".into()),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn(&["--plan"]);
    term.wait_for(MODEL);
    turn(&mut term, "zero", "zero answer");
    term.type_line("/plan");
    term.wait_for("Plan mode off");
    h.mock
        .expect_bust("plan mode takes its section out of the system prompt");
    turn(&mut term, "one", "one answer");
    h.mock.expect_bust("the branch leaves the second turn out");
    send_the_last_prompt_again(&mut term, "other answer");
    term.type_line("/clone");
    term.wait_for("Cloned");
    turn(&mut term, "asked in the clone", "cloned answer");
    let requests = wait_for_requests(&h.mock, 4);
    let first = fixed_tools(&requests[0]);
    assert!(first.contains(&"propose_plan".to_owned()), "{first:?}");
    assert_eq!(fixed_tools(&requests[2]), first, "/tree after plan mode");
    assert_continues(&requests[2], &requests[3]);
}

/// A message typed during a run names a bundle. It loaded nothing, and the resume of the session loaded it: the model had no tool
/// for what was asked, and the next process sent the cached conversation again.
#[test]
fn a_bundle_named_during_a_run_is_loaded_there_and_a_resume_keeps_its_place() {
    let h = Harness::new(vec![
        Reply::ToolUse {
            id: "toolu_wait".into(),
            name: "bash".into(),
            input: json!({"command": "sleep 3"}),
            then_text: "both done".into(),
        },
        Reply::Text("resumed answer".into()),
    ]);
    native_tool_changes(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("first prompt");
    term.wait_for("sleep 3");
    term.type_line("delegate the rest to a subagent");
    term.wait_for("both done");
    term.wait_settled(Duration::from_millis(400));
    term.quit();
    let requests = wait_for_requests(&h.mock, 2);
    assert!(
        requests[1]["messages"].to_string().contains("tool_addition"),
        "the bundle is loaded with the message: {}",
        requests[1]["messages"]
    );

    let mut again = h.spawn(&["-c"]);
    again.wait_for("both done");
    turn(&mut again, "asked after the restart", "resumed answer");
    let requests = wait_for_requests(&h.mock, 3);
    assert_continues(&requests[1], &requests[2]);
    again.quit();
}

/// `/clone` as the first thing in a new session: it has a model and a level, and no file before the first message.
#[test]
fn a_new_session_can_be_cloned_before_the_first_message() {
    let h = Harness::new(vec![Reply::Text("the first answer".into())]);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    term.type_line("/clone");
    term.wait_for("Cloned to");
    term.type_line("hello");
    term.wait_for("the first answer");
    term.quit();
}
