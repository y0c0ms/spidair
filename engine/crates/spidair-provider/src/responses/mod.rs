//! The `OpenAI` Responses API (`openai-responses`: `OpenAI`'s own models, and the `OpenCode` Zen and Go models served
//! through it), ported from Pi's `api/openai-responses.js` and `api/openai-responses-shared.js`. [`input`] builds the request's
//! input items, [`stream`] turns the events into assistant events.
//!
//! Not ported: custom (grammar) tools, tool search and additional tools, mid-conversation system messages (the system
//! prompt goes in one item, as the chat completions do), the backfill of reasoning signatures from the final response
//! (Azure), service tiers, and the model's sampling parameters.

use reqwest::Client;
use serde_json::{Map, Value, json};
use spidair_types::{AssistantEvent, CancelToken, Model, Provider, StreamRequest, ThinkingLevel, ToolDef};
use tokio::sync::mpsc;

use crate::Auth;
use crate::cache::Control;
use crate::convert::{clamp_level, compat_bool, mapped_level, output_limit};
use crate::http::{HttpRequest, start};
use crate::openai::strict_parameters;

mod input;
mod stream;
#[cfg(test)]
mod tests;

use stream::Stream;

/// The `reasoning.effort` sent while the level rides configuration updates (Pi's `CONFIGURATION_UPDATE_REQUEST_EFFORT`).
const CONFIGURATION_UPDATE_REQUEST_EFFORT: &str = "medium";
/// The smallest `max_output_tokens` the API takes (Pi's `OPENAI_RESPONSES_MIN_OUTPUT_TOKENS`).
const MIN_OUTPUT_TOKENS: u64 = 16;

/// The Responses API provider.
pub(crate) struct Responses {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
    /// Long prompt cache retention (`prompt_cache_retention: 24h`, or the explicit cache's 30 minute TTL).
    pub(crate) long_cache: bool,
    /// Breakpoint cap and cache-bust check.
    pub(crate) cache: Control,
}

impl Provider for Responses {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let built = build(&req, &self.auth, self.long_cache, &self.cache);
        start(&self.client, built, req.model, req.longest_wait, cancel)
    }
}

/// The `model.compat` switches this API reads (Pi's `getCompat`).
#[expect(clippy::struct_excessive_bools, reason = "mirrors Pi's compat switches one to one")]
struct Compat {
    /// Thinking level changes ride `configuration_update` items (`supportsMidConvoEffort`).
    mid_convo_effort: bool,
    strict: bool,
    long_retention: bool,
    explicit_cache: bool,
}

fn compat(model: &Model) -> Compat {
    Compat {
        mid_convo_effort: compat_bool(model, "supportsMidConvoEffort").unwrap_or(false),
        strict: compat_bool(model, "supportsStrictMode").unwrap_or(false),
        long_retention: compat_bool(model, "supportsLongCacheRetention").unwrap_or(true),
        explicit_cache: compat_bool(model, "supportsExplicitPromptCacheMode").unwrap_or(false),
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
    // Sign in with ChatGPT rejects configuration updates and these request fields.
    let chatgpt = is_chatgpt_sign_in(model, auth);
    let update = configuration_update_effort(req, &c, chatgpt);
    let instruction_role = if model.reasoning && compat_bool(model, "supportsDeveloperRole") != Some(false) {
        "developer"
    } else {
        "system"
    };
    let mut body = Map::new();
    body.insert("model".into(), json!(model.id));
    body.insert(
        "input".into(),
        Value::Array(input::items(req, instruction_role, update.as_deref())),
    );
    body.insert("stream".into(), json!(true));
    body.insert("store".into(), json!(false));
    if !chatgpt {
        let max = output_limit(req, req.max_tokens.unwrap_or(model.max_tokens))?;
        body.insert("max_output_tokens".into(), json!(max.max(MIN_OUTPUT_TOKENS)));
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
    }
    if let Some(session) = req.session_id.as_deref() {
        body.insert(
            "prompt_cache_key".into(),
            json!(session.chars().take(64).collect::<String>()),
        );
    }
    if long && c.long_retention && !chatgpt {
        if c.explicit_cache {
            body.insert("prompt_cache_options".into(), json!({"ttl": "30m"}));
        } else {
            body.insert("prompt_cache_retention".into(), json!("24h"));
        }
    }
    if let Some(tools) = tools(req, c.strict)? {
        body.insert("tools".into(), tools);
    }
    reasoning(req, update.as_deref(), &mut body);
    let mut body = Value::Object(body);
    let ticket = cache.apply(&mut body, req.session_id.as_deref(), model, &req.messages);
    let mut http = request(req, auth, &body)?;
    http.cache = Some(ticket);
    Ok((http, Stream::new(update)))
}

/// Pi's `getConfigurationUpdateEffort`: the effort of the request's level, sent as a configuration update, when the
/// model takes updates, the level is not off and the request is not `Sign in with ChatGPT`.
fn configuration_update_effort(req: &StreamRequest, c: &Compat, chatgpt: bool) -> Option<String> {
    let level = clamp_level(&req.model, req.thinking);
    (c.mid_convo_effort && !chatgpt && level != ThinkingLevel::Off).then(|| level_value(&req.model, level))
}

/// Pi's `model.thinkingLevelMap?.[level] ?? level`.
fn level_value(model: &Model, level: ThinkingLevel) -> String {
    match mapped_level(model, level) {
        Some(Some(v)) => v.to_owned(),
        _ => level.as_str().to_owned(),
    }
}

/// Pi's `isChatGPTSignIn`: a credential that is not an `sk-` key, sent to `OpenAI`'s own API.
fn is_chatgpt_sign_in(model: &Model, auth: &Auth) -> bool {
    model.provider == "openai" && model.base_url == "https://api.openai.com/v1" && !auth.parts().0.starts_with("sk-")
}

/// The reasoning parameters (Pi's `buildParams`): the level as `reasoning.effort` with an `auto` summary (`medium`
/// while the level rides configuration updates), or else the model's `off` effort, none when its map has none. The
/// reasoning is included in the response, so it can be replayed.
fn reasoning(req: &StreamRequest, update: Option<&str>, body: &mut Map<String, Value>) {
    let model = &req.model;
    if !model.reasoning {
        return;
    }
    let level = clamp_level(model, req.thinking);
    if level != ThinkingLevel::Off {
        let effort = update.map_or_else(
            || level_value(model, level),
            |_| CONFIGURATION_UPDATE_REQUEST_EFFORT.to_owned(),
        );
        body.insert("reasoning".into(), json!({"effort": effort, "summary": "auto"}));
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    } else if mapped_level(model, ThinkingLevel::Off) != Some(None) {
        let effort = mapped_level(model, ThinkingLevel::Off).flatten().unwrap_or("none");
        body.insert("reasoning".into(), json!({"effort": effort}));
    }
    if model.provider == "xai" {
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
}

/// Pi's `convertResponsesTools`: function tools, with `strict` where the model takes it.
fn tools(req: &StreamRequest, strict_mode: bool) -> spidair_types::Result<Option<Value>> {
    if req.tools.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(req.tools.len());
    for t in &req.tools {
        out.push(tool(t, strict_mode)?);
    }
    Ok(Some(Value::Array(out)))
}

fn tool(t: &ToolDef, strict_mode: bool) -> spidair_types::Result<Value> {
    let (parameters, strict) = strict_parameters(t, strict_mode)?;
    let mut function =
        json!({"type": "function", "name": t.name, "description": t.description, "parameters": parameters});
    if strict_mode {
        function["strict"] = json!(strict);
    }
    Ok(function)
}

/// The request to `{base}/responses`. Headers as the chat completions send them (no SDK identity), the `OpenCode`
/// headers and the request's own.
fn request(req: &StreamRequest, auth: &Auth, body: &Value) -> spidair_types::Result<HttpRequest> {
    let model = &req.model;
    // Both values are compile-time constants (see openai.rs `request`).
    let mut headers: Vec<(&str, &str)> = vec![
        ("user-agent", concat!("spidair/", env!("CARGO_PKG_VERSION"))),
        ("accept-language", "en"),
    ];
    headers.extend(model.headers.iter().flatten().map(|(k, v)| (k.as_str(), v.as_str())));
    headers.extend(crate::opencode_headers(model, req));
    headers.extend(req.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let bearer = format!("Bearer {}", auth.parts().0);
    let url = format!("{}/responses", model.base_url.trim_end_matches('/'));
    HttpRequest::new(url, headers, Some(("authorization", &bearer)), body)
}
