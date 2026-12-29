//! OpenAI-compatible chat completions (`openai-completions`: `OpenAI`, llama-swap, Ollama, `OpenRouter`, omniroute,
//! ...), ported from Pi's `api/openai-completions.js`.
//!
//! Thinking formats ported: `openai` (`reasoning_effort`), `openrouter`, `deepseek`, `zai`, `qwen`,
//! `qwen-chat-template`, `chat-template` (compat `chatTemplateKwargs`, rendered like Pi's `buildChatTemplateValues`;
//! `thinking.budget` uses the default per-level budgets, custom `thinkingBudgets` from the model are still not
//! ported), `together`. Not ported: grammar (custom) tools, thinking token budget fields, routing preferences,
//! `OpenRouter`'s reported cost.

use reqwest::Client;
use serde_json::{Map, Value, json};
use spidair_types::{
    AssistantEvent, CancelToken, ConstrainedSampling, Error, Provider, StopReason, StreamRequest, StrictMode,
    ThinkingLevel, ToolCall, ToolDef, Usage,
};
use tokio::sync::mpsc;

use crate::Auth;
use crate::cache::Control;
use crate::convert::{
    MIN_ANSWER_TOKENS, clamp_level, compat_bool, compat_str, mapped_level, output_limit, parse_arguments, safe_id,
    short_hash, thinking_budget,
};
use crate::http::{Cx, Handler, HttpRequest};
use crate::sse::SseEvent;
use crate::strict::{make_strict_json_schema, resolve_strict};

mod messages;

use messages::{apply_cache_control, is_reasoning_detail, messages};
#[cfg(test)]
use messages::{assistant, reasoning_details};

/// Assistant fields that carry reasoning text.
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];
/// Bridge message for providers that reject a user message right after tool results.
const BRIDGE: &str = "I have processed the tool results.";

/// The chat completions provider.
pub(crate) struct OpenAi {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
    /// Long prompt cache retention (`prompt_cache_retention: 24h`, 1 h Anthropic breakpoints).
    pub(crate) long_cache: bool,
    /// Breakpoint cap and cache-bust check.
    pub(crate) cache: Control,
}

impl Provider for OpenAi {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let built = build(&req, &self.auth, self.long_cache, &self.cache);
        crate::http::start(&self.client, built, req.model, req.longest_wait, cancel)
    }
}

/// Pi's resolved `compat` settings: detected from provider and URL, overridden by `model.compat`.
#[expect(clippy::struct_excessive_bools, reason = "mirrors Pi's compat switches one to one")]
struct Compat {
    store: bool,
    developer_role: bool,
    reasoning_effort: bool,
    usage_in_streaming: bool,
    finish_reason: bool,
    max_tokens_field: String,
    tool_result_name: bool,
    assistant_after_tool_result: bool,
    non_null_assistant_content: bool,
    tools_with_tool_history: bool,
    thinking_as_text: bool,
    reasoning_content_on_assistant: bool,
    thinking_format: String,
    /// Pi's `compat.chatTemplateKwargs` (the `thinkingFormat: "chat-template"` template), when it is an object.
    chat_template_kwargs: Option<Value>,
    anthropic_cache: bool,
    strict_mode: bool,
    session_affinity: bool,
    affinity_format: String,
    /// `OpenCode`'s router keys its routing on `x-opencode-session` and rejects a request without it
    /// (`400 MissingSessionID`); pi-ai's `withOpenCodeSessionHeader` adds it for `opencode` and `opencode-go`.
    opencode_session: bool,
    long_cache: bool,
    prompt_cache_key: String,
}

fn compat(model: &spidair_types::Model) -> Compat {
    let (p, url) = (model.provider.as_str(), model.base_url.as_str());
    let is = |name: &str, host: &str| p == name || url.contains(host);
    let zai = is("zai", "api.z.ai") || p == "zai-coding-cn" || url.contains("open.bigmodel.cn");
    let together = is("together", "api.together.");
    let moonshot = p.starts_with("moonshotai") || url.contains("api.moonshot.");
    let openrouter = is("openrouter", "openrouter.ai");
    let opencode = is("opencode", "opencode.ai") || p == "opencode-go";
    let cf_ai = is("cloudflare-workers-ai", "api.cloudflare.com");
    let cf_gw = is("cloudflare-ai-gateway", "gateway.ai.cloudflare.com");
    let nvidia = is("nvidia", "integrate.api.nvidia.com");
    let ant_ling = is("ant-ling", "api.ant-ling.com");
    let deepseek = p == "deepseek" || url.to_lowercase().contains("deepseek.com");
    let grok = is("xai", "api.x.ai");
    let chutes = url.contains("chutes.ai");
    let non_standard = nvidia
        || is("cerebras", "cerebras.ai")
        || grok
        || together
        || chutes
        || deepseek
        || zai
        || moonshot
        || is("opencode", "opencode.ai")
        || cf_ai
        || cf_gw
        || ant_ling;
    let max_tokens = chutes || deepseek || moonshot || cf_gw || together || nvidia || ant_ling || zai;
    let format = match () {
        () if deepseek => "deepseek",
        () if zai => "zai",
        () if together => "together",
        () if ant_ling => "ant-ling",
        () if openrouter => "openrouter",
        () => "openai",
    };
    let b = |k: &str, d: bool| compat_bool(model, k).unwrap_or(d);
    let s = |k: &str, d: &str| compat_str(model, k).unwrap_or(d).to_owned();
    let anthropic_cache = openrouter && p == "openrouter" && model.id.starts_with("anthropic/");
    let tpl = model.compat.as_ref().and_then(|c| c.get("chatTemplateKwargs"));
    let tpl = tpl.filter(|v| v.is_object()).cloned();
    Compat {
        store: b("supportsStore", !non_standard),
        developer_role: b("supportsDeveloperRole", is("openai", "api.openai.com")),
        reasoning_effort: b(
            "supportsReasoningEffort",
            !(grok || zai || moonshot || together || cf_gw || nvidia || ant_ling),
        ),
        usage_in_streaming: b("supportsUsageInStreaming", true),
        finish_reason: b("supportsFinishReason", true),
        max_tokens_field: s(
            "maxTokensField",
            if max_tokens {
                "max_tokens"
            } else {
                "max_completion_tokens"
            },
        ),
        tool_result_name: b("requiresToolResultName", false),
        assistant_after_tool_result: b("requiresAssistantAfterToolResult", false),
        non_null_assistant_content: b("requiresNonNullAssistantContent", false),
        tools_with_tool_history: b("requiresToolsWithToolHistory", false),
        thinking_as_text: b("requiresThinkingAsText", false),
        reasoning_content_on_assistant: b("requiresReasoningContentOnAssistantMessages", deepseek),
        thinking_format: s("thinkingFormat", format),
        chat_template_kwargs: tpl,
        anthropic_cache: compat_str(model, "cacheControlFormat").map_or(anthropic_cache, |f| f == "anthropic"),
        strict_mode: b("supportsStrictMode", false),
        session_affinity: b("sendSessionAffinityHeaders", openrouter),
        affinity_format: s(
            "sessionAffinityFormat",
            if openrouter { "openrouter" } else { "openai" },
        ),
        opencode_session: opencode,
        long_cache: b(
            "supportsLongCacheRetention",
            !(together || cf_ai || cf_gw || nvidia || ant_ling),
        ),
        prompt_cache_key: s("promptCacheKeyMode", "auto"),
    }
}

/// Pi's `normalizeToolCallId`: `call|item` ids from the Responses API become one id of at most 40 characters.
fn normalize_id(id: &str, openai: bool) -> String {
    if let Some((call, item)) = id.split_once('|') {
        let (call, item) = (safe_id(call), safe_id(item));
        let combined = if item.is_empty() {
            call.clone()
        } else {
            format!("{call}_{item}")
        };
        if combined.len() <= 40 {
            return combined;
        }
        let hash: String = short_hash(id).chars().take(8).collect();
        let prefix: String = call.chars().take(40 - hash.len() - 1).collect();
        return format!("{prefix}_{hash}");
    }
    if openai {
        id.chars().take(40).collect()
    } else {
        id.to_owned()
    }
}

fn build(
    req: &StreamRequest,
    auth: &Auth,
    long: bool,
    cache: &Control,
) -> spidair_types::Result<(HttpRequest, Stream)> {
    let model = &req.model;
    let c = compat(model);
    let mut messages = messages(req, &c);
    let mut tools = tools(req, &c, &messages)?;
    if c.anthropic_cache {
        let cc = if long && c.long_cache {
            json!({"type": "ephemeral", "ttl": "1h"})
        } else {
            json!({"type": "ephemeral"})
        };
        apply_cache_control(&mut messages, tools.as_mut(), &cc);
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("stream".into(), json!(true));
    let key_ok = c.prompt_cache_key == "enabled"
        || (c.prompt_cache_key == "auto" && (model.base_url.contains("api.openai.com") || (long && c.long_cache)));
    if let Some(session) = req.session_id.as_deref().filter(|_| key_ok) {
        body.insert(
            "prompt_cache_key".into(),
            json!(session.chars().take(64).collect::<String>()),
        );
    }
    if long && c.long_cache {
        body.insert("prompt_cache_retention".into(), json!("24h"));
    }
    if c.usage_in_streaming {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if c.store {
        body.insert("store".into(), json!(false));
    }
    let max = output_limit(req, req.max_tokens.unwrap_or(model.max_tokens))?;
    body.insert(c.max_tokens_field.clone(), json!(max));
    if let Some(t) = req.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(tools) = tools {
        body.insert("tools".into(), tools);
    }
    reasoning(req, &c, &mut body);
    let mut body = Value::Object(body);
    let ticket = cache.apply(&mut body, req.session_id.as_deref(), model);
    let mut http = request(req, &c, auth, &body)?;
    http.cache = Some(ticket);
    Ok((http, Stream::new(model.id.clone(), c.finish_reason)))
}

fn request(req: &StreamRequest, c: &Compat, auth: &Auth, body: &Value) -> spidair_types::Result<HttpRequest> {
    let model = &req.model;
    // Honest identity: no SDK headers (we are not an OpenAI SDK client). Both values are compile-time constants, never a
    // timestamp, OS or session (a user-agent that changes busts the server-side prompt cache); model and request headers
    // may still replace them below.
    let mut headers: Vec<(&str, &str)> = vec![
        ("user-agent", concat!("spidair/", env!("CARGO_PKG_VERSION"))),
        ("accept-language", "en"),
    ];
    headers.extend(model.headers.iter().flatten().map(|(k, v)| (k.as_str(), v.as_str())));
    if let Some(session) = req.session_id.as_deref().filter(|_| c.session_affinity) {
        if c.affinity_format == "openrouter" {
            headers.push(("x-session-id", session));
        } else {
            if c.affinity_format == "openai" {
                headers.push(("session_id", session));
            }
            headers.extend([("x-client-request-id", session), ("x-session-affinity", session)]);
        }
    }
    if c.opencode_session {
        headers.extend(crate::opencode_headers(model, req));
    }
    headers.extend(req.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let bearer = format!("Bearer {}", auth.parts().0);
    let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
    HttpRequest::new(url, headers, Some(("authorization", &bearer)), body)
}

/// Pi's `resolveJsonSchemaStrictSampling` (constrained-sampling.js:198) and `getJsonSchemaToolParameters` for one
/// `OpenAI` tool, `supports` being `compat.supportsStrictMode`. Returns the parameters to send and whether the tool is
/// strict. No extra keyword check: Pi passes none for `OpenAI`. A tool without constrained sampling is non-strict.
pub(crate) fn strict_parameters(tool: &ToolDef, supports: bool) -> spidair_types::Result<(Value, bool)> {
    let Some(ConstrainedSampling::JsonSchema { strict }) = tool.constrained_sampling else {
        return Ok((tool.parameters.clone(), false));
    };
    let no_extra = |_: &str, _: &Value| false;
    let failed = |reason: &str| {
        Error::Config(format!(
            "Tool \"{}\" requires JSON-schema constrained sampling, but {reason}.",
            tool.name
        ))
    };
    match resolve_strict(&tool.parameters, strict == StrictMode::Require, supports, &no_extra) {
        Ok(true) => {
            let schema = make_strict_json_schema(&tool.parameters, &no_extra).map_err(|e| failed(&e))?;
            Ok((schema, true))
        }
        Ok(false) => Ok((tool.parameters.clone(), false)),
        Err(reason) => Err(failed(&reason)),
    }
}

/// Pi's `convertTools` (openai-completions.js:1155-1170) with `compat.supportsStrictMode` = `c.strict_mode`.
fn tools(req: &StreamRequest, c: &Compat, messages: &[Value]) -> spidair_types::Result<Option<Value>> {
    if req.tools.is_empty() {
        let history = messages
            .iter()
            .any(|m| m["role"] == "tool" || m.get("tool_calls").is_some());
        return Ok((c.tools_with_tool_history && history).then(|| json!([])));
    }
    let mut out = Vec::with_capacity(req.tools.len());
    for t in &req.tools {
        let (parameters, strict) = strict_parameters(t, c.strict_mode)?;
        let mut function = json!({"name": t.name, "description": t.description, "parameters": parameters});
        // Pi: `...(compat.supportsStrictMode !== false && { strict: strict ?? false })`. Only sent when supported.
        if c.strict_mode {
            function["strict"] = json!(strict);
        }
        out.push(json!({"type": "function", "function": function}));
    }
    Ok(Some(Value::Array(out)))
}

/// Pi's `model.thinkingLevelMap?.[level] ?? level`.
fn level_value(req: &StreamRequest, level: ThinkingLevel) -> String {
    match mapped_level(&req.model, level) {
        Some(Some(v)) => v.to_owned(),
        _ => level.as_str().to_owned(),
    }
}

/// Pi's `buildChatTemplateValues` and `resolveChatTemplateKwargValue`: the `chatTemplateKwargs` template of a
/// `chat-template` model rendered for `level` (`None` = thinking off). A key whose value Pi leaves `undefined` is
/// dropped, and an empty result is not sent at all (Pi then omits `chat_template_kwargs`).
fn chat_template_kwargs(
    model: &spidair_types::Model,
    level: Option<ThinkingLevel>,
    ceiling: Option<u64>,
    template: &Value,
) -> Option<Value> {
    // Pi's `resolveClampedThinkingBudget`: the default budget of the level, capped so `MIN_ANSWER_TOKENS` stay for
    // the answer (custom `thinkingBudgets` are not ported, the model catalog's are always absent here).
    let budget = level.and_then(|l| {
        let room = ceiling.unwrap_or(model.max_tokens).saturating_sub(MIN_ANSWER_TOKENS);
        Some(thinking_budget(l).min(room)).filter(|b| *b > 0)
    });
    let resolve = |value: &Value| -> Option<Value> {
        let Some(o) = value.as_object() else {
            return Some(value.clone());
        };
        if level.is_none() && o.get("omitWhenOff").and_then(Value::as_bool).unwrap_or(false) {
            return None;
        }
        match o.get("$var").and_then(Value::as_str) {
            Some("thinking.enabled") => Some(json!(level.is_some())),
            Some("thinking.budget") => budget.map(|b| json!(b)),
            // `model.thinkingLevelMap?.[level] ?? level`; a null entry drops the key, `off` uses the `off` entry.
            _ => match mapped_level(model, level.unwrap_or(ThinkingLevel::Off)) {
                Some(Some(v)) => Some(json!(v)),
                Some(None) => None,
                None => level.map(|l| json!(l.as_str())),
            },
        }
    };
    let out: Map<String, Value> = template
        .as_object()?
        .iter()
        .filter_map(|(k, v)| Some((k.clone(), resolve(v)?)))
        .collect();
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Sets the reasoning parameters of `c.thinking_format`.
fn reasoning(req: &StreamRequest, c: &Compat, body: &mut Map<String, Value>) {
    let model = &req.model;
    if !model.reasoning {
        return;
    }
    let level = Some(clamp_level(model, req.thinking)).filter(|l| *l != ThinkingLevel::Off);
    let on = level.is_some();
    let off = mapped_level(model, ThinkingLevel::Off);
    let effort = level.filter(|_| c.reasoning_effort).map(|l| level_value(req, l));
    // The max-tokens value this request sends, Pi's ceiling for `thinking.budget`.
    let ceiling = body.get(&c.max_tokens_field).and_then(Value::as_u64);
    let mut set = |k: &str, v: Value| {
        body.insert(k.to_owned(), v);
    };
    match c.thinking_format.as_str() {
        "zai" => {
            set(
                "thinking",
                if on {
                    json!({"type": "enabled", "clear_thinking": false})
                } else {
                    json!({"type": "disabled"})
                },
            );
            if let Some(l) = level.filter(|l| c.reasoning_effort && mapped_level(model, *l) != Some(None)) {
                set("reasoning_effort", json!(level_value(req, l)));
            }
        }
        "qwen" => {
            set("enable_thinking", json!(on));
            if let Some(e) = effort {
                set("reasoning_effort", json!(e));
            }
        }
        "qwen-chat-template" => set(
            "chat_template_kwargs",
            json!({"enable_thinking": on, "preserve_thinking": true}),
        ),
        "chat-template" => {
            if let Some(kwargs) = c
                .chat_template_kwargs
                .as_ref()
                .and_then(|t| chat_template_kwargs(model, level, ceiling, t))
            {
                set("chat_template_kwargs", kwargs);
            }
        }
        "deepseek" | "together" => {
            if c.thinking_format == "together" {
                set("reasoning", json!({"enabled": on}));
            } else if on {
                set("thinking", json!({"type": "enabled"}));
            } else if off != Some(None) {
                set("thinking", json!({"type": "disabled"}));
            }
            if let Some(e) = effort {
                set("reasoning_effort", json!(e));
            }
        }
        "openrouter" => match level {
            Some(l) => set("reasoning", json!({"effort": level_value(req, l)})),
            None if off != Some(None) => set("reasoning", json!({"effort": off.flatten().unwrap_or("none")})),
            None => {}
        },
        _ => match (effort, off) {
            (Some(e), _) => set("reasoning_effort", json!(e)),
            (None, Some(Some(v))) if !on && c.reasoning_effort => set("reasoning_effort", json!(v)),
            _ => {}
        },
    }
}

/// An open block, by content index.
#[derive(Clone)]
enum Block {
    Text,
    /// Thinking, with the field the reasoning came in.
    Thinking(String),
    Tool(Tool),
}

#[derive(Clone)]
struct Tool {
    stream_index: Option<u64>,
    id: String,
    name: String,
    args: String,
}

/// Turns chat completion chunks into assistant events.
#[derive(Clone)]
pub(crate) struct Stream {
    model_id: String,
    needs_finish_reason: bool,
    blocks: Vec<Block>,
    text: Option<usize>,
    thinking: Option<usize>,
    details: Option<Vec<Value>>,
    has_finish: bool,
}

impl Stream {
    pub(crate) fn new(model_id: String, needs_finish_reason: bool) -> Self {
        Self {
            model_id,
            needs_finish_reason,
            blocks: Vec::new(),
            text: None,
            thinking: None,
            details: None,
            has_finish: false,
        }
    }

    fn chunk(&mut self, chunk: &Value, cx: &mut Cx) -> Result<(), String> {
        if let Some(err) = chunk.get("error").filter(|e| !e.is_null()) {
            return Err(err["message"].as_str().map_or_else(|| err.to_string(), str::to_owned));
        }
        let msg = cx.msg();
        if msg.response_id.is_none() {
            msg.response_id = chunk["id"].as_str().map(str::to_owned);
        }
        if let Some(m) = chunk["model"].as_str().filter(|m| !m.is_empty() && *m != self.model_id) {
            msg.response_model.get_or_insert_with(|| m.to_owned());
        }
        let choice = &chunk["choices"][0];
        if let Some(u) = [&chunk["usage"], &choice["usage"]].into_iter().find(|u| u.is_object()) {
            cx.usage(parse_usage(u));
        }
        if let Some(raw) = choice["finish_reason"].as_str() {
            let (reason, error) = match raw {
                "stop" | "end" => (StopReason::Stop, None),
                "length" => (StopReason::Length, None),
                "function_call" | "tool_calls" => (StopReason::ToolUse, None),
                other => (StopReason::Error, Some(format!("Provider finish_reason: {other}"))),
            };
            cx.stop(raw, reason, error);
            self.has_finish = true;
        }
        let delta = &choice["delta"];
        if delta.is_object() {
            self.reasoning_delta(delta, cx);
            if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                let content_index = self.text_block(cx);
                cx.emit(AssistantEvent::TextDelta {
                    content_index,
                    delta: text.to_owned(),
                });
            }
            for call in delta["tool_calls"].as_array().into_iter().flatten() {
                self.tool_delta(call, cx);
            }
        }
        Ok(())
    }

    fn text_block(&mut self, cx: &mut Cx) -> usize {
        *self.text.get_or_insert_with(|| {
            self.blocks.push(Block::Text);
            let content_index = self.blocks.len() - 1;
            cx.emit(AssistantEvent::TextStart { content_index });
            content_index
        })
    }

    fn thinking_block(&mut self, field: &str, cx: &mut Cx) -> usize {
        *self.thinking.get_or_insert_with(|| {
            self.blocks.push(Block::Thinking(field.to_owned()));
            let content_index = self.blocks.len() - 1;
            cx.emit(AssistantEvent::ThinkingStart { content_index });
            content_index
        })
    }

    fn reasoning_delta(&mut self, delta: &Value, cx: &mut Cx) {
        let found = REASONING_FIELDS
            .iter()
            .find_map(|f| delta[*f].as_str().filter(|s| !s.is_empty()).map(|s| (*f, s)));
        if let Some((field, text)) = found {
            let content_index = self.thinking_block(field, cx);
            cx.emit(AssistantEvent::ThinkingDelta {
                content_index,
                delta: text.to_owned(),
            });
        }
        for d in delta["reasoning_details"].as_array().into_iter().flatten() {
            if is_reasoning_detail(d) {
                self.thinking_block("", cx);
                append_detail(self.details.get_or_insert_with(Vec::new), d);
            }
        }
    }

    fn tool_delta(&mut self, call: &Value, cx: &mut Cx) {
        let stream_index = call["index"].as_u64();
        let id = call["id"].as_str().filter(|s| !s.is_empty());
        let name = call["function"]["name"].as_str().filter(|s| !s.is_empty());
        // A delta with an id is that call: a server that numbers every call 0 still sends each one its own. A delta
        // without one continues the latest call with its index (the block of the id-less first delta takes the id).
        let found = self.blocks.iter().rposition(|b| match b {
            Block::Tool(t) => match id {
                Some(id) => t.id == id || (t.id.is_empty() && stream_index.is_some() && t.stream_index == stream_index),
                None => stream_index.is_some() && t.stream_index == stream_index,
            },
            _ => false,
        });
        let content_index = found.unwrap_or_else(|| {
            self.blocks.push(Block::Tool(Tool {
                stream_index,
                id: id.unwrap_or_default().to_owned(),
                name: name.unwrap_or_default().to_owned(),
                args: String::new(),
            }));
            let content_index = self.blocks.len() - 1;
            cx.emit(AssistantEvent::ToolCallStart {
                content_index,
                id: id.unwrap_or_default().to_owned(),
                name: name.unwrap_or_default().to_owned(),
            });
            content_index
        });
        let Some(Block::Tool(t)) = self.blocks.get_mut(content_index) else {
            return;
        };
        t.stream_index = t.stream_index.or(stream_index);
        if t.id.is_empty() {
            id.unwrap_or_default().clone_into(&mut t.id);
        }
        if t.name.is_empty() {
            name.unwrap_or_default().clone_into(&mut t.name);
        }
        let args = call["function"]["arguments"].as_str().unwrap_or_default();
        t.args.push_str(args);
        cx.emit(AssistantEvent::ToolCallDelta {
            content_index,
            delta: args.to_owned(),
        });
    }
}

/// Merges consecutive text and summary deltas of `OpenRouter` reasoning details.
fn append_detail(details: &mut Vec<Value>, d: &Value) {
    let kind = d["type"].as_str();
    let field = match kind {
        Some("reasoning.text") => "text",
        Some("reasoning.summary") => "summary",
        _ => "",
    };
    if let Some(last) = details
        .last_mut()
        .filter(|l| !field.is_empty() && l["type"].as_str() == kind)
    {
        let joined = format!(
            "{}{}",
            last[field].as_str().unwrap_or_default(),
            d[field].as_str().unwrap_or_default()
        );
        last[field] = json!(joined);
        for key in ["id", "format", "index", "signature"] {
            if last[key].is_null() && !d[key].is_null() {
                last[key] = d[key].clone();
            }
        }
    } else {
        details.push(d.clone());
    }
}

/// Pi's `parseChunkUsage`: cached tokens are reads, counted out of `prompt_tokens`.
fn parse_usage(u: &Value) -> Usage {
    let n = |v: &Value| v.as_u64();
    let prompt = n(&u["prompt_tokens"]).unwrap_or(0);
    let read = n(&u["prompt_tokens_details"]["cached_tokens"])
        .or_else(|| n(&u["prompt_cache_hit_tokens"]))
        .or_else(|| n(&u["cached_tokens"]))
        .unwrap_or(0);
    let write = n(&u["prompt_tokens_details"]["cache_write_tokens"]).unwrap_or(0);
    let input = prompt.saturating_sub(read + write);
    let output = n(&u["completion_tokens"]).unwrap_or(0);
    let reasoning = n(&u["completion_tokens_details"]["reasoning_tokens"])
        .filter(|r| *r > 0)
        .or_else(|| n(&u["reasoning_tokens"]))
        .unwrap_or(0);
    Usage {
        input,
        output,
        cache_read: read,
        cache_write: write,
        reasoning: Some(reasoning),
        total_tokens: input + output + read + write,
        ..Usage::default()
    }
}

impl Handler for Stream {
    fn on_event(&mut self, ev: SseEvent, cx: &mut Cx) -> Result<(), String> {
        let data = ev.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let chunk: Value =
            serde_json::from_str(data).map_err(|e| format!("Could not parse chunk: {e}; data={data}"))?;
        self.chunk(&chunk, cx)
    }

    fn finish(&mut self, cx: &mut Cx) -> Result<(), String> {
        let details = self.details.take().map(|d| Value::Array(d).to_string());
        for (content_index, block) in std::mem::take(&mut self.blocks).into_iter().enumerate() {
            cx.emit(match block {
                Block::Text => AssistantEvent::TextEnd {
                    content_index,
                    text_signature: None,
                },
                Block::Thinking(field) => AssistantEvent::ThinkingEnd {
                    content_index,
                    thinking_signature: details.clone().or(Some(field)),
                    redacted: None,
                },
                Block::Tool(t) => {
                    let (arguments, error) = parse_arguments(&t.args);
                    let id = id_or_new(t.id, &t.name);
                    let mut tool_call = ToolCall::new(id, t.name, arguments);
                    tool_call.arguments_error = error;
                    AssistantEvent::ToolCallEnd {
                        content_index,
                        tool_call,
                    }
                }
            });
        }
        let msg = cx.msg();
        if !self.has_finish && !self.needs_finish_reason {
            let tools = msg.tool_calls().next().is_some();
            msg.stop_reason = if tools { StopReason::ToolUse } else { StopReason::Stop };
        }
        if msg.stop_reason == StopReason::Error {
            let error = msg.error_message.clone();
            return Err(error.unwrap_or_else(|| "Provider returned an error stop reason".to_owned()));
        }
        if (self.needs_finish_reason && !self.has_finish) || msg.stop_reason == StopReason::Pending {
            return Err("Stream ended without finish_reason".to_owned());
        }
        Ok(())
    }
}

/// The id of a streamed call. A server that sends none: the call gets one, or every such call and its result are one.
fn id_or_new(id: String, name: &str) -> String {
    if id.is_empty() {
        spidair_types::ids::new_tool_call_id(name)
    } else {
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded;
    use spidair_types::{AssistantMessage, ContentBlock, ToolResultMessage};
    use spidair_types::{InputModality, Model, Secret, ThinkingContent, ToolDef, UserMessage};

    fn model() -> Model {
        Model {
            id: "qwen".into(),
            api: "openai-completions".into(),
            provider: "llama-swap".into(),
            base_url: "http://localhost:8080/v1".into(),
            reasoning: true,
            context_window: 128_000,
            max_tokens: 16_384,
            ..Model::default()
        }
    }

    #[test]
    fn a_level_change_moves_only_reasoning_effort() {
        // No cache-safe switch here: a level that reaches the wire is another `reasoning_effort`, and nothing else moves.
        let model = model();
        let mut req = StreamRequest::new(model.clone());
        req.system_prompt = "be brief".into();
        req.thinking = ThinkingLevel::High;
        req.messages = recorded::thinking_history(&model);
        let (mut previous, _) = body(&req);
        req.messages.push(recorded::answer(&model, "six"));
        req.messages.push(recorded::changed_turn("then 4 + 4?"));
        req.thinking = ThinkingLevel::Low;
        let (next, _) = body(&req);
        assert_eq!(previous["reasoning_effort"], "high");
        assert_eq!(next["reasoning_effort"], "low");
        previous["reasoning_effort"] = json!("low");
        recorded::assert_bytes_before_new_message_identical(&previous, &next, "messages");
    }

    fn body(req: &StreamRequest) -> (Value, HttpRequest) {
        let (http, _) = build(req, &Auth::ApiKey(Secret("k".into())), false, &Control::default()).unwrap();
        (serde_json::from_slice(&http.body).unwrap(), http)
    }

    /// The tool changes of a resumed session are for the Anthropic provider only: an OpenAI-compatible request declares its
    /// tools as before, whether or not the request carries them.
    #[test]
    fn the_resumed_tool_loads_do_not_change_an_openai_body() {
        let mut req = tools_req(None, None);
        req.session_id = Some("s".into());
        let plain = body(&req).0;
        req.tool_loads = Some(spidair_types::ToolLoads {
            session: "s".into(),
            first: Vec::new(),
            loads: vec![spidair_types::ToolLoad {
                anchor: None,
                names: vec!["find".into()],
            }],
            generation: 0,
            part_of: Vec::new(),
        });
        assert_eq!(body(&req).0, plain, "the body is the same with the loads");
    }

    /// pi-ai's `withOpenCodeSessionHeader`: the `OpenCode` router rejects a request without its session header
    /// (`400 MissingSessionID`), and the header must not go to any other provider.
    #[test]
    fn opencode_requests_carry_the_session_header() {
        for provider in ["opencode", "opencode-go"] {
            let mut req = StreamRequest::new(Model {
                provider: provider.into(),
                base_url: "https://opencode.ai/zen/go/v1".into(),
                ..model()
            });
            req.session_id = Some("sess-1".into());
            let (_, http) = body(&req);
            assert_eq!(
                http.headers["x-opencode-session"], "sess-1",
                "{provider} sends the header"
            );
        }
        // No session id: nothing is invented (the provider's own error names the missing header).
        let mut req = StreamRequest::new(Model {
            provider: "opencode-go".into(),
            base_url: "https://opencode.ai/zen/go/v1".into(),
            ..model()
        });
        req.session_id = None;
        let (_, http) = body(&req);
        assert!(!http.headers.contains_key("x-opencode-session"));
        // Another provider does not get it, even with a session.
        let mut req = StreamRequest::new(model());
        req.session_id = Some("s1".into());
        let (_, http) = body(&req);
        assert!(!http.headers.contains_key("x-opencode-session"));
    }

    /// A request is identifiable without impersonating another client: an honest product `user-agent` and a fix
    /// `accept-language`, but no fabricated SDK headers.
    #[test]
    fn requests_carry_the_honest_user_agent() {
        let req = StreamRequest::new(model());
        let (_, http) = body(&req);
        assert_eq!(
            http.headers["user-agent"],
            concat!("spidair/", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(http.headers["accept-language"], "en");
    }

    /// The values are stable across requests (and processes): a changing user-agent busts the server-side prompt cache.
    #[test]
    fn user_agent_is_stable_across_requests() {
        let mut req = StreamRequest::new(model());
        let (_, first) = body(&req);
        req.messages = vec![UserMessage::new("hi").into()];
        req.session_id = Some("s1".into());
        req.thinking = ThinkingLevel::High;
        let (_, second) = body(&req);
        for name in ["user-agent", "accept-language"] {
            assert_eq!(first.headers[name], second.headers[name], "{name} is stable");
        }
    }

    /// `model.headers` may replace either default, and the replacement must not duplicate the header.
    #[test]
    fn model_headers_replace_the_default_user_agent() {
        let mut model = model();
        model.headers = Some(
            [
                ("user-agent".to_owned(), "my-gateway/2".to_owned()),
                ("accept-language".to_owned(), "de".to_owned()),
            ]
            .into_iter()
            .collect(),
        );
        let (_, http) = body(&StreamRequest::new(model));
        for (name, value) in [("user-agent", "my-gateway/2"), ("accept-language", "de")] {
            assert_eq!(http.headers[name], value, "{name} is replaced");
            assert_eq!(http.headers.get_all(name).iter().count(), 1, "{name} appears once");
        }
    }

    /// `req.headers` wins over both the default and the model's value.
    #[test]
    fn request_headers_replace_the_default_user_agent() {
        let mut model = model();
        model.headers = Some(
            [("user-agent".to_owned(), "my-gateway/2".to_owned())]
                .into_iter()
                .collect(),
        );
        let mut req = StreamRequest::new(model);
        req.headers.insert("user-agent".into(), "per-request/3".into());
        req.headers.insert("accept-language".into(), "fr".into());
        let (_, http) = body(&req);
        for (name, value) in [("user-agent", "per-request/3"), ("accept-language", "fr")] {
            assert_eq!(http.headers[name], value, "{name} is replaced");
            assert_eq!(http.headers.get_all(name).iter().count(), 1, "{name} appears once");
        }
    }

    /// We are a Rust harness, not an `OpenAI` SDK client: no Stainless, fetch-metadata or connection header is invented.
    #[test]
    fn requests_carry_no_fabricated_client_headers() {
        let mut req = StreamRequest::new(model());
        req.session_id = Some("s1".into());
        let (_, http) = body(&req);
        for name in http.headers.keys() {
            assert!(!name.as_str().starts_with("x-stainless-"), "unexpected {name}");
        }
        for name in ["sec-fetch-mode", "sec-fetch-site", "sec-fetch-dest", "connection"] {
            assert!(!http.headers.contains_key(name), "unexpected {name}");
        }
    }

    #[test]
    fn request_shape() {
        let mut req = StreamRequest::new(model());
        req.system_prompt = "sys".into();
        req.session_id = Some("s1".into());
        req.thinking = ThinkingLevel::High;
        req.tools = vec![ToolDef {
            name: "bash".into(),
            description: "Run".into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }];
        req.messages = vec![UserMessage::new("hi").into()];
        let (v, http) = body(&req);
        assert_eq!(http.url, "http://localhost:8080/v1/chat/completions");
        assert_eq!(http.headers["authorization"], "Bearer k");
        assert_eq!(v["messages"][0], json!({"role": "system", "content": "sys"}));
        assert_eq!(
            v["messages"][1],
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})
        );
        assert_eq!(v["max_completion_tokens"], 16_384);
        assert_eq!(v["reasoning_effort"], "high");
        assert_eq!(v["store"], false);
        assert_eq!(v["stream_options"]["include_usage"], true);
        assert_eq!(v["tools"][0]["function"]["name"], "bash");
        assert!(v["tools"][0]["function"].get("strict").is_none());
        assert!(v.get("prompt_cache_key").is_none());
    }

    fn strict_tool(name: &str, parameters: Value, mode: Option<StrictMode>) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: "d".into(),
            parameters,
            constrained_sampling: mode.map(|strict| ConstrainedSampling::JsonSchema { strict }),
        }
    }

    /// The four Pi `constrainedSampling: prefer` tools, with their input schemas (`tests/fixtures/strict`).
    fn prefer_tools() -> Vec<(&'static str, Value, Value)> {
        vec![
            (
                "read",
                json!(include_str!("../tests/fixtures/strict/read.input.json")),
                json!(include_str!("../tests/fixtures/strict/read.strict.json")),
            ),
            (
                "bash",
                json!(include_str!("../tests/fixtures/strict/bash.input.json")),
                Value::Null,
            ),
            (
                "edit",
                json!(include_str!("../tests/fixtures/strict/edit.input.json")),
                json!(include_str!("../tests/fixtures/strict/edit.strict.json")),
            ),
            (
                "write",
                json!(include_str!("../tests/fixtures/strict/write.input.json")),
                json!(include_str!("../tests/fixtures/strict/write.strict.json")),
            ),
        ]
    }

    /// `required` order is Pi's insertion order, which the workspace's `serde_json::Map` (a `BTreeMap`) does not keep,
    /// so golden comparisons treat `required` as a set (as strict.rs's golden test does).
    fn sort_required(v: &Value) -> Value {
        match v {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, child)| {
                        let child = match (k.as_str(), child) {
                            ("required", Value::Array(items)) => {
                                let mut items = items.clone();
                                items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                                Value::Array(items)
                            }
                            _ => sort_required(child),
                        };
                        (k.clone(), child)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(sort_required).collect()),
            other => other.clone(),
        }
    }

    fn parse_fixture(text: &Value) -> Value {
        serde_json::from_str(text.as_str().unwrap()).unwrap()
    }

    fn find_params() -> Value {
        json!({"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]})
    }

    fn tools_req(compat: Option<Value>, mode: Option<StrictMode>) -> StreamRequest {
        let mut req = StreamRequest::new(model());
        req.model.compat = compat;
        req.messages = vec![UserMessage::new("hi").into()];
        req.tools = prefer_tools()
            .into_iter()
            .map(|(name, input, _)| strict_tool(name, parse_input(&input), mode))
            .collect();
        req.tools.push(strict_tool("find", find_params(), None));
        req
    }

    fn parse_input(v: &Value) -> Value {
        v.as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| v.clone())
    }

    #[test]
    fn prefer_tools_are_strict_when_compat_supports_strict() {
        // Pi openai-completions.js:1159: resolveJsonSchemaStrictSampling(tool, supportsStrictMode !== false).
        let req = tools_req(Some(json!({"supportsStrictMode": true})), Some(StrictMode::Prefer));
        let (v, _) = body(&req);
        for (i, (name, input, strict_fixture)) in prefer_tools().into_iter().enumerate() {
            let f = &v["tools"][i]["function"];
            assert_eq!(f["name"], name);
            assert_eq!(f["strict"], true, "{name}");
            let expected = make_strict_json_schema(&parse_input(&input), &|_, _| false).unwrap();
            assert_eq!(f["parameters"], expected, "{name}");
            if !strict_fixture.is_null() {
                assert_eq!(
                    sort_required(&f["parameters"]),
                    sort_required(&parse_fixture(&strict_fixture)),
                    "{name} golden"
                );
            }
        }
        // A tool without constrained sampling: `strict: false` (Pi `strict ?? false`), original schema.
        assert_eq!(v["tools"][4]["function"]["strict"], false);
        assert_eq!(v["tools"][4]["function"]["parameters"], find_params());
    }

    #[test]
    fn strict_field_absent_when_compat_does_not_support_strict() {
        // Pi's detectCompat default `supportsStrictMode: false` (openai-completions.js:1311): no `strict` field at all,
        // prefer tools keep their original schema.
        for compat in [None, Some(json!({"supportsStrictMode": false}))] {
            let req = tools_req(compat, Some(StrictMode::Prefer));
            let (v, _) = body(&req);
            for (i, (_, input, _)) in prefer_tools().into_iter().enumerate() {
                let f = &v["tools"][i]["function"];
                assert!(f.get("strict").is_none());
                assert_eq!(f["parameters"], parse_input(&input));
            }
            let find = &v["tools"][4]["function"];
            assert!(find.get("strict").is_none());
            assert_eq!(find["parameters"], find_params());
        }
    }

    #[test]
    fn require_fails_when_compat_does_not_support_strict() {
        // Pi resolveJsonSchemaStrictSampling: "strict tools are unsupported" (constrained-sampling.js:208).
        let req = tools_req(None, Some(StrictMode::Require));
        let Err(e) = build(&req, &Auth::ApiKey(Secret("k".into())), false, &Control::default()) else {
            panic!("require must fail without strict support");
        };
        assert_eq!(
            e.to_string(),
            "config: Tool \"read\" requires JSON-schema constrained sampling, but strict tools are unsupported."
        );
    }

    #[test]
    fn require_reports_the_schema_reason() {
        let mut req = tools_req(Some(json!({"supportsStrictMode": true})), None);
        req.tools = vec![strict_tool(
            "lookup",
            json!({"type": "object", "properties": {"a": {"$ref": "#/defs/a"}}}),
            Some(StrictMode::Require),
        )];
        let Err(e) = build(&req, &Auth::ApiKey(Secret("k".into())), false, &Control::default()) else {
            panic!("require must fail on $ref");
        };
        assert_eq!(
            e.to_string(),
            "config: Tool \"lookup\" requires JSON-schema constrained sampling, but $ref schemas are unsupported."
        );
        // Prefer with the same schema falls back to non-strict instead of failing.
        req.tools[0].constrained_sampling = Some(ConstrainedSampling::JsonSchema {
            strict: StrictMode::Prefer,
        });
        let (v, _) = body(&req);
        assert_eq!(v["tools"][0]["function"]["strict"], false);
    }

    #[test]
    fn openai_host_gets_developer_role_and_cache_key() {
        let mut req = StreamRequest::new(model());
        req.system_prompt = "sys".into();
        req.session_id = Some("s1".into());
        req.model.provider = "openai".into();
        req.model.base_url = "https://api.openai.com/v1".into();
        let (v, _) = body(&req);
        assert_eq!(v["messages"][0]["role"], "developer");
        assert_eq!(v["prompt_cache_key"], "s1");
        req.model.base_url = "http://local/v1".into();
        let (http, _) = build(
            &req,
            &Auth::Bearer(Secret("b".into()).into()),
            true,
            &Control::default(),
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        assert_eq!(
            (v["prompt_cache_key"].clone(), v["prompt_cache_retention"].clone()),
            (json!("s1"), json!("24h"))
        );
        assert_eq!(http.headers["authorization"], "Bearer b");
    }

    #[test]
    fn thinking_formats() {
        let mut req = StreamRequest::new(model());
        let with = |req: &mut StreamRequest, compat: Value, level| {
            req.model.compat = Some(compat);
            req.thinking = level;
            body(req).0
        };
        let v = with(
            &mut req,
            json!({"thinkingFormat": "qwen-chat-template"}),
            ThinkingLevel::Low,
        );
        assert_eq!(
            v["chat_template_kwargs"],
            json!({"enable_thinking": true, "preserve_thinking": true})
        );
        let v = with(&mut req, json!({"thinkingFormat": "qwen"}), ThinkingLevel::Off);
        assert_eq!(v["enable_thinking"], false);
        let v = with(&mut req, json!({"thinkingFormat": "deepseek"}), ThinkingLevel::Medium);
        assert_eq!(
            (v["thinking"]["type"].clone(), v["reasoning_effort"].clone()),
            (json!("enabled"), json!("medium"))
        );
        let v = with(&mut req, json!({"thinkingFormat": "deepseek"}), ThinkingLevel::Off);
        assert_eq!(v["thinking"]["type"], "disabled");
        let v = with(&mut req, json!({"thinkingFormat": "zai"}), ThinkingLevel::High);
        assert_eq!(v["thinking"]["clear_thinking"], false);
        let v = with(&mut req, json!({"thinkingFormat": "openrouter"}), ThinkingLevel::Off);
        assert_eq!(v["reasoning"]["effort"], "none");
        let v = with(&mut req, json!({"thinkingFormat": "together"}), ThinkingLevel::Low);
        assert_eq!(v["reasoning"]["enabled"], true);
        req.model.thinking_level_map = Some([("off".to_owned(), Some("none".to_owned()))].into());
        let v = with(&mut req, json!({"maxTokensField": "max_tokens"}), ThinkingLevel::Off);
        assert_eq!(
            (v["reasoning_effort"].clone(), v["max_tokens"].clone()),
            (json!("none"), json!(16_384))
        );
        req.model.reasoning = false;
        assert!(
            with(&mut req, json!({}), ThinkingLevel::High)
                .get("reasoning_effort")
                .is_none()
        );
    }

    /// `inkling-2-mini` as the model catalog has it (`~/.config/spidair/agent/models.json`): a `llama-swap` model whose
    /// thinking is rendered through the compat chat template.
    fn inkling() -> Model {
        Model {
            id: "inkling-2-mini".into(),
            max_tokens: 65_536,
            context_window: 131_072,
            compat: Some(json!({
                "thinkingFormat": "chat-template",
                "chatTemplateKwargs": {"reasoning_effort": {"$var": "thinking.effort"}},
            })),
            thinking_level_map: Some(
                [
                    ("off", Some("none")),
                    ("minimal", Some("minimal")),
                    ("low", Some("low")),
                    ("medium", Some("medium")),
                    ("high", Some("high")),
                    ("xhigh", Some("xhigh")),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.map(str::to_owned)))
                .collect(),
            ),
            ..model()
        }
    }

    /// Pi's `buildChatTemplateValues` (openai-completions.js:773): Node's captured request for `inkling-2-mini` at
    /// level medium ends with `"chat_template_kwargs": {"reasoning_effort": "medium"}`, exactly that one key
    /// (`/tmp/req-node.json:495-497`). Rust sent nothing for this model before the port.
    #[test]
    fn chat_template_kwargs_match_node_for_inkling() {
        let mut req = StreamRequest::new(inkling());
        req.thinking = ThinkingLevel::Medium;
        let (v, _) = body(&req);
        let kwargs = v["chat_template_kwargs"].clone();
        assert_eq!(kwargs, json!({"reasoning_effort": "medium"}));
        assert_eq!(
            kwargs
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["reasoning_effort"]
        );
        // Off: the rendered value is `thinkingLevelMap.off`.
        req.thinking = ThinkingLevel::Off;
        let (v, _) = body(&req);
        assert_eq!(v["chat_template_kwargs"], json!({"reasoning_effort": "none"}));
        // No level map: the requested effort is `undefined` when off, so no key at all (never an empty object).
        req.model.thinking_level_map = None;
        let (v, _) = body(&req);
        assert!(v.get("chat_template_kwargs").is_none());
        // `chat-template` without `chatTemplateKwargs`: nothing is invented, and no panic.
        req.model.compat = Some(json!({"thinkingFormat": "chat-template"}));
        let (v, _) = body(&req);
        assert!(v.get("chat_template_kwargs").is_none());
    }

    /// The template's variable forms, literals, `omitWhenOff` and `thinking.budget` (Pi's
    /// `resolveChatTemplateKwargValue`, openai-completions.js:783, and `resolveClampedThinkingBudget`:764).
    #[test]
    fn chat_template_kwarg_variables_literals_and_budget() {
        let mut req = StreamRequest::new(inkling());
        let with = |req: &mut StreamRequest, template: Value, level| {
            req.model.compat = Some(json!({"thinkingFormat": "chat-template", "chatTemplateKwargs": template}));
            req.thinking = level;
            body(req).0
        };
        // `thinking.enabled` variable and a literal `true`/`null` pass-through.
        let t = json!({"enable_thinking": {"$var": "thinking.enabled"}, "preserve_thinking": true});
        let v = with(&mut req, t.clone(), ThinkingLevel::High);
        assert_eq!(
            v["chat_template_kwargs"],
            json!({"enable_thinking": true, "preserve_thinking": true})
        );
        let v = with(&mut req, t, ThinkingLevel::Off);
        assert_eq!(
            v["chat_template_kwargs"],
            json!({"enable_thinking": false, "preserve_thinking": true})
        );
        // A literal `null` is a value Pi keeps, so the key stays.
        let v = with(&mut req, json!({"nothing": null}), ThinkingLevel::High);
        assert_eq!(v["chat_template_kwargs"], json!({"nothing": null}));
        // `omitWhenOff`: dropped when thinking is off, kept (rendered) when it is on.
        let t = json!({"effort": {"$var": "thinking.effort", "omitWhenOff": true}});
        let v = with(&mut req, t.clone(), ThinkingLevel::Off);
        assert!(v.get("chat_template_kwargs").is_none());
        let v = with(&mut req, t, ThinkingLevel::Low);
        assert_eq!(v["chat_template_kwargs"], json!({"effort": "low"}));
        // `thinking.budget`: min(medium's 8192, max_tokens 16384 - MIN_ANSWER_TOKENS).
        req.max_tokens = Some(16_384);
        let t = json!({"thinking_budget": {"$var": "thinking.budget"}});
        let v = with(&mut req, t.clone(), ThinkingLevel::Medium);
        assert_eq!(v["chat_template_kwargs"], json!({"thinking_budget": 8192}));
        // A ceiling with no answer room left drops the key (the budget is 0).
        req.max_tokens = Some(MIN_ANSWER_TOKENS);
        let v = with(&mut req, t, ThinkingLevel::Medium);
        assert!(v.get("chat_template_kwargs").is_none());
        // A model without reasoning sends nothing (Pi requires `model.reasoning` for the arm).
        req.max_tokens = None;
        req.model.reasoning = false;
        let v = with(
            &mut req,
            json!({"reasoning_effort": {"$var": "thinking.effort"}}),
            ThinkingLevel::High,
        );
        assert!(v.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn history_and_openrouter_cache() {
        let mut req = StreamRequest::new(model());
        req.model.provider = "openrouter".into();
        req.model.id = "anthropic/claude".into();
        req.model.input = vec![InputModality::Text, InputModality::Image];
        req.system_prompt = "sys".into();
        req.session_id = Some("s".into());
        let own = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(ThinkingContent {
                    thinking: "hmm".into(),
                    thinking_signature: Some("reasoning_content".into()),
                    redacted: None,
                }),
                ContentBlock::text("ok"),
                ContentBlock::ToolCall(ToolCall::new("c|item", "shot", json!({"a": 1}))),
            ],
            api: "openai-completions".into(),
            provider: "openrouter".into(),
            model: "anthropic/claude".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        req.messages = vec![
            UserMessage::new(vec![ContentBlock::text("see"), ContentBlock::image("AA", "image/png")]).into(),
            own.into(),
            ToolResultMessage {
                tool_call_id: "c|item".into(),
                tool_name: "shot".into(),
                content: vec![ContentBlock::image("BB", "image/jpeg")],
                ..ToolResultMessage::default()
            }
            .into(),
        ];
        let (v, http) = body(&req);
        assert_eq!(http.headers["x-session-id"], "s");
        let m = v["messages"].as_array().unwrap();
        assert_eq!(m[0]["content"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(m[1]["content"][1]["image_url"]["url"], "data:image/png;base64,AA");
        assert_eq!(m[2]["content"], "ok");
        assert_eq!(m[2]["reasoning_content"], "hmm");
        assert_eq!(m[2]["tool_calls"][0]["function"]["arguments"], r#"{"a":1}"#);
        assert_eq!(m[3]["content"], "(see attached image)");
        assert_eq!(m[4]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,BB");
        assert_eq!(m[4]["content"][0]["cache_control"]["type"], "ephemeral");
        let long = normalize_id(&format!("call|{}", "x".repeat(50)), false);
        assert_eq!((long.len(), &long[..5]), (13, "call_"));
        assert_eq!(normalize_id("a.b|c", false), "a_b_c");
        assert_eq!(normalize_id(&"y".repeat(50), true).len(), 40);
        assert_eq!(normalize_id("a|", false), "a");
    }

    #[test]
    fn assistant_variants() {
        let c = Compat {
            thinking_as_text: true,
            reasoning_content_on_assistant: true,
            ..compat(&model())
        };
        let a = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(ThinkingContent {
                    thinking: "t".into(),
                    thinking_signature: Some(r#"[{"type":"reasoning.encrypted","data":"x"}]"#.into()),
                    redacted: None,
                }),
                ContentBlock::text("a"),
            ],
            ..AssistantMessage::default()
        };
        let v = assistant(&a, &c, true).unwrap();
        assert_eq!(v["content"][0]["text"], "t");
        assert_eq!(v["reasoning_details"][0]["data"], "x");
        assert_eq!(v["reasoning_content"], "");
        assert!(assistant(&AssistantMessage::default(), &c, false).is_none());
        let mut details = Vec::new();
        append_detail(&mut details, &json!({"type": "reasoning.text", "text": "a"}));
        append_detail(
            &mut details,
            &json!({"type": "reasoning.text", "text": "b", "id": "r1"}),
        );
        append_detail(&mut details, &json!({"type": "reasoning.encrypted", "data": "z"}));
        assert_eq!(details[0], json!({"type": "reasoning.text", "text": "ab", "id": "r1"}));
        assert_eq!(details.len(), 2);
        assert!(!is_reasoning_detail(&json!({"type": "x"})));
        assert!(reasoning_details(Some("[]")).is_none());
    }

    fn compat_for(provider: &str, base_url: &str) -> Compat {
        compat(&Model {
            provider: provider.into(),
            base_url: base_url.into(),
            ..Model::default()
        })
    }

    /// The flags of a compat that the provider table below pins, in one line.
    fn quirks(c: &Compat) -> String {
        format!(
            "store={} dev={} effort={} long={} max={} format={} affinity={} opencode={} reasoning_content={}",
            c.store,
            c.developer_role,
            c.reasoning_effort,
            c.long_cache,
            c.max_tokens_field,
            c.thinking_format,
            c.session_affinity,
            c.opencode_session,
            c.reasoning_content_on_assistant
        )
    }

    #[test]
    fn each_named_provider_gets_its_own_quirks_by_name_or_host() {
        let rows = [
            (
                "openai",
                "https://api.openai.com/v1",
                "store=true dev=true effort=true long=true max=max_completion_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "deepseek",
                "https://api.deepseek.com",
                "store=false dev=false effort=true long=true max=max_tokens format=deepseek affinity=false opencode=false reasoning_content=true",
            ),
            (
                "zai",
                "https://api.z.ai/api/paas/v4",
                "store=false dev=false effort=false long=true max=max_tokens format=zai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "together",
                "https://api.together.xyz/v1",
                "store=false dev=false effort=false long=false max=max_tokens format=together affinity=false opencode=false reasoning_content=false",
            ),
            (
                "openrouter",
                "https://openrouter.ai/api/v1",
                "store=true dev=false effort=true long=true max=max_completion_tokens format=openrouter affinity=true opencode=false reasoning_content=false",
            ),
            (
                "xai",
                "https://api.x.ai/v1",
                "store=false dev=false effort=false long=true max=max_completion_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "nvidia",
                "https://integrate.api.nvidia.com/v1",
                "store=false dev=false effort=false long=false max=max_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "cloudflare-workers-ai",
                "https://api.cloudflare.com/client/v4",
                "store=false dev=false effort=true long=false max=max_completion_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "moonshotai-cn",
                "https://api.moonshot.cn/v1",
                "store=false dev=false effort=false long=true max=max_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "opencode-go",
                "https://example.test/v1",
                "store=true dev=false effort=true long=true max=max_completion_tokens format=openai affinity=false opencode=true reasoning_content=false",
            ),
            (
                "llama-swap",
                "https://llm.chutes.ai/v1",
                "store=false dev=false effort=true long=true max=max_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "cerebras",
                "https://api.cerebras.ai/v1",
                "store=false dev=false effort=true long=true max=max_completion_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
            (
                "ant-ling",
                "https://api.ant-ling.com/v1",
                "store=false dev=false effort=false long=false max=max_tokens format=ant-ling affinity=false opencode=false reasoning_content=false",
            ),
            (
                "llama-swap",
                "http://localhost:8080/v1",
                "store=true dev=false effort=true long=true max=max_completion_tokens format=openai affinity=false opencode=false reasoning_content=false",
            ),
        ];
        for (provider, base_url, expected) in rows {
            assert_eq!(
                quirks(&compat_for(provider, base_url)),
                expected,
                "{provider} at {base_url}"
            );
        }
    }

    #[test]
    fn openrouter_anthropic_models_take_the_anthropic_cache_markers() {
        let model = |provider: &str, id: &str, compat: Option<Value>| Model {
            provider: provider.into(),
            id: id.into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            compat,
            ..Model::default()
        };
        assert!(compat(&model("openrouter", "anthropic/claude-sonnet", None)).anthropic_cache);
        assert!(!compat(&model("openrouter", "openai/gpt-5", None)).anthropic_cache);
        assert!(
            !compat(&model("llama-swap", "anthropic/claude", None)).anthropic_cache,
            "only the openrouter provider"
        );
        let off = Some(json!({"cacheControlFormat": "none"}));
        assert!(!compat(&model("openrouter", "anthropic/claude-sonnet", off)).anthropic_cache);
    }

    #[test]
    fn compat_settings_of_the_model_override_each_default() {
        let overrides = Model {
            provider: "llama-swap".into(),
            base_url: "http://localhost:8080/v1".into(),
            compat: Some(json!({
                "supportsStore": false,
                "supportsDeveloperRole": true,
                "supportsReasoningEffort": false,
                "maxTokensField": "custom",
                "thinkingFormat": "chat-template",
                "cacheControlFormat": "anthropic",
                "supportsStrictMode": true,
                "sendSessionAffinityHeaders": true,
                "sessionAffinityFormat": "x",
                "promptCacheKeyMode": "off",
                "supportsLongCacheRetention": false,
                "requiresReasoningContentOnAssistantMessages": true,
                "chatTemplateKwargs": {"enable_thinking": true}
            })),
            ..Model::default()
        };
        let c = compat(&overrides);
        assert!(!c.store && c.developer_role && !c.reasoning_effort && !c.long_cache);
        assert_eq!(
            (c.max_tokens_field.as_str(), c.thinking_format.as_str()),
            ("custom", "chat-template")
        );
        assert!(c.anthropic_cache && c.strict_mode && c.session_affinity && c.reasoning_content_on_assistant);
        assert_eq!((c.affinity_format.as_str(), c.prompt_cache_key.as_str()), ("x", "off"));
        assert_eq!(c.chat_template_kwargs, Some(json!({"enable_thinking": true})));

        let not_an_object = Model {
            compat: Some(json!({"chatTemplateKwargs": "yes"})),
            ..overrides
        };
        assert_eq!(
            compat(&not_an_object).chat_template_kwargs,
            None,
            "only an object is a template"
        );
    }

    #[test]
    fn a_responses_call_id_becomes_one_id_of_at_most_forty_characters() {
        assert_eq!(normalize_id("call_1|item_2", true), "call_1_item_2");
        assert_eq!(normalize_id("call_1|", true), "call_1", "an empty item is dropped");
        let long_call = "c".repeat(50);
        let id = format!("{long_call}|item");
        let short = normalize_id(&id, true);
        assert_eq!(short.len(), 40, "{short}");
        assert!(short.starts_with(&"c".repeat(31)), "{short}");
        assert_eq!(short.as_bytes()[31], b'_');
        assert_eq!(short, normalize_id(&id, true), "the same id gives the same name");
        assert_ne!(
            short,
            normalize_id(&format!("{long_call}|other"), true),
            "the item tells the ids apart"
        );
    }

    #[test]
    fn an_openai_id_without_a_pipe_is_cut_to_forty_and_another_provider_keeps_it() {
        let id = "x".repeat(50);
        assert_eq!(normalize_id(&id, true).len(), 40);
        assert_eq!(normalize_id(&id, false), id);
    }

    #[test]
    fn usage_counts_cached_and_written_prompt_tokens_out_of_the_prompt() {
        let usage = parse_usage(&json!({
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 10},
            "completion_tokens_details": {"reasoning_tokens": 5}
        }));
        assert_eq!(
            (usage.input, usage.output, usage.cache_read, usage.cache_write),
            (60, 20, 30, 10)
        );
        assert_eq!((usage.reasoning, usage.total_tokens), (Some(5), 120));
    }

    #[test]
    fn a_zero_detail_reasoning_count_falls_back_to_the_top_level_count() {
        let usage = parse_usage(&json!({
            "prompt_tokens": 50,
            "prompt_cache_hit_tokens": 20,
            "completion_tokens": 10,
            "completion_tokens_details": {"reasoning_tokens": 0},
            "reasoning_tokens": 7
        }));
        assert_eq!((usage.cache_read, usage.input, usage.reasoning), (20, 30, Some(7)));
        assert_eq!(usage.total_tokens, 60);
    }

    #[test]
    fn cached_tokens_larger_than_the_prompt_leave_no_input_tokens() {
        let usage = parse_usage(&json!({"prompt_tokens": 5, "prompt_tokens_details": {"cached_tokens": 9}}));
        assert_eq!((usage.input, usage.cache_read, usage.total_tokens), (0, 9, 9));
    }

    /// Builds the request body of `req` with the long-retention switch as given.
    fn build_body(req: &StreamRequest, long: bool) -> Value {
        let (http, _) = build(req, &Auth::ApiKey(Secret("k".into())), long, &Control::default()).unwrap();
        serde_json::from_slice(&http.body).unwrap()
    }

    /// Feeds `chunks` to a stream of `model`, then ends it: the result of the end and the message built.
    fn streamed(model: &Model, needs_finish_reason: bool, chunks: &[Value]) -> (Result<(), String>, AssistantMessage) {
        let mut cx = Cx::new(model);
        let mut stream = Stream::new(model.id.clone(), needs_finish_reason);
        for chunk in chunks {
            let ev = SseEvent {
                event: None,
                data: chunk.to_string(),
            };
            stream.on_event(ev, &mut cx).unwrap();
        }
        let end = stream.finish(&mut cx);
        (end, cx.msg().clone())
    }

    /// The reasoning details of a streamed message, read from its thinking block's signature.
    fn details_of(msg: &AssistantMessage) -> Value {
        let signature = msg.content.iter().find_map(|b| match b {
            ContentBlock::Thinking(t) => t.thinking_signature.clone(),
            _ => None,
        });
        serde_json::from_str(&signature.unwrap()).unwrap()
    }

    #[test]
    fn a_zai_model_is_named_by_its_provider_or_by_its_host() {
        for (provider, base_url) in [
            ("zai-coding-cn", "https://example.test/v1"),
            ("llama-swap", "https://open.bigmodel.cn/api/paas/v4"),
        ] {
            let mut req = StreamRequest::new(Model {
                provider: provider.into(),
                base_url: base_url.into(),
                ..model()
            });
            req.thinking = ThinkingLevel::High;
            assert_eq!(
                body(&req).0["thinking"],
                json!({"type": "enabled", "clear_thinking": false}),
                "{provider} at {base_url}"
            );
        }
    }

    #[test]
    fn a_moonshot_model_sends_no_store_flag() {
        assert_eq!(
            body(&StreamRequest::new(model())).0["store"],
            false,
            "the control sends it"
        );
        for (provider, base_url) in [
            ("moonshotai-cn", "https://example.test/v1"),
            ("llama-swap", "https://api.moonshot.cn/v1"),
        ] {
            let req = StreamRequest::new(Model {
                provider: provider.into(),
                base_url: base_url.into(),
                ..model()
            });
            assert!(body(&req).0.get("store").is_none(), "{provider} at {base_url}");
        }
    }

    #[test]
    fn a_deepseek_model_is_named_by_its_provider_or_by_its_host() {
        for (provider, base_url) in [
            ("deepseek", "https://example.test/v1"),
            ("llama-swap", "https://api.deepseek.com/v1"),
        ] {
            let mut req = StreamRequest::new(Model {
                provider: provider.into(),
                base_url: base_url.into(),
                ..model()
            });
            req.thinking = ThinkingLevel::High;
            assert_eq!(
                body(&req).0["thinking"],
                json!({"type": "enabled"}),
                "{provider} at {base_url}"
            );
        }
    }

    #[test]
    fn the_one_hour_cache_needs_a_long_request_and_a_model_that_allows_it() {
        let router = |compat: Option<Value>| {
            let mut req = StreamRequest::new(Model {
                provider: "openrouter".into(),
                id: "anthropic/claude-sonnet".into(),
                base_url: "https://openrouter.ai/api/v1".into(),
                compat,
                ..model()
            });
            req.messages = vec![UserMessage::new("hi").into()];
            req
        };
        let cases = [
            (false, None, json!({"type": "ephemeral"})),
            (
                true,
                Some(json!({"supportsLongCacheRetention": false})),
                json!({"type": "ephemeral"}),
            ),
            (true, None, json!({"type": "ephemeral", "ttl": "1h"})),
        ];
        for (long, compat, want) in cases {
            let v = build_body(&router(compat), long);
            assert_eq!(v["messages"][0]["content"][0]["cache_control"], want, "long={long}");
        }
    }

    #[test]
    fn the_24_hour_prompt_cache_needs_a_long_request_and_a_model_that_allows_it() {
        let openai = |compat: Option<Value>| Model {
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            compat,
            ..model()
        };
        let cases = [
            (false, None, None),
            (true, Some(json!({"supportsLongCacheRetention": false})), None),
            (true, None, Some("24h")),
        ];
        for (long, compat, retention) in cases {
            let v = build_body(&StreamRequest::new(openai(compat)), long);
            assert_eq!(
                v.get("prompt_cache_retention"),
                retention.map(|r| json!(r)).as_ref(),
                "long={long}"
            );
        }
    }

    #[test]
    fn session_affinity_headers_follow_the_affinity_format() {
        let mut req = StreamRequest::new(Model {
            compat: Some(json!({"sendSessionAffinityHeaders": true})),
            ..model()
        });
        req.session_id = Some("s1".into());
        let (_, http) = body(&req);
        assert_eq!(http.headers["session_id"], "s1");
        assert_eq!(http.headers["x-session-affinity"], "s1");

        req.model.compat =
            Some(json!({"sendSessionAffinityHeaders": true, "sessionAffinityFormat": "openai-nosession"}));
        let (_, http) = body(&req);
        assert!(!http.headers.contains_key("session_id"), "the openai format only");
        assert_eq!(http.headers["x-session-affinity"], "s1");
        assert_eq!(http.headers["x-client-request-id"], "s1");

        req.model.compat = Some(json!({"sendSessionAffinityHeaders": true, "sessionAffinityFormat": "openrouter"}));
        let (_, http) = body(&req);
        assert_eq!(http.headers["x-session-id"], "s1");
        for other in ["session_id", "x-session-affinity", "x-client-request-id"] {
            assert!(!http.headers.contains_key(other), "{other}");
        }
    }

    #[test]
    fn an_empty_tool_list_goes_only_with_tool_history_and_where_the_compat_asks_for_it() {
        let compat = Some(json!({"requiresToolsWithToolHistory": true}));
        let turn = AssistantMessage {
            api: "openai-completions".into(),
            provider: "llama-swap".into(),
            model: "qwen".into(),
            content: vec![ContentBlock::ToolCall(ToolCall::new("c1", "read", json!({})))],
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        let answer = ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("ok")],
            ..ToolResultMessage::default()
        };
        let plain = StreamRequest {
            messages: vec![UserMessage::new("hi").into()],
            ..StreamRequest::new(Model {
                compat: compat.clone(),
                ..model()
            })
        };
        let with_history = |compat: Option<Value>| StreamRequest {
            messages: vec![
                UserMessage::new("hi").into(),
                turn.clone().into(),
                answer.clone().into(),
            ],
            ..StreamRequest::new(Model { compat, ..model() })
        };
        assert!(body(&plain).0.get("tools").is_none(), "no history, no tools");
        assert_eq!(body(&with_history(compat)).0["tools"], json!([]));
        assert!(
            body(&with_history(None)).0.get("tools").is_none(),
            "the compat does not ask for it"
        );
    }

    #[test]
    fn a_mapped_thinking_level_is_the_effort_the_model_names() {
        let mut req = StreamRequest::new(Model {
            thinking_level_map: Some(std::collections::BTreeMap::from([(
                "high".to_owned(),
                Some("medium".to_owned()),
            )])),
            ..model()
        });
        req.thinking = ThinkingLevel::High;
        assert_eq!(body(&req).0["reasoning_effort"], "medium");
    }

    #[test]
    fn a_zai_model_sends_an_effort_only_when_its_compat_allows_one() {
        let zai = |compat: Option<Value>| Model {
            provider: "zai".into(),
            base_url: "https://example.test/v1".into(),
            compat,
            ..model()
        };
        let mut req = StreamRequest::new(zai(None));
        req.thinking = ThinkingLevel::High;
        assert!(body(&req).0.get("reasoning_effort").is_none(), "no effort by default");
        let mut req = StreamRequest::new(zai(Some(json!({"supportsReasoningEffort": true}))));
        req.thinking = ThinkingLevel::High;
        assert_eq!(body(&req).0["reasoning_effort"], "high");
    }

    #[test]
    fn openrouter_sends_effort_none_when_thinking_is_off_unless_the_model_has_no_off_level() {
        let router = |map: Option<std::collections::BTreeMap<String, Option<String>>>| Model {
            provider: "openrouter".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            thinking_level_map: map,
            ..model()
        };
        let v = body(&StreamRequest::new(router(None))).0;
        assert_eq!(v["reasoning"], json!({"effort": "none"}));
        let no_off = std::collections::BTreeMap::from([("off".to_owned(), None)]);
        let v = body(&StreamRequest::new(router(Some(no_off)))).0;
        assert_eq!(
            v["reasoning"],
            json!({"effort": "minimal"}),
            "off is unsupported: the lowest level is sent"
        );
        let no_level = ["off", "minimal", "low", "medium", "high", "xhigh", "max"].map(|l| (l.to_owned(), None));
        let v = body(&StreamRequest::new(router(Some(no_level.into())))).0;
        assert!(v.get("reasoning").is_none(), "no level is supported: nothing is sent");
    }

    #[test]
    fn a_thinking_off_effort_is_sent_only_when_thinking_is_off_and_the_compat_takes_an_effort() {
        let off_is_none = |compat: Option<Value>| Model {
            compat,
            thinking_level_map: Some(std::collections::BTreeMap::from([(
                "off".to_owned(),
                Some("none".to_owned()),
            )])),
            ..model()
        };
        let v = body(&StreamRequest::new(off_is_none(None))).0;
        assert_eq!(
            v["reasoning_effort"], "none",
            "thinking off, the compat takes an effort"
        );
        let mut req = StreamRequest::new(off_is_none(Some(json!({"supportsReasoningEffort": false}))));
        req.thinking = ThinkingLevel::High;
        assert!(body(&req).0.get("reasoning_effort").is_none(), "thinking on, no effort");
        let req = StreamRequest::new(off_is_none(Some(json!({"supportsReasoningEffort": false}))));
        assert!(
            body(&req).0.get("reasoning_effort").is_none(),
            "thinking off, no effort"
        );
    }

    #[test]
    fn a_response_model_is_recorded_only_when_it_is_named_and_differs_from_the_request() {
        for (name, want) in [("", None), ("qwen", None), ("qwen-72b", Some("qwen-72b"))] {
            let chunk = json!({"model": name, "choices": [{"delta": {"content": "x"}}]});
            let (_, msg) = streamed(&model(), false, &[chunk]);
            assert_eq!(msg.response_model.as_deref(), want, "{name:?}");
        }
    }

    #[test]
    fn a_tool_call_whose_first_delta_has_no_id_takes_the_id_of_its_later_delta() {
        let (_, msg) = streamed(
            &model(),
            false,
            &[
                json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"name": "read", "arguments": "{\"p\":"}}]}}]}),
                json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"arguments": "1}"}}]}}]}),
            ],
        );
        let calls: Vec<&ToolCall> = msg.tool_calls().collect();
        assert_eq!(calls.len(), 1);
        assert_eq!((calls[0].id.as_str(), &calls[0].arguments), ("c1", &json!({"p": 1})));
    }

    /// A server that never sends an id: each call still has one of its own, so each result finds its call.
    #[test]
    fn calls_of_a_server_without_ids_get_ids_of_their_own() {
        let (_, msg) = streamed(
            &model(),
            false,
            &[json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "read", "arguments": "{}"}},
                {"index": 1, "function": {"name": "read", "arguments": "{}"}},
            ]}}]})],
        );
        let ids: Vec<&str> = msg.tool_calls().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert!(
            ids.iter().all(|id| id.starts_with("read_")) && ids[0] != ids[1],
            "{ids:?}"
        );
    }

    #[test]
    fn a_delta_without_an_id_continues_the_call_with_its_own_index() {
        let (_, msg) = streamed(
            &model(),
            false,
            &[
                json!({"choices": [{"delta": {"tool_calls": [
                    {"index": 0, "id": "a", "function": {"name": "read", "arguments": "{\"p\":"}},
                    {"index": 1, "id": "b", "function": {"name": "read", "arguments": "{}"}},
                ]}}]}),
                json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "1}"}}]}}]}),
            ],
        );
        let calls: Vec<&ToolCall> = msg.tool_calls().collect();
        assert_eq!(calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(calls[0].arguments, json!({"p": 1}));
        assert_eq!(calls[1].arguments, json!({}));
    }

    #[test]
    fn reasoning_summaries_join_and_other_detail_types_stay_apart() {
        let (_, msg) = streamed(
            &model(),
            false,
            &[json!({"choices": [{"delta": {"reasoning_details": [
                {"type": "reasoning.summary", "summary": "a"},
                {"type": "reasoning.summary", "summary": "b"},
            ]}}]})],
        );
        assert_eq!(
            details_of(&msg),
            json!([{"type": "reasoning.summary", "summary": "ab"}])
        );
        let (_, msg) = streamed(
            &model(),
            false,
            &[json!({"choices": [{"delta": {"reasoning_details": [
                {"type": "reasoning.text", "text": "t"},
                {"type": "reasoning.summary", "summary": "s"},
            ]}}]})],
        );
        assert_eq!(
            details_of(&msg),
            json!([{"type": "reasoning.text", "text": "t"}, {"type": "reasoning.summary", "summary": "s"}])
        );
    }

    #[test]
    fn a_stream_without_a_finish_reason_is_an_error_only_where_the_provider_must_send_one() {
        let text = json!({"choices": [{"delta": {"content": "cut"}}]});
        let (end, _) = streamed(&model(), true, std::slice::from_ref(&text));
        assert_eq!(end, Err("Stream ended without finish_reason".to_owned()));
        let (end, msg) = streamed(&model(), false, &[text]);
        assert_eq!(end, Ok(()));
        assert_eq!(msg.stop_reason, StopReason::Stop);
    }

    #[test]
    fn a_finish_reason_the_provider_sent_is_kept_when_the_provider_need_not_send_one() {
        let chunk = json!({"choices": [{"finish_reason": "length", "delta": {"content": "x"}}]});
        let (_, msg) = streamed(&model(), false, &[chunk]);
        assert_eq!(msg.stop_reason, StopReason::Length);
    }
}
