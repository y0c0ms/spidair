//! Anthropic Messages API (`anthropic-messages`), ported from Pi's `api/anthropic-messages.js`.
//!
//! Strict tools are sent as Pi's `convertTools` does (`supportsStrictTools`), with the strict-limit fallback.
//! Models with `supportsMidConvoToolChanges` (and `supportsMidConvoSystemMessages`) get native mid-conversation tool
//! changes: the request's `tools` array never grows, a tool loaded later travels as a `tool_addition` block (see
//! [`crate::native_tools`]).
//! Models with `supportsMidConvoEffort` (Pi's `effortMessages`) send adaptive thinking with `block_binding`, a constant
//! top-level `output_config.effort` of `low`, and a directive-only system turn (`content: []`, `output_config.effort`) before
//! each assistant turn with the effort it was produced at and at the end with the active effort (see [`effort_messages`]).
//! Not ported (yet): message threads and server-side fallbacks.

use std::collections::HashMap;
use std::sync::Arc;

use reqwest::Client;
use serde_json::{Map, Value, json};
use spidair_types::{
    AssistantEvent, AssistantMessage, CancelToken, ContentBlock, Message, Provider, StopReason, StreamRequest,
    ThinkingLevel, ToolCall, ToolResultMessage, Usage,
};
use tokio::sync::mpsc;

use crate::Auth;
use crate::cache::{Control, long_retention_for};
use crate::convert::{
    MIN_ANSWER_TOKENS, Prepared, Source, clamp_level, clamp_to_context, compat_bool, kept_blocks, mapped_level,
    output_limit, parse_arguments, safe_id, system_text, thinking_budget, transform_marked,
};
use crate::http::{Cx, Handler, HttpRequest, OnReject};
use crate::native_tools::ToolChanges;
use crate::refusal::{Origin, Origins};
use crate::sse::SseEvent;
use crate::strict_limit::{is_strict_limit_rejection, mark_strict_limited, strict_limited};
use crate::tools_wire::{INLINE_TOOLS_BETA, Insert, StrictOpts, ToolOpts, declare_tools, native_tool_changes};

/// System prompt prefix Anthropic requires with subscription (OAuth) tokens.
const CLAUDE_CODE_IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
/// Claude Code version Pi presents with OAuth tokens.
const CLAUDE_CODE_VERSION: &str = "2.1.322";
/// Claude Code's tool names; with OAuth tokens tools matching them case-insensitively are renamed.
const CLAUDE_CODE_TOOLS: [&str; 17] = [
    "Read",
    "Write",
    "Edit",
    "Bash",
    "Grep",
    "Glob",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
    "KillShell",
    "NotebookEdit",
    "Skill",
    "Task",
    "TaskOutput",
    "TodoWrite",
    "WebFetch",
    "WebSearch",
];
/// Placeholder for images in error tool results (Anthropic rejects them there).
const ERROR_IMAGE_PLACEHOLDER: &str = "(image attached after the tool results)";
/// The content of an error tool result that has no text (Anthropic refuses an empty one).
const NO_ERROR_TEXT: &str = "(no tool output)";
/// The Anthropic Messages provider.
pub(crate) struct Anthropic {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
    /// Long (1 h) prompt cache retention.
    pub(crate) long_cache: bool,
    /// Breakpoint cap and cache-bust check (shared with the strict-limit fallback, which rebuilds the request).
    pub(crate) cache: Arc<Control>,
    /// What each session declared on the wire, for native mid-conversation tool changes.
    pub(crate) tool_changes: Arc<ToolChanges>,
}

impl Provider for Anthropic {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        // A session whose strict tools were rejected before starts with them non-strict (Pi's
        // `hasExceededStrictToolLimits`).
        let disable_preferred = req.session_id.as_deref().is_some_and(strict_limited);
        let built = build(
            &req,
            &self.auth,
            self.long_cache,
            &self.cache,
            &self.tool_changes,
            disable_preferred,
        );
        // Only a request that sent preferred strict tools can be rejected for their limits (Pi's
        // `hasPreferredStrictTools` check).
        let on_reject = matches!(built, Ok((_, _, true)) if !disable_preferred);
        let built = built.map(|(mut http, handler, _has_preferred)| {
            if on_reject {
                http.on_reject = Some(self.fallback(&req, cancel.clone()));
            }
            (http, handler)
        });
        let bearer = self.auth.bearer();
        let built = built.map(|(mut http, handler)| {
            http.bearer = bearer;
            (http, handler)
        });
        crate::http::start(&self.client, built, req.model, req.longest_wait, cancel)
    }
}

impl Anthropic {
    /// The strict-limit fallback of `req` (Pi's catch in the send loop): a 400 `invalid_request_error` naming Claude's
    /// strict-tool limits marks the session and rebuilds the request with its preferred tools non-strict, once.
    fn fallback(&self, req: &StreamRequest, cancel: CancelToken) -> OnReject {
        let req = req.clone();
        let auth = self.auth.clone();
        let long_cache = self.long_cache;
        let cache = self.cache.clone();
        let tool_changes = self.tool_changes.clone();
        OnReject(Box::new(move |status: u16, body: &str| {
            if cancel.is_cancelled() || !is_strict_limit_rejection(status, body) {
                return None;
            }
            if let Some(session) = req.session_id.as_deref() {
                mark_strict_limited(session);
            }
            build(&req, &auth, long_cache, &cache, &tool_changes, true)
                .ok()
                .map(|(http, _, _)| http)
        }))
    }
}

pub(crate) fn to_claude_code_name(name: &str) -> String {
    CLAUDE_CODE_TOOLS
        .iter()
        .find(|t| t.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_owned(), |t| (*t).to_owned())
}

fn from_claude_code_name(name: &str, tools: &[String]) -> String {
    tools
        .iter()
        .find(|t| t.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_owned(), Clone::clone)
}

fn normalize_id(id: &str) -> String {
    safe_id(id).chars().take(64).collect()
}

/// Per-request settings.
struct Opts {
    oauth: bool,
    cache: Option<Value>,
    allow_empty_signature: bool,
}

/// Builds the request; also returns whether any tool was sent strict because it prefers strictness (Pi's
/// `hasPreferredStrictTools`: only then does a strict-limit rejection lead to the fallback).
fn build(
    req: &StreamRequest,
    auth: &Auth,
    long_cache: bool,
    cache: &Control,
    tool_changes: &ToolChanges,
    disable_preferred: bool,
) -> spidair_types::Result<(HttpRequest, Stream, bool)> {
    let model = &req.model;
    let (secret, bearer) = auth.parts();
    let secret = secret.as_str();
    let oauth = bearer || secret.contains("sk-ant-oat");
    let long = long_retention_for(model, long_cache);
    let opts = Opts {
        oauth,
        cache: Some(if long {
            json!({"type": "ephemeral", "ttl": "1h"})
        } else {
            json!({"type": "ephemeral"})
        }),
        allow_empty_signature: compat_bool(model, "allowEmptySignature").unwrap_or(false),
    };
    let eager = compat_bool(model, "supportsEagerToolInputStreaming").unwrap_or(true);
    let strict = StrictOpts {
        supported: compat_bool(model, "supportsStrictTools").unwrap_or(false),
        disable_preferred,
    };
    let (prepared, marks, sources) = transform_marked(req, &normalize_id);
    let native = native_tool_changes(model) && !req.tools.is_empty();
    let tool_opts = ToolOpts {
        oauth,
        eager,
        cache: opts
            .cache
            .as_ref()
            .filter(|_| compat_bool(model, "supportsCacheControlOnTools") != Some(false))
            .cloned(),
        strict,
    };
    let converted = declare_tools(req, native, &marks, &tool_opts, tool_changes)?;
    let has_preferred = converted.has_preferred;
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    let (wire, origins) = messages(
        req,
        &prepared,
        &sources,
        &opts,
        &converted.inserts,
        effort_messages(req).map(|level| (req, level)),
    );
    body.insert("messages".into(), Value::Array(wire));
    body.insert("stream".into(), json!(true));
    if let Some(system) = system(&system_text(req), &opts) {
        body.insert("system".into(), system);
    }
    if let Some(defs) = converted.tools {
        body.insert("tools".into(), defs);
    }
    let budget_thinking = thinking(req, &mut body)?;
    let mut betas = Vec::new();
    if oauth {
        betas.extend(["claude-code-20250219", "oauth-2025-04-20"]);
    }
    if !req.tools.is_empty() && !eager {
        betas.push("fine-grained-tool-streaming-2025-05-14");
    }
    if budget_thinking {
        betas.push("interleaved-thinking-2025-05-14");
    }
    if native {
        betas.push(INLINE_TOOLS_BETA);
    }
    if compat_bool(model, "supportsMidConvoEffort") == Some(true) {
        betas.extend([MID_CONVERSATION_OUTPUT_CONFIG_BETA, THINKING_BINDING_CONTROLS_BETA]);
    }
    let mut body = Value::Object(body);
    let ticket = cache.apply(&mut body, req.session_id.as_deref(), model, &req.messages);
    let mut http = request(req, &opts, &betas.join(","), secret, &body)?;
    http.cache = Some(ticket);
    http.origins = origins;
    Ok((http, Stream::new(oauth, converted.names), has_preferred))
}

fn request(
    req: &StreamRequest,
    opts: &Opts,
    betas: &str,
    secret: &str,
    body: &Value,
) -> spidair_types::Result<HttpRequest> {
    let model = &req.model;
    let mut headers: Vec<(&str, &str)> = vec![
        ("accept", "application/json"),
        ("anthropic-version", "2023-06-01"),
        ("anthropic-dangerous-direct-browser-access", "true"),
    ];
    let user_agent = format!("claude-cli/{CLAUDE_CODE_VERSION}");
    let openrouter = model.provider == "openrouter" || model.base_url.contains("openrouter.ai");
    if opts.oauth {
        headers.extend([("user-agent", user_agent.as_str()), ("x-app", "cli")]);
    } else if let Some(session) = req
        .session_id
        .as_deref()
        .filter(|_| compat_bool(model, "sendSessionAffinityHeaders").unwrap_or(openrouter))
    {
        headers.push((
            if openrouter {
                "x-session-id"
            } else {
                "x-session-affinity"
            },
            session,
        ));
    }
    headers.extend(crate::opencode_headers(model, req));
    if !betas.is_empty() {
        headers.push(("anthropic-beta", betas));
    }
    headers.extend(model.headers.iter().flatten().map(|(k, v)| (k.as_str(), v.as_str())));
    headers.extend(req.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let bearer = format!("Bearer {secret}");
    let auth = if opts.oauth {
        ("authorization", bearer.as_str())
    } else {
        ("x-api-key", secret)
    };
    let url = format!("{}/v1/messages", model.base_url.trim_end_matches('/'));
    HttpRequest::new(url, headers, Some(auth), body)
}

fn system(text: &str, opts: &Opts) -> Option<Value> {
    let block = |text: &str| {
        let mut b = json!({"type": "text", "text": text});
        if let Some(cc) = &opts.cache {
            b["cache_control"] = cc.clone();
        }
        b
    };
    let mut blocks = Vec::new();
    if opts.oauth {
        // The first block is the identity the subscription path requires, verbatim and unchanged on every request.
        blocks.push(block(CLAUDE_CODE_IDENTITY));
    }
    if !text.is_empty() {
        if opts.oauth {
            // The API joins the system blocks with no separator, so the prompt used to reach the model as
            // "...for Claude.You are a coding assistant": the identity sentence and the prompt ran together. The
            // prompt starts on a new paragraph instead. The text is fixed for the session, so the cached prefix does
            // not move between turns.
            blocks.push(block(&format!("\n\n{}", claude_code_names_in_prompt(text))));
        } else {
            blocks.push(block(text));
        }
    }
    (!blocks.is_empty()).then_some(Value::Array(blocks))
}

/// The system prompt with the tool names the subscription path sends ([`to_claude_code_name`]): the tool list lines
/// (`- read: ...`) and the rules that name a tool (`Use read to ...`). The prompt listed `read, bash, edit, write` while
/// the tools on the wire were `Read, Bash, Edit, Write`, and a model asked about its setup called the two lists out as
/// mismatched. Only those two exact shapes are touched, so prose that uses the words is left alone; the result is the
/// same for every request of a session, so the cached prefix does not move.
fn claude_code_names_in_prompt(text: &str) -> String {
    let mut out = text.to_owned();
    for name in CLAUDE_CODE_TOOLS {
        let lower = name.to_lowercase();
        if lower == name {
            continue;
        }
        out = out
            .replace(&format!("\n- {lower}: "), &format!("\n- {name}: "))
            .replace(&format!("Use {lower} "), &format!("Use {name} "));
    }
    out
}

/// Sets `max_tokens`, `thinking`, `output_config` and `temperature`; `Ok(true)` for budget thinking (which needs the
/// interleaved thinking beta).
fn thinking(req: &StreamRequest, body: &mut Map<String, Value>) -> spidair_types::Result<bool> {
    let model = &req.model;
    let base = output_limit(req, req.max_tokens.unwrap_or(model.max_tokens).min(model.max_tokens))?;
    body.insert("max_tokens".into(), json!(base));
    let level = clamp_level(model, req.thinking);
    let mid_convo = compat_bool(model, "supportsMidConvoEffort") == Some(true);
    let adaptive = compat_bool(model, "forceAdaptiveThinking") == Some(true) || mid_convo;
    if level == ThinkingLevel::Off {
        if model.reasoning && mapped_level(model, ThinkingLevel::Off) != Some(None) {
            body.insert("thinking".into(), json!({"type": "disabled"}));
        }
        let temperature_ok = compat_bool(model, "supportsTemperature").unwrap_or(true) && !mid_convo;
        if let Some(t) = req.temperature.filter(|_| temperature_ok) {
            body.insert("temperature".into(), json!(t));
        }
        return Ok(false);
    }
    if mid_convo {
        // Pi's effort messages: each reply's effort comes from its marker (see `messages`). The top-level effort is constant
        // (`low`), because organizations can cap effort and reject a request with a higher one; it is part of the cached
        // prefix, so it never changes.
        body.insert(
            "thinking".into(),
            json!({"type": "adaptive", "display": "summarized", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}),
        );
        body.insert("output_config".into(), json!({"effort": "low"}));
        return Ok(false);
    }
    if adaptive {
        body.insert("thinking".into(), json!({"type": "adaptive", "display": "summarized"}));
        body.insert("output_config".into(), json!({"effort": effort(req, level)}));
        return Ok(false);
    }
    let mut budget = thinking_budget(level);
    let max = (base + budget).min(model.max_tokens);
    if max <= budget {
        budget = budget.min(max.saturating_sub(MIN_ANSWER_TOKENS));
    }
    let max = clamp_to_context(req, max);
    budget = budget
        .min(max.saturating_sub(MIN_ANSWER_TOKENS))
        .max(MIN_THINKING_BUDGET);
    if max <= budget {
        // The API takes `budget_tokens` below `max_tokens`: an output limit this small has no room for thinking, so the
        // request goes without it (`max_tokens` stays the base limit).
        return Ok(false);
    }
    body.insert("max_tokens".into(), json!(max));
    body.insert(
        "thinking".into(),
        json!({"type": "enabled", "budget_tokens": budget, "display": "summarized"}),
    );
    Ok(true)
}

/// The beta of Pi's `mid-conversation-output-config` (the effort markers): sent with every request of a model that takes
/// mid-conversation effort, and the wire rejects the markers without it.
const MID_CONVERSATION_OUTPUT_CONFIG_BETA: &str = "mid-conversation-output-config-2026-07-01";
/// The beta of `thinking.block_binding` (`drop_block`), sent with the same models.
const THINKING_BINDING_CONTROLS_BETA: &str = "thinking-binding-controls-2026-08-01";

/// The smallest `budget_tokens` the API takes for budget thinking.
const MIN_THINKING_BUDGET: u64 = 1024;

/// The effort of a request under Pi's effort messages: the level it sends when the model takes mid-conversation effort
/// (`supportsMidConvoEffort`) and thinking is on. `None` otherwise: with thinking off there are no markers (Pi's
/// `effortMessages`), and the other models keep their own effort.
fn effort_messages(req: &StreamRequest) -> Option<ThinkingLevel> {
    if compat_bool(&req.model, "supportsMidConvoEffort") != Some(true) {
        return None;
    }
    let level = clamp_level(&req.model, req.thinking);
    (level != ThinkingLevel::Off).then_some(level)
}

/// The effort an assistant turn was produced at, as its directive marker names it (Pi's `assistantLevels`): the turn's own
/// provider and API, with thinking on. A turn without a level (or with thinking off) has no marker.
fn recorded_effort(req: &StreamRequest, a: &AssistantMessage) -> Option<ThinkingLevel> {
    if a.api != "anthropic-messages" || a.provider != req.model.provider {
        return None;
    }
    let level = a.thinking_level.as_deref()?.parse::<ThinkingLevel>().ok()?;
    // The level actually sent: one the model cannot take was clamped up when the body was built.
    let level = clamp_level(&req.model, level);
    (level != ThinkingLevel::Off).then_some(level)
}

/// The directive-only system turn that sets the effort of the reply after it (Pi's `insertThinkingLevelMessages`).
fn effort_marker(req: &StreamRequest, level: ThinkingLevel) -> Value {
    json!({"role": "system", "content": [], "output_config": {"effort": effort(req, level)}})
}

/// Pi's `mapThinkingLevelToEffort`.
fn effort(req: &StreamRequest, level: ThinkingLevel) -> String {
    if let Some(Some(v)) = mapped_level(&req.model, level) {
        return v.to_owned();
    }
    match level {
        ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        _ => "high",
    }
    .to_owned()
}

fn image(data: &str, mime: &str) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}})
}

/// The user's blocks as the API takes them, each with its index in `blocks`.
fn user_blocks(blocks: &[ContentBlock]) -> Vec<(Value, usize)> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(index, b)| match b {
            ContentBlock::Text(t) if !t.text.trim().is_empty() => {
                Some((json!({"type": "text", "text": t.text}), index))
            }
            ContentBlock::Image(i) => Some((image(&i.data, &i.mime_type), index)),
            _ => None,
        })
        .collect()
}

/// The messages as the API takes them; the tool changes in `inserts` go in as mid-conversation system messages, each after
/// the last message its anchored turn sent (see [`place`]). With each message, the origin of each of its elements (see
/// [`Origin`]); `sources[i]` is the request message prepared message `i` was made from.
fn messages(
    req: &StreamRequest,
    msgs: &[Prepared],
    sources: &[Source],
    opts: &Opts,
    inserts: &[Insert],
    efforts: Option<(&StreamRequest, ThinkingLevel)>,
) -> (Vec<Value>, Origins) {
    let mut out = Vec::new();
    let mut out_origins: Origins = Vec::new();
    // The effort of each assistant turn of `out` that has an effort marker, by its index in `out`.
    let mut turn_efforts: HashMap<usize, ThinkingLevel> = HashMap::new();
    // Where each prepared message's output ends in `out` (`None` when it sends nothing).
    let mut ends: Vec<Option<usize>> = vec![None; msgs.len()];
    let mut i = 0;
    while i < msgs.len() {
        match &msgs[i] {
            Prepared::User(blocks, true) => {
                let text = blocks.first().and_then(ContentBlock::as_text).unwrap_or_default();
                if !text.trim().is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                    out_origins.push(vec![
                        sources[i]
                            .block(0)
                            .map(|(message, block)| Origin::Block { message, block }),
                    ]);
                    ends[i] = Some(out.len());
                }
            }
            Prepared::User(blocks, false) => {
                let (content, origins): (Vec<Value>, Vec<Option<Origin>>) = user_blocks(blocks)
                    .into_iter()
                    .map(|(value, block)| {
                        let origin = sources[i].block(block);
                        (value, origin.map(|(message, block)| Origin::Block { message, block }))
                    })
                    .unzip();
                if !content.is_empty() {
                    out.push(json!({"role": "user", "content": content}));
                    out_origins.push(origins);
                    ends[i] = Some(out.len());
                }
            }
            Prepared::Assistant(a) => {
                if let Some((message, from_blocks)) = assistant(a, opts) {
                    turn_efforts.extend(
                        efforts
                            .and_then(|(req, _)| recorded_effort(req, a))
                            .map(|level| (out.len(), level)),
                    );
                    out_origins.push(assistant_origins(req, sources[i].message, &from_blocks));
                    out.push(message);
                    ends[i] = Some(out.len());
                }
            }
            Prepared::ToolResult(_) => {
                let results: Vec<&ToolResultMessage> = msgs[i..]
                    .iter()
                    .map_while(|m| match m {
                        Prepared::ToolResult(r) => Some(r),
                        _ => None,
                    })
                    .collect();
                let (value, origins) = tool_results(&results, &sources[i..i + results.len()]);
                out.push(value);
                out_origins.push(origins);
                for end in &mut ends[i..i + results.len()] {
                    *end = Some(out.len());
                }
                i += results.len();
                continue;
            }
        }
        i += 1;
    }
    let user_turns: Vec<bool> = out.iter().map(|m| m["role"] == "user").collect();
    let groups = place(msgs, &ends, &user_turns, inserts);
    let (mut result, mut result_origins) = with_inserts(out, &mut out_origins, groups, efforts, &turn_efforts);
    if let Some((req, active)) = efforts {
        result.push(effort_marker(req, active));
        result_origins.push(Vec::new());
    }
    if let Some(cc) = &opts.cache {
        mark_last(&mut result, cc);
    }
    (result, result_origins)
}

/// The origins of an assistant turn's elements: element `j` of its prepared content is block `kept[j]` of the request's
/// message, the blocks the request keeps (see [`kept_blocks`]).
fn assistant_origins(req: &StreamRequest, message: Option<usize>, from_blocks: &[usize]) -> Vec<Option<Origin>> {
    let original = message.and_then(|message| match req.messages.get(message)? {
        Message::Assistant(original) => Some((message, kept_blocks(original, &req.model))),
        _ => None,
    });
    from_blocks
        .iter()
        .map(|&j| {
            let (message, kept) = original.as_ref()?;
            kept.get(j).map(|&block| Origin::Block {
                message: *message,
                block,
            })
        })
        .collect()
}

/// The messages in their wire order: each group of tool changes before the message at its point, the effort marker of a turn
/// before that turn (after the changes), with each message's origins.
fn with_inserts(
    out: Vec<Value>,
    out_origins: &mut [Vec<Option<Origin>>],
    groups: Vec<Vec<&Insert>>,
    efforts: Option<(&StreamRequest, ThinkingLevel)>,
    turn_efforts: &HashMap<usize, ThinkingLevel>,
) -> (Vec<Value>, Origins) {
    let mut result = Vec::with_capacity(out.len());
    let mut result_origins: Origins = Vec::with_capacity(out.len());
    let mut rest = out.into_iter().enumerate();
    for group in groups {
        for insert in group {
            let before = result.len();
            push_insert(&mut result, insert.message());
            result_origins.extend((before..result.len()).map(|_| Vec::new()));
        }
        if let Some((index, message)) = rest.next() {
            // The marker goes after the tool changes of its point and before the turn it sets the effort of.
            if let Some((req, _)) = efforts
                && let Some(level) = turn_efforts.get(&index)
            {
                result.push(effort_marker(req, *level));
                result_origins.push(Vec::new());
            }
            result.push(message);
            result_origins.push(std::mem::take(&mut out_origins[index]));
        }
    }
    (result, result_origins)
}

/// Where each tool change goes: the group of changes at each point of the wire, group `g` being the point before wire
/// message `g` (the last group is the end). `user_turns[g]` says whether wire message `g` is a user turn; there are
/// `user_turns.len()` wire messages. A change goes after its anchored turn's message, or after the nearest turn before
/// that which sent something: a user turn or a run of tool results. The API takes a system turn only between a user turn
/// and an assistant turn, or at the end (`role 'system' must precede an 'assistant' message or end the array`), so a change
/// past a run of user turns goes after the last of them, before the assistant reply (or at the end when none follows).
/// A change with no anchor goes to the front, where it opens the request. Deterministic in the inputs.
fn place<'a>(
    msgs: &[Prepared],
    ends: &[Option<usize>],
    user_turns: &[bool],
    inserts: &'a [Insert],
) -> Vec<Vec<&'a Insert>> {
    let sent = user_turns.len();
    let mut groups: Vec<Vec<&Insert>> = vec![Vec::new(); sent + 1];
    for insert in inserts {
        let point = insert.at.and_then(|at| {
            (0..msgs.len().min(at + 1))
                .rev()
                .find(|&k| ends[k].is_some() && matches!(msgs[k], Prepared::User(..) | Prepared::ToolResult(_)))
                .and_then(|k| ends[k])
        });
        let group = match point {
            None => 0,
            Some(p) => (p..sent).find(|&g| !user_turns[g]).unwrap_or(sent),
        };
        groups[group].push(insert);
    }
    groups
}

/// The content of a message as blocks: an array as it is, a string as one text block.
fn blocks_of(content: &Value) -> Vec<Value> {
    match content.as_array() {
        Some(a) => a.clone(),
        None => vec![json!({"type": "text", "text": content.as_str().unwrap_or_default()})],
    }
}

/// Adds a mid-conversation system message (a tool change) to the end of `out`. This is the one place that keeps the wire
/// within the API's rule: a `system` turn follows a user turn (a prompt, or a run of tool results), so a change never
/// lands after an assistant turn. Two changes at one point are one system turn, folded into the one before it. A change with
/// no message before it opens the request as a user turn.
fn push_insert(out: &mut Vec<Value>, system: Value) {
    if out.is_empty() {
        out.push(json!({"role": "user", "content": system["content"].clone()}));
        return;
    }
    if let Some(last) = out.last_mut().filter(|last| last["role"] == "system") {
        let mut content = blocks_of(&last["content"]);
        content.extend(blocks_of(&system["content"]));
        last["content"] = json!(content);
    } else {
        out.push(system);
    }
}

/// Consecutive tool results as one user message; images of error results follow all results. With each element, its origin:
/// a result is the request message `req_msgs` gives it (its output is the result); the images after the results have none.
fn tool_results(results: &[&ToolResultMessage], sources: &[Source]) -> (Value, Vec<Option<Origin>>) {
    let mut content = Vec::new();
    let mut origins = Vec::new();
    let mut after = Vec::new();
    for (r, source) in results.iter().zip(sources) {
        let has_images = r.content.iter().any(|b| matches!(b, ContentBlock::Image(_)));
        let split = r.is_error && has_images;
        let blocks = if split {
            split_error_images(r, &mut after)
        } else {
            r.content.clone()
        };
        content.push(json!({
            "type": "tool_result",
            "tool_use_id": r.tool_call_id,
            "content": result_content(&blocks, r.is_error),
            "is_error": r.is_error,
        }));
        let nested = if split { Vec::new() } else { nested_blocks(&r.content) };
        origins.push(source.message.map(|message| Origin::Result { message, nested }));
    }
    origins.extend(std::iter::repeat_n(None, after.len()));
    content.extend(after);
    (json!({"role": "user", "content": content}), origins)
}

/// The block of a tool result each element of its nested content came from (see [`result_content`]): `None` for the
/// placeholder text the body adds. Empty when the output is one string, which has no nested element.
fn nested_blocks(blocks: &[ContentBlock]) -> Vec<Option<usize>> {
    if !blocks.iter().any(|b| matches!(b, ContentBlock::Image(_))) {
        return Vec::new();
    }
    let mut out: Vec<Option<usize>> = blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| sent_beside_images(b))
        .map(|(index, _)| Some(index))
        .collect();
    if !blocks.iter().any(has_text) {
        out.insert(0, None);
    }
    out
}

/// Pi's `splitErrorToolResultImages`: the result's images become a placeholder; a caption and the images go to
/// `after`.
fn split_error_images(r: &ToolResultMessage, after: &mut Vec<Value>) -> Vec<ContentBlock> {
    let caption = format!(
        "Images from the error result of tool call {} ({}):",
        r.tool_call_id, r.tool_name
    );
    after.push(json!({"type": "text", "text": caption}));
    let mut blocks: Vec<ContentBlock> = Vec::new();
    for b in &r.content {
        let ContentBlock::Image(img) = b else {
            blocks.push(b.clone());
            continue;
        };
        after.push(image(&img.data, &img.mime_type));
        if blocks.last().and_then(ContentBlock::as_text) != Some(ERROR_IMAGE_PLACEHOLDER) {
            blocks.push(ContentBlock::text(ERROR_IMAGE_PLACEHOLDER));
        }
    }
    blocks
}

/// Whether `block` is a text the API takes as a block: it refuses one that is empty or only whitespace.
fn has_text(block: &ContentBlock) -> bool {
    block.as_text().is_some_and(|text| !text.trim().is_empty())
}

/// Whether a block of a result with images is sent: an image, or a text that says something.
fn sent_beside_images(block: &ContentBlock) -> bool {
    has_text(block) || matches!(block, ContentBlock::Image(_))
}

/// Pi's `convertContentBlocks`: text only as one string, else blocks (with a text block first if none). Two results the API
/// refuses are sent in a form it takes: an error with no text (`content cannot be empty if is_error is true`) says so, and
/// an empty text beside an image is left out.
fn result_content(blocks: &[ContentBlock], is_error: bool) -> Value {
    if !blocks.iter().any(|b| matches!(b, ContentBlock::Image(_))) {
        let text = spidair_types::blocks_text(blocks);
        return if is_error && text.trim().is_empty() {
            json!(NO_ERROR_TEXT)
        } else {
            json!(text)
        };
    }
    let mut out: Vec<Value> = blocks
        .iter()
        .filter(|b| sent_beside_images(b))
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(json!({"type": "text", "text": t.text})),
            ContentBlock::Image(i) => Some(image(&i.data, &i.mime_type)),
            _ => None,
        })
        .collect();
    if !blocks.iter().any(has_text) {
        out.insert(0, json!({"type": "text", "text": "(see attached image)"}));
    }
    Value::Array(out)
}

/// The assistant message as the API takes it, with the index in `a`'s content of each of its blocks.
fn assistant(a: &AssistantMessage, opts: &Opts) -> Option<(Value, Vec<usize>)> {
    let mut blocks = Vec::new();
    let mut from = Vec::new();
    for (index, b) in a.content.iter().enumerate() {
        let before = blocks.len();
        match b {
            ContentBlock::Text(t) if !t.text.trim().is_empty() => blocks.push(json!({"type": "text", "text": t.text})),
            ContentBlock::Thinking(t) if t.redacted == Some(true) => {
                blocks.push(json!({"type": "redacted_thinking", "data": t.thinking_signature}));
            }
            ContentBlock::Thinking(t) => {
                let sig = t.thinking_signature.as_deref().filter(|s| !s.trim().is_empty());
                match sig {
                    _ if t.thinking.trim().is_empty() && sig.is_none() => {}
                    Some(sig) => blocks.push(json!({"type": "thinking", "thinking": t.thinking, "signature": sig})),
                    None if opts.allow_empty_signature => {
                        blocks.push(json!({"type": "thinking", "thinking": t.thinking, "signature": ""}));
                    }
                    None => blocks.push(json!({"type": "text", "text": t.thinking})),
                }
            }
            ContentBlock::ToolCall(c) => {
                let name = if opts.oauth {
                    to_claude_code_name(&c.name)
                } else {
                    c.name.clone()
                };
                blocks.push(json!({"type": "tool_use", "id": c.id, "name": name, "input": c.arguments}));
            }
            _ => {}
        }
        from.extend(std::iter::repeat_n(index, blocks.len() - before));
    }
    (!blocks.is_empty()).then(|| (json!({"role": "assistant", "content": blocks}), from))
}

/// Puts the cache breakpoints on the last message when it is the user's or a tool change's (Pi marks both, so a tool that
/// arrives as a block is inside the cached prefix). A tool change at the end is also marked together with the user turn
/// before it: the next prompt of the run goes between them (a system turn only ends the array after a user turn), so the
/// prefix through that user turn is the same on the next request and is still read from the cache.
fn mark_last(messages: &mut [Value], cc: &Value) {
    // The effort marker at the end is not the turn the breakpoint belongs to: the request's last content turn is.
    let Some(last) = messages.iter().rposition(|m| !is_effort_marker(m)) else {
        return;
    };
    let mut marked = vec![last];
    if messages[last]["role"] == "system" {
        marked.extend(messages[..last].iter().rposition(|m| m["role"] == "user"));
    }
    for i in marked {
        mark_turn(&mut messages[i], cc);
    }
}

/// A directive-only system turn (an effort marker): no content, the effort in `output_config`.
fn is_effort_marker(message: &Value) -> bool {
    message["role"] == "system" && message.get("output_config").is_some()
}

/// Puts a cache breakpoint on the last block of a user or system turn (other turns are not marked).
fn mark_turn(turn: &mut Value, cc: &Value) {
    if !matches!(turn["role"].as_str(), Some("user" | "system")) {
        return;
    }
    let last = turn;
    if let Some(text) = last["content"].as_str() {
        last["content"] = json!([{"type": "text", "text": text, "cache_control": cc}]);
    } else if let Some(block) = last["content"].as_array_mut().and_then(|b| b.last_mut()).filter(|b| {
        matches!(
            b["type"].as_str(),
            Some("text" | "image" | "tool_result" | "tool_addition" | "tool_removal")
        )
    }) {
        block["cache_control"] = cc.clone();
    }
}

/// An open content block, by Anthropic's block index.
#[derive(Clone)]
struct Open {
    index: u64,
    content: usize,
    kind: Kind,
    /// Tool arguments or thinking signature so far.
    buf: String,
}

#[derive(Clone, PartialEq)]
enum Kind {
    Text,
    Thinking { redacted: bool },
    Tool { id: String, name: String },
}

/// Turns Anthropic SSE events into assistant events.
#[derive(Clone)]
pub(crate) struct Stream {
    oauth: bool,
    tools: Vec<String>,
    open: Vec<Open>,
    blocks: usize,
    started: bool,
    stopped: bool,
}

impl Stream {
    pub(crate) fn new(oauth: bool, tools: Vec<String>) -> Self {
        Self {
            oauth,
            tools,
            open: Vec::new(),
            blocks: 0,
            started: false,
            stopped: false,
        }
    }

    fn block_start(&mut self, ev: &Value, cx: &mut Cx) {
        let index = ev["index"].as_u64().unwrap_or_default();
        let b = &ev["content_block"];
        let content_index = self.blocks;
        let str_of = |k: &str| b[k].as_str().unwrap_or_default().to_owned();
        let (kind, buf, start, initial) = match b["type"].as_str() {
            Some("text") => (
                Kind::Text,
                String::new(),
                AssistantEvent::TextStart { content_index },
                str_of("text"),
            ),
            Some("thinking") => (
                Kind::Thinking { redacted: false },
                str_of("signature"),
                AssistantEvent::ThinkingStart { content_index },
                str_of("thinking"),
            ),
            Some("redacted_thinking") => (
                Kind::Thinking { redacted: true },
                str_of("data"),
                AssistantEvent::ThinkingStart { content_index },
                "[Reasoning redacted]".to_owned(),
            ),
            Some("tool_use") => {
                let name = if self.oauth {
                    from_claude_code_name(&str_of("name"), &self.tools)
                } else {
                    str_of("name")
                };
                let id = str_of("id");
                let start = AssistantEvent::ToolCallStart {
                    content_index,
                    id: id.clone(),
                    name: name.clone(),
                };
                (Kind::Tool { id, name }, String::new(), start, String::new())
            }
            _ => return,
        };
        self.blocks += 1;
        cx.emit(start);
        if !initial.is_empty() {
            delta(&kind, content_index, initial, cx);
        }
        self.open.push(Open {
            index,
            content: content_index,
            kind,
            buf,
        });
    }

    fn block_delta(&mut self, ev: &Value, cx: &mut Cx) {
        let index = ev["index"].as_u64().unwrap_or_default();
        let Some(open) = self.open.iter_mut().find(|o| o.index == index) else {
            return;
        };
        let d = &ev["delta"];
        let text = |k: &str| d[k].as_str().unwrap_or_default().to_owned();
        match (d["type"].as_str(), &open.kind) {
            (Some("text_delta"), Kind::Text) => delta(&open.kind, open.content, text("text"), cx),
            (Some("thinking_delta"), Kind::Thinking { .. }) => delta(&open.kind, open.content, text("thinking"), cx),
            (Some("input_json_delta"), Kind::Tool { .. }) => {
                let json = text("partial_json");
                open.buf.push_str(&json);
                delta(&open.kind, open.content, json, cx);
            }
            (Some("signature_delta"), Kind::Thinking { .. }) => open.buf.push_str(&text("signature")),
            _ => {}
        }
    }

    fn block_stop(&mut self, ev: &Value, cx: &mut Cx) {
        let index = ev["index"].as_u64().unwrap_or_default();
        let Some(pos) = self.open.iter().position(|o| o.index == index) else {
            return;
        };
        let Open {
            content: content_index,
            kind,
            buf,
            ..
        } = self.open.remove(pos);
        cx.emit(match kind {
            Kind::Text => AssistantEvent::TextEnd {
                content_index,
                text_signature: None,
            },
            Kind::Thinking { redacted } => AssistantEvent::ThinkingEnd {
                content_index,
                thinking_signature: Some(buf),
                redacted: redacted.then_some(true),
            },
            Kind::Tool { id, name } => {
                let (arguments, error) = parse_arguments(&buf);
                let mut tool_call = ToolCall::new(id, name, arguments);
                tool_call.arguments_error = error;
                AssistantEvent::ToolCallEnd {
                    content_index,
                    tool_call,
                }
            }
        });
    }

    fn message_start(ev: &Value, cx: &mut Cx) {
        let m = &ev["message"];
        let model = cx.model().id.clone();
        let msg = cx.msg();
        msg.response_id = m["id"].as_str().map(str::to_owned);
        msg.response_model = m["model"].as_str().filter(|r| *r != model).map(str::to_owned);
        let mut usage = Usage {
            cache_write_1h: Some(0),
            ..Usage::default()
        };
        apply_usage(&mut usage, &m["usage"]);
        cx.usage(usage);
    }

    fn message_delta(ev: &Value, cx: &mut Cx) -> Result<(), String> {
        if let Some(raw) = ev["delta"]["stop_reason"].as_str() {
            let (reason, error) = match raw {
                "end_turn" | "pause_turn" | "stop_sequence" => (StopReason::Stop, None),
                "max_tokens" => (StopReason::Length, None),
                "tool_use" => (StopReason::ToolUse, None),
                "refusal" => {
                    let why = ev["delta"]["stop_details"]["explanation"].as_str();
                    let why = why
                        .filter(|s| !s.is_empty())
                        .unwrap_or("The model refused to complete the request");
                    (StopReason::Error, Some(why.to_owned()))
                }
                "sensitive" => (StopReason::Error, Some("Provider stopped with: sensitive".to_owned())),
                other => return Err(format!("Unhandled stop reason: {other}")),
            };
            cx.stop(raw, reason, error);
        }
        let mut usage = cx.msg().usage.clone();
        apply_usage(&mut usage, &ev["usage"]);
        cx.usage(usage);
        Ok(())
    }
}

fn delta(kind: &Kind, content_index: usize, delta: String, cx: &mut Cx) {
    cx.emit(match kind {
        Kind::Text => AssistantEvent::TextDelta { content_index, delta },
        Kind::Thinking { .. } => AssistantEvent::ThinkingDelta { content_index, delta },
        Kind::Tool { .. } => AssistantEvent::ToolCallDelta { content_index, delta },
    });
}

/// Copies the token counts present in an Anthropic `usage` object.
fn apply_usage(u: &mut Usage, v: &Value) {
    let get = |k: &str| v.get(k).and_then(Value::as_u64);
    for (key, field) in [
        ("input_tokens", &mut u.input),
        ("output_tokens", &mut u.output),
        ("cache_read_input_tokens", &mut u.cache_read),
        ("cache_creation_input_tokens", &mut u.cache_write),
    ] {
        if let Some(n) = get(key) {
            *field = n;
        }
    }
    if let Some(n) = v["cache_creation"]["ephemeral_1h_input_tokens"].as_u64() {
        u.cache_write_1h = Some(n);
    }
    if let Some(n) = v["output_tokens_details"]["thinking_tokens"].as_u64() {
        u.reasoning = Some(n);
    }
    u.total_tokens = u.input + u.output + u.cache_read + u.cache_write;
}

impl Handler for Stream {
    fn on_event(&mut self, ev: SseEvent, cx: &mut Cx) -> Result<(), String> {
        let name = ev.event.as_deref().unwrap_or_default();
        if name == "error" {
            return Err(ev.data);
        }
        if !name.starts_with("message_") && !name.starts_with("content_block_") {
            return Ok(());
        }
        let v: Value = serde_json::from_str(&ev.data)
            .map_err(|e| format!("Could not parse Anthropic SSE event {name}: {e}; data={}", ev.data))?;
        match v["type"].as_str().unwrap_or(name) {
            "message_start" => {
                self.started = true;
                Self::message_start(&v, cx);
            }
            "content_block_start" => self.block_start(&v, cx),
            "content_block_delta" => self.block_delta(&v, cx),
            "content_block_stop" => self.block_stop(&v, cx),
            "message_delta" => Self::message_delta(&v, cx)?,
            "message_stop" => self.stopped = true,
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, cx: &mut Cx) -> Result<(), String> {
        if self.started && !self.stopped {
            return Err("Anthropic stream ended before message_stop".to_owned());
        }
        let msg = cx.msg();
        match msg.stop_reason {
            StopReason::Pending => Err("Anthropic stream ended without a stop reason".to_owned()),
            StopReason::Error | StopReason::Aborted => Err(msg
                .error_message
                .clone()
                .unwrap_or_else(|| "An unknown error occurred".to_owned())),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorded;
    use proptest::prelude::*;
    use spidair_types::{
        ConstrainedSampling, Message, Model, Secret, StrictMode, ThinkingContent, ToolAnchor, ToolCall, ToolDef,
        UserMessage,
    };

    fn model() -> Model {
        Model {
            id: "claude-x".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com/".into(),
            reasoning: true,
            context_window: 200_000,
            max_tokens: 64_000,
            ..Model::default()
        }
    }

    #[test]
    fn a_trailing_system_turn_moves_the_cache_marker_to_the_user_turn_before_it() {
        let cc = json!({"type": "ephemeral"});
        let mut plain = vec![
            json!({"role": "user", "content": "a"}),
            json!({"role": "assistant", "content": "x"}),
            json!({"role": "user", "content": "b"}),
        ];
        mark_last(&mut plain, &cc);
        assert!(
            !plain[1].to_string().contains("cache_control"),
            "the assistant turn is not marked"
        );
        assert!(
            plain[2].to_string().contains("cache_control"),
            "the last user turn is marked"
        );
        let mut trailing = vec![
            json!({"role": "user", "content": "a"}),
            json!({"role": "assistant", "content": "x"}),
            json!({"role": "user", "content": "b"}),
            json!({"role": "system", "content": "tool change"}),
        ];
        mark_last(&mut trailing, &cc);
        assert!(
            trailing[2].to_string().contains("cache_control"),
            "the user turn before the system turn is marked"
        );
        assert!(
            !trailing[1].to_string().contains("cache_control"),
            "the assistant turn is not marked"
        );
    }

    /// A refusal names an element of the body, and the repair replaces the block it is traced back to: in the request's
    /// numbering, also where the transform moved a result, put words in front of one, or put one text for two images.
    #[test]
    fn a_body_element_is_traced_to_the_request_message_and_block_it_is() {
        let call = AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new("t1", "shot", json!({})))],
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        let result = |id: &str, blocks: Vec<ContentBlock>| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "shot".into(),
                content: blocks,
                ..ToolResultMessage::default()
            })
        };
        let image = || ContentBlock::image("AAAA", "image/png");
        let origins = |messages: Vec<Message>, model: Model| {
            let req = StreamRequest {
                model,
                messages,
                ..StreamRequest::default()
            };
            let (prepared, _, sources) = transform_marked(&req, &normalize_id);
            let opts = Opts {
                oauth: false,
                cache: None,
                allow_empty_signature: false,
            };
            super::messages(&req, &prepared, &sources, &opts, &[], None).1
        };
        let block = |message, block| Some(Origin::Block { message, block });

        // A late result: it goes where its call's made-up one was, before the user message that came in between.
        let late = origins(
            vec![
                Message::Assistant(call),
                Message::User(UserMessage::new("meanwhile")),
                result("t1", vec![ContentBlock::text("done")]),
            ],
            model(),
        );
        assert!(
            matches!(late[1][0], Some(Origin::Result { message: 2, .. })),
            "{late:?}"
        );
        assert_eq!(late[2], [block(1, 0)]);

        // A result without a call: the first element is our own words.
        let orphan = origins(vec![result("gone", vec![image(), ContentBlock::text("x")])], model());
        assert_eq!(orphan[0], [None, block(0, 0), block(0, 1)]);

        // A model that takes no images: one text stands for the two, and the text after them is still block 2.
        let mut blind = model();
        blind.input = vec![spidair_types::InputModality::Text];
        let seen = origins(
            vec![Message::User(UserMessage::new(vec![
                image(),
                image(),
                ContentBlock::text("what is this"),
            ]))],
            blind,
        );
        assert_eq!(seen[0], [block(0, 0), block(0, 2)]);
    }

    /// The one `tool_result` of a result with `content`, and the origin of each element of its content.
    fn sent_result(content: Vec<ContentBlock>, is_error: bool) -> (Value, Vec<Option<usize>>) {
        let result = ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "shot".into(),
            content,
            is_error,
            ..ToolResultMessage::default()
        };
        let (turn, origins) = tool_results(&[&result], &[Source::of(0)]);
        let nested = match &origins[0] {
            Some(Origin::Result { nested, .. }) => nested.clone(),
            other => panic!("a result's origin: {other:?}"),
        };
        (turn["content"][0]["content"].clone(), nested)
    }

    #[test]
    fn an_error_result_without_text_is_sent_with_a_text_and_a_silent_success_stays_empty() {
        assert_eq!(sent_result(Vec::new(), true).0, json!("(no tool output)"));
        assert_eq!(
            sent_result(vec![ContentBlock::text("")], true).0,
            json!("(no tool output)")
        );
        assert_eq!(
            sent_result(vec![ContentBlock::text(""), ContentBlock::text(" ")], true).0,
            json!("(no tool output)"),
            "two empty texts are joined with a newline"
        );
        assert_eq!(
            sent_result(vec![ContentBlock::text("")], false).0,
            json!(""),
            "the API takes it"
        );
        assert_eq!(
            sent_result(vec![ContentBlock::text("no such file")], true).0,
            json!("no such file")
        );
    }

    #[test]
    fn an_empty_text_beside_an_image_is_left_out_and_the_origins_follow() {
        let shot = || ContentBlock::image("QUJD", "image/png");
        let (content, nested) = sent_result(
            vec![ContentBlock::text(" \n"), shot(), ContentBlock::text("a page")],
            false,
        );
        assert_eq!(content.as_array().map(Vec::len), Some(2), "{content}");
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[1]["text"], "a page");
        assert_eq!(nested, [Some(1), Some(2)]);
        let (content, nested) = sent_result(vec![ContentBlock::text(""), shot()], false);
        assert_eq!(content[0]["text"], "(see attached image)");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(nested, [None, Some(1)]);
    }

    #[test]
    fn a_level_change_without_mid_convo_effort_moves_only_the_level_field() {
        // Budget and adaptive thinking have no cache-safe switch: a level that reaches the wire moves the one field that
        // carries it, and nothing else.
        for (adaptive, field, high, low) in [
            (false, "/thinking/budget_tokens", json!(16384), json!(2048)),
            (true, "/output_config/effort", json!("high"), json!("low")),
        ] {
            let mut req = StreamRequest::new(model());
            if adaptive {
                req.model.compat = Some(json!({"forceAdaptiveThinking": true}));
            }
            req.system_prompt = "be brief".into();
            req.thinking = ThinkingLevel::High;
            req.messages = recorded::thinking_history(&req.model);
            let auth = Auth::ApiKey(Secret("k".into()));
            let (mut previous, _) = body(&req, &auth);
            req.messages.push(recorded::answer(&req.model, "six"));
            req.messages.push(recorded::changed_turn("then 4 + 4?"));
            req.thinking = ThinkingLevel::Low;
            let (next, _) = body(&req, &auth);
            assert_eq!(previous.pointer(field), Some(&high));
            assert_eq!(next.pointer(field), Some(&low));
            *previous.pointer_mut(field).expect("the level field") = low;
            recorded::assert_bytes_before_new_message_identical(&previous, &next, "messages");
        }
    }

    /// A model that takes mid-conversation effort (`supportsMidConvoEffort`), as the catalogue declares it.
    fn mid_convo_model() -> Model {
        let mut model = model();
        model.compat = Some(json!({"supportsMidConvoEffort": true}));
        model
    }

    /// An answer of `model` made at `level` (its thinking level as the engine records it).
    fn answer_at(model: &Model, text: &str, level: ThinkingLevel) -> Message {
        let mut message = recorded::answer(model, text);
        if let Message::Assistant(a) = &mut message {
            a.thinking_level = Some(level.as_str().to_owned());
        }
        message
    }

    /// The request without its cache markers, which move with every request and are not content.
    fn without_markers_of(mut value: Value) -> Value {
        recorded::without_cache_markers(&mut value);
        value
    }

    #[test]
    fn a_level_change_on_a_mid_convo_model_moves_only_the_final_directive() {
        // medium, then high, then low: each request keeps every byte of the previous one before its final directive, and
        // that directive becomes the marker of the reply the previous request produced.
        let auth = Auth::ApiKey(Secret("k".into()));
        let mut req = StreamRequest::new(mid_convo_model());
        req.system_prompt = "be brief".into();
        let mut conversation: Vec<Message> = vec![UserMessage::new("what is 2 + 2?").into()];
        let mut previous: Option<Value> = None;
        for (n, level) in [ThinkingLevel::Medium, ThinkingLevel::High, ThinkingLevel::Low]
            .into_iter()
            .enumerate()
        {
            req.thinking = level;
            req.messages = conversation.clone();
            let (next, _) = body(&req, &auth);
            let next = without_markers_of(next);
            let expected = effort(&req, level);
            assert_eq!(
                next["messages"].as_array().unwrap().last().unwrap(),
                &json!({"role": "system", "content": [], "output_config": {"effort": expected}}),
                "request {n}: the final directive is the active effort"
            );
            if let Some(previous) = &previous {
                let mut fields = previous.as_object().unwrap().clone();
                let mut next_fields = next.as_object().unwrap().clone();
                let (before, after) = (
                    fields.remove("messages").unwrap(),
                    next_fields.remove("messages").unwrap(),
                );
                assert_eq!(fields, next_fields, "request {n}: every field other than the messages");
                let before = before.as_array().unwrap();
                let after = after.as_array().unwrap();
                assert_eq!(
                    &after[..before.len()],
                    before.as_slice(),
                    "request {n}: the messages before the previous final directive are identical, and so is that directive (now the marker of the reply before it)"
                );
            }
            previous = Some(next);
            conversation.push(answer_at(&req.model, &format!("answer {n}"), level));
            conversation.push(UserMessage::new(format!("question {n}?")).into());
        }
    }

    #[test]
    fn a_mid_convo_request_sends_the_adaptive_thinking_a_constant_effort_and_a_marker_per_reply() {
        let auth = Auth::ApiKey(Secret("k".into()));
        let mut req = StreamRequest::new(mid_convo_model());
        req.thinking = ThinkingLevel::High;
        req.messages = vec![
            UserMessage::new("q1").into(),
            answer_at(&req.model, "a1", ThinkingLevel::Medium),
            UserMessage::new("q2").into(),
        ];
        let (v, _) = body(&req, &auth);
        assert_eq!(
            v["thinking"],
            json!({"type": "adaptive", "display": "summarized", "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
        );
        assert_eq!(
            v["output_config"],
            json!({"effort": "low"}),
            "the top-level effort is constant"
        );
        let messages = v["messages"].as_array().unwrap();
        let marker = |effort: &str| json!({"role": "system", "content": [], "output_config": {"effort": effort}});
        assert_eq!(
            messages[1],
            marker("medium"),
            "the reply made at medium is marked before it"
        );
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[4], marker("high"), "the active effort ends the request");
        assert_eq!(messages.len(), 5);
        assert!(
            !v.to_string().contains("[reasoning effort"),
            "no text directive on this model"
        );
    }

    /// The level a reply was made at is the level sent: clamped when the model cannot take the asked one. A reply
    /// recorded `off` on a model whose lowest level is `low` carries the `low` marker of the request that asked for it.
    #[test]
    fn a_reply_made_at_a_clamped_level_keeps_the_marker_of_the_level_sent() {
        let auth = Auth::ApiKey(Secret("k".into()));
        let mut model = mid_convo_model();
        model.thinking_level_map = Some(
            [("off".to_owned(), None), ("minimal".to_owned(), None)]
                .into_iter()
                .collect(),
        );
        let mut first = StreamRequest::new(model.clone());
        first.thinking = ThinkingLevel::Off;
        first.messages = vec![UserMessage::new("what is 2 + 2?").into()];
        let (v1, _) = body(&first, &auth);
        let final_marker = v1["messages"]
            .as_array()
            .unwrap()
            .last()
            .cloned()
            .expect("the effort marker");
        assert_eq!(
            final_marker["output_config"],
            json!({"effort": "low"}),
            "the clamped level was sent"
        );
        let mut second = first;
        second.messages.push(answer_at(&model, "4", ThinkingLevel::Off));
        second.messages.push(UserMessage::new("and 4 + 4?").into());
        let (v2, _) = body(&second, &auth);
        assert_eq!(
            v2["messages"][1], final_marker,
            "the answer made at the clamped level is marked with the level the request sent"
        );
    }

    #[test]
    fn a_reply_of_another_provider_or_api_gets_no_effort_marker() {
        // Its level was never sent as a marker to this provider.
        for (provider, api) in [("opencode", "anthropic-messages"), ("anthropic", "openai-responses")] {
            let mut req = StreamRequest::new(mid_convo_model());
            req.thinking = ThinkingLevel::High;
            let mut other = mid_convo_model();
            other.provider = provider.into();
            other.api = api.into();
            req.messages = vec![
                UserMessage::new("q1").into(),
                answer_at(&other, "a1", ThinkingLevel::Medium),
                UserMessage::new("q2").into(),
            ];
            let (v, _) = body(&req, &Auth::ApiKey(Secret("k".into())));
            assert_eq!(
                roles(&v),
                ["user", "assistant", "user", "system"],
                "{provider} {api}: only the request's own marker"
            );
        }
    }

    #[test]
    fn a_tool_loaded_after_a_tool_result_is_declared_after_it_and_cached_before_the_effort_marker() {
        let mut compat = native_compat();
        compat["supportsMidConvoEffort"] = json!(true);
        let changes = ToolChanges::default();
        let mut req = req_with(Some(compat), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        req.thinking = ThinkingLevel::High;
        let _ = session_body(&req, &changes);
        let mut call = assistant_text("Looking.");
        if let Message::Assistant(a) = &mut call {
            a.content
                .push(ContentBlock::ToolCall(ToolCall::new("t1", "read", json!({}))));
        }
        req.messages.push(call);
        req.messages.push(
            ToolResultMessage {
                tool_call_id: "t1".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::text("found")],
                ..ToolResultMessage::default()
            }
            .into(),
        );
        req.tools.push(tool("web_search", "searches"));
        let (v, _, _) = session_body(&req, &changes);
        assert_eq!(roles(&v), ["user", "assistant", "user", "system", "system"], "{v}");
        let change = &v["messages"][3]["content"];
        assert!(change.to_string().contains("web_search"), "{v}");
        assert_eq!(v["messages"][4]["output_config"]["effort"], "high");
        // The next request reads the cache up to here: both the result and the change after it are marked.
        assert_eq!(v["messages"][2]["content"][0]["cache_control"]["type"], "ephemeral");
        let last = change.as_array().and_then(|c| c.last()).expect("the change");
        assert_eq!(last["cache_control"]["type"], "ephemeral", "{v}");
    }

    #[test]
    fn only_a_mid_convo_model_sends_the_mid_conversation_betas() {
        let auth = Auth::ApiKey(Secret("k".into()));
        let betas = [
            "mid-conversation-output-config-2026-07-01",
            "thinking-binding-controls-2026-08-01",
        ];
        let (_, http) = body(&StreamRequest::new(mid_convo_model()), &auth);
        for beta_name in betas {
            assert!(beta(&http).contains(beta_name), "{beta_name} on a mid-convo model");
        }
        let (_, http) = body(&StreamRequest::new(model()), &auth);
        for beta_name in betas {
            assert!(
                !beta(&http).contains(beta_name),
                "{beta_name} on a model without mid-convo effort"
            );
        }
    }

    #[test]
    fn thinking_off_on_a_mid_convo_model_sends_no_markers_and_no_effort() {
        let auth = Auth::ApiKey(Secret("k".into()));
        let mut req = StreamRequest::new(mid_convo_model());
        req.thinking = ThinkingLevel::Off;
        req.messages = vec![
            UserMessage::new("q1").into(),
            answer_at(&req.model, "a1", ThinkingLevel::High),
        ];
        let (v, _) = body(&req, &auth);
        assert_eq!(v["thinking"], json!({"type": "disabled"}));
        assert!(v.get("output_config").is_none());
        assert!(v["messages"].as_array().unwrap().iter().all(|m| m["role"] != "system"));
    }

    fn body(req: &StreamRequest, auth: &Auth) -> (Value, HttpRequest) {
        let (http, _, _) = build(req, auth, false, &Control::default(), &ToolChanges::default(), false).unwrap();
        (serde_json::from_slice(&http.body).unwrap(), http)
    }

    #[test]
    fn oauth_request_has_identity_tool_names_and_bearer() {
        let mut req = StreamRequest::new(model());
        req.system_prompt = "be brief".into();
        req.tools = vec![ToolDef {
            name: "read".into(),
            description: "Read".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "$defs": {}}),
            ..Default::default()
        }];
        req.messages = vec![
            UserMessage::new("hi").into(),
            AssistantMessage {
                content: vec![ContentBlock::ToolCall(ToolCall::new(
                    "t1",
                    "read",
                    json!({"path": "a"}),
                ))],
                api: "anthropic-messages".into(),
                provider: "anthropic".into(),
                model: "claude-x".into(),
                stop_reason: StopReason::ToolUse,
                ..AssistantMessage::default()
            }
            .into(),
        ];
        let (v, http) = body(&req, &Auth::Bearer(Secret("tok".into()).into()));
        assert_eq!(http.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(http.headers["authorization"], "Bearer tok");
        assert_eq!(http.headers["x-app"], "cli");
        assert_eq!(http.headers["anthropic-beta"], "claude-code-20250219,oauth-2025-04-20");
        assert_eq!(v["system"][0]["text"], CLAUDE_CODE_IDENTITY);
        assert_eq!(
            v["system"][1]["text"], "\n\nbe brief",
            "the prompt block starts a new paragraph after the identity sentence"
        );
        assert_eq!(v["tools"][0]["name"], "Read");
        assert_eq!(v["tools"][0]["input_schema"]["$defs"], json!({}));
        assert_eq!(v["messages"][1]["content"][0]["name"], "Read");
        // the orphaned call gets an error result, which carries the cache breakpoint
        let last = &v["messages"][2]["content"][0];
        assert_eq!(
            (last["is_error"].clone(), last["content"].clone()),
            (json!(true), json!("No result provided"))
        );
        assert_eq!(last["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(v["thinking"], json!({"type": "disabled"}));
        let s = Stream::new(true, vec!["read".into()]);
        assert_eq!(from_claude_code_name("Read", &s.tools), "read");
        assert_eq!(from_claude_code_name("Other", &s.tools), "Other");
    }

    /// The bodies of budget-thinking requests for one model limit and context window, over every level and request
    /// limit. Each keeps the rule: a budget of at least 1024 and below `max_tokens`, or no thinking when there is no room.
    fn assert_budget_bounds(model_max: u64, window: u64) {
        for level in [
            ThinkingLevel::Minimal,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
        ] {
            for base in [None, Some(500), Some(4000)] {
                assert_budget_case(model_max, window, level, base);
            }
        }
    }

    fn assert_budget_case(model_max: u64, window: u64, level: ThinkingLevel, base: Option<u64>) {
        let mut req = StreamRequest::new(model());
        req.model.max_tokens = model_max;
        req.model.context_window = window;
        req.thinking = level;
        req.max_tokens = base;
        req.overflow_recovery = true;
        let case = format!("({model_max}/{window}/{level:?}/{base:?})");
        // a window with no room for the answer's floor is refused as a context overflow: no body to check
        if let Some(body) = budget_body(&req) {
            assert_within_budget_bounds(&body, level, &case);
        }
    }

    /// The body of `req`, or `None` when the window leaves no room for the answer's floor (a context overflow).
    fn budget_body(req: &StreamRequest) -> Option<Value> {
        match build(req, &key(), false, &Control::default(), &ToolChanges::default(), false) {
            Ok((http, _, _)) => Some(serde_json::from_slice(&http.body).unwrap()),
            Err(spidair_types::Error::Config(message)) if message.contains("context window exceeded") => None,
            Err(other) => panic!("unexpected error {other:?}"),
        }
    }

    /// One request body's thinking against the budget rule (see [`assert_budget_bounds`]).
    fn assert_within_budget_bounds(v: &Value, level: ThinkingLevel, case: &str) {
        let max = v["max_tokens"].as_u64().unwrap();
        let Some(t) = v.get("thinking") else {
            assert!(
                max <= 1024 || level == ThinkingLevel::Off,
                "thinking dropped with room for it: max {max} {case}"
            );
            return;
        };
        let budget = t["budget_tokens"].as_u64().unwrap();
        assert!(budget >= 1024, "budget {budget} under the API minimum {case}");
        assert!(budget < max, "budget {budget} not below max_tokens {max} {case}");
    }

    #[test]
    fn budget_thinking_is_within_the_api_bounds_or_absent() {
        for model_max in [900, 1000, 1024, 1500, 2000, 2049, 4096, 8192, 64_000] {
            for window in [4096, 8192, 32_768, 200_000] {
                assert_budget_bounds(model_max, window);
            }
        }
    }

    #[test]
    fn thinking_modes() {
        let mut req = StreamRequest::new(model());
        req.thinking = ThinkingLevel::Medium;
        req.max_tokens = Some(4000);
        req.temperature = Some(0.5);
        let (v, http) = body(&req, &Auth::ApiKey(Secret("k".into())));
        assert_eq!(http.headers["x-api-key"], "k");
        assert_eq!(v["thinking"]["budget_tokens"], 8192);
        assert_eq!(v["max_tokens"], 12192);
        assert!(v.get("temperature").is_none());
        assert_eq!(http.headers["anthropic-beta"], "interleaved-thinking-2025-05-14");
    }

    #[test]
    fn adaptive_and_off() {
        let mut req = StreamRequest::new(model());
        req.temperature = Some(0.5);
        req.model.compat = Some(json!({"forceAdaptiveThinking": true}));
        req.model.thinking_level_map = Some([("xhigh".to_owned(), Some("xhigh".to_owned()))].into());
        req.thinking = ThinkingLevel::Xhigh;
        let (v, http) = body(&req, &Auth::ApiKey(Secret("k".into())));
        assert_eq!(v["thinking"], json!({"type": "adaptive", "display": "summarized"}));
        assert_eq!(v["output_config"], json!({"effort": "xhigh"}));
        assert!(http.headers.get("anthropic-beta").is_none());
        req.thinking = ThinkingLevel::Minimal;
        assert_eq!(
            body(&req, &Auth::ApiKey(Secret("k".into()))).0["output_config"]["effort"],
            "low"
        );
        req.thinking = ThinkingLevel::Off;
        req.model.reasoning = false;
        let (v, _) = body(&req, &Auth::ApiKey(Secret("k".into())));
        assert_eq!(v["temperature"], 0.5);
        assert!(v.get("thinking").is_none());
    }

    #[test]
    fn small_output_limit_and_long_cache() {
        let mut req = StreamRequest::new(model());
        req.max_tokens = Some(4000);
        req.model.compat = Some(json!({"supportsLongCacheRetention": false}));
        req.model.max_tokens = 2000;
        req.thinking = ThinkingLevel::High;
        req.system_prompt = "be brief".into();
        let (http, _, _) = build(
            &req,
            &Auth::ApiKey(Secret("k".into())),
            true,
            &Control::default(),
            &ToolChanges::default(),
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        assert_eq!(
            v["system"][0]["cache_control"],
            json!({"type": "ephemeral"}),
            "no 1h ttl on a model without long retention"
        );
        assert_eq!(v["thinking"]["budget_tokens"], 1024);
        assert_eq!(v["max_tokens"], 2000);
        req.model.compat = None;
        let (http, _, _) = build(
            &req,
            &Auth::ApiKey(Secret("sk-ant-oat-1".into())),
            true,
            &Control::default(),
            &ToolChanges::default(),
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        assert_eq!(v["system"][0]["cache_control"]["ttl"], "1h");
        assert_eq!(http.headers["authorization"], "Bearer sk-ant-oat-1");
    }

    const READ_INPUT: &str = include_str!("../tests/fixtures/strict/read.input.json");
    const READ_STRICT: &str = include_str!("../tests/fixtures/strict/read.strict.json");
    const BASH_INPUT: &str = include_str!("../tests/fixtures/strict/bash.input.json");
    const BASH_STRICT: &str = include_str!("../tests/fixtures/strict/bash.strict.json");
    const EDIT_INPUT: &str = include_str!("../tests/fixtures/strict/edit.input.json");
    const EDIT_STRICT: &str = include_str!("../tests/fixtures/strict/edit.strict.json");
    const WRITE_INPUT: &str = include_str!("../tests/fixtures/strict/write.input.json");
    const WRITE_STRICT: &str = include_str!("../tests/fixtures/strict/write.strict.json");

    fn parse_json(text: &str) -> Value {
        serde_json::from_str(text).expect("fixture is valid JSON")
    }

    /// `required` in Pi's property order; the workspace map keeps keys sorted, so compare `required` as a set.
    fn sort_required(v: &mut Value) {
        match v {
            Value::Object(map) => map.iter_mut().for_each(|(key, child)| {
                if key == "required"
                    && let Some(names) = child.as_array_mut()
                {
                    names.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                }
                sort_required(child);
            }),
            Value::Array(items) => items.iter_mut().for_each(sort_required),
            _ => {}
        }
    }

    /// A Prefer/Require tool with the schema of a Pi fixture input.
    fn strict_tool(name: &str, input: &str, mode: StrictMode) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: format!("{name} tool"),
            parameters: parse_json(input),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema { strict: mode }),
        }
    }

    /// The four Pi tools, as Prefer tools built from the golden fixture inputs.
    fn pi_tools() -> Vec<ToolDef> {
        vec![
            strict_tool("read", READ_INPUT, StrictMode::Prefer),
            strict_tool("bash", BASH_INPUT, StrictMode::Prefer),
            strict_tool("edit", EDIT_INPUT, StrictMode::Prefer),
            strict_tool("write", WRITE_INPUT, StrictMode::Prefer),
        ]
    }

    fn req_with(compat: Option<Value>, tools: Vec<ToolDef>) -> StreamRequest {
        let mut req = StreamRequest::new(model());
        req.model.compat = compat;
        req.tools = tools;
        req.messages = vec![UserMessage::new("hi").into()];
        req
    }

    fn key() -> Auth {
        Auth::ApiKey(Secret("k".into()))
    }

    /// The build error text of `req` (the request must fail).
    fn build_error(req: &StreamRequest) -> String {
        match build(req, &key(), false, &Control::default(), &ToolChanges::default(), false) {
            Err(spidair_types::Error::Config(message)) => message,
            Err(other) => panic!("unexpected error {other:?}"),
            Ok(_) => panic!("the request built"),
        }
    }

    #[test]
    fn strict_tools_match_pi_golden_schemas() {
        let req = req_with(Some(json!({"supportsStrictTools": true})), pi_tools());
        let (v, _, prefers) = build(&req, &key(), false, &Control::default(), &ToolChanges::default(), false).unwrap();
        let v: Value = serde_json::from_slice(&v.body).unwrap();
        assert!(prefers, "Prefer tools sent strict set hasPreferredStrictTools");
        let goldens = [
            ("read", READ_STRICT),
            ("bash", BASH_STRICT),
            ("edit", EDIT_STRICT),
            ("write", WRITE_STRICT),
        ];
        for (i, (name, golden)) in goldens.iter().enumerate() {
            let tool = &v["tools"][i];
            assert_eq!(tool["name"], *name);
            assert_eq!(tool["strict"], json!(true), "{name}");
            let mut schema = tool["input_schema"].clone();
            let mut expect = parse_json(golden);
            sort_required(&mut schema);
            sort_required(&mut expect);
            assert_eq!(schema, expect, "{name}");
            assert_eq!(tool["eager_input_streaming"], json!(true));
        }
        // the last tool carries the cache breakpoint as before
        assert_eq!(v["tools"][3]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn strict_request_keeps_plain_tools_legacy() {
        let mut tools = pi_tools();
        tools.push(ToolDef {
            name: "find".into(),
            description: "find things".into(),
            parameters: json!({"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]}),
            constrained_sampling: None,
        });
        let req = req_with(Some(json!({"supportsStrictTools": true})), tools);
        let (http, _, _) = build(&req, &key(), false, &Control::default(), &ToolChanges::default(), false).unwrap();
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        let find = &v["tools"][4];
        assert!(find.get("strict").is_none());
        assert_eq!(
            find["input_schema"],
            json!({"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"]})
        );
        assert_eq!(v["tools"][0]["strict"], json!(true));
    }

    #[test]
    fn strict_off_by_compat_is_the_legacy_body() {
        let prefer = req_with(None, pi_tools());
        let untyped = req_with(
            None,
            pi_tools()
                .into_iter()
                .map(|t| ToolDef {
                    constrained_sampling: None,
                    ..t
                })
                .collect(),
        );
        for compat in [None, Some(json!({"supportsStrictTools": false}))] {
            let mut req = prefer.clone();
            req.model.compat = compat;
            let (http, _, prefers) =
                build(&req, &key(), false, &Control::default(), &ToolChanges::default(), false).unwrap();
            assert!(!prefers);
            let text = String::from_utf8(http.body.clone()).unwrap();
            assert!(!text.contains("\"strict\""), "no strict key anywhere");
            // byte-identical to the same request without any constrained sampling
            let (plain, _, _) = build(
                &untyped,
                &key(),
                false,
                &Control::default(),
                &ToolChanges::default(),
                false,
            )
            .unwrap();
            assert_eq!(http.body, plain.body);
            let v: Value = serde_json::from_slice(&http.body).unwrap();
            assert_eq!(
                v["tools"][0]["input_schema"]["properties"],
                parse_json(READ_INPUT)["properties"]
            );
            assert_eq!(
                v["tools"][0]["input_schema"]["required"],
                parse_json(READ_INPUT)["required"]
            );
        }
    }

    #[test]
    fn require_failures_are_build_errors() {
        let bad = json!({"type": "object", "properties": {"r": {"$ref": "#/x"}}, "required": ["r"]});
        let require = ToolDef {
            name: "lookup".into(),
            description: String::new(),
            parameters: bad,
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Require,
            }),
        };
        let on = req_with(Some(json!({"supportsStrictTools": true})), vec![require.clone()]);
        assert_eq!(
            build_error(&on),
            r#"Tool "lookup" requires JSON-schema constrained sampling, but $ref schemas are unsupported."#
        );
        let off = req_with(None, vec![require]);
        assert_eq!(
            build_error(&off),
            r#"Tool "lookup" requires JSON-schema constrained sampling, but strict tools are unsupported."#
        );
        // a convertible Require tool is strict, but does not make the request "preferred"
        let ok = ToolDef {
            name: "lookup".into(),
            description: String::new(),
            parameters: parse_json(READ_INPUT),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Require,
            }),
        };
        let req = req_with(Some(json!({"supportsStrictTools": true})), vec![ok]);
        let (http, _, prefers) =
            build(&req, &key(), false, &Control::default(), &ToolChanges::default(), false).unwrap();
        assert!(!prefers);
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        assert_eq!(v["tools"][0]["strict"], json!(true));
    }

    #[test]
    fn disabled_preference_sends_prefer_tools_legacy_but_keeps_require() {
        let mut tools = pi_tools();
        tools.push(strict_tool("lookup", READ_INPUT, StrictMode::Require));
        let req = req_with(Some(json!({"supportsStrictTools": true})), tools);
        let (http, _, prefers) =
            build(&req, &key(), false, &Control::default(), &ToolChanges::default(), true).unwrap();
        assert!(!prefers, "no Prefer tool is strict when disabled");
        let v: Value = serde_json::from_slice(&http.body).unwrap();
        for i in 0..4 {
            assert!(v["tools"][i].get("strict").is_none(), "tool {i}");
        }
        assert_eq!(v["tools"][4]["strict"], json!(true), "Require stays strict");
    }

    #[test]
    fn history_conversion() {
        let mut req = StreamRequest::new(model());
        let own = |content| AssistantMessage {
            content,
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-x".into(),
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        };
        let thinking = |t: &str, sig: Option<&str>, redacted| {
            ContentBlock::Thinking(ThinkingContent {
                thinking: t.into(),
                thinking_signature: sig.map(str::to_owned),
                redacted,
            })
        };
        req.messages = vec![
            UserMessage::new(vec![ContentBlock::text("look"), ContentBlock::image("AA", "image/png")]).into(),
            own(vec![
                thinking("why", Some("sig"), None),
                thinking("", Some("enc"), Some(true)),
                thinking("unsigned", None, None),
                ContentBlock::text("  "),
                ContentBlock::ToolCall(ToolCall::new("c1", "shot", json!({}))),
            ])
            .into(),
            ToolResultMessage {
                tool_call_id: "c1".into(),
                tool_name: "shot".into(),
                content: vec![ContentBlock::image("BB", "image/png")],
                is_error: true,
                ..ToolResultMessage::default()
            }
            .into(),
            UserMessage::new("  ").into(),
            UserMessage::new(vec![ContentBlock::text(" ")]).into(),
        ];
        req.model.input = vec![spidair_types::InputModality::Text, spidair_types::InputModality::Image];
        let (v, _) = body(&req, &Auth::ApiKey(Secret("k".into())));
        let m = &v["messages"];
        assert_eq!(m.as_array().unwrap().len(), 3);
        assert_eq!(m[0]["content"][1]["source"]["media_type"], "image/png");
        let a = &m[1]["content"];
        assert_eq!(a[0], json!({"type": "thinking", "thinking": "why", "signature": "sig"}));
        assert_eq!(a[1], json!({"type": "redacted_thinking", "data": "enc"}));
        assert_eq!(a[2], json!({"type": "text", "text": "unsigned"}));
        assert_eq!(a[3]["type"], "tool_use");
        let r = &m[2]["content"];
        assert_eq!(r[0]["content"], json!(ERROR_IMAGE_PLACEHOLDER));
        assert_eq!(r[2]["source"]["data"], "BB");
        assert_eq!(r[2]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            result_content(&[ContentBlock::image("X", "image/gif")], false)[0]["text"],
            "(see attached image)"
        );
    }

    /// The compat of a model with native mid-conversation tool changes (Claude 5.x).
    fn native_compat() -> Value {
        json!({"supportsMidConvoSystemMessages": true, "supportsMidConvoToolChanges": true})
    }

    fn tool(name: &str, description: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: description.into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        }
    }

    /// Builds `req` for a session, with `changes` kept across requests as the provider keeps them: the body, the
    /// request and the stream that names the tools a reply may call.
    fn session_body(req: &StreamRequest, changes: &ToolChanges) -> (Value, HttpRequest, Stream) {
        let (http, stream, _) = build(req, &key(), false, &Control::default(), changes, false).unwrap();
        (serde_json::from_slice(&http.body).unwrap(), http, stream)
    }

    /// The last message of a wire body.
    fn last_message(body: &Value) -> &Value {
        body["messages"].as_array().unwrap().last().unwrap()
    }

    /// The value with every `cache_control` key removed, at any depth: a marker is not part of the cached content.
    fn without_markers(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(k, _)| k.as_str() != "cache_control")
                    .map(|(k, v)| (k.clone(), without_markers(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(without_markers).collect()),
            other => other.clone(),
        }
    }

    fn beta(http: &HttpRequest) -> String {
        http.headers
            .get("anthropic-beta")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn an_opencode_request_carries_the_session_header() {
        for provider in ["opencode", "opencode-go"] {
            let mut req = req_with(None, vec![]);
            req.model.provider = provider.into();
            req.model.base_url = "https://opencode.ai/zen/go".into();
            req.session_id = Some("sess-1".into());
            let (_, http, _) = session_body(&req, &ToolChanges::default());
            assert_eq!(
                http.headers["x-opencode-session"], "sess-1",
                "{provider} sends the header"
            );
        }
        let mut req = req_with(None, vec![]);
        req.session_id = Some("sess-1".into());
        let (_, http, _) = session_body(&req, &ToolChanges::default());
        assert!(
            !http.headers.contains_key("x-opencode-session"),
            "anthropic itself does not get it"
        );
    }

    #[test]
    fn a_native_model_declares_its_first_tool_list_with_the_deferred_placeholder() {
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        let (first, http, _) = session_body(&req, &ToolChanges::default());
        assert_eq!(first["tools"][0]["name"], "read");
        assert_eq!(first["tools"][0]["cache_control"], json!({"type": "ephemeral"}));
        assert_eq!(first["tools"][1]["name"], "__pi_deferred_placeholder__");
        assert_eq!(first["tools"][1]["defer_loading"], json!(true));
        assert!(first["tools"][1].get("cache_control").is_none());
        assert_eq!(first["tools"].as_array().unwrap().len(), 2);
        assert!(beta(&http).contains(INLINE_TOOLS_BETA));
    }

    #[test]
    fn a_tool_change_recorded_after_a_failed_request_does_not_make_two_system_turns() {
        // A request that fails adds no message, so the next one has the same length and the change it records lands on
        // the same point as the previous one. Two system turns in a row are then rejected by the API with a 400.
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        req.messages.push(UserMessage::new("one").into());
        let _ = session_body(&req, &changes);
        req.messages.push(UserMessage::new("two").into());
        req.tools.push(tool("web_search", "searches"));
        let _ = session_body(&req, &changes);
        // the request that added web_search failed: no assistant message, so the length did not grow
        req.tools.push(tool("fetch", "fetches"));
        let (body, _, _) = session_body(&req, &changes);
        let messages = body["messages"].as_array().unwrap();
        for pair in messages.windows(2) {
            assert!(
                !(pair[0]["role"] == "system" && pair[1]["role"] == "system"),
                "two system turns in a row: {messages:?}"
            );
        }
    }

    #[test]
    fn a_second_tool_change_following_one_is_folded_into_it() {
        let mut out = vec![json!({"role": "user", "content": "hi"})];
        push_insert(
            &mut out,
            json!({"role": "system", "content": [{"type": "tool_addition"}]}),
        );
        push_insert(
            &mut out,
            json!({"role": "system", "content": [{"type": "tool_removal"}]}),
        );
        assert_eq!(out.len(), 2, "system turns must not sit next to each other: {out:?}");
        assert_eq!(out[1]["role"], "system");
        assert_eq!(out[1]["content"].as_array().unwrap().len(), 2, "{}", out[1]);
    }

    #[test]
    fn a_tool_change_before_the_first_message_opens_as_a_user_turn() {
        let mut out = Vec::new();
        push_insert(
            &mut out,
            json!({"role": "system", "content": [{"type": "tool_addition"}]}),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0]["role"], "user",
            "the request must open on a user turn: {}",
            out[0]
        );
    }

    #[test]
    fn inserts_at_one_point_become_one_system_turn_after_the_turn_they_name() {
        let opts = Opts {
            oauth: false,
            cache: None,
            allow_empty_signature: false,
        };
        let prepared = vec![
            Prepared::User(vec![ContentBlock::text("one")], true),
            Prepared::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("two")],
                ..AssistantMessage::default()
            }),
            Prepared::User(vec![ContentBlock::text("three")], true),
        ];
        let insert = |at, kind: &str| Insert {
            at,
            content: vec![json!({"type": kind})],
        };
        // A change with no turn goes to the front, then two changes after the first turn and one after the last.
        let inserts = [
            insert(None, "tool_addition"),
            insert(Some(0), "tool_removal"),
            insert(Some(0), "tool_addition"),
            insert(Some(2), "tool_addition"),
        ];
        let out = messages(
            &StreamRequest::default(),
            &prepared,
            &vec![Source::of(0); prepared.len()],
            &opts,
            &inserts,
            None,
        )
        .0;
        let roles: Vec<&str> = out.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(
            roles,
            ["user", "user", "system", "assistant", "user", "system"],
            "{out:?}"
        );
        assert_eq!(
            out[0]["content"],
            json!([{"type": "tool_addition"}]),
            "a change with no turn opens the request"
        );
        assert_eq!(
            out[2]["content"],
            json!([{"type": "tool_removal"}, {"type": "tool_addition"}]),
            "the two changes after one turn are one system turn"
        );
    }

    /// A change anchored to a turn that sent nothing (a blank prompt is not sent) goes after the last turn that did, and
    /// never after an assistant turn: the API refuses a system turn after one (live 400, 2026-12-11, role[47]=assistant
    /// role[48]=system).
    #[test]
    fn a_change_anchored_to_a_turn_that_sends_nothing_never_lands_after_an_assistant_turn() {
        let opts = Opts {
            oauth: false,
            cache: None,
            allow_empty_signature: false,
        };
        let prepared = vec![
            Prepared::User(vec![ContentBlock::text("one")], true),
            Prepared::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("two")],
                ..AssistantMessage::default()
            }),
            Prepared::User(vec![ContentBlock::text("   ")], true),
            Prepared::User(vec![ContentBlock::text("three")], true),
        ];
        let inserts = [Insert {
            at: Some(2),
            content: vec![json!({"type": "tool_addition"})],
        }];
        let out = messages(
            &StreamRequest::default(),
            &prepared,
            &vec![Source::of(0); prepared.len()],
            &opts,
            &inserts,
            None,
        )
        .0;
        let roles: Vec<&str> = out.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "system", "assistant", "user"], "{out:?}");
        assert!(spidair_testkit::request_shape::check(&json!({"messages": out})).is_ok());
    }
    /// The live shape (build 4fe60c82, 2026-12-12): a tool change anchored to a prompt, and a user turn right after it (a
    /// queued or compaction user turn, no assistant reply between). The system turn goes after the run of user turns,
    /// before the assistant reply, never between two user turns (`messages.1: role 'system' must precede an 'assistant'`).
    #[test]
    fn a_change_anchored_to_a_user_turn_followed_by_a_user_turn_goes_after_the_run() {
        let opts = Opts {
            oauth: false,
            cache: None,
            allow_empty_signature: false,
        };
        let prepared = vec![
            Prepared::User(vec![ContentBlock::text("one")], true),
            Prepared::User(vec![ContentBlock::text("two")], true),
            Prepared::Assistant(AssistantMessage {
                content: vec![ContentBlock::text("three")],
                ..AssistantMessage::default()
            }),
        ];
        let inserts = [Insert {
            at: Some(0),
            content: vec![json!({"type": "tool_addition"})],
        }];
        let out = messages(
            &StreamRequest::default(),
            &prepared,
            &vec![Source::of(0); prepared.len()],
            &opts,
            &inserts,
            None,
        )
        .0;
        let roles: Vec<&str> = out.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "user", "system", "assistant"], "{out:?}");
        assert!(spidair_testkit::request_shape::check(&json!({"messages": out})).is_ok());
    }

    #[test]
    fn a_load_keeps_its_place_past_an_imported_section_and_the_prefix_stays_stable() {
        let changes = ToolChanges::default();
        let mut req = req_with(
            Some(native_compat()),
            vec![tool("read", "reads"), tool("web_search", "searches")],
        );
        req.session_id = Some("s".into());
        req.messages.push(UserMessage::new("one").into());
        req.messages.push(assistant_text("two"));
        req.messages.push(Message::System(spidair_types::SystemMessage {
            content: "imported section".into(),
            ..spidair_types::SystemMessage::default()
        }));
        req.messages.push(UserMessage::new("three").into());
        req.tool_loads = Some(spidair_types::ToolLoads {
            session: "s".into(),
            first: Vec::new(),
            loads: vec![spidair_types::ToolLoad {
                anchor: ToolAnchor::of(&req.messages[1]),
                names: vec!["web_search".into()],
            }],
            generation: 0,
            part_of: Vec::new(),
        });
        let (first, _, _) = session_body(&req, &changes);
        assert!(spidair_testkit::request_shape::check(&first).is_ok(), "{first}");
        // The section is folded into the system prompt; the change goes after the turn it was recorded on ("one").
        assert_eq!(
            roles(&first),
            ["user", "user", "system", "assistant", "user"],
            "{first}"
        );
        let before = cached_blocks(&first);
        req.messages.push(assistant_text("four"));
        req.messages.push(UserMessage::new("five").into());
        let (second, _, _) = session_body(&req, &changes);
        assert!(spidair_testkit::request_shape::check(&second).is_ok(), "{second}");
        let now = cached_blocks(&second);
        assert!(
            now.len() >= before.len() && now[..before.len()] == before[..],
            "the cached prefix moved: {before:?} is not a prefix of {now:?}"
        );
    }
    /// The roles of a body's messages, in order.
    fn roles(body: &Value) -> Vec<&str> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect()
    }
    /// An imported section (a `Message::System` of the session) never reaches the wire as a system turn: the conversion folds
    /// it into the system prompt, and `transform_marked` drops it from the prepared conversation. The body is valid after an
    /// assistant turn, which the API refuses for a system turn (the settle rule of 2026-12-11, replaced by this placement: the
    /// settle function had no input the placement does not already keep out). The coverage of the removed
    /// `an_imported_section_with_no_tool_result_before_it_travels_as_a_user_turn`.
    #[test]
    fn an_imported_section_after_an_assistant_turn_is_folded_away_and_the_body_stays_valid() {
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        req.messages = vec![
            UserMessage::new("hi").into(),
            assistant_text("hello"),
            Message::System(spidair_types::SystemMessage {
                content: "imported section".into(),
                ..spidair_types::SystemMessage::default()
            }),
            UserMessage::new("next").into(),
        ];
        let (body, _, _) = session_body(&req, &changes);
        assert!(spidair_testkit::request_shape::check(&body).is_ok(), "{body}");
        assert_eq!(roles(&body), ["user", "assistant", "user"], "{body}");
    }

    #[test]
    fn a_tool_change_stays_in_place_after_the_conversation_shrinks() {
        // Compaction replaces the conversation with a shorter one under the same session. A change recorded at a
        // position the shorter conversation no longer reaches must not ride the end of the conversation from then on:
        // each turn would move it, and the prefix from that point would never be the same twice (a cache miss a turn).
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        for i in 0..8 {
            req.messages.push(UserMessage::new(format!("m{i}")).into());
        }
        let _ = session_body(&req, &changes);
        req.messages.push(UserMessage::new("load").into());
        req.tools.push(tool("web_search", "searches"));
        let _ = session_body(&req, &changes);
        // compaction: the session now has two messages
        req.messages.truncate(2);
        let (after, _, _) = session_body(&req, &changes);
        let at = |body: &Value| {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .position(|m| m["role"] == "system")
        };
        let first = at(&after).expect("the tool is still declared after the shrink");
        req.messages.push(UserMessage::new("next").into());
        let (next, _, _) = session_body(&req, &changes);
        // The change sits after the run of user turns that ends the conversation (a system turn may not precede a user
        // turn), so the new prompt goes before it. The turns before the run are the same bytes as before.
        assert_eq!(at(&next), Some(first + 1), "the change goes after the new prompt");
        let unmarked = |body: &Value| {
            body["messages"].as_array().unwrap()[..first]
                .iter()
                .map(without_markers)
                .collect::<Vec<Value>>()
        };
        assert_eq!(
            unmarked(&next),
            unmarked(&after),
            "the turns before the run keep their bytes"
        );
        req.messages.push(UserMessage::new("again").into());
        let (again, _, _) = session_body(&req, &changes);
        assert_eq!(at(&again), Some(first + 2), "the change follows the run of prompts");
    }

    #[test]
    fn a_native_model_adds_a_later_tool_as_a_system_message_that_stays_in_place() {
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        let (first, _, _) = session_body(&req, &changes);
        // The tool a prompt loaded is not a new entry in `tools`: it is a block of a system message at the end of
        // the conversation, where the tool result that loaded it left off.
        req.messages.push(UserMessage::new("load").into());
        req.tools.push(tool("web_search", "searches"));
        let (second, _, stream) = session_body(&req, &changes);
        assert_eq!(
            second["tools"], first["tools"],
            "the list stays as the first request sent it"
        );
        assert_eq!(last_message(&second)["role"], "system");
        assert_eq!(last_message(&second)["content"][0]["type"], "tool_addition");
        assert_eq!(
            last_message(&second)["content"][0]["tool"]["definition"]["name"],
            "web_search"
        );
        assert_eq!(
            last_message(&second)["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert!(stream.tools.contains(&"web_search".to_owned()), "the reply may call it");
        // The next prompt comes before the addition: a system turn may not precede a user turn. The turns up to "load" keep
        // their bytes, and the addition is the same message after "next".
        req.messages.push(UserMessage::new("next").into());
        let (third, _, _) = session_body(&req, &changes);
        let messages = third["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert_eq!(
            messages[2]["content"][0]["text"], "next",
            "the prompt is before the addition"
        );
        assert_eq!(messages[3]["role"], "system", "the addition is after the new prompt");
        assert_eq!(messages[3]["content"][0]["tool"]["definition"]["name"], "web_search");
        assert_eq!(
            messages[1]["content"][0]["text"], "load",
            "the turns before it keep their place"
        );
    }

    #[test]
    fn a_redefined_tool_does_not_move_a_tool_addition_already_in_the_prefix() {
        // A tool a request sends with another definition than the one on the wire (a schema re-read) must not put a
        // second addition at the tail: the prefix that the previous request sent stays byte for byte.
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        session_body(&req, &changes);
        req.messages.push(UserMessage::new("load").into());
        req.tools.push(tool("web_search", "searches"));
        let (second, _, _) = session_body(&req, &changes);
        req.messages.push(UserMessage::new("next").into());
        req.tools = vec![tool("read", "reads a file"), tool("web_search", "searches")];
        let (third, _, _) = session_body(&req, &changes);
        let (before, after) = (
            second["messages"].as_array().unwrap(),
            third["messages"].as_array().unwrap(),
        );
        assert_eq!(
            after.len(),
            before.len() + 1,
            "only the new turn is appended: {after:?}"
        );
        // The tool addition was at the end of `before`, after the prompt "load"; the new prompt goes before it. So the
        // turns up to "load" keep their bytes, and the addition is the same message after "next".
        // The rolling cache marker moves to the newest message, so the markers are left out of the comparison.
        let unmarked = |v: &[Value]| v.iter().map(without_markers).collect::<Vec<Value>>();
        let load = before.len() - 2;
        assert_eq!(
            unmarked(&after[..=load]),
            unmarked(&before[..=load]),
            "the prefix is unchanged"
        );
        assert_eq!(
            unmarked(&after[load + 2..]),
            unmarked(&before[load + 1..]),
            "the addition is the same message after the new prompt"
        );
        assert_eq!(
            third["tools"], second["tools"],
            "the tool list stays as it was first sent"
        );
    }

    #[test]
    fn a_native_model_withdraws_a_tool_with_a_removal_block() {
        let changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads"), tool("bash", "runs")]);
        req.session_id = Some("s".into());
        let (first, _, _) = session_body(&req, &changes);
        assert_eq!(first["tools"].as_array().unwrap().len(), 3);
        req.tools = vec![tool("read", "reads")];
        req.messages.push(UserMessage::new("no bash").into());
        let (second, _, _) = session_body(&req, &changes);
        let messages = second["messages"].as_array().unwrap();
        let last = &messages[messages.len() - 1];
        assert_eq!(last["content"][0]["type"], "tool_removal");
        assert_eq!(last["content"][0]["tool"]["name"], "bash");
    }

    #[test]
    fn a_model_without_native_tool_changes_sends_the_tool_list_as_it_is() {
        let changes = ToolChanges::default();
        let mut req = req_with(None, vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        let (first, _, _) = session_body(&req, &changes);
        assert_eq!(first["tools"].as_array().unwrap().len(), 1);
        req.tools.push(tool("web_search", "searches"));
        req.messages.push(UserMessage::new("load").into());
        let (second, http, _) = session_body(&req, &changes);
        assert_eq!(second["tools"].as_array().unwrap().len(), 2);
        assert_eq!(second["tools"][1]["name"], "web_search");
        assert!(
            second["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["role"] != "system")
        );
        assert!(!beta(&http).contains(INLINE_TOOLS_BETA));
    }

    #[test]
    fn the_subscription_prompt_names_the_tools_as_they_are_sent() {
        let named = claude_code_names_in_prompt(
            "<tools>\n- read: Read file contents\n- bash: Run\n- todo: List\n</tools>\n- Use read to examine files. A bash shell.",
        );
        assert_eq!(
            named,
            "<tools>\n- Read: Read file contents\n- Bash: Run\n- todo: List\n</tools>\n- Use Read to examine files. A bash shell."
        );
    }

    #[test]
    fn normalize_id_keeps_the_safe_characters_and_cuts_at_64() {
        assert_eq!(normalize_id("call|a.b-c_9"), "call_a_b-c_9");
        assert_eq!(normalize_id(&"x".repeat(70)), "x".repeat(64));
    }

    #[test]
    fn the_fine_grained_tool_streaming_beta_needs_tools_on_a_model_without_eager_streaming() {
        let mut req = req_with(Some(json!({"supportsEagerToolInputStreaming": false})), Vec::new());
        let (_, http) = body(&req, &key());
        assert!(
            http.headers.get("anthropic-beta").is_none(),
            "no tools, nothing to stream"
        );
        req.tools = vec![tool("read", "reads")];
        let (_, http) = body(&req, &key());
        assert_eq!(http.headers["anthropic-beta"], "fine-grained-tool-streaming-2025-05-14");
    }

    #[test]
    fn openrouter_is_known_by_its_provider_or_its_base_url_and_gets_the_session_as_x_session_id() {
        let mut req = req_with(None, Vec::new());
        req.session_id = Some("s1".into());
        req.model.provider = "openrouter".into();
        let (_, http) = body(&req, &key());
        assert_eq!(http.headers["x-session-id"], "s1");
        req.model.provider = "anthropic".into();
        req.model.base_url = "https://openrouter.ai/api/".into();
        let (_, http) = body(&req, &key());
        assert_eq!(http.headers["x-session-id"], "s1");
        req.model.base_url = "https://api.anthropic.com/".into();
        let (_, http) = body(&req, &key());
        assert!(http.headers.get("x-session-id").is_none());
        assert!(
            http.headers.get("x-session-affinity").is_none(),
            "affinity is opt-in outside OpenRouter"
        );
    }

    #[test]
    fn thinking_off_sends_no_temperature_to_a_model_that_refuses_it_or_takes_mid_conversation_effort() {
        let mut req = req_with(Some(json!({"supportsMidConvoEffort": true})), Vec::new());
        req.temperature = Some(0.5);
        let (v, _) = body(&req, &key());
        assert!(v.get("temperature").is_none(), "mid-conversation effort");
        req.model.compat = Some(json!({"supportsTemperature": false}));
        let (v, _) = body(&req, &key());
        assert!(v.get("temperature").is_none(), "no temperature support");
    }

    #[test]
    fn effort_without_a_mapping_is_medium_for_medium_and_high_for_high() {
        assert_eq!(effort(&StreamRequest::new(model()), ThinkingLevel::Medium), "medium");
        assert_eq!(effort(&StreamRequest::new(model()), ThinkingLevel::High), "high");
    }

    #[test]
    fn a_plain_blank_user_prompt_is_not_sent() {
        let mut req = StreamRequest::new(model());
        req.messages = vec![
            UserMessage {
                content: spidair_types::UserContent::Text("   ".into()),
                ..UserMessage::default()
            }
            .into(),
            UserMessage::new("hi").into(),
        ];
        let (v, _) = body(&req, &key());
        let messages = v["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["content"][0]["text"], "hi");
    }

    #[test]
    fn an_unsigned_thinking_block_is_dropped_when_empty_and_is_text_unless_the_model_takes_empty_signatures() {
        let unsigned = |text: &str| AssistantMessage {
            content: vec![ContentBlock::Thinking(ThinkingContent {
                thinking: text.into(),
                thinking_signature: None,
                redacted: None,
            })],
            ..AssistantMessage::default()
        };
        let strict = Opts {
            oauth: false,
            cache: None,
            allow_empty_signature: false,
        };
        assert!(
            assistant(&unsigned("  "), &strict).is_none(),
            "an empty unsigned block is nothing"
        );
        assert_eq!(
            assistant(&unsigned("why"), &strict).unwrap().0["content"][0],
            json!({"type": "text", "text": "why"})
        );
        let lax = Opts {
            oauth: false,
            cache: None,
            allow_empty_signature: true,
        };
        assert_eq!(
            assistant(&unsigned("why"), &lax).unwrap().0["content"][0],
            json!({"type": "thinking", "thinking": "why", "signature": ""})
        );
    }

    #[test]
    fn message_start_names_a_response_model_only_when_it_differs_and_counts_no_one_hour_write_yet() {
        let start = |model: &str| {
            SseEvent {
            event: Some("message_start".into()),
            data: json!({"type": "message_start", "message": {"id": "msg_1", "model": model, "usage": {"input_tokens": 3}}})
                .to_string(),
        }
        };
        let mut cx = Cx::new(&model());
        Stream::new(false, Vec::new())
            .on_event(start("claude-x"), &mut cx)
            .unwrap();
        assert_eq!(cx.msg().response_id.as_deref(), Some("msg_1"));
        assert_eq!(
            cx.msg().response_model,
            None,
            "the requested model is not a response model"
        );
        assert_eq!(cx.msg().usage.cache_write_1h, Some(0));
        let mut cx = Cx::new(&model());
        Stream::new(false, Vec::new())
            .on_event(start("claude-x-20260101"), &mut cx)
            .unwrap();
        assert_eq!(cx.msg().response_model.as_deref(), Some("claude-x-20260101"));
    }

    #[test]
    fn a_refusal_without_an_explanation_says_so_and_ends_the_stream_with_that_error() {
        let refusal = SseEvent {
            event: Some("message_delta".into()),
            data: json!({"type": "message_delta", "delta": {"stop_reason": "refusal", "stop_details": {"explanation": ""}}})
                .to_string(),
        };
        let mut cx = Cx::new(&model());
        let mut stream = Stream::new(false, Vec::new());
        stream.on_event(refusal, &mut cx).unwrap();
        let said = "The model refused to complete the request";
        assert_eq!(cx.msg().stop_reason, StopReason::Error);
        assert_eq!(cx.msg().error_message.as_deref(), Some(said));
        assert_eq!(stream.finish(&mut cx), Err(said.to_owned()));
    }

    /// One step of a random session: a message, a request that fails (it adds no message), a tool change, a compaction
    /// or a context edit. An assistant reply with no user message before it is skipped.
    #[derive(Debug, Clone)]
    enum Step {
        User,
        Assistant,
        Failed,
        Import,
        Load(usize),
        Unload(usize),
        Compact(usize),
        Edit(usize),
        /// A new process resumes the session from the record the earlier one kept (`ToolChanges::record`).
        Restart,
        /// The model changes to another one with the same compat (a declared switch: the prefix may move).
        Switch,
        /// A user turn stamped with the time of the last user turn, as a notice in the same millisecond as a prompt is.
        Notice,
        /// A queued prompt that loads a tool while the previous prompt has no reply yet: the change is anchored to the
        /// prompt before it, and the queued turn follows it (the live 400 shape: user, system, user).
        Queued(usize),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            3 => Just(Step::User),
            3 => Just(Step::Assistant),
            1 => Just(Step::Failed),
            2 => Just(Step::Import),
            2 => any::<usize>().prop_map(Step::Load),
            2 => any::<usize>().prop_map(Step::Unload),
            1 => any::<usize>().prop_map(Step::Compact),
            1 => any::<usize>().prop_map(Step::Edit),
            1 => Just(Step::Restart),
            1 => Just(Step::Switch),
            2 => Just(Step::Notice),
            2 => any::<usize>().prop_map(Step::Queued),
        ]
    }

    /// The content of a wire body as the cache reads it: each block of each message, tagged with its role, without cache
    /// markers. A string content is the one text block it stands for, and a tool change folded into a system turn that
    /// is already there appends a block, so the cached prefix is compared block by block (a message-level comparison
    /// would call that appended block a rewrite of the turn).
    /// The blocks of a body that the cache can read: all of them except a system turn at the end, which the next prompt
    /// goes before (see `place`). The API caches up to a breakpoint, so the rest of the prefix must match the request before.
    fn cached_blocks(body: &Value) -> Vec<Value> {
        let mut out = Vec::new();
        let messages = body["messages"].as_array().unwrap();
        let end = match messages.last() {
            Some(last) if last["role"] == "system" => messages.len() - 1,
            _ => messages.len(),
        };
        for message in &messages[..end] {
            let blocks = match &message["content"] {
                Value::String(text) => vec![json!({"type": "text", "text": text})],
                Value::Array(items) => items.clone(),
                other => vec![other.clone()],
            };
            for block in &blocks {
                out.push(json!({"role": message["role"].clone(), "block": without_markers(block)}));
            }
        }
        out
    }

    fn assistant_text(text: &str) -> Message {
        AssistantMessage {
            content: vec![ContentBlock::text(text)],
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-x".into(),
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        }
        .into()
    }

    /// Adds the `k`-th tool of the pool that the session does not declare yet, if there is one.
    fn load_tool(tools: &mut Vec<ToolDef>, k: usize) {
        const POOL: [&str; 4] = ["read", "bash", "web_search", "fetch"];
        let absent: Vec<&str> = POOL
            .into_iter()
            .filter(|name| !tools.iter().any(|t| t.name == *name))
            .collect();
        if let Some(name) = absent.get(k % absent.len().max(1)) {
            tools.push(tool(name, "does it"));
        }
    }

    /// Runs `steps` on one session with native tool changes. The body after every request is well shaped (the shape rules
    /// of the mock), starts on a user turn, has no two system turns together, and extends the body before it. Only a
    /// compaction, a context edit or a model switch may change the messages already sent; a restart may not change them.
    ///
    /// A request is sent only after a user turn or a run of tool results (the agent never sends one that ends in an
    /// assistant turn), so the bodies after the other steps are not sent and not checked: the next sent body is compared
    /// with the last one that was.
    /// The names of the tools the session has loaded, as the file holds them: the record a restart seeded, and the live one.
    fn loaded_names(req: &StreamRequest, changes: &ToolChanges) -> Vec<String> {
        let seeded = req.tool_loads.iter().flat_map(|record| record.loads.iter().cloned());
        let live = changes.record("s").into_iter().flat_map(|record| record.loads);
        seeded.chain(live).flat_map(|load| load.names).collect()
    }

    /// Applies one step to the session and its tool state. True when the step may change what a request sends before the
    /// messages already sent (a compaction, an edit, a model switch): the prefix before it is not kept.
    fn apply_step(step: &Step, n: usize, req: &mut StreamRequest, changes: &mut ToolChanges) -> bool {
        let last_is_user = matches!(req.messages.last(), Some(Message::User(_)));
        match *step {
            Step::User => req.messages.push(UserMessage::new(format!("u{n}")).into()),
            Step::Import => req
                .messages
                .push(Message::System(spidair_types::SystemMessage::default())),
            Step::Assistant if last_is_user => req.messages.push(assistant_text(&format!("a{n}"))),
            Step::Load(k) => load_tool(&mut req.tools, k),
            Step::Queued(k) => {
                load_tool(&mut req.tools, k);
                req.messages.push(UserMessage::new(format!("q{n}")).into());
            }
            Step::Unload(k) => {
                // The engine never withdraws a loaded tool (its registry only adds): a withdrawal takes a tool of the first
                // list, and keeps one of it.
                let loaded = loaded_names(req, changes);
                let base: Vec<usize> = (0..req.tools.len())
                    .filter(|&i| !loaded.contains(&req.tools[i].name))
                    .collect();
                if base.len() > 1 {
                    req.tools.remove(base[k % base.len()]);
                }
            }
            Step::Restart => {
                // A withdrawn tool has no record in the file: such a session is not restarted in this model.
                if let Some(record) = changes.record("s") {
                    *changes = ToolChanges::default();
                    req.tool_loads = Some(record);
                }
            }
            Step::Switch => {
                let next = if req.model.id == "claude-x" {
                    "claude-y"
                } else {
                    "claude-x"
                };
                req.model.id = next.to_owned();
                return true;
            }
            Step::Notice => {
                let stamp = req
                    .messages
                    .iter()
                    .rev()
                    .find_map(|m| match m {
                        Message::User(u) => Some(u.timestamp),
                        _ => None,
                    })
                    .unwrap_or_default();
                let mut notice = UserMessage::new(format!("n{n}"));
                notice.timestamp = stamp;
                req.messages.push(notice.into());
            }
            Step::Compact(k) if req.messages.len() > 1 => {
                req.messages.truncate(1 + k % (req.messages.len() - 1));
                return true;
            }
            Step::Edit(k) => {
                let at = k % req.messages.len();
                req.messages[at] = match req.messages[at] {
                    Message::Assistant(_) => assistant_text(&format!("e{n}")),
                    _ => UserMessage::new(format!("e{n}")).into(),
                };
                return true;
            }
            _ => {}
        }
        false
    }

    /// Runs `steps` on one session with native tool changes. The body after every request is well shaped (the shape rules
    /// of the mock), starts on a user turn, has no two system turns together, and extends the body before it. Only a
    /// compaction, a context edit or a model switch may change the messages already sent; a restart may not change them.
    ///
    /// A request is sent only after a user turn or a run of tool results (the agent never sends one that ends in an
    /// assistant turn), so the bodies after the other steps are not sent and not checked: the next sent body is compared
    /// with the last one that was.
    fn run_session(steps: &[Step]) -> Result<(), TestCaseError> {
        let mut changes = ToolChanges::default();
        let mut req = req_with(Some(native_compat()), vec![tool("read", "reads")]);
        req.session_id = Some("s".into());
        let (first, _, _) = session_body(&req, &changes);
        let mut prefix = Some(cached_blocks(&first));
        for (n, step) in steps.iter().enumerate() {
            if apply_step(step, n, &mut req, &mut changes) {
                prefix = None;
            }
            // The agent sends a request only after a user turn or a run of tool results: a body that ends in an assistant
            // turn is not one it sends, so it is not checked (a change recorded on the turn before that assistant turn belongs
            // to the next request).
            if !matches!(req.messages.last(), Some(Message::User(_) | Message::ToolResult(_))) {
                continue;
            }
            let (body, _, _) = session_body(&req, &changes);
            check_body(&body, step, prefix.as_deref())?;
            prefix = Some(cached_blocks(&body));
        }
        Ok(())
    }

    /// One sent body: the shape rules, the first turn a user turn, no two system turns together, and the cached prefix of
    /// the body before it (`before`, when it is kept) unchanged.
    fn check_body(body: &Value, step: &Step, before: Option<&[Value]>) -> Result<(), TestCaseError> {
        if let Err(why) = spidair_testkit::request_shape::check(body) {
            return Err(TestCaseError::fail(format!("after {step:?}: {why}\n{body}")));
        }
        let messages = body["messages"].as_array().unwrap();
        prop_assert_eq!(messages[0]["role"].clone(), json!("user"), "after {:?}", step);
        for pair in messages.windows(2) {
            prop_assert!(
                !(pair[0]["role"] == "system" && pair[1]["role"] == "system"),
                "two system turns in a row after {:?}: {}",
                step,
                body
            );
        }
        let now = cached_blocks(body);
        if let Some(before) = before {
            prop_assert!(
                now.len() >= before.len() && now[..before.len()] == *before,
                "the cached prefix changed after {:?}: {:?} is not a prefix of {:?}",
                step,
                before,
                now
            );
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(spidair_testkit::hostile::cases())]

        #[test]
        fn a_random_session_sends_well_shaped_bodies_whose_prefix_only_grows(steps in prop::collection::vec(step(), 1..30)) {
            run_session(&steps)?;
        }
    }
}
