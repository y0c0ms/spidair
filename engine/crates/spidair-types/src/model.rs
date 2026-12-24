//! Model descriptors, `models.json` and thinking levels.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::message::Extra;
use crate::usage::js_number;

/// Default context window of a `models.json` model without one (Pi's default).
pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;
/// Default output token limit of a `models.json` model without one (Pi's default).
pub const DEFAULT_MAX_TOKENS: u64 = 16_384;

/// How hard a model thinks (Pi's `ThinkingLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    /// No reasoning.
    #[default]
    Off,
    /// Minimal reasoning.
    Minimal,
    /// Low.
    Low,
    /// Medium.
    Medium,
    /// High.
    High,
    /// Extra high.
    Xhigh,
    /// The model's maximum.
    Max,
}

impl ThinkingLevel {
    /// All levels, lowest first.
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    /// Pi's string for the level.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ThinkingLevel {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|l| l.as_str() == s)
            .ok_or_else(|| Error::Config(format!("unknown thinking level {s:?}")))
    }
}

/// The levels `model` supports, lowest first: the picker's list and the `subagent` tool's check (Pi's
/// `getSupportedThinkingLevels`). A non-reasoning model has only `off`; `xhigh` and `max` are offered only when the
/// model's `thinkingLevelMap` names them; a level mapped to `null` is unsupported.
pub fn supported_thinking_levels(model: &Model) -> Vec<ThinkingLevel> {
    if !model.reasoning {
        return vec![ThinkingLevel::Off];
    }
    ThinkingLevel::ALL
        .into_iter()
        .filter(
            |level| match model.thinking_level_map.as_ref().and_then(|m| m.get(level.as_str())) {
                Some(None) => false,
                Some(Some(_)) => true,
                None => !matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max),
            },
        )
        .collect()
}

/// Input a model accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputModality {
    /// Text.
    Text,
    /// Images.
    Image,
}

/// Price tier above an input size.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostTier {
    /// $/M uncached input tokens.
    #[serde(serialize_with = "js_number")]
    pub input: f64,
    /// $/M output tokens.
    #[serde(serialize_with = "js_number")]
    pub output: f64,
    /// $/M cache read tokens.
    #[serde(serialize_with = "js_number")]
    pub cache_read: f64,
    /// $/M cache write tokens.
    #[serde(serialize_with = "js_number")]
    pub cache_write: f64,
    /// The tier applies when the input is larger than this.
    pub input_tokens_above: u64,
}

/// Prices of a model in $ per million tokens (Pi's `ModelCost`); missing fields are 0.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelCost {
    /// Uncached input.
    #[serde(serialize_with = "js_number")]
    pub input: f64,
    /// Output.
    #[serde(serialize_with = "js_number")]
    pub output: f64,
    /// Cache read.
    #[serde(serialize_with = "js_number")]
    pub cache_read: f64,
    /// Cache write.
    #[serde(serialize_with = "js_number")]
    pub cache_write: f64,
    /// Prices for large inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tiers: Option<Vec<CostTier>>,
}

/// A resolved model (Pi's `Model`): everything a provider needs to call it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    /// Model id sent to the API.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Wire API (`anthropic-messages`, `openai-completions`, ...).
    pub api: String,
    /// Provider name (`anthropic`, `llama-swap`, ...).
    pub provider: String,
    /// API base URL.
    pub base_url: String,
    /// True when the model can reason.
    #[serde(default)]
    pub reasoning: bool,
    /// Accepted input.
    #[serde(default)]
    pub input: Vec<InputModality>,
    /// Context window in tokens.
    pub context_window: u64,
    /// Output token limit.
    pub max_tokens: u64,
    /// Prices.
    #[serde(default)]
    pub cost: ModelCost,
    /// Extra HTTP headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Provider values per thinking level (`null` = level unsupported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level_map: Option<BTreeMap<String, Option<String>>>,
    /// API specific compatibility switches (Pi's `compat`), raw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Value>,
    /// The model may run a subagent (`subagent({model})` and the picker's subagent list): only `Some(true)`, the
    /// operator's `[sub]` mark, says it may; `None` and `Some(false)` say it may not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<bool>,
    /// The remote catalog (models.dev) no longer lists this model: the catalogue keeps it (a model is never deleted
    /// over a catalog change) and the `/model` panel marks it `[stale]`. A model `models.json` names or overrides is
    /// never marked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// Unknown fields (`promptCache`, `samplingParams`, `inputLimits`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// What the subagent rule needs of a model: the `subagent` flag of its metadata, and the two halves of the
/// `provider/id` references use. Implemented by the host's [`Model`] and by the `/model` panel's row model, so one
/// function ([`subagent_may_run`]) decides what a subagent may run on for the tool and for the picker alike.
pub trait SubagentModel {
    /// The model's `subagent` mark: only `Some(true)` allows it; `Some(false)` and `None` refuse it.
    fn subagent_flag(&self) -> Option<bool>;

    /// Provider and id, as `subagentModels:` and the pickers write a reference.
    fn subagent_key(&self) -> (&str, &str);
}

/// True when `reference` names a model with `key` (`provider` and `id`): `provider/id` or a bare id,
/// case-insensitive, as `subagentModels:` in an agent's front matter and the `subagent` tool's `model` argument write
/// them.
pub fn reference_names(reference: &str, (provider, id): (&str, &str)) -> bool {
    reference.eq_ignore_ascii_case(id)
        || (reference.len() == provider.len() + id.len() + 1
            && reference.eq_ignore_ascii_case(&format!("{provider}/{id}")))
}

/// True when `model` may run a subagent: the operator marked it (`subagent: true`, shown `[sub]` in `/model`), and,
/// when `allowed` is a list (an agent's `subagentModels:`), the list names it. A model with no mark may not: the mark
/// is opt-in, so a new model in the catalogue never becomes a subagent model by itself. `None` narrows nothing beyond
/// the mark; `Some(&[])` allows no model at all. This is the whole rule: the `subagent` tool's accepted set and the `/model --subagent` offer are both
/// this function, so they cannot disagree.
pub fn subagent_may_run<M: SubagentModel + ?Sized>(model: &M, allowed: Option<&[String]>) -> bool {
    if model.subagent_flag() != Some(true) {
        return false;
    }
    match allowed {
        None => true,
        Some(list) => list.iter().any(|r| reference_names(r, model.subagent_key())),
    }
}

/// The models of `models` a subagent may run on, in order: [`subagent_may_run`] over the slice.
pub fn subagent_capable<'a, M: SubagentModel>(models: &'a [M], allowed: Option<&[String]>) -> Vec<&'a M> {
    models.iter().filter(|m| subagent_may_run(*m, allowed)).collect()
}

impl SubagentModel for Model {
    fn subagent_flag(&self) -> Option<bool> {
        self.subagent
    }

    fn subagent_key(&self) -> (&str, &str) {
        (&self.provider, &self.id)
    }
}

impl Model {
    /// True when the model accepts images.
    pub fn supports_images(&self) -> bool {
        self.input.contains(&InputModality::Image)
    }

    /// True when the model may run a subagent: only a model marked `subagent: true` may (see [`subagent_may_run`]).
    pub fn subagent_capable(&self) -> bool {
        subagent_may_run(self, None)
    }

    /// The model as the picker, the scope and `subagentModels:` name it: `provider/id`.
    pub fn full_id(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

/// An API key from config; `Debug` never shows it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// A model entry of a provider in `models.json` (Pi's `ModelDefinition`); unset fields take provider or Pi
/// defaults in [`ProviderConfig::resolve`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDefinition {
    /// Model id.
    pub id: String,
    /// Display name (default: the id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Wire API (default: the provider's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// Base URL (default: the provider's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Reasoning support (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// Accepted input (default text).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Vec<InputModality>>,
    /// Context window (default [`DEFAULT_CONTEXT_WINDOW`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Output limit (default [`DEFAULT_MAX_TOKENS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Prices (default 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCost>,
    /// Headers added to the provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Provider values per thinking level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level_map: Option<BTreeMap<String, Option<String>>>,
    /// Compatibility switches, raw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Value>,
    /// May the model run a subagent: only `true` (the operator's `[sub]` mark) says it may.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<bool>,
    /// Unknown fields, copied into the model.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A provider in `models.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Base URL of its models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Wire API of its models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// API key (or `$ENV`/command reference, resolved by the provider crate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<Secret>,
    /// Headers for all its models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Send the key as `Authorization: Bearer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<bool>,
    /// Compatibility switches for all its models, raw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Value>,
    /// Models it adds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<ModelDefinition>>,
    /// Partial overrides of built-in models by id, raw.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_overrides: BTreeMap<String, Value>,
    /// Unknown fields (`oauth`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl ProviderConfig {
    /// The full model for `def` of this provider (named `provider`), with Pi's defaults.
    pub fn resolve(&self, provider: &str, def: &ModelDefinition) -> Result<Model> {
        let missing = |what: &str| Error::Config(format!("model {provider}/{}: no {what}", def.id));
        let api = def
            .api
            .clone()
            .or_else(|| self.api.clone())
            .ok_or_else(|| missing("api"))?;
        let base_url = def
            .base_url
            .clone()
            .or_else(|| self.base_url.clone())
            .ok_or_else(|| missing("baseUrl"))?;
        let headers = match (&self.headers, &def.headers) {
            (None, None) => None,
            (a, b) => Some(
                a.iter()
                    .chain(b)
                    .flatten()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
        };
        Ok(Model {
            id: def.id.clone(),
            name: def.name.clone().unwrap_or_else(|| def.id.clone()),
            api,
            provider: provider.to_owned(),
            base_url,
            reasoning: def.reasoning.unwrap_or(false),
            input: def.input.clone().unwrap_or_else(|| vec![InputModality::Text]),
            context_window: def.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW),
            max_tokens: def.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            cost: def.cost.clone().unwrap_or_default(),
            headers,
            thinking_level_map: def.thinking_level_map.clone(),
            compat: def.compat.clone().or_else(|| self.compat.clone()),
            subagent: def.subagent,
            stale: false,
            extra: def.extra.clone(),
        })
    }
}

/// The `models.json` file: custom providers and models.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsConfig {
    /// Providers by name.
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl ModelsConfig {
    /// Parses `models.json` text.
    pub fn parse(text: &str) -> Result<Self> {
        Ok(serde_json::from_str(text)?)
    }

    /// Reads and parses a `models.json` file.
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    /// All models the file defines, resolved (overrides of built-in models are not applied here).
    pub fn models(&self) -> Result<Vec<Model>> {
        let mut out = Vec::new();
        for (name, provider) in &self.providers {
            for def in provider.models.iter().flatten() {
                out.push(provider.resolve(name, def)?);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const MODELS_JSON: &str = r#"{
      "providers": {
        "anthropic": {"modelOverrides": {"claude-x": {"reasoning": true, "cost": {"cacheRead": 0.3}}}},
        "omniroute": {"baseUrl": "http://omni:20128/v1", "api": "openai-completions", "models": []},
        "llama-swap": {
          "baseUrl": "http://localhost:8080/v1", "api": "openai-completions", "apiKey": "not-a-real-key",
          "headers": {"X-A": "1"},
          "models": [
            {"id": "qwen", "reasoning": true, "contextWindow": 32768, "maxTokens": 8192,
             "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}, "headers": {"X-B": "2"},
             "promptCache": {"short": 300}},
            {"id": "tiny", "name": "Tiny", "api": "anthropic-messages", "input": ["text", "image"]}
          ]
        }
      }
    }"#;

    #[test]
    fn models_json_resolves_with_defaults() {
        let cfg = ModelsConfig::parse(MODELS_JSON).unwrap();
        let models = cfg.models().unwrap();
        assert_eq!(models.len(), 2);
        let qwen = &models[0];
        assert_eq!(
            (qwen.id.as_str(), qwen.name.as_str(), qwen.provider.as_str()),
            ("qwen", "qwen", "llama-swap")
        );
        assert_eq!(qwen.api, "openai-completions");
        assert_eq!(qwen.base_url, "http://localhost:8080/v1");
        assert!(qwen.reasoning && !qwen.supports_images());
        assert_eq!((qwen.context_window, qwen.max_tokens), (32768, 8192));
        let headers = qwen.headers.as_ref().unwrap();
        assert_eq!(headers.len(), 2);
        assert_eq!(qwen.extra["promptCache"], json!({"short": 300}));
        let tiny = &models[1];
        assert_eq!((tiny.name.as_str(), tiny.api.as_str()), ("Tiny", "anthropic-messages"));
        assert!(tiny.supports_images() && !tiny.reasoning);
        assert_eq!(
            (tiny.context_window, tiny.max_tokens),
            (DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS)
        );
        let anthropic = &cfg.providers["anthropic"];
        assert!(anthropic.models.is_none());
        assert_eq!(anthropic.model_overrides["claude-x"]["cost"]["cacheRead"], json!(0.3));
        let ser = serde_json::to_value(&cfg).unwrap();
        assert_eq!(ser, serde_json::from_str::<Value>(MODELS_JSON).unwrap());
    }

    #[test]
    fn api_key_never_shows_in_debug() {
        let cfg = ModelsConfig::parse(MODELS_JSON).unwrap();
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("not-a-real-key"));
        assert!(dbg.contains("Secret(***)"));
    }

    #[test]
    fn missing_api_or_url_is_a_config_error() {
        let p = ProviderConfig {
            base_url: Some("http://x".into()),
            ..ProviderConfig::default()
        };
        let def = ModelDefinition {
            id: "m".into(),
            ..ModelDefinition::default()
        };
        let err = p.resolve("p", &def).unwrap_err();
        assert_eq!(err.to_string(), "config: model p/m: no api");
        let p = ProviderConfig {
            api: Some("a".into()),
            ..ProviderConfig::default()
        };
        assert!(p.resolve("p", &def).unwrap_err().to_string().ends_with("no baseUrl"));
        let cfg = ModelsConfig {
            providers: [("p".to_owned(), p)].into(),
            ..ModelsConfig::default()
        };
        let mut cfg = cfg;
        cfg.providers.get_mut("p").unwrap().models = Some(vec![def]);
        assert!(cfg.models().is_err());
        assert!(matches!(ModelsConfig::parse("{"), Err(Error::Json(_))));
        assert!(matches!(
            ModelsConfig::load(Path::new("/nonexistent/models.json")),
            Err(Error::Io(_))
        ));
    }

    #[test]
    fn thinking_levels() {
        for l in ThinkingLevel::ALL {
            assert_eq!(l.as_str().parse::<ThinkingLevel>().unwrap(), l);
            assert_eq!(serde_json::to_value(l).unwrap(), json!(l.to_string()));
        }
        assert!("ultra".parse::<ThinkingLevel>().is_err());
        assert!(ThinkingLevel::Off < ThinkingLevel::Xhigh);
        assert_eq!(ThinkingLevel::default(), ThinkingLevel::Off);
    }

    /// A non-reasoning model has only `off`; `xhigh` and `max` need the model's map to name them; a level the map sets
    /// to `null` is dropped.
    #[test]
    fn supported_thinking_levels_follow_reasoning_and_the_map() {
        assert_eq!(supported_thinking_levels(&Model::default()), [ThinkingLevel::Off]);
        let reasoning = Model {
            reasoning: true,
            ..Model::default()
        };
        assert_eq!(
            supported_thinking_levels(&reasoning),
            [
                ThinkingLevel::Off,
                ThinkingLevel::Minimal,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High
            ]
        );
        let mapped = Model {
            thinking_level_map: Some([("off".to_owned(), None), ("xhigh".to_owned(), Some("xhigh".to_owned()))].into()),
            ..reasoning
        };
        assert_eq!(
            supported_thinking_levels(&mapped),
            [
                ThinkingLevel::Minimal,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Xhigh
            ]
        );
    }

    /// Only the operator's mark, `subagent: true`, lets a model run a subagent: absent metadata and `subagent: false`
    /// both mean it may not.
    #[test]
    fn a_model_is_subagent_capable_only_when_marked() {
        let plain: Model = serde_json::from_value(json!({
            "id": "m", "name": "M", "api": "openai-completions", "provider": "p",
            "baseUrl": "http://x", "contextWindow": 1000, "maxTokens": 100
        }))
        .unwrap();
        assert_eq!(plain.subagent, None);
        assert!(!plain.subagent_capable(), "no mark, no subagent");
        assert_eq!(plain.full_id(), "p/m");
        assert!(
            Model {
                subagent: Some(true),
                ..plain.clone()
            }
            .subagent_capable()
        );
        assert!(
            !Model {
                subagent: Some(false),
                ..plain.clone()
            }
            .subagent_capable()
        );
        // Absent from the serialized form too, so a cache written before the flag still reads back.
        assert!(serde_json::to_value(&plain).unwrap().get("subagent").is_none());
    }

    /// `models.json` carries the flag on a model of its own and overrides it on a built-in one.
    #[test]
    fn models_json_sets_the_subagent_flag() {
        let cfg = ModelsConfig::parse(
            r#"{"providers":{"p":{"baseUrl":"http://x","api":"openai-completions",
                 "models":[{"id":"plain"},{"id":"off","subagent":false}],
                 "modelOverrides":{"plain":{"subagent":false}}}}}"#,
        )
        .unwrap();
        let models = cfg.models().unwrap();
        assert_eq!(models[0].id, "plain");
        assert_eq!(
            models[0].subagent, None,
            "the override is applied by the registry, not here"
        );
        assert_eq!(models[1].subagent, Some(false));
        assert!(!models[1].subagent_capable());
    }

    /// The one rule the `subagent` tool and the `/model --subagent` picker share: a model runs a subagent only when it
    /// is marked and an agent's list (if any) names it, a reference matches as `provider/id` or as a bare id (case-insensitive),
    /// `None` narrows nothing and `Some(&[])` allows nothing.
    #[test]
    fn the_subagent_rule_is_capability_then_the_agents_list() {
        let model = |provider: &str, id: &str, flag: Option<bool>| Model {
            provider: provider.into(),
            id: id.into(),
            subagent: flag,
            ..Model::default()
        };
        let models = [
            model("a", "m", None),
            model("a", "tiny", Some(false)),
            model("b", "big", Some(true)),
        ];
        let allowed = |refs: &[&str]| refs.iter().map(|r| (*r).to_owned()).collect::<Vec<String>>();
        let ids = |list: Vec<&Model>| list.into_iter().map(Model::full_id).collect::<Vec<String>>();

        assert_eq!(ids(subagent_capable(&models, None)), ["b/big"]);
        assert_eq!(
            ids(subagent_capable(&models, Some(&allowed(&["b/big", "a/tiny", "a/m"])))),
            ["b/big"],
            "a list does not make an unmarked model capable"
        );
        assert_eq!(ids(subagent_capable(&models, Some(&[]))), Vec::<String>::new());
        assert!(
            !subagent_may_run(&models[0], None) && !subagent_may_run(&models[1], None),
            "neither absent metadata nor `subagent: false` is a mark"
        );

        assert!(reference_names("b/big", ("b", "big")));
        assert!(reference_names("B/BIG", ("b", "big")));
        assert!(reference_names("big", ("b", "big")));
        assert!(!reference_names("b/bigger", ("b", "big")), "a prefix is not a name");
        assert!(!reference_names("other/big", ("b", "big")));
        assert!(!reference_names("", ("b", "big")));
        assert!(
            !reference_names("xxxxx", ("b", "big")),
            "a reference of the right length is not a name"
        );
    }
}
