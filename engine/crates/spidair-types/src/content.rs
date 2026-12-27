//! Content blocks inside messages (Pi's `TextContent`, `ThinkingContent`, `ImageContent`, `ToolCall`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Plain text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextContent {
    /// The text.
    pub text: String,
    /// Provider signature of the text (`OpenAI` responses: item id / phase as JSON).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_signature: Option<String>,
}

/// Model reasoning.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThinkingContent {
    /// The reasoning text (empty or opaque when redacted).
    pub thinking: String,
    /// Provider signature that must be sent back with the block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_signature: Option<String>,
    /// True when the provider redacted the reasoning; the signature holds the encrypted payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
}

/// A base64 image.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageContent {
    /// Base64 data (no `data:` prefix).
    pub data: String,
    /// MIME type, e.g. `image/png`.
    pub mime_type: String,
}

/// A tool call requested by the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Provider call id (`toolu_...`, `call_...`), echoed in the tool result.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Arguments, a JSON object.
    pub arguments: Value,
    /// Gemini thought signature for this call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_signature: Option<String>,
    /// Tool namespace (MCP style), when the provider uses one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// Why the streamed arguments could not be parsed, when they could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_error: Option<String>,
}

impl ToolCall {
    /// A call with the given id, name and arguments.
    pub fn new(id: impl Into<String>, name: impl Into<String>, arguments: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments,
            thought_signature: None,
            namespace: None,
            arguments_error: None,
        }
    }
}

/// `value` without the `null`s that `schema` (the tool's argument schema) reads as "not given".
///
/// A model told to fill every property of a tool's schema (a strict schema requires them all) sends `null` for an
/// optional one it has no value for, and the schema means absence by omission. Only such a `null` is removed: one of a
/// property the schema names, does not require and does not allow to be `null`. A nullable property (an MCP tool clears a
/// value with it), a required one, and whatever lies under an object the schema does not describe stay as sent. The agent
/// hands its tools, its hook gate and the dispatcher's schema check the arguments this returns.
#[must_use]
pub fn without_nulls(value: Value, schema: &Value) -> Value {
    let schema = described(schema);
    match value {
        Value::Object(entries) => {
            let required = |key: &str| {
                let names = schema.get("required").and_then(Value::as_array);
                names.is_some_and(|names| names.iter().any(|name| name == key))
            };
            let kept = entries.into_iter().filter_map(|(key, value)| {
                let Some(property) = schema.get("properties").and_then(|p| p.get(&key)) else {
                    return Some((key, value));
                };
                if value.is_null() {
                    return (required(&key) || allows_null(property)).then_some((key, value));
                }
                Some((key, without_nulls(value, property)))
            });
            Value::Object(kept.collect())
        }
        Value::Array(items) => match schema.get("items") {
            Some(item) => Value::Array(items.into_iter().map(|v| without_nulls(v, item)).collect()),
            None => Value::Array(items),
        },
        other => other,
    }
}

/// The schema that describes a value: the one branch of an `anyOf`/`oneOf` that is not `null`, else `schema` itself.
fn described(schema: &Value) -> &Value {
    let Some(branches) = ["anyOf", "oneOf"]
        .iter()
        .find_map(|key| schema.get(*key).and_then(Value::as_array))
    else {
        return schema;
    };
    let mut others = branches.iter().filter(|b| !allows_null(b));
    match (others.next(), others.next()) {
        (Some(only), None) => described(only),
        _ => schema,
    }
}

/// Whether `schema` takes `null`.
fn allows_null(schema: &Value) -> bool {
    let named = |kind: &Value| kind == "null";
    let typed = match schema.get("type") {
        Some(Value::Array(kinds)) => kinds.iter().any(named),
        Some(kind) => named(kind),
        None => false,
    };
    typed
        || schema.get("const").is_some_and(Value::is_null)
        || schema
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(Value::is_null))
        || ["anyOf", "oneOf"].iter().any(|key| {
            let branches = schema.get(*key).and_then(Value::as_array);
            branches.is_some_and(|branches| branches.iter().any(allows_null))
        })
}

/// One block of message content, tagged by `type` like Pi.
///
/// Block types this crate does not know (written by a newer Pi), and blocks whose fields do not parse, are kept as raw JSON in [`ContentBlock::Other`]
/// and written back unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ContentBlock {
    /// Plain text.
    Text(TextContent),
    /// Model reasoning.
    Thinking(ThinkingContent),
    /// An image.
    Image(ImageContent),
    /// A tool call.
    ToolCall(ToolCall),
    /// A block of an unknown type (or with fields that do not parse), kept verbatim.
    #[serde(untagged)]
    Other(Value),
}

impl ContentBlock {
    /// A text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextContent {
            text: text.into(),
            text_signature: None,
        })
    }

    /// An image block.
    pub fn image(data: impl Into<String>, mime_type: impl Into<String>) -> Self {
        Self::Image(ImageContent {
            data: data.into(),
            mime_type: mime_type.into(),
        })
    }

    /// The text of a text block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(t) => Some(&t.text),
            _ => None,
        }
    }

    /// The tool call of a tool call block.
    pub fn as_tool_call(&self) -> Option<&ToolCall> {
        match self {
            Self::ToolCall(c) => Some(c),
            _ => None,
        }
    }
}

/// Joins the text blocks of `blocks` with newlines (images, thinking and tool calls are skipped).
pub fn blocks_text(blocks: &[ContentBlock]) -> String {
    let texts: Vec<&str> = blocks.iter().filter_map(ContentBlock::as_text).collect();
    texts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocks_serialise_like_pi() {
        let cases = [
            (ContentBlock::text("hi"), json!({"type": "text", "text": "hi"})),
            (
                ContentBlock::image("AAAA", "image/png"),
                json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}),
            ),
            (
                ContentBlock::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: Some("sig".into()),
                    redacted: Some(true),
                }),
                json!({"type": "thinking", "thinking": "", "thinkingSignature": "sig", "redacted": true}),
            ),
            (
                ContentBlock::ToolCall(ToolCall::new("c1", "read", json!({"path": "a"}))),
                json!({"type": "toolCall", "id": "c1", "name": "read", "arguments": {"path": "a"}}),
            ),
        ];
        for (block, want) in cases {
            assert_eq!(serde_json::to_value(&block).unwrap(), want);
            assert_eq!(serde_json::from_value::<ContentBlock>(want).unwrap(), block);
        }
    }

    #[test]
    fn unknown_block_type_is_kept() {
        let raw = json!({"type": "audio", "data": "x", "format": "wav"});
        let block: ContentBlock = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(block, ContentBlock::Other(raw.clone()));
        assert_eq!(serde_json::to_value(&block).unwrap(), raw);
        assert_eq!(block.as_text(), None);
        assert!(block.as_tool_call().is_none());
    }

    #[test]
    fn only_a_null_the_schema_reads_as_absent_is_dropped() {
        let schema = json!({"type": "object", "required": ["id", "must"], "properties": {
            "id": {"type": "string"},
            "must": {"type": "string"},
            "limit": {"type": "integer"},
            "assignee": {"type": ["string", "null"]},
            "due": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            "state": {"enum": ["open", null]},
            "gone": {"const": null},
            "nothing": {"type": "null"},
            "patch": {"type": "object"},
            "nested": {"anyOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {"type": "null"}]},
            "list": {"type": "array", "items": {"type": "object", "properties": {"b": {"type": "string"}}}},
            "plain": {"type": "array"},
            "either": {"oneOf": [{"type": "object", "properties": {"c": {"type": "string"}}}, {"type": "string"}]},
        }});
        let sent = json!({
            "id": "x", "must": null, "limit": null, "assignee": null, "due": null, "state": null, "gone": null,
            "nothing": null, "patch": {"due": null}, "nested": {"a": null}, "list": [{"b": null}, null],
            "plain": [{"b": null}], "either": {"c": null}, "unknown": null,
        });
        assert_eq!(
            without_nulls(sent, &schema),
            json!({
                "id": "x", "must": null, "assignee": null, "due": null, "state": null, "gone": null, "nothing": null,
                "patch": {"due": null}, "nested": {}, "list": [{}, null], "plain": [{"b": null}],
                "either": {"c": null}, "unknown": null,
            })
        );
        // An empty object stays an argument object: `{}` is no arguments, not other arguments.
        let optional = json!({"properties": {"action": {"type": "string"}}});
        assert_eq!(without_nulls(json!({"action": null}), &optional), json!({}));
        assert_eq!(without_nulls(Value::Null, &optional), Value::Null);
    }

    #[test]
    fn text_helpers() {
        let call = ContentBlock::ToolCall(ToolCall::new("c", "bash", json!({})));
        let blocks = vec![ContentBlock::text("a"), call.clone(), ContentBlock::text("b")];
        assert_eq!(blocks_text(&blocks), "a\nb");
        assert_eq!(call.as_tool_call().map(|c| c.name.as_str()), Some("bash"));
    }
}
