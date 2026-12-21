//! Streaming model providers: Anthropic Messages (`anthropic-messages`), OpenAI-compatible chat completions
//! (`openai-completions`), the `OpenAI` Responses API (`openai-responses`, `responses/`, ported from Pi's
//! `api/openai-responses.js`), and the Gemini API (`google-generative-ai`, `google::wire` is the format shared with
//! the other Gemini transports), ported from Pi's `@earendil-works/pi-ai` (`api/anthropic-messages.js`,
//! `api/openai-completions.js`, `utils/sse.js`, `utils/provider-retry.js`, `utils/overflow.js`).
//!
//! [`provider_for`] picks the implementation by `model.api`. Credentials come in through [`Auth`]; this crate
//! never reads credential files and never refreshes OAuth tokens. All providers share one HTTP client (rustls
//! with aws-lc-rs).
//!
//! Each request is retried up to [`MAX_RETRIES`] times while no content has arrived (429, 408, 409, 5xx,
//! overload, network errors), honouring `retry-after`; failures after that end the stream with an `Error` event
//! whose `retryable` flag tells the agent whether a new turn may succeed. Cancellation ends it with `aborted`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod anthropic;
mod cache;
mod convert;
mod expiry;
pub mod external;
mod google;
mod http;
mod images;
mod native_tools;
mod openai;
mod overflow;
mod prefix;
#[cfg(test)]
mod recorded;
mod refusal;
mod responses;
pub mod sse;
mod stats;
mod strict;
mod strict_limit;
mod tools_wire;

use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use sha2::{Digest, Sha256};
use spidair_types::{AssistantEvent, BoxFuture, CancelToken, Error, Model, Provider, Result, Secret, StreamRequest};
use tokio::sync::mpsc;

pub use cache::{
    BustCause, BustNotifier, CacheBust, CacheOptions, bills_input, format_usd, model_switch_warning, rewrite_cost,
};
pub use expiry::{
    CACHE_TTL_LONG, CACHE_TTL_SHORT, MIN_CONTEXT_TOKENS, cache_ttl, expiry_question, should_ask_before_resend,
};
pub use http::MAX_RETRIES;
pub use overflow::is_context_overflow;
pub use refusal::set_refusal_log_hook;
pub use stats::{CacheStat, CacheStats, CacheTotals, CacheUsage, RECENT};

/// Credentials for a provider.
///
/// `ApiKey` is sent as `x-api-key` to Anthropic and as `Authorization: Bearer` to OpenAI-compatible APIs.
/// `Bearer` is an OAuth access token: Anthropic gets it as `Authorization: Bearer` together with Claude Code's
/// identity (headers, betas, system prompt prefix, tool names), as Pi does for subscription logins.
#[derive(Debug, Clone)]
pub enum Auth {
    /// An API key.
    ApiKey(Secret),
    /// An OAuth / bearer access token. The host may replace it while the provider lives (a refreshed login): every
    /// request reads the current one.
    Bearer(BearerToken),
}

impl Auth {
    /// The secret, and whether it is a bearer token.
    fn parts(&self) -> (String, bool) {
        match self {
            Self::ApiKey(s) => (s.0.clone(), false),
            Self::Bearer(t) => (t.get().0, true),
        }
    }

    /// The bearer token, when the auth is one.
    fn bearer(&self) -> Option<BearerToken> {
        match self {
            Self::ApiKey(_) => None,
            Self::Bearer(t) => Some(t.clone()),
        }
    }
}

/// A bearer token shared between the provider and whoever refreshes it. `Debug` never shows the secret.
#[derive(Clone, Default)]
pub struct BearerToken {
    secret: Arc<RwLock<Secret>>,
    renewer: Option<Arc<dyn Renew>>,
}

/// Gets a fresh access token when the server rejects the one a request was sent with (HTTP 401): the host's OAuth
/// refresh. A renewer must not hold the [`BearerToken`] it renews, or the holder count that stops a refresher never drops.
pub trait Renew: Send + Sync {
    /// A fresh access token in place of `rejected`; `None` when there is none, and the request fails.
    fn renew<'a>(&'a self, rejected: &'a str) -> BoxFuture<'a, Option<Secret>>;
}

impl BearerToken {
    /// A token holding `secret`.
    pub fn new(secret: Secret) -> Self {
        Self {
            secret: Arc::new(RwLock::new(secret)),
            renewer: None,
        }
    }

    /// A token holding `secret` that `renewer` replaces when the server rejects it.
    pub fn with_renewer(secret: Secret, renewer: Arc<dyn Renew>) -> Self {
        Self {
            secret: Arc::new(RwLock::new(secret)),
            renewer: Some(renewer),
        }
    }

    /// The current token.
    pub fn get(&self) -> Secret {
        self.secret.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// How many handles share this token (a refresher stops when it holds the last one).
    pub fn holders(&self) -> usize {
        Arc::strong_count(&self.secret)
    }

    /// Replaces the token; the next request sends the new one.
    pub fn set(&self, secret: Secret) {
        *self.secret.write().unwrap_or_else(PoisonError::into_inner) = secret;
    }

    /// The token after the server rejected `rejected`: the renewer's fresh one, which is stored. `None` without a renewer,
    /// or when the renewer has none.
    pub async fn renew(&self, rejected: &str) -> Option<Secret> {
        let fresh = self.renewer.as_ref()?.renew(rejected).await?;
        self.set(fresh.clone());
        Some(fresh)
    }
}

impl std::fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BearerToken(..)")
    }
}

impl From<Secret> for BearerToken {
    fn from(secret: Secret) -> Self {
        Self::new(secret)
    }
}

/// The shared HTTP client.
fn client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let built = spidair_http::build_client(|builder| builder.connect_timeout(Duration::from_secs(30)))
        .map_err(|e| Error::Config(format!("http client: {e}")))?;
    Ok(CLIENT.get_or_init(|| built).clone())
}

/// `OpenCode`'s router (Zen and Go) keys its routing on `x-opencode-session` and rejects a request without it
/// (`400 MissingSessionID`), whatever the API shape (`anthropic-messages`, `google-generative-ai`, `OpenAI`). pi-ai's
/// `withOpenCodeSessionHeader` adds it for every request to `opencode.ai`; this is the same rule.
pub(crate) fn is_opencode(model: &Model) -> bool {
    matches!(model.provider.as_str(), "opencode" | "opencode-go") || model.base_url.contains("opencode.ai")
}

/// The headers of a request to `OpenCode` ([`is_opencode`]): `x-opencode-client: spidair`, the product's own name
/// (pi-ai's attribution header names Pi the same way; never another client's name), and `x-opencode-session` when
/// the request has a session id. Empty for every other provider.
pub(crate) fn opencode_headers<'a>(model: &Model, req: &'a StreamRequest) -> Vec<(&'static str, &'a str)> {
    if !is_opencode(model) {
        return Vec::new();
    }
    let mut headers = vec![("x-opencode-client", "spidair")];
    headers.extend(req.session_id.as_deref().map(|s| ("x-opencode-session", s)));
    headers
}

/// The provider for `model.api` (`anthropic-messages`, `openai-completions`, `openai-responses`, `google-generative-ai`,
/// `google-gemini-cli` or `google-vertex`), authenticated with `auth`, with the default [`CacheOptions`] (4 breakpoints, stats kept by the provider).
///
/// The provider serves any request whose model uses the same API; `model` only selects it. Prompt cache
/// retention is read from `PI_CACHE_RETENTION` here (`long`: 1 h, as spidair sets it; otherwise Pi's 5 min).
pub fn provider_for(model: &Model, auth: Auth) -> Result<Arc<dyn Provider>> {
    provider_with_cache(model, auth, CacheOptions::default())
}

/// Whether the request of `model` has a reasoning parameter that thinking off removes (and a level above off adds back):
/// Anthropic `thinking`, OpenAI-compatible `reasoning_effort` (or the thinking format's own field), Gemini `thinkingConfig`.
/// The external providers send the level as a value in every request, so off changes nothing in their request.
/// `spidair_rpc` refuses a mid-session change to or from off where this holds (see the change record
/// `2026-12-17-thinking-level-cache-safe`).
#[must_use]
pub fn off_changes_the_request(model: &Model) -> bool {
    model.reasoning && model.api != external::EXTERNAL_API
}

/// Whether `model` takes mid-conversation effort (`supportsMidConvoEffort`, Pi's effort messages): its requests carry the
/// effort of each reply in a directive-only system turn, so a level change reaches the next request without changing the
/// request before it. Only the Anthropic Messages wire does this (see the change record `2026-12-17-mid-convo-effort`).
#[must_use]
pub fn takes_mid_convo_effort(model: &Model) -> bool {
    model.api == "anthropic-messages"
        && model
            .compat
            .as_ref()
            .and_then(|c| c.get("supportsMidConvoEffort"))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
}

/// Whether a level change on `model` keeps its prompt cache as a plain request-level change: the effort is not part of the
/// cached prefix of its API (the catalogue's `levelChangeKeepsCache`, measured on opencode-go `hy4-flash-free` and
/// `longcat-2.5`, issue #47). Such a model takes the new level in its next request, with no question.
#[must_use]
pub fn keeps_cache_on_level_change(model: &Model) -> bool {
    convert::compat_bool(model, "levelChangeKeepsCache") == Some(true)
}

/// The version of the fixed request settings of a model that takes mid-conversation effort: a constant top-level
/// `output_config.effort`, `thinking` with `block_binding`, and the mid-conversation betas. A session written with another
/// version (or none, before the settings were recorded) sends a different first request on this build.
pub const MID_CONVO_REQUEST_SETTINGS: &str = "mid-convo-effort-1";

/// The fixed request settings a request of `model` with `system_prompt` is sent with, for the session's record (see
/// [`MID_CONVO_REQUEST_SETTINGS`]): the version, and a digest of the system prompt, which is part of the cached prefix. A
/// request with another system prompt re-writes that prefix, as one with other settings does. `None` for a model whose
/// request settings do not change with the level.
#[must_use]
pub fn request_settings(model: &Model, system_prompt: &str) -> Option<String> {
    takes_mid_convo_effort(model).then(|| {
        let digest = Sha256::digest(system_prompt.as_bytes());
        let prefix = digest
            .iter()
            .take(8)
            .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
        format!("{MID_CONVO_REQUEST_SETTINGS}/{prefix:016x}")
    })
}

/// [`provider_for`] with prompt-cache settings: the breakpoint cap, and the [`CacheStats`] that record each request,
/// its usage and its cache bust (a request whose prompt prefix changed in a way that reprocesses the cached
/// conversation; a `tracing` warning is emitted too). The stats also hold the previous request of the session to
/// compare with, so a provider built for another model with the same stats compares with it.
pub fn provider_with_cache(model: &Model, auth: Auth, cache: CacheOptions) -> Result<Arc<dyn Provider>> {
    provider_unfitted(model, auth, cache).map(|provider| Arc::new(ImageFitted(provider)) as Arc<dyn Provider>)
}

/// A provider whose requests carry their images within the limits of their API (see [`images`]).
struct ImageFitted(Arc<dyn Provider>);

impl Provider for ImageFitted {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        self.0.stream(images::fit_request(req), cancel)
    }
}

/// [`provider_with_cache`] without the image limits.
fn provider_unfitted(model: &Model, auth: Auth, cache: CacheOptions) -> Result<Arc<dyn Provider>> {
    if model.api == external::EXTERNAL_API {
        return external::get(&model.provider)
            .map(|p| Arc::new(p) as Arc<dyn Provider>)
            .ok_or_else(|| {
                Error::Config(format!(
                    "external provider {} is not set up (not configured or not approved)",
                    model.provider
                ))
            });
    }
    let client = client()?;
    let long_cache = cache.long_retention.unwrap_or_else(convert::long_cache_retention);
    match model.api.as_str() {
        "anthropic-messages" => Ok(Arc::new(anthropic::Anthropic {
            client,
            auth,
            long_cache,
            tool_changes: cache.stats.tool_changes(),
            cache: Arc::new(cache::Control::new(cache, &model.api)),
        })),
        "openai-completions" => Ok(Arc::new(openai::OpenAi {
            client,
            auth,
            long_cache,
            cache: cache::Control::new(cache, &model.api),
        })),
        "openai-responses" => Ok(Arc::new(responses::Responses {
            client,
            auth,
            long_cache,
            cache: cache::Control::new(cache, &model.api),
        })),
        "google-generative-ai" => Ok(Arc::new(google::generative::Generative { client, auth })),
        "google-gemini-cli" => Ok(Arc::new(google::code_assist::CodeAssist { client, auth })),
        "google-vertex" => Ok(Arc::new(google::vertex::Vertex { client, auth })),
        other => Err(Error::Config(format!(
            "model {}/{}: api {other:?} is not supported",
            model.provider, model.id
        ))),
    }
}

/// Entry point for the fuzz targets (`engine/fuzz`): decodes raw SSE bytes with one API's event handler.
#[doc(hidden)]
pub mod fuzz {
    /// The wire format to decode.
    #[derive(Debug, Clone, Copy)]
    pub enum Api {
        Anthropic,
        OpenAi,
    }

    /// Feeds `chunks` (split anywhere) through the decoder; returns the events accepted, or the stream error.
    pub fn decode_sse(api: Api, chunks: &[&[u8]]) -> Result<usize, String> {
        let model = spidair_types::Model::default();
        match api {
            Api::Anthropic => {
                crate::http::decode_chunks(&mut crate::anthropic::Stream::new(false, Vec::new()), &model, chunks)
            }
            Api::OpenAi => {
                crate::http::decode_chunks(&mut crate::openai::Stream::new(String::new(), false), &model, chunks)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bearer_auth_has_a_token_to_renew() {
        assert!(Auth::ApiKey(Secret("key".into())).bearer().is_none());
        let token = BearerToken::new(Secret("tok".into()));
        let held = Auth::Bearer(token).bearer().expect("the bearer token");
        assert_eq!(held.get().0, "tok");
    }

    #[test]
    fn a_token_counts_the_handles_that_share_it() {
        let token = BearerToken::new(Secret("tok".into()));
        assert_eq!(token.holders(), 1);
        let shared = token.clone();
        assert_eq!(token.holders(), 2);
        drop(shared);
        assert_eq!(token.holders(), 1);
    }

    #[test]
    fn a_token_is_shown_without_its_secret() {
        let token = BearerToken::new(Secret("tok".into()));
        assert_eq!(format!("{token:?}"), "BearerToken(..)");
    }

    #[test]
    fn the_fuzz_decoder_counts_the_events_it_accepts() {
        let chunks: [&[u8]; 2] = [b"data: [DONE]\n\n", b"data: [DONE]\n\n"];
        assert_eq!(fuzz::decode_sse(fuzz::Api::OpenAi, &chunks), Ok(2));
    }
}
