//! Messages the provider has already received, in the form they were sent.
//!
//! The provider caches a request by its prefix. A sent message is never redacted again: rewriting it would bust the
//! cache from that message on. A value learned later applies to new messages only. An old message that holds it was
//! sent with it in clear and stays so; [`SentMessages::scrub_request`] reports those names so the caller can warn once.
//!
//! Ported from `extensions/secret-guard/sent-messages.ts`.

use serde_json::{Map, Value};

const CACHE_CONTROL: &str = "cache_control";

/// One message of the conversation: its identity (the raw message without cache markers) and the body that was sent.
struct Sent {
    identity: Value,
    body: Value,
}

/// The conversation as it was sent in one session. Keep one per session and call [`SentMessages::clear`] on shutdown.
#[derive(Default)]
pub struct SentMessages {
    sent: Vec<Sent>,
}

impl SentMessages {
    /// Scrubs a request for the provider and returns the payload to send.
    ///
    /// The conversation (`messages` or Gemini `contents`) is scrubbed message by message: a message at the same position
    /// with the same identity as in the latest request is reused in the form it was sent. Other messages go through
    /// `redact`, and so does everything else in the payload. `known` names the known values found in a text. The second
    /// result lists the names of known values that the reused messages hold: they were sent before those values were known.
    ///
    /// The input is not mutated. A payload without a conversation is scrubbed whole and nothing is recorded.
    pub fn scrub_request<R, K>(&mut self, payload: &Value, redact: R, known: K) -> (Value, Vec<String>)
    where
        R: Fn(&str) -> String,
        K: Fn(&str) -> Vec<String>,
    {
        let plain = |v: &Value| map_tree(v, false, &mut |s| redact(s));
        let (Some((key, messages)), Value::Object(fields)) = (conversation(payload), payload) else {
            return (plain(payload), Vec::new());
        };
        let previous = std::mem::take(&mut self.sent);
        let mut exposed = Vec::new();
        let mut sent = Vec::with_capacity(messages.len());
        let mut scrubbed = Vec::with_capacity(messages.len());
        for (i, message) in messages.iter().enumerate() {
            let identity = map_tree(message, true, &mut |s| s.to_owned());
            let body = match previous.get(i) {
                Some(before) if before.identity == identity => {
                    expose(&before.body, &known, &mut exposed);
                    with_markers(Some(message), &before.body)
                }
                _ => plain(message),
            };
            sent.push(Sent {
                identity,
                body: body.clone(),
            });
            scrubbed.push(body);
        }
        let mut out = Map::with_capacity(fields.len());
        for (k, v) in fields {
            let value = if k == key {
                Value::Array(std::mem::take(&mut scrubbed))
            } else {
                plain(v)
            };
            out.insert(k.clone(), value);
        }
        self.sent = sent;
        (Value::Object(out), exposed)
    }

    /// Drops the record. Called on session shutdown with the other session data.
    pub fn clear(&mut self) {
        self.sent.clear();
    }
}

/// The conversation array of a payload: `messages` first, then `contents`.
fn conversation(payload: &Value) -> Option<(&'static str, &Vec<Value>)> {
    let Value::Object(fields) = payload else {
        return None;
    };
    ["messages", "contents"]
        .into_iter()
        .find_map(|key| match fields.get(key) {
            Some(Value::Array(messages)) => Some((key, messages)),
            _ => None,
        })
}

/// Rebuilds a value with `leaf` applied to every string. With `skip_markers`, `cache_control` keys are dropped at any
/// depth. The input is left as it is.
fn map_tree(value: &Value, skip_markers: bool, leaf: &mut dyn FnMut(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(leaf(s)),
        Value::Array(items) => Value::Array(items.iter().map(|v| map_tree(v, skip_markers, leaf)).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|(k, _)| !(skip_markers && k.as_str() == CACHE_CONTROL))
                .map(|(k, v)| (k.clone(), map_tree(v, skip_markers, leaf)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Notes the known values held by a reused body.
fn expose(body: &Value, known: &impl Fn(&str) -> Vec<String>, exposed: &mut Vec<String>) {
    map_tree(body, false, &mut |text| {
        note_exposed(&known(text), exposed);
        text.to_owned()
    });
}

/// Adds the names not yet in `exposed`.
fn note_exposed(names: &[String], exposed: &mut Vec<String>) {
    for name in names {
        if !exposed.contains(name) {
            exposed.push(name.clone());
        }
    }
}

/// The frozen body with the `cache_control` markers of the current message. A marker copied from an earlier request
/// would add a breakpoint this request does not ask for.
fn with_markers(message: Option<&Value>, body: &Value) -> Value {
    match (message, body) {
        (Some(Value::Array(m)), Value::Array(b)) => {
            Value::Array(b.iter().enumerate().map(|(i, x)| with_markers(m.get(i), x)).collect())
        }
        (Some(Value::Object(m)), Value::Object(b)) => {
            let mut out: Map<String, Value> = b
                .iter()
                .filter(|(k, _)| k.as_str() != CACHE_CONTROL)
                .map(|(k, v)| (k.clone(), with_markers(m.get(k), v)))
                .collect();
            if let Some(marker) = m.get(CACHE_CONTROL) {
                out.insert(CACHE_CONTROL.to_owned(), marker.clone());
            }
            Value::Object(out)
        }
        _ => body.clone(),
    }
}
