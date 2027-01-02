//! Prompt-cache control for provider requests: the `cache_control` breakpoint cap, the order of the 1 h and 5 m
//! breakpoints, and the cache-bust check against the previous request of the same session (ported from
//! `extensions/cache-control/markers.ts` and `index.ts`).
//!
//! The breakpoints themselves are placed by each API module (`anthropic.rs`, `openai.rs`). This module works on the
//! finished body: it enforces the cap and the ttl order, then fingerprints that same body (the payload as sent).

use std::sync::Arc;

use serde_json::Value;
use spidair_types::{Message, Model};

use crate::convert::{compat_bool, long_cache_retention};
use crate::prefix::{Fingerprint, STABILITY_TAIL_TOKENS, find_bust, fingerprint};
use crate::stats::{CacheStats, CacheTicket, PreviousRequest, Rewind};

/// Most `cache_control` breakpoints Anthropic accepts in one request.
pub(crate) const MAX_BREAKPOINTS: usize = 4;
/// How many content blocks before a breakpoint Anthropic looks back for a cached prefix.
const LOOKBACK_BLOCKS: usize = 20;
const CACHE_CONTROL: &str = "cache_control";
/// Keys under which the body holds data, not parts the API takes a marker on: a tool call's arguments and a tool's
/// schema. A `cache_control` key there is a name of the tool's or the model's own, and is left alone. (The top-level
/// `input` of the Responses API is the conversation and is walked.)
const DATA: [&str; 5] = ["input", "input_schema", "parameters", "arguments", "args"];
/// Anthropic's order of breakpoints: a 1 h breakpoint must not follow a 5 m one in this order.
const WIRE_ORDER: [&str; 3] = ["tools", "system", "messages"];

/// A prompt-cache bust: the prompt prefix changed, so the provider reprocesses the changed part again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheBust {
    /// What changed and where, e.g. `system prompt changed (first difference at char 12001 of 12002: ...)`.
    pub reason: String,
    /// Tokens the provider will reprocess (an estimate: about four characters per token).
    pub reprocessed_tokens: u64,
}

/// What a bust was caused by, as its notifier is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BustCause {
    /// The request's model or its provider differs from the previous request's: it has no cache of the conversation. The
    /// operator asked for the switch, so the warning is for the screen only (the agent is not told of it).
    ModelSwitch,
    /// The request prefix changed under the same model: the tools, the system prompt, the messages or the fixed request
    /// settings. Not expected, so the agent is told of it.
    PrefixChange,
}

/// Receives the warning text of a bust and its cause, before its request is sent (see [`CacheOptions::notify`]).
pub type BustNotifier = Arc<dyn Fn(&str, BustCause) + Send + Sync>;

/// Prompt-cache settings of a provider.
#[derive(Clone)]
pub struct CacheOptions {
    /// Most `cache_control` breakpoints in one request, counting markers already in it. Anthropic allows 4; larger
    /// values are capped at 4, and 0 sends no markers at all.
    pub max_breakpoints: usize,
    /// Where each request, its usage and its bust are recorded, and the previous request each one is compared with.
    /// Keep a clone to read the report, and to call [`CacheStats::forget_previous`] after a compaction. A provider
    /// rebuilt for another model (a model switch) must get a clone of the same stats.
    pub stats: CacheStats,
    /// Called with the warning of each bust (`Prompt cache will be busted: ...`) and its cause before its request is
    /// sent: the host shows it as Node's `ctx.ui.notify` warning. `None` (the default) sends no warning.
    pub notify: Option<BustNotifier>,
    /// The prompt-cache lifetime: `Some(true)` asks for 1 h (writes cost 2x the input price), `Some(false)` for the
    /// 5 min default (1.25x). `None` reads `PI_CACHE_RETENTION` (`long` is 1 h), as Pi does.
    pub long_retention: Option<bool>,
}

impl Default for CacheOptions {
    fn default() -> Self {
        Self {
            max_breakpoints: MAX_BREAKPOINTS,
            stats: CacheStats::default(),
            notify: None,
            long_retention: None,
        }
    }
}

/// Whether a model's input is billed: its input, cache read or cache write price is above zero. A free model (a local
/// llama-swap server, cost 0) reprocesses a conversation at no cost, so a switch to it is recorded but not warned about.
pub fn bills_input(model: &Model) -> bool {
    model.cost.input > 0.0 || model.cost.cache_read > 0.0 || model.cost.cache_write > 0.0
}

/// What re-sending `tokens` costs after the cache expired, in dollars: nothing is cached any more, so the whole context
/// is written to the cache again, at the write rate for the request's ttl. `None` when that price is not set.
pub fn rewrite_cost(model: &Model, tokens: u64, long_retention: bool) -> Option<f64> {
    write_usd(model, tokens, long_retention_for(model, long_retention))
}

/// The cache retention of `model`: 1 hour with long retention, unless the model does not take it
/// (`supportsLongCacheRetention`), else 5 minutes.
pub fn cache_ttl_for(model: &Model, long_retention: bool) -> std::time::Duration {
    if long_retention_for(model, long_retention) {
        crate::expiry::CACHE_TTL_LONG
    } else {
        crate::expiry::CACHE_TTL_SHORT
    }
}

/// Whether a request of `model` asks for the 1 h cache: the host's retention (`long_retention`), unless the model does
/// not take long retention (`supportsLongCacheRetention`). Anthropic's `ttl: 1h` breakpoints follow this.
pub(crate) fn long_retention_for(model: &Model, long_retention: bool) -> bool {
    long_retention && compat_bool(model, "supportsLongCacheRetention").unwrap_or(true)
}

/// The price of writing a token to the cache, in dollars per million: Anthropic's 1 h write is 2x the input price, its
/// 5 min write is the model's cache-write price. Other APIs have their own write price (the chat-completions APIs charge no write).
fn write_price(model: &Model, long: bool) -> f64 {
    if long && model.api == "anthropic-messages" {
        2.0 * model.cost.input
    } else if model.api != "anthropic-messages" && model.cost.cache_write <= 0.0 {
        // An API without a cache-write price bills the re-sent prompt as input.
        model.cost.input
    } else {
        model.cost.cache_write
    }
}

/// The dollars of writing `tokens` to the cache at the write price for the ttl; `None` when that price is not set.
#[expect(
    clippy::cast_precision_loss,
    reason = "token counts stay far below 2^52; the cost is an estimate"
)]
fn write_usd(model: &Model, tokens: u64, long: bool) -> Option<f64> {
    let price = write_price(model, long);
    (price > 0.0).then(|| tokens as f64 * price / 1_000_000.0)
}

/// The price note of writing `tokens` to the cache for the request's ttl, e.g. ` (about $2.68 at $8/M cache write, 1h)`;
/// empty when the write is not priced.
fn write_note(model: &Model, tokens: u64, long: bool) -> String {
    let Some(usd) = write_usd(model, tokens, long) else {
        return String::new();
    };
    let ttl = match (model.api.as_str(), long) {
        ("anthropic-messages", true) => ", 1h",
        ("anthropic-messages", false) => ", 5m",
        _ => "",
    };
    let rate = if model.api != "anthropic-messages" && model.cost.cache_write <= 0.0 {
        "input"
    } else {
        "cache write"
    };
    format!(
        " (about {} at ${}/M {rate}{ttl})",
        format_usd(usd),
        write_price(model, long)
    )
}

/// The warning of a model switch that makes the next prompt write the conversation to the new model's cache: the new model
/// has no cache of it, so the whole context is written again. `None` for the same model, a free target model, or a context
/// within the tail tolerance. Priced at the new model's cache-write rate for the ttl its requests use.
pub fn model_switch_warning(from: &Model, to: &Model, context_tokens: u64, long_retention: bool) -> Option<String> {
    let same = from.provider == to.provider && from.id == to.id;
    if same || !bills_input(to) || context_tokens <= STABILITY_TAIL_TOKENS {
        return None;
    }
    let long = long_retention_for(to, long_retention);
    Some(format!(
        "Prompt cache will be busted by the switch to {}/{}: about {context_tokens} tokens will be re-written to the cache on the next prompt{}.",
        to.provider,
        to.id,
        write_note(to, context_tokens, long)
    ))
}

/// A dollar amount in a notice: cents, or `<$0.01` below a cent.
pub fn format_usd(usd: f64) -> String {
    if usd < 0.01 {
        "<$0.01".to_owned()
    } else {
        format!("${usd:.2}")
    }
}

/// The cache state of one provider: its options, its API (a request of another API has another fingerprint) and
/// whether its model's input is billed. The request it is compared with lives in [`CacheOptions::stats`], which every
/// provider of a run shares, so a provider rebuilt for another model still has the previous request.
pub(crate) struct Control {
    options: CacheOptions,
    api: String,
}

impl Default for Control {
    fn default() -> Self {
        Self::new(CacheOptions::default(), "")
    }
}

impl Control {
    pub(crate) fn new(options: CacheOptions, api: &str) -> Self {
        Self {
            options,
            api: api.to_owned(),
        }
    }

    /// Caps the breakpoints and orders their ttls in `body`, fingerprints it and checks it against the previous
    /// request of the same session (a new session starts with none). Records the request and returns the ticket for
    /// its usage.
    pub(crate) fn apply(
        &self,
        body: &mut Value,
        session: Option<&str>,
        model: &Model,
        messages: &[Message],
    ) -> CacheTicket {
        limit_breakpoints(body, self.options.max_breakpoints.min(MAX_BREAKPOINTS));
        order_ttls(body);
        let next = fingerprint(body);
        let wire_len = body["messages"].as_array().map_or(0, Vec::len);
        self.options
            .stats
            .remember_header(crate::stats::digest(messages), next.leading_digest(), wire_len);
        let (bust, taken) = self.check(session, model, next, messages);
        if let Some(b) = &bust {
            tracing::warn!(
                reason = %b.reason,
                reprocessed_tokens = b.reprocessed_tokens,
                "prompt cache will be busted"
            );
        }
        let ticket = self.options.stats.begin(&model.id, bust);
        self.options.stats.keep_replaced(ticket.seq(), taken);
        ticket
    }

    /// Compares `next` with the previous request of the same session and keeps `next` for the following one. The
    /// reprocessed tokens of a bust are scaled as Node does (see [`scale_factor`]). The warning goes to the notifier,
    /// if there is one; a change of model is warned about only when its input is billed.
    fn check(
        &self,
        session: Option<&str>,
        model: &Model,
        next: Fingerprint,
        messages: &[Message],
    ) -> (Option<CacheBust>, Option<PreviousRequest>) {
        let estimate = next.estimate();
        let leading = next.leading_digest();
        let rewind = self.options.stats.rewind();
        // What was taken out is kept to be put back if this request is refused and replaced.
        let taken = self.options.stats.take_previous();
        let previous = taken.as_ref().filter(|p| p.session.as_deref() == session);
        let mut bust = previous.and_then(|p| self.bust_from(p, model, &next));
        if let (Some(r), Some(_), Some(_)) = (&rewind, &previous, &bust)
            && self.rewind_keeps_cache(r, model, messages, leading)
        {
            bust = None;
            // Not a bust, so no warning: the log says why the history before this request's is not its head.
            spidair_types::log_line(&format!(
                "cache: moved back to {} kept wire messages; the cached prefix stays",
                r.wire_len
            ));
        }
        let switched = previous.is_some_and(|p| p.model != model.id || p.provider != model.provider);
        self.options.stats.remember_previous(PreviousRequest {
            session: session.map(str::to_owned),
            api: self.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            fingerprint: next,
            estimate,
        });
        if let (Some(b), Some(notify)) = (&bust, &self.options.notify)
            // A switch is warned about only when the model switched TO has a billed input (a free model costs
            // nothing to switch to). The price is read from the request's model, not frozen at the provider's
            // construction: `Agent::set_model` keeps the provider and a reused provider would stay silent on a
            // switch to a paid model (found by the cache gate test, 2026-12-09).
            && (!switched || bills_input(model))
        {
            let cause = if switched {
                BustCause::ModelSwitch
            } else {
                BustCause::PrefixChange
            };
            notify(&warning_text(b), cause);
        }
        (bust, taken)
    }

    /// Whether a move back to the kept messages `r` still has its cached prefix: the next request starts with the kept
    /// messages unchanged, its cache mark is within the provider's lifetime and (on Anthropic) no more than its
    /// look-back of blocks before the end of this request.
    fn rewind_keeps_cache(&self, r: &Rewind, model: &Model, messages: &[Message], leading: [u8; 32]) -> bool {
        if messages.len() < r.len
            || crate::stats::digest(&messages[..r.len]) != r.digest
            || r.leading != Some(leading)
            || r.provider != model.provider
            || r.model != model.id
            || r.api != model.api
        {
            return false;
        }
        let ttl = cache_ttl_for(model, self.options.long_retention.unwrap_or_else(long_cache_retention));
        let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
        if !within_lifetime(spidair_types::ids::now_ms(), r.marked_at, ttl_ms) {
            return false;
        }
        model.api != "anthropic-messages" || block_count(&messages[r.after_mark..]) <= LOOKBACK_BLOCKS
    }

    /// The bust of a request against the previous request `prev`: a diff of the two prompts when both go to the same
    /// provider and API, else the switch to another cache (the providers are named when the model id is the same).
    fn bust_from(&self, prev: &PreviousRequest, model: &Model, next: &Fingerprint) -> Option<CacheBust> {
        let raw = if prev.model == model.id && prev.provider != model.provider {
            let of = |provider: &str| format!("{provider}/{}", model.id);
            switched_bust(&of(&prev.provider), &of(&model.provider), prev.estimate)
        } else if prev.api != self.api || prev.provider != model.provider {
            switched_bust(&prev.model, &model.id, prev.estimate)
        } else {
            find_bust(&prev.fingerprint, next)
        }?;
        let scale = scale_factor(self.options.stats.last_real(), prev.estimate);
        Some(CacheBust {
            reprocessed_tokens: scaled_tokens(raw.reprocessed_tokens, scale),
            ..raw
        })
    }
}

/// The bust of a request of another API or provider than the previous one: the new model has no cache of this conversation, so
/// the whole previous request is reprocessed. Within the tail tolerance it is not a bust (see [`find_bust`]).
fn switched_bust(from: &str, to: &str, previous_estimate: u64) -> Option<CacheBust> {
    (previous_estimate > STABILITY_TAIL_TOKENS).then(|| CacheBust {
        reason: format!("switched from {from} to {to}: the new model has no cache of this conversation"),
        reprocessed_tokens: previous_estimate,
    })
}

/// Whether the cache mark at `marked_at` is no older than the provider's lifetime `ttl_ms` at `now`.
fn within_lifetime(now: u64, marked_at: u64, ttl_ms: u64) -> bool {
    now.saturating_sub(marked_at) <= ttl_ms
}

/// The content blocks of `messages` (a message counts its blocks; a type without blocks counts none).
fn block_count(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|m| match m {
            Message::User(u) => u.content.to_blocks().len(),
            Message::Assistant(a) => a.content.len(),
            Message::System(s) => s.content.to_blocks().len(),
            Message::ToolResult(r) => r.content.len(),
            _ => 0,
        })
        .sum()
}

/// The warning Node shows for a bust (`extensions/cache-control/index.ts`).
pub(crate) fn warning_text(bust: &CacheBust) -> String {
    format!(
        "Prompt cache will be busted: {}. About {} tokens will be reprocessed.",
        bust.reason, bust.reprocessed_tokens
    )
}

/// Node's scale of the estimate: the last request's real total over its estimate, 1 when either is unknown. The
/// estimate counts characters / 4, which overshoots real tokens (spidair#24).
#[expect(
    clippy::cast_precision_loss,
    reason = "token counts stay far below 2^52; the scale is an estimate"
)]
pub(crate) fn scale_factor(last_real: u64, last_estimate: u64) -> f64 {
    if last_real > 0 && last_estimate > 0 {
        last_real as f64 / last_estimate as f64
    } else {
        1.0
    }
}

/// `tokens` times `scale` (at most 1), rounded half up as `Math.round` does.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "token counts stay far below 2^52 and the product is never negative"
)]
pub(crate) fn scaled_tokens(tokens: u64, scale: f64) -> u64 {
    (tokens as f64 * scale.min(1.0)).round() as u64
}

/// The path of a value from the body root: object keys and array indices.
type Path = Vec<String>;

fn child(path: &[String], seg: &str) -> Path {
    let mut p = path.to_vec();
    p.push(seg.to_owned());
    p
}

/// Paths of the objects that carry a non-null `cache_control`, in Anthropic's order: tools, system, messages, then
/// the other keys. Inside a key, document order.
fn marker_paths(body: &Value) -> Vec<Path> {
    let Some(map) = body.as_object() else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by_key(|k| WIRE_ORDER.iter().position(|w| w == k).unwrap_or(WIRE_ORDER.len()));
    let mut out = Vec::new();
    for key in keys {
        walk(&map[key], std::slice::from_ref(key), &mut out);
    }
    out
}

fn walk(v: &Value, path: &[String], out: &mut Vec<Path>) {
    match v {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                walk(item, &child(path, &i.to_string()), out);
            }
        }
        Value::Object(map) => {
            if map.get(CACHE_CONTROL).is_some_and(|c| !c.is_null()) {
                out.push(path.to_vec());
            }
            for (k, v) in map {
                if k != CACHE_CONTROL && !DATA.contains(&k.as_str()) {
                    walk(v, &child(path, k), out);
                }
            }
        }
        _ => {}
    }
}

/// The object at `path`, mutably.
fn holder_mut<'a>(body: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter().try_fold(body, |v, seg| match v {
        Value::Array(items) => seg.parse::<usize>().ok().and_then(|i| items.get_mut(i)),
        Value::Object(map) => map.get_mut(seg),
        _ => None,
    })
}

/// The markers in the order they are removed when the cap is lowered. Kept longest, last to go: the rolling marker
/// (on the newest message that has one). Before it: the system prompt, then the system or developer messages, then
/// the tools (last tool first). First of all: the older messages, earliest first.
fn removal_order(body: &Value) -> Vec<Path> {
    let paths = marker_paths(body);
    let rolling = paths
        .iter()
        .filter(|p| p.first().is_some_and(|k| k == "messages"))
        .filter_map(|p| p.get(1)?.parse::<usize>().ok())
        .max();
    let is_system_message = |i: usize| matches!(body["messages"][i]["role"].as_str(), Some("system" | "developer"));
    // (rank, reversed): lower rank goes first; reversed keys go last-first.
    let rank = |p: &Path| -> (u8, bool) {
        match p.first().map(String::as_str) {
            Some("tools") => (1, true),
            Some("system") => (3, true),
            Some("messages") => {
                let i = p.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                if Some(i) == rolling {
                    (4, true)
                } else if is_system_message(i) {
                    (2, true)
                } else {
                    (0, false)
                }
            }
            _ => (0, false),
        }
    };
    let mut keyed: Vec<((u8, usize), Path)> = paths
        .into_iter()
        .enumerate()
        .map(|(idx, p)| {
            let (r, reversed) = rank(&p);
            ((r, if reversed { usize::MAX - idx } else { idx }), p)
        })
        .collect();
    keyed.sort_by_key(|(k, _)| *k);
    keyed.into_iter().map(|(_, p)| p).collect()
}

/// Removes markers until at most `cap` remain, in [`removal_order`].
pub(crate) fn limit_breakpoints(body: &mut Value, cap: usize) {
    let order = removal_order(body);
    let excess = order.len().saturating_sub(cap);
    for path in order.iter().take(excess) {
        if let Some(obj) = holder_mut(body, path).and_then(Value::as_object_mut) {
            obj.remove(CACHE_CONTROL);
        }
    }
}

/// Anthropic rejects a 1 h breakpoint after a 5 m one (`a ttl='1h' cache_control block must not come after a
/// ttl='5m'`). A later 1 h breakpoint drops to the 5 m default, so the request stays valid.
fn order_ttls(body: &mut Value) {
    let mut seen_short = false;
    for path in marker_paths(body) {
        let Some(cc) = holder_mut(body, &path).and_then(|h| h.get_mut(CACHE_CONTROL)) else {
            continue;
        };
        let long = cc.get("ttl").and_then(Value::as_str) == Some("1h");
        if !long {
            seen_short = true;
        } else if seen_short && let Some(obj) = cc.as_object_mut() {
            obj.remove("ttl");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cache_control_key_in_a_tools_data_is_not_a_marker() {
        let long = json!({"type": "ephemeral", "ttl": "1h"});
        let data = json!({"cache_control": {"type": "object"}});
        let mut body = json!({
            "tools": [{"name": "http", "input_schema": {"type": "object", "properties": data}}],
            "system": [{"type": "text", "text": "s", "cache_control": long}],
            "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t", "name": "http",
                    "input": {"body": data}}]},
                {"role": "user", "content": [{"type": "text", "text": "a", "cache_control": long}]},
                {"role": "user", "content": [{"type": "text", "text": "b", "cache_control": long}]},
            ],
            "functions": [{"parameters": data, "arguments": data, "args": data}],
        });
        let data_now = |body: &Value| {
            (
                body["tools"].clone(),
                body["messages"][0].clone(),
                body["functions"].clone(),
            )
        };
        let before = data_now(&body);
        order_ttls(&mut body);
        assert_eq!(body["system"][0]["cache_control"], long, "still an hour");
        limit_breakpoints(&mut body, 3);
        assert_eq!(marker_paths(&body).len(), 3);
        limit_breakpoints(&mut body, 0);
        assert_eq!(data_now(&body), before, "the data is as it was");
    }

    use std::sync::Mutex;

    use serde_json::json;

    use super::*;
    use crate::prefix::fingerprint as fingerprint_of;
    use crate::stats::CacheUsage;

    fn marked(text: &str) -> Value {
        json!({"type": "text", "text": text, "cache_control": {"type": "ephemeral"}})
    }

    fn markers(v: &Value) -> usize {
        marker_paths(v).len()
    }

    /// Five markers: the system prompt, two tools, an older assistant message and the newest user message.
    fn five_candidates() -> Value {
        json!({
            "system": [marked("sys")],
            "tools": [
                {"name": "read", "cache_control": {"type": "ephemeral"}},
                {"name": "bash", "cache_control": {"type": "ephemeral"}},
            ],
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": [marked("answer")]},
                {"role": "user", "content": [marked("newest")]},
            ],
        })
    }

    /// Whether the node at `path` holds a marker anywhere below it.
    fn marked_at(v: &Value, path: &[&str]) -> bool {
        let path: Path = path.iter().map(|s| (*s).to_owned()).collect();
        let mut cur = v;
        for seg in &path {
            let next = match cur {
                Value::Array(items) => seg.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => cur.get(seg),
            };
            match next {
                Some(x) => cur = x,
                None => return false,
            }
        }
        holds_marker(cur)
    }

    /// Whether `v` or anything below it has a non-null `cache_control`.
    fn holds_marker(v: &Value) -> bool {
        match v {
            Value::Array(items) => items.iter().any(holds_marker),
            Value::Object(map) => {
                map.get(CACHE_CONTROL).is_some_and(|c| !c.is_null()) || map.values().any(holds_marker)
            }
            _ => false,
        }
    }

    #[test]
    fn counts_every_marker() {
        assert_eq!(markers(&five_candidates()), 5);
        assert_eq!(markers(&json!({"a": {"cache_control": null}})), 0);
    }

    #[test]
    fn five_candidates_are_cut_to_four_and_the_older_message_goes_first() {
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 4);
        assert_eq!(markers(&body), 4);
        assert!(
            !marked_at(&body, &["messages", "1"]),
            "the older message gives way first"
        );
        assert!(marked_at(&body, &["messages", "2"]), "rolling marker kept");
        assert!(marked_at(&body, &["system", "0"]));
        assert!(marked_at(&body, &["tools", "0"]) && marked_at(&body, &["tools", "1"]));
    }

    #[test]
    fn then_the_last_tool_goes_before_the_system_prompt_and_the_rolling_marker() {
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 3);
        assert_eq!(markers(&body), 3);
        assert!(!marked_at(&body, &["tools", "1"]), "the last tool goes first");
        assert!(marked_at(&body, &["tools", "0"]), "earlier tools keep theirs");
        assert!(marked_at(&body, &["system", "0"]));
        assert!(marked_at(&body, &["messages", "2"]));
    }

    #[test]
    fn lowering_the_cap_keeps_the_rolling_marker_first_then_the_system_prompt() {
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 2);
        assert_eq!(markers(&body), 2);
        assert!(marked_at(&body, &["messages", "2"]), "rolling marker kept");
        assert!(marked_at(&body, &["system", "0"]), "system prompt kept over tools");
        assert!(!marked_at(&body, &["tools", "0"]) && !marked_at(&body, &["tools", "1"]));
    }

    #[test]
    fn a_lower_cap_never_removes_the_rolling_marker_while_others_remain() {
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 1);
        assert_eq!(markers(&body), 1);
        assert!(marked_at(&body, &["messages", "2"]));
    }

    #[test]
    fn cap_zero_removes_all_and_a_cap_above_the_count_changes_nothing() {
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 0);
        assert_eq!(markers(&body), 0);
        let mut body = five_candidates();
        limit_breakpoints(&mut body, 9);
        assert_eq!(body, five_candidates());
    }

    #[test]
    fn openai_system_message_outlives_the_tools() {
        let mut body = json!({
            "messages": [
                {"role": "system", "content": [marked("sys")]},
                {"role": "user", "content": [marked("hi")]},
            ],
            "tools": [{"type": "function", "function": {"name": "read"}, "cache_control": {"type": "ephemeral"}}],
        });
        limit_breakpoints(&mut body, 2);
        assert_eq!(markers(&body), 2);
        assert!(marked_at(&body, &["messages", "0"]));
        assert!(marked_at(&body, &["messages", "1"]));
        assert!(!marked_at(&body, &["tools", "0"]));
    }

    fn one_hour() -> Value {
        json!({"type": "ephemeral", "ttl": "1h"})
    }

    #[test]
    fn a_one_hour_breakpoint_after_a_five_minute_one_drops_to_the_default() {
        let mut body = json!({
            "tools": [{"name": "a", "cache_control": {"type": "ephemeral"}}],
            "system": [{"type": "text", "text": "sys", "cache_control": one_hour()}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "q", "cache_control": one_hour()}]}],
        });
        order_ttls(&mut body);
        assert!(body["tools"][0]["cache_control"].get("ttl").is_none());
        assert!(
            body["system"][0]["cache_control"].get("ttl").is_none(),
            "after a 5m tool"
        );
        assert!(
            body["messages"][0]["content"][0]["cache_control"].get("ttl").is_none(),
            "after a 5m tool"
        );
    }

    #[test]
    fn one_hour_breakpoints_stay_when_they_come_first_in_wire_order() {
        let mut body = json!({
            "tools": [{"name": "a", "cache_control": one_hour()}],
            "system": [{"type": "text", "text": "sys", "cache_control": one_hour()}],
            "messages": [{"role": "user", "content": [{"type": "text", "text": "q", "cache_control": {"type": "ephemeral"}}]}],
        });
        order_ttls(&mut body);
        assert_eq!(body["tools"][0]["cache_control"]["ttl"], "1h");
        assert_eq!(body["system"][0]["cache_control"]["ttl"], "1h");
        assert!(body["messages"][0]["content"][0]["cache_control"].get("ttl").is_none());
    }

    #[test]
    fn the_control_caps_the_body_and_records_the_request() {
        let control = Control::new(
            CacheOptions {
                max_breakpoints: 2,
                ..CacheOptions::default()
            },
            "anthropic-messages",
        );
        let mut body = five_candidates();
        let ticket = control.apply(&mut body, Some("s1"), &model_of("m1"), &[]);
        assert_eq!(markers(&body), 2);
        ticket.finish(CacheUsage::default());
        let stats = control.options.stats.recent();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].model, "m1");
    }

    #[test]
    fn the_warning_text_is_nodes() {
        let bust = CacheBust {
            reason: "system prompt changed (first difference at char 3 of 9: \"a\" → \"b\")".into(),
            reprocessed_tokens: 4321,
        };
        assert_eq!(
            warning_text(&bust),
            "Prompt cache will be busted: system prompt changed (first difference at char 3 of 9: \"a\" → \"b\"). About 4321 tokens will be reprocessed."
        );
    }

    #[test]
    fn the_scale_is_real_over_estimate_and_one_when_unknown() {
        assert_eq!(scale_factor(0, 0), 1.0);
        assert_eq!(scale_factor(100, 0), 1.0);
        assert_eq!(scale_factor(0, 200), 1.0);
        assert_eq!(scale_factor(100, 200), 0.5);
    }

    #[test]
    fn scaled_tokens_round_half_up_and_never_grow() {
        assert_eq!(scaled_tokens(1000, 0.5), 500);
        assert_eq!(scaled_tokens(3, 0.5), 2, "1.5 rounds up as Math.round does");
        assert_eq!(scaled_tokens(1000, 2.0), 1000, "a scale above 1 is 1");
        assert_eq!(scaled_tokens(1000, 1.0), 1000);
    }

    /// Two requests of one session whose system prompt differs: the bust, and what the notifier got.
    fn edited_system_pair(control: &Control, first_usage: CacheUsage) -> (Option<CacheBust>, u64) {
        let mut a = five_candidates();
        a["system"] = json!(format!("{} sys", "s".repeat(12000)));
        let mut b = a.clone();
        b["system"] = json!(format!("{} edited", "s".repeat(12000)));
        let raw = find_bust(&fingerprint(&a), &fingerprint(&b))
            .expect("raw bust")
            .reprocessed_tokens;
        control
            .apply(&mut a, Some("s1"), &model_of("m1"), &[])
            .finish(first_usage);
        control.apply(&mut b, Some("s1"), &model_of("m1"), &[]);
        let last = control.options.stats.recent().last().and_then(|s| s.bust.clone());
        (last, raw)
    }

    #[test]
    fn a_bust_is_told_to_the_notifier_once_with_the_scaled_tokens() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        let control = Control::new(
            CacheOptions {
                notify: Some(Arc::new(move |text: &str, _: BustCause| {
                    sink.lock().unwrap().push(text.to_owned());
                })),
                ..CacheOptions::default()
            },
            "anthropic-messages",
        );
        let usage = CacheUsage {
            input: 100,
            cache_read: 0,
            cache_write: 0,
        };
        let (bust, raw) = edited_system_pair(&control, usage);
        let bust = bust.expect("bust recorded");
        let told = told.lock().unwrap().clone();
        assert_eq!(told, vec![warning_text(&bust)], "one warning, the one recorded");
        assert!(bust.reason.starts_with("system prompt changed"), "{}", bust.reason);
        // The last request's real total (100) over its estimate scales the raw count down.
        assert!(bust.reprocessed_tokens < raw, "{} < {raw}", bust.reprocessed_tokens);
        assert!(bust.reprocessed_tokens > 0);
    }

    #[test]
    fn without_a_notifier_or_without_usage_the_bust_is_recorded_unscaled() {
        let control = Control::new(CacheOptions::default(), "anthropic-messages");
        let (bust, raw) = edited_system_pair(&control, CacheUsage::default());
        assert_eq!(bust.expect("bust").reprocessed_tokens, raw);
    }

    #[test]
    fn forgetting_the_previous_request_is_not_a_bust() {
        let told = Arc::new(Mutex::new(0_usize));
        let sink = Arc::clone(&told);
        let control = Control::new(
            CacheOptions {
                notify: Some(Arc::new(move |_: &str, _: BustCause| *sink.lock().unwrap() += 1)),
                ..CacheOptions::default()
            },
            "anthropic-messages",
        );
        let mut a = five_candidates();
        a["system"] = json!(format!("{} sys", "s".repeat(12000)));
        control
            .apply(&mut a, Some("s1"), &model_of("m1"), &[])
            .finish(CacheUsage::default());
        control.options.stats.forget_previous();
        let mut rewritten = a.clone();
        rewritten["system"] = json!(format!("{} rewritten", "s".repeat(12000)));
        control.apply(&mut rewritten, Some("s1"), &model_of("m1"), &[]);
        assert_eq!(*told.lock().unwrap(), 0);
        assert!(control.options.stats.recent().last().is_some_and(|s| s.bust.is_none()));
    }

    /// A body of `model` with the five-candidate prompt and a system prompt long enough to be a bust.
    fn request_of(model: &str) -> Value {
        let mut body = five_candidates();
        body["system"] = json!(format!("{} sys", "s".repeat(12000)));
        body["model"] = json!(model);
        body
    }

    /// A model for the tests' requests: priced, unless its id is given as `free:<id>`.
    fn model_of(id: &str) -> Model {
        let free = id.strip_prefix("free:");
        Model {
            id: free.unwrap_or(id).into(),
            cost: spidair_types::ModelCost {
                input: if free.is_some() { 0.0 } else { 1.0 },
                ..spidair_types::ModelCost::default()
            },
            ..Model::default()
        }
    }
    /// Options whose warnings are collected in the returned list, with the given stats (a clone shares the log).
    fn recording(stats: &CacheStats) -> (CacheOptions, Arc<Mutex<Vec<String>>>) {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        let options = CacheOptions {
            stats: stats.clone(),
            notify: Some(Arc::new(move |text: &str, _: BustCause| {
                sink.lock().unwrap().push(text.to_owned());
            })),
            ..CacheOptions::default()
        };
        (options, told)
    }

    /// The provider of a model switch is a new [`Control`] over the same options: it still compares with the last
    /// request of the old one, and the warning names the model setting.
    #[test]
    fn a_rebuilt_provider_for_another_model_warns_with_the_model_setting() {
        let stats = CacheStats::default();
        let (options, told) = recording(&stats);
        Control::new(options.clone(), "anthropic-messages").apply(
            &mut request_of("model-a"),
            Some("s1"),
            &model_of("model-a"),
            &[],
        );
        Control::new(options, "anthropic-messages").apply(
            &mut request_of("model-b"),
            Some("s1"),
            &model_of("model-b"),
            &[],
        );
        let told = told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].starts_with("Prompt cache will be busted: request settings changed (model: "),
            "{}",
            told[0]
        );
        assert!(told[0].contains("\"model-a\" → \"model-b\""), "{}", told[0]);
        let tokens = fingerprint_of(&request_of("model-a")).estimate();
        assert!(
            told[0].ends_with(&format!("About {tokens} tokens will be reprocessed.")),
            "{}",
            told[0]
        );
    }

    #[test]
    fn switching_to_another_api_reports_the_switch_with_the_previous_estimate() {
        let stats = CacheStats::default();
        let (options, told) = recording(&stats);
        Control::new(options.clone(), "anthropic-messages").apply(
            &mut request_of("claude-a"),
            Some("s1"),
            &model_of("claude-a"),
            &[],
        );
        let mut gpt = request_of("gpt-b");
        gpt["tools"] = json!([{"type": "function", "function": {"name": "read"}}]);
        Control::new(options, "openai-completions").apply(&mut gpt, Some("s1"), &model_of("gpt-b"), &[]);
        let told = told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "{told:?}");
        let tokens = fingerprint_of(&request_of("claude-a")).estimate();
        assert_eq!(
            told[0],
            format!(
                "Prompt cache will be busted: switched from claude-a to gpt-b: the new model has no cache of this conversation. About {tokens} tokens will be reprocessed."
            )
        );
        let bust = stats
            .recent()
            .last()
            .and_then(|s| s.bust.clone())
            .expect("the switch is recorded");
        assert_eq!(bust.reprocessed_tokens, tokens, "the previous request's total estimate");
    }

    /// The same model id at another provider: its cache is another one, whether the two share the API or not. The operator
    /// asked for the switch, so the agent is not told of it.
    #[test]
    fn the_same_model_at_another_provider_is_a_switch_not_a_silent_or_an_unexpected_bust() {
        for (from_api, to_api) in [
            ("anthropic-messages", "anthropic-messages"),
            ("openai-completions", "anthropic-messages"),
        ] {
            let causes = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&causes);
            let options = CacheOptions {
                notify: Some(Arc::new(move |text: &str, cause: BustCause| {
                    sink.lock().unwrap().push((text.to_owned(), cause));
                })),
                ..CacheOptions::default()
            };
            let at = |provider: &str| Model {
                provider: provider.into(),
                ..model_of("claude-a")
            };
            let mut body = request_of("claude-a");
            Control::new(options.clone(), from_api).apply(&mut body, Some("s1"), &at("anthropic"), &[]);
            let second = Control::new(options, to_api);
            second.apply(&mut body, Some("s1"), &at("opencode"), &[]);
            second.apply(&mut body, Some("s1"), &at("opencode"), &[]);
            let causes = causes.lock().unwrap().clone();
            assert_eq!(causes.len(), 1, "{from_api} to {to_api}: {causes:?}");
            assert_eq!(causes[0].1, BustCause::ModelSwitch);
            assert!(
                causes[0]
                    .0
                    .contains("switched from anthropic/claude-a to opencode/claude-a"),
                "{}",
                causes[0].0
            );
        }
    }

    /// The number of a switch is the previous request's real size when its usage was reported, as for any other bust.
    #[test]
    fn a_switch_of_provider_counts_the_tokens_the_previous_request_really_had() {
        let stats = CacheStats::default();
        let (options, _told) = recording(&stats);
        let at = |provider: &str| Model {
            provider: provider.into(),
            ..model_of("claude-a")
        };
        let mut body = request_of("claude-a");
        let estimate = fingerprint_of(&body).estimate();
        let real = estimate / 2;
        Control::new(options.clone(), "anthropic-messages")
            .apply(&mut body, Some("s1"), &at("anthropic"), &[])
            .finish(CacheUsage {
                input: real,
                ..CacheUsage::default()
            });
        Control::new(options, "anthropic-messages").apply(&mut body, Some("s1"), &at("opencode"), &[]);
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("the switch");
        assert_eq!(bust.reprocessed_tokens, real, "not the estimate of {estimate}");
    }

    #[test]
    fn a_switch_to_a_free_model_is_recorded_but_not_warned_about() {
        let stats = CacheStats::default();
        let (options, told) = recording(&stats);
        Control::new(options.clone(), "anthropic-messages").apply(
            &mut request_of("claude-a"),
            Some("s1"),
            &model_of("claude-a"),
            &[],
        );
        Control::new(options, "openai-completions").apply(
            &mut request_of("local-b"),
            Some("s1"),
            &model_of("free:local-b"),
            &[],
        );
        assert!(told.lock().unwrap().is_empty(), "a free model reprocesses at no cost");
        assert!(
            stats.recent().last().and_then(|s| s.bust.as_ref()).is_some(),
            "still a bust in the report"
        );
    }

    #[test]
    fn a_compaction_still_forgets_the_previous_request_across_a_rebuild() {
        let stats = CacheStats::default();
        let (options, told) = recording(&stats);
        Control::new(options.clone(), "anthropic-messages").apply(
            &mut request_of("model-a"),
            Some("s1"),
            &model_of("model-a"),
            &[],
        );
        stats.forget_previous();
        Control::new(options, "anthropic-messages").apply(
            &mut request_of("model-b"),
            Some("s1"),
            &model_of("model-b"),
            &[],
        );
        assert!(
            told.lock().unwrap().is_empty(),
            "the rewrite after a compaction is not a bust"
        );
    }

    #[test]
    fn a_model_whose_cache_write_price_is_zero_is_priced_at_its_input_price() {
        // A chat-completions API has no separate cache-write price: the re-sent prompt is billed as input.
        let mut model = priced("openrouter", "glm-5.3", "openai-completions", 2.0);
        model.cost.cache_write = 0.0;
        assert_eq!(rewrite_cost(&model, 100_000, false), Some(0.2));
        assert!(
            write_note(&model, 100_000, false).contains("at $2/M input"),
            "{}",
            write_note(&model, 100_000, false)
        );
        // A free model stays free, and Anthropic's own write price is kept.
        assert_eq!(rewrite_cost(&Model::default(), 100_000, false), None);
        assert!(write_note(&opus_5_5(), 100_000, false).contains("at $5/M cache write"));
        // A model that does not keep a long cache keeps 5 minutes though the host asked for 1 hour.
        let mut short = opus_5_5();
        short.compat = Some(json!({"supportsLongCacheRetention": false}));
        assert_eq!(cache_ttl_for(&short, true), crate::CACHE_TTL_SHORT);
        assert_eq!(cache_ttl_for(&opus_5_5(), true), crate::CACHE_TTL_LONG);
    }

    #[test]
    fn a_non_anthropic_model_with_its_own_cache_write_price_is_priced_at_it() {
        // A chat-completions model that states its own write price: billed at that price (not input), for either ttl,
        // and the note names the cache write, not input.
        let mut model = priced("openrouter", "glm-5.3", "openai-completions", 2.0);
        model.cost.cache_write = 0.5;
        assert_eq!(rewrite_cost(&model, 100_000, false), Some(0.05));
        assert_eq!(rewrite_cost(&model, 100_000, true), Some(0.05));
        let note = write_note(&model, 100_000, false);
        assert!(note.contains("at $0.5/M cache write"), "{note}");
        assert!(!note.contains("input"), "{note}");
    }

    #[test]
    fn an_expired_resend_is_priced_at_the_write_rate_for_its_ttl() {
        // 812,000 tokens of Opus 5.5 (input $4, cache write $5 at 5 min, $8 at 1 h) re-sent after the cache expired.
        let model = opus_5_5();
        assert_eq!(rewrite_cost(&model, 812_000, true), Some(6.496));
        assert_eq!(rewrite_cost(&model, 812_000, false), Some(4.06));
        assert_eq!(rewrite_cost(&Model::default(), 812_000, true), None, "a free model");
    }

    #[test]
    fn a_cost_below_a_cent_is_shown_as_less_than_a_cent() {
        assert_eq!(format_usd(0.005), "<$0.01");
        assert_eq!(format_usd(0.01), "$0.01");
        assert_eq!(format_usd(1.5), "$1.50");
    }

    #[test]
    fn bills_input_when_any_input_or_cache_price_is_above_zero() {
        let mut model = Model::default();
        assert!(!bills_input(&model), "a free model");
        model.cost.cache_write = 0.5;
        assert!(bills_input(&model));
    }

    #[test]
    fn each_billed_price_alone_makes_the_input_billed() {
        let mut model = Model::default();
        model.cost.input = 1.0;
        assert!(bills_input(&model), "the input price alone");
        model.cost.input = 0.0;
        model.cost.cache_read = 0.3;
        assert!(bills_input(&model), "the cache read price alone");
    }

    #[test]
    fn a_switch_is_a_bust_only_above_the_tail_tolerance() {
        assert!(switched_bust("a", "b", STABILITY_TAIL_TOKENS).is_none());
        let bust = switched_bust("a", "b", STABILITY_TAIL_TOKENS + 1).expect("a switch above the tolerance");
        assert_eq!(bust.reprocessed_tokens, STABILITY_TAIL_TOKENS + 1);
    }

    fn priced(provider: &str, id: &str, api: &str, input: f64) -> Model {
        Model {
            id: id.into(),
            provider: provider.into(),
            api: api.into(),
            cost: spidair_types::ModelCost {
                input,
                output: 15.0,
                cache_read: 0.3,
                cache_write: 3.75,
                ..spidair_types::ModelCost::default()
            },
            ..Model::default()
        }
    }

    #[test]
    fn a_model_switch_warns_with_the_rewritten_tokens_and_their_write_price() {
        let from = priced("anthropic", "claude-sonnet-4-5", "anthropic-messages", 3.0);
        let to = priced("anthropic", "claude-haiku-4-5", "anthropic-messages", 1.0);
        assert_eq!(
            model_switch_warning(&from, &to, 50_100, false).as_deref(),
            Some(
                "Prompt cache will be busted by the switch to anthropic/claude-haiku-4-5: about 50100 tokens will be \
                 re-written to the cache on the next prompt (about $0.19 at $3.75/M cache write, 5m)."
            )
        );
    }

    #[test]
    fn a_switch_to_opus_is_priced_at_the_one_hour_and_the_five_minute_write_rate() {
        let from = priced("anthropic", "claude-haiku-5-5", "anthropic-messages", 1.0);
        let to = opus_5_5();
        assert_eq!(
            model_switch_warning(&from, &to, 100_000, true).as_deref(),
            Some(
                "Prompt cache will be busted by the switch to anthropic/claude-opus-5-5: about 100000 tokens will be \
                 re-written to the cache on the next prompt (about $0.80 at $8/M cache write, 1h)."
            )
        );
        assert_eq!(
            model_switch_warning(&from, &to, 100_000, false).as_deref(),
            Some(
                "Prompt cache will be busted by the switch to anthropic/claude-opus-5-5: about 100000 tokens will be \
                 re-written to the cache on the next prompt (about $0.50 at $5/M cache write, 5m)."
            )
        );
    }

    /// A model with a provider and an API like the messages of the rewind tests.
    fn rewind_model() -> Model {
        Model {
            id: "m1".into(),
            provider: "p".into(),
            api: "anthropic-messages".into(),
            ..Model::default()
        }
    }

    fn rewind_control(stats: &CacheStats, long: bool) -> Control {
        Control::new(
            CacheOptions {
                stats: stats.clone(),
                long_retention: Some(long),
                ..CacheOptions::default()
            },
            "anthropic-messages",
        )
    }

    fn user(text: &str) -> Message {
        spidair_types::UserMessage::new(text).into()
    }

    fn assistant(blocks: usize, timestamp: u64) -> Message {
        spidair_types::AssistantMessage {
            content: vec![spidair_types::ContentBlock::text("ok"); blocks],
            api: "anthropic-messages".into(),
            provider: "p".into(),
            model: "m1".into(),
            stop_reason: spidair_types::StopReason::Stop,
            usage: spidair_types::Usage {
                input: 100,
                ..spidair_types::Usage::default()
            },
            timestamp,
            ..spidair_types::AssistantMessage::default()
        }
        .into()
    }

    fn wire_body(messages: &Value) -> Value {
        json!({"model": "m1", "max_tokens": 100, "system": "s", "messages": messages})
    }

    fn wire_user(text: &str) -> Value {
        json!({"role": "user", "content": text})
    }

    fn wire_assistant(blocks: usize) -> Value {
        let content = vec![json!({"type": "text", "text": "ok"}); blocks];
        json!({"role": "assistant", "content": content})
    }

    /// Requests of one session: first `u1`, then `u1 a1 u2`; returns the kept prefix `u1 a1` and the stats.
    fn after_two_prompts(blocks: usize) -> (CacheStats, Vec<Message>) {
        let stats = CacheStats::default();
        let timestamp = spidair_types::ids::now_ms();
        after_two_prompts_at(stats, blocks, timestamp)
    }

    fn after_two_prompts_at(stats: CacheStats, blocks: usize, timestamp: u64) -> (CacheStats, Vec<Message>) {
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        let a1 = assistant(blocks, timestamp);
        let u1 = user("u1");
        control
            .apply(
                &mut wire_body(&json!([wire_user("u1")])),
                Some("s1"),
                &model,
                std::slice::from_ref(&u1),
            )
            .finish(CacheUsage::default());
        let kept = vec![u1, a1];
        let second = json!([wire_user("u1"), wire_assistant(blocks), wire_user(&"x".repeat(8000))]);
        control
            .apply(&mut wire_body(&second), Some("s1"), &model, &kept)
            .finish(CacheUsage::default());
        (stats, kept)
    }

    #[test]
    fn a_move_back_counts_the_kept_messages_as_they_are_on_the_wire() {
        let (stats, kept) = after_two_prompts(1);
        stats.rewind_to(&kept);
        // The marked request sent one message; its answer is the second.
        assert_eq!(stats.rewind().map(|r| r.wire_len), Some(2));
    }

    #[test]
    fn a_prompt_after_a_move_back_is_not_a_bust_while_the_prefix_is_cached() {
        let (stats, kept) = after_two_prompts(1);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user(&"y".repeat(8000)));
        let body = json!([wire_user("u1"), wire_assistant(1), wire_user(&"y".repeat(8000))]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_none()),
            "the identity that was kept is still cached: {:?}",
            stats.recent()
        );
    }

    #[test]
    fn a_changed_early_message_after_a_move_back_is_still_a_bust() {
        let (stats, kept) = after_two_prompts(1);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let changed = "z".repeat(8000);
        let next = vec![user(&changed), kept[1].clone(), user("u3")];
        let body = json!([wire_user(&changed), wire_assistant(1), wire_user("u3")]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("bust");
        assert!(
            bust.reason.starts_with("message 0 of 3 (user) changed"),
            "{}",
            bust.reason
        );
    }

    #[test]
    fn a_changed_system_prompt_after_a_move_back_is_still_a_bust() {
        let (stats, kept) = after_two_prompts(1);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user("u3"));
        let mut body = wire_body(&json!([wire_user("u1"), wire_assistant(1), wire_user("u3")]));
        body["system"] = json!("another system prompt");
        control.apply(&mut body, Some("s1"), &model, &next);
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("bust");
        assert!(bust.reason.starts_with("system prompt changed"), "{}", bust.reason);
    }

    #[test]
    fn a_tree_to_a_point_at_the_look_back_limit_is_not_a_bust() {
        let (stats, kept) = after_two_prompts(19);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user("u3"));
        let body = json!([wire_user("u1"), wire_assistant(19), wire_user("u3")]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_none()),
            "19 blocks and the new prompt are within the 20-block look-back: {:?}",
            stats.recent()
        );
    }

    #[test]
    fn a_tree_to_a_point_past_the_look_back_of_blocks_shows_a_notice() {
        let (stats, kept) = after_two_prompts(21);
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        let control = Control::new(
            CacheOptions {
                stats: stats.clone(),
                long_retention: Some(false),
                notify: Some(Arc::new(move |text: &str, _: BustCause| {
                    sink.lock().unwrap().push(text.to_owned());
                })),
                ..CacheOptions::default()
            },
            "anthropic-messages",
        );
        let model = rewind_model();
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user("u3"));
        let body = json!([wire_user("u1"), wire_assistant(21), wire_user("u3")]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_some()),
            "the cache mark is more than 20 blocks behind the new breakpoint"
        );
        let told = told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "one notice: {told:?}");
        assert!(told[0].starts_with("Prompt cache will be busted:"), "{told:?}");
    }

    #[test]
    fn a_move_back_after_the_cache_lifetime_is_a_bust() {
        let stats = CacheStats::default();
        let now = spidair_types::ids::now_ms();
        let old = now.saturating_sub(2 * 60 * 60 * 1000);
        let (stats, kept) = after_two_prompts_at(stats, 1, old);
        let control = rewind_control(&stats, true);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user("u3"));
        let body = json!([wire_user("u1"), wire_assistant(1), wire_user("u3")]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_some()),
            "the cache mark is older than the hour of long retention"
        );
    }

    #[test]
    fn a_move_back_with_no_cache_mark_at_or_before_it_is_a_bust() {
        let stats = CacheStats::default();
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        control
            .apply(
                &mut wire_body(&json!([wire_user("u1")])),
                Some("s1"),
                &model,
                &[user("u1")],
            )
            .finish(CacheUsage::default());
        let long = "x".repeat(8000);
        control
            .apply(
                &mut wire_body(&json!([wire_user("u1"), wire_user(&long)])),
                Some("s1"),
                &model,
                &[user("u1"), user(&long)],
            )
            .finish(CacheUsage::default());
        // Back to before the first prompt: nothing is kept, so no cache mark stands at or before the point.
        stats.rewind_to(&[]);
        control.apply(
            &mut wire_body(&json!([wire_user("u3")])),
            Some("s1"),
            &model,
            &[user("u3")],
        );
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_some()),
            "nothing kept means no cache mark at or before the point"
        );
    }

    #[test]
    fn only_an_answered_assistant_after_a_message_is_a_cache_mark() {
        let now = spidair_types::ids::now_ms();
        let no_mark = |message: Message| {
            let stats = CacheStats::default();
            stats.rewind_to(&[user("u1"), message]);
            stats.rewind().is_none()
        };
        let mut error = assistant(1, now);
        if let Message::Assistant(a) = &mut error {
            a.stop_reason = spidair_types::StopReason::Error;
        }
        assert!(no_mark(error), "an errored answer wrote no cache mark");
        let mut aborted = assistant(1, now);
        if let Message::Assistant(a) = &mut aborted {
            a.stop_reason = spidair_types::StopReason::Aborted;
        }
        assert!(no_mark(aborted), "an aborted answer wrote no cache mark");
        assert!(no_mark(assistant(1, 0)), "no time of the cache mark");
        let mut empty = assistant(1, now);
        if let Message::Assistant(a) = &mut empty {
            a.usage = spidair_types::Usage::default();
        }
        assert!(no_mark(empty), "no usage, no cached request");
        assert!(
            !no_mark(assistant(1, now)),
            "a stopped answer with usage and time is a cache mark"
        );
        // The mark is the message before the answer: an answer first has none at or before it.
        let stats = CacheStats::default();
        stats.rewind_to(&[assistant(1, now), user("u2")]);
        assert!(stats.rewind().is_none(), "no message before the answer");
    }

    #[test]
    fn block_count_counts_the_blocks_of_every_message_kind() {
        let custom = spidair_types::CustomMessage {
            content: spidair_types::UserContent::Text("x".into()),
            ..spidair_types::CustomMessage::default()
        };
        let tool = spidair_types::ToolResultMessage {
            content: vec![
                spidair_types::ContentBlock::text("a"),
                spidair_types::ContentBlock::text("b"),
            ],
            ..spidair_types::ToolResultMessage::default()
        };
        let system = spidair_types::SystemMessage {
            content: spidair_types::UserContent::Text("sys".into()),
            ..spidair_types::SystemMessage::default()
        };
        let messages = vec![
            user("u"),
            assistant(2, 1),
            Message::Custom(custom),
            Message::ToolResult(tool),
            Message::System(system),
        ];
        assert_eq!(block_count(&messages), 1 + 2 + 2 + 1);
    }

    #[test]
    fn a_move_back_with_another_provider_model_or_api_is_a_bust() {
        for field in ["provider", "model", "api"] {
            let (stats, kept) = after_two_prompts(1);
            let control = rewind_control(&stats, false);
            let mut model = rewind_model();
            match field {
                "provider" => model.provider = "other".into(),
                "model" => model.id = "other".into(),
                "api" => model.api = "openai-completions".into(),
                _ => unreachable!(),
            }
            stats.rewind_to(&kept);
            let mut next = kept;
            next.push(user("u3"));
            let body = json!([wire_user("u1"), wire_assistant(1), wire_user("u3")]);
            control.apply(&mut wire_body(&body), Some("s1"), &model, &next);
            assert!(
                stats.recent().last().is_some_and(|s| s.bust.is_some()),
                "{field} changed: the kept prefix is not this model's cache: {:?}",
                stats.recent()
            );
        }
    }

    #[test]
    fn a_move_back_shorter_than_the_kept_prefix_is_not_suppressed() {
        let (stats, kept) = after_two_prompts(1);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        let next = vec![user("u3")];
        control.apply(&mut wire_body(&json!([wire_user("u3")])), Some("s1"), &model, &next);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_some()),
            "the kept messages are not a prefix of a shorter request"
        );
    }

    #[test]
    fn the_cache_mark_lifetime_includes_its_last_millisecond_and_not_the_next() {
        assert!(within_lifetime(1_000, 500, 500), "age == lifetime is still live");
        assert!(!within_lifetime(1_001, 500, 500), "one millisecond more is gone");
        assert!(within_lifetime(500, 500, 500), "written now");
        assert!(within_lifetime(100, 500, 500), "a clock that went back");
    }

    #[test]
    fn a_move_back_with_the_same_message_count_is_not_a_bust() {
        let (stats, kept) = after_two_prompts(1);
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        stats.rewind_to(&kept);
        // The next request carries exactly the kept messages: the old tail after them is gone.
        let body = json!([wire_user("u1"), wire_assistant(1)]);
        control.apply(&mut wire_body(&body), Some("s1"), &model, &kept);
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_none()),
            "a request that is the kept prefix itself is no bust: {:?}",
            stats.recent()
        );
    }

    #[test]
    fn another_api_has_no_anthropic_block_look_back() {
        let stats = CacheStats::default();
        let now = spidair_types::ids::now_ms();
        let model = Model {
            api: "openai-completions".into(),
            ..rewind_model()
        };
        let control = Control::new(
            CacheOptions {
                stats: stats.clone(),
                long_retention: Some(false),
                ..CacheOptions::default()
            },
            "openai-completions",
        );
        let long = "x".repeat(8000);
        let u1 = user("u1");
        control
            .apply(
                &mut wire_body(&json!([wire_user("u1")])),
                Some("s1"),
                &model,
                std::slice::from_ref(&u1),
            )
            .finish(CacheUsage::default());
        let mut a1 = assistant(21, now);
        if let Message::Assistant(a) = &mut a1 {
            a.api = "openai-completions".into();
        }
        let kept = vec![u1, a1];
        control
            .apply(
                &mut wire_body(&json!([wire_user("u1"), wire_assistant(21), wire_user(&long)])),
                Some("s1"),
                &model,
                &kept,
            )
            .finish(CacheUsage::default());
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user("u3"));
        control.apply(
            &mut wire_body(&json!([wire_user("u1"), wire_assistant(21), wire_user("u3")])),
            Some("s1"),
            &model,
            &next,
        );
        assert!(
            stats.recent().last().is_some_and(|s| s.bust.is_none()),
            "21 blocks are fine on an API without Anthropic's block look-back: {:?}",
            stats.recent()
        );
    }

    #[test]
    fn a_mark_from_an_earlier_process_does_not_borrow_a_current_header() {
        let stats = CacheStats::default();
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        let big = "b".repeat(8000);
        let x = "x".repeat(8000);
        let y = "y".repeat(8000);
        let u1 = user(&big);
        let body_with_system = |system: &str, messages: Value| {
            let mut body = wire_body(&messages);
            body["system"] = json!(system);
            body
        };
        // A current request built under the new system and never sent leaves a header for [u1].
        let _pending = control.apply(
            &mut body_with_system("new system", json!([wire_user(&big)])),
            Some("s1"),
            &model,
            std::slice::from_ref(&u1),
        );
        // The mark came from an earlier process (before these stats existed).
        let a1 = assistant(1, 1);
        let kept = vec![u1, a1];
        let mut discarded = kept.clone();
        discarded.push(user(&x));
        control
            .apply(
                &mut body_with_system("old system", json!([wire_user(&big), wire_assistant(1), wire_user(&x)])),
                Some("s1"),
                &model,
                &discarded,
            )
            .finish(CacheUsage::default());
        stats.rewind_to(&kept);
        assert!(
            stats.rewind().is_some_and(|r| r.leading.is_none()),
            "a mark from an earlier process has no header of its own"
        );
        let mut next = kept;
        next.push(user(&y));
        control.apply(
            &mut body_with_system("new system", json!([wire_user(&big), wire_assistant(1), wire_user(&y)])),
            Some("s1"),
            &model,
            &next,
        );
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("bust");
        assert!(bust.reason.contains("changed"), "{}", bust.reason);
    }

    #[test]
    fn a_stale_header_for_the_mark_prefix_does_not_hide_a_bust_after_a_move_back() {
        let stats = CacheStats::default();
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        let now = spidair_types::ids::now_ms();
        let big = "b".repeat(8000);
        let x = "x".repeat(8000);
        let y = "y".repeat(8000);
        let u1 = user(&big);
        let body_with_system = |system: &str, messages: Value| {
            let mut body = wire_body(&messages);
            body["system"] = json!(system);
            body
        };
        // A request built under another system prompt and never sent leaves a stale header for [u1] first.
        let _pending = control.apply(
            &mut body_with_system("old system", json!([wire_user(&big)])),
            Some("s1"),
            &model,
            std::slice::from_ref(&u1),
        );
        // Request A wrote the cache mark under the new system prompt.
        control
            .apply(
                &mut body_with_system("new system", json!([wire_user(&big)])),
                Some("s1"),
                &model,
                std::slice::from_ref(&u1),
            )
            .finish(CacheUsage::default());
        let a1 = assistant(1, now);
        let kept = vec![u1, a1];
        // Request E was sent under the new system prompt after the kept prefix (the discarded tail).
        let mut discarded = kept.clone();
        discarded.push(user(&x));
        control
            .apply(
                &mut body_with_system("new system", json!([wire_user(&big), wire_assistant(1), wire_user(&x)])),
                Some("s1"),
                &model,
                &discarded,
            )
            .finish(CacheUsage::default());
        stats.rewind_to(&kept);
        // Request C goes back to the old system prompt, matching the stale header but not the mark writer.
        let mut next = kept;
        next.push(user(&y));
        control.apply(
            &mut body_with_system("old system", json!([wire_user(&big), wire_assistant(1), wire_user(&y)])),
            Some("s1"),
            &model,
            &next,
        );
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("bust");
        assert!(bust.reason.contains("changed"), "{}", bust.reason);
    }

    #[test]
    fn a_settings_change_in_the_discarded_tail_is_still_a_bust_after_a_move_back() {
        let stats = CacheStats::default();
        let now = spidair_types::ids::now_ms();
        let control = rewind_control(&stats, false);
        let model = rewind_model();
        let big = "b".repeat(8000);
        let x = "x".repeat(8000);
        let y = "y".repeat(8000);
        let u1 = user(&big);
        let body_with_system = |system: &str, messages: Value| {
            let mut body = wire_body(&messages);
            body["system"] = json!(system);
            body
        };
        // Request 1 wrote the cache mark under the old system prompt.
        control
            .apply(
                &mut body_with_system("old system", json!([wire_user(&big)])),
                Some("s1"),
                &model,
                std::slice::from_ref(&u1),
            )
            .finish(CacheUsage::default());
        let a1 = assistant(1, now);
        let kept = vec![u1, a1];
        // Request 2 changed the system prompt (a bust) and was sent after the kept prefix.
        let mut second = kept.clone();
        second.push(user(&x));
        control
            .apply(
                &mut body_with_system("new system", json!([wire_user(&big), wire_assistant(1), wire_user(&x)])),
                Some("s1"),
                &model,
                &second,
            )
            .finish(CacheUsage::default());
        assert!(stats.recent().last().is_some_and(|s| s.bust.is_some()));
        stats.rewind_to(&kept);
        let mut next = kept;
        next.push(user(&y));
        control.apply(
            &mut body_with_system("new system", json!([wire_user(&big), wire_assistant(1), wire_user(&y)])),
            Some("s1"),
            &model,
            &next,
        );
        let bust = stats.recent().last().and_then(|s| s.bust.clone()).expect("bust");
        assert!(bust.reason.contains("changed"), "{}", bust.reason);
    }

    /// Opus 5.5: input $4, cache write $5 (5 min) and $8 (1 h).
    fn opus_5_5() -> Model {
        let mut model = priced("anthropic", "claude-opus-5-5", "anthropic-messages", 4.0);
        model.cost.cache_write = 5.0;
        model
    }

    #[test]
    fn a_retention_the_model_does_not_take_is_priced_as_five_minutes() {
        let mut model = opus_5_5();
        model.compat = Some(json!({"supportsLongCacheRetention": false}));
        let from = priced("anthropic", "claude-sonnet-4-5", "anthropic-messages", 3.0);
        assert!(
            model_switch_warning(&from, &model, 339_585, true)
                .expect("a warning")
                .ends_with("(about $1.70 at $5/M cache write, 5m)."),
        );
    }

    #[test]
    fn a_switch_that_keeps_the_model_is_free_or_small_is_not_warned_about() {
        let sonnet = priced("anthropic", "claude-sonnet-4-5", "anthropic-messages", 3.0);
        let free = Model {
            id: "llama".into(),
            provider: "local".into(),
            api: "openai-completions".into(),
            ..Model::default()
        };
        let haiku = priced("anthropic", "claude-haiku-4-5", "anthropic-messages", 1.0);
        assert!(
            model_switch_warning(&sonnet, &sonnet, 50_100, false).is_none(),
            "the same model"
        );
        assert!(
            model_switch_warning(&sonnet, &free, 50_100, false).is_none(),
            "a free target model"
        );
        assert!(
            model_switch_warning(&sonnet, &haiku, STABILITY_TAIL_TOKENS, false).is_none(),
            "within the tail tolerance"
        );
    }
}
