//! Recorded-request checks shared by the wire tests (`anthropic`, `openai`, `google`, `external`): a conversation with
//! thinking blocks in its history, one change of the request's level, and the bytes of the next request before its new
//! user message. None of these requests has a cache-safe level switch: each test names the one field that moves. So the
//! agent keeps that field as the first request sent it until the user agrees to switch (`docs/engine/THINKING-LEVELS.md`;
//! `spidair-agent`, `tests/it/thinking_level.rs`).

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use spidair_types::{AssistantMessage, ContentBlock, Message, Model, StopReason, ThinkingContent, UserMessage};

/// An answer of `model` with a thinking block (signed, so the wire keeps it) and the text `text`.
pub(crate) fn answer(model: &Model, text: &str) -> Message {
    Message::Assistant(AssistantMessage {
        content: vec![
            ContentBlock::Thinking(ThinkingContent {
                thinking: format!("working out: {text}"),
                thinking_signature: Some(format!("sig-{text}")),
                redacted: None,
            }),
            ContentBlock::text(text),
        ],
        api: model.api.clone(),
        provider: model.provider.clone(),
        model: model.id.clone(),
        stop_reason: StopReason::Stop,
        thinking_level: Some("high".to_owned()),
        ..AssistantMessage::default()
    })
}

/// A session with thinking in its history: a question, its answered turn, and the next question.
pub(crate) fn thinking_history(model: &Model) -> Vec<Message> {
    vec![
        UserMessage::new("what is 2 + 2?").into(),
        answer(model, "four"),
        UserMessage::new("and 3 + 3?").into(),
    ]
}

/// The new user message after a level change: the user's text, which names no level.
pub(crate) fn changed_turn(text: &str) -> Message {
    UserMessage::new(text).into()
}

/// `value` without the cache markers, which move with every request and are not content.
pub(crate) fn without_cache_markers(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("cache_control");
            map.values_mut().for_each(without_cache_markers);
        }
        Value::Array(items) => items.iter_mut().for_each(without_cache_markers),
        _ => {}
    }
}

/// The request fields other than `messages`, by name.
fn fields(map: &Map<String, Value>, messages: &str) -> BTreeSet<String> {
    map.keys().filter(|key| key.as_str() != messages).cloned().collect()
}

/// Asserts that the request `next`, sent after `previous` (with its level field already set to the new one), keeps the
/// bytes of `previous` before its new user message: every request field other than the messages (the system prompt, the tools, `thinking`,
/// the effort) is identical, and so is every message of `previous`. The new message is the last one. Cache markers are
/// ignored.
pub(crate) fn assert_bytes_before_new_message_identical(previous: &Value, next: &Value, messages: &str) {
    let (mut previous, mut next) = (previous.clone(), next.clone());
    without_cache_markers(&mut previous);
    without_cache_markers(&mut next);
    let (previous, next) = (
        previous.as_object().expect("a request body"),
        next.as_object().expect("a request body"),
    );
    assert_eq!(
        fields(previous, messages),
        fields(next, messages),
        "the request fields other than the messages"
    );
    for key in fields(previous, messages) {
        assert_eq!(previous[&key], next[&key], "request field {key} changed");
    }
    let previous = previous[messages].as_array().expect("messages");
    let next = next[messages].as_array().expect("messages");
    assert!(next.len() > previous.len(), "the next request adds the new turn");
    assert_eq!(
        &next[..previous.len()],
        previous.as_slice(),
        "every message before the new turn is identical"
    );
}
