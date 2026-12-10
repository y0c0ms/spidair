//! The request's `messages` for the chat completions API: the system prompt, user content with images, tool results
//! (with the bridge message for providers that refuse a user turn right after them), assistant turns with their
//! reasoning fields and details, and the prompt cache breakpoints.

use serde_json::{Value, json};
use spidair_types::{AssistantMessage, ContentBlock, StreamRequest, ToolResultMessage};

use super::{BRIDGE, Compat, REASONING_FIELDS, normalize_id};
use crate::convert::{Prepared, system_text, transform};

fn image_url(data: &str, mime: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{data}")}})
}

pub(super) fn messages(req: &StreamRequest, c: &Compat) -> Vec<Value> {
    let model = &req.model;
    let mut out = Vec::new();
    let system = system_text(req);
    if !system.is_empty() {
        let role = if model.reasoning && c.developer_role {
            "developer"
        } else {
            "system"
        };
        out.push(json!({"role": role, "content": system}));
    }
    let openai = model.provider == "openai";
    let prepared = transform(req, &|id| normalize_id(id, openai));
    let mut after_tools = false;
    let mut i = 0;
    while i < prepared.len() {
        match &prepared[i] {
            Prepared::User(blocks, plain) => {
                if c.assistant_after_tool_result && after_tools {
                    out.push(json!({"role": "assistant", "content": BRIDGE}));
                }
                out.extend(user(blocks, *plain));
                after_tools = false;
            }
            Prepared::Assistant(a) => {
                out.extend(assistant(a, c, model.reasoning));
                after_tools = false;
            }
            Prepared::ToolResult(_) => {
                let results: Vec<&ToolResultMessage> = prepared[i..]
                    .iter()
                    .map_while(|m| match m {
                        Prepared::ToolResult(r) => Some(r),
                        _ => None,
                    })
                    .collect();
                i += results.len();
                after_tools = tool_results(&results, c, model.supports_images(), &mut out);
                continue;
            }
        }
        i += 1;
    }
    out
}

fn user(blocks: &[ContentBlock], plain: bool) -> Option<Value> {
    if plain {
        let text = blocks.first().and_then(ContentBlock::as_text).unwrap_or_default();
        return Some(json!({"role": "user", "content": text}));
    }
    let content: Vec<Value> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) if !t.text.is_empty() => Some(json!({"type": "text", "text": t.text})),
            ContentBlock::Image(i) => Some(image_url(&i.data, &i.mime_type)),
            _ => None,
        })
        .collect();
    (!content.is_empty()).then(|| json!({"role": "user", "content": content}))
}

/// Pushes the tool messages, and a user message with their images; true when the last message is a tool result.
fn tool_results(results: &[&ToolResultMessage], c: &Compat, images_ok: bool, out: &mut Vec<Value>) -> bool {
    let mut images = Vec::new();
    for r in results {
        let text = spidair_types::blocks_text(&r.content);
        let has_images = r.content.iter().any(|b| matches!(b, ContentBlock::Image(_)));
        let text = match () {
            () if !text.trim().is_empty() => text,
            () if has_images => "(see attached image)".to_owned(),
            () => "(no tool output)".to_owned(),
        };
        let mut msg = json!({"role": "tool", "content": text, "tool_call_id": r.tool_call_id});
        if c.tool_result_name && !r.tool_name.is_empty() {
            msg["name"] = json!(r.tool_name);
        }
        out.push(msg);
        if images_ok {
            images.extend(r.content.iter().filter_map(|b| match b {
                ContentBlock::Image(i) => Some(image_url(&i.data, &i.mime_type)),
                _ => None,
            }));
        }
    }
    if images.is_empty() {
        return true;
    }
    if c.assistant_after_tool_result {
        out.push(json!({"role": "assistant", "content": BRIDGE}));
    }
    images.insert(
        0,
        json!({"type": "text", "text": "Attached image(s) from tool result:"}),
    );
    out.push(json!({"role": "user", "content": images}));
    false
}

/// A thinking signature that is a JSON array of `OpenRouter` reasoning details.
pub(super) fn reasoning_details(signature: Option<&str>) -> Option<Value> {
    let v: Value = serde_json::from_str(signature?).ok()?;
    let items = v.as_array()?;
    (!items.is_empty() && items.iter().all(is_reasoning_detail)).then_some(v)
}

pub(super) fn is_reasoning_detail(d: &Value) -> bool {
    let field = match d["type"].as_str() {
        Some("reasoning.summary") => "summary",
        Some("reasoning.encrypted") => "data",
        Some("reasoning.text") => "text",
        _ => return false,
    };
    d[field].is_string()
}

pub(super) fn assistant(a: &AssistantMessage, c: &Compat, reasoning_model: bool) -> Option<Value> {
    let empty = if c.assistant_after_tool_result || c.non_null_assistant_content {
        json!("")
    } else {
        Value::Null
    };
    let mut msg = json!({"role": "assistant", "content": empty});
    let texts: Vec<&str> = a
        .content
        .iter()
        .filter_map(ContentBlock::as_text)
        .filter(|t| !t.trim().is_empty())
        .collect();
    let text = texts.concat();
    let thinking: Vec<_> = a
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Thinking(t) => Some(t),
            _ => None,
        })
        .collect();
    let details = thinking
        .iter()
        .find_map(|t| reasoning_details(t.thinking_signature.as_deref()));
    let readable: Vec<_> = thinking.iter().filter(|t| !t.thinking.trim().is_empty()).collect();
    if !readable.is_empty() && c.thinking_as_text {
        let joined: Vec<&str> = readable.iter().map(|t| t.thinking.as_str()).collect();
        let mut parts = vec![json!({"type": "text", "text": joined.join("\n\n")})];
        parts.extend(texts.iter().map(|t| json!({"type": "text", "text": t})));
        msg["content"] = Value::Array(parts);
    } else {
        if !text.is_empty() {
            msg["content"] = json!(text);
        }
        let field = readable.first().and_then(|t| t.thinking_signature.as_deref());
        if let Some(field) = field.filter(|f| details.is_none() && REASONING_FIELDS.contains(f)) {
            let joined: Vec<&str> = readable.iter().map(|t| t.thinking.as_str()).collect();
            msg[field] = json!(joined.join("\n"));
        }
    }
    let calls: Vec<Value> = a
        .tool_calls()
        .map(|t| {
            json!({"id": t.id, "type": "function", "function": {"name": t.name, "arguments": t.arguments.to_string()}})
        })
        .collect();
    if !calls.is_empty() {
        msg["tool_calls"] = Value::Array(calls);
    }
    if let Some(d) = details {
        msg["reasoning_details"] = d;
    }
    if c.reasoning_content_on_assistant && reasoning_model && msg.get("reasoning_content").is_none() {
        msg["reasoning_content"] = json!("");
    }
    let has_content = match &msg["content"] {
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => false,
    };
    (has_content || msg.get("tool_calls").is_some()).then_some(msg)
}

/// Anthropic cache breakpoints for Claude behind `OpenRouter`: system prompt, last tool, last conversation text.
pub(super) fn apply_cache_control(messages: &mut [Value], tools: Option<&mut Value>, cc: &Value) {
    if let Some(m) = messages
        .iter_mut()
        .find(|m| m["role"] == "system" || m["role"] == "developer")
    {
        mark_text(m, cc);
    }
    if let Some(last) = tools.and_then(Value::as_array_mut).and_then(|t| t.last_mut()) {
        last["cache_control"] = cc.clone();
    }
    for m in messages.iter_mut().rev() {
        if matches!(m["role"].as_str(), Some("user" | "assistant" | "tool")) && mark_text(m, cc) {
            return;
        }
    }
}

fn mark_text(m: &mut Value, cc: &Value) -> bool {
    if let Some(text) = m["content"].as_str() {
        if text.is_empty() {
            return false;
        }
        m["content"] = json!([{"type": "text", "text": text, "cache_control": cc}]);
        return true;
    }
    let part = m["content"]
        .as_array_mut()
        .and_then(|parts| parts.iter_mut().rev().find(|p| p["type"] == "text"));
    part.map(|p| p["cache_control"] = cc.clone()).is_some()
}
