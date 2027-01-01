//! models.dev as the catalog source (`https://models.dev/api.json`, the file the Node harness itself reads). The
//! engine's own catalog (`config_builtin_models.json`) is a snapshot; models.dev is what the gateways list today, so
//! `/model`'s Ctrl+R reads it, a start fills it itself when there is nothing cached to read, and a start with a cache
//! reads the cache and never the network.
//!
//! Call order (the caller decides when):
//! 1. [`read_cache`] at start: the JSON a previous run fetched, with its fetch timestamp. No cache (or one that holds
//!    no model, [`Remote::is_empty`]) means a start fetches once in the background; no cache means "catalog only" only
//!    after that fetch failed, and the built-in catalog still works.
//! 2. [`fetch`] on demand (Ctrl+R) and at start when nothing usable is cached: `GET {URL}` with a 15 s timeout, like
//!    discovery. The answer is written with [`write_cache`] and trimmed to the providers [`PROVIDERS`] names.
//! 3. [`merge`] puts the remote models into the catalog: a model the remote lists and the catalog lacks is added, a
//!    model the catalog has keeps its own api/base URL/overrides, and a model the remote no longer lists is MARKED
//!    [`stale`](spidair_types::Model::stale), never deleted.
//!
//! The providers the engine takes from models.dev are [`PROVIDERS`]: the two opencode gateways and the direct providers
//! (anthropic, google), so a model released today shows after Ctrl+R without a new build. The built-in catalog is the
//! offline snapshot (no cache and no network) and the template for what models.dev does not carry: a NEW model gets its
//! `compat`, `thinkingLevelMap`, `promptCache` and `inputLimits` from the catalog row of the same provider and api that
//! shares the longest id prefix with it ([`template_for`]). [`derive`](fn@derive) takes the mapping (which api, which base
//! URL) from the models the catalog already has for that provider, so a provider with no model in the catalog gets the
//! remote's own URL and may route wrongly.
//!
//! Nothing here prints, panics or keeps a credential: models.dev takes no key.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spidair_types::{
    CostTier, DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS, InputModality, Model, ModelCost, ModelsConfig,
};

/// The catalog source, as the Node harness reads it.
pub const URL: &str = "https://models.dev/api.json";
/// The cache file, under the agent dir's `cache/`.
pub const CACHE_FILE: &str = "models-dev.json";
/// How long a fetch may take (the same 15 s discovery gives a refresh).
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// The providers whose models the engine takes from models.dev: the two opencode gateways and the direct providers
/// anthropic and google (operator, 2026-12-22: a new model must not need a new build). A catalog row keeps what it has
/// (see [`merge`]); a model models.dev lists and the catalog lacks is added with the template's fields
/// ([`template_for`]). To add a provider, add its name here; [`derive`](fn@derive) then maps its models from the
/// same-provider models the catalog already has.
pub const PROVIDERS: [&str; 4] = ["opencode", "opencode-go", "anthropic", "google"];

/// Providers models.dev does not list that carry another provider's models: `anthropic-api` is the Anthropic models on an
/// API key (the registry copies the catalog's rows to it), so Ctrl+R gives it the new ones too.
const MIRRORS: [(&str, &str); 1] = [("anthropic-api", "anthropic")];

/// What went wrong reading models.dev, as the panel's source line says it: `models.dev: offline`, `models.dev: 503`,
/// `models.dev: parse`, `models.dev: bad url`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    /// No answer at all (no route, timeout, refused connection).
    Offline,
    /// An HTTP status that is not a success.
    Status(u16),
    /// An answer that is not the JSON this module reads.
    Parse,
    /// The URL the source is set to is not one a client can call: a wrong setting (`SPIDAIR_MODELS_DEV_URL` with a
    /// typo, or a bare host), not a dead network. Waiting does not fix it, and it must not read as `offline`, which
    /// says the endpoint is down and hides the typo for as long as the setting keeps it.
    BadUrl,
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline => f.write_str("offline"),
            Self::Status(code) => write!(f, "{code}"),
            Self::Parse => f.write_str("parse"),
            Self::BadUrl => f.write_str("bad url"),
        }
    }
}

/// One model as models.dev lists it, trimmed to the fields the engine reads (the cache keeps this form, not the
/// 6.6 MB body: same ids, same names, same limits and prices, no descriptions).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    /// The model id, as the gateway takes it.
    pub id: String,
    /// The display name.
    #[serde(default)]
    pub name: String,
    /// It can reason.
    #[serde(default)]
    pub reasoning: bool,
    /// It takes images (`attachment` on models.dev, or `image` in its input modalities).
    #[serde(default)]
    pub image: bool,
    /// Context window.
    #[serde(default)]
    pub context: u64,
    /// Output limit.
    #[serde(default)]
    pub output: u64,
    /// Prices, in $ per million tokens (models.dev's unit, the engine's too).
    #[serde(default)]
    pub cost: ModelCost,
    /// The model's own `@ai-sdk` package, when it names one (`@ai-sdk/anthropic` on the anthropic gateway).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    /// The model's own API URL, when it overrides the provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
}

impl Listed {
    /// The `Stale`-free model of `provider` in the catalog's own terms, or `None` for an entry with no id.
    fn to_model(&self, provider: &str, catalog: &[Model]) -> Option<Model> {
        let (api, base_url) = derive(self, provider, catalog)?;
        Some(Model {
            id: self.id.clone(),
            name: if self.name.is_empty() {
                self.id.clone()
            } else {
                self.name.clone()
            },
            api,
            provider: provider.to_owned(),
            base_url,
            reasoning: self.reasoning,
            input: if self.image {
                vec![InputModality::Text, InputModality::Image]
            } else {
                vec![InputModality::Text]
            },
            context_window: if self.context > 0 {
                self.context
            } else {
                DEFAULT_CONTEXT_WINDOW
            },
            max_tokens: if self.output > 0 {
                self.output
            } else {
                DEFAULT_MAX_TOKENS
            },
            cost: self.cost.clone(),
            compat: mid_convo_effort(provider, self).then(|| serde_json::json!({"supportsMidConvoEffort": true})),
            ..Model::default()
        })
        .map(|model| with_template(model, catalog))
    }
}

/// The catalog row a NEW model takes the fields models.dev does not carry from: a row of the same provider and api, not
/// stale, whose id shares the longest prefix with `model`'s (`claude-opus-5-5` for `claude-opus-5-6`); on a tie the
/// greatest id, which is the newest of a family. `None` when the catalog has no row of that provider and api.
fn template_for<'a>(model: &Model, catalog: &'a [Model]) -> Option<&'a Model> {
    let shared = |m: &Model| m.id.chars().zip(model.id.chars()).take_while(|(a, b)| a == b).count();
    catalog
        .iter()
        .filter(|m| m.provider == model.provider && m.api == model.api && !m.stale && m.id != model.id)
        .max_by(|a, b| shared(a).cmp(&shared(b)).then_with(|| a.id.cmp(&b.id)))
}

/// `model` with the template row's `compat`, `thinkingLevelMap`, `promptCache` and `inputLimits` (the fields models.dev
/// does not list): a new model of a known provider and api inherits what the family needs, so it works without a catalog
/// edit. Switches the model already has (the GPT-6 effort default) win over the template's.
fn with_template(mut model: Model, catalog: &[Model]) -> Model {
    let Some(template) = template_for(&model, catalog) else {
        return model;
    };
    model.thinking_level_map = template.thinking_level_map.clone();
    if let Some(base) = template.compat.clone() {
        let mut compat = base;
        if let Some(switches) = compat.as_object_mut() {
            // Measured on one model, not a property of the family: a new model is measured before it may switch levels
            // without a question (docs/engine/THINKING-LEVELS.md), so these are not inherited.
            for key in ["levelChangeKeepsCache", "offKeepsCache"] {
                switches.remove(key);
            }
        }
        if let (Some(own), Some(merged)) = (model.compat.as_ref().and_then(Value::as_object), compat.as_object_mut()) {
            for (key, value) in own {
                merged.insert(key.clone(), value.clone());
            }
        }
        model.compat = (!compat.as_object().is_some_and(serde_json::Map::is_empty)).then_some(compat);
    }
    for key in ["promptCache", "inputLimits"] {
        if let Some(value) = template.extra.get(key) {
            model.extra.insert(key.to_owned(), value.clone());
        }
    }
    model
}

/// Whether a models.dev row takes its thinking level as configuration updates (`supportsMidConvoEffort`): the GPT-6
/// family on the `@ai-sdk/openai` package, on `OpenCode` Go only (measured live). `OpenCode` Zen's rows are unmeasured and
/// get no default. The `OpenCode` gateway passes the updates through, so a level change keeps the cached prompt; a
/// `models.json` override can turn it off.
fn mid_convo_effort(provider: &str, listed: &Listed) -> bool {
    provider == "opencode-go" && listed.npm.as_deref() == Some("@ai-sdk/openai") && listed.id.starts_with("gpt-6")
}

/// The wire API and base URL of one remote model: the mapping the catalog already uses for that provider.
///
/// - `@ai-sdk/anthropic` (or an `.../anthropic/...` URL) is the anthropic messages API, whose base URL the catalog
///   keeps without the trailing `/v1` (`https://opencode.ai/inference/go/anthropic`);
/// - `@ai-sdk/google` (or an `.../google/...` URL) is the Gemini API, whose base URL keeps its `/v1beta`;
/// - `@ai-sdk/openai` is the `OpenAI` Responses API (`openai-responses`), as Pi's catalog maps every such model;
/// - everything else is `openai-completions` on the URL as models.dev gives it.
///
/// The base URL is the one the catalog has for a model of this provider on that api (so the two providers' mapping
/// stays exactly as it was), else the remote's own URL, trimmed the same way.
fn derive(listed: &Listed, provider: &str, catalog: &[Model]) -> Option<(String, String)> {
    let npm = listed.npm.as_deref().unwrap_or("");
    let url = listed.api.as_deref().unwrap_or("");
    let anthropic = npm == "@ai-sdk/anthropic" || url.contains("/anthropic/");
    let google = npm == "@ai-sdk/google" || url.contains("/google/");
    let api = if anthropic {
        "anthropic-messages"
    } else if google {
        "google-generative-ai"
    } else if npm == "@ai-sdk/openai" {
        "openai-responses"
    } else {
        "openai-completions"
    };
    // The base the catalog has for this provider on this api; a Responses model without one of its own shares the
    // chat completions base (the same OpenAI-compatible URL on the gateways).
    let candidates: &[&str] = if api == "openai-responses" {
        &["openai-responses", "openai-completions"]
    } else {
        &[api]
    };
    let known = candidates.iter().find_map(|a| {
        catalog
            .iter()
            .find(|m| m.provider == provider && m.api == *a)
            .map(|m| m.base_url.clone())
    });
    let base_url = known.or_else(|| {
        let url = (!url.is_empty()).then(|| url.to_owned())?;
        Some(if api == "anthropic-messages" {
            url.trim_end_matches('/').trim_end_matches("/v1").to_owned()
        } else {
            url
        })
    })?;
    Some((api.to_owned(), base_url))
}

/// The models.dev catalog the engine reads: the two providers' models and when they were fetched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Remote {
    /// The URL the answer came from.
    pub url: String,
    /// When it was fetched, in milliseconds since the epoch.
    pub fetched_at: i64,
    /// The models of each provider, in the order models.dev lists them.
    pub providers: BTreeMap<String, Vec<Listed>>,
}

impl Remote {
    /// How many models `provider` has.
    #[must_use]
    pub fn count(&self, provider: &str) -> usize {
        self.providers.get(provider).map_or(0, Vec::len)
    }

    /// True when it lists no model of any [`PROVIDERS`] provider: a cache in this shape is no better than none, so the
    /// config's start asks for one fetch (`Config::wants_models_dev_fetch`) instead of reading it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.providers.values().all(Vec::is_empty)
    }

    /// How many of `provider`'s listed models route to each wire API, in catalog terms ([`derive`](fn@derive)): the check that a
    /// models.dev change did not quietly re-route a provider (the opencode-go split is 30 openai-completions, 6
    /// openai-responses, 7 anthropic-messages, 2 google-generative-ai).
    #[must_use]
    pub fn api_split(&self, provider: &str, catalog: &[Model]) -> BTreeMap<String, usize> {
        let mut out: BTreeMap<String, usize> = BTreeMap::new();
        for listed in self.providers.get(provider).into_iter().flatten() {
            if let Some((api, _)) = derive(listed, provider, catalog) {
                *out.entry(api).or_default() += 1;
            }
        }
        out
    }

    /// The ids `provider` lists.
    #[must_use]
    pub fn ids(&self, provider: &str) -> BTreeSet<&str> {
        self.providers
            .get(provider)
            .into_iter()
            .flatten()
            .map(|m| m.id.as_str())
            .collect()
    }
}

/// Where the catalog's models.dev part came from, for the panel's source line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Origin {
    /// A fetch this run made (Ctrl+R).
    Fetched,
    /// The cache a previous run wrote.
    Cache,
    /// Neither: the catalog is the built-in one.
    #[default]
    None,
}

/// The line (or lines) the `/model` panel shows under its list: which source answered, how many models it has, and
/// how many rows the catalog keeps although the remote dropped them. `models` is the merged catalog.
#[must_use]
pub fn source_lines(remote: Option<&Remote>, origin: Origin, now_ms: i64, models: &[Model]) -> Vec<String> {
    let Some(remote) = remote else {
        return vec!["models.dev: catalog only (no cache)".to_owned()];
    };
    let counts: Vec<String> = PROVIDERS.iter().map(|p| format!("{p} {}", remote.count(p))).collect();
    let stale = models.iter().filter(|m| m.stale).count();
    let when = match origin {
        Origin::Fetched => "fetched now".to_owned(),
        Origin::Cache => format!("cache from {}", age(now_ms.saturating_sub(remote.fetched_at))),
        Origin::None => "catalog only".to_owned(),
    };
    let stale = if stale == 0 {
        String::new()
    } else {
        format!(" · {stale} stale")
    };
    vec![format!("models.dev: {when} ({}){stale}", counts.join(", "))]
}

/// An age in milliseconds as the panel writes it: `just now`, `12m ago`, `3h ago`, `2d ago`.
fn age(ms: i64) -> String {
    let minutes = ms / 60_000;
    match minutes {
        0 => "just now".to_owned(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// Milliseconds since the epoch, as the cache and the source line measure time.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// Whether `url` is something a client can call: an absolute `http`/`https` URL with a host. `SPIDAIR_MODELS_DEV_URL`
/// is typed by the operator, so a value that is not is a wrong setting ([`SourceError::BadUrl`]), told apart from an
/// endpoint that did not answer ([`SourceError::Offline`]).
#[must_use]
pub fn is_url(url: &str) -> bool {
    reqwest::Url::parse(url.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

/// GET `url` (a 15 s timeout unless `timeout` says otherwise), trimmed to [`PROVIDERS`].
pub async fn fetch(url: &str, timeout: Duration) -> Result<Remote, SourceError> {
    // The setting itself, before the network: a value that is not a URL cannot answer, and saying `offline` would put
    // the blame on the endpoint.
    let url = url.trim();
    if !is_url(url) {
        return Err(SourceError::BadUrl);
    }
    let client = spidair_http::client().map_err(|_| SourceError::BadUrl)?;
    let response = client.get(url).timeout(timeout).send().await.map_err(|e| {
        if e.is_builder() {
            SourceError::BadUrl
        } else {
            SourceError::Offline
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(SourceError::Status(status.as_u16()));
    }
    let text = response.text().await.map_err(|_| SourceError::Offline)?;
    let body: Value = serde_json::from_str(&text).map_err(|_| SourceError::Parse)?;
    parse(url, &body, now_ms())
}

/// The providers' models of an api.json body, with the fetch timestamp `fetched_at`. A body that is not the
/// provider → models map this module reads is [`SourceError::Parse`]; a provider models.dev no longer lists is an
/// empty list (its models are all stale, none of them deleted).
pub fn parse(url: &str, body: &Value, fetched_at: i64) -> Result<Remote, SourceError> {
    let root = body.as_object().ok_or(SourceError::Parse)?;
    let mut providers = BTreeMap::new();
    for name in PROVIDERS {
        let models = root.get(name).and_then(|p| p.get("models")).and_then(Value::as_object);
        // models.dev names the package once per provider (`@ai-sdk/anthropic` on anthropic): a model without its own
        // `provider.npm` takes it, so the direct providers' models map to their wire API.
        let default_npm = root.get(name).and_then(|p| p.get("npm")).and_then(Value::as_str);
        let mut listed: Vec<Listed> = models
            .into_iter()
            .flatten()
            // A model that cannot chat (an embedding, speech, image or realtime model) or cannot call tools never runs
            // the agent: it is no model of this catalogue.
            .filter(|(_, entry)| can_chat(entry))
            .map(|(id, entry)| {
                let mut listed = listed_model(id, entry);
                if listed.npm.is_none() {
                    listed.npm = default_npm.map(str::to_owned);
                }
                listed
            })
            .collect();
        // models.dev's object order is not stable; the panel and the cache are.
        listed.sort_by(|a, b| a.id.cmp(&b.id));
        providers.insert(name.to_owned(), listed);
    }
    Ok(Remote {
        url: url.to_owned(),
        fetched_at,
        providers,
    })
}

/// Whether a models.dev entry is a chat model with tool calls: its `type`, when named, is `chat`, and `tool_call` is
/// not false.
fn can_chat(entry: &Value) -> bool {
    entry
        .get("type")
        .and_then(Value::as_str)
        .is_none_or(|kind| kind == "chat")
        && entry.get("tool_call") != Some(&Value::Bool(false))
}

/// The price tiers of a models.dev `cost` object: entries whose `tier.type` is `context`, its `size` the input size
/// above which the tier's prices apply.
fn cost_tiers(cost: Option<&Value>) -> Option<Vec<CostTier>> {
    let tiers = cost?.get("tiers")?.as_array()?;
    let parsed: Vec<CostTier> = tiers
        .iter()
        .filter_map(|entry| {
            let kind = entry.get("tier").unwrap_or(entry);
            if kind.get("type").and_then(Value::as_str) != Some("context") {
                return None;
            }
            let input_tokens_above = kind.get("size").and_then(Value::as_u64)?;
            // A price the tier does not name is the base price of the model (only the fields a tier changes are listed:
            // a missing cache_write above the tier is not free).
            let base = |key: &str| cost.and_then(|c| c.get(key)).and_then(Value::as_f64);
            let price = |key: &str| {
                entry
                    .get(key)
                    .and_then(Value::as_f64)
                    .or_else(|| base(key))
                    .unwrap_or(0.0)
            };
            Some(CostTier {
                input: price("input"),
                output: price("output"),
                cache_read: price("cache_read"),
                cache_write: price("cache_write"),
                input_tokens_above,
            })
        })
        .collect();
    (!parsed.is_empty()).then_some(parsed)
}

/// One entry of a provider's `models` object as [`Listed`] (`id` wins over the object key, as the Node harness reads
/// it).
fn listed_model(key: &str, entry: &Value) -> Listed {
    let id = entry
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(key);
    let provider = entry.get("provider");
    let number = |value: Option<&Value>| -> u64 {
        let n = value.and_then(Value::as_f64).unwrap_or(0.0);
        if n.is_finite() && n >= 1.0 {
            n.round().to_string().parse().unwrap_or(0)
        } else {
            0
        }
    };
    let limit = entry.get("limit");
    let cost = entry.get("cost");
    let cents = |k: &str| cost.and_then(|c| c.get(k)).and_then(Value::as_f64).unwrap_or(0.0);
    let images = entry.get("attachment") == Some(&Value::Bool(true))
        || entry
            .get("modalities")
            .and_then(|m| m.get("input"))
            .and_then(Value::as_array)
            .is_some_and(|m| m.iter().any(|v| v.as_str() == Some("image")));
    Listed {
        id: id.to_owned(),
        name: entry.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
        reasoning: entry.get("reasoning") == Some(&Value::Bool(true)),
        image: images,
        context: number(limit.and_then(|l| l.get("context"))),
        output: number(limit.and_then(|l| l.get("output"))),
        cost: ModelCost {
            input: cents("input"),
            output: cents("output"),
            cache_read: cents("cache_read"),
            cache_write: cents("cache_write"),
            tiers: cost_tiers(cost),
        },
        npm: provider
            .and_then(|p| p.get("npm"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        api: provider
            .and_then(|p| p.get("api"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// The `provider/id`s the user's `models.json` names or overrides: a model the operator customised is never marked
/// stale (their file wins over the remote's silence).
#[must_use]
pub fn user_defined(config: &ModelsConfig) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for provider in PROVIDERS.into_iter().chain(MIRRORS.map(|(mirror, _)| mirror)) {
        let Some(entry) = config.providers.get(provider) else {
            continue;
        };
        for id in entry.model_overrides.keys() {
            out.insert(format!("{provider}/{id}"));
        }
        for def in entry.models.iter().flatten() {
            out.insert(format!("{provider}/{}", def.id));
        }
    }
    out
}

/// Merges `remote` into `models`, the catalog the engine shows:
///
/// - a model the remote lists and the catalog lacks is ADDED, with the api and base URL [`derive`](fn@derive) gives it;
/// - a model the catalog already has keeps everything it has (its api, base URL, prices, and the `models.json`
///   overrides the registry applied): only its stale mark is cleared;
/// - a model of a merged provider the remote no longer lists is MARKED stale and never removed, unless `user_defined`
///   names or overrides it — then it is left alone, silently;
/// - models of any other provider are untouched.
///
/// Returns how many rows it marked stale.
pub fn merge(models: &mut Vec<Model>, remote: &Remote, user_defined: &BTreeSet<String>) -> usize {
    let catalog = models.clone();
    let mut added: Vec<Model> = Vec::new();
    // Each provider of the catalog with the models.dev list that feeds it: its own, and for a [`MIRRORS`] provider the
    // one it mirrors.
    let mirrored = MIRRORS
        .iter()
        .filter(|(mirror, _)| catalog.iter().any(|m| m.provider == *mirror));
    let feeds: Vec<(&str, &str)> = remote
        .providers
        .keys()
        .map(|p| (p.as_str(), p.as_str()))
        .chain(
            mirrored
                .copied()
                .filter(|(_, source)| remote.providers.contains_key(*source)),
        )
        .collect();
    for &(provider, source) in &feeds {
        for entry in remote.providers.get(source).into_iter().flatten() {
            match models.iter_mut().find(|m| m.provider == provider && m.id == entry.id) {
                Some(existing) => mark_listed(existing, entry),
                // Built from the provider's own rows (api, base URL and template): a mirror's `baseUrl` may differ from
                // its source's, and its key must go nowhere else. Without a row on that api the model is left out.
                None => added.extend(entry.to_model(provider, &catalog)),
            }
        }
    }
    models.extend(added);
    let mut stale = 0;
    for model in models.iter_mut() {
        let Some(&(_, source)) = feeds.iter().find(|(provider, _)| *provider == model.provider) else {
            continue;
        };
        let listed = remote.ids(source).contains(model.id.as_str());
        let untouched = user_defined.contains(&model.full_id());
        model.stale = !listed && !untouched;
        if model.stale {
            stale += 1;
        }
    }
    stale
}

/// A catalog row models.dev lists: it is not stale, and a GPT-6 row gets the effort switch unless it has a value.
fn mark_listed(model: &mut Model, listed: &Listed) {
    model.stale = false;
    if mid_convo_effort(&model.provider, listed) {
        set_compat_default(model, "supportsMidConvoEffort");
    }
}

/// Sets `key` to true in a row's `compat` unless the row has a value for it: a catalog row keeps its own switches, and
/// only one that does not say gets the models.dev default.
fn set_compat_default(model: &mut Model, key: &str) {
    let compat = model.compat.get_or_insert_with(|| serde_json::json!({}));
    if let Some(switches) = compat.as_object_mut() {
        switches.entry(key).or_insert(Value::Bool(true));
    }
}

/// The cache file of `agent_dir`.
#[must_use]
pub fn cache_file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("cache").join(CACHE_FILE)
}

/// The cached catalog, when there is one and it parses. A cache for another URL is ignored (the source moved).
#[must_use]
pub fn read_cache(agent_dir: &Path, url: &str) -> Option<Remote> {
    let text = std::fs::read_to_string(cache_file(agent_dir)).ok()?;
    let remote: Remote = serde_json::from_str(&text).ok()?;
    (remote.url == url).then_some(remote)
}

/// Saves the catalog for the next start, with its fetch timestamp. The file is replaced in one step (a temp file in
/// the same folder, then a rename), so a start that reads the cache at the same time reads the whole old file or the
/// whole new one, never half of either. Write failures are ignored: an unwritable cache never blocks the catalog.
pub fn write_cache(agent_dir: &Path, remote: &Remote) {
    let file = cache_file(agent_dir);
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let Ok(text) = serde_json::to_string(remote) else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(dir) else {
        return;
    };
    if tmp.write_all(text.as_bytes()).is_err() || tmp.as_file().sync_all().is_err() {
        return;
    }
    tmp.persist(file).ok();
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn catalog() -> Vec<Model> {
        vec![
            Model {
                id: "glm-5.3".into(),
                provider: "opencode-go".into(),
                api: "openai-completions".into(),
                base_url: "https://opencode.ai/inference/go/openai/v1".into(),
                ..Model::default()
            },
            Model {
                id: "claude-haiku-5-5".into(),
                provider: "opencode-go".into(),
                api: "anthropic-messages".into(),
                base_url: "https://opencode.ai/inference/go/anthropic".into(),
                ..Model::default()
            },
            Model {
                id: "keep".into(),
                provider: "anthropic".into(),
                api: "anthropic-messages".into(),
                base_url: "https://api.anthropic.com".into(),
                ..Model::default()
            },
        ]
    }

    fn body() -> Value {
        json!({
            "opencode-go": {"api": "https://opencode.ai/inference/go/openai/v1", "models": {
                "glm-5.3": {"id": "glm-5.3", "name": "GLM 5.3", "limit": {"context": 1_000_000, "output": 131_072}},
                "grok-4.7": {"id": "grok-4.7", "name": "Grok 4.7", "reasoning": true, "attachment": true,
                             "limit": {"context": 500_000, "output": 500_000},
                             "cost": {"input": 2, "output": 6, "cache_read": 0.5},
                             "provider": {"npm": "@ai-sdk/openai",
                                          "api": "https://opencode.ai/inference/go/openai/v1"}},
                "qwen4-max": {"id": "qwen4-max", "provider": {"npm": "@ai-sdk/anthropic",
                                          "api": "https://opencode.ai/inference/go/anthropic/v1"}},
                "gemini-x": {"id": "gemini-x", "provider": {"npm": "@ai-sdk/google",
                                          "api": "https://opencode.ai/inference/go/google/v1beta"}}
            }},
            "opencode": {"models": {"big-pickle": {"id": "big-pickle", "name": "Big Pickle"}}},
            "anthropic": {"models": {"keep": {"id": "keep"}, "claude": {"id": "claude"}}}
        })
    }

    /// The api and base URL come from the catalog's own mapping: the anthropic URL without its `/v1`, the Gemini URL
    /// as it is, everything else on the provider's openai URL. A provider the catalog has no model for falls back to
    /// the remote's own URL.
    #[test]
    fn the_wire_api_and_base_url_follow_the_catalogs_mapping() {
        let catalog = catalog();
        let remote = parse(URL, &body(), 1).unwrap();
        let listed = |id: &str| {
            remote.providers["opencode-go"]
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.to_model("opencode-go", &catalog))
        };
        let grok = listed("grok-4.7").unwrap();
        assert_eq!(grok.api, "openai-responses", "@ai-sdk/openai is the Responses API");
        assert_eq!(grok.base_url, "https://opencode.ai/inference/go/openai/v1");
        assert_eq!((grok.context_window, grok.max_tokens), (500_000, 500_000));
        assert!((grok.cost.input - 2.0).abs() < 1e-9 && (grok.cost.cache_read - 0.5).abs() < 1e-9);
        assert!(grok.reasoning && grok.supports_images());
        let qwen = listed("qwen4-max").unwrap();
        assert_eq!(qwen.api, "anthropic-messages");
        assert_eq!(qwen.base_url, "https://opencode.ai/inference/go/anthropic");
        let gemini = listed("gemini-x").unwrap();
        assert_eq!(gemini.api, "google-generative-ai");
        assert_eq!(gemini.base_url, "https://opencode.ai/inference/go/google/v1beta");
        // The direct providers are read too: a model released today must show after Ctrl+R without a new build.
        assert!(remote.providers.contains_key("anthropic") && remote.providers.contains_key("google"));
    }

    /// The merge adds what the remote lists, keeps every field of what the catalog already has, and marks what the
    /// remote dropped instead of deleting it.
    #[test]
    fn the_merge_adds_marks_and_never_deletes() {
        let mut models = catalog();
        models[0].cost.input = 42.0;
        models.push(Model {
            id: "local".into(),
            provider: "llama-swap".into(),
            api: "openai-completions".into(),
            ..Model::default()
        });
        let remote = parse(URL, &body(), 1).unwrap();
        let stale = merge(&mut models, &remote, &BTreeSet::new());
        let go: Vec<&Model> = models.iter().filter(|m| m.provider == "opencode-go").collect();
        let ids: Vec<&str> = go.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            ["glm-5.3", "claude-haiku-5-5", "gemini-x", "grok-4.7", "qwen4-max"],
            "the catalog's own rows first, then the remote's, in id order"
        );
        assert_eq!(stale, 1, "claude-haiku-5-5 left the remote");
        assert!(go[1].stale, "and it is marked, not deleted");
        assert!(go[1].subagent.is_none(), "the rest of it is untouched");
        assert!(
            (go[0].cost.input - 42.0).abs() < 1e-9,
            "a model the catalog has keeps its own fields"
        );
        assert!(!go[0].stale);
        assert!(
            !models.iter().any(|m| m.provider == "llama-swap" && m.stale),
            "a provider models.dev does not feed does not change"
        );
    }

    /// A model the user's `models.json` names or overrides is never marked stale: their file wins over the remote's
    /// silence.
    #[test]
    fn a_model_the_user_defined_is_never_marked_stale() {
        let mut models = catalog();
        let remote = parse(URL, &body(), 1).unwrap();
        let config: ModelsConfig = serde_json::from_value(json!({"providers": {"opencode-go": {
            "modelOverrides": {"claude-haiku-5-5": {"contextWindow": 7}},
            "models": [{"id": "mine"}]
        }}}))
        .unwrap();
        let mine = user_defined(&config);
        assert!(mine.contains("opencode-go/claude-haiku-5-5") && mine.contains("opencode-go/mine"));
        let stale = merge(&mut models, &remote, &mine);
        assert_eq!(stale, 0);
        assert!(models.iter().all(|m| !m.stale));
    }

    /// The source line says which source answered, how many models it has and how many rows are stale.
    #[test]
    fn the_source_line_names_the_source_and_the_counts() {
        let remote = parse(URL, &body(), 1_000).unwrap();
        let mut models = catalog();
        merge(&mut models, &remote, &BTreeSet::new());
        assert_eq!(
            source_lines(None, Origin::None, 1_000, &models),
            ["models.dev: catalog only (no cache)"]
        );
        assert_eq!(
            source_lines(Some(&remote), Origin::Fetched, 1_000, &models),
            ["models.dev: fetched now (opencode 1, opencode-go 4, anthropic 2, google 0) · 1 stale"]
        );
        assert_eq!(
            source_lines(Some(&remote), Origin::Cache, 1_000 + 12 * 60_000, &models),
            ["models.dev: cache from 12m ago (opencode 1, opencode-go 4, anthropic 2, google 0) · 1 stale"]
        );
        assert_eq!(age(600), "just now");
        assert_eq!(age(3 * 86_400_000), "3d ago");
    }

    /// The cache carries the trimmed JSON and its fetch timestamp, and a cache written for another URL is ignored.
    #[test]
    fn the_cache_round_trips_with_its_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_cache(dir.path(), URL).is_none(), "no cache, no catalog");
        let remote = parse(URL, &body(), 1_234).unwrap();
        write_cache(dir.path(), &remote);
        let cached = read_cache(dir.path(), URL).unwrap();
        assert_eq!(cached, remote);
        assert_eq!(cached.fetched_at, 1_234);
        assert_eq!(cached.count("opencode-go"), 4);
        assert!(read_cache(dir.path(), "https://example.invalid/api.json").is_none());
        assert!(cache_file(dir.path()).ends_with("cache/models-dev.json"));
    }

    /// The source is read the way discovery is: a 15 s timeout, and the cache under the agent dir's `cache/`.
    #[test]
    fn the_source_has_the_discovery_timeout_and_the_agent_cache_dir() {
        assert_eq!(TIMEOUT, Duration::from_secs(15));
        assert_eq!(URL, "https://models.dev/api.json");
        assert!(cache_file(Path::new("/agent")).ends_with("cache/models-dev.json"));
    }

    #[test]
    fn a_body_that_is_not_the_catalog_is_a_parse_error() {
        assert_eq!(parse(URL, &json!([1, 2]), 0), Err(SourceError::Parse));
        assert_eq!(SourceError::Offline.to_string(), "offline");
        assert_eq!(SourceError::Status(503).to_string(), "503");
        assert_eq!(SourceError::Parse.to_string(), "parse");
        assert_eq!(SourceError::BadUrl.to_string(), "bad url");
        // A provider models.dev dropped entirely is an empty list: every one of its rows is stale, none is removed,
        // and a provider the merge does not cover (llama-swap) is not marked at all.
        let empty = parse(URL, &json!({}), 0).unwrap();
        let mut models = catalog();
        let stale = merge(&mut models, &empty, &BTreeSet::new());
        assert_eq!(stale, 3, "the two opencode-go rows and the anthropic one");
        assert_eq!(models.len(), 3, "nothing was deleted");
        assert!(
            models.iter().all(|m| m.stale),
            "every row of a merged provider is marked"
        );
    }

    /// A write goes through a temp file in the same folder and a rename: the cache folder holds the cache and nothing
    /// else (no half-written or leftover temp file), and what it holds reads back.
    #[test]
    fn a_write_leaves_no_temp_file_and_the_cache_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let remote = parse(URL, &body(), 4_242).unwrap();
        write_cache(dir.path(), &remote);
        write_cache(dir.path(), &remote);
        let mut names: Vec<String> = std::fs::read_dir(dir.path().join("cache"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [CACHE_FILE.to_owned()], "the cache, and no temp file beside it");
        assert_eq!(read_cache(dir.path(), URL), Some(remote));
    }

    /// A catalog no provider lists a model in is empty, which is what makes a start fetch again: a cache in that shape
    /// is no better than none.
    #[test]
    fn an_empty_catalog_says_so() {
        assert!(parse(URL, &json!({}), 0).unwrap().is_empty());
        assert!(parse(URL, &json!({"opencode": {"models": {}}}), 0).unwrap().is_empty());
        let remote = parse(URL, &body(), 0).unwrap();
        assert!(!remote.is_empty(), "two providers with models");
    }

    /// The URL the source is set to is checked before any request: a value that is not an http(s) URL is `bad url`, not
    /// `offline`, and no connection is attempted for it.
    #[tokio::test]
    async fn a_value_that_is_not_a_url_is_a_bad_url_and_never_a_request() {
        assert!(is_url(URL));
        assert!(is_url(" http://127.0.0.1:1/api.json "), "the setting is trimmed");
        for wrong in [
            "",
            "off",
            "127.0.0.1:1/api.json",
            "http//models.dev/api.json",
            "ftp://models.dev/api.json",
        ] {
            assert!(!is_url(wrong), "{wrong:?} is not a URL a client can call");
            assert_eq!(
                fetch(wrong, TIMEOUT).await,
                Err(SourceError::BadUrl),
                "{wrong:?} is a wrong setting, and answers at once"
            );
        }
    }

    #[test]
    fn an_age_is_written_in_minutes_hours_or_days() {
        assert_eq!(age(0), "just now");
        assert_eq!(age(5 * 60_000), "5m ago");
        assert_eq!(age(90 * 60_000), "1h ago", "a 90-minute age is an hour");
        assert_eq!(age(3 * 3_600_000), "3h ago");
        assert_eq!(age(2 * 86_400_000), "2d ago");
    }

    fn listed(value: Value) -> Listed {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn now_ms_is_the_epoch_in_milliseconds() {
        let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
        let now = now_ms();
        let after = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
        assert!(
            u128::try_from(now).is_ok_and(|n| n >= before && n <= after),
            "{before} {now} {after}"
        );
    }

    #[test]
    fn api_split_counts_each_models_wire_api() {
        let catalog = catalog();
        let remote = Remote {
            url: URL.into(),
            fetched_at: 0,
            providers: BTreeMap::from([(
                "opencode-go".to_owned(),
                vec![
                    listed(json!({"id": "a", "npm": "@ai-sdk/openai"})),
                    listed(json!({"id": "b", "npm": "@ai-sdk/openai"})),
                    listed(json!({"id": "c", "npm": "@ai-sdk/anthropic"})),
                    listed(json!({"id": "d", "npm": "@ai-sdk/google", "api": "https://h/google/v1beta"})),
                ],
            )]),
        };
        let split = remote.api_split("opencode-go", &catalog);
        assert_eq!(split.get("openai-responses"), Some(&2), "{split:?}");
        assert_eq!(split.get("openai-completions"), None, "{split:?}");
        assert_eq!(split.get("anthropic-messages"), Some(&1), "{split:?}");
        assert_eq!(split.get("google-generative-ai"), Some(&1), "{split:?}");
    }

    #[tokio::test]
    async fn a_valid_url_is_requested_and_its_body_parsed() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body()))
            .mount(&server)
            .await;
        let remote = fetch(&server.uri(), TIMEOUT).await.expect("a 200 body parses");
        assert_eq!(remote.count("opencode-go"), 4);
    }

    #[test]
    fn a_listed_model_keeps_its_name_limits_and_flags() {
        let catalog = catalog();
        let model = listed(
            json!({"id": "glm-5.3", "name": "GLM 5.3", "reasoning": true, "image": true,
            "context": 4000, "output": 900, "cost": {"input": 2.0}}),
        )
        .to_model("opencode-go", &catalog)
        .unwrap();
        assert_eq!((model.id.as_str(), model.name.as_str()), ("glm-5.3", "GLM 5.3"));
        assert!(model.reasoning);
        assert_eq!(model.input, [InputModality::Text, InputModality::Image]);
        assert_eq!((model.context_window, model.max_tokens), (4000, 900));
        assert_eq!(model.cost.input, 2.0);
        let bare = listed(json!({"id": "glm-5.3", "limit": {"context": 0}}))
            .to_model("opencode-go", &catalog)
            .unwrap();
        assert_eq!(bare.name, "glm-5.3", "no name: the id");
        assert_eq!(bare.input, [InputModality::Text], "no image flag: text only");
        assert_eq!(bare.context_window, DEFAULT_CONTEXT_WINDOW, "no limit: the default");
        assert_eq!(bare.max_tokens, DEFAULT_MAX_TOKENS);
    }

    #[test]
    fn a_listed_limit_below_one_is_no_limit() {
        let entry = listed_model("m", &json!({"limit": {"context": 0.5, "output": 1.5}}));
        assert_eq!(
            (entry.context, entry.output),
            (0, 2),
            "0.5 is no limit, 1.5 rounds to 2"
        );
        assert_eq!(listed_model("m", &json!({"limit": {"context": 1500.4}})).context, 1500);
    }

    /// The GPT-6 family on `@ai-sdk/openai` takes the effort switch; the other `OpenAI` rows and other packages do not.
    #[test]
    fn a_gpt6_row_on_the_openai_package_takes_the_effort_switch_and_no_other_does() {
        let catalog = catalog();
        let row = |id: &str, npm: &str| {
            listed(json!({"id": id, "npm": npm, "api": "https://opencode.ai/inference/go/openai/v1"}))
                .to_model("opencode-go", &catalog)
                .unwrap()
        };
        let luna = row("gpt-6-luna", "@ai-sdk/openai");
        assert_eq!(luna.api, "openai-responses");
        assert_eq!(luna.base_url, "https://opencode.ai/inference/go/openai/v1");
        assert_eq!(luna.compat, Some(json!({"supportsMidConvoEffort": true})));
        assert_eq!(row("grok-4.7", "@ai-sdk/openai").api, "openai-responses");
        assert_eq!(row("grok-4.7", "@ai-sdk/openai").compat, None, "not the GPT-6 family");
        assert_eq!(
            row("gpt-5.6-luna", "@ai-sdk/openai").compat,
            None,
            "not the GPT-6 family"
        );
        let other = row("gpt-6-luna", "@ai-sdk/openai-compatible");
        assert_eq!((other.api.as_str(), other.compat), ("openai-completions", None));
        let zen = listed(json!({"id": "gpt-6-luna", "npm": "@ai-sdk/openai", "api": "https://opencode.ai/zen/v1"}))
            .to_model("opencode", &catalog)
            .unwrap();
        assert_eq!(zen.compat, None, "OpenCode Zen is unmeasured: no default");
    }

    /// A merge adds the effort switch to a catalog's GPT-6 row that has no value of its own, keeps the row's other
    /// switches, and keeps a value the row has (an explicit `false` stays).
    #[test]
    fn a_merge_gives_a_stored_gpt6_row_the_switch_unless_it_says_otherwise() {
        let stored = |id: &str, compat: Option<Value>| Model {
            id: id.into(),
            api: "openai-responses".into(),
            provider: "opencode-go".into(),
            compat,
            ..Model::default()
        };
        let mut models = vec![
            stored("gpt-6-luna", Some(json!({"sessionAffinityFormat": "openai-nosession"}))),
            stored("gpt-6-sol", Some(json!({"supportsMidConvoEffort": false}))),
            stored("grok-4.7", None),
        ];
        let remote = Remote {
            url: URL.into(),
            fetched_at: 0,
            providers: BTreeMap::from([(
                "opencode-go".to_owned(),
                vec![
                    listed(json!({"id": "gpt-6-luna", "npm": "@ai-sdk/openai", "api": "https://h/v1"})),
                    listed(json!({"id": "gpt-6-sol", "npm": "@ai-sdk/openai", "api": "https://h/v1"})),
                    listed(json!({"id": "grok-4.7", "npm": "@ai-sdk/openai", "api": "https://h/v1"})),
                ],
            )]),
        };
        merge(&mut models, &remote, &BTreeSet::new());
        assert_eq!(
            models[0].compat,
            Some(json!({"sessionAffinityFormat": "openai-nosession", "supportsMidConvoEffort": true}))
        );
        assert_eq!(models[1].compat, Some(json!({"supportsMidConvoEffort": false})));
        assert_eq!(
            models[2].compat, None,
            "a row the family rule does not reach gets nothing"
        );
    }

    #[test]
    fn a_listed_entry_reads_its_id_reasoning_and_images() {
        let by_key = listed_model("key-name", &json!({"id": ""}));
        assert_eq!(by_key.id, "key-name", "an empty id gives the object key");
        let by_id = listed_model("key-name", &json!({"id": "real"}));
        assert_eq!(by_id.id, "real");
        assert!(listed_model("k", &json!({"reasoning": true})).reasoning);
        assert!(!listed_model("k", &json!({"reasoning": "yes"})).reasoning);
        assert!(listed_model("k", &json!({"attachment": true})).image);
        assert!(listed_model("k", &json!({"modalities": {"input": ["text", "image"]}})).image);
        assert!(!listed_model("k", &json!({"modalities": {"input": ["text"]}})).image);
    }

    #[test]
    fn the_anthropic_and_google_mapping_is_by_package_or_url() {
        let catalog = catalog();
        let by_package = listed(json!({"id": "x", "npm": "@ai-sdk/anthropic"}));
        assert_eq!(
            derive(&by_package, "opencode-go", &catalog).unwrap().0,
            "anthropic-messages"
        );
        let by_url = listed(json!({"id": "x", "api": "https://h/anthropic/v1"}));
        assert_eq!(
            derive(&by_url, "opencode-go", &catalog).unwrap().0,
            "anthropic-messages"
        );
        assert_eq!(
            derive(&by_url, "opencode", &catalog).unwrap().1,
            "https://h/anthropic",
            "a provider the catalog lacks takes the URL, with the anthropic /v1 trimmed"
        );
        let google = listed(json!({"id": "x", "api": "https://h/google/v1beta"}));
        assert_eq!(
            derive(&google, "opencode-go", &catalog).unwrap().0,
            "google-generative-ai"
        );
        let responses = listed(json!({"id": "x", "npm": "@ai-sdk/openai"}));
        assert_eq!(
            derive(&responses, "opencode-go", &catalog).unwrap().0,
            "openai-responses"
        );
        let plain = listed(json!({"id": "x"}));
        assert_eq!(derive(&plain, "opencode-go", &catalog).unwrap().0, "openai-completions");
    }

    fn anthropic_row(id: &str, compat: Value, level: &str, cache_short: u64) -> Model {
        let mut row = Model {
            id: id.into(),
            name: id.into(),
            provider: "anthropic".into(),
            api: "anthropic-messages".into(),
            base_url: "https://api.anthropic.com".into(),
            compat: Some(compat),
            thinking_level_map: Some([("high".to_owned(), Some(level.to_owned()))].into_iter().collect()),
            ..Model::default()
        };
        row.extra.insert("promptCache".into(), json!({"short": cache_short}));
        row.extra
            .insert("inputLimits".into(), json!({"maxRequestBytes": 33_554_432}));
        row
    }

    /// A model released after the catalog snapshot: models.dev lists it, the catalog has no row, Ctrl+R adds it with the
    /// fields models.dev does not carry taken from the same family's row (the longest shared id prefix), and the base URL
    /// and api of the provider.
    #[test]
    fn a_new_direct_provider_model_is_added_with_the_templates_fields() {
        let mut models = vec![
            anthropic_row(
                "claude-opus-5-5",
                json!({"supportsMidConvoEffort": true, "supportsTemperature": false}),
                "high",
                300,
            ),
            anthropic_row("claude-sonnet-5-5", json!({"supportsTemperature": true}), "med", 60),
        ];
        let body = json!({"anthropic": {"npm": "@ai-sdk/anthropic", "models": {
            "claude-opus-5-5": {"id": "claude-opus-5-5"},
            "claude-sonnet-5-5": {"id": "claude-sonnet-5-5"},
            "claude-opus-5-6": {"id": "claude-opus-5-6", "name": "Claude Opus 5.6", "reasoning": true,
                "attachment": true, "limit": {"context": 1_000_000, "output": 128_000},
                "cost": {"input": 4, "output": 20, "cache_read": 0.2, "cache_write": 5}}
        }}});
        let remote = parse(URL, &body, 1).unwrap();
        let stale = merge(&mut models, &remote, &BTreeSet::new());
        assert_eq!(stale, 0);
        let new = models
            .iter()
            .find(|m| m.id == "claude-opus-5-6")
            .expect("the new model is added");
        assert_eq!(
            (new.provider.as_str(), new.api.as_str()),
            ("anthropic", "anthropic-messages")
        );
        assert_eq!(new.base_url, "https://api.anthropic.com");
        assert_eq!((new.context_window, new.max_tokens), (1_000_000, 128_000));
        assert!(new.reasoning && new.supports_images());
        assert_eq!(
            new.compat,
            Some(json!({"supportsMidConvoEffort": true, "supportsTemperature": false})),
            "the opus row, not the sonnet one"
        );
        assert_eq!(
            new.thinking_level_map.as_ref().unwrap()["high"],
            Some("high".to_owned())
        );
        assert_eq!(new.extra["promptCache"], json!({"short": 300}));
        assert_eq!(new.extra["inputLimits"], json!({"maxRequestBytes": 33_554_432}));
    }

    /// A catalog id models.dev no longer lists stays, marked stale (claude-sonnet-4-5 left models.dev's anthropic list).
    #[test]
    fn a_catalog_only_direct_provider_id_becomes_stale_and_stays() {
        let mut models = vec![anthropic_row("claude-sonnet-4-5", json!({}), "high", 300)];
        let remote = parse(
            URL,
            &json!({"anthropic": {"npm": "@ai-sdk/anthropic", "models": {"claude-opus-5-6": {"id": "claude-opus-5-6"}}}}),
            1,
        )
        .unwrap();
        let stale = merge(&mut models, &remote, &BTreeSet::new());
        assert_eq!(stale, 1);
        let old = models.iter().find(|m| m.id == "claude-sonnet-4-5").expect("kept");
        assert!(old.stale);
        assert!(
            models.iter().any(|m| m.id == "claude-opus-5-6"),
            "and the new one is added"
        );
    }

    /// With no row of the provider and api in the catalog there is no template: the model keeps what models.dev gave it.
    #[test]
    fn a_new_model_with_no_template_row_keeps_only_what_the_remote_lists() {
        // The other api's row has every template field, so that taking it as the template would show.
        let mut models = vec![Model {
            api: "openai-completions".into(),
            ..anthropic_row("keep", json!({"supportsTemperature": false}), "high", 300)
        }];
        let remote = parse(
            URL,
            &json!({"anthropic": {"models": {"claude-x": {"id": "claude-x", "provider": {"npm": "@ai-sdk/anthropic",
                "api": "https://api.anthropic.com/v1"}}}}}),
            1,
        )
        .unwrap();
        merge(&mut models, &remote, &BTreeSet::new());
        let x = models.iter().find(|m| m.id == "claude-x").expect("added");
        assert!(x.compat.is_none() && x.thinking_level_map.is_none() && x.extra.is_empty());
    }

    /// The API-key provider carries the Anthropic models: a new one is added to it too, with its own provider name.
    #[test]
    fn a_new_anthropic_model_reaches_the_api_key_provider_too() {
        let row = anthropic_row("claude-opus-5-5", json!({"supportsTemperature": false}), "high", 300);
        let mut models = vec![
            row.clone(),
            Model {
                provider: "anthropic-api".into(),
                base_url: "https://gateway.example.test".into(),
                ..row
            },
        ];
        let remote = parse(
            URL,
            &json!({"anthropic": {"npm": "@ai-sdk/anthropic", "models": {"claude-opus-5-6": {"id": "claude-opus-5-6"}}}}),
            1,
        )
        .unwrap();
        let stale = merge(&mut models, &remote, &BTreeSet::new());
        assert_eq!(stale, 2, "the dropped id is marked on both");
        let new = models
            .iter()
            .find(|m| m.provider == "anthropic-api" && m.id == "claude-opus-5-6")
            .expect("added for the API key too");
        assert_eq!(new.base_url, "https://gateway.example.test", "the mirror's own address");
        assert_eq!(new.compat, Some(json!({"supportsTemperature": false})));
    }
}
