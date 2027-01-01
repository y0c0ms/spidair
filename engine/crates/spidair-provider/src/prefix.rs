//! Prompt-prefix fingerprints: which part of a request the provider can reuse from its cache.
//!
//! A provider cache reuses the longest unchanged prefix of the previous request. The request is split into
//! components in cache order: settings, tools, system, then one component per message. A change in an early
//! component reprocesses everything after it. `cache_control` keys are ignored at every depth, so markers never
//! look like a change. Ported from `extensions/cache-control/prefix.ts`.
//!
//! Components keep their canonical JSON text (not a hash): the previous request is compared with the next one in
//! full, so there is no collision to reason about, and the text gives the reason when something changed.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use crate::cache::CacheBust;

/// A change within this many tokens of the end of the previous request costs little. It is not reported.
pub(crate) const STABILITY_TAIL_TOKENS: u64 = 1024;

/// Request keys that are not part of the cached prefix: output limits and sampling (Pi trims `max_tokens` as the
/// context fills and the prefix is still read from cache), streaming, effort (a change of it does rewrite the cache, but
/// this fingerprint does not report it: the thinking warning does, see `cache::thinking_switch_warning`), and an abort
/// signal (not a setting). `thinking` is not a setting either: it is its own component, see
/// [`Kind::Thinking`].
const NOT_IN_PREFIX: [&str; 17] = [
    "max_tokens",
    "max_output_tokens",
    "max_completion_tokens",
    "maxOutputTokens",
    "generationConfig",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
    "stream",
    "stream_options",
    "metadata",
    "thinking",
    "output_config",
    "reasoning",
    "reasoning_effort",
    "signal",
];
const CACHE_CONTROL: &str = "cache_control";
const CONVERSATION: [&str; 3] = ["messages", "contents", "input"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Settings,
    Tools,
    System,
    /// The `thinking` setting of an Anthropic request. A change reprocesses the messages after it; the tools and the
    /// system prompt stay cached.
    Thinking,
    Message,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Component {
    kind: Kind,
    index: usize,
    role: Option<String>,
    /// Canonical JSON of the component.
    text: String,
}

impl Component {
    fn tokens(&self) -> u64 {
        estimate_tokens(&self.text)
    }
}

impl Fingerprint {
    /// The estimated tokens of the whole request (Node's `estimateOf`).
    pub(crate) fn estimate(&self) -> u64 {
        self.components.iter().map(Component::tokens).sum()
    }

    /// SHA-256 of the leading components (settings, tools, system prompt, thinking): what a cache mark is written under.
    pub(crate) fn leading_digest(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        for c in self.components.iter().take_while(|c| c.kind != Kind::Message) {
            h.update(c.text.as_bytes());
            h.update([0]);
        }
        h.finalize().into()
    }
}

/// The prefix of one request, as the provider reads it.
#[derive(Debug, Clone, Default)]
pub(crate) struct Fingerprint {
    components: Vec<Component>,
    /// Each request setting as canonical JSON, for explaining a settings bust.
    settings: BTreeMap<String, String>,
    tool_names: Vec<String>,
}

/// Rough estimate: about four characters per token.
pub(crate) fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// Canonical JSON: sorted keys, `cache_control` dropped at every depth.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().filter(|(k, _)| k.as_str() != CACHE_CONTROL).collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (key, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(val, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn canonical_of(value: &Value) -> String {
    let mut out = String::new();
    canonical(value, &mut out);
    out
}

fn component(kind: Kind, index: usize, role: Option<String>, value: &Value) -> Component {
    Component {
        kind,
        index,
        role,
        text: canonical_of(value),
    }
}

/// A single text block with no other keys than `type`, `text` and `cache_control`, as its plain string.
/// Anthropic reads both forms as the same input, so Pi's text-block form and its string form are one prefix.
fn plain_text(content: &Value) -> Option<&str> {
    let [block] = content.as_array()?.as_slice() else {
        return None;
    };
    let obj = block.as_object()?;
    let only_text_keys = obj
        .keys()
        .all(|k| matches!(k.as_str(), "type" | "text" | CACHE_CONTROL));
    if !only_text_keys || obj.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    obj.get("text").and_then(Value::as_str)
}

/// The message as the provider reads it for the prefix. Multi-block content, images and tool results stay as they
/// are.
fn prefix_form(message: &Value) -> Value {
    let text = message.get("content").and_then(plain_text).map(str::to_owned);
    match (text, message.as_object()) {
        (Some(text), Some(obj)) => {
            let mut out: Map<String, Value> = obj.clone();
            out.insert("content".into(), Value::String(text));
            Value::Object(out)
        }
        _ => message.clone(),
    }
}

fn role_of(message: &Value) -> Option<String> {
    message.get("role").and_then(Value::as_str).map(str::to_owned)
}

/// Tool names: `name`, else `function.name` (the chat-completions shape), else "?".
fn tool_names(tools: &Value) -> Vec<String> {
    let Some(items) = tools.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .map(|t| {
            t.get("name")
                .or_else(|| t.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_owned()
        })
        .collect()
}

/// The prefix of a request body (the JSON the provider sends, markers included: they are ignored).
pub(crate) fn fingerprint(body: &Value) -> Fingerprint {
    let empty = Map::new();
    let obj = body.as_object().unwrap_or(&empty);
    let null = Value::Null;
    let tools = obj.get("tools").unwrap_or(&null);
    let system = obj.get("system").unwrap_or(&null);

    let settings_map: Map<String, Value> = obj
        .iter()
        .filter(|(k, _)| {
            let k = k.as_str();
            !(NOT_IN_PREFIX.contains(&k) || CONVERSATION.contains(&k) || k == "tools" || k == "system")
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let settings = settings_map.iter().map(|(k, v)| (k.clone(), canonical_of(v))).collect();

    let mut components = vec![
        component(Kind::Settings, 0, None, &Value::Object(settings_map)),
        component(Kind::Tools, 0, None, tools),
        component(Kind::System, 0, None, system),
        component(Kind::Thinking, 0, None, obj.get("thinking").unwrap_or(&null)),
    ];
    if let Some(messages) = CONVERSATION.iter().find_map(|k| obj.get(*k)).and_then(Value::as_array) {
        for (i, m) in messages.iter().enumerate() {
            components.push(component(Kind::Message, i, role_of(m), &prefix_form(m)));
        }
    }
    Fingerprint {
        components,
        settings,
        tool_names: tool_names(tools),
    }
}

/// Which request settings differ, as `key: old → new`.
fn settings_diff(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<String> {
    a.keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| {
            format!(
                "{k}: {} → {}",
                short(a.get(k).map(String::as_str)),
                short(b.get(k).map(String::as_str))
            )
        })
        .collect()
}

/// A value cut to 40 characters (the last one `…`), or `(unset)`.
fn short(v: Option<&str>) -> String {
    match v {
        None => "(unset)".to_owned(),
        Some(s) if s.chars().count() > 40 => format!("{}…", s.chars().take(39).collect::<String>()),
        Some(s) => s.to_owned(),
    }
}

fn tools_diff(a: &[String], b: &[String]) -> String {
    let added: Vec<&str> = b.iter().filter(|n| !a.contains(n)).map(String::as_str).collect();
    let removed: Vec<&str> = a.iter().filter(|n| !b.contains(n)).map(String::as_str).collect();
    let mut parts = Vec::new();
    if !added.is_empty() {
        parts.push(format!("added {}", added.join(", ")));
    }
    if !removed.is_empty() {
        parts.push(format!("removed {}", removed.join(", ")));
    }
    if parts.is_empty() {
        if a.join(",") != b.join(",") {
            return "tool order changed".to_owned();
        }
        return "a tool's description or schema changed".to_owned();
    }
    parts.join("; ")
}

/// Where two texts first differ, with 40 characters from each side.
fn text_diff(a: &str, b: &str) -> String {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let i = a_chars.iter().zip(&b_chars).take_while(|(x, y)| x == y).count();
    let clip = |s: &[char]| {
        let end = (i + 40).min(s.len());
        let slice: String = s.get(i..end).unwrap_or_default().iter().collect();
        Value::String(slice).to_string()
    };
    format!(
        "first difference at char {i} of {}: {} → {}",
        a_chars.len(),
        clip(&a_chars),
        clip(&b_chars)
    )
}

/// The reason for the first changed component `i`.
fn reason(prev: &Fingerprint, next: &Fingerprint, i: usize) -> String {
    let old = &prev.components[i];
    let now = next.components.get(i);
    let now_text = now.map_or("", |c| c.text.as_str());
    match old.kind {
        Kind::Settings => {
            let diff = settings_diff(&prev.settings, &next.settings);
            if diff.is_empty() {
                "request settings changed".to_owned()
            } else {
                format!("request settings changed ({})", diff.join("; "))
            }
        }
        Kind::Tools => format!("tool list changed ({})", tools_diff(&prev.tool_names, &next.tool_names)),
        Kind::System => format!("system prompt changed ({})", text_diff(&old.text, now_text)),
        Kind::Thinking => format!(
            "thinking changed ({} → {})",
            short(Some(old.text.as_str())),
            short(Some(now_text))
        ),
        Kind::Message => {
            let role = old.role.as_deref().unwrap_or("?");
            if now.is_none() {
                return format!("conversation shortened at message {} ({role})", old.index);
            }
            let count = prev.components.iter().filter(|c| c.kind == Kind::Message).count();
            format!(
                "message {} of {count} ({role}) changed ({})",
                old.index,
                text_diff(&old.text, now_text)
            )
        }
    }
}

/// Compares the new request with the previous one. A bust is reported only when the reprocessed part is larger
/// than the tail tolerance. A normal append (every earlier component unchanged) is never a bust.
pub(crate) fn find_bust(prev: &Fingerprint, next: &Fingerprint) -> Option<CacheBust> {
    let (a, b) = (&prev.components, &next.components);
    let i = a.iter().zip(b).take_while(|(x, y)| x.text == y.text).count();
    if i == a.len() {
        return None;
    }
    let reprocessed_tokens: u64 = a[i..].iter().map(Component::tokens).sum();
    if reprocessed_tokens <= STABILITY_TAIL_TOKENS {
        return None;
    }
    Some(CacheBust {
        reason: reason(prev, next, i),
        reprocessed_tokens,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // About 3000 tokens, well above the tail tolerance.
    const SYSTEM: &str = "s";

    fn long_system() -> String {
        "s".repeat(12000)
    }

    fn tools() -> Value {
        json!([
            {"name": "read", "description": "read a file"},
            {"name": "bash", "description": "run a command"},
        ])
    }

    fn user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    fn reply() -> Value {
        json!({"role": "assistant", "content": [{"type": "text", "text": "ok"}]})
    }

    fn req(messages: &[Value]) -> Value {
        json!({"model": "claude-opus", "max_tokens": 100, "system": long_system(), "tools": tools(), "messages": messages})
    }

    fn texts(fp: &Fingerprint) -> Vec<&str> {
        fp.components.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn estimates_about_four_characters_per_token() {
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens(""), 0);
    }

    #[test]
    fn a_normal_append_and_an_identical_request_are_not_busts() {
        let prev = fingerprint(&req(&[user(SYSTEM)]));
        let next = fingerprint(&req(&[user(SYSTEM), reply(), user("next question")]));
        assert!(find_bust(&prev, &next).is_none());
        assert!(find_bust(&prev, &fingerprint(&req(&[user(SYSTEM)]))).is_none());
    }

    #[test]
    fn a_system_prompt_edit_is_a_bust_with_the_reprocessed_tokens() {
        let prev = fingerprint(&req(&[user(SYSTEM), reply()]));
        let mut edited = req(&[user(SYSTEM), reply()]);
        edited["system"] = json!(format!("{} edited", long_system()));
        let next = fingerprint(&edited);
        let bust = find_bust(&prev, &next).expect("bust");
        assert_eq!(
            bust.reason,
            "system prompt changed (first difference at char 12001 of 12002: \"\\\"\" → \" edited\\\"\")"
        );
        // The system prompt and both messages are reprocessed.
        let expected: u64 = prev.components[2..].iter().map(Component::tokens).sum();
        assert_eq!(bust.reprocessed_tokens, expected);
        assert!(bust.reprocessed_tokens > STABILITY_TAIL_TOKENS);
    }

    #[test]
    fn a_tool_reorder_is_a_bust_and_a_tool_added_or_removed_is_named() {
        let prev = fingerprint(&req(&[user(SYSTEM)]));
        let mut reversed = req(&[user(SYSTEM)]);
        reversed["tools"] = json!([tools()[1].clone(), tools()[0].clone()]);
        let bust = find_bust(&prev, &fingerprint(&reversed)).expect("bust");
        assert_eq!(bust.reason, "tool list changed (tool order changed)");

        let mut added = req(&[user(SYSTEM)]);
        added["tools"] = json!([tools()[0].clone(), tools()[1].clone(), {"name": "grep"}]);
        let bust = find_bust(&prev, &fingerprint(&added)).expect("bust");
        assert_eq!(bust.reason, "tool list changed (added grep)");
    }

    #[test]
    fn a_changed_model_is_a_bust_that_names_the_setting() {
        let prev = fingerprint(&req(&[user(SYSTEM)]));
        let mut other = req(&[user(SYSTEM)]);
        other["model"] = json!("other");
        let bust = find_bust(&prev, &fingerprint(&other)).expect("bust");
        assert_eq!(
            bust.reason,
            "request settings changed (model: \"claude-opus\" → \"other\")"
        );
    }

    #[test]
    fn an_edited_earlier_message_is_a_bust_that_names_the_message() {
        let y = "y".repeat(8000);
        let z = "z".repeat(8000);
        let prev = fingerprint(&req(&[user(&y), reply(), user(SYSTEM)]));
        let next = fingerprint(&req(&[user(&z), reply(), user(SYSTEM)]));
        let bust = find_bust(&prev, &next).expect("bust");
        assert_eq!(
            bust.reason,
            format!(
                "message 0 of 3 (user) changed (first difference at char 12 of 8028: \"{}\" → \"{}\")",
                "y".repeat(40),
                "z".repeat(40)
            )
        );
    }

    #[test]
    fn a_shorter_history_is_a_bust() {
        let prev = fingerprint(&req(&[user(SYSTEM), reply(), user(&"y".repeat(8000))]));
        let next = fingerprint(&req(&[user(SYSTEM), reply()]));
        let bust = find_bust(&prev, &next).expect("bust");
        assert_eq!(bust.reason, "conversation shortened at message 2 (user)");
    }

    #[test]
    fn a_change_within_the_tail_tolerance_is_not_reported() {
        let prev = fingerprint(&req(&[user(SYSTEM), reply(), user("short message")]));
        let next = fingerprint(&req(&[user(SYSTEM), reply(), user("different but small")]));
        assert!(find_bust(&prev, &next).is_none());
    }

    #[test]
    fn cache_control_markers_and_key_order_do_not_change_the_fingerprint() {
        let plain = json!({"model": "m", "system": [{"type": "text", "text": "sys"}], "messages": [user("hi")]});
        let marked = json!({
            "messages": [{"content": [{"cache_control": {"type": "ephemeral"}, "text": "hi", "type": "text"}], "role": "user"}],
            "system": [{"text": "sys", "type": "text", "cache_control": {"type": "ephemeral"}}],
            "model": "m",
        });
        assert_eq!(texts(&fingerprint(&plain)), texts(&fingerprint(&marked)));
    }

    #[test]
    fn thinking_effort_and_sampling_are_not_busts_but_the_model_is() {
        let big: Vec<Value> = (0..40)
            .map(|i| user(&format!("message {i} {}", "x".repeat(400))))
            .collect();
        let base = json!({"model": "claude-haiku-5-5", "max_tokens": 8000, "system": [{"type": "text", "text": "sys"}], "tools": [], "messages": big});
        let mut low = base;
        low["thinking"] = json!({"type": "adaptive"});
        low["output_config"] = json!({"effort": "low"});
        let mut high = low.clone();
        high["output_config"] = json!({"effort": "high"});
        high["max_tokens"] = json!(63380);
        high["temperature"] = json!(0.7);
        high["stream"] = json!(true);
        let mut other_model = high.clone();
        other_model["model"] = json!("claude-opus-5");
        assert!(find_bust(&fingerprint(&low), &fingerprint(&high)).is_none());
        assert!(find_bust(&fingerprint(&high), &fingerprint(&other_model)).is_some());
    }

    #[test]
    fn a_changed_thinking_budget_busts_the_messages_and_keeps_the_system_and_tools() {
        // The system prompt is about 10k tokens and the messages about 10k: a thinking change reprocesses the messages
        // only (Anthropic keeps the tools and the system prompt cached across it).
        let system = "s".repeat(40_000);
        let big: Vec<Value> = (0..20)
            .map(|i| user(&format!("message {i} {}", "x".repeat(2000))))
            .collect();
        let base = json!({"model": "claude-sonnet-4-5", "max_tokens": 8000, "system": [{"type": "text", "text": system}], "tools": [{"name": "read"}], "thinking": {"type": "enabled", "budget_tokens": 8192}, "messages": big});
        let mut lower = base.clone();
        lower["thinking"] = json!({"type": "enabled", "budget_tokens": 2048});
        let bust = find_bust(&fingerprint(&base), &fingerprint(&lower)).expect("bust");
        assert!(bust.reason.starts_with("thinking changed ("), "{}", bust.reason);
        assert!(
            (9_000..13_000).contains(&bust.reprocessed_tokens),
            "the messages only, not the 10k-token system prompt too: {}",
            bust.reprocessed_tokens
        );
    }

    #[test]
    fn a_payload_that_keeps_its_conversation_in_contents_is_not_a_settings_bust_when_it_grows() {
        let turn = |i: usize| json!({"role": "user", "parts": [{"text": format!("message {i} {}", "x".repeat(400))}]});
        let a = json!({"model": "gemini-4-neon", "system": "sys", "tools": [], "signal": {}, "contents": (0..40).map(turn).collect::<Vec<_>>()});
        let mut b = a.clone();
        b["signal"] = json!({"other": 1});
        b["contents"] = json!((0..42).map(turn).collect::<Vec<_>>());
        assert!(find_bust(&fingerprint(&a), &fingerprint(&b)).is_none());
    }

    #[test]
    fn the_last_user_message_as_one_block_and_as_a_plain_string_are_one_prefix() {
        let text = "X".repeat(20000);
        let block = json!({"role": "user", "content": [{"type": "text", "text": text, "cache_control": {"type": "ephemeral"}}]});
        let prev = fingerprint(&json!({"messages": [block]}));
        let next = fingerprint(&json!({"messages": [user(&text), reply(), user("next question")]}));
        assert!(find_bust(&prev, &next).is_none());
        assert!(find_bust(&next, &prev).is_none());
    }

    #[test]
    fn a_changed_text_in_a_single_block_message_is_still_a_bust() {
        let block = json!({"role": "user", "content": [{"type": "text", "text": "X".repeat(20000)}]});
        let prev = fingerprint(&json!({"messages": [block]}));
        let next = fingerprint(&json!({"messages": [user(&"Y".repeat(20000)), reply(), user("next question")]}));
        let bust = find_bust(&prev, &next).expect("bust");
        assert!(
            bust.reason
                .starts_with("message 0 of 1 (user) changed (first difference at char 12 ")
        );
    }

    #[test]
    fn multi_block_images_and_tool_results_do_not_normalise_to_a_string() {
        let message = |content: Value| fingerprint(&json!({"messages": [{"role": "user", "content": content}]}));
        let plain = message(json!("ab"));
        assert_ne!(
            message(json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])).components[4],
            plain.components[4]
        );
        assert_ne!(
            message(json!([{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "ab"}}]))
                .components[4],
            message(json!("ab")).components[4]
        );
        assert_ne!(
            message(json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ab"}])).components[4],
            plain.components[4]
        );
    }

    #[test]
    fn system_as_a_string_and_as_a_block_are_different_text_but_same_settings() {
        let a = fingerprint(&json!({"model": "m", "system": SYSTEM}));
        assert_eq!(a.components[2].kind, Kind::System);
        assert_eq!(a.components[2].text, "\"s\"");
        let b = fingerprint(&json!({"model": "m", "system": [{"type": "text", "text": SYSTEM}]}));
        assert_eq!(b.components[2].kind, Kind::System);
        assert_ne!(b.components[2].text, a.components[2].text);
        assert_eq!(
            b.settings, a.settings,
            "the system prompt is not a setting in either form"
        );
    }

    #[test]
    fn canonical_text_puts_a_comma_between_array_items_and_object_entries_only() {
        let mut out = String::new();
        canonical(&json!([1, "a", null]), &mut out);
        assert_eq!(out, "[1,\"a\",null]");
        let mut out = String::new();
        canonical(&json!({"b": 1, "a": [true, false]}), &mut out);
        assert_eq!(out, "{\"a\":[true,false],\"b\":1}");
    }

    #[test]
    fn only_a_single_text_block_of_text_keys_is_read_as_its_string() {
        assert_eq!(
            plain_text(&json!([{"type": "text", "text": "hi", "cache_control": {}}])),
            Some("hi")
        );
        assert_eq!(plain_text(&json!([{"type": "tool_use", "text": "hi"}])), None);
        assert_eq!(plain_text(&json!([{"type": "text", "text": "hi", "extra": 1}])), None);
    }

    #[test]
    fn a_value_is_cut_only_past_forty_characters() {
        let forty = "a".repeat(40);
        let forty_one = "a".repeat(41);
        assert_eq!(short(Some(forty.as_str())), forty);
        assert_eq!(short(Some(forty_one.as_str())), format!("{}…", "a".repeat(39)));
        assert_eq!(short(None), "(unset)");
    }
}
