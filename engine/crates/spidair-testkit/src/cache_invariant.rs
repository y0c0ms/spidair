//! The prompt-cache invariant (docs/engine/CACHE-INVARIANT.md), checked by the mock Anthropic server on every request it
//! receives, so every test that talks to the mock is a cache test. The rules: for each consecutive pair of requests (k, k+1)
//! of one session, `model`, `tools`, `system`, `tool_choice`, `thinking` and `output_config` are byte-identical,
//! `messages[0..len_k-1]` are identical per block (the role and an effort directive included), and the last message of k may
//! only grow. Cache markers are not content. A string content and a one-text-block array are the same prompt. An effort
//! directive at the end of k is not part of its prefix: the engine puts no breakpoint after it, and a tool change may take
//! its place. A pair the engine declared (`MockAnthropic::expect_bust`) may differ.

use serde_json::{Value, json};

/// One message as the cache reads it: its role, its other fields and its content blocks, each serialized on its own. A
/// string content is one text block (the API reads both as the same prompt).
struct WireMessage {
    /// The role as sent (`user`, `assistant`, `system`).
    role: String,
    /// The fields beside the role and the content (the `output_config` of an effort directive); empty when there are none.
    fields: String,
    /// Each content block, markers removed, with whether a cache breakpoint is on it.
    blocks: Vec<(String, bool)>,
}

impl WireMessage {
    /// A system turn that only sets the effort: no content.
    fn is_directive(&self) -> bool {
        self.role == "system" && self.blocks.is_empty() && !self.fields.is_empty()
    }
}

/// One step of the prefix in the order the cache reads it, with whether a cache breakpoint is on it.
pub(crate) struct Unit {
    pub(crate) text: String,
    pub(crate) breakpoint: bool,
}

/// `value` with every `cache_control` marker removed (a marker is not content; the rolling one moves to the newest block).
fn content(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, item)| (key.clone(), content(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(content).collect()),
        other => other.clone(),
    }
}

/// Whether a cache breakpoint is on `block`, or on a block inside it (a tool result's).
fn has_breakpoint(block: &Value) -> bool {
    block.get("cache_control").is_some()
        || block["content"]
            .as_array()
            .is_some_and(|inner| inner.iter().any(has_breakpoint))
}

/// The messages of `body` as the cache reads them.
fn messages(body: &Value) -> Vec<WireMessage> {
    body["messages"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|message| {
            let blocks = match &message["content"] {
                Value::Array(items) => items
                    .iter()
                    .map(|item| (content(item).to_string(), has_breakpoint(item)))
                    .collect(),
                Value::String(text) => vec![(json!({"type": "text", "text": text}).to_string(), false)],
                _ => Vec::new(),
            };
            let mut fields = content(message);
            if let Some(map) = fields.as_object_mut() {
                map.remove("role");
                map.remove("content");
            }
            WireMessage {
                role: message["role"].as_str().unwrap_or("?").to_owned(),
                fields: if fields == json!({}) {
                    String::new()
                } else {
                    fields.to_string()
                },
                blocks,
            }
        })
        .collect()
}

/// The units a prompt cache reads in order: the model, the tools, the system prompt, the request settings that reprocess
/// the messages, then every block of every message with its role. A block is a unit of its own, so a message that gains a
/// block keeps the blocks it had as a cache hit.
pub(crate) fn cache_units(body: &Value) -> Vec<Unit> {
    let part = |key: &str| Unit {
        text: content(&body[key]).to_string(),
        breakpoint: body[key]
            .as_array()
            .is_some_and(|items| items.iter().any(has_breakpoint)),
    };
    let mut units: Vec<Unit> = ["model", "tools", "system", "tool_choice", "thinking", "output_config"]
        .into_iter()
        .map(part)
        .collect();
    for message in messages(body) {
        if !message.fields.is_empty() {
            units.push(Unit {
                text: format!("{}\n{}", message.role, message.fields),
                breakpoint: false,
            });
        }
        units.extend(message.blocks.into_iter().map(|(block, breakpoint)| Unit {
            text: format!("{}\n{block}", message.role),
            breakpoint,
        }));
    }
    units
}

/// The text around byte `at` of `text`, for a readable failure.
fn excerpt(text: &str, at: usize) -> String {
    let mut start = at.saturating_sub(120);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (at + 160).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    text[start..end].to_owned()
}

/// The failure of a part that differs: where the first differing byte is, and the text on both sides there.
fn differs(context: &str, old: &str, new: &str) -> String {
    let at = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    format!(
        "{context}: first difference at byte {at}:\n  old: {}\n  new: {}",
        excerpt(old, at),
        excerpt(new, at)
    )
}

/// The invariant between the request numbered `earlier` and the one numbered `later` (1-based, in arrival order of their
/// session). The error names the later request, the message, the block and the first differing bytes.
pub fn check_pair(earlier: usize, prev: &Value, later: usize, next: &Value) -> Result<(), String> {
    check_settings(earlier, prev, later, next)?;
    check_history(earlier, prev, later, next)
}

/// The part of [`check_pair`] that a move back keeps too: the model and what the request sends ahead of its messages.
pub fn check_settings(earlier: usize, prev: &Value, later: usize, next: &Value) -> Result<(), String> {
    for field in ["model", "tools", "system", "tool_choice", "thinking", "output_config"] {
        let (old, new) = (content(&prev[field]).to_string(), content(&next[field]).to_string());
        if old != new {
            return Err(format!(
                "request {later} changed the {field} of request {earlier}: {}",
                differs(field, &old, &new)
            ));
        }
    }
    Ok(())
}

/// Whether the first `count` messages stand in both requests, byte for byte as the cache reads them (`cache_control`
/// markers aside). False for a count of 0 or one that either request does not reach.
pub fn same_head(prev: &Value, next: &Value, count: usize) -> bool {
    let (old, new) = (messages(prev), messages(next));
    let same = |(a, b): (&WireMessage, &WireMessage)| {
        a.role == b.role && a.fields == b.fields && a.blocks.iter().map(|x| &x.0).eq(b.blocks.iter().map(|x| &x.0))
    };
    count > 0 && old.len() >= count && new.len() >= count && old.iter().zip(&new).take(count).all(same)
}

/// The part of [`check_pair`] about the messages: the ones of `prev` stand at the head of `next`.
fn check_history(earlier: usize, prev: &Value, later: usize, next: &Value) -> Result<(), String> {
    let mut old = messages(prev);
    while old.last().is_some_and(WireMessage::is_directive) {
        old.pop();
    }
    let new = messages(next);
    let last = old.len().saturating_sub(1);
    if new.len() < old.len() {
        return Err(format!(
            "request {later} has {} messages, request {earlier} had {}",
            new.len(),
            old.len()
        ));
    }
    // The same wording as the provider's bust report (`message N of M (role) changed`), with the request it breaks.
    let count = old.len();
    for (i, (a, b)) in old.iter().zip(&new).enumerate() {
        let moved = |detail: String| {
            format!(
                "request {later}: message {i} of {count} ({}) changed, against request {earlier}: {detail}",
                a.role
            )
        };
        if a.role != b.role {
            return Err(moved(format!("the message is now {}", b.role)));
        }
        if a.fields != b.fields {
            return Err(moved(differs("fields", &a.fields, &b.fields)));
        }
        if b.blocks.len() < a.blocks.len() || (i < last && a.blocks.len() != b.blocks.len()) {
            return Err(moved(format!("{} blocks became {}", a.blocks.len(), b.blocks.len())));
        }
        for (j, ((x, _), (y, _))) in a.blocks.iter().zip(&b.blocks).enumerate() {
            if x != y {
                return Err(moved(format!("block {j}: {}", differs("block", x, y))));
            }
        }
    }
    Ok(())
}
