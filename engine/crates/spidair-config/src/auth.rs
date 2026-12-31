//! Credentials in Pi's order: a stored `auth.json` entry owns its provider; without one, the `models.json` `apiKey`
//! (literal, `$ENV` template or `!command`); without that, the provider's environment variables.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use spidair_types::{Error, ProviderConfig, Result, Secret};

use super::{Env, platform};

/// How long a `!command` key may run (Pi: 10 s).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Credentials for one request. `Debug` never shows the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSource {
    /// An API key (stored, configured or from the environment; `ANTHROPIC_OAUTH_TOKEN` too, as in Pi).
    ApiKey(Secret),
    /// The access token of a stored OAuth login (Anthropic Pro/Max, Google Antigravity), valid until `expires_ms`
    /// (it may have expired: the caller refreshes it through `oauth::fresh_login` with the `auth.json` it came from).
    OAuthAccess {
        /// The access token.
        token: Secret,
        /// Expiry, Unix milliseconds.
        expires_ms: i64,
        /// The `auth.json` the login is stored in (refreshed logins are written back there).
        store: std::path::PathBuf,
    },
}

impl AuthSource {
    /// The key or token to send.
    pub fn token(&self) -> &Secret {
        match self {
            Self::ApiKey(key) | Self::OAuthAccess { token: key, .. } => key,
        }
    }
}

/// A stored credential of `auth.json`.
#[derive(Debug)]
enum Stored {
    ApiKey {
        key: Option<Secret>,
        env: BTreeMap<String, Secret>,
    },
    OAuth {
        access: Secret,
        expires_ms: i64,
        /// There is a refresh token: the login renews itself.
        renews: bool,
    },
}

/// How a provider with credentials is reached, for a list of the connected ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// A stored login.
    Login,
    /// A stored login that is over and has nothing to renew itself with.
    ExpiredLogin,
    /// A key: stored, configured or from the environment.
    Key,
    /// A provider that spidair sends no credentials to.
    Open,
}

/// How `provider` is reached at `now_ms`, once [`configured`] said that it is. No `!command` is run.
pub(super) fn access(provider: &str, file: &AuthFile, now_ms: i64) -> Access {
    match file.0.get(provider) {
        Some(Stored::OAuth { expires_ms, renews, .. }) if !renews && *expires_ms <= now_ms => Access::ExpiredLogin,
        Some(Stored::OAuth { .. }) => Access::Login,
        _ => Access::Key,
    }
}

/// `auth.json`, validated like Pi's `ReadOnlyAuthStorage`; errors name the provider, never a value.
#[derive(Debug, Default)]
pub(super) struct AuthFile(BTreeMap<String, Stored>, std::path::PathBuf);

impl AuthFile {
    pub(super) fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self(BTreeMap::new(), path.to_owned())),
            Err(e) => return Err(e.into()),
        };
        let parsed: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| Error::Config(format!("auth.json: invalid JSON at line {}", e.line())))?;
        let Value::Object(entries) = parsed else {
            return Err(Error::Config("auth.json: expected an object".into()));
        };
        let mut out = BTreeMap::new();
        for (provider, value) in entries {
            let stored = parse_stored(&value)
                .ok_or_else(|| Error::Config(format!("auth.json: invalid credential for provider {provider:?}")))?;
            out.insert(provider, stored);
        }
        Ok(Self(out, path.to_owned()))
    }
}

fn parse_stored(value: &Value) -> Option<Stored> {
    let string = |v: &Value| v.as_str().map(|s| Secret(s.to_owned()));
    match value.get("type")?.as_str()? {
        "api_key" => {
            let key = match value.get("key") {
                None => None,
                Some(k) => Some(string(k)?),
            };
            let mut env = BTreeMap::new();
            if let Some(vars) = value.get("env") {
                for (name, v) in vars.as_object()? {
                    env.insert(name.clone(), string(v)?);
                }
            }
            Some(Stored::ApiKey { key, env })
        }
        "oauth" => {
            let renews = !value.get("refresh")?.as_str()?.is_empty();
            let expires = value.get("expires")?.as_f64().filter(|e| e.is_finite())?;
            #[expect(clippy::cast_possible_truncation, reason = "JS millisecond timestamp")]
            let expires_ms = expires as i64;
            Some(Stored::OAuth {
                access: string(value.get("access")?)?,
                expires_ms,
                renews,
            })
        }
        _ => None,
    }
}

/// Providers with a built-in OAuth login this engine can use.
fn supports_oauth(provider: &str) -> bool {
    matches!(provider, "anthropic" | "google-antigravity")
}

/// A `models.json` provider on the Vertex AI API: it authenticates with the host's gcloud Application Default
/// Credentials, so it needs no key here.
fn is_vertex(config: Option<&ProviderConfig>) -> bool {
    config.is_some_and(|c| c.api.as_deref() == Some("google-vertex"))
}

/// Environment variables holding a provider's key, in Pi's order (pi-ai `env-api-keys.js`).
/// `ANTHROPIC_AUTH_TOKEN` (sent as a bearer header) is not supported. `anthropic-api` takes no environment variable:
/// `ANTHROPIC_API_KEY` stays `anthropic`'s, so a bare Claude model id does not become ambiguous between the two.
fn env_keys(provider: &str) -> &'static [&'static str] {
    match provider {
        "anthropic" => &["ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_API_KEY"],
        "opencode" | "opencode-go" => &["OPENCODE_API_KEY"],
        "openai" => &["OPENAI_API_KEY"],
        "google" => &["GEMINI_API_KEY"],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "groq" => &["GROQ_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "mistral" => &["MISTRAL_API_KEY"],
        "cerebras" => &["CEREBRAS_API_KEY"],
        _ => &[],
    }
}

fn from_env(provider: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<AuthSource> {
    env_keys(provider)
        .iter()
        .find_map(|name| lookup(name))
        .map(|key| AuthSource::ApiKey(Secret(key)))
}

/// True when `provider` has credentials, without running commands (Pi's `checkAuth`).
/// `OpenCode` Zen (`opencode`) and `OpenCode` Go (`opencode-go`) are one platform with one console key: the same key
/// authenticates both, and what it may use is the workspace's subscription. A provider of the pair with no key of
/// its own uses the other's stored key, so a Go login also reaches Zen's free models and the reverse.
fn shared_key_sibling(provider: &str) -> Option<&'static str> {
    match provider {
        "opencode" => Some("opencode-go"),
        "opencode-go" => Some("opencode"),
        _ => None,
    }
}

/// True when `provider` has credentials, its own or a borrowable [`shared_key_sibling`]'s stored key.
pub(super) fn configured(provider: &str, file: &AuthFile, config: Option<&ProviderConfig>, env: &Env) -> bool {
    configured_own(provider, file, config, env)
        || borrowed_key_provider(provider, config)
            .is_some_and(|s| matches!(file.0.get(s), Some(Stored::ApiKey { key: Some(_), .. })))
}

/// The sibling whose stored key `provider` may borrow: a [`shared_key_sibling`], unless its `models.json` entry sets its
/// own `baseUrl` or `apiKey`. Such a provider talks to its own host, which must not receive the sibling's key.
fn borrowed_key_provider(provider: &str, config: Option<&ProviderConfig>) -> Option<&'static str> {
    let own_endpoint = config.is_some_and(|c| c.base_url.is_some() || c.api_key.is_some());
    if own_endpoint {
        None
    } else {
        shared_key_sibling(provider)
    }
}

fn configured_own(provider: &str, file: &AuthFile, config: Option<&ProviderConfig>, env: &Env) -> bool {
    match file.0.get(provider) {
        Some(Stored::OAuth { .. }) => supports_oauth(provider),
        Some(Stored::ApiKey { key: Some(_), .. }) => true,
        Some(Stored::ApiKey { key: None, .. }) => from_env(provider, &|n| env.get(n)).is_some(),
        None => match config.and_then(|c| c.api_key.as_ref()) {
            Some(raw) => raw.0.starts_with('!') || template_vars(&raw.0).iter().all(|n| env.get(n).is_some()),
            None => is_vertex(config) || from_env(provider, &|n| env.get(n)).is_some(),
        },
    }
}

/// The credentials for a request to `provider` (Pi's `resolveProviderAuth`); an OAuth login is refreshed by the caller.
/// With none of its own, a borrowable [`shared_key_sibling`]'s stored key (see [`borrowed_key_provider`]).
pub(super) fn resolve(
    provider: &str,
    file: &AuthFile,
    config: Option<&ProviderConfig>,
    env: &Env,
) -> Result<Option<AuthSource>> {
    let own = resolve_own(provider, file, config, env)?;
    if own.is_some() {
        return Ok(own);
    }
    match borrowed_key_provider(provider, config).map(|s| (s, file.0.get(s))) {
        Some((sibling, Some(Stored::ApiKey { .. }))) => resolve_own(sibling, file, None, env),
        _ => Ok(None),
    }
}

fn resolve_own(
    provider: &str,
    file: &AuthFile,
    config: Option<&ProviderConfig>,
    env: &Env,
) -> Result<Option<AuthSource>> {
    match file.0.get(provider) {
        Some(Stored::OAuth { access, expires_ms, .. }) if supports_oauth(provider) => {
            Ok(Some(AuthSource::OAuthAccess {
                token: access.clone(),
                expires_ms: *expires_ms,
                store: file.1.clone(),
            }))
        }
        Some(Stored::OAuth { .. }) => Ok(None),
        Some(Stored::ApiKey { key, env: extra }) => {
            let lookup = |n: &str| extra.get(n).map(|s| s.0.clone()).or_else(|| env.get(n));
            let key = key.as_ref().and_then(|k| resolve_value(&k.0, &lookup));
            Ok(key
                .map(|k| AuthSource::ApiKey(Secret(k)))
                .or_else(|| from_env(provider, &lookup)))
        }
        None => match config.and_then(|c| c.api_key.as_ref()) {
            Some(raw) => resolve_value(&raw.0, &|n| env.get(n))
                .map(|k| Some(AuthSource::ApiKey(Secret(k))))
                .ok_or_else(|| unresolved(provider, &raw.0, env)),
            None if is_vertex(config) => Ok(None),
            None => Ok(from_env(provider, &|n| env.get(n))),
        },
    }
}

fn unresolved(provider: &str, raw: &str, env: &Env) -> Error {
    let what = if raw.starts_with('!') {
        "its !command failed or printed nothing".to_owned()
    } else {
        let missing: Vec<String> = template_vars(raw)
            .into_iter()
            .filter(|n| env.get(n).is_none())
            .collect();
        format!("environment variable(s) not set: {}", missing.join(", "))
    };
    Error::Config(format!("models.json apiKey of provider {provider:?}: {what}"))
}

/// A config value: `!command` output, or a template where `$NAME`/`${NAME}` are variables and `$$`/`$!` escape
/// (Pi's `resolveConfigValue`). `None` when a variable is unset or the command fails.
fn resolve_value(raw: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(command) = raw.strip_prefix('!') {
        return run(command);
    }
    let mut out = String::new();
    for part in parse_template(raw) {
        match part {
            Part::Literal(s) => out.push_str(&s),
            Part::Var(name) => out.push_str(&lookup(&name)?),
        }
    }
    Some(out)
}

/// The variable names a template uses.
fn template_vars(raw: &str) -> Vec<String> {
    if raw.starts_with('!') {
        return Vec::new();
    }
    parse_template(raw)
        .into_iter()
        .filter_map(|p| match p {
            Part::Var(name) => Some(name),
            Part::Literal(_) => None,
        })
        .collect()
}

enum Part {
    Literal(String),
    Var(String),
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_template(raw: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut lit = String::new();
    let mut rest = raw;
    while let Some(i) = rest.find('$') {
        lit.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let braced = after
            .strip_prefix('{')
            .and_then(|b| b.find('}').map(|end| (&b[..end], &b[end + 1..])));
        let bare = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map_or(after, |end| &after[..end]);
        let (var, next) = match (after.chars().next(), braced) {
            (Some(c @ ('$' | '!')), _) => {
                lit.push(c);
                (None, &after[1..])
            }
            (Some('{'), Some((name, next))) if is_name(name) => (Some(name), next),
            (Some('{'), Some((name, next))) => {
                lit.push_str("${");
                lit.push_str(name);
                lit.push('}');
                (None, next)
            }
            _ if is_name(bare) => (Some(bare), &after[bare.len()..]),
            _ => {
                lit.push('$');
                (None, after)
            }
        };
        if let Some(name) = var {
            if !lit.is_empty() {
                parts.push(Part::Literal(std::mem::take(&mut lit)));
            }
            parts.push(Part::Var(name.to_owned()));
        }
        rest = next;
    }
    lit.push_str(rest);
    if !lit.is_empty() {
        parts.push(Part::Literal(lit));
    }
    parts
}

/// Runs a `!command` key: trimmed stdout, stderr discarded, killed after [`COMMAND_TIMEOUT`].
fn run(command: &str) -> Option<String> {
    let mut child = platform::shell(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).map(|_| out)
    });
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if start.elapsed() > COMMAND_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let out = reader.join().ok()?.ok()?;
    let out = out.trim();
    (status.success() && !out.is_empty()).then(|| out.to_owned())
}

#[cfg(test)]
mod access_tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn file(provider: &str, stored: Stored) -> AuthFile {
        AuthFile(BTreeMap::from([(provider.to_owned(), stored)]), PathBuf::new())
    }

    fn oauth(renews: bool, expires_ms: i64) -> Stored {
        Stored::OAuth {
            access: Secret("token".into()),
            expires_ms,
            renews,
        }
    }

    #[test]
    fn access_names_an_expired_login_a_renewing_one_and_a_key() {
        for (renews, expires, now, want, why) in [
            (false, 100, 200, Access::ExpiredLogin, "over with nothing to renew it"),
            (false, 100, 100, Access::ExpiredLogin, "expiring at this moment"),
            (false, 300, 200, Access::Login, "still valid"),
            (true, 100, 200, Access::Login, "over but it renews"),
            (true, 300, 200, Access::Login, "valid, renewing"),
        ] {
            let f = file("p", oauth(renews, expires));
            assert_eq!(access("p", &f, now), want, "{why}");
        }
        let key = file(
            "k",
            Stored::ApiKey {
                key: None,
                env: BTreeMap::new(),
            },
        );
        assert_eq!(access("k", &key, 200), Access::Key);
        assert_eq!(
            access("not-stored", &key, 200),
            Access::Key,
            "configured elsewhere is a key"
        );
    }

    #[test]
    fn parse_stored_reads_a_refresh_token_as_renews() {
        for (refresh, renews) in [("", false), ("refresh-token", true)] {
            let value = json!({"type":"oauth","access":"a","refresh":refresh,"expires":5.0});
            let Some(Stored::OAuth {
                renews: got,
                expires_ms,
                ..
            }) = parse_stored(&value)
            else {
                panic!("an oauth entry: {value}");
            };
            assert_eq!((got, expires_ms), (renews, 5), "refresh {refresh:?}");
        }
    }
}
