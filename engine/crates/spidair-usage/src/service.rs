//! The usage service: the one entry point for the bin (`/usage`, the footer, usage-wait) and the RPC `usage` command.
//! It reads the `auth.json` and the environment on each report, so a new login is seen without a restart.

use std::collections::BTreeMap;
use std::path::PathBuf;

use std::sync::Arc;

use crate::antigravity::AntigravityLogin;
use crate::auth::load_auth;
use crate::fetch::{Endpoints, Usage};
use crate::types::ProviderUsage;

/// Live usage of the connected providers, with the cache file as the fallback for a failed fetch. `Debug` leaves the
/// environment out: it holds the credentials.
#[derive(Clone)]
pub struct UsageService {
    auth_path: PathBuf,
    cache_path: Option<PathBuf>,
    /// `None`: the process environment, read on each report.
    env: Option<BTreeMap<String, String>>,
    usage: Usage,
}

impl std::fmt::Debug for UsageService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageService")
            .field("auth_path", &self.auth_path)
            .field("cache_path", &self.cache_path)
            .finish_non_exhaustive()
    }
}

impl UsageService {
    /// A service over `auth_path` (the `auth.json` of the agent dir) and the cache file `cache_path` (none: no cache).
    pub fn new(client: reqwest::Client, auth_path: impl Into<PathBuf>, cache_path: Option<PathBuf>) -> Self {
        Self::with_endpoints(client, auth_path, cache_path, Endpoints::default())
    }

    /// As [`UsageService::new`], with the API base URLs given (tests point them at a mock server).
    pub fn with_endpoints(
        client: reqwest::Client,
        auth_path: impl Into<PathBuf>,
        cache_path: Option<PathBuf>,
        endpoints: Endpoints,
    ) -> Self {
        Self {
            usage: Usage::with_endpoints(client, endpoints),
            auth_path: auth_path.into(),
            cache_path,
            env: None,
        }
    }

    /// Uses this environment instead of the process one (credential indirection and fallback variables).
    #[must_use]
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = Some(env);
        self
    }

    /// Reads the Google Antigravity quota with the credential of `login` (the host refreshes the stored login).
    #[must_use]
    pub fn with_antigravity_login(mut self, login: Arc<dyn AntigravityLogin>) -> Self {
        self.usage = self.usage.with_antigravity_login(login);
        self
    }

    /// The usage of every connected provider, in report order; unconnected providers are omitted. A failed live
    /// fetch serves the last good cached result of that provider, marked with `cached_at_ms` and the error.
    pub async fn report(&self) -> Vec<ProviderUsage> {
        let auth = load_auth(&self.auth_path);
        let env = match &self.env {
            Some(env) => env.clone(),
            None => std::env::vars().collect(),
        };
        self.usage.fetch_all(&auth, &env, self.cache_path.as_deref()).await
    }
}
