//! Messages already sent are never rewritten. Ported from `extensions/secret-guard/index.test.ts` (the D1 cases) and
//! checked against `sent-messages.ts` directly.

use serde_json::{Value, json};
use spidair_guard::{Redactor, SentMessages};

const LATER: &str = "FAKE_LATER_KEY_0002";
const OMNI: &str = "FAKE_OMNI_KEY_0001";

/// Sends one request through `sent`, with the known values as they are at this point of the session.
fn send(sent: &mut SentMessages, payload: &Value, known: &[(&str, &str)]) -> (Value, Vec<String>) {
    let redactor = Redactor::new(known.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
    sent.scrub_request(
        payload,
        |text| redactor.redact(text).into_owned(),
        |text| {
            known
                .iter()
                .filter(|(_, v)| text.contains(v))
                .map(|(n, _)| (*n).to_owned())
                .collect()
        },
    )
}

fn turn_one() -> Vec<Value> {
    vec![
        json!({ "role": "user", "content": "read the config" }),
        json!({ "role": "assistant", "content": [{ "type": "text", "text": "reading" }] }),
        // Large enough that a re-send of it would be a cache bust.
        json!({ "role": "tool", "content": [{ "type": "tool_result", "content": [{ "type": "text",
            "text": format!("file has {LATER}\n{}", "line of config\n".repeat(400)) }] }] }),
    ]
}

// ports secret-guard/index.test.ts: 'D1: a value learned later that appears in a message already sent does not bust the cache'
#[test]
fn learned_later_value_does_not_rewrite_sent_messages() {
    let mut sent = SentMessages::default();
    let (sent1, _) = send(&mut sent, &json!({ "model": "m", "messages": turn_one() }), &[]);
    // The value is learned now; the next request repeats the old messages and adds one.
    let known = [("LATER_API_KEY", LATER)];
    let mut second = turn_one();
    second.push(json!({ "role": "user", "content": "next question" }));
    let (sent2, exposed) = send(&mut sent, &json!({ "model": "m", "messages": second }), &known);
    let (old, new) = (
        sent1["messages"].as_array().unwrap(),
        sent2["messages"].as_array().unwrap(),
    );
    assert_eq!(&new[..old.len()], old.as_slice(), "the sent messages are not rewritten");
    assert_eq!(exposed, ["LATER_API_KEY"]);
}

// ports secret-guard/index.test.ts: 'D1: new content is still redacted after a value is learned mid-session'
#[test]
fn new_content_is_redacted_after_a_value_is_learned() {
    let known = [("LATER_API_KEY", LATER)];
    let mut sent = SentMessages::default();
    send(&mut sent, &json!({ "model": "m", "messages": turn_one() }), &[]);
    let mut messages = turn_one();
    messages.push(json!({ "role": "user", "content": format!("I pasted {LATER} by mistake") }));
    let (out, _) = send(&mut sent, &json!({ "model": "m", "messages": messages }), &known);
    assert_eq!(
        out["messages"][3]["content"],
        "I pasted [REDACTED:LATER_API_KEY] by mistake"
    );
    // A new message with the same text is new content.
    messages = out["messages"].as_array().cloned().unwrap_or_default();
    messages.push(json!({ "role": "user", "content": LATER }));
    let (out, _) = send(&mut sent, &json!({ "model": "m", "messages": messages }), &known);
    assert_eq!(out["messages"][4]["content"], "[REDACTED:LATER_API_KEY]");
}

// ports secret-guard/index.test.ts: 'D1: the user is warned once that the value had already been sent, names only'
// The once-only warning is the caller's (index.ts); this checks what it is built from: the names, never the value.
#[test]
fn exposed_names_are_names_only() {
    let known = [("LATER_API_KEY", LATER)];
    let mut sent = SentMessages::default();
    send(&mut sent, &json!({ "model": "m", "messages": turn_one() }), &[]);
    let mut second = turn_one();
    second.push(json!({ "role": "user", "content": "a" }));
    let (_, exposed) = send(&mut sent, &json!({ "model": "m", "messages": second }), &known);
    let mut third = turn_one();
    third.push(json!({ "role": "user", "content": "a" }));
    third.push(json!({ "role": "user", "content": "b" }));
    let (_, again) = send(&mut sent, &json!({ "model": "m", "messages": third }), &known);
    assert_eq!(exposed, ["LATER_API_KEY"]);
    assert_eq!(again, ["LATER_API_KEY"]);
    assert!(!format!("{exposed:?}{again:?}").contains(LATER));
}

// ports secret-guard/index.test.ts: 'D1: a message sent redacted is sent redacted again, though its raw text still holds the value'
#[test]
fn a_redacted_message_is_sent_redacted_again() {
    let known = [("OMNIROUTE_API_KEY", OMNI)];
    let mut sent = SentMessages::default();
    let typed = json!({ "role": "user", "content": format!("key {OMNI}") });
    let (first, _) = send(&mut sent, &json!({ "model": "m", "messages": [typed] }), &known);
    assert_eq!(first["messages"][0]["content"], "key [REDACTED:OMNIROUTE_API_KEY]");
    let more = json!({ "role": "user", "content": "more" });
    let (second, exposed) = send(&mut sent, &json!({ "model": "m", "messages": [typed, more] }), &known);
    assert_eq!(second["messages"][0]["content"], "key [REDACTED:OMNIROUTE_API_KEY]");
    assert!(!second.to_string().contains(OMNI));
    assert_eq!(exposed, Vec::<String>::new(), "a redacted send is not an exposure");
}

// ports secret-guard/index.test.ts: 'D1: cache markers follow the current request; a frozen message does not keep an old marker'
#[test]
fn cache_markers_follow_the_current_request() {
    let marker = json!({ "type": "ephemeral" });
    let mut sent = SentMessages::default();
    let first = json!({ "model": "m", "messages": [
        { "role": "user", "content": [{ "type": "text", "text": "hello", "cache_control": marker }] },
        { "role": "assistant", "content": "hi" },
    ] });
    send(&mut sent, &first, &[]);
    let second = json!({ "model": "m", "messages": [
        { "role": "user", "content": [{ "type": "text", "text": "hello" }] },
        { "role": "assistant", "content": "hi" },
        { "role": "user", "content": [{ "type": "text", "text": "again", "cache_control": marker }] },
    ] });
    let (out, _) = send(&mut sent, &second, &[]);
    assert_eq!(out["messages"][0], second["messages"][0]);
    assert_eq!(out["messages"][2], second["messages"][2]);
}

// Not a Node case: a message at a position with a different identity is scrubbed, as a new one is.
#[test]
fn a_changed_message_at_a_known_position_is_scrubbed() {
    let known = [("OMNIROUTE_API_KEY", OMNI)];
    let mut sent = SentMessages::default();
    send(
        &mut sent,
        &json!({ "model": "m", "messages": [{ "role": "user", "content": "hi" }] }),
        &known,
    );
    let edited = json!({ "role": "user", "content": format!("hi {OMNI}") });
    let (out, exposed) = send(&mut sent, &json!({ "model": "m", "messages": [edited] }), &known);
    assert_eq!(out["messages"][0]["content"], "hi [REDACTED:OMNIROUTE_API_KEY]");
    assert_eq!(exposed, Vec::<String>::new());
}

// Not a Node case: Gemini `contents` is the conversation too, and a sent Gemini turn keeps its form.
#[test]
fn gemini_contents_are_kept_as_sent() {
    let mut sent = SentMessages::default();
    let turn = json!({ "role": "user", "parts": [{ "text": format!("key {LATER}") }] });
    let (first, _) = send(&mut sent, &json!({ "contents": [turn] }), &[]);
    assert_eq!(first["contents"][0]["parts"][0]["text"], format!("key {LATER}"));
    let follow = json!({ "role": "model", "parts": [{ "text": "ok" }] });
    let known = [("LATER_API_KEY", LATER)];
    let (second, exposed) = send(&mut sent, &json!({ "contents": [turn, follow] }), &known);
    assert_eq!(second["contents"][0], first["contents"][0]);
    assert_eq!(exposed, ["LATER_API_KEY"]);
}

// Not a Node case: a payload without a conversation is scrubbed whole and records nothing.
#[test]
fn payload_without_conversation_is_scrubbed_and_not_recorded() {
    let known = [("OMNIROUTE_API_KEY", OMNI)];
    let mut sent = SentMessages::default();
    let payload = json!({ "model": "m", "system": format!("use {OMNI}"), "n": 2 });
    let (out, exposed) = send(&mut sent, &payload, &known);
    assert_eq!(
        out,
        json!({ "model": "m", "system": "use [REDACTED:OMNIROUTE_API_KEY]", "n": 2 })
    );
    assert_eq!(exposed, Vec::<String>::new());
    // Nothing was recorded: a later conversation starts fresh and is scrubbed in full.
    let msg = json!({ "role": "user", "content": format!("key {OMNI}") });
    let (later, exposed) = send(&mut sent, &json!({ "messages": [msg] }), &known);
    assert_eq!(later["messages"][0]["content"], "key [REDACTED:OMNIROUTE_API_KEY]");
    assert_eq!(exposed, Vec::<String>::new());
}

// Not a Node case: the input is never mutated.
#[test]
fn input_is_not_mutated() {
    let known = [("OMNIROUTE_API_KEY", OMNI)];
    let mut sent = SentMessages::default();
    let payload = json!({ "model": "m", "messages": [{ "role": "user", "content": format!("key {OMNI}") }] });
    let before = payload.clone();
    let (first, _) = send(&mut sent, &payload, &known);
    let (second, _) = send(&mut sent, &payload, &known);
    assert_eq!(payload, before);
    assert_eq!(first["messages"][0]["content"], "key [REDACTED:OMNIROUTE_API_KEY]");
    assert_eq!(second, first, "the same payload sends the same bytes again");
}

// Not a Node case: clear() on session shutdown drops the record, so the next session starts from scratch.
#[test]
fn clear_drops_the_record() {
    let known = [("OMNIROUTE_API_KEY", OMNI)];
    let mut sent = SentMessages::default();
    let typed = json!({ "role": "user", "content": format!("key {OMNI}") });
    send(&mut sent, &json!({ "messages": [typed] }), &[]);
    let typed = json!({ "role": "user", "content": format!("key {OMNI}") });
    sent.clear();
    let (out, _) = send(&mut sent, &json!({ "messages": [typed] }), &known);
    assert_eq!(out["messages"][0]["content"], "key [REDACTED:OMNIROUTE_API_KEY]");
}
