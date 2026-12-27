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
//!
//! A request with a `longest_wait` also waits for a usage window to reset and for a refusal (403) to pass, and says so with
//! [`AssistantEvent::Waiting`] (see `wait`).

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
mod wait;

use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use sha2::{Digest, Sha256};
use spidair_types::{
    AssistantEvent, BoxFuture, CancelToken, Error, Model, Provider, Result, Secret, StreamRequest, ToolDef,
};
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
pub use wait::sleep_until;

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

/// A redirect is followed only on the same server (or from its `http` to its `https`): reqwest drops `authorization` on
/// the way to another one, but not `x-api-key`, `x-goog-api-key` or a model's own key header, and a 307 sends the
/// conversation again. Any other redirect is answered as the status it is.
fn same_server_redirects(attempt: reqwest::redirect::Attempt<'_>) -> reqwest::redirect::Action {
    if follows(attempt.previous(), attempt.url()) {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

/// Whether the redirect to `next` is followed, after the requests to `previous`: the same server, and not for ever.
fn follows(previous: &[reqwest::Url], next: &reqwest::Url) -> bool {
    let same = previous.last().is_some_and(|from| {
        let upgrade = from.scheme() == "http" && next.scheme() == "https";
        from.host_str() == next.host_str() && (upgrade || from.origin() == next.origin())
    });
    same && previous.len() <= MAX_REDIRECTS
}

const MAX_REDIRECTS: usize = 4;

/// The shared HTTP client.
fn client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let built = spidair_http::build_client(|builder| {
        builder
            .connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::custom(same_server_redirects))
    })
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

/// Whether `model` takes mid-conversation effort (`supportsMidConvoEffort`): the effort of each reply travels in the
/// conversation, so a level change reaches the next request without changing the request before it, and needs no question.
/// Two wires do this: Anthropic Messages (Pi's effort messages, a directive-only system turn, see the change record
/// `2026-12-17-mid-convo-effort`) and the `OpenAI` Responses API (`configuration_update` items, see
/// `2026-12-17-openai-responses`). On any other wire the switch has no effect.
#[must_use]
pub fn takes_mid_convo_effort(model: &Model) -> bool {
    matches!(model.api.as_str(), "anthropic-messages" | "openai-responses")
        && convert::compat_bool(model, "supportsMidConvoEffort") == Some(true)
}

/// Whether a level change on `model` keeps its prompt cache as a plain request-level change: the effort is not part of the
/// cached prefix of its API (the catalogue's `levelChangeKeepsCache`, measured on opencode-go `hy4-flash-free` and
/// `longcat-2.5`, issue #47). Such a model takes the new level in its next request, with no question.
#[must_use]
pub fn keeps_cache_on_level_change(model: &Model) -> bool {
    convert::compat_bool(model, "levelChangeKeepsCache") == Some(true)
}

/// The version of the fixed request settings of an Anthropic model that takes mid-conversation effort: a constant top-level
/// `output_config.effort`, `thinking` with `block_binding`, and the mid-conversation betas. A session written with another
/// version (or none, before the settings were recorded) sends a different first request on this build.
pub const MID_CONVO_REQUEST_SETTINGS: &str = "mid-convo-effort-1";

/// The fixed request settings a request of `model` with `system_prompt` is sent with, for the session's record (see
/// [`MID_CONVO_REQUEST_SETTINGS`]): the version, a digest of the system prompt and one of the declared tools. Both are part of
/// the cached prefix (the tools come first in it): a request with others re-writes it, as one with other settings does.
/// `None` for a model without such a version: the Responses API's fixed `reasoning.effort` has never changed.
#[must_use]
pub fn request_settings(model: &Model, system_prompt: &str, tools: &[ToolDef]) -> Option<String> {
    (model.api == "anthropic-messages" && takes_mid_convo_effort(model)).then(|| {
        let digest = |bytes: &[u8]| {
            Sha256::digest(bytes)
                .iter()
                .take(8)
                .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte))
        };
        let prompt = digest(system_prompt.as_bytes());
        let tools = digest(&serde_json::to_vec(tools).unwrap_or_default());
        format!("{MID_CONVO_REQUEST_SETTINGS}/{prompt:016x}/{tools:016x}")
    })
}

/// Whether a request with the settings `current` keeps the cached prefix of one recorded with `recorded` (both from
/// [`request_settings`]). A record from before the tools were part of it says nothing about them, and one is not a change.
/// `with_tools`: false leaves the tools out of the comparison.
#[must_use]
pub fn same_request_settings(recorded: &str, current: &str, with_tools: bool) -> bool {
    let parts = |settings: &str| -> Vec<String> { settings.split('/').map(str::to_owned).collect() };
    let (recorded, current) = (parts(recorded), parts(current));
    let compared = if with_tools {
        recorded.len()
    } else {
        recorded.len().min(2)
    };
    compared >= 2 && recorded.get(..compared) == current.get(..compared)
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

    /// A reasoning model of `api` with the `compat` switches of its catalogue entry.
    fn model_of(api: &str, compat: serde_json::Value) -> Model {
        Model {
            id: "m".into(),
            api: api.into(),
            provider: "p".into(),
            reasoning: true,
            compat: Some(compat),
            ..Model::default()
        }
    }

    #[test]
    fn thinking_off_changes_the_request_of_a_reasoning_model_unless_an_external_program_serves_it() {
        let none = serde_json::json!({});
        assert!(off_changes_the_request(&model_of("anthropic-messages", none.clone())));
        assert!(!off_changes_the_request(&model_of(
            external::EXTERNAL_API,
            none.clone()
        )));
        let plain = Model {
            reasoning: false,
            ..model_of("anthropic-messages", none)
        };
        assert!(
            !off_changes_the_request(&plain),
            "a model without reasoning has no such parameter"
        );
    }

    #[test]
    fn a_level_change_keeps_the_cache_only_where_the_catalogue_says_so() {
        let keeps = |compat| keeps_cache_on_level_change(&model_of("openai-completions", compat));
        assert!(keeps(serde_json::json!({"levelChangeKeepsCache": true})));
        assert!(!keeps(serde_json::json!({"levelChangeKeepsCache": false})));
        assert!(!keeps(serde_json::json!({})), "an unmeasured model asks first");
    }

    #[test]
    fn the_recorded_request_settings_read_the_same_in_every_build() {
        // The string is in session files: another one for the same request asks the user about a cache bust at resume.
        let compat = serde_json::json!({"supportsMidConvoEffort": true});
        let native = model_of("anthropic-messages", compat);
        assert_eq!(
            request_settings(&native, "", &[]).as_deref(),
            Some("mid-convo-effort-1/e3b0c44298fc1c14/4f53cda18c2baa0c"),
            "the version, then the start of the SHA-256 of the prompt and of the tools"
        );
        let plain = model_of("anthropic-messages", serde_json::json!({}));
        assert_eq!(request_settings(&plain, "", &[]), None);
    }

    #[test]
    fn a_resumed_session_keeps_its_cache_only_with_the_same_version_prompt_and_tools() {
        let sent = "mid-convo-effort-1/00000000000000aa/00000000000000bb";
        assert!(same_request_settings(sent, sent, true));
        for (other, what) in [
            ("mid-convo-effort-2/00000000000000aa/00000000000000bb", "version"),
            ("mid-convo-effort-1/00000000000000ab/00000000000000bb", "prompt"),
        ] {
            assert!(!same_request_settings(sent, other, true), "another {what}");
            assert!(
                !same_request_settings(sent, other, false),
                "another {what}, whatever the tools"
            );
        }
        let other_tools = "mid-convo-effort-1/00000000000000aa/00000000000000bc";
        assert!(!same_request_settings(sent, other_tools, true));
        assert!(
            same_request_settings(sent, other_tools, false),
            "in one process a tool change is not an update"
        );
    }

    #[test]
    fn a_record_without_the_tools_is_no_change_and_one_without_the_prompt_is() {
        let current = "mid-convo-effort-1/00000000000000aa/00000000000000bb";
        for with_tools in [true, false] {
            assert!(same_request_settings(
                "mid-convo-effort-1/00000000000000aa",
                current,
                with_tools
            ));
            assert!(!same_request_settings(
                "mid-convo-effort-1/00000000000000ab",
                current,
                with_tools
            ));
            assert!(!same_request_settings("mid-convo-effort-1", current, with_tools));
        }
    }

    #[test]
    fn the_fuzz_decoder_counts_the_events_it_accepts() {
        let chunks: [&[u8]; 2] = [b"data: [DONE]\n\n", b"data: [DONE]\n\n"];
        assert_eq!(fuzz::decode_sse(fuzz::Api::OpenAi, &chunks), Ok(2));
    }

    /// A server on this machine that answers each request with `answer` and counts them.
    fn server(answer: impl Fn(&str) -> String + Send + 'static) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let url = format!("http://127.0.0.1:{}", listener.local_addr().expect("address").port());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        std::thread::spawn(move || {
            let serve = |mut stream: std::net::TcpStream| {
                let mut request = [0; 4096];
                let n = stream.read(&mut request).unwrap_or(0);
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.write_all(answer(&String::from_utf8_lossy(&request[..n])).as_bytes());
            };
            listener.incoming().flatten().for_each(serve);
        });
        (url, hits)
    }

    /// A key in a header of the provider's own name would travel with the redirect: only the same server is followed.
    #[tokio::test]
    async fn a_redirect_to_another_server_is_not_followed() {
        let redirect = |to: &str| {
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nlocation: {to}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )
        };
        let ok = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned();
        let (other, taken) = server({
            let ok = ok.clone();
            move |_| ok.clone()
        });
        let (away, moved) = (redirect(&format!("{other}/v1")), redirect("/here"));
        let (own, asked) = server(move |request| match request.split(' ').nth(1) {
            Some("/away") => away.clone(),
            Some("/moved") => moved.clone(),
            _ => ok.clone(),
        });
        let send = |path: &str| {
            let request = client().expect("client").post(format!("{own}{path}"));
            request.header("x-api-key", "key").body("conversation").send()
        };
        assert_eq!(send("/away").await.expect("answered").status().as_u16(), 307);
        assert_eq!(taken.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(send("/moved").await.expect("answered").status().as_u16(), 200);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test]
    fn a_redirect_is_followed_on_the_same_server_and_its_https_and_a_few_times_only() {
        let url = |text: &str| reqwest::Url::parse(text).expect("url");
        let from = |text: &str, to: &str| follows(&[url(text)], &url(to));
        assert!(from("https://api.example.test/v1", "https://api.example.test/v2"));
        assert!(from("http://api.example.test/v1", "https://api.example.test/v1"));
        for (one, other) in [
            ("https://api.example.test/", "http://api.example.test/"),
            ("https://api.example.test/", "https://other.example.test/"),
            ("https://api.example.test/", "https://api.example.test:8443/"),
            ("http://api.example.test:80/", "http://api.example.test:81/"),
            ("http://api.example.test/", "https://other.example.test/"),
        ] {
            assert!(!from(one, other), "{one} -> {other}");
        }
        let here = url("https://api.example.test/");
        assert!(follows(&vec![here.clone(); MAX_REDIRECTS], &here));
        assert!(!follows(&vec![here.clone(); MAX_REDIRECTS + 1], &here));
        assert!(!follows(&[], &here));
    }
}
