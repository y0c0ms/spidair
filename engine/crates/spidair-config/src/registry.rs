//! The model list: built-in models (pi-ai's catalog, newer entries from Pi's `models-store.json`), with the
//! providers and overrides of `models.json` on top (Pi's `provider-composer.js`).

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use spidair_types::{Model, ModelsConfig, ProviderConfig, Result};

/// Built-in chat models: pi-ai 1.6.1 `providers/data/anthropic.json`, and the `anthropic-messages` and
/// `openai-completions` chat models of `opencode.json` and `opencode-go.json` (the APIs this engine speaks; their
/// Gemini and Responses models are left out).
/// The provider of the Anthropic models with an API key (see [`Registry::build`]).
pub(super) const ANTHROPIC_API: &str = "anthropic-api";
const BUILTIN_MODELS: &str = include_str!("config_builtin_models.json");
/// pi-ai's `providers/data/.manifest.json` `generatedAt` (2026-11-25T13:18:26.631Z): a stored catalog only counts
/// when it is newer.
const BUILTIN_GENERATED_AT_MS: i64 = 1_795_612_706_631;
/// Fields of a `modelOverrides` entry that Pi applies, and `subagent`: the engine's own capability flag, `false`
/// for a model that must not run subagents.
const OVERRIDE_FIELDS: [&str; 14] = [
    "name",
    "reasoning",
    "thinkingLevelMap",
    "input",
    "inputLimits",
    "cost",
    "promptCache",
    "contextWindow",
    "maxTokens",
    "samplingParams",
    "samplingParamsByThinkingLevel",
    "compat",
    "headers",
    "subagent",
];

/// One provider's entry in `models-store.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreEntry {
    #[serde(default)]
    models: Vec<Value>,
    last_modified: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Registry {
    models: Vec<Model>,
    config: ModelsConfig,
    /// Providers served by an external process: usable without credentials.
    external: std::collections::BTreeSet<String>,
    /// Providers registered at run time (`set_provider`, `set_discovered`, `set_external`): `models.json` cannot
    /// rebuild them, so [`Registry::runtime`] hands them to a refresh.
    runtime: std::collections::BTreeSet<String>,
}

/// The providers of the built-in catalog.
pub(super) fn builtin_providers() -> Vec<String> {
    let mut models: Vec<Model> = serde_json::from_str(BUILTIN_MODELS).unwrap_or_default();
    models.push(Model {
        provider: ANTHROPIC_API.to_owned(),
        ..Model::default()
    });
    dedup(models.into_iter().map(|m| m.provider))
}

impl Registry {
    pub(super) fn load(models_json: &Path, store_json: &Path) -> Result<Self> {
        let config = match spidair_types::open_shared(models_json).and_then(std::io::read_to_string) {
            Ok(text) => ModelsConfig::parse(text.trim_start_matches('\u{feff}'))
                .map_err(|e| spidair_types::Error::Config(format!("{}: {e}", models_json.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ModelsConfig::default(),
            Err(e) => return Err(e.into()),
        };
        let store: serde_json::Map<String, Value> = match std::fs::read_to_string(store_json) {
            Ok(text) => match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
                Ok(store) => store,
                Err(e) => {
                    // The stored catalogue is only a cache: a cut file is a notice, not a start that fails.
                    spidair_types::startup_notice(&format!(
                        "ignoring the model catalogue cache {}: {e}",
                        store_json.display()
                    ));
                    serde_json::Map::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
            Err(e) => return Err(e.into()),
        };
        Self::build(config, &store)
    }

    fn build(config: ModelsConfig, store: &serde_json::Map<String, Value>) -> Result<Self> {
        let mut builtin: Vec<Model> = serde_json::from_str(BUILTIN_MODELS)?;
        // `anthropic-api`: the Anthropic models once more, for an API key billed to the API balance, so it can be
        // stored next to the `anthropic` subscription login (auth.json keeps one credential per provider).
        let api: Vec<Model> = builtin
            .iter()
            .filter(|m| m.provider == "anthropic")
            .map(|m| Model {
                provider: ANTHROPIC_API.to_owned(),
                ..m.clone()
            })
            .collect();
        builtin.extend(api);
        let providers: Vec<String> = dedup(builtin.iter().map(|m| m.provider.clone()));
        for provider in &providers {
            if let Some(entry) = store.get(provider) {
                overlay(&mut builtin, provider, entry);
            }
        }
        let mut models = Vec::new();
        for provider in &providers {
            let base: Vec<Model> = builtin.iter().filter(|m| &m.provider == provider).cloned().collect();
            models.extend(compose(provider, base, config.providers.get(provider))?);
        }
        for (name, provider) in &config.providers {
            if !providers.contains(name) {
                models.extend(compose(name, Vec::new(), Some(provider))?);
            }
        }
        Ok(Self {
            models,
            config,
            external: std::collections::BTreeSet::default(),
            runtime: std::collections::BTreeSet::default(),
        })
    }

    pub(super) fn models(&self) -> &[Model] {
        &self.models
    }

    /// The providers registered at run time, with their models and their `models.json`-shaped config: llama-swap, an
    /// external provider process, a discovered list. A refresh re-reads `models.json` into a fresh registry and puts
    /// these back, since the file alone cannot rebuild them.
    pub(super) fn runtime(&self) -> Vec<(String, Option<ProviderConfig>, Vec<Model>)> {
        self.runtime
            .iter()
            .map(|name| {
                let models: Vec<Model> = self.models.iter().filter(|m| &m.provider == name).cloned().collect();
                (name.clone(), self.config.providers.get(name).cloned(), models)
            })
            .collect()
    }

    /// True when `provider` was registered at run time (see [`Registry::runtime`]).
    pub(super) fn is_runtime(&self, provider: &str) -> bool {
        self.runtime.contains(provider)
    }

    /// Replaces `provider`'s models with `models`, with its config when one is given, and marks it a run-time
    /// provider. The same step every registration uses, so a refresh can replay one.
    pub(super) fn replace(&mut self, provider: &str, config: Option<&ProviderConfig>, models: Vec<Model>) {
        self.models.retain(|m| m.provider != provider);
        self.models.extend(models);
        if let Some(config) = config {
            self.config.providers.insert(provider.to_owned(), config.clone());
        }
        self.runtime.insert(provider.to_owned());
    }

    /// Replaces `provider`'s models with `models` and marks it external.
    pub(super) fn set_external(&mut self, provider: &str, models: Vec<Model>) {
        self.replace(provider, None, models);
        self.external.insert(provider.to_owned());
    }

    pub(super) fn is_external(&self, provider: &str) -> bool {
        self.external.contains(provider)
    }

    pub(super) fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.config.providers.get(name)
    }

    /// The `models.json` the registry was built from: a later source (models.dev) applies its overrides too.
    pub(super) fn config(&self) -> &ModelsConfig {
        &self.config
    }

    /// Merges the models.dev catalog into the registry's models (the cold start's cache path): what the remote lists is
    /// added, what it dropped is marked stale, and a `models.json` entry always wins.
    pub(super) fn apply_remote(&mut self, remote: &spidair_models::models_dev::Remote) {
        merge_remote(&mut self.models, remote, &self.config);
    }

    /// Registers `provider` with `config` (Pi's `registerProvider`): its models are replaced by the ones it composes.
    pub(super) fn set_provider(&mut self, provider: &str, config: ProviderConfig) -> Result<()> {
        let models = compose(provider, Vec::new(), Some(&config))?;
        self.replace(provider, None, models);
        self.config.providers.insert(provider.to_owned(), config);
        Ok(())
    }

    /// Replaces `provider`'s models with the discovered ones (Pi's `registerProvider` with `models`). Discovered
    /// providers send their key as a bearer token (Node registers them with `authHeader: true`).
    pub(super) fn set_discovered(&mut self, provider: &str, models: Vec<Model>) {
        self.replace(provider, None, models);
        self.config
            .providers
            .entry(provider.to_owned())
            .or_default()
            .auth_header
            .get_or_insert(true);
    }
}

/// Merges `remote` into `models` and then applies `models.json`'s `modelOverrides` to every row: the rows a source
/// added after the registry was built take the operator's fields exactly as the catalog's own rows do, so a remote
/// model the user customised is theirs (and is never marked stale — see `models_dev::user_defined`).
pub(super) fn merge_remote(
    models: &mut Vec<Model>,
    remote: &spidair_models::models_dev::Remote,
    config: &ModelsConfig,
) {
    let user_defined = spidair_models::models_dev::user_defined(config);
    spidair_models::models_dev::merge(models, remote, &user_defined);
    for model in models.iter_mut() {
        let Some(over) = config
            .providers
            .get(&model.provider)
            .and_then(|p| p.model_overrides.get(&model.id))
        else {
            continue;
        };
        if let Ok(applied) = apply_override(model.clone(), over) {
            *model = applied;
        }
    }
}

fn dedup(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Pi's `withRemoteCatalog`: a stored catalog newer than the built-in data replaces models by id and adds new ones.
fn overlay(models: &mut Vec<Model>, provider: &str, entry: &Value) {
    let Ok(entry) = StoreEntry::deserialize(entry) else {
        return;
    };
    if entry.last_modified.is_none_or(|t| t <= BUILTIN_GENERATED_AT_MS) {
        return;
    }
    for value in entry.models {
        let is_chat = value.get("type").is_none_or(|t| t == "chat");
        let Ok(mut model) = serde_json::from_value::<Model>(value) else {
            continue;
        };
        if !is_chat {
            continue;
        }
        provider.clone_into(&mut model.provider);
        match models.iter_mut().find(|m| m.provider == provider && m.id == model.id) {
            Some(slot) => *slot = model,
            None => models.push(model),
        }
    }
}

/// A provider's models with its `models.json` entry applied (Pi's `applyModelsJson` + `modelOverrides`).
fn compose(name: &str, mut models: Vec<Model>, config: Option<&ProviderConfig>) -> Result<Vec<Model>> {
    let Some(config) = config else {
        return Ok(models);
    };
    for model in &mut models {
        if let Some(url) = &config.base_url {
            model.base_url.clone_from(url);
        }
        model.compat = merge_opt(model.compat.take(), config.compat.as_ref());
    }
    for def in config.models.iter().flatten() {
        let defaults = models
            .iter()
            .find(|m| m.id == def.id)
            .or_else(|| {
                let api = def.api.as_ref().or(config.api.as_ref())?;
                models.iter().find(|m| &m.api == api)
            })
            .or_else(|| models.iter().find(|m| m.api == "openai-completions"))
            .or_else(|| models.first());
        let mut provider = config.clone();
        if let Some(d) = defaults {
            provider.api.get_or_insert_with(|| d.api.clone());
            provider.base_url.get_or_insert_with(|| d.base_url.clone());
        }
        let model = provider.resolve(name, def)?;
        match models.iter_mut().find(|m| m.id == def.id) {
            Some(slot) => *slot = model,
            None => models.push(model),
        }
    }
    models
        .into_iter()
        .map(|m| match config.model_overrides.get(&m.id) {
            Some(o) => apply_override(m.clone(), o).map_err(|e| {
                spidair_types::Error::Config(format!("{}: provider {name} model {}: {e}", crate::MODELS_JSON, m.id))
            }),
            None => Ok(m),
        })
        .collect()
}

/// Applies the fields Pi takes from an override: objects merge into the model's, other values replace.
fn apply_override(model: Model, over: &Value) -> Result<Model> {
    let mut value = serde_json::to_value(model)?;
    for field in OVERRIDE_FIELDS {
        if let Some(v) = over.get(field) {
            let slot = &mut value[field];
            *slot = merge_opt(Some(slot.take()), Some(v)).unwrap_or(Value::Null);
        }
    }
    Ok(serde_json::from_value(value)?)
}

/// `over` merged into `base`, recursively for objects.
fn merge_opt(base: Option<Value>, over: Option<&Value>) -> Option<Value> {
    match (base, over) {
        (Some(Value::Object(mut b)), Some(Value::Object(o))) => {
            for (k, v) in o {
                let merged = merge_opt(b.remove(k), Some(v));
                b.insert(k.clone(), merged.unwrap_or(Value::Null));
            }
            Some(Value::Object(b))
        }
        (base, None) => base,
        (_, Some(v)) => Some(v.clone()),
    }
}
