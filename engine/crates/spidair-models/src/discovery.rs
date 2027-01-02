//! Model discovery (Node's `extensions/model-discovery`): the catalog's providers with `"discovery": true` list their
//! models from their own `GET {baseUrl}/models`. Nothing is listed by hand; the gateway decides which models the key
//! may use.
//!
//! Call order (the caller does steps 2-3 once at startup, then 4-5 on demand):
//! 1. [`catalog_providers`] reads the catalog; [`Discovery::new`] takes the agent dir and those providers. No network.
//! 2. [`Discovery::start`] (async): per provider, a cache hit under `<agent>/cache/` answers at once and, with a stored
//!    key, a background task refreshes it. A cold start (no usable cache) awaits one fetch with a 5 s timeout; on
//!    failure the provider has no models (a refresh retries).
//! 3. [`Discovery::models`] per provider: the models to register.
//! 4. [`Discovery::mark_session_started`] when the session starts. Until then [`Discovery::refresh`] answers from the
//!    cache, so starting never waits on a gateway.
//! 5. [`Discovery::refresh`]: a fetch with a 15 s timeout, reused for 60 s after the last fetch.
//!
//! Keys are the `api_key` a provider has in `<agent>/auth.json`; they are never printed, and errors never contain
//! them. The background task updates the cache and [`Discovery::models`]; the caller sees that when it asks again.

mod catalog;
mod fetch;
mod wire;

use futures::future::join_all;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use spidair_types::{Error, Model, Result, Secret};

pub use catalog::{DiscoveryProvider, Scope, catalog_providers, parse_catalog};
use fetch::{fetch, read_cache, stored_key, write_cache};
use wire::{Found, to_models};

/// How long the cold start may wait for the gateway (Node: `LOAD_TIMEOUT_MS`).
const LOAD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a `refresh` may wait for the gateway (Node's `fetchModels` default).
const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);
/// A fetch this recent is reused by `refresh` once the session has started.
const FRESH_FOR: Duration = Duration::from_mins(1);

/// What is registered for one provider.
#[derive(Debug, Default)]
struct Entry {
    /// The models last registered.
    models: Vec<Found>,
    /// When the gateway last answered a refresh (Node's `last`); `None` for cache or cold-start models.
    last: Option<Instant>,
}

/// Discovered models of every catalog provider, with the cache and the refresh rules.
#[derive(Debug)]
pub struct Discovery {
    agent_dir: PathBuf,
    providers: Vec<DiscoveryProvider>,
    started: AtomicBool,
    entries: Mutex<BTreeMap<String, Entry>>,
}

impl Discovery {
    /// Discovery for `providers`, with the keys and the cache under `agent_dir`.
    pub fn new(agent_dir: impl Into<PathBuf>, providers: Vec<DiscoveryProvider>) -> Self {
        Self {
            agent_dir: agent_dir.into(),
            providers,
            started: AtomicBool::new(false),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// The discovery providers.
    pub fn providers(&self) -> &[DiscoveryProvider] {
        &self.providers
    }

    /// Records that the session has started: from now on [`Discovery::refresh`] fetches (subject to the 60 s reuse).
    pub fn mark_session_started(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    /// The startup flow (step 2 of the module doc). Returns when every provider has its cached models or its one
    /// cold-start fetch has ended, the providers being waited for together; background refreshes run on tokio tasks
    /// afterwards. One message per provider whose cold-start fetch failed (a provider with a cache keeps its models).
    pub async fn start(self: &Arc<Self>) -> Vec<String> {
        join_all(self.providers.iter().map(|p| self.start_provider(p)))
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// One provider's cold start: its cache, or a fetch whose failure is returned (so the start can say so).
    async fn start_provider(self: &Arc<Self>, p: &DiscoveryProvider) -> Option<String> {
        let key = stored_key(&self.agent_dir, &p.name);
        if let Some(cached) = read_cache(&self.agent_dir, &p.name, &p.base_url) {
            self.set_models(&p.name, cached);
            if let Some(key) = key {
                self.spawn_refresh(p.clone(), key);
            }
            return None;
        }
        match fetch(&p.base_url, key.as_ref(), LOAD_TIMEOUT).await {
            Ok(found) => {
                write_cache(&self.agent_dir, &p.name, &p.base_url, &found);
                self.set_models(&p.name, found);
                None
            }
            Err(e) => {
                self.set_models(&p.name, Vec::new());
                Some(format!("models of {}: {e}", p.name))
            }
        }
    }

    /// The models to register for `provider` (cached, fetched or refreshed), after scope and overrides. Empty for an
    /// unknown provider or before [`Discovery::start`].
    #[must_use]
    pub fn models(&self, provider: &str) -> Vec<Model> {
        let Some(p) = self.provider(provider) else {
            return Vec::new();
        };
        let found = self.lock().get(provider).map(|e| e.models.clone()).unwrap_or_default();
        to_models(p, found)
    }

    /// Fetches `provider`'s models now, or reuses them (step 5 of the module doc). Errors are returned, never
    /// panicked on; the key is never part of them.
    pub async fn refresh(&self, provider: &str) -> Result<Vec<Model>> {
        self.refresh_at(provider, Instant::now()).await
    }

    /// Fetches `provider`'s models now, whatever the cache or the 60 s reuse says: what the `/model` panel's ctrl+r
    /// runs. The answer is recorded (in memory and in the cache) and the models come back after scope and overrides.
    /// Errors are returned, never panicked on; the key is never part of them.
    pub async fn refresh_now(&self, provider: &str) -> Result<Vec<Model>> {
        let p = self
            .provider(provider)
            .ok_or_else(|| Error::Config(format!("{provider} is not a discovery provider")))?;
        let found = fetch(
            &p.base_url,
            stored_key(&self.agent_dir, provider).as_ref(),
            REFRESH_TIMEOUT,
        )
        .await?;
        self.record(p, found.clone(), Instant::now());
        Ok(to_models(p, found))
    }

    async fn refresh_at(&self, name: &str, now: Instant) -> Result<Vec<Model>> {
        let p = self
            .provider(name)
            .ok_or_else(|| Error::Config(format!("{name} is not a discovery provider")))?;
        let (cached, last) = self.cached_now(p);
        if let Some(cached) = cached {
            let reuse = !self.started.load(Ordering::SeqCst)
                || last.is_some_and(|at| now.saturating_duration_since(at) < FRESH_FOR);
            if reuse {
                return Ok(to_models(p, cached));
            }
        }
        let found = fetch(&p.base_url, stored_key(&self.agent_dir, name).as_ref(), REFRESH_TIMEOUT).await?;
        self.record(p, found.clone(), now);
        Ok(to_models(p, found))
    }

    /// The models a refresh would reuse: the last registered ones when the gateway answered, else the cache's.
    fn cached_now(&self, p: &DiscoveryProvider) -> (Option<Vec<Found>>, Option<Instant>) {
        match self.lock().get(&p.name) {
            Some(Entry { models, last: Some(at) }) => (Some(models.clone()), Some(*at)),
            _ => (read_cache(&self.agent_dir, &p.name, &p.base_url), None),
        }
    }

    /// A background fetch of `p` with `key`; a non-empty answer is stored when it arrives.
    fn spawn_refresh(self: &Arc<Self>, p: DiscoveryProvider, key: Secret) {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            if let Ok(found) = fetch(&p.base_url, Some(&key), LOAD_TIMEOUT).await
                && !found.is_empty()
            {
                me.record(&p, found, Instant::now());
            }
        });
    }

    /// Stores what a gateway answered, in memory and in the cache. An empty answer is stored too (Node registers it),
    /// but the cache keeps its previous list (empty lists are not cached).
    fn record(&self, p: &DiscoveryProvider, found: Vec<Found>, at: Instant) {
        write_cache(&self.agent_dir, &p.name, &p.base_url, &found);
        self.lock().insert(
            p.name.clone(),
            Entry {
                models: found,
                last: Some(at),
            },
        );
    }

    /// Registers `models` as the cold-start or cache models of `provider`.
    fn set_models(&self, provider: &str, models: Vec<Found>) {
        self.lock().entry(provider.to_owned()).or_default().models = models;
    }

    fn provider(&self, name: &str) -> Option<&DiscoveryProvider> {
        self.providers.iter().find(|p| p.name == name)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn a_refresh_is_reused_for_a_minute_then_fetched_again() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": [{ "id": "m" }] })))
            .expect(2)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let p = DiscoveryProvider {
            name: "omniroute".into(),
            base_url: format!("{}/v1", server.uri()),
            scope: Scope::All,
            keep: Vec::new(),
            overrides: BTreeMap::new(),
        };
        let d = Discovery::new(dir.path(), vec![p]);
        d.mark_session_started();
        let t0 = Instant::now();
        d.refresh_at("omniroute", t0).await.unwrap();
        d.refresh_at("omniroute", t0 + Duration::from_secs(59)).await.unwrap();
        d.refresh_at("omniroute", t0 + Duration::from_secs(61)).await.unwrap();
    }
}
