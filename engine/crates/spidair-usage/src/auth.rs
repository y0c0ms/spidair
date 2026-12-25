//! Which providers are connected: `auth.json` entries, with Pi's env-var indirection, and the fallback env vars.
//! An entry without a usable credential means the provider is not connected.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use spidair_types::Secret;

use crate::types::ProviderId;
use crate::util::truthy;

const ADMIN_KEY_ENV: &str = "ANTHROPIC_ADMIN_KEY";

/// One stored credential of `auth.json`. Only the fields usage needs, kept as JSON values: Node reads them by
/// truthiness and type, so a non-string field is skipped rather than failing the entry. `Debug` never shows values.
#[derive(Clone, Default, Deserialize)]
struct AuthEntry {
    key: Option<Value>,
    access: Option<Value>,
}

impl std::fmt::Debug for AuthEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthEntry(***)")
    }
}

/// The stored credentials of `auth.json`, by provider id.
#[derive(Debug, Clone, Default)]
pub struct AuthStore(BTreeMap<String, AuthEntry>);

/// A connected provider with its resolved credential.
#[derive(Debug, Clone)]
pub struct Connected {
    /// Which provider.
    pub id: ProviderId,
    /// The API key or OAuth access token to send.
    pub credential: Secret,
    /// The Anthropic admin key from `ANTHROPIC_ADMIN_KEY`, set for `anthropic-api` only.
    pub admin_key: Option<Secret>,
}

/// Reads the `auth.json` at `path`. A missing or broken file gives an empty store; values are never logged.
pub fn load_auth(path: &Path) -> AuthStore {
    let Ok(text) = std::fs::read_to_string(path) else {
        return AuthStore::default();
    };
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) else {
        return AuthStore::default();
    };
    AuthStore(
        raw.into_iter()
            .filter_map(|(id, v)| Some((id, serde_json::from_value(v).ok()?)))
            .collect(),
    )
}

/// Pi's env-var name: `^[A-Z][A-Z0-9_]{2,}$`.
fn is_env_name(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_uppercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

fn env_value(env: &BTreeMap<String, String>, name: &str) -> Option<String> {
    env.get(name)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// The credential of an auth entry, as Node takes it: `access` when truthy, else `key`. Only a string counts (a
/// value of another type falls back to the env var). A string that names an env var is looked up there, and an unset
/// variable means no credential. Without an entry value, the fallback env var is used.
fn resolve(entry: Option<&AuthEntry>, env: &BTreeMap<String, String>, fallback_env: Option<&str>) -> Option<String> {
    let raw = match entry {
        Some(e) if truthy(e.access.as_ref()) => e.access.as_ref(),
        Some(e) if truthy(e.key.as_ref()) => e.key.as_ref(),
        _ => None,
    };
    match raw.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) if is_env_name(value) => env_value(env, value),
        Some(value) => Some(value.to_owned()),
        None => fallback_env.and_then(|name| env_value(env, name)),
    }
}

/// The connected providers, in report order. Unconnected providers are omitted.
///
/// A Google Antigravity login counts as connected by its stored access token. That token is not sent: the fetch takes
/// a refreshed one from the host's [`crate::AntigravityLogin`].
pub fn connected(auth: &AuthStore, env: &BTreeMap<String, String>) -> Vec<Connected> {
    let fallbacks = [
        (ProviderId::Anthropic, Some("ANTHROPIC_OAUTH_TOKEN")),
        (ProviderId::AnthropicApi, Some("ANTHROPIC_API_KEY")),
        (ProviderId::OpencodeGo, Some("OPENCODE_API_KEY")),
        (ProviderId::GoogleAntigravity, None),
    ];
    fallbacks
        .into_iter()
        .filter_map(|(id, fallback)| {
            let credential = resolve(auth.0.get(id.as_str()), env, fallback)?;
            let admin_key = (id == ProviderId::AnthropicApi)
                .then(|| env_value(env, ADMIN_KEY_ENV).map(Secret))
                .flatten();
            Some(Connected {
                id,
                credential: Secret(credential),
                admin_key,
            })
        })
        .collect()
}
