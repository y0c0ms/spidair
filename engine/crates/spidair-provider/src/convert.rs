//! Request preparation shared by the wire APIs: Pi's `transformMessages`, thinking budgets, context clamping,
//! cost, tool argument parsing.

use std::collections::HashMap;
use std::fmt::Write;

use serde_json::{Map, Value};
use spidair_types::{
    AssistantMessage, ContentBlock, Message, Model, StopReason, StreamRequest, ThinkingLevel, ToolResultMessage, Usage,
    UserContent,
};

/// Text sent instead of an image to a model without image input.
const NO_VISION_USER: &str = "(image omitted: model does not support images)";
const NO_VISION_TOOL: &str = "(tool image omitted: model does not support images)";
/// Text in front of a tool result that has no call before it, sent as user text: the same words as sesync's import.
const ORPHAN_RESULT: &str = "A tool result whose call is not in this session:";

/// A message ready for conversion to a wire format.
#[derive(Debug, Clone)]
#[expect(clippy::large_enum_variant, reason = "short lived, built once per request")]
pub(crate) enum Prepared {
    /// User text and images.
    User(Vec<ContentBlock>, bool),
    /// An assistant message from the conversation.
    Assistant(AssistantMessage),
    /// A tool result.
    ToolResult(ToolResultMessage),
}

/// The request message a prepared message was made from: what a refusal that names an element of the body is traced back to.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    /// Its index in the request; `None` for a message the transform made up (the result of a call that has none).
    pub(crate) message: Option<usize>,
    /// Where the prepared blocks differ from the message's: the message's block each one is, `None` for one the transform
    /// added. `None` when they are the message's blocks, in order.
    blocks: Option<Vec<Option<usize>>>,
}

impl Source {
    fn made_up() -> Self {
        Self {
            message: None,
            blocks: None,
        }
    }

    pub(crate) fn of(message: usize) -> Self {
        Self {
            message: Some(message),
            blocks: None,
        }
    }

    /// The request message and block that prepared block `index` is.
    pub(crate) fn block(&self, index: usize) -> Option<(usize, usize)> {
        let block = match &self.blocks {
            None => index,
            Some(blocks) => blocks.get(index).copied().flatten()?,
        };
        Some((self.message?, block))
    }
}

/// The system prompt: the request's, then the text of any system messages (Pi folds later system messages into
/// the first one for models without mid-conversation system messages).
pub(crate) fn system_text(req: &StreamRequest) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !req.system_prompt.is_empty() {
        parts.push(req.system_prompt.clone());
    }
    for m in &req.messages {
        if let Message::System(s) = m {
            let text = s.content.text();
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    parts.join("\n\n")
}

/// `blocks` with one `placeholder` text where images were, and the index in `blocks` of each block of the result.
fn replace_images_from(blocks: &[ContentBlock], placeholder: &str) -> (Vec<ContentBlock>, Vec<Option<usize>>) {
    let mut out: Vec<ContentBlock> = Vec::new();
    let mut from = Vec::new();
    for (index, b) in blocks.iter().enumerate() {
        if matches!(b, ContentBlock::Image(_)) {
            if out.last().and_then(ContentBlock::as_text) != Some(placeholder) {
                out.push(ContentBlock::text(placeholder));
                from.push(Some(index));
            }
        } else {
            out.push(b.clone());
            from.push(Some(index));
        }
    }
    (out, from)
}

/// Pi's `transformMessages`: drops images for text-only models, thinking from other models, failed assistant
/// turns, normalises tool call ids for other models, and answers orphaned tool calls with an error result. A tool
/// result that answers a call already closed with that error result replaces it, in place, so each call has exactly one
/// result directly after the assistant turn that issued it. A tool result with no call before it is sent as user text
/// under [`ORPHAN_RESULT`]: the API refuses a `tool_result` with no `tool_use` before it.
pub(crate) fn transform(req: &StreamRequest, normalize_id: &dyn Fn(&str) -> String) -> Vec<Prepared> {
    transform_marked(req, normalize_id).0
}

/// [`transform`], and with it, for each message of `req.messages`, the index of the prepared message it starts at (one
/// more entry at the end: the length of the prepared conversation). A tool change recorded at a message count is placed
/// through this map, so it lands where the message count put it whatever the transform dropped or answered.
pub(crate) fn transform_marked(
    req: &StreamRequest,
    normalize_id: &dyn Fn(&str) -> String,
) -> (Vec<Prepared>, Vec<usize>, Vec<Source>) {
    let model = &req.model;
    let images = model.supports_images();
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut out = Vec::new();
    let mut marks = Vec::with_capacity(req.messages.len() + 1);
    // One for each of `out`.
    let mut from: Vec<Source> = Vec::new();
    let mut pending: Vec<(String, String)> = Vec::new();
    // Calls closed with a synthetic error result: the index of that result in `out`.
    let mut synthetic: HashMap<String, usize> = HashMap::new();
    for (index, m) in req.messages.iter().enumerate() {
        marks.push(out.len());
        match m {
            Message::User(u) => {
                close_pending(&mut out, &mut pending, &mut synthetic);
                let mut source = Source::of(index);
                let (blocks, plain) = match &u.content {
                    UserContent::Text(t) => (vec![ContentBlock::text(t.clone())], true),
                    UserContent::Blocks(b) if images => (b.clone(), false),
                    UserContent::Blocks(b) => {
                        let (blocks, kept) = replace_images_from(b, NO_VISION_USER);
                        source.blocks = Some(kept);
                        (blocks, false)
                    }
                };
                from.resize_with(out.len(), Source::made_up);
                from.push(source);
                out.push(Prepared::User(blocks, plain));
            }
            Message::Assistant(a) => {
                close_pending(&mut out, &mut pending, &mut synthetic);
                if matches!(a.stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }
                let a = transform_assistant(a, model, normalize_id, &mut ids);
                pending = a.tool_calls().map(|c| (c.id.clone(), c.name.clone())).collect();
                from.resize_with(out.len(), Source::made_up);
                from.push(Source::of(index));
                out.push(Prepared::Assistant(a));
            }
            Message::ToolResult(r) => {
                let mut r = r.clone();
                if let Some(id) = ids.get(&r.tool_call_id) {
                    r.tool_call_id.clone_from(id);
                }
                let mut source = Source::of(index);
                if !images {
                    let (content, kept) = replace_images_from(&r.content, NO_VISION_TOOL);
                    r.content = content;
                    source.blocks = Some(kept);
                }
                if let Some(at) = pending.iter().position(|(id, _)| *id == r.tool_call_id) {
                    pending.remove(at);
                    from.resize_with(out.len(), Source::made_up);
                    from.push(source);
                    out.push(Prepared::ToolResult(r));
                } else if let Some(at) = synthetic.remove(&r.tool_call_id) {
                    // A late result takes the place of its call's made-up one, earlier in the request.
                    from.resize_with(out.len(), Source::made_up);
                    from[at] = source;
                    out[at] = Prepared::ToolResult(r);
                } else {
                    // No call before it: user text. The calls still open are closed first, so no user text lands between a
                    // call and its results (a late result of one of them still replaces its placeholder).
                    close_pending(&mut out, &mut pending, &mut synthetic);
                    // The words in front of it are not the result's.
                    let kept = source
                        .blocks
                        .unwrap_or_else(|| (0..r.content.len()).map(Some).collect());
                    source.blocks = Some(std::iter::once(None).chain(kept).collect());
                    from.resize_with(out.len(), Source::made_up);
                    from.push(source);
                    out.push(orphan_result_as_user(r));
                }
            }
            _ => {}
        }
    }
    close_pending(&mut out, &mut pending, &mut synthetic);
    marks.push(out.len());
    from.resize_with(out.len(), Source::made_up);
    (out, marks, from)
}

fn close_pending(out: &mut Vec<Prepared>, pending: &mut Vec<(String, String)>, synthetic: &mut HashMap<String, usize>) {
    for (id, name) in pending.drain(..) {
        synthetic.insert(id.clone(), out.len());
        out.push(Prepared::ToolResult(ToolResultMessage {
            tool_call_id: id,
            tool_name: name,
            content: vec![ContentBlock::text("No result provided")],
            is_error: true,
            ..ToolResultMessage::default()
        }));
    }
}

/// A tool result with no call before it, as user text under [`ORPHAN_RESULT`]: its text and images, in their order.
fn orphan_result_as_user(r: ToolResultMessage) -> Prepared {
    let mut blocks = vec![ContentBlock::text(ORPHAN_RESULT)];
    blocks.extend(r.content);
    Prepared::User(blocks, false)
}

/// Whether an assistant message was made by `model` itself (not imported, the same provider, API and model): only then are
/// its thinking blocks and signatures sent back.
fn same_model(a: &AssistantMessage, model: &Model) -> bool {
    !a.is_imported() && a.provider == model.provider && a.api == model.api && a.model == model.id
}

/// Whether a block of an assistant message is sent: a thinking block only from the same model, and only when it has
/// something to send back (see [`transform_assistant`]).
fn keeps_block(same: bool, block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Thinking(t) => {
            same && (t.redacted == Some(true) || t.thinking_signature.is_some() || !t.thinking.trim().is_empty())
        }
        _ => true,
    }
}

/// The indices, in `a`'s content, of the blocks the request sends: the ones [`transform_assistant`] keeps. The provider maps
/// a block of its body back to the request's message with them.
#[must_use]
pub(crate) fn kept_blocks(a: &AssistantMessage, model: &Model) -> Vec<usize> {
    let same = same_model(a, model);
    a.content
        .iter()
        .enumerate()
        .filter(|(_, b)| keeps_block(same, b))
        .map(|(i, _)| i)
        .collect()
}

fn transform_assistant(
    a: &AssistantMessage,
    model: &Model,
    normalize_id: &dyn Fn(&str) -> String,
    ids: &mut HashMap<String, String>,
) -> AssistantMessage {
    // An imported message is never the same model: its signatures were made for another conversation (`IMPORTED_FROM`).
    let same = same_model(a, model);
    let mut a = a.clone();
    a.content.retain(|b| keeps_block(same, b));
    if same {
        return a;
    }
    for b in &mut a.content {
        match b {
            ContentBlock::Text(t) => t.text_signature = None,
            ContentBlock::ToolCall(c) => {
                c.thought_signature = None;
                let id = normalize_id(&c.id);
                if id != c.id {
                    ids.insert(c.id.clone(), id.clone());
                    c.id = id;
                }
            }
            _ => {}
        }
    }
    a
}

/// Replaces characters outside `[A-Za-z0-9_-]` with `_`.
pub(crate) fn safe_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Pi's `shortHash` (cyrb53 style, over UTF-16 units) so shortened ids match the ones Pi sent.
pub(crate) fn short_hash(s: &str) -> String {
    let mut h1: u32 = 0xdead_beef;
    let mut h2: u32 = 0x41c6_ce57;
    for ch in s.encode_utf16() {
        h1 = (h1 ^ u32::from(ch)).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ u32::from(ch)).wrapping_mul(1_597_334_677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507) ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507) ^ (h1 ^ (h1 >> 13)).wrapping_mul(3_266_489_909);
    format!("{}{}", radix36(h2), radix36(h1))
}

fn radix36(mut n: u32) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8_lossy(&out).into_owned()
}

/// The provider value Pi maps a thinking level to (`thinkingLevelMap`): `Some(None)` when the level is explicitly
/// unsupported, `None` when the model has no entry.
#[expect(clippy::option_option, reason = "Pi's map has absent, null and string entries")]
pub(crate) fn mapped_level(model: &Model, level: ThinkingLevel) -> Option<Option<&str>> {
    model
        .thinking_level_map
        .as_ref()
        .and_then(|m| m.get(level.as_str()))
        .map(Option::as_deref)
}

/// Pi's `clampThinkingLevel`: the nearest level the model supports (higher first, then lower).
pub(crate) fn clamp_level(model: &Model, level: ThinkingLevel) -> ThinkingLevel {
    let supported = |l: ThinkingLevel| {
        if !model.reasoning {
            return l == ThinkingLevel::Off;
        }
        match mapped_level(model, l) {
            Some(None) => false,
            Some(Some(_)) => true,
            None => !matches!(l, ThinkingLevel::Xhigh | ThinkingLevel::Max),
        }
    };
    let all = ThinkingLevel::ALL;
    let i = all.iter().position(|l| *l == level).unwrap_or(0);
    all[i..]
        .iter()
        .chain(all[..i].iter().rev())
        .copied()
        .find(|l| supported(*l))
        .unwrap_or(ThinkingLevel::Off)
}

/// Pi's default thinking budget per level (`xhigh` and `max` use `high`'s).
pub(crate) fn thinking_budget(level: ThinkingLevel) -> u64 {
    match level {
        ThinkingLevel::Off | ThinkingLevel::Minimal => 1024,
        ThinkingLevel::Low => 2048,
        ThinkingLevel::Medium => 8192,
        ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => 16384,
    }
}

/// Tokens always left for the answer when thinking shares the output limit.
pub(crate) const MIN_ANSWER_TOKENS: u64 = 1024;

/// The index of the last good response with usage: the message the input estimate is anchored on.
fn anchor_index(req: &StreamRequest) -> Option<usize> {
    let from = req.anchor_from.min(req.messages.len());
    req.messages[from..]
        .iter()
        .rposition(|m| match m {
            Message::Assistant(a) => {
                !matches!(a.stop_reason, StopReason::Error | StopReason::Aborted) && a.usage.context_tokens() > 0
            }
            _ => false,
        })
        .map(|i| i + from)
}

/// Pi's `estimateContextTokens`: the last good response's usage plus an estimate of what came after it
/// (3.5 characters per token, 4800 characters per image). The usage has the system prompt and the tools in it; without one
/// they are estimated too.
fn estimate_tokens(req: &StreamRequest) -> u64 {
    let chars = |blocks: &[ContentBlock]| -> usize {
        blocks
            .iter()
            .map(|b| match b {
                ContentBlock::Text(t) => t.text.chars().count(),
                ContentBlock::Thinking(t) => t.thinking.chars().count(),
                ContentBlock::ToolCall(c) => c.name.len() + c.arguments.to_string().len(),
                _ => 4800,
            })
            .sum()
    };
    let start = anchor_index(req);
    let mut tokens = 0;
    let mut text = 0;
    let tail = if let Some(i) = start {
        if let Message::Assistant(a) = &req.messages[i] {
            tokens = a.usage.context_tokens() + a.usage.output;
        }
        &req.messages[i + 1..]
    } else {
        text = system_text(req).chars().count() + serde_json::to_string(&req.tools).map_or(0, |t| t.len());
        &req.messages[..]
    };
    for m in tail {
        text += match m {
            Message::User(u) => chars(&u.content.to_blocks()),
            Message::Assistant(a) => chars(&a.content),
            Message::ToolResult(r) => chars(&r.content),
            _ => 0,
        };
    }
    tokens + (text as u64 * 2).div_ceil(7)
}

/// Pi's `clampMaxTokensToContext`: fits the output limit into the context window, leaving a margin for the
/// input being counted higher than estimated.
pub(crate) fn clamp_to_context(req: &StreamRequest, max_tokens: u64) -> u64 {
    clamp_for_input(req, max_tokens, estimate_tokens(req))
}

/// [`clamp_to_context`] for the given input token count.
fn clamp_for_input(req: &StreamRequest, max_tokens: u64, input: u64) -> u64 {
    let window = req.model.context_window;
    if window == 0 {
        return max_tokens.max(1);
    }
    let margin = 4096.max((input * 15).div_ceil(100));
    let mut room = window.saturating_sub(input + margin);
    if room < 32768 {
        room = 32768.min(window.saturating_sub(input + 4096));
    }
    max_tokens.min(room.max(1))
}

/// The smallest output limit a request is sent with once the context window has clamped it (see [`output_limit`]).
pub(crate) const MIN_CLAMPED_OUTPUT_TOKENS: u64 = 4096;

/// [`clamp_to_context`] for a request that is sent. When the window leaves less than the smaller of the asked limit and
/// [`MIN_CLAMPED_OUTPUT_TOKENS`] for the answer, a request of an overflow-recovering run is not sent: it fails as a context
/// overflow, which the agent answers by compacting and retrying. Sent with a limit of a few tokens, Anthropic drops the
/// thinking and the answer is cut off, and the model repeats the refused calls.
///
/// The refusal uses the same estimate as the clamp, so a request that is sent is never clamped below the floor. The
/// estimate can overcount what the window holds (the anchor is the last usage, the tail is estimated), so a request that
/// would fit can be refused: the run then compacts once more, which costs a compaction rather than the run. Other runs
/// (no compaction to retry with) are sent with the clamped limit, as before.
pub(crate) fn output_limit(req: &StreamRequest, max_tokens: u64) -> spidair_types::Result<u64> {
    let clamped = clamp_to_context(req, max_tokens);
    let floor = max_tokens.min(MIN_CLAMPED_OUTPUT_TOKENS);
    if req.overflow_recovery && clamped < floor {
        return Err(spidair_types::Error::Config(format!(
            "context window exceeded: the input leaves {clamped} output tokens, under the {floor} needed"
        )));
    }
    Ok(clamped)
}

/// Pi's `calculateCost`: dollar cost of `usage` at the model's prices (tiers by input size, 1 h cache writes
/// at twice the input price).
pub(crate) fn calculate_cost(model: &Model, usage: &mut Usage) {
    let input_tokens = usage.input + usage.cache_read + usage.cache_write;
    let c = &model.cost;
    let mut rates = (c.input, c.output, c.cache_read, c.cache_write);
    let mut threshold = None;
    for t in c.tiers.iter().flatten() {
        if input_tokens > t.input_tokens_above && threshold.is_none_or(|th| t.input_tokens_above > th) {
            rates = (t.input, t.output, t.cache_read, t.cache_write);
            threshold = Some(t.input_tokens_above);
        }
    }
    #[expect(clippy::cast_precision_loss, reason = "token counts are far below 2^52")]
    let per = |rate: f64, n: u64| rate * n as f64 / 1e6;
    let long = usage.cache_write_1h.unwrap_or(0);
    let short = usage.cache_write.saturating_sub(long);
    let cost = &mut usage.cost;
    cost.input = per(rates.0, usage.input);
    cost.output = per(rates.1, usage.output);
    cost.cache_read = per(rates.2, usage.cache_read);
    cost.cache_write = per(rates.3, short) + per(rates.0 * 2.0, long);
    cost.total = cost.input + cost.output + cost.cache_read + cost.cache_write;
    cost.total_from_provider = Some(false);
}

/// Pi's `parseToolCallArguments`: the streamed JSON as an object, repaired if needed; on failure `{}` and why.
pub(crate) fn parse_arguments(json: &str) -> (Value, Option<String>) {
    if json.trim().is_empty() {
        return (Value::Object(Map::new()), None);
    }
    let parsed =
        serde_json::from_str::<Value>(json).or_else(|e| serde_json::from_str(&repair_json(json)).map_err(|_| e));
    match parsed {
        Ok(v @ Value::Object(_)) => (v, None),
        Ok(_) => (
            Value::Object(Map::new()),
            Some(format!(
                "Tool arguments must be a JSON object\n\nReceived arguments:\n{json}"
            )),
        ),
        Err(e) => (
            Value::Object(Map::new()),
            Some(format!("{e}\n\nReceived arguments:\n{json}")),
        ),
    }
}

/// Pi's `repairJson`: escapes raw control characters inside strings and doubles backslashes before invalid
/// escape characters.
fn repair_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut chars = json.chars().peekable();
    while let Some(c) = chars.next() {
        if !in_string {
            in_string = c == '"';
            out.push(c);
            continue;
        }
        match c {
            '"' => {
                in_string = false;
                out.push(c);
            }
            '\\' => match chars.peek() {
                Some(n) if "\"\\/bfnrtu".contains(*n) => {
                    out.push(c);
                    out.push(chars.next().unwrap_or_default());
                }
                _ => out.push_str("\\\\"),
            },
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Prompt cache retention: Pi's default `short`, `long` with `PI_CACHE_RETENTION=long` (spidair sets it).
pub(crate) fn long_cache_retention() -> bool {
    retention_is_long(std::env::var("PI_CACHE_RETENTION").ok().as_deref())
}

/// Whether a `PI_CACHE_RETENTION` value asks for the long (1 h) retention.
fn retention_is_long(value: Option<&str>) -> bool {
    value == Some("long")
}

/// A `compat` switch of the model, when set.
pub(crate) fn compat_bool(model: &Model, key: &str) -> Option<bool> {
    model.compat.as_ref()?.get(key)?.as_bool()
}

/// A string `compat` switch of the model, when set.
pub(crate) fn compat_str<'a>(model: &'a Model, key: &str) -> Option<&'a str> {
    model.compat.as_ref()?.get(key)?.as_str()
}

/// A `compat` duration of the model in whole seconds, when set above zero.
pub(crate) fn compat_secs(model: &Model, key: &str) -> Option<std::time::Duration> {
    model
        .compat
        .as_ref()?
        .get(key)?
        .as_u64()
        .filter(|&s| s > 0)
        .map(std::time::Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spidair_types::{CostTier, Message, ModelCost, StreamRequest, ToolCall, UserMessage};

    fn model() -> Model {
        Model {
            id: "m".into(),
            api: "anthropic-messages".into(),
            provider: "p".into(),
            reasoning: true,
            context_window: 200_000,
            max_tokens: 64_000,
            ..Model::default()
        }
    }

    #[test]
    fn transform_drops_foreign_thinking_and_answers_orphans() {
        let mut req = StreamRequest::new(model());
        let foreign = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(spidair_types::ThinkingContent {
                    thinking: "hmm".into(),
                    thinking_signature: Some("s".into()),
                    redacted: None,
                }),
                ContentBlock::ToolCall(ToolCall::new("call|x/y", "read", json!({}))),
            ],
            api: "openai-responses".into(),
            provider: "openai".into(),
            model: "gpt".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        let failed = AssistantMessage {
            stop_reason: StopReason::Error,
            ..foreign.clone()
        };
        let result = ToolResultMessage {
            tool_call_id: "call|x/y".into(),
            tool_name: "read".into(),
            content: vec![
                ContentBlock::image("AA", "image/png"),
                ContentBlock::image("BB", "image/png"),
            ],
            ..ToolResultMessage::default()
        };
        req.messages = vec![
            UserMessage::new(vec![ContentBlock::image("AA", "image/png")]).into(),
            foreign.clone().into(),
            result.into(),
            failed.into(),
            foreign.into(),
            UserMessage::new("next").into(),
        ];
        let out = transform(&req, &safe_id);
        assert_eq!(out.len(), 6);
        let Prepared::User(blocks, false) = &out[0] else {
            panic!()
        };
        assert_eq!(blocks[0].as_text(), Some(NO_VISION_USER));
        let Prepared::Assistant(a) = &out[1] else { panic!() };
        assert_eq!(a.content.len(), 1);
        assert_eq!(a.tool_calls().next().unwrap().id, "call_x_y");
        let Prepared::ToolResult(r) = &out[2] else { panic!() };
        assert_eq!((r.tool_call_id.as_str(), r.content.len()), ("call_x_y", 1));
        let Prepared::ToolResult(orphan) = &out[4] else {
            panic!()
        };
        assert!(orphan.is_error);
        // typed prompts are text blocks now, so they are not sent as a plain string
        assert!(matches!(&out[5], Prepared::User(_, false)));
    }

    #[test]
    fn levels_budgets_and_context() {
        let mut m = model();
        assert_eq!(clamp_level(&m, ThinkingLevel::Max), ThinkingLevel::High);
        m.thinking_level_map = Some([("max".to_owned(), Some("max".to_owned())), ("off".to_owned(), None)].into());
        assert_eq!(clamp_level(&m, ThinkingLevel::Xhigh), ThinkingLevel::Max);
        assert_eq!(clamp_level(&m, ThinkingLevel::Off), ThinkingLevel::Minimal);
        assert_eq!(mapped_level(&m, ThinkingLevel::Off), Some(None));
        m.reasoning = false;
        assert_eq!(clamp_level(&m, ThinkingLevel::High), ThinkingLevel::Off);
        assert_eq!(thinking_budget(ThinkingLevel::Medium), 8192);
        let mut req = StreamRequest::new(m);
        req.system_prompt = "x".repeat(700);
        req.messages = vec![UserMessage::new(vec![ContentBlock::image("A", "image/png")]).into()];
        assert_eq!(estimate_tokens(&req), (700 + 2 + 4800) * 2 / 7);
        req.model.context_window = 200_000;
        assert_eq!(clamp_to_context(&req, 64_000), 64_000);
        req.model.context_window = 32_768;
        assert_eq!(clamp_to_context(&req, 30_000), 32_768 - 1572 - 4096);
        let done = AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 30_000,
                output: 100,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        req.messages.push(done.into());
        req.messages.push(UserMessage::new("hi").into());
        assert_eq!(clamp_to_context(&req, 16_384), 1);
        req.overflow_recovery = true;
        assert!(output_limit(&req, 16_384).is_err_and(|e| e.to_string().contains("context window exceeded")));
        req.model.context_window = 0;
        assert_eq!(clamp_to_context(&req, 0), 1);
    }

    #[test]
    fn the_output_limit_refuses_a_clamp_below_the_floor_and_keeps_a_small_ask() {
        let mut req = StreamRequest::new(model());
        req.model.context_window = 45_000;
        req.messages = vec![UserMessage::new("x".repeat(139_998)).into()];
        // 40,000 input tokens leave 904 under the window's 4096 margin: under the 4096 floor, so refused
        assert_eq!(clamp_to_context(&req, 60_000), 904);
        assert_eq!(
            output_limit(&req, 60_000).ok(),
            Some(904),
            "a run without the overflow recovery is sent"
        );
        req.overflow_recovery = true;
        assert!(output_limit(&req, 60_000).is_err());
        // an ask of 500 is not clamped below what it asked for, so it is sent
        assert_eq!(output_limit(&req, 500).ok(), Some(500));
    }

    #[test]
    fn a_recovery_run_refuses_a_request_the_estimate_leaves_no_room_for_even_when_the_usage_fits() {
        // The overcount case, documented: the last usage (20,000) leaves 20,904 tokens of room, but the estimate adds
        // 40,000 tokens of tail and leaves 1. A recovery run is refused and compacts once more; a run without recovery is
        // sent with the clamp, as before.
        let mut req = StreamRequest::new(model());
        req.model.context_window = 45_000;
        let answered = AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 20_000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        req.messages = vec![answered.into(), UserMessage::new("x".repeat(139_998)).into()];
        assert_eq!(estimate_tokens(&req), 60_000);
        assert_eq!(clamp_to_context(&req, 60_000), 1);
        assert_eq!(output_limit(&req, 60_000).ok(), Some(1), "no recovery: sent as before");
        req.overflow_recovery = true;
        assert!(output_limit(&req, 60_000).is_err_and(|e| e.to_string().contains("context window exceeded")));
    }

    #[test]
    fn a_kept_assistant_before_the_anchor_from_is_no_anchor() {
        // A compaction kept the summary, an assistant whose usage (55,000) counts the context before it, and a user message.
        // Counted as the anchor, that usage leaves 703 tokens for the answer; past the kept range there is no anchor and the
        // estimate of the kept messages (about 400 tokens) leaves the whole limit.
        let mut req = StreamRequest::new(model());
        req.model.context_window = 60_000;
        let kept = AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 55_000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        req.messages = vec![
            UserMessage::new("s".repeat(700)).into(),
            kept.into(),
            UserMessage::new("y".repeat(700)).into(),
        ];
        assert_eq!(anchor_index(&req), Some(1));
        assert_eq!(clamp_to_context(&req, 8192), 704);
        req.anchor_from = 2;
        assert_eq!(anchor_index(&req), None);
        assert_eq!(clamp_to_context(&req, 8192), 8192);
        // The next answer is one: its usage (20,000) and the message after it (200) leave 35,704 of the 60,000.
        let answered = AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 20_000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        req.messages
            .extend([answered.into(), UserMessage::new("z".repeat(700)).into()]);
        assert_eq!(clamp_to_context(&req, 60_000), 35_704);
    }

    #[test]
    fn cost_uses_tiers_and_long_writes() {
        let mut m = model();
        m.cost = ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
            tiers: Some(vec![CostTier {
                input: 6.0,
                output: 30.0,
                cache_read: 0.6,
                cache_write: 7.5,
                input_tokens_above: 200_000,
            }]),
        };
        let mut u = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_write: 2_000_000,
            cache_write_1h: Some(1_000_000),
            ..Usage::default()
        };
        calculate_cost(&m, &mut u);
        assert!((u.cost.input - 6.0).abs() < 1e-9);
        assert!((u.cost.cache_write - (7.5 + 12.0)).abs() < 1e-9);
        assert!((u.cost.total - (6.0 + 30.0 + 19.5)).abs() < 1e-9);
        let mut small = Usage {
            input: 1000,
            ..Usage::default()
        };
        calculate_cost(&m, &mut small);
        assert!((small.cost.input - 0.003).abs() < 1e-12);
    }

    #[test]
    fn arguments_parse_and_repair() {
        assert_eq!(parse_arguments(" "), (json!({}), None));
        assert_eq!(parse_arguments(r#"{"a":1}"#), (json!({"a": 1}), None));
        assert_eq!(parse_arguments("{\"a\":\"x\ny\\q\"}"), (json!({"a": "x\ny\\q"}), None));
        assert_eq!(parse_arguments("{\"a\":\"\u{1}\"}").0, json!({"a": "\u{1}"}));
        let (v, err) = parse_arguments("[1]");
        assert_eq!(v, json!({}));
        assert!(err.unwrap().starts_with("Tool arguments must be"));
        assert!(
            parse_arguments("{\"a\":")
                .1
                .unwrap()
                .contains("Received arguments:\n{\"a\":")
        );
    }

    #[test]
    fn hashes_match_pi() {
        // values from Pi's shortHash in node
        assert_eq!(short_hash(""), "k4n83c7h0j2b");
        assert_eq!(short_hash("call|abc"), "pim17vrqegee");
        assert_eq!(safe_id("a.b|c"), "a_b_c");
        assert_eq!(radix36(0), "0");
    }

    fn thinking(text: &str, signature: Option<&str>, redacted: Option<bool>) -> ContentBlock {
        ContentBlock::Thinking(spidair_types::ThinkingContent {
            thinking: text.into(),
            thinking_signature: signature.map(str::to_owned),
            redacted,
        })
    }

    /// A completed reply from `provider` over `api` as model `model_id`.
    fn reply_from(provider: &str, api: &str, model_id: &str, content: Vec<ContentBlock>) -> Message {
        AssistantMessage {
            content,
            api: api.into(),
            provider: provider.into(),
            model: model_id.into(),
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        }
        .into()
    }

    #[test]
    fn the_system_prompt_is_the_request_prompt_then_the_system_messages() {
        let mut req = StreamRequest::new(model());
        req.messages = vec![Message::System(spidair_types::SystemMessage {
            content: UserContent::from("rules"),
            ..spidair_types::SystemMessage::default()
        })];
        assert_eq!(system_text(&req), "rules", "an empty request prompt adds no part");
        req.system_prompt = "base".into();
        assert_eq!(system_text(&req), "base\n\nrules");
    }

    #[test]
    fn an_orphaned_tool_call_is_answered_under_its_own_id_and_name() {
        let call = AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new("c1", "read", json!({})))],
            api: "anthropic-messages".into(),
            provider: "p".into(),
            model: "m".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        };
        let mut req = StreamRequest::new(model());
        req.messages = vec![call.into(), UserMessage::new("next").into()];
        let out = transform(&req, &safe_id);
        let Prepared::ToolResult(orphan) = &out[1] else {
            panic!()
        };
        assert_eq!(
            (orphan.tool_call_id.as_str(), orphan.tool_name.as_str()),
            ("c1", "read")
        );
        assert!(orphan.is_error);
    }

    /// The text blocks of a prepared user message (an orphan result is one).
    fn orphan_text(p: &Prepared) -> Vec<&str> {
        match p {
            Prepared::User(blocks, false) => blocks.iter().filter_map(ContentBlock::as_text).collect(),
            _ => Vec::new(),
        }
    }

    /// A tool result for call `id` with the text `text`.
    fn result_for(id: &str, text: &str) -> Message {
        ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text(text)],
            ..ToolResultMessage::default()
        }
        .into()
    }

    /// An assistant turn with one call `id`, ending with `stop_reason`.
    fn call_turn(id: &str, stop_reason: StopReason) -> Message {
        AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new(id, "read", json!({})))],
            api: "anthropic-messages".into(),
            provider: "p".into(),
            model: "m".into(),
            stop_reason,
            ..AssistantMessage::default()
        }
        .into()
    }

    #[test]
    fn a_late_tool_result_replaces_the_synthetic_answer_of_its_call() {
        // Two panes: the other pane's user message closed the call, then this pane's result arrives.
        let mut req = StreamRequest::new(model());
        req.messages = vec![
            call_turn("c1", StopReason::ToolUse),
            UserMessage::new("from the other pane").into(),
            result_for("c1", "done"),
        ];
        let out = transform(&req, &safe_id);
        assert_eq!(out.len(), 3);
        assert!(matches!(&out[0], Prepared::Assistant(_)));
        let Prepared::ToolResult(answer) = &out[1] else {
            panic!()
        };
        assert_eq!((answer.tool_call_id.as_str(), answer.is_error), ("c1", false));
        assert_eq!(answer.content[0].as_text(), Some("done"));
        assert!(matches!(&out[2], Prepared::User(..)));
    }

    #[test]
    fn a_tool_result_whose_call_is_not_before_it_is_sent_as_user_text() {
        let mut req = StreamRequest::new(model());
        // a result first, with no call anywhere before it
        req.messages = vec![result_for("x", "ok"), UserMessage::new("next").into()];
        let out = transform(&req, &safe_id);
        assert_eq!(out.len(), 2);
        assert_eq!(orphan_text(&out[0]), vec![ORPHAN_RESULT, "ok"]);
        assert!(matches!(&out[1], Prepared::User(_, false)));

        // a call, a user message that closes it, then its result: the late result replaces the placeholder (paired)
        req.messages = vec![
            call_turn("x", StopReason::ToolUse),
            UserMessage::new("between").into(),
            result_for("x", "ok"),
        ];
        let (out, marks, _) = transform_marked(&req, &safe_id);
        assert_eq!(out.len(), 3);
        let Prepared::ToolResult(answer) = &out[1] else {
            panic!()
        };
        assert_eq!((answer.tool_call_id.as_str(), answer.is_error), ("x", false));
        assert!(matches!(&out[2], Prepared::User(_, false)));
        assert_eq!(
            marks,
            vec![0, 1, 3, 3],
            "one prepared message per result keeps the marks aligned"
        );

        // two calls, the first answered, then a result with no call while the second is open: the open call is closed
        // before the text, and its late result replaces that placeholder, so no text comes between call and results
        let two_calls: Message = AssistantMessage {
            content: vec![
                ContentBlock::ToolCall(ToolCall::new("x", "read", json!({}))),
                ContentBlock::ToolCall(ToolCall::new("y", "read", json!({}))),
            ],
            api: "anthropic-messages".into(),
            provider: "p".into(),
            model: "m".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        }
        .into();
        req.messages = vec![
            two_calls,
            result_for("x", "one"),
            result_for("z", "stray"),
            result_for("y", "two"),
        ];
        let (out, marks, _) = transform_marked(&req, &safe_id);
        assert_eq!(out.len(), 4);
        let Prepared::ToolResult(second) = &out[2] else {
            panic!()
        };
        assert_eq!((second.tool_call_id.as_str(), second.is_error), ("y", false));
        assert_eq!(orphan_text(&out[3]), vec![ORPHAN_RESULT, "stray"]);
        assert_eq!(marks, vec![0, 1, 2, 4, 4]);
    }

    #[test]
    fn a_tool_result_of_a_failed_turn_or_without_a_call_is_sent_as_user_text() {
        let mut req = StreamRequest::new(model());
        req.messages = vec![
            UserMessage::new("a").into(),
            call_turn("c1", StopReason::Error),
            result_for("c1", "after an error"),
            call_turn("c2", StopReason::ToolUse),
            result_for("c2", "first"),
            result_for("c2", "second"),
            result_for("c9", "never called"),
        ];
        let out = transform(&req, &safe_id);
        // the failed turn is dropped, so its result has no call before it: user text, like the others
        assert_eq!(out.len(), 6, "{out:?}");
        assert_eq!(orphan_text(&out[1]), vec![ORPHAN_RESULT, "after an error"]);
        assert!(matches!(&out[2], Prepared::Assistant(_)));
        let Prepared::ToolResult(answer) = &out[3] else {
            panic!()
        };
        assert_eq!(
            (answer.tool_call_id.as_str(), answer.content[0].as_text()),
            ("c2", Some("first"))
        );
        assert_eq!(
            orphan_text(&out[4]),
            vec![ORPHAN_RESULT, "second"],
            "a second result of a call is user text"
        );
        assert_eq!(orphan_text(&out[5]), vec![ORPHAN_RESULT, "never called"]);
    }

    #[test]
    fn a_reply_of_the_same_model_keeps_thinking_that_has_text_a_signature_or_is_redacted() {
        let mut req = StreamRequest::new(model());
        req.messages = vec![reply_from(
            "p",
            "anthropic-messages",
            "m",
            vec![
                thinking("", None, Some(true)),
                thinking("", Some("enc"), None),
                thinking("why", None, None),
                thinking("  ", None, None),
            ],
        )];
        let out = transform(&req, &safe_id);
        let Prepared::Assistant(a) = &out[0] else { panic!() };
        assert_eq!(
            a.content,
            vec![
                thinking("", None, Some(true)),
                thinking("", Some("enc"), None),
                thinking("why", None, None),
            ],
            "only the empty unsigned block goes"
        );
    }

    #[test]
    fn a_reply_of_another_provider_api_or_model_loses_its_thinking_and_text_signatures() {
        let signed_text = ContentBlock::Text(spidair_types::TextContent {
            text: "hi".into(),
            text_signature: Some("sig".into()),
        });
        let reply = |provider: &str, api: &str, model_id: &str| {
            reply_from(
                provider,
                api,
                model_id,
                vec![thinking("why", Some("sig"), None), signed_text.clone()],
            )
        };
        for other in [
            reply("q", "anthropic-messages", "m"),
            reply("p", "openai-responses", "m"),
            reply("p", "anthropic-messages", "other"),
        ] {
            let mut req = StreamRequest::new(model());
            req.messages = vec![other];
            let out = transform(&req, &safe_id);
            let Prepared::Assistant(a) = &out[0] else { panic!() };
            assert_eq!(a.content, vec![ContentBlock::text("hi")]);
        }
    }

    #[test]
    fn safe_id_keeps_letters_digits_underscores_and_dashes() {
        assert_eq!(safe_id("abc-XYZ_09"), "abc-XYZ_09");
        assert_eq!(safe_id("a.b|c é"), "a_b_c__");
    }

    #[test]
    fn the_estimate_counts_every_kind_of_message_block() {
        let mut req = StreamRequest::new(model());
        req.messages = vec![
            UserMessage::new("u".repeat(100)).into(),
            AssistantMessage {
                content: vec![
                    ContentBlock::text("t".repeat(50)),
                    thinking(&"h".repeat(30), None, None),
                    ContentBlock::ToolCall(ToolCall::new("c", "read", json!({"a": "bc"}))),
                ],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            }
            .into(),
            ToolResultMessage {
                tool_call_id: "c".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::text("r".repeat(60))],
                ..ToolResultMessage::default()
            }
            .into(),
        ];
        // 100 + 50 + 30 + ("read" 4 + {"a":"bc"} 10) + 60 characters, and "[]" for the empty tools: 256 characters,
        // 512 / 7 rounded up
        assert_eq!(estimate_tokens(&req), 74);
    }

    #[test]
    fn the_estimate_starts_after_the_last_response_with_usage_and_counts_that_usage() {
        let answered = AssistantMessage {
            content: vec![ContentBlock::text("t".repeat(50))],
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 1000,
                output: 100,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        let mut req = StreamRequest::new(model());
        req.messages = vec![answered.into(), UserMessage::new("y".repeat(4)).into()];
        // the response's 1000 input and 100 output tokens, then the 4 characters after it (4 / 3.5 rounded up)
        assert_eq!(estimate_tokens(&req), 1100 + 2);
        // The provider counted the system prompt and the tools in that input. Counted again, they took the room of the
        // answer away: with 15,000 tokens of them, a request at 180,000 of 200,000 tokens was refused or cut to 904.
        req.system_prompt = "s".repeat(70_000);
        assert_eq!(estimate_tokens(&req), 1100 + 2);
    }

    #[test]
    fn a_failed_response_or_one_without_usage_does_not_start_the_estimate() {
        let failed = AssistantMessage {
            stop_reason: StopReason::Error,
            usage: Usage {
                input: 5000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        let mut req = StreamRequest::new(model());
        req.messages = vec![
            UserMessage::new("x".repeat(70)).into(),
            failed.into(),
            UserMessage::new("y".repeat(4)).into(),
        ];
        // 70 + 4 characters and "[]": 76 * 2 / 7 rounded up
        assert_eq!(estimate_tokens(&req), 22);
        req.messages = vec![
            UserMessage::new("x".repeat(70)).into(),
            reply_from("p", "anthropic-messages", "m", vec![ContentBlock::text("t".repeat(50))]),
            UserMessage::new("y".repeat(4)).into(),
        ];
        // 70 + 50 + 4 characters and "[]": 126 * 2 / 7 exactly
        assert_eq!(estimate_tokens(&req), 36);
    }

    #[test]
    fn the_context_clamp_leaves_a_margin_of_fifteen_percent_of_the_input() {
        let mut req = StreamRequest::new(model());
        req.model.context_window = 100_000;
        req.messages = vec![UserMessage::new("x".repeat(139_998)).into()];
        // 140,000 characters are 40,000 tokens; the margin is 15% of them (6,000), so the room is 54,000
        assert_eq!(estimate_tokens(&req), 40_000);
        assert_eq!(clamp_to_context(&req, 60_000), 54_000);
    }

    #[test]
    fn the_context_clamp_keeps_4096_tokens_for_the_answer_when_little_room_is_left() {
        let mut req = StreamRequest::new(model());
        req.model.context_window = 76_000;
        req.messages = vec![UserMessage::new("x".repeat(139_998)).into()];
        // room would be 76,000 - 40,000 - 6,000 = 30,000, under 32,768: 76,000 - 40,000 - 4,096 instead
        assert_eq!(clamp_to_context(&req, 60_000), 31_904);
    }

    #[test]
    fn a_cost_tier_applies_only_above_its_threshold_and_the_first_one_that_fits_wins() {
        let priced = |tiers: Vec<CostTier>| {
            let mut m = model();
            m.cost = ModelCost {
                input: 3.0,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
                tiers: Some(tiers),
            };
            m
        };
        let tier = |above: u64, cache_write: f64| CostTier {
            input: 6.0,
            output: 30.0,
            cache_read: 0.6,
            cache_write,
            input_tokens_above: above,
        };
        // the dollar cost of writing 1,000 cache tokens, for a request of `input` and `cache_read` input tokens too
        let write_cost = |m: &Model, input: u64, cache_read: u64| {
            let mut u = Usage {
                input,
                cache_read,
                cache_write: 1000,
                ..Usage::default()
            };
            calculate_cost(m, &mut u);
            u.cost.cache_write
        };
        let close = |got: f64, want: f64| assert!((got - want).abs() < 1e-12, "{got} != {want}");
        // 1 + 1 + 1000 input tokens: not above a threshold of 1002, so the base price (3.75 per million)
        close(write_cost(&priced(vec![tier(1002, 7.5)]), 1, 1), 0.00375);
        // above 1001: the tier price (7.5 per million)
        close(write_cost(&priced(vec![tier(1001, 7.5)]), 1, 1), 0.0075);
        // above both thresholds: the higher tier, listed second
        let two = vec![tier(100, 7.5), tier(200, 11.25)];
        close(write_cost(&priced(two), 300, 0), 0.01125);
        // equal thresholds: the first one listed
        let same = vec![tier(100, 7.5), tier(100, 11.25)];
        close(write_cost(&priced(same), 300, 0), 0.0075);
    }

    #[test]
    fn arguments_with_a_raw_newline_between_tokens_keep_it_and_inside_a_string_escape_it() {
        assert_eq!(parse_arguments("{\n\"a\": \"x\ny\"}").0, json!({"a": "x\ny"}));
    }

    #[test]
    fn a_valid_escape_after_a_raw_newline_keeps_its_meaning() {
        assert_eq!(parse_arguments("{\"a\":\"x\ny\\nz\"}").0, json!({"a": "x\ny\nz"}));
    }

    #[test]
    fn repaired_arguments_keep_characters_outside_the_basic_plane() {
        assert_eq!(parse_arguments("{\"a\":\"😀\n\"}").0, json!({"a": "😀\n"}));
    }

    #[test]
    fn only_the_long_value_of_the_retention_variable_asks_for_one_hour() {
        assert!(retention_is_long(Some("long")));
        assert!(!retention_is_long(Some("short")));
        assert!(!retention_is_long(Some("")));
        assert!(!retention_is_long(None));
    }

    #[test]
    fn the_process_environment_sets_the_retention() {
        // The variable is read from the environment of a child run of this test: this process's own environment is
        // left alone, since setting it needs `unsafe` in edition 2024.
        const EXPECT: &str = "SPIDAIR_RETENTION_EXPECT";
        if let Ok(expect) = std::env::var(EXPECT) {
            assert_eq!(long_cache_retention(), expect == "long");
            return;
        }
        for (value, expect) in [(Some("long"), "long"), (Some("short"), "short"), (None, "short")] {
            let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
            child
                .args([
                    "--exact",
                    "convert::tests::the_process_environment_sets_the_retention",
                    "--nocapture",
                ])
                .env(EXPECT, expect);
            match value {
                Some(v) => {
                    child.env("PI_CACHE_RETENTION", v);
                }
                None => {
                    child.env_remove("PI_CACHE_RETENTION");
                }
            }
            let out = child.output().expect("the child runs");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "{value:?}: {stdout}"
            );
        }
    }

    #[test]
    fn transform_marked_maps_each_message_to_its_prepared_index() {
        // A failed assistant turn is dropped by the transform: the message after it starts where it would have.
        let failed = AssistantMessage {
            stop_reason: StopReason::Error,
            ..AssistantMessage::default()
        };
        let req = StreamRequest {
            messages: vec![
                Message::User(UserMessage::new("a")),
                Message::Assistant(failed),
                Message::User(UserMessage::new("b")),
            ],
            ..StreamRequest::default()
        };
        let (prepared, marks, _) = transform_marked(&req, &safe_id);
        assert_eq!(prepared.len(), 2);
        assert_eq!(marks, [0, 1, 1, 2], "the dropped turn takes no prepared index");
    }
}
