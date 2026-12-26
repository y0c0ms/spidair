//! The Gemini `generateContent` wire format, shared by every Gemini transport (API key, Code Assist, Vertex AI):
//! the request body and the streamed response chunks. Ported from Pi's `api/google-shared.js`.
//!
//! Transports add the envelope: Code Assist wraps the body as `{model, project, request: <body>}` and each chunk as
//! `{response: <chunk>}`; the others use both unchanged.

use serde_json::{Map, Value, json};
use spidair_types::{
    AssistantEvent, ConstrainedSampling, ContentBlock, Model, StopReason, StreamRequest, StrictMode, ThinkingLevel,
    ToolCall, ToolDef, ToolResultMessage, Usage,
};

use crate::convert::{Prepared, clamp_level, compat_bool, mapped_level, system_text, transform};
use crate::http::Cx;
use crate::strict::{make_strict_json_schema, resolve_strict};

/// Pi's `getGeminiMajorVersion`: the number after `gemini-` or `gemini-live-` anywhere in the id.
fn major_version(id: &str) -> Option<u32> {
    let id = id.to_lowercase();
    let at = id.find("gemini-")?;
    let rest = &id[at + "gemini-".len()..];
    let rest = rest.strip_prefix("live-").unwrap_or(rest);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Pi's `requiresToolCallId`: models that need explicit call ids in function calls and responses.
fn requires_tool_call_id(id: &str) -> bool {
    id.starts_with("claude-") || id.starts_with("gpt-oss-") || major_version(id).is_some_and(|v| v >= 3)
}

/// Pi's `usesGoogleThinkingLevel`: Gemini 3+ Pro/Flash, the `-latest` flash aliases and Gemma 4 take a discrete
/// `thinkingLevel`; the others a `thinkingBudget`.
fn uses_thinking_level(id: &str) -> bool {
    let id = id.to_lowercase();
    let v3 = id.match_indices("gemini-3").any(|(i, m)| {
        let rest = &id[i + m.len()..];
        let rest = rest
            .strip_prefix('.')
            .map_or(rest, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
        rest.starts_with("-pro") || rest.starts_with("-flash")
    });
    v3 || major_version(&id).is_some_and(|v| v >= 4)
        || id == "gemini-flash-latest"
        || id == "gemini-flash-lite-latest"
        || id.contains("gemma-4")
        || id.contains("gemma4")
}

fn is_base64(s: &str) -> bool {
    let body = s.trim_end_matches('=');
    s.len().is_multiple_of(4)
        && s.len() - body.len() <= 2
        && !body.is_empty()
        && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
}

/// A thought signature that Google accepts back (base64), else none.
fn signature(s: Option<&str>) -> Option<&str> {
    s.filter(|s| is_base64(s))
}

/// The thinking level name Google takes for `level`, as Pi's `resolveGoogleThinkingLevel` and `toGoogleThinkingLevel`.
fn level_name(model: &Model, level: ThinkingLevel) -> &'static str {
    let name = match mapped_level(model, level) {
        Some(Some(v)) => v.to_lowercase(),
        _ => level.as_str().to_owned(),
    };
    match name.as_str() {
        "minimal" => "MINIMAL",
        "low" => "LOW",
        "medium" => "MEDIUM",
        "xhigh" | "max" => "XHIGH",
        _ => "HIGH",
    }
}

/// Pi's `getGoogleBudget`: the token budget of a budget-style model (`-1`: dynamic).
fn budget(model_id: &str, level: ThinkingLevel) -> i64 {
    let table = if model_id.contains("2.5-pro") {
        [128, 2048, 8192, 32768]
    } else if model_id.contains("2.5-flash-lite") {
        [512, 2048, 8192, 24576]
    } else if model_id.contains("2.5-flash") {
        [128, 2048, 8192, 24576]
    } else {
        return -1;
    };
    match level {
        ThinkingLevel::Off | ThinkingLevel::Minimal => table[0],
        ThinkingLevel::Low => table[1],
        ThinkingLevel::Medium => table[2],
        _ => table[3],
    }
}

/// `generationConfig.thinkingConfig`, or none for a model without reasoning.
fn thinking_config(req: &StreamRequest) -> Option<Value> {
    let model = &req.model;
    if !model.reasoning {
        return None;
    }
    let by_level = uses_thinking_level(&model.id);
    let level = clamp_level(model, req.thinking);
    if req.thinking == ThinkingLevel::Off || level == ThinkingLevel::Off {
        // Disabled: budget 0, or the lowest level when a level model cannot be switched off (Pi's
        // `getDisabledGoogleThinkingConfig`).
        let floor = clamp_level(model, ThinkingLevel::Off);
        if !by_level || floor == ThinkingLevel::Off {
            return Some(json!({"thinkingBudget": 0}));
        }
        return Some(json!({"thinkingLevel": level_name(model, floor)}));
    }
    let mut cfg = json!({"includeThoughts": true});
    if by_level {
        cfg["thinkingLevel"] = json!(level_name(model, level));
    } else {
        cfg["thinkingBudget"] = json!(budget(&model.id, level));
    }
    Some(cfg)
}

/// Pi's `rewriteConstAsEnum`: Gemini ignores `const` in `parametersJsonSchema` but honours `enum`.
fn const_as_enum(schema: &mut Value, name_map: bool) {
    const NAME_MAPS: [&str; 6] = [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
        "dependencies",
    ];
    const SUBSCHEMAS: [&str; 15] = [
        "additionalProperties",
        "unevaluatedProperties",
        "propertyNames",
        "items",
        "prefixItems",
        "additionalItems",
        "unevaluatedItems",
        "contains",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "if",
        "then",
        "else",
    ];
    match schema {
        Value::Array(items) => items.iter_mut().for_each(|i| const_as_enum(i, false)),
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if name_map || SUBSCHEMAS.contains(&k.as_str()) || k == "contentSchema" {
                    const_as_enum(v, false);
                } else if NAME_MAPS.contains(&k.as_str()) {
                    const_as_enum(v, true);
                }
            }
            let plain = !name_map && !map.contains_key("enum");
            let konst = map.get("const").filter(|c| c.is_string() || c.is_number()).cloned();
            if let Some(c) = konst.filter(|_| plain) {
                map.remove("const");
                map.insert("enum".into(), json!([c]));
            }
        }
        _ => {}
    }
}

/// Whether the model enforces required parameters in validated tool calling (Pi's `supportsGoogleStrictToolSampling`).
fn supports_strict(model: &Model) -> bool {
    compat_bool(model, "supportsStrictMode").unwrap_or_else(|| major_version(&model.id).is_some_and(|v| v >= 3))
}

/// The function declaration of `tool` and whether it is strict.
fn declaration(tool: &ToolDef, supports: bool) -> spidair_types::Result<(Value, bool)> {
    let mut parameters = tool.parameters.clone();
    let mut strict = false;
    if let Some(ConstrainedSampling::JsonSchema { strict: mode }) = tool.constrained_sampling {
        let no_extra = |_: &str, _: &Value| false;
        let failed = |reason: &str| {
            spidair_types::Error::Config(format!(
                "Tool \"{}\" requires JSON-schema constrained sampling, but {reason}.",
                tool.name
            ))
        };
        strict = resolve_strict(&tool.parameters, mode == StrictMode::Require, supports, &no_extra)
            .map_err(|e| failed(&e))?;
        if strict {
            parameters = make_strict_json_schema(&tool.parameters, &no_extra).map_err(|e| failed(&e))?;
        }
    }
    const_as_enum(&mut parameters, false);
    let decl = json!({"name": tool.name, "description": tool.description, "parametersJsonSchema": parameters});
    Ok((decl, strict))
}

/// The `generateContent` request body: `contents`, `systemInstruction`, `tools`, `toolConfig` and `generationConfig`
/// (temperature, `maxOutputTokens`, `thinkingConfig`). No model, key or `stream` field: the transport adds its own.
///
/// Fails only when a tool requires strict JSON-schema sampling that cannot be had.
pub(crate) fn request_body(req: &StreamRequest, model: &Model) -> spidair_types::Result<Value> {
    let mut body = Map::new();
    body.insert("contents".into(), Value::Array(contents(req, model)));
    let system = system_text(req);
    if !system.is_empty() {
        body.insert("systemInstruction".into(), json!({"parts": [{"text": system}]}));
    }
    if !req.tools.is_empty() {
        let supports = supports_strict(model);
        let mut decls = Vec::new();
        let mut any_strict = false;
        for t in &req.tools {
            let (d, strict) = declaration(t, supports)?;
            decls.push(d);
            any_strict |= strict;
        }
        body.insert("tools".into(), json!([{"functionDeclarations": decls}]));
        if any_strict {
            body.insert(
                "toolConfig".into(),
                json!({"functionCallingConfig": {"mode": "VALIDATED"}}),
            );
        }
    }
    let mut gen_cfg = Map::new();
    if let Some(t) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(t));
    }
    if let Some(m) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".into(), json!(m));
    }
    if let Some(t) = thinking_config(req) {
        gen_cfg.insert("thinkingConfig".into(), t);
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".into(), Value::Object(gen_cfg));
    }
    Ok(Value::Object(body))
}

fn inline(mime: &str, data: &str) -> Value {
    json!({"inlineData": {"mimeType": mime, "data": data}})
}

/// Pi's `convertMessages`.
fn contents(req: &StreamRequest, model: &Model) -> Vec<Value> {
    let ids = requires_tool_call_id(&model.id);
    let normalize = move |id: &str| {
        if ids {
            crate::convert::safe_id(id).chars().take(64).collect()
        } else {
            id.to_owned()
        }
    };
    let mut out: Vec<Value> = Vec::new();
    for m in transform(req, &normalize) {
        match m {
            Prepared::User(blocks, _) => {
                let parts: Vec<Value> = blocks
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(json!({"text": t.text})),
                        ContentBlock::Image(i) => Some(inline(&i.mime_type, &i.data)),
                        _ => None,
                    })
                    .collect();
                if !parts.is_empty() {
                    out.push(json!({"role": "user", "parts": parts}));
                }
            }
            Prepared::Assistant(a) => {
                let parts = assistant_parts(&a, ids);
                if !parts.is_empty() {
                    out.push(json!({"role": "model", "parts": parts}));
                }
            }
            Prepared::ToolResult(r) => tool_result(&r, model, &mut out),
        }
    }
    out
}

/// A text or thinking part; an empty one that carries a signature is echoed back, since Gemini requires it.
fn text_part(text: &str, thought: bool, sig: Option<&str>) -> Option<Value> {
    let sig = signature(sig);
    if text.trim().is_empty() && sig.is_none() {
        return None;
    }
    let mut p = json!({"text": text});
    if thought {
        p["thought"] = json!(true);
    }
    if let Some(s) = sig {
        p["thoughtSignature"] = json!(s);
    }
    Some(p)
}

fn assistant_parts(a: &spidair_types::AssistantMessage, with_ids: bool) -> Vec<Value> {
    a.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => text_part(&t.text, false, t.text_signature.as_deref()),
            ContentBlock::Thinking(t) => text_part(&t.thinking, true, t.thinking_signature.as_deref()),
            ContentBlock::ToolCall(c) => Some(function_call(c, with_ids)),
            _ => None,
        })
        .collect()
}

fn function_call(c: &ToolCall, with_id: bool) -> Value {
    let mut call = json!({"name": c.name, "args": c.arguments});
    if with_id {
        call["id"] = json!(c.id);
    }
    let mut part = json!({"functionCall": call});
    if let Some(s) = signature(c.thought_signature.as_deref()) {
        part["thoughtSignature"] = json!(s);
    }
    part
}

fn tool_result(r: &ToolResultMessage, model: &Model, out: &mut Vec<Value>) {
    let text = spidair_types::blocks_text(&r.content);
    let images: Vec<Value> = if model.supports_images() {
        r.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Image(i) => Some(inline(&i.mime_type, &i.data)),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let value = match () {
        () if !text.trim().is_empty() => text,
        () if !images.is_empty() => "(see attached image)".to_owned(),
        () => String::new(),
    };
    // Gemini 3+ (and models without a Gemini version) nest images in the function response.
    let nested = major_version(&model.id).is_none_or(|v| v >= 3);
    let mut resp = json!({
        "name": r.tool_name,
        "response": if r.is_error { json!({"error": value}) } else { json!({"output": value}) },
    });
    if !images.is_empty() && nested {
        resp["parts"] = Value::Array(images.clone());
    }
    if requires_tool_call_id(&model.id) {
        resp["id"] = json!(r.tool_call_id);
    }
    let part = json!({"functionResponse": resp});
    // All function responses of a turn go in one user content, right after the calls. The images that cannot be nested in them
    // go in one turn behind it: a response that came after an image started a new turn, and Gemini refuses a turn that
    // answers fewer calls than were made.
    let images_at = out.last().filter(|last| is_image_turn(last)).map(|_| out.len() - 1);
    let answers_at = images_at.unwrap_or(out.len()).checked_sub(1);
    let answers = answers_at
        .and_then(|at| out.get_mut(at))
        .filter(|content| holds_answers(content));
    if let Some(parts) = answers.and_then(|content| content["parts"].as_array_mut()) {
        parts.push(part);
    } else {
        out.push(json!({"role": "user", "parts": [part]}));
    }
    if images.is_empty() || nested {
        return;
    }
    if let Some(parts) = images_at.and_then(|at| out[at]["parts"].as_array_mut()) {
        parts.extend(images);
        return;
    }
    let mut parts = vec![json!({"text": IMAGE_TURN})];
    parts.extend(images);
    out.push(json!({"role": "user", "parts": parts}));
}

/// The text the turn of tool images starts with.
const IMAGE_TURN: &str = "Tool result image:";

fn is_image_turn(content: &Value) -> bool {
    content["role"] == "user" && content["parts"][0]["text"] == IMAGE_TURN
}

/// Whether a content is the user turn of function responses.
fn holds_answers(content: &Value) -> bool {
    let parts = content["parts"].as_array();
    content["role"] == "user"
        && parts.is_some_and(|parts| parts.iter().any(|part| part.get("functionResponse").is_some()))
}

/// The block being streamed.
#[derive(Clone)]
enum Open {
    Text { index: usize, signature: Option<String> },
    Thinking { index: usize, signature: Option<String> },
}

/// Turns streamed `GenerateContentResponse` chunks into [`AssistantEvent`]s (Pi's `google-generative-ai.js` loop).
///
/// Feed each chunk (already unwrapped by the transport) to [`ChunkState::chunk`], then call [`ChunkState::finish`]
/// when the stream ends. Both return `Err(message)` to end the stream with an `Error` event.
#[derive(Clone, Default)]
pub(crate) struct ChunkState {
    open: Option<Open>,
    blocks: usize,
    chunks: usize,
    prompt_block: Option<String>,
    finish: Option<String>,
    has_tool_call: bool,
    ids: Vec<String>,
}

impl ChunkState {
    /// Handles one response chunk.
    pub(crate) fn chunk(&mut self, chunk: &Value, cx: &mut Cx) -> Result<(), String> {
        self.chunks += 1;
        if let Some(err) = chunk.get("error").filter(|e| e.is_object()) {
            return Err(err["message"].as_str().map_or_else(|| err.to_string(), str::to_owned));
        }
        if let Some(reason) = chunk["promptFeedback"]["blockReason"].as_str() {
            self.prompt_block
                .get_or_insert_with(|| prompt_block_message(&chunk["promptFeedback"], reason));
        }
        if let Some(id) = chunk["responseId"].as_str().filter(|i| !i.is_empty()) {
            let msg = cx.msg();
            if msg.response_id.is_none() {
                msg.response_id = Some(id.to_owned());
            }
        }
        let candidate = &chunk["candidates"][0];
        for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
            self.part(part, cx);
        }
        if let Some(raw) = candidate["finishReason"].as_str() {
            let detail = candidate["finishMessage"].as_str().unwrap_or_default();
            let (reason, error) = map_finish(raw, detail);
            cx.stop(raw, reason, error);
            self.finish = Some(raw.to_owned());
        }
        if chunk["usageMetadata"].is_object() {
            cx.usage(parse_usage(&chunk["usageMetadata"]));
        }
        Ok(())
    }

    /// The body ended: closes the open block and settles the stop reason. `Err` when the response was blocked,
    /// stopped abnormally or ended without a finish reason.
    pub(crate) fn finish(&mut self, cx: &mut Cx) -> Result<(), String> {
        self.close(cx);
        let Some(raw) = &self.finish else {
            if let Some(block) = self.prompt_block.take() {
                return Err(block);
            }
            let n = self.chunks;
            let s = if n == 1 { "" } else { "s" };
            return Err(format!(
                "Google stream ended without a finish reason after receiving {n} chunk{s}"
            ));
        };
        let raw = raw.clone();
        let m = cx.msg();
        if m.stop_reason == StopReason::Stop && self.has_tool_call {
            m.stop_reason = StopReason::ToolUse;
        }
        if m.stop_reason == StopReason::Error {
            return Err(m
                .error_message
                .clone()
                .unwrap_or_else(|| format!("Provider stopped with: {raw}")));
        }
        Ok(())
    }

    fn close(&mut self, cx: &mut Cx) {
        match self.open.take() {
            Some(Open::Text { index, signature }) => cx.emit(AssistantEvent::TextEnd {
                content_index: index,
                text_signature: signature,
            }),
            Some(Open::Thinking { index, signature }) => cx.emit(AssistantEvent::ThinkingEnd {
                content_index: index,
                thinking_signature: signature,
                redacted: None,
            }),
            None => {}
        }
    }

    fn part(&mut self, part: &Value, cx: &mut Cx) {
        let sig = part["thoughtSignature"].as_str().filter(|s| !s.is_empty());
        if let Some(text) = part["text"].as_str() {
            self.text(text, part["thought"].as_bool() == Some(true), sig, cx);
        }
        if let Some(call) = part.get("functionCall").filter(|c| c.is_object()) {
            self.close(cx);
            self.tool_call(call, sig, cx);
        }
    }

    /// Opens a block of the part's kind unless that block is open, and appends the text and signature.
    fn text(&mut self, text: &str, thinking: bool, sig: Option<&str>, cx: &mut Cx) {
        let same = matches!(
            (&self.open, thinking),
            (Some(Open::Thinking { .. }), true) | (Some(Open::Text { .. }), false)
        );
        if !same {
            self.open_block(thinking, cx);
        }
        let (index, slot) = match self.open.as_mut() {
            Some(Open::Text { index, signature } | Open::Thinking { index, signature }) => (*index, signature),
            None => return,
        };
        if let Some(s) = sig {
            *slot = Some(s.to_owned());
        }
        if text.is_empty() {
            return;
        }
        let delta = text.to_owned();
        cx.emit(if thinking {
            AssistantEvent::ThinkingDelta {
                content_index: index,
                delta,
            }
        } else {
            AssistantEvent::TextDelta {
                content_index: index,
                delta,
            }
        });
    }

    fn open_block(&mut self, thinking: bool, cx: &mut Cx) {
        self.close(cx);
        let index = self.blocks;
        self.blocks += 1;
        if thinking {
            cx.emit(AssistantEvent::ThinkingStart { content_index: index });
            self.open = Some(Open::Thinking { index, signature: None });
        } else {
            cx.emit(AssistantEvent::TextStart { content_index: index });
            self.open = Some(Open::Text { index, signature: None });
        }
    }

    fn tool_call(&mut self, call: &Value, sig: Option<&str>, cx: &mut Cx) {
        let name = call["name"].as_str().unwrap_or_default().to_owned();
        let id = match call["id"]
            .as_str()
            .filter(|i| !i.is_empty() && !self.ids.iter().any(|x| x == i))
        {
            Some(id) => id.to_owned(),
            None => spidair_types::ids::new_tool_call_id(&name),
        };
        self.ids.push(id.clone());
        let args = call
            .get("args")
            .filter(|a| a.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let index = self.blocks;
        self.blocks += 1;
        self.has_tool_call = true;
        cx.emit(AssistantEvent::ToolCallStart {
            content_index: index,
            id: id.clone(),
            name: name.clone(),
        });
        cx.emit(AssistantEvent::ToolCallDelta {
            content_index: index,
            delta: args.to_string(),
        });
        let mut tool_call = ToolCall::new(id, name, args);
        tool_call.thought_signature = sig.map(str::to_owned);
        cx.emit(AssistantEvent::ToolCallEnd {
            content_index: index,
            tool_call,
        });
    }
}

/// Pi's `formatGooglePromptBlockError`.
fn prompt_block_message(feedback: &Value, reason: &str) -> String {
    let mut details = vec![format!("Google prompt blocked: {reason}")];
    if let Some(m) = feedback["blockReasonMessage"].as_str().filter(|m| !m.is_empty()) {
        details.push(m.to_owned());
    }
    let ratings: Vec<String> = feedback["safetyRatings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let c = r["category"].as_str()?;
            Some(match r["probability"].as_str() {
                Some(p) => format!("{c} ({p})"),
                None => c.to_owned(),
            })
        })
        .collect();
    if !ratings.is_empty() {
        let s = if ratings.len() == 1 { "" } else { "s" };
        details.push(format!("Safety rating{s}: {}", ratings.join(", ")));
    }
    details.join(". ")
}

/// Pi's `mapStopReason`; the error text names blocked responses clearly.
fn map_finish(raw: &str, detail: &str) -> (StopReason, Option<String>) {
    match raw {
        "STOP" => (StopReason::Stop, None),
        "MAX_TOKENS" | "CONTINUATION" => (StopReason::Length, None),
        "SAFETY"
        | "RECITATION"
        | "PROHIBITED_CONTENT"
        | "BLOCKLIST"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION" => {
            let mut m = format!("Gemini blocked the response (finishReason {raw})");
            if !detail.is_empty() {
                m = format!("{m}: {detail}");
            }
            (StopReason::Error, Some(m))
        }
        other => {
            let mut m = format!("Provider stopped with: {other}");
            if !detail.is_empty() {
                m = format!("{m}: {detail}");
            }
            (StopReason::Error, Some(m))
        }
    }
}

/// Pi's usage mapping: cached tokens leave `input`, thought tokens join `output`.
fn parse_usage(u: &Value) -> Usage {
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let (cached, thoughts) = (n("cachedContentTokenCount"), n("thoughtsTokenCount"));
    Usage {
        input: n("promptTokenCount").saturating_sub(cached),
        output: n("candidatesTokenCount") + thoughts,
        cache_read: cached,
        reasoning: Some(thoughts),
        total_tokens: n("totalTokenCount"),
        ..Usage::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded;

    #[test]
    fn a_level_change_moves_only_the_thinking_budget() {
        // No cache-safe switch here: a level that reaches the wire is another thinking budget, and nothing else moves.
        let model = Model {
            id: "gemini-2.5-pro".into(),
            api: "google-generative-ai".into(),
            provider: "google".into(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            reasoning: true,
            context_window: 1_000_000,
            max_tokens: 65_536,
            ..Model::default()
        };
        let mut req = StreamRequest::new(model.clone());
        req.system_prompt = "be brief".into();
        req.thinking = ThinkingLevel::High;
        req.messages = recorded::thinking_history(&model);
        let mut previous = request_body(&req, &model).expect("a request body");
        req.messages.push(recorded::answer(&model, "six"));
        req.messages.push(recorded::changed_turn("then 4 + 4?"));
        req.thinking = ThinkingLevel::Low;
        let next = request_body(&req, &model).expect("a request body");
        let budget = "/generationConfig/thinkingConfig/thinkingBudget";
        assert_eq!(previous.pointer(budget), Some(&json!(32768)));
        assert_eq!(next.pointer(budget), Some(&json!(2048)));
        *previous.pointer_mut(budget).expect("a budget") = json!(2048);
        recorded::assert_bytes_before_new_message_identical(&previous, &next, "contents");
    }

    #[test]
    fn model_families() {
        assert_eq!(major_version("gemini-2.5-pro"), Some(2));
        assert_eq!(major_version("gemini-live-3-flash"), Some(3));
        assert_eq!(major_version("claude-sonnet"), None);
        assert!(requires_tool_call_id("claude-x") && requires_tool_call_id("gemini-3.1-pro-preview"));
        assert!(!requires_tool_call_id("gemini-2.5-flash"));
        for id in [
            "gemini-3-flash-preview",
            "gemini-3.1-pro-preview",
            "gemini-4-argon",
            "gemini-flash-latest",
            "gemma-4-27b",
        ] {
            assert!(uses_thinking_level(id), "{id}");
        }
        for id in ["gemini-2.5-flash", "gemini-3-ultra", "gemini-flash-lite"] {
            assert!(!uses_thinking_level(id), "{id}");
        }
        assert_eq!(budget("gemini-2.5-pro", ThinkingLevel::High), 32768);
        assert_eq!(budget("gemini-2.0-flash", ThinkingLevel::High), -1);
    }

    #[test]
    fn const_becomes_enum() {
        let mut s = json!({"type": "object", "properties": {"const": {"type": "string"}, "k": {"const": "a"}, "n": {"const": 2}, "b": {"const": true}}});
        const_as_enum(&mut s, false);
        assert_eq!(s["properties"]["k"], json!({"enum": ["a"]}));
        assert_eq!(s["properties"]["n"], json!({"enum": [2]}));
        assert_eq!(s["properties"]["b"], json!({"const": true}));
        assert_eq!(s["properties"]["const"], json!({"type": "string"}));
    }

    #[test]
    fn the_budget_of_a_budget_style_model_is_its_table_row_for_the_level() {
        use ThinkingLevel::{High, Low, Medium, Minimal, Off};
        for (id, expected) in [
            ("gemini-2.5-pro", [128, 128, 2048, 8192, 32768]),
            ("gemini-2.5-flash-lite", [512, 512, 2048, 8192, 24576]),
            ("gemini-2.5-flash", [128, 128, 2048, 8192, 24576]),
        ] {
            let got: Vec<i64> = [Off, Minimal, Low, Medium, High]
                .into_iter()
                .map(|l| budget(id, l))
                .collect();
            assert_eq!(got, expected, "{id}");
        }
        assert_eq!(budget("gemini-3-pro", High), -1, "a model without a table is dynamic");
        assert_eq!(budget("gemini-3-pro", Off), -1);
    }

    #[test]
    fn a_thinking_level_is_named_for_google_in_capitals() {
        let model = Model {
            id: "gemini-3-pro".into(),
            ..Model::default()
        };
        let names: Vec<&str> = [
            ThinkingLevel::Minimal,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Xhigh,
            ThinkingLevel::Max,
        ]
        .into_iter()
        .map(|l| level_name(&model, l))
        .collect();
        assert_eq!(names, ["MINIMAL", "LOW", "MEDIUM", "HIGH", "XHIGH", "XHIGH"]);
    }

    #[test]
    fn a_thought_signature_is_base64_with_at_most_two_padding_characters() {
        for ok in ["QUJD", "QUI=", "QQ==", "+/+/", "ab9+"] {
            assert!(is_base64(ok), "{ok}");
        }
        for bad in ["", "=", "QUJ", "Q===", "QU!D", "QUJD=", "QU JD"] {
            assert!(!is_base64(bad), "{bad}");
        }
    }

    #[test]
    fn strict_sampling_follows_the_model_version_unless_its_compat_says_otherwise() {
        let model = |id: &str, compat: Option<Value>| Model {
            id: id.into(),
            compat,
            ..Model::default()
        };
        assert!(
            !supports_strict(&model("gemini-2.5-pro", None)),
            "a version below 3 does not"
        );
        assert!(supports_strict(&model("gemini-3-pro", None)));
        assert!(!supports_strict(&model(
            "gemini-3-pro",
            Some(json!({"supportsStrictMode": false}))
        )));
        assert!(supports_strict(&model(
            "gemini-2.5-pro",
            Some(json!({"supportsStrictMode": true}))
        )));
    }

    #[test]
    fn a_const_becomes_a_single_value_enum_wherever_a_schema_can_sit() {
        let mut inside_items = json!({"anyOf": [{"const": "a"}]});
        const_as_enum(&mut inside_items, false);
        assert_eq!(
            inside_items,
            json!({"anyOf": [{"enum": ["a"]}]}),
            "an array of subschemas"
        );

        let mut numbers = json!({"const": 3});
        const_as_enum(&mut numbers, false);
        assert_eq!(numbers, json!({"enum": [3]}));

        let mut flags = json!({"const": true});
        const_as_enum(&mut flags, false);
        assert_eq!(flags, json!({"const": true}), "only a string or a number is rewritten");

        let mut named = json!({"properties": {"const": {"const": "x"}}});
        const_as_enum(&mut named, false);
        assert_eq!(
            named,
            json!({"properties": {"const": {"enum": ["x"]}}}),
            "a property named const is a name, the schema inside it is rewritten"
        );
    }
}
