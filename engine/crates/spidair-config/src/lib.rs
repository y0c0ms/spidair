//! Model and credential resolution as Pi does it (the removed Node harness ran on Pi), read-only.
//!
//! Reads the agent dir (`$SPIDAIR_AGENT_DIR`, else `~/.config/spidair/agent`): `settings.json`
//! (default model, thinking level, enabled models), `models.json` (custom providers, overrides), `models-store.json`
//! (Pi's cached model catalog) and `auth.json` (stored keys and OAuth logins). Nothing is written and no token is
//! refreshed here: the host refreshes an expired OAuth login (`spidair`'s `oauth` module). Secrets only travel inside
//! [`Secret`](spidair_types::Secret), which never shows in `Debug` or errors.
//!
//! References: pi-coding-agent `config.js`, `core/{settings-manager,model-runtime,provider-composer,model-resolver,
//! auth-storage,resolve-config-value}.js`, pi-ai `auth/resolve.js`, `env-api-keys.js`, `providers/anthropic.js`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod auth;
mod compaction;
mod external;
pub mod models_json;
mod platform;
mod registry;
mod resolve;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_budget::Limits;
use spidair_hooks::{Group, HookCommand, HooksConfig};
use spidair_models::discovery::{Discovery, catalog_providers};
use spidair_models::llama_swap::{PROBE_TIMEOUT, SavedLlamaSwap, connection_test, load_saved, models_config};
use spidair_models::models_dev::{self, Origin, Remote};
use spidair_types::{Error, LONGEST_WAIT_HOURS, Model, Result, ThinkingLevel};

pub use auth::{Access, AuthSource};
pub use compaction::{
    CompactionSettings, PI_RESERVE_TOKENS, auto_threshold, headless_threshold, overflow_retry_allowed, parse_compaction,
};
pub use external::{EXTERNAL_API, ExternalProviderConfig, external_model, load_external_providers};
pub use resolve::enabled_ids;

/// The variable that points the models.dev catalog source elsewhere (a mirror, a test server), or turns it off:
/// unset is `https://models.dev/api.json`, `off` reads no remote catalog at all (the built-in one is used).
pub const MODELS_DEV_URL: &str = "SPIDAIR_MODELS_DEV_URL";

/// The file of the agent dir with the custom providers and the per-model user state (`modelOverrides`): the registry
/// reads it and the `/model` panel's Ctrl+D writes it ([`Config::models_json`]).
pub const MODELS_JSON: &str = "models.json";

/// The provider ids of the built-in model catalog.
pub fn builtin_providers() -> Vec<String> {
    registry::builtin_providers()
}

/// Thinking level when neither the model pattern nor the settings name one (Pi's `DEFAULT_THINKING_LEVEL`).
pub const DEFAULT_THINKING_LEVEL: ThinkingLevel = ThinkingLevel::Medium;

/// The env var that names the run's profile (`interactive`, `headless` or `auto`; unset means `interactive`). The launcher resolves it (with
/// `--profile`) and hands the resolved name to children in this variable.
pub const PROFILE_VAR: &str = "SPIDAIR_PROFILE";

/// Environment lookup: the process environment, or fixed values (tests, child runs). Empty values count as unset.
#[derive(Debug, Clone, Default)]
pub struct Env {
    fixed: Option<HashMap<String, String>>,
}

impl Env {
    /// The process environment.
    pub fn process() -> Self {
        Self { fixed: None }
    }

    /// Only these variables.
    pub fn fixed<K: Into<String>, V: Into<String>>(vars: impl IntoIterator<Item = (K, V)>) -> Self {
        let vars = vars.into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        Self { fixed: Some(vars) }
    }

    /// The value of `name`, `None` when unset or empty.
    pub fn get(&self, name: &str) -> Option<String> {
        let value = match &self.fixed {
            Some(vars) => vars.get(name).cloned(),
            None => std::env::var(name).ok(),
        };
        value.filter(|v| !v.is_empty())
    }

    /// The home directory (`HOME`, or `USERPROFILE` on Windows).
    pub fn home(&self) -> Result<PathBuf> {
        platform::home(self).ok_or_else(|| Error::Config("no home directory (HOME is not set)".into()))
    }

    /// `~` and `~/x` expanded to the home dir (Pi's `normalizePath`).
    fn expand(&self, path: &str) -> Result<PathBuf> {
        if path == "~" {
            return self.home();
        }
        match path
            .strip_prefix("~/")
            .or_else(|| path.strip_prefix(platform::TILDE_SEP))
        {
            Some(rest) => Ok(self.home()?.join(rest)),
            None => Ok(PathBuf::from(path)),
        }
    }
}

/// The agent dir Node spidair runs Pi with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDir(PathBuf);

impl AgentDir {
    /// The agent dir from the process environment (see [`AgentDir::locate_in`]).
    pub fn locate() -> Result<Self> {
        Self::locate_in(&Env::process())
    }

    /// `$SPIDAIR_AGENT_DIR` (the launcher's), else `$SPIDAIR_CODING_AGENT_DIR` (what the launcher hands Pi), else
    /// `~/.config/spidair/agent`. Like the launcher, `~/.pi/agent` (plain Pi's dir) is refused.
    pub fn locate_in(env: &Env) -> Result<Self> {
        let home = env.home()?;
        let dir = match env
            .get("SPIDAIR_AGENT_DIR")
            .or_else(|| env.get("SPIDAIR_CODING_AGENT_DIR"))
        {
            Some(raw) => std::path::absolute(env.expand(&raw)?)?,
            None => home.join(".config").join("spidair").join("agent"),
        };
        if dir == home.join(".pi").join("agent") {
            return Err(Error::Config("spidair must not use ~/.pi/agent".into()));
        }
        Ok(Self(dir))
    }

    /// An agent dir at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.0
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

/// The workspace brief's saved toggle (`workspaceBrief.enabled` in `settings.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceBriefSetting {
    /// Saved on/off; unset means the profile default (on for headless and subagent runs).
    pub enabled: Option<bool>,
}

/// Budgets from settings: `run` applies to each prompt, `session` to all prompts together. Both unlimited by default.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BudgetSettings {
    /// Limits of one run (one prompt, its tool calls and follow-up turns).
    pub run: Limits,
    /// Limits of the whole session (every prompt since start).
    pub session: Limits,
}

/// The settings that pick a model (global `settings.json`; unknown keys are ignored).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The workspace brief toggle.
    pub workspace_brief: WorkspaceBriefSetting,
    /// Saved provider of the default model.
    pub default_provider: Option<String>,
    /// Saved id of the default model.
    pub default_model: Option<String>,
    /// Saved thinking level (raw; [`Settings::thinking_level`] parses it).
    pub default_thinking_level: Option<String>,
    /// Model patterns for Ctrl+P cycling; the first usable one starts new sessions.
    pub enabled_models: Vec<String>,
    /// Session directory override.
    pub session_dir: Option<String>,
    /// The `retry` block, raw (Pi keeps other keys in it): see [`Settings::longest_wait`]. Null when absent.
    pub retry: Value,
    /// Auto-compaction (`compaction`); a missing or malformed block gives the defaults.
    #[serde(deserialize_with = "compaction::deserialize")]
    pub compaction: CompactionSettings,
    /// Shell hooks (Claude Code's `hooks` shape); none by default.
    pub hooks: HooksConfig,
    /// Start in plan mode: edits and writes are refused until a plan is approved. The `--plan` flag turns it on too.
    pub plan_mode: bool,
    /// Turn, token and cost budgets (`budget.run`, `budget.session`); the CLI flags override them per field.
    pub budget: BudgetSettings,
    /// The side panel's `panel` block, raw: `spidair_tui::panel::settings::PanelSettings::from_json` reads it (see
    /// `panel_host`). Null when absent.
    pub panel: Value,
    /// The `paste-file` block, raw: `spidair_tui::paste_file::PasteFileConfig::from_json` reads it. Null when absent.
    #[serde(rename = "paste-file")]
    pub paste_file: Value,
    /// The `voice` block, raw: the endpoints (`sttUrl`, `ttsUrl`) decide whether the prompt line shows the mic with voice
    /// off (`spidair/src/settings_voice.rs`, `configured`). Null when absent.
    pub voice: Value,
    /// The `/loop` block (`loop.mode`, `loop.conditionTimeoutMs`), raw: `spidair_loop::Settings::from_json` reads it.
    /// Null when absent.
    #[serde(rename = "loop", default)]
    pub loop_settings: Value,
    /// The `update` block (`update.baseUrl`, `update.token`), raw: `spidair_update::UpdateConfig::from_settings` reads
    /// it. Null when absent.
    #[serde(rename = "update", default)]
    pub update: Value,
}

impl Settings {
    /// Reads `settings.json`; a missing file gives the defaults.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Reads `settings.json` key by key when it does not read as a whole: a value of the wrong type costs that key only, and
    /// of `hooks` and `budget`, which hold the agent back, only the hook or the limit it is in. An unreadable `planMode` counts
    /// as on. The second value names each key that was not read as written, and why.
    ///
    /// # Errors
    /// The file cannot be read, or is not JSON.
    pub fn load_lenient(path: &Path) -> Result<(Self, Vec<BadSetting>)> {
        let error = match Self::load(path) {
            Ok(settings) => return Ok((settings, Vec::new())),
            Err(error @ Error::Json(_)) => error,
            Err(error) => return Err(error),
        };
        let text = std::fs::read_to_string(path)?;
        let Ok(Value::Object(keys)) = serde_json::from_str(text.trim_start_matches('\u{feff}')) else {
            return Err(error);
        };
        let mut good = serde_json::Map::new();
        let mut bad = Vec::new();
        for (key, value) in keys {
            let alone = json!({ key.as_str(): value });
            let Err(why) = Self::deserialize(&alone) else {
                good.insert(key, value);
                continue;
            };
            let kept = match key.as_str() {
                "hooks" => Some(readable_hooks(value)),
                "budget" => Some(readable_limits(value)),
                "planMode" => Some(Value::Bool(true)),
                _ => None,
            };
            good.extend(kept.map(|kept| (key.clone(), kept)));
            bad.push(BadSetting {
                key,
                why: why.to_string(),
            });
        }
        Ok((Self::deserialize(&Value::Object(good))?, bad))
    }

    /// The longest time a model request may wait for a usage window to reset, or for a refusal (403) to pass
    /// (`retry.waitForUsageReset`, on unless it is `false`; `retry.maxWaitHours`, 1 to [`LONGEST_WAIT_HOURS`], which is
    /// also the default and what a value out of range means). `None`: a request does not wait.
    pub fn longest_wait(&self) -> Option<Duration> {
        if self.retry["waitForUsageReset"] == false {
            return None;
        }
        let hours = self.retry["maxWaitHours"]
            .as_u64()
            .and_then(|h| u32::try_from(h).ok())
            .filter(|h| (1..=LONGEST_WAIT_HOURS).contains(h))
            .unwrap_or(LONGEST_WAIT_HOURS);
        Some(Duration::from_hours(hours.into()))
    }

    /// The saved thinking level, when valid.
    pub fn thinking_level(&self) -> Option<ThinkingLevel> {
        self.default_thinking_level.as_deref()?.parse().ok()
    }
}

/// A key of `settings.json` that was not read as it is written (see [`Settings::load_lenient`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadSetting {
    /// The top-level key.
    pub key: String,
    /// What is wrong with it.
    pub why: String,
}

/// The hooks of `hooks` that can be read: one that cannot takes no other with it.
fn readable_hooks(mut hooks: Value) -> Value {
    for groups in hooks.as_object_mut().into_iter().flat_map(serde_json::Map::values_mut) {
        let Some(list) = groups.as_array_mut() else {
            *groups = json!([]);
            continue;
        };
        for group in list.iter_mut() {
            if let Some(commands) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                commands.retain(|command| HookCommand::deserialize(command).is_ok());
            }
        }
        list.retain(|group| Group::deserialize(group).is_ok());
    }
    if hooks.is_object() { hooks } else { json!({}) }
}

/// The limits of `budget` that can be read.
fn readable_limits(mut budget: Value) -> Value {
    for limits in budget.as_object_mut().into_iter().flat_map(serde_json::Map::values_mut) {
        match limits.as_object_mut() {
            Some(limits) => limits.retain(|name, value| Limits::deserialize(json!({ name.as_str(): value })).is_ok()),
            None => *limits = json!({}),
        }
    }
    if budget.is_object() { budget } else { json!({}) }
}

/// How a failed model source is named in [`Config::refresh_models`]: `401` when the gateway answered a status,
/// `offline` when it did not answer at all, else the error's own text.
/// One discovery provider's answer after [`Discovery::refresh_now`], or the models `previous` has for it when the
/// fetch failed (and the error, appended to `errors`): one bad answer never empties a provider's list.
async fn refreshed_provider(
    discovery: &Discovery,
    provider: &str,
    previous: &[Model],
    errors: &mut Vec<String>,
) -> Vec<Model> {
    match discovery.refresh_now(provider).await {
        Ok(models) => models,
        Err(e) => {
            errors.push(format!("{provider}: {}", source_error(&e)));
            previous.iter().filter(|m| m.provider == provider).cloned().collect()
        }
    }
}

fn source_error(error: &Error) -> String {
    match error {
        Error::Provider { status: Some(code), .. } => code.to_string(),
        Error::Provider { .. } => "offline".to_owned(),
        other => other.to_string(),
    }
}

/// A model ready to call: its descriptor, credentials and thinking level.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedModel {
    /// The model.
    pub model: Model,
    /// Credentials; `None` for a keyless provider (Pi then sends no key).
    pub auth: Option<AuthSource>,
    /// Send the key as `Authorization: Bearer` (models.json `authHeader`).
    pub auth_header: bool,
    /// Thinking level: the pattern's `:level`, else the settings', else [`DEFAULT_THINKING_LEVEL`]; `off` for
    /// models that cannot reason.
    pub thinking: ThinkingLevel,
}

/// Everything read from the agent dir.
#[derive(Debug)]
pub struct Config {
    dir: AgentDir,
    env: Env,
    settings: Settings,
    /// The keys of `settings.json` that were not read as written.
    bad_settings: Vec<BadSetting>,
    registry: registry::Registry,
    /// The external providers that listed their models after the start, by name (see [`Config::external_answered`]).
    late: std::sync::RwLock<std::collections::BTreeMap<String, Vec<Model>>>,
    /// `auth.json`; re-read by [`Config::reload_auth`] after a `/login`.
    auth: std::sync::RwLock<auth::AuthFile>,
    /// The resolved profile of the launch (see [`Config::set_profile`]).
    profile: Option<String>,
    /// The discovery started at load, kept so [`Config::refresh_models`] can fetch every provider again. `None` when
    /// the catalog named no provider (`SPIDAIR_MODEL_PROFILES` unset).
    discovery: std::sync::RwLock<Option<Arc<Discovery>>>,
    /// The models.dev catalog last merged into the models (the cache at load, a fetch on Ctrl+R); `None` until one is
    /// read. Kept so a fetch that fails can still mark with the list it had, and so [`Config::model_sources`] can say
    /// what answered.
    models_dev: std::sync::RwLock<Option<Remote>>,
    /// Where [`Config::models_dev`] came from.
    models_dev_origin: std::sync::RwLock<Origin>,
}

impl Config {
    /// Re-reads `auth.json` (a login or logout changed it): later provider builds and the model list use it.
    pub fn reload_auth(&self) -> Result<()> {
        let fresh = auth::AuthFile::load(&self.dir.file("auth.json"))?;
        *self.auth.write().unwrap_or_else(std::sync::PoisonError::into_inner) = fresh;
        Ok(())
    }

    fn auth_file(&self) -> std::sync::RwLockReadGuard<'_, auth::AuthFile> {
        self.auth.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reads the agent dir's files (missing files are empty).
    pub fn load(dir: AgentDir, env: Env) -> Result<Self> {
        // A settings.json that is not valid JSON (a power cut while it was written) must not stop the engine from starting:
        // the defaults are used, the file is left as it is, and the reason is a startup notice (shown on the screen, and
        // logged). A file that cannot be read at all still fails the load.
        let (settings, bad_settings) = match Settings::load_lenient(&dir.file("settings.json")) {
            Ok(read) => read,
            Err(e @ Error::Json(_)) => {
                spidair_types::startup_notice(&format!(
                    "ignoring settings.json, using defaults ({e}); the file is left as it is"
                ));
                (Settings::default(), Vec::new())
            }
            Err(e) => return Err(e),
        };
        for BadSetting { key, why } in &bad_settings {
            // The effect first: a narrow screen cuts the end.
            let effect = match key.as_str() {
                "planMode" => "plan mode is on, `planMode` cannot be read".to_owned(),
                "hooks" | "budget" => format!("a part of `{key}` is left out"),
                _ => format!("`{key}` is left out"),
            };
            spidair_types::startup_notice(&format!("settings.json: {effect}: {why}"));
        }
        let registry = registry::Registry::load(&dir.file(MODELS_JSON), &dir.file("models-store.json"))?;
        let auth = auth::AuthFile::load(&dir.file("auth.json"))?;
        Ok(Self {
            dir,
            env,
            settings,
            bad_settings,
            registry,
            late: std::sync::RwLock::default(),
            auth: std::sync::RwLock::new(auth),
            profile: None,
            discovery: std::sync::RwLock::new(None),
            models_dev: std::sync::RwLock::new(None),
            models_dev_origin: std::sync::RwLock::new(Origin::None),
        })
    }

    /// The agent dir.
    pub fn dir(&self) -> &AgentDir {
        &self.dir
    }

    /// The settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The first setting that holds the agent back (`hooks`, `budget`) and could not be read whole: a run that nobody watches
    /// does not start without it.
    pub fn unreadable_limit(&self) -> Option<&BadSetting> {
        self.bad_settings
            .iter()
            .find(|bad| matches!(bad.key.as_str(), "hooks" | "budget"))
    }

    /// The run's resolved profile: `interactive` or `headless` for a launched run. `None` until [`Config::set_profile`]
    /// is called (a config that is not a launch).
    pub fn profile(&self) -> Option<String> {
        self.profile.clone()
    }

    /// Sets the resolved profile of this launch (the launcher resolves `--profile` and `SPIDAIR_PROFILE` once).
    pub fn set_profile(&mut self, profile: Option<String>) {
        self.profile = profile;
    }

    /// All known models, built-in first.
    pub fn models(&self) -> &[Model] {
        self.registry.models()
    }

    /// The models.dev URL this run reads, trimmed, or `None` when the source is off (`SPIDAIR_MODELS_DEV_URL=off`).
    /// A value that is not an http(s) URL is still returned: the fetch names it (`models.dev: bad url`) instead of the
    /// source looking silently off, which is what a typo in the setting looks like otherwise.
    pub fn models_dev_url(&self) -> Option<String> {
        match self.env.get(MODELS_DEV_URL).as_deref().map(str::trim) {
            Some(url) if url.is_empty() || url.eq_ignore_ascii_case("off") => None,
            Some(url) => Some(url.to_owned()),
            None => Some(models_dev::URL.to_owned()),
        }
    }

    /// The models.dev catalog, from the cache a previous run wrote: what a cold start does, so starting never waits on
    /// the network. No cache (or the source off) leaves the built-in catalog as it is, and
    /// [`Config::wants_models_dev_fetch`] then sends the start to fetch it once by itself.
    pub fn load_models_dev_cache(&mut self) {
        let Some(url) = self.models_dev_url() else {
            return;
        };
        let Some(remote) = models_dev::read_cache(self.dir.path(), &url) else {
            return;
        };
        self.registry.apply_remote(&remote);
        *self
            .models_dev
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(remote);
        *self
            .models_dev_origin
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Origin::Cache;
    }

    /// Whether this start should fetch models.dev itself, once, in the background (see [`Config::refresh_models`]).
    ///
    /// True when the source is on and there is nothing usable cached: no cache at all, one that does not parse, or one
    /// that holds no model ([`Remote::is_empty`]) — a fresh agent dir fills its catalogue without the operator pressing
    /// Ctrl+R. Also true when the catalogue this start built offers no model at all (no cache, no network, a catalog
    /// that did not read): one attempt, then the `catalog only` state. A cache that parses and lists models is used as
    /// it is: no network at start and no TTL, so a start never spends a fetch it was not short of. The caller makes the
    /// attempt once per session, which is what keeps a dead endpoint from being retried in a loop.
    #[must_use]
    pub fn wants_models_dev_fetch(&self) -> bool {
        let Some(url) = self.models_dev_url() else {
            return false;
        };
        let cached = models_dev::read_cache(self.dir.path(), &url);
        cached.as_ref().is_none_or(Remote::is_empty) || self.available().is_empty()
    }

    /// The lines the `/model` panel shows under its list for the models.dev source, measured on `models` (the merged
    /// catalog): which source answered, how many models it has and how many rows it keeps although the remote dropped
    /// them. Empty when the source is off.
    pub fn model_sources(&self, models: &[Model]) -> Vec<String> {
        if self.models_dev_url().is_none() {
            return Vec::new();
        }
        let remote = self
            .models_dev
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let origin = *self
            .models_dev_origin
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        models_dev::source_lines(remote.as_ref(), origin, models_dev::now_ms(), models)
    }

    /// Registers the models the catalog's discovery providers list from their `/models` endpoints (see
    /// `spidair_models::discovery`), and the models.dev catalog from the cache. The discovery catalog is the file
    /// `SPIDAIR_MODEL_PROFILES` names; unset gives none.
    pub async fn discover_models(&mut self) {
        self.load_models_dev_cache();
        let Some(catalog) = self.env.get("SPIDAIR_MODEL_PROFILES") else {
            return;
        };
        let discovery = Arc::new(Discovery::new(self.dir.path(), catalog_providers(Path::new(&catalog))));
        for error in discovery.start().await {
            spidair_types::startup_notice(&error);
        }
        for p in discovery.providers() {
            self.set_discovered(&p.name, discovery.models(&p.name));
        }
        *self
            .discovery
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(discovery);
    }

    /// Re-runs the sources of [`Config::models`]: `models.json` and the stored catalog are read again, every
    /// discovery provider's `/models` is fetched again ([`Discovery::refresh_now`], no cache, no 60 s reuse), and the
    /// models.dev catalog is fetched ([`models_dev::fetch`], a 15 s timeout). This is both what Ctrl+R runs and what a
    /// start runs by itself when [`Config::wants_models_dev_fetch`] says so. The providers this session registered at
    /// run time (llama-swap, an external provider process, the discovered ones) are kept: the file alone cannot rebuild
    /// them.
    ///
    /// `previous` is the catalogue the caller shows now: a source that failed keeps its models from there, so a
    /// refresh never empties a provider over a bad answer (the error says what failed: `openai: 401`, `models.dev:
    /// offline`, `models.json: ...`). Returns the models with credentials, then one error per source that failed.
    ///
    /// The running session's own model is not touched (it resolved when the session started); this is the list the
    /// `/model` panel and the `models` RPC command show.
    pub async fn refresh_models(&self, previous: &[Model]) -> (Vec<Model>, Vec<String>) {
        let mut errors = Vec::new();
        let (mut models, models_config) =
            match registry::Registry::load(&self.models_json(), &self.dir.file("models-store.json")) {
                Ok(fresh) => {
                    // The file's models first, then what this session registered at run time (the file has none of it).
                    let mut models: Vec<Model> = fresh
                        .models()
                        .iter()
                        .filter(|m| !self.registry.is_runtime(&m.provider))
                        .cloned()
                        .collect();
                    self.add_runtime(&mut models);
                    (models, fresh.config().clone())
                }
                Err(e) => {
                    errors.push(format!("models.json: {e}"));
                    (previous.to_vec(), spidair_types::ModelsConfig::default())
                }
            };
        let discovery = self
            .discovery
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(discovery) = discovery {
            for p in discovery.providers() {
                let answer = refreshed_provider(&discovery, &p.name, previous, &mut errors).await;
                models.retain(|m| m.provider != p.name);
                models.extend(answer);
            }
        }
        self.refresh_models_dev(&mut models, &models_config, &mut errors).await;
        models.retain(|m| self.has_auth(&m.provider));
        (models, errors)
    }

    /// Re-reads the files a session starts from — `models.json` and the stored catalog, with the models.dev catalog
    /// this session already has merged in (`None` before one is read), no network and no discovery — and returns the
    /// models with credentials, as [`Config::load`] plus [`Config::discover_models`] built them. The providers this
    /// session registered at run time are kept: the file has none of them.
    ///
    /// This is the rebuild after something wrote [`Config::models_json`] (the `/model` panel's Ctrl+D), so the list
    /// the host serves next is the file's, not the one the config was loaded with. A file that does not parse is an
    /// error and the caller keeps the list it shows.
    pub fn reread_models(&self) -> Result<Vec<Model>> {
        let fresh = registry::Registry::load(&self.models_json(), &self.dir.file("models-store.json"))?;
        let mut models: Vec<Model> = fresh
            .models()
            .iter()
            .filter(|m| !self.registry.is_runtime(&m.provider))
            .cloned()
            .collect();
        self.add_runtime(&mut models);
        let remote = self
            .models_dev
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(remote) = remote {
            registry::merge_remote(&mut models, &remote, fresh.config());
        }
        models.retain(|m| self.has_auth(&m.provider));
        Ok(models)
    }

    /// The `models.json` the registry reads ([`Config::models`]) and the one a write of the per-model user state has
    /// to reach: `providers.<provider>.modelOverrides.<id>` is only read from this file.
    pub fn models_json(&self) -> PathBuf {
        self.dir.file(MODELS_JSON)
    }

    /// Fetches models.dev and merges it into `models` (Ctrl+R), recording the cache and the source line's origin. A
    /// fetch that fails is one error line (`models.dev: offline|503|parse`) and the last catalog the engine had is
    /// merged instead, so the stale marks do not vanish just because the network did.
    async fn refresh_models_dev(
        &self,
        models: &mut Vec<Model>,
        models_config: &spidair_types::ModelsConfig,
        errors: &mut Vec<String>,
    ) {
        let Some(url) = self.models_dev_url() else {
            return;
        };
        let fetched = models_dev::fetch(&url, models_dev::TIMEOUT).await;
        if let Err(e) = &fetched {
            errors.push(format!("models.dev: {e}"));
        }
        let known = match fetched {
            Ok(remote) => {
                models_dev::write_cache(self.dir.path(), &remote);
                *self
                    .models_dev
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(remote.clone());
                *self
                    .models_dev_origin
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Origin::Fetched;
                Some(remote)
            }
            Err(_) => self
                .models_dev
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
                .or_else(|| models_dev::read_cache(self.dir.path(), &url)),
        };
        if let Some(remote) = known {
            registry::merge_remote(models, &remote, models_config);
        }
    }

    /// Registers the saved llama-swap entry of the spidair config file `config_file` (see `spidair_models::llama_swap`).
    /// No entry registers nothing; a broken file is an error and registers nothing.
    pub fn register_llama_swap(&mut self, config_file: &Path) -> Result<()> {
        let Some(saved) = load_saved(config_file)? else {
            return Ok(());
        };
        let Some(models) = models_config(&saved) else {
            return Ok(());
        };
        for (name, provider) in models.providers {
            self.registry.set_provider(&name, provider)?;
        }
        Ok(())
    }

    /// Replaces the llama-swap provider's models with the ones its own `GET /v1/models` lists now, so a model the
    /// server gained (or dropped) appears in `/model` without editing a catalog file. A server that does not answer
    /// (or answers with nothing) keeps the list the setup saved; no saved entry registers nothing. Returns the model
    /// ids in use.
    pub async fn refresh_llama_swap(&mut self, config_file: &Path) -> Result<Vec<String>> {
        let Some(saved) = load_saved(config_file)? else {
            return Ok(Vec::new());
        };
        let fresh = connection_test(&saved.base_url, PROBE_TIMEOUT)
            .await
            .ok()
            .filter(|models| !models.is_empty());
        let refreshed = SavedLlamaSwap {
            base_url: saved.base_url.clone(),
            models: fresh.unwrap_or_else(|| saved.models.clone()),
        };
        if let Some(models) = models_config(&refreshed) {
            for (name, provider) in models.providers {
                self.registry.set_provider(&name, provider)?;
            }
        }
        Ok(refreshed.models)
    }

    /// Replaces the models of `provider` with the discovered ones (Pi's `registerProvider` with `models`).
    pub fn set_discovered(&mut self, provider: &str, models: Vec<Model>) {
        self.registry.set_discovered(provider, models);
    }

    /// Replaces the models of `provider` with `models` and marks it external: a provider process that keeps its own
    /// credentials, so it counts as usable without any here.
    pub fn register_external(&mut self, provider: &str, models: Vec<Model>) {
        self.registry.set_external(provider, models);
    }

    /// [`Config::register_external`] for a provider that listed its models after the start, when this config is shared
    /// already. The next read of the models has them ([`Config::reread_models`], [`Config::refresh_models`]).
    pub fn external_answered(&self, provider: &str, models: Vec<Model>) {
        let mut late = self.late.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        late.insert(provider.to_owned(), models);
    }

    /// Adds the models of the providers registered at run time, which no file has.
    fn add_runtime(&self, models: &mut Vec<Model>) {
        let late = self.late.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        let early = self.registry.runtime().into_iter();
        // A provider that answered again is listed as it answered last.
        models.extend(
            early
                .filter(|(name, ..)| !late.contains_key(name))
                .flat_map(|(.., kept)| kept),
        );
        models.extend(late.values().flatten().cloned());
    }

    /// True when `provider` was registered with [`Config::register_external`] or [`Config::external_answered`].
    pub fn is_external(&self, provider: &str) -> bool {
        self.registry.is_external(provider)
            || self
                .late
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(provider)
    }

    /// True when `provider` has credentials configured (checked without running `!command`s).
    pub fn has_auth(&self, provider: &str) -> bool {
        self.is_external(provider)
            || auth::configured(provider, &self.auth_file(), self.registry.provider(provider), &self.env)
    }

    /// How `provider` is reached at `now_ms` (Unix milliseconds); `None` without credentials.
    pub fn access(&self, provider: &str, now_ms: i64) -> Option<Access> {
        if self.is_external(provider) {
            return Some(Access::Open);
        }
        self.has_auth(provider)
            .then(|| auth::access(provider, &self.auth_file(), now_ms))
    }

    /// Models whose provider has credentials.
    pub fn available(&self) -> Vec<&Model> {
        self.models().iter().filter(|m| self.has_auth(&m.provider)).collect()
    }

    /// The model for `pattern` (`provider/id`, `id`, a fuzzy part of an id or name, each with an optional
    /// `:thinking`), or with `None` the one Node spidair starts a new session with.
    pub fn resolve(&self, pattern: Option<&str>) -> Result<ResolvedModel> {
        let (model, thinking) = match pattern {
            Some(p) => resolve::by_pattern(p, self.models(), &|p| self.has_auth(p))?,
            None => resolve::initial(&self.settings, &self.available())?,
        };
        let provider = self.registry.provider(&model.provider);
        let auth = self.auth_for(&model.provider)?;
        let thinking = if model.reasoning {
            thinking
                .or_else(|| self.settings.thinking_level())
                .unwrap_or(DEFAULT_THINKING_LEVEL)
        } else {
            ThinkingLevel::Off
        };
        Ok(ResolvedModel {
            auth_header: provider.and_then(|p| p.auth_header).unwrap_or(false),
            model: model.clone(),
            auth,
            thinking,
        })
    }

    /// What an interactive start stands on when no model has credentials: the model a start with all of them would pick,
    /// without a key, until the first `/login`. `None` when a model has credentials ([`Config::resolve`] picks then) or none
    /// is known.
    pub fn unconnected(&self) -> Option<ResolvedModel> {
        if !self.available().is_empty() {
            return None;
        }
        let known: Vec<&Model> = self.models().iter().collect();
        let model = resolve::first_choice(&known)?;
        Some(ResolvedModel {
            model: model.clone(),
            auth: None,
            auth_header: false,
            thinking: if model.reasoning {
                self.settings.thinking_level().unwrap_or(DEFAULT_THINKING_LEVEL)
            } else {
                ThinkingLevel::Off
            },
        })
    }

    /// The credentials of `provider` (`None` for a keyless provider), resolved as [`Config::resolve`] does.
    pub fn auth_for(&self, provider: &str) -> Result<Option<AuthSource>> {
        if self.is_external(provider) {
            return Ok(None);
        }
        auth::resolve(provider, &self.auth_file(), self.registry.provider(provider), &self.env)
    }

    /// Where sessions of `cwd` live: `$SPIDAIR_CODING_AGENT_SESSION_DIR`, else the settings' `sessionDir`, else
    /// `<agent dir>/sessions/--<cwd with / as ->--` (Pi's layout).
    pub fn sessions_dir(&self, cwd: &Path) -> Result<PathBuf> {
        if let Some(dir) = self
            .env
            .get("SPIDAIR_CODING_AGENT_SESSION_DIR")
            .or_else(|| self.settings.session_dir.clone())
        {
            return self.env.expand(&dir);
        }
        let cwd = std::path::absolute(cwd)?;
        let text = cwd.to_string_lossy();
        let safe: String = text
            .trim_start_matches(['/', '\\'])
            .chars()
            .map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c })
            .collect();
        Ok(self.dir.file("sessions").join(format!("--{safe}--")))
    }
}
