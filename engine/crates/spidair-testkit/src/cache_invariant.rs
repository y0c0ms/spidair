//! The prompt-cache invariant (docs/engine/CACHE-INVARIANT.md), checked by the mock Anthropic server on every request it
//! receives, so every test that talks to the mock is a cache test. The rules: for each consecutive pair of requests (k, k+1)
//! of one session, `tools` and `system` are byte-identical, `messages[0..len_k-1]` are identical per block (roles included),
//! and the last message of k may only grow. Cache markers are not content. A string content and a one-text-block array are
//! the same prompt. A pair the engine declared (`MockAnthropic::expect_bust`) may differ.

use serde_json::{Value, json};

/// One message as the cache reads it: its role and its content blocks, each serialized on its own. A string content
/// is one text block (the API reads both as the same prompt).
pub struct WireMessage {
    /// The role as sent (`user`, `assistant`, `system`).
    pub role: String,
    /// Each content block serialized on its own, markers removed.
    pub blocks: Vec<String>,
}

/// `value` with every `cache_control` marker removed (a marker is not content; the rolling one moves to the newest block).
pub fn content(value: &Value) -> Value {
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

/// The messages of `body` as the cache reads them.
pub fn messages(body: &Value) -> Vec<WireMessage> {
    body["messages"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|message| {
            let content = content(&message["content"]);
            let blocks = match &content {
                Value::Array(items) => items.iter().map(Value::to_string).collect(),
                Value::String(text) => vec![json!({"type": "text", "text": text}).to_string()],
                _ => Vec::new(),
            };
            WireMessage {
                role: message["role"].as_str().unwrap_or("?").to_owned(),
                blocks,
            }
        })
        .collect()
}

/// The units a prompt cache reads in order: the tools, the system prompt, then every block of every message with its role.
/// A block is a unit of its own, so a message that gains a block keeps the blocks it had as a cache hit.
pub fn cache_units(body: &Value) -> Vec<String> {
    let mut units = vec![
        content(&body["tools"]).to_string(),
        content(&body["system"]).to_string(),
    ];
    for message in messages(body) {
        units.extend(
            message
                .blocks
                .into_iter()
                .map(|block| format!("{}\n{block}", message.role)),
        );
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
    for field in ["tools", "system"] {
        let (old, new) = (content(&prev[field]).to_string(), content(&next[field]).to_string());
        if old != new {
            return Err(format!(
                "request {later} changed the {field} of request {earlier}: {}",
                differs(field, &old, &new)
            ));
        }
    }
    let old = messages(prev);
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
        if i < last && a.blocks.len() != b.blocks.len() {
            return Err(moved(format!("{} blocks became {}", a.blocks.len(), b.blocks.len())));
        }
        for (j, (x, y)) in a.blocks.iter().zip(&b.blocks).enumerate() {
            if x != y {
                return Err(moved(format!("block {j}: {}", differs("block", x, y))));
            }
        }
    }
    Ok(())
}
