//! The `input` items of a Responses request: Pi's `renderResponsesTranscript` (`api/openai-responses-shared.js`) for the
//! neutral history. The system prompt is a developer (or, without reasoning, system) item first. Reasoning items are
//! replayed as the API returned them, only for the model that made them. When the request carries a configuration
//! update effort, each assistant turn made at a level is preceded by a `configuration_update` item for that level,
//! and the request's own level follows the last turn (Pi's `pushConfigurationUpdate`, without an effort baseline).

use serde_json::{Value, json};
use spidair_types::{AssistantMessage, ContentBlock, Model, StreamRequest, ToolResultMessage};

use crate::convert::{Prepared, short_hash, system_text, transform};

/// The assistant message extra that records the effort of its configuration update (Pi's `providerThinkingLevel`).
pub(super) const PROVIDER_LEVEL: &str = "providerThinkingLevel";

/// Pi's `normalizeIdPart`: characters outside `[A-Za-z0-9_-]` become `_`, at most 64 characters, no trailing `_`.
fn normalize_part(part: &str) -> String {
    let sanitized: String = part
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    sanitized.trim_end_matches('_').to_owned()
}

/// The tool call id of a message from another model, as the Responses API takes it (Pi's `normalizeToolCallId`): the
/// call id and the item id of `call|item`, each normalized, the item id a `fc_` id derived from the foreign one.
pub(super) fn normalize_call_id(id: &str) -> String {
    let mut parts = id.split('|');
    let (Some(call), Some(item)) = (parts.next(), parts.next()) else {
        return normalize_part(id);
    };
    let item: String = format!("fc_{}", short_hash(item)).chars().take(64).collect();
    format!("{}|{}", normalize_part(call), item)
}

/// Pi's `parseTextSignature`: the item id and phase of a text block's signature (a `v: 1` JSON object, or the bare
/// id of an older session).
fn text_signature(signature: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(sig) = signature.filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    if sig.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(sig)
        && v["v"] == 1
        && let Some(id) = v["id"].as_str()
    {
        let phase = v["phase"]
            .as_str()
            .filter(|p| matches!(*p, "commentary" | "final_answer"));
        return (Some(id.to_owned()), phase.map(str::to_owned));
    }
    (Some(sig.to_owned()), None)
}

/// The text signature the stream stores for a message item (Pi's `encodeTextSignatureV1`).
pub(super) fn encode_text_signature(id: &str, phase: Option<&str>) -> String {
    let mut payload = json!({"v": 1, "id": id});
    if let Some(phase) = phase {
        payload["phase"] = json!(phase);
    }
    payload.to_string()
}

/// The `input` of a request: the instruction item (in `instruction_role`), then the transcript in order. `update` is the
/// request's configuration update effort (`None` when the level is sent as `reasoning.effort`).
pub(super) fn items(req: &StreamRequest, instruction_role: &str, update: Option<&str>) -> Vec<Value> {
    let model = &req.model;
    let mut out = Vec::new();
    let system = system_text(req);
    if !system.is_empty() {
        out.push(json!({"role": instruction_role, "content": system}));
    }
    for (index, prepared) in transform(req, &normalize_call_id).iter().enumerate() {
        match prepared {
            Prepared::User(blocks, _) => out.extend(user(blocks)),
            Prepared::Assistant(a) => assistant(a, index, model, update, &mut out),
            Prepared::ToolResult(r) => out.push(tool_output(r, model.supports_images())),
        }
    }
    if let Some(effort) = update {
        out.push(configuration_update(effort));
    }
    out
}

/// A `configuration_update` item: the thinking level from here on.
pub(super) fn configuration_update(effort: &str) -> Value {
    json!({"type": "configuration_update", "reasoning": {"effort": effort}})
}

fn user(blocks: &[ContentBlock]) -> Option<Value> {
    let content: Vec<Value> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(json!({"type": "input_text", "text": t.text})),
            ContentBlock::Image(i) => Some(image(&i.data, &i.mime_type)),
            _ => None,
        })
        .collect();
    (!content.is_empty()).then(|| json!({"role": "user", "content": content}))
}

fn image(data: &str, mime: &str) -> Value {
    json!({"type": "input_image", "detail": "auto", "image_url": format!("data:{mime};base64,{data}")})
}

/// The items of an assistant turn: its reasoning, text and calls in content order. The turn's configuration update
/// goes before them when the request has one and the turn was made by this model at a recorded level.
fn assistant(a: &AssistantMessage, index: usize, model: &Model, update: Option<&str>, out: &mut Vec<Value>) {
    let same_api = a.provider == model.provider && a.api == model.api;
    let different_model = same_api && a.model != model.id;
    let same_model = same_api && a.model == model.id;
    let mut items = Vec::new();
    let mut text_index = 0;
    for block in &a.content {
        match block {
            ContentBlock::Thinking(t) => {
                if let Some(item) = t
                    .thinking_signature
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                {
                    items.push(item);
                }
            }
            ContentBlock::Text(t) => {
                let (id, phase) = text_signature(t.text_signature.as_deref());
                let id = match id {
                    Some(id) if id.len() > 64 => format!("msg_{}", short_hash(&id)),
                    Some(id) => id,
                    None if text_index == 0 => format!("msg_pi_{index}"),
                    None => format!("msg_pi_{index}_{text_index}"),
                };
                text_index += 1;
                let mut item = json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": t.text, "annotations": []}],
                    "status": "completed",
                    "id": id,
                });
                if let Some(phase) = phase {
                    item["phase"] = json!(phase);
                }
                items.push(item);
            }
            ContentBlock::ToolCall(c) => {
                let mut parts = c.id.split('|');
                let call_id = parts.next().unwrap_or_default();
                // An id from another model is dropped with its item, and so is one that is not a `fc_` item id.
                let item_id = parts.next().filter(|i| i.starts_with("fc_") && !different_model);
                let mut call = json!({
                    "type": "function_call",
                    "call_id": call_id,
                    "name": c.name,
                    "arguments": c.arguments.to_string(),
                    "status": "completed",
                });
                if let Some(item_id) = item_id {
                    call["id"] = json!(item_id);
                }
                items.push(call);
            }
            _ => {}
        }
    }
    if items.is_empty() {
        return;
    }
    if update.is_some()
        && same_model
        && let Some(level) = a.extra.get(PROVIDER_LEVEL).and_then(Value::as_str)
    {
        out.push(configuration_update(level));
    }
    out.extend(items);
}

/// A `function_call_output` item. A result with images for a model that takes them is a list of text and image parts.
fn tool_output(r: &ToolResultMessage, images_ok: bool) -> Value {
    let call_id = r.tool_call_id.split('|').next().unwrap_or_default();
    let text = spidair_types::blocks_text(&r.content);
    let images: Vec<Value> = r
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Image(i) => Some(image(&i.data, &i.mime_type)),
            _ => None,
        })
        .collect();
    let has_text = !text.trim().is_empty();
    let output = if images.is_empty() || !images_ok {
        json!(match () {
            () if has_text => text,
            () if !images.is_empty() => "(see attached image)".to_owned(),
            () => "(no tool output)".to_owned(),
        })
    } else {
        let mut parts = Vec::new();
        if has_text {
            parts.push(json!({"type": "input_text", "text": text}));
        }
        parts.extend(images);
        Value::Array(parts)
    };
    json!({"type": "function_call_output", "call_id": call_id, "output": output})
}
