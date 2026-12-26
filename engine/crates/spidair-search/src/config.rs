//! Search settings. Precedence per key: env var > `spidair-local.json` in the agent dir > `web-search.json` in the agent
//! dir > built-in default (defaults as Node's `lib/packages/config.mjs`). `ssrf.allowRanges` has no env var or local
//! key, so it resolves as web-search > default. Keys this crate does not read are ignored.

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};
use serde::Deserialize;
use serde_json::Value;

/// How long one `SearXNG` query may take (Node: `SEARCH_TIMEOUT_MS`).
const DEFAULT_SEARXNG_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_GEMINI_TABS: usize = 3;
const MAX_GEMINI_TABS: usize = 4;
const WEB_SEARCH_FILE: &str = "web-search.json";
const LOCAL_FILE: &str = "spidair-local.json";
/// The `web-search.json` key of the providers a search may use, in the order they are tried (Node's
/// `lib/packages/config.mjs` writes it; pi-web-access reads it).
const PROVIDERS_KEY: [&str; 2] = ["searchRouting", "providers"];
/// The key the Node engine's search chain must stay inside (`webSearch.allowedProviders` in `web-search.json`).
const ALLOWED_KEY: [&str; 2] = ["webSearch", "allowedProviders"];

/// A web search provider this engine can route through, named as `web-search.json` names it (pi-web-access's ids, so
/// the Node engine and this one read one list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// A `SearXNG` server, or a local browser search server answering the same JSON.
    Searxng,
    /// Keyless `DuckDuckGo` over its plain HTML endpoint.
    DuckDuckGo,
    /// Parallel's free, keyless search through its MCP server.
    Parallel,
}

impl Provider {
    /// Every provider this engine implements, in the order a provider re-enabled later takes again.
    pub const ALL: [Provider; 3] = [Provider::Searxng, Provider::DuckDuckGo, Provider::Parallel];

    /// The id `web-search.json` and the search log use (`searxng`, `duckduckgo`, `parallel-mcp`).
    pub fn id(self) -> &'static str {
        match self {
            Provider::Searxng => "searxng",
            Provider::DuckDuckGo => "duckduckgo",
            Provider::Parallel => "parallel-mcp",
        }
    }

    /// The provider `id` names, when this engine implements it (`None` for the ones only the Node engine routes).
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.id() == id.trim().to_ascii_lowercase())
    }

    /// The name of its `/settings` row.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Searxng => "SearXNG",
            Provider::DuckDuckGo => "DuckDuckGo",
            Provider::Parallel => "Parallel (free, no key)",
        }
    }

    /// The one-line help under its `/settings` row: what a user should know before turning it on.
    pub fn help(self) -> &'static str {
        match self {
            Provider::Searxng => {
                "A SearXNG server, or the local browser search server answering for it. Takes effect at the next start."
            }
            Provider::DuckDuckGo => {
                "Keyless DuckDuckGo. It answers a bot check on many queries, so it often finds nothing. Takes effect at \
                 the next start."
            }
            Provider::Parallel => {
                "Parallel's free search: no key and no account. Not private, see the warning. Takes effect at the next \
                 start."
            }
        }
    }
}

/// The providers a search uses when `web-search.json` names none: `SearXNG` first, then `DuckDuckGo`. Parallel is off
/// until it is turned on, because it is not private.
pub const DEFAULT_PROVIDERS: [Provider; 2] = [Provider::Searxng, Provider::DuckDuckGo];

/// Why `web-search.json` cannot be used. Messages name the file and the position, never a value.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file exists but cannot be read.
    #[error("web-search.json: cannot read ({0:?})")]
    Read(std::io::ErrorKind),
    /// The file is not valid JSON, or a key it reads has the wrong type.
    #[error("web-search.json: not valid JSON or wrong key type (line {line}, column {column})")]
    Json {
        /// Line of the error.
        line: usize,
        /// Column of the error.
        column: usize,
    },
    /// An `ssrf.allowRanges` entry is not a CIDR range.
    #[error("web-search.json: `ssrf.allowRanges` entry {index} is not a CIDR range ({reason})")]
    Cidr {
        /// Position in the array.
        index: usize,
        /// What is wrong with it.
        reason: &'static str,
    },
}

/// An IP range in CIDR notation (`10.0.0.0/8`, `fd00::/8`), checked on parse. The address is kept as written; a
/// range matches by its masked network, so host bits do not matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Whether `ip` is inside the range. An address of the other family is never inside.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX.checked_shl(u32::from(32 - self.prefix)).unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX.checked_shl(u32::from(128 - self.prefix)).unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for Cidr {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (addr, prefix) = s.split_once('/').ok_or("missing /prefix")?;
        let addr: IpAddr = addr.parse().map_err(|_| "bad address")?;
        // Digits only: `u8::from_str` would accept a leading '+'.
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err("bad prefix");
        }
        let prefix: u8 = prefix.parse().map_err(|_| "bad prefix")?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if prefix == 0 || prefix > max {
            return Err("prefix must be 1 to the address length");
        }
        Ok(Self { addr, prefix })
    }
}

/// The keys of `web-search.json` that this crate reads. Unknown keys are ignored; `null` counts as absent.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawWebSearch {
    searxng_base_url: Option<String>,
    /// The real `SearXNG` address kept next to a local browser search URL.
    searxng_fallback_url: Option<String>,
    /// Headers sent with every `SearXNG` request. Kept as a value: a bad entry is dropped with a warning instead of
    /// failing the whole file.
    searxng_headers: Option<Value>,
    ssrf: Option<RawSsrf>,
    /// Kept as a value: a bad value keeps the default with a warning instead of failing the whole file.
    searxng_timeout_ms: Option<Value>,
    /// `searchRouting`, kept as a value for the same reason.
    search_routing: Option<Value>,
}

/// One header sent with every `SearXNG` request (`searxngHeaders` in `web-search.json`, the key pi-web-access reads:
/// an object of name to string value, entries that are not a valid HTTP header dropped). The value may be a secret (a
/// bearer token), so `Debug` shows only the name: an error, a log line or a test failure never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct SearxngHeader {
    name: HeaderName,
    value: HeaderValue,
}

impl SearxngHeader {
    /// The header name.
    pub fn name(&self) -> &HeaderName {
        &self.name
    }

    /// The header value.
    pub fn value(&self) -> &HeaderValue {
        &self.value
    }
}

impl fmt::Debug for SearxngHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SearxngHeader({})", self.name)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSsrf {
    allow_ranges: Option<Vec<String>>,
}

/// Settings from `web-search.json` (the file Node spidair writes). Missing keys hold the defaults;
/// `searxng_base_url` is `None` when the file does not set a non-empty one. Env and `spidair-local.json` are applied
/// by [`SearchConfig::load`], not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchSettings {
    /// `searxngBaseUrl`, when the file sets a non-empty one.
    pub searxng_base_url: Option<String>,
    /// `searxngFallbackUrl`: the real `SearXNG` kept next to a local browser search URL, when the file sets one.
    pub searxng_fallback_url: Option<String>,
    /// `searxngHeaders`, parsed: sent with every `SearXNG` request. Empty when unset.
    pub searxng_headers: Vec<SearxngHeader>,
    /// `ssrf.allowRanges`, parsed. Empty when unset. The SSRF guard consumes this.
    pub ssrf_allow_ranges: Vec<Cidr>,
    /// `searxngTimeoutMs`, how long one `SearXNG` query may take. Default 30 s.
    pub searxng_timeout: Duration,
    /// `searchRouting.providers`, the providers a search may use, in order. Never empty: the default when the file
    /// names none this engine implements.
    pub providers: Vec<Provider>,
}

impl Default for WebSearchSettings {
    fn default() -> Self {
        Self {
            searxng_base_url: None,
            searxng_fallback_url: None,
            searxng_headers: Vec::new(),
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: DEFAULT_SEARXNG_TIMEOUT,
            providers: DEFAULT_PROVIDERS.to_vec(),
        }
    }
}

impl WebSearchSettings {
    /// Reads `agent_dir/web-search.json`. A missing file gives the defaults. A malformed file or an invalid CIDR is
    /// an error.
    pub fn try_load(agent_dir: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(agent_dir.join(WEB_SEARCH_FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(ConfigError::Read(e.kind())),
        };
        // A file that is not a JSON object is not this file's shape. Checked before the struct: serde would read a
        // JSON array into the struct's fields in declaration order, so `["http://x", "y"]` would become a base URL.
        let shape: Value = serde_json::from_str(&text).map_err(|e| ConfigError::Json {
            line: e.line(),
            column: e.column(),
        })?;
        if !shape.is_object() {
            return Err(ConfigError::Json { line: 1, column: 1 });
        }
        let raw: RawWebSearch = serde_json::from_str(&text).map_err(|e| ConfigError::Json {
            line: e.line(),
            column: e.column(),
        })?;
        let ranges = raw.ssrf.and_then(|s| s.allow_ranges).unwrap_or_default();
        let ssrf_allow_ranges = ranges
            .iter()
            .enumerate()
            .map(|(index, text)| {
                text.parse::<Cidr>()
                    .map_err(|reason| ConfigError::Cidr { index, reason })
            })
            .collect::<Result<_, _>>()?;
        let searxng_headers = want_headers(raw.searxng_headers.as_ref());
        Ok(Self {
            searxng_base_url: raw.searxng_base_url.filter(|u| !u.is_empty()),
            searxng_fallback_url: raw.searxng_fallback_url.filter(|u| !u.is_empty()),
            searxng_headers,
            ssrf_allow_ranges,
            searxng_timeout: raw
                .searxng_timeout_ms
                .as_ref()
                .map_or(DEFAULT_SEARXNG_TIMEOUT, want_timeout),
            providers: want_providers(raw.search_routing.as_ref().and_then(|routing| routing.get("providers"))),
        })
    }

    /// Like [`Self::try_load`], but a broken file is a startup notice (see `spidair_types::startup_notice`) and the
    /// defaults are used.
    pub fn load(agent_dir: &Path) -> Self {
        Self::try_load(agent_dir).unwrap_or_else(|e| {
            spidair_types::startup_notice(&format!("ignoring web-search settings, using defaults ({e})"));
            Self::default()
        })
    }
}

/// `searxngTimeoutMs`: a positive integer of milliseconds. Anything else keeps the default, with a warning.
fn want_timeout(v: &Value) -> Duration {
    if let Some(ms) = v.as_u64().filter(|ms| *ms > 0) {
        return Duration::from_millis(ms);
    }
    spidair_types::startup_notice("ignoring web-search `searxngTimeoutMs` (not a positive integer), using 30000 ms");
    DEFAULT_SEARXNG_TIMEOUT
}

/// `searxngHeaders`: an object of header name to string value, normalized as pi-web-access does it. A value that is not
/// a string, a name that is not an HTTP token, and a value a header cannot carry are dropped; a later entry that names
/// the same header (in any case) replaces the earlier one. The warning counts them and names none: a value can be a
/// secret.
fn want_headers(v: Option<&Value>) -> Vec<SearxngHeader> {
    let Some(v) = v else {
        return Vec::new();
    };
    let Some(named) = v.as_object() else {
        spidair_types::startup_notice("ignoring web-search `searxngHeaders` (not an object)");
        return Vec::new();
    };
    let mut headers: Vec<SearxngHeader> = Vec::new();
    let mut dropped = 0usize;
    for (key, value) in named {
        let parsed = value.as_str().and_then(|value| {
            let name = HeaderName::from_bytes(key.trim().as_bytes()).ok()?;
            let value = HeaderValue::from_str(value).ok()?;
            Some(SearxngHeader { name, value })
        });
        let Some(header) = parsed else {
            dropped += 1;
            continue;
        };
        headers.retain(|other| other.name != header.name);
        headers.push(header);
    }
    if dropped > 0 {
        let entry = if dropped == 1 { "entry" } else { "entries" };
        spidair_types::startup_notice(&format!(
            "ignoring {dropped} invalid web-search `searxngHeaders` {entry}"
        ));
    }
    headers
}

/// `searchRouting.providers`: the providers a search may use, in order, without the ids this engine does not
/// implement (the Node engine routes through more). Absent is the default, quietly; a value that is not an array, and
/// a list that keeps none of them, is the default with a warning.
fn want_providers(v: Option<&Value>) -> Vec<Provider> {
    let Some(v) = v else {
        return DEFAULT_PROVIDERS.to_vec();
    };
    let Some(named) = v.as_array() else {
        spidair_types::startup_notice(
            "ignoring web-search `searchRouting.providers` (not an array), using searxng then duckduckgo",
        );
        return DEFAULT_PROVIDERS.to_vec();
    };
    let mut providers: Vec<Provider> = Vec::new();
    for name in named.iter().filter_map(Value::as_str) {
        match Provider::from_id(name) {
            Some(provider) if !providers.contains(&provider) => providers.push(provider),
            Some(_) => {}
            None => {
                if !name.trim().is_empty() {
                    spidair_types::startup_notice(&format!(
                        "ignoring web-search provider `{}` (this engine does not search with it)",
                        name.trim()
                    ));
                }
            }
        }
    }
    if providers.is_empty() {
        spidair_types::startup_notice(
            "web-search `searchRouting.providers` names no provider this engine implements, \
             using searxng then duckduckgo",
        );
        return DEFAULT_PROVIDERS.to_vec();
    }
    providers
}

/// Replaces `file` (which may hold search server tokens) by `text` in one rename. A symlink keeps pointing at the file
/// that is written; an existing file keeps its permissions, a new one is the owner's alone.
fn replace_private(file: &Path, text: &str) -> std::io::Result<()> {
    let target = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let tmp = spidair_types::temp_beside(&target);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&tmp).and_then(|mut out| {
        std::io::Write::write_all(&mut out, text.as_bytes())?;
        if let Ok(meta) = std::fs::metadata(&target) {
            out.set_permissions(meta.permissions())?;
        }
        drop(out);
        spidair_types::replace_file(&tmp, &target)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Turns `id` on or off for both engines, in `agent_dir/web-search.json`: `searchRouting.providers` (the chain) and
/// `webSearch.allowedProviders` (what the Node engine's chain may name) get the same list, the other keys are kept.
/// A provider turned back on takes the place [`Provider::ALL`] gives it among the enabled ones; ids the Node engine
/// routes through and this one does not keep their place. `Err` is a message for the user, and nothing is written:
/// the file is not a JSON object, or turning the provider off would leave no provider at all.
pub fn set_provider_enabled(agent_dir: &Path, id: &str, enabled: bool) -> Result<Vec<Provider>, String> {
    let id = id.trim().to_ascii_lowercase();
    let file = agent_dir.join(WEB_SEARCH_FILE);
    std::fs::create_dir_all(agent_dir).map_err(|e| e.to_string())?;
    let _lock =
        spidair_types::lock_for_write(&file).map_err(|e| format!("web-search.json: cannot lock ({:?})", e.kind()))?;
    let mut config = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
            .ok()
            .filter(Value::is_object)
            .ok_or("web-search.json is not a JSON object; nothing was changed")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(serde_json::Map::new()),
        Err(e) => return Err(format!("web-search.json: cannot read ({:?})", e.kind())),
    };
    let stored = names_at(&config, &PROVIDERS_KEY).unwrap_or_default();
    let mut named: Vec<String> = if stored.iter().any(|name| Provider::from_id(name).is_some()) {
        stored
    } else {
        let mut base: Vec<String> = DEFAULT_PROVIDERS.iter().map(|p| p.id().to_owned()).collect();
        for name in stored {
            if !base.contains(&name) {
                base.push(name);
            }
        }
        base
    };
    named.retain(|name| *name != id);
    if enabled {
        let rank = Provider::from_id(&id).map_or(usize::MAX, rank_of);
        let at = named
            .iter()
            .position(|name| Provider::from_id(name).is_some_and(|other| rank != usize::MAX && rank_of(other) > rank))
            .unwrap_or(named.len());
        named.insert(at, id);
    }
    if !named.iter().any(|name| Provider::from_id(name).is_some()) {
        return Err("at least one web search provider must stay on".to_owned());
    }
    let list = Value::Array(named.iter().cloned().map(Value::String).collect());
    set_path(&mut config, &PROVIDERS_KEY, list.clone());
    set_path(&mut config, &ALLOWED_KEY, list);
    let mut text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    text.push('\n');
    replace_private(&file, &text).map_err(|e| e.to_string())?;
    Ok(named
        .iter()
        .filter_map(|name| Provider::from_id(name))
        .collect::<Vec<_>>())
}

/// Where `provider` sits in [`Provider::ALL`].
fn rank_of(provider: Provider) -> usize {
    Provider::ALL.iter().position(|p| *p == provider).unwrap_or(usize::MAX)
}

/// The list of names at `path` in `config`, when it is an array of strings.
fn names_at(config: &Value, path: &[&str]) -> Option<Vec<String>> {
    let list = path.iter().try_fold(config, |at, key| at.get(*key))?.as_array()?;
    Some(
        list.iter()
            .filter_map(Value::as_str)
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty())
            .collect(),
    )
}

/// Sets `value[path[0]][path[1]]...` to `new`, making the objects on the way (other keys are kept).
fn set_path(value: &mut Value, path: &[&str], new: Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut at = value;
    for key in parents {
        if !at.get(*key).is_some_and(Value::is_object) {
            at[*key] = Value::Object(serde_json::Map::new());
        }
        at = &mut at[*key];
    }
    at[*last] = new;
}

/// The agent dir: `SPIDAIR_AGENT_DIR` when set (a leading `~/` means `$HOME`), else `$HOME/.config/spidair/agent`.
/// `None` when neither is available.
pub fn agent_dir(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let home = env("HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
    match env("SPIDAIR_AGENT_DIR").filter(|s| !s.is_empty()) {
        Some(dir) => match (dir.strip_prefix("~/"), &home) {
            (Some(rest), Some(home)) => Some(home.join(rest)),
            _ => Some(PathBuf::from(dir)),
        },
        None => home.map(|h| h.join(".config/spidair/agent")),
    }
}

/// Where to search and how to run the Gemini browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchConfig {
    /// `SearXNG` base URL.
    pub searxng_url: String,
    /// `searxngFallbackUrl` from `web-search.json`: the real `SearXNG` kept next to a local browser search URL. `None`
    /// when the file does not set one.
    pub searxng_fallback_url: Option<String>,
    /// `searxngHeaders` from `web-search.json`: sent with every `SearXNG` request (e.g. `Authorization: Bearer ...` for a
    /// keyed server). Empty when unset.
    pub searxng_headers: Vec<SearxngHeader>,
    /// Agent dir (`~/.config/spidair/agent`).
    pub agent_dir: PathBuf,
    /// Warm Gemini tabs, 1 to 4.
    pub gemini_tabs: usize,
    /// Chrome or Chromium binary; `None` means auto-detect.
    pub browser: Option<PathBuf>,
    /// `ssrf.allowRanges` from `web-search.json`: addresses `fetch_content` may reach although they are private.
    pub ssrf_allow_ranges: Vec<Cidr>,
    /// How long one `SearXNG` query may take (`searxngTimeoutMs`, default 30 s).
    pub searxng_timeout: Duration,
    /// `searchRouting.providers` from `web-search.json`: the providers a search may use, in order, never empty.
    pub providers: Vec<Provider>,
}

impl SearchConfig {
    /// Loads the settings for `agent_dir`, reading environment variables through `env`. A broken `web-search.json`
    /// is logged and ignored (see [`WebSearchSettings::load`]).
    pub fn load(agent_dir: &Path, env: impl Fn(&str) -> Option<String>) -> Self {
        let local: Value = std::fs::read_to_string(agent_dir.join(LOCAL_FILE))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let local_str = |key: &str| {
            local
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let env_str = |key: &str| env(key).filter(|s| !s.is_empty());
        let settings = WebSearchSettings::load(agent_dir);
        let gemini_tabs = local
            .get("geminiTabs")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_GEMINI_TABS, |n| usize::try_from(n).unwrap_or(MAX_GEMINI_TABS))
            .clamp(1, MAX_GEMINI_TABS);
        Self {
            searxng_url: env_str("SPIDAIR_SEARXNG_URL")
                .or_else(|| local_str("searxngUrl"))
                .or(settings.searxng_base_url)
                .unwrap_or_default(),
            searxng_fallback_url: settings.searxng_fallback_url,
            searxng_headers: settings.searxng_headers,
            agent_dir: agent_dir.to_path_buf(),
            gemini_tabs,
            browser: env_str("SPIDAIR_BROWSER")
                .or_else(|| local_str("browser"))
                .map(PathBuf::from),
            ssrf_allow_ranges: settings.ssrf_allow_ranges,
            searxng_timeout: settings.searxng_timeout,
            providers: settings.providers,
        }
    }

    /// The Chrome profile the Gemini pool uses (logged in once by the user).
    pub fn gemini_profile_dir(&self) -> PathBuf {
        self.agent_dir.join("browser-search").join("profile-chrome")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn with_local(json: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("spidair-local.json"), json).unwrap();
        dir
    }

    fn with_web_search(json: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("web-search.json"), json).unwrap();
        dir
    }

    #[test]
    fn defaults_without_file_or_env() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.searxng_url, "");
        assert_eq!(cfg.providers, vec![Provider::Searxng, Provider::DuckDuckGo]);
        assert_eq!(cfg.gemini_tabs, 3);
        assert_eq!(cfg.browser, None);
        assert_eq!(cfg.agent_dir, dir.path());
        assert_eq!(
            cfg.gemini_profile_dir(),
            dir.path().join("browser-search/profile-chrome")
        );
    }

    #[test]
    fn local_file_is_read() {
        let dir = with_local(r#"{"searxngUrl":"http://localhost:8888","browser":"/usr/bin/chromium","geminiTabs":2}"#);
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.searxng_url, "http://localhost:8888");
        assert_eq!(cfg.browser, Some(PathBuf::from("/usr/bin/chromium")));
        assert_eq!(cfg.gemini_tabs, 2);
    }

    #[test]
    fn env_wins_over_local_file() {
        let dir = with_local(r#"{"searxngUrl":"http://localhost:8888","browser":"/usr/bin/chromium"}"#);
        let env = |k: &str| match k {
            "SPIDAIR_SEARXNG_URL" => Some("http://env:1".to_owned()),
            "SPIDAIR_BROWSER" => Some("/opt/chrome".to_owned()),
            _ => None,
        };
        let cfg = SearchConfig::load(dir.path(), env);
        assert_eq!(cfg.searxng_url, "http://env:1");
        assert_eq!(cfg.browser, Some(PathBuf::from("/opt/chrome")));
    }

    #[test]
    fn empty_values_and_bad_json_fall_back() {
        let dir = with_local(r#"{"searxngUrl":"","browser":""}"#);
        let env = |_: &str| Some(String::new());
        let cfg = SearchConfig::load(dir.path(), env);
        assert_eq!(cfg.searxng_url, "");
        assert_eq!(cfg.browser, None);
        let dir = with_local("not json");
        assert_eq!(SearchConfig::load(dir.path(), no_env).searxng_url, "");
    }

    #[test]
    fn gemini_tabs_are_clamped() {
        for (json, want) in [
            (r#"{"geminiTabs":0}"#, 1),
            (r#"{"geminiTabs":9}"#, 4),
            (r#"{"geminiTabs":"x"}"#, 3),
        ] {
            let dir = with_local(json);
            assert_eq!(SearchConfig::load(dir.path(), no_env).gemini_tabs, want, "{json}");
        }
    }

    #[test]
    fn web_search_file_is_read() {
        let dir = with_web_search(
            r#"{"searxngBaseUrl":"http://127.0.0.1:9","allowHttpBaseUrls":false,
                "ssrf":{"allowRanges":["192.0.2.178/32","fd00::/8"]},
                "searchRouting":{"providers":["duckduckgo","searxng"]},"unknownKey":[1,2]}"#,
        );
        let s = WebSearchSettings::try_load(dir.path()).unwrap();
        assert_eq!(s.searxng_base_url.as_deref(), Some("http://127.0.0.1:9"));
        assert_eq!(
            s.ssrf_allow_ranges,
            vec![
                Cidr::from_str("192.0.2.178/32").unwrap(),
                Cidr::from_str("fd00::/8").unwrap(),
            ]
        );
        // The SearXNG URL from web-search.json reaches the search config when nothing above it is set.
        assert_eq!(SearchConfig::load(dir.path(), no_env).searxng_url, "http://127.0.0.1:9");
    }

    #[test]
    fn local_file_overrides_web_search() {
        let dir = with_web_search(r#"{"searxngBaseUrl":"http://web:1"}"#);
        std::fs::write(
            dir.path().join("spidair-local.json"),
            r#"{"searxngUrl":"http://local:2"}"#,
        )
        .unwrap();
        assert_eq!(SearchConfig::load(dir.path(), no_env).searxng_url, "http://local:2");
    }

    #[test]
    fn env_overrides_local_and_web_search() {
        let dir = with_web_search(r#"{"searxngBaseUrl":"http://web:1"}"#);
        std::fs::write(
            dir.path().join("spidair-local.json"),
            r#"{"searxngUrl":"http://local:2"}"#,
        )
        .unwrap();
        let env = |k: &str| (k == "SPIDAIR_SEARXNG_URL").then(|| "http://env:3".to_owned());
        assert_eq!(SearchConfig::load(dir.path(), env).searxng_url, "http://env:3");
    }

    #[test]
    fn missing_web_search_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let s = WebSearchSettings::try_load(dir.path()).unwrap();
        assert_eq!(s, WebSearchSettings::default());
        assert_eq!(s.searxng_base_url, None);
        assert_eq!(s.ssrf_allow_ranges, Vec::<Cidr>::new());
    }

    #[test]
    fn invalid_cidr_is_an_error() {
        for bad in [
            r#"["10.0.0.0/33"]"#,
            r#"["10.0.0.0"]"#,
            r#"["not-an-ip/8"]"#,
            r#"["fd00::/129"]"#,
        ] {
            let dir = with_web_search(&format!(r#"{{"ssrf":{{"allowRanges":{bad}}}}}"#));
            let err = WebSearchSettings::try_load(dir.path()).unwrap_err();
            assert!(matches!(err, ConfigError::Cidr { index: 0, .. }), "{bad}: {err}");
        }
    }

    #[test]
    fn a_web_search_file_that_is_not_an_object_is_an_error() {
        for text in [
            r#"["http://127.0.0.1:18765","https://search.example"]"#,
            r#""http://127.0.0.1:18765""#,
            "null",
            "[]",
        ] {
            let dir = with_web_search(text);
            let err = WebSearchSettings::try_load(dir.path()).unwrap_err();
            assert!(matches!(err, ConfigError::Json { .. }), "{text}: {err}");
            assert_eq!(SearchConfig::load(dir.path(), no_env).searxng_url, "", "{text}");
        }
    }

    #[test]
    fn malformed_json_and_wrong_types_are_errors() {
        let dir = with_web_search("{not json");
        let err = WebSearchSettings::try_load(dir.path()).unwrap_err();
        assert!(matches!(err, ConfigError::Json { line: 1, .. }), "{err}");
        let dir = with_web_search(r#"{"searxngBaseUrl":5}"#);
        assert!(matches!(
            WebSearchSettings::try_load(dir.path()),
            Err(ConfigError::Json { .. })
        ));
        // Keys this crate no longer reads are tolerated, not an error.
        let dir = with_web_search(r#"{"allowHttpBaseUrls":"yes","searchRouting":["searxng"]}"#);
        assert!(WebSearchSettings::try_load(dir.path()).is_ok());
        // `load` logs and falls back to the defaults instead of failing the caller.
        let dir = with_web_search("{not json");
        assert_eq!(WebSearchSettings::load(dir.path()), WebSearchSettings::default());
        assert_eq!(SearchConfig::load(dir.path(), no_env).searxng_url, "");
    }

    #[test]
    fn agent_dir_comes_from_spidair_agent_dir() {
        let env = |k: &str| match k {
            "SPIDAIR_AGENT_DIR" => Some("/srv/agent".to_owned()),
            "HOME" => Some("/home/op".to_owned()),
            _ => None,
        };
        assert_eq!(agent_dir(env), Some(PathBuf::from("/srv/agent")));
        let tilde = |k: &str| match k {
            "SPIDAIR_AGENT_DIR" => Some("~/alt".to_owned()),
            "HOME" => Some("/home/op".to_owned()),
            _ => None,
        };
        assert_eq!(agent_dir(tilde), Some(PathBuf::from("/home/op/alt")));
        let unset = |k: &str| (k == "HOME").then(|| "/home/op".to_owned());
        assert_eq!(agent_dir(unset), Some(PathBuf::from("/home/op/.config/spidair/agent")));
        let empty = |k: &str| match k {
            "SPIDAIR_AGENT_DIR" => Some(String::new()),
            "HOME" => Some("/home/op".to_owned()),
            _ => None,
        };
        assert_eq!(agent_dir(empty), Some(PathBuf::from("/home/op/.config/spidair/agent")));
        assert_eq!(agent_dir(no_env), None);
    }

    #[test]
    fn cidr_parses_v4_and_v6_and_rejects_bad_prefixes() {
        let c = Cidr::from_str("10.1.2.3/8").unwrap();
        assert_eq!((c.addr, c.prefix), ("10.1.2.3".parse().unwrap(), 8));
        assert_eq!(Cidr::from_str("::1/128").unwrap().prefix, 128);
        assert!(Cidr::from_str("10.0.0.0/-1").is_err());
        assert!(Cidr::from_str("::/129").is_err());
    }

    #[test]
    fn cidr_prefix_is_digits_and_one_or_more() {
        for bad in ["10.0.0.0/+8", "10.0.0.0/ 8", "10.0.0.0/", "10.0.0.0/0", "::/0"] {
            assert!(Cidr::from_str(bad).is_err(), "{bad}");
        }
        assert_eq!(Cidr::from_str("10.0.0.0/08").unwrap().prefix, 8);
    }

    #[test]
    fn cidr_contains_masks_both_sides() {
        let c = Cidr::from_str("10.1.2.3/8").unwrap();
        assert!(c.contains("10.200.0.1".parse().unwrap()));
        assert!(!c.contains("11.0.0.1".parse().unwrap()));
        assert!(!c.contains("::a00:1".parse().unwrap()), "other family");
        let host = Cidr::from_str("192.0.2.178/32").unwrap();
        assert!(host.contains("192.0.2.178".parse().unwrap()));
        assert!(!host.contains("192.0.2.179".parse().unwrap()));
        let v6 = Cidr::from_str("fd00::/8").unwrap();
        assert!(v6.contains("fd00::5".parse().unwrap()));
        assert!(!v6.contains("fe00::5".parse().unwrap()));
    }

    #[test]
    fn searxng_headers_are_read_and_never_printed() {
        let dir = with_web_search(
            r#"{"searxngBaseUrl":"https://search.example.test",
                "searxngHeaders":{"Authorization":"Bearer [REDACTED:Bearer Token]","accept":"application/json",
                    "Bad Name":"x","X-Number":3,"X-Break":"a\r\nb"}}"#,
        );
        let settings = WebSearchSettings::try_load(dir.path()).unwrap();
        let header = |name: &str| {
            settings
                .searxng_headers
                .iter()
                .find(|h| h.name() == name)
                .map(|h| h.value().to_str().unwrap())
        };
        assert_eq!(header("authorization"), Some("Bearer [REDACTED:Bearer Token]"));
        assert_eq!(header("accept"), Some("application/json"));
        assert_eq!(settings.searxng_headers.len(), 2, "the invalid entries are dropped");

        // An https base URL keeps its headers: this is the work-PC keyed SearXNG.
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.searxng_url, "https://search.example.test");
        assert_eq!(cfg.searxng_headers, settings.searxng_headers);
        for debug in [format!("{settings:?}"), format!("{cfg:?}")] {
            assert!(!debug.contains("REDACTED"), "{debug}");
            assert!(debug.contains("SearxngHeader(authorization)"), "{debug}");
        }
    }

    #[test]
    fn a_headers_value_that_is_not_an_object_is_ignored() {
        for value in ["[\"Authorization\", \"x\"]", "\"Authorization: x\"", "null"] {
            let dir = with_web_search(&format!(r#"{{"searxngHeaders":{value}}}"#));
            let settings = WebSearchSettings::try_load(dir.path()).unwrap();
            assert_eq!(settings.searxng_headers, Vec::new(), "{value}");
        }
    }

    #[test]
    fn the_fallback_searxng_address_is_read() {
        let dir = with_web_search(
            r#"{"searxngBaseUrl":"http://127.0.0.1:18765","searxngFallbackUrl":"https://search.example.test"}"#,
        );
        let settings = WebSearchSettings::try_load(dir.path()).unwrap();
        assert_eq!(
            settings.searxng_fallback_url.as_deref(),
            Some("https://search.example.test")
        );
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.searxng_url, "http://127.0.0.1:18765");
        assert_eq!(cfg.searxng_fallback_url.as_deref(), Some("https://search.example.test"));

        // No key, or an empty one: none.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(SearchConfig::load(empty.path(), no_env).searxng_fallback_url, None);
    }

    #[test]
    fn providers_come_from_search_routing() {
        for (json, want) in [
            (r"{}", vec![Provider::Searxng, Provider::DuckDuckGo]),
            (
                r#"{"searchRouting":{"providers":["duckduckgo","parallel-mcp"]}}"#,
                vec![Provider::DuckDuckGo, Provider::Parallel],
            ),
            // A provider this engine does not implement is skipped; the rest keep their order.
            (
                r#"{"searchRouting":{"providers":["brave","parallel-mcp","searxng","parallel-mcp"]}}"#,
                vec![Provider::Parallel, Provider::Searxng],
            ),
            // Nothing this engine implements, an empty list, or anything but a list: the default.
            (
                r#"{"searchRouting":{"providers":["brave"]}}"#,
                vec![Provider::Searxng, Provider::DuckDuckGo],
            ),
            (
                r#"{"searchRouting":{"providers":[]}}"#,
                vec![Provider::Searxng, Provider::DuckDuckGo],
            ),
            (
                r#"{"searchRouting":["searxng"]}"#,
                vec![Provider::Searxng, Provider::DuckDuckGo],
            ),
            (
                r#"{"searchRouting":{"providers":"searxng"}}"#,
                vec![Provider::Searxng, Provider::DuckDuckGo],
            ),
        ] {
            let dir = with_web_search(json);
            assert_eq!(WebSearchSettings::load(dir.path()).providers, want, "{json}");
            assert_eq!(SearchConfig::load(dir.path(), no_env).providers, want, "{json}");
        }
    }

    #[test]
    fn a_provider_turned_on_or_off_keeps_both_keys_in_step() {
        let dir = with_web_search(
            r#"{"toolActivation":"eager","searchRouting":{"providers":["searxng","duckduckgo"],
                "fallbackOn":["transient"]},"webSearch":{"allowedProviders":["searxng","duckduckgo"]}}"#,
        );
        // On: the new list goes into the chain and into the Node engine's allowed list, and the other keys stay.
        let providers = set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap();
        assert_eq!(
            providers,
            vec![Provider::Searxng, Provider::DuckDuckGo, Provider::Parallel]
        );
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("web-search.json")).unwrap()).unwrap();
        let chain = json!(["searxng", "duckduckgo", "parallel-mcp"]);
        assert_eq!(file.pointer("/searchRouting/providers"), Some(&chain));
        assert_eq!(file.pointer("/webSearch/allowedProviders"), Some(&chain));
        assert_eq!(file.pointer("/searchRouting/fallbackOn"), Some(&json!(["transient"])));
        assert_eq!(file.pointer("/toolActivation"), Some(&json!("eager")));
        assert_eq!(WebSearchSettings::load(dir.path()).providers, providers);

        // Off: gone from both, and a provider turned on again takes its place in the order.
        set_provider_enabled(dir.path(), "searxng", false).unwrap();
        let providers = set_provider_enabled(dir.path(), "searxng", true).unwrap();
        assert_eq!(
            providers,
            vec![Provider::Searxng, Provider::DuckDuckGo, Provider::Parallel]
        );
    }

    #[test]
    fn the_last_provider_cannot_be_turned_off() {
        let dir = with_web_search(r#"{"searchRouting":{"providers":["duckduckgo"]}}"#);
        let err = set_provider_enabled(dir.path(), "duckduckgo", false).unwrap_err();
        assert!(err.contains("at least one web search provider"), "{err}");
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("web-search.json")).unwrap()).unwrap();
        assert_eq!(file.pointer("/searchRouting/providers"), Some(&json!(["duckduckgo"])));
    }

    #[test]
    fn turning_a_provider_on_makes_the_file_when_it_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let providers = set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap();
        assert_eq!(
            providers,
            vec![Provider::Searxng, Provider::DuckDuckGo, Provider::Parallel]
        );
        // And off again from the default list leaves the two.
        let providers = set_provider_enabled(dir.path(), "parallel-mcp", false).unwrap();
        assert_eq!(providers, vec![Provider::Searxng, Provider::DuckDuckGo]);
    }

    #[test]
    fn turning_off_the_only_known_provider_in_an_unknown_list_is_refused() {
        let dir = with_web_search(r#"{"searchRouting":{"providers":["brave","searxng"]}}"#);
        assert_eq!(WebSearchSettings::load(dir.path()).providers, vec![Provider::Searxng]);
        let err = set_provider_enabled(dir.path(), "searxng", false).unwrap_err();
        assert!(err.contains("at least one web search provider"), "{err}");
        assert_eq!(
            WebSearchSettings::load(dir.path()).providers,
            vec![Provider::Searxng],
            "SearXNG stays on and DuckDuckGo is not switched on behind the user's back"
        );
    }

    #[test]
    fn turning_on_a_provider_keeps_the_defaults_shown_for_an_unknown_list() {
        for text in [
            r#"{"searchRouting":{"providers":["brave"]}}"#,
            r#"{"searchRouting":{"providers":[]}}"#,
        ] {
            let dir = with_web_search(text);
            assert_eq!(
                WebSearchSettings::load(dir.path()).providers,
                vec![Provider::Searxng, Provider::DuckDuckGo],
                "{text}"
            );
            set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap();
            assert_eq!(
                WebSearchSettings::load(dir.path()).providers,
                vec![Provider::Searxng, Provider::DuckDuckGo, Provider::Parallel],
                "{text}: the providers shown as on stay on"
            );
        }
        // An id only the Node engine routes through stays in the file, once.
        let dir = with_web_search(r#"{"searchRouting":{"providers":["brave"]}}"#);
        set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap();
        let text = std::fs::read_to_string(dir.path().join("web-search.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["searchRouting"]["providers"],
            serde_json::json!(["searxng", "duckduckgo", "brave", "parallel-mcp"])
        );
    }

    fn keep_parsing(path: &Path, done: &std::sync::atomic::AtomicBool) {
        while !done.load(std::sync::atomic::Ordering::Relaxed) {
            // Windows may refuse a read while the rename runs; only what was read is judged.
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            assert!(
                serde_json::from_str::<Value>(&text).is_ok(),
                "a partial or empty file: {text:?}"
            );
        }
    }

    #[test]
    fn a_reader_never_sees_a_partial_web_search_file() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = with_web_search(r#"{"searchRouting":{"providers":["searxng","duckduckgo"]}}"#);
        let path = dir.path().join("web-search.json");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| keep_parsing(&path, &done));
            for i in 0..500 {
                let _ = set_provider_enabled(dir.path(), "duckduckgo", i % 2 == 0);
            }
            done.store(true, Ordering::Relaxed);
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_web_search_file_stays_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles.json");
        std::fs::write(&real, "{}").unwrap();
        let link = dir.path().join("web-search.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert!(std::fs::read_to_string(&real).unwrap().contains("parallel-mcp"));
    }

    #[test]
    fn a_broken_web_search_file_is_left_alone() {
        let dir = with_web_search("[1, 2]");
        let err = set_provider_enabled(dir.path(), "parallel-mcp", true).unwrap_err();
        assert!(err.contains("not a JSON object"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("web-search.json")).unwrap(),
            "[1, 2]"
        );
    }

    #[test]
    fn searxng_timeout_defaults_to_30_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.searxng_timeout, Duration::from_secs(30));
        assert_eq!(WebSearchSettings::default().searxng_timeout, Duration::from_secs(30));
    }

    #[test]
    fn searxng_timeout_is_read_from_web_search() {
        let dir = with_web_search(r#"{"searxngTimeoutMs":200}"#);
        assert_eq!(
            SearchConfig::load(dir.path(), no_env).searxng_timeout,
            Duration::from_millis(200)
        );
    }

    #[test]
    fn invalid_searxng_timeout_falls_back_to_default() {
        for bad in ["0", "-5", "\"5000\"", "1.5", "true"] {
            let dir = with_web_search(&format!(r#"{{"searxngTimeoutMs":{bad}}}"#));
            let s = WebSearchSettings::try_load(dir.path()).unwrap();
            assert_eq!(s.searxng_timeout, Duration::from_secs(30), "{bad}");
            assert_eq!(
                SearchConfig::load(dir.path(), no_env).searxng_timeout,
                Duration::from_secs(30),
                "{bad}"
            );
        }
    }

    #[test]
    fn search_config_carries_ssrf_ranges() {
        let dir = with_web_search(r#"{"ssrf":{"allowRanges":["127.0.0.1/32"]}}"#);
        let cfg = SearchConfig::load(dir.path(), no_env);
        assert_eq!(cfg.ssrf_allow_ranges, vec![Cidr::from_str("127.0.0.1/32").unwrap()]);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            SearchConfig::load(empty.path(), no_env).ssrf_allow_ranges,
            Vec::<Cidr>::new()
        );
    }

    #[test]
    fn each_provider_has_its_settings_label_and_help() {
        assert_eq!(Provider::Searxng.label(), "SearXNG");
        assert_eq!(Provider::DuckDuckGo.label(), "DuckDuckGo");
        assert_eq!(Provider::Parallel.label(), "Parallel (free, no key)");
        for provider in Provider::ALL {
            assert!(
                provider.help().ends_with("Takes effect at the next start."),
                "{}: {}",
                provider.id(),
                provider.help()
            );
        }
    }

    #[test]
    fn a_cidr_range_holds_its_whole_prefix_and_nothing_beyond() {
        let range = Cidr::from_str("10.0.0.0/8").unwrap();
        assert!(range.contains("10.200.1.1".parse().unwrap()));
        assert!(!range.contains("11.0.0.1".parse().unwrap()));
        let v6 = Cidr::from_str("fd00::/8").unwrap();
        assert!(v6.contains("fd12:3456::1".parse().unwrap()));
        assert!(!v6.contains("fe80::1".parse().unwrap()));
    }

    #[test]
    fn an_unreadable_settings_file_is_an_error_not_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(WEB_SEARCH_FILE)).unwrap();
        assert!(matches!(
            WebSearchSettings::try_load(dir.path()),
            Err(ConfigError::Read(_))
        ));
        let err = set_provider_enabled(dir.path(), "searxng", true).expect_err("cannot be read");
        assert!(err.contains("cannot read"), "{err}");
    }
}
