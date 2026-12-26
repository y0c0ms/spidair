//! The fetchers and the merge with the cache: live results first; a failed live fetch serves the last good result
//! from the cache, marked with `cached_at_ms` and the error (Node's `fetchAllConnectedUsage`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::future::join_all;
use reqwest::RequestBuilder;
use reqwest::header::HeaderMap;
use serde_json::Value;
use spidair_types::Secret;

use crate::antigravity::{self, AntigravityLogin};
use crate::auth::{AuthStore, Connected, connected};
use crate::cache::{read_cache, write_cache};
use crate::time::epoch_ms;
use crate::types::{Cache, CacheEntry, ProviderId, ProviderUsage, Status, UsageWindow};
use crate::{anthropic, opencode};

/// Per request timeout (Node: 6 s).
const TIMEOUT: Duration = Duration::from_secs(6);

/// The API base URLs (without a trailing slash). Tests point them at a local mock server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// Base of `api.anthropic.com`.
    pub anthropic: String,
    /// Base of `opencode.ai`.
    pub opencode: String,
    /// Base of the Antigravity Cloud Code Assist API (`daily-cloudcode-pa.googleapis.com`).
    pub antigravity: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            anthropic: "https://api.anthropic.com".to_owned(),
            opencode: "https://opencode.ai".to_owned(),
            antigravity: antigravity::DAILY.to_owned(),
        }
    }
}

/// The usage fetchers over one HTTP client.
#[derive(Debug, Clone)]
pub struct Usage {
    client: reqwest::Client,
    endpoints: Endpoints,
    /// The Antigravity login the quota read is sent with; without one, that provider's fetch fails.
    antigravity: Option<Arc<dyn AntigravityLogin>>,
}

/// A successful HTTP reply: the headers (rate-limit windows) and the body.
pub(crate) struct Reply {
    pub(crate) headers: HeaderMap,
    pub(crate) body: String,
}

/// A failed HTTP call: the summary text, and the status when the server answered (none for a transport failure).
pub(crate) struct Failed {
    pub(crate) status: Option<u16>,
    pub(crate) text: String,
}

/// The windows and text a fetcher read from one provider.
pub(crate) struct Fetched {
    pub(crate) windows: Vec<UsageWindow>,
    pub(crate) balance: Option<String>,
    pub(crate) note: Option<String>,
}

impl Usage {
    /// Fetchers on `client` with the real API URLs.
    pub fn new(client: reqwest::Client) -> Self {
        Self::with_endpoints(client, Endpoints::default())
    }

    /// Fetchers on `client` with the given base URLs.
    pub fn with_endpoints(client: reqwest::Client, endpoints: Endpoints) -> Self {
        Self {
            client,
            endpoints,
            antigravity: None,
        }
    }

    /// Reads Antigravity quotas with the credential of `login`.
    #[must_use]
    pub fn with_antigravity_login(mut self, login: Arc<dyn AntigravityLogin>) -> Self {
        self.antigravity = Some(login);
        self
    }

    /// The live usage of one connected provider, by id. `None` when that provider is not connected (or the id is
    /// unknown). A failed fetch is returned as a `status: error` result.
    pub async fn fetch_provider(
        &self,
        id: &str,
        auth: &AuthStore,
        env: &BTreeMap<String, String>,
    ) -> Option<ProviderUsage> {
        let provider = connected(auth, env).into_iter().find(|c| c.id.as_str() == id)?;
        Some(self.fetch_connected(&provider).await)
    }

    /// The live usage of one connected provider, never cached.
    async fn fetch_connected(&self, provider: &Connected) -> ProviderUsage {
        let result = match provider.id {
            ProviderId::Anthropic => anthropic::oauth(&self.client, &self.endpoints.anthropic, provider).await,
            ProviderId::AnthropicApi => anthropic::api(&self.client, &self.endpoints.anthropic, provider).await,
            ProviderId::OpencodeGo => opencode::fetch(&self.client, &self.endpoints.opencode, provider).await,
            ProviderId::GoogleAntigravity => match &self.antigravity {
                Some(login) => antigravity::fetch(&self.client, &self.endpoints.antigravity, login.as_ref()).await,
                None => Err("no Google sign-in to read the quota with".to_owned()),
            },
        };
        match result {
            Ok(read) => ProviderUsage::ok(provider.id, read.windows, read.balance, read.note),
            Err(error) => ProviderUsage::failed(provider.id, error),
        }
    }

    /// The usage of every connected provider, fetched in parallel.
    ///
    /// A failed live fetch serves the cached result of an earlier success (with `cached_at_ms` and the error). The
    /// cache file is rewritten only when a live fetch succeeded; write errors are ignored.
    pub async fn fetch_all(
        &self,
        auth: &AuthStore,
        env: &BTreeMap<String, String>,
        cache_path: Option<&Path>,
    ) -> Vec<ProviderUsage> {
        let providers = connected(auth, env);
        let mut cache = cache_path.map(read_cache).unwrap_or_default();
        let fresh = join_all(providers.iter().map(|p| self.fetch_connected(p))).await;
        let now = u64::try_from(epoch_ms(SystemTime::now())).unwrap_or(0);
        let mut changed = false;
        let mut merged = Vec::with_capacity(fresh.len());
        for res in fresh {
            if res.status == Status::Ok {
                cache.insert(
                    res.id.clone(),
                    CacheEntry {
                        fetched_at: now,
                        result: res.clone(),
                    },
                );
                changed = true;
                merged.push(res);
            } else {
                merged.push(serve_cached(&cache, res));
            }
        }
        if let (true, Some(path)) = (changed, cache_path) {
            write_cache(path, &cache);
        }
        merged
    }
}

/// A failed live result, replaced by the cached good result of the same provider when there is one.
fn serve_cached(cache: &Cache, res: ProviderUsage) -> ProviderUsage {
    match cache.get(&res.id) {
        Some(prev) if prev.result.status == Status::Ok => ProviderUsage {
            cached_at_ms: Some(prev.fetched_at),
            error: res.error,
            ..prev.result.clone()
        },
        _ => res,
    }
}

/// A GET with the given headers. Non-2xx answers become their summary text; transport errors name no URL.
pub(crate) async fn get(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
    secret: &Secret,
) -> Result<Reply, String> {
    send(client.get(url), url, headers, secret).await.map_err(|f| f.text)
}

/// A POST of `body` as JSON text, with the given headers; failures as [`get`] gives them, with the status.
pub(crate) async fn post_json(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
    secret: &Secret,
) -> Result<Reply, Failed> {
    send(client.post(url).body(body.to_string()), url, headers, secret).await
}

async fn send(request: RequestBuilder, url: &str, headers: &[(&str, &str)], secret: &Secret) -> Result<Reply, Failed> {
    let mut req = request.timeout(TIMEOUT);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let transport = |e: &reqwest::Error| Failed {
        status: None,
        text: transport_error(e),
    };
    let res = req.send().await.map_err(|e| transport(&e))?;
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.text().await.map_err(|e| transport(&e))?;
    // Debugging aid: with SPIDAIR_USAGE_DUMP=<file>, every usage reply is appended to it verbatim (no credential is in
    // the body; the URL and headers never are). A wrong number in the footer is then a fact to read, not a guess.
    if let Some(path) = std::env::var_os("SPIDAIR_USAGE_DUMP") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "--- {url} {}\n{body}", status.as_u16());
        }
    }
    if status.is_success() {
        Ok(Reply { headers, body })
    } else {
        Err(Failed {
            status: Some(status.as_u16()),
            text: summarize_http_error(status.as_u16(), &body, secret),
        })
    }
}

/// The text for a transport failure. It never carries the URL (its query could hold a token) or a header value.
fn transport_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "request timed out".to_owned()
    } else if e.is_builder() {
        "invalid request".to_owned()
    } else {
        "request failed".to_owned()
    }
}

/// A short text for an HTTP error (Node's `summarizeHttpError`). The credential never appears in it.
pub(crate) fn summarize_http_error(status: u16, body: &str, secret: &Secret) -> String {
    let lower = body.to_ascii_lowercase();
    let is_html = lower.contains("<!doctype html") || lower.contains("<html");
    let summary = if status == 403 && (is_html || ["corpprx", "proxy", "blocked"].iter().any(|w| lower.contains(w))) {
        "HTTP 403 (blocked by proxy/firewall)".to_owned()
    } else if status == 401 || status == 403 {
        format!("HTTP {status} (unauthorized / expired token)")
    } else if is_html {
        format!("HTTP {status}")
    } else {
        let clean: String = body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(100)
            .collect();
        if clean.is_empty() {
            format!("HTTP {status}")
        } else {
            format!("HTTP {status}: {clean}")
        }
    };
    if !secret.0.is_empty() && summary.contains(&secret.0) {
        return summary.replace(&secret.0, "***");
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_credential_leaves_the_error_summary_unchanged() {
        // Not reachable from the public API (connected() drops empty credentials); pinned on the function itself.
        assert_eq!(
            summarize_http_error(500, "boom", &Secret(String::new())),
            "HTTP 500: boom"
        );
    }
}
