//! What the prompt-cache invariant refuses between two requests of a session, and what it lets pass.

#![expect(clippy::unwrap_used, reason = "test helpers fail the test loudly")]

use serde_json::{Value, json};
use spidair_testkit::cache_invariant::check_pair;

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn directive(effort: &str) -> Value {
    json!({"role": "system", "content": [], "output_config": {"effort": effort}})
}

/// A question, its effort directive, the reply, and a last user turn of three blocks.
fn request() -> Value {
    json!({
        "model": "m",
        "tools": [{"name": "read"}],
        "system": "be short",
        "tool_choice": {"type": "auto"},
        "thinking": {"type": "enabled", "budget_tokens": 8192},
        "output_config": {"effort": "low"},
        "max_tokens": 100,
        "messages": [
            {"role": "user", "content": "q"},
            directive("medium"),
            {"role": "assistant", "content": [text("reply")]},
            {"role": "user", "content": [text("a"), text("b"), text("c")]},
        ],
    })
}

/// The next request: the last turn answered and a new prompt, then `change` on it.
fn next(change: impl FnOnce(&mut Value)) -> Value {
    let mut body = request();
    let messages = body["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": [text("done")]}));
    messages.push(json!({"role": "user", "content": "q2"}));
    change(&mut body);
    body
}

#[test]
fn a_change_of_any_part_of_the_prefix_is_refused_and_named() {
    let changes: [(&str, &str, Value); 12] = [
        ("changed the model", "/model", json!("other")),
        ("changed the tools", "/tools", json!([])),
        ("changed the system", "/system", json!("be long")),
        ("changed the tool_choice", "/tool_choice/type", json!("none")),
        ("changed the thinking", "/thinking/budget_tokens", json!(2048)),
        ("changed the output_config", "/output_config/effort", json!("high")),
        ("message 0 of 4 (user)", "/messages/0/content", json!("Q")),
        ("message 0 of 4 (user)", "/messages/0/role", json!("assistant")),
        (
            "message 1 of 4 (system)",
            "/messages/1/output_config/effort",
            json!("max"),
        ),
        (
            "1 blocks became 2",
            "/messages/2/content",
            json!([text("reply"), text("more")]),
        ),
        ("block 1", "/messages/3/content/1", text("B")),
        ("3 blocks became 1", "/messages/3/content", json!([text("a")])),
    ];
    for (named, path, value) in changes {
        let after = next(|body| *body.pointer_mut(path).unwrap() = value);
        let error = check_pair(1, &request(), 2, &after).unwrap_err();
        assert!(error.contains(named) && error.contains("request 2"), "{path}: {error}");
    }
    let mut shorter = request();
    shorter["messages"].as_array_mut().unwrap().truncate(2);
    let error = check_pair(1, &request(), 2, &shorter).unwrap_err();
    assert!(error.contains("request 2 has 2 messages, request 1 had 4"), "{error}");
}

#[test]
fn what_the_cache_does_not_read_as_a_change_passes() {
    let marked = json!({"type": "text", "text": "q", "cache_control": {"type": "ephemeral"}});
    let same: [(&str, Value); 4] = [
        ("/max_tokens", json!(5)),
        ("/messages/0/content", json!([text("q")])),
        ("/messages/0/content", json!([marked])),
        (
            "/messages/3/content",
            json!([text("a"), text("b"), text("c"), text("grown")]),
        ),
    ];
    for (path, value) in same {
        let after = next(|body| *body.pointer_mut(path).unwrap() = value);
        assert_eq!(check_pair(1, &request(), 2, &after), Ok(()), "{path}");
    }
}

#[test]
fn only_a_directive_at_the_end_may_give_way() {
    let mut first = request();
    first["messages"].as_array_mut().unwrap().push(directive("medium"));
    // The run was stopped before a reply; the next request sets another effort after a tool change.
    let mut second = request();
    let messages = second["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "system", "content": [{"type": "tool_addition"}]}));
    messages.push(directive("high"));
    assert_eq!(check_pair(1, &first, 2, &second), Ok(()));
    // Once a reply follows it, it is history.
    let answered = |effort: &str| {
        let mut body = first.clone();
        body["messages"][4] = directive(effort);
        body["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role": "assistant", "content": "r"}));
        body
    };
    let error = check_pair(2, &answered("medium"), 3, &answered("high")).unwrap_err();
    assert!(error.contains("message 4 of 6 (system)"), "{error}");
}
