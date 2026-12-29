//! Registers the web search tools (`web_search`, `fetch_content`, `reuse_scout`, ...) from `spidair-search`, with their settings read from
//! the agent dir that Node spidair writes.
//!
//! # Settings
//!
//! `spidair-search` reads `spidair-local.json` and its own view of `web-search.json`. The engine adds the one key
//! Node writes under another name: `searxngBaseUrl` in `web-search.json` is handed to the search config as the
//! `SPIDAIR_SEARXNG_URL` value, so the precedence for the `SearXNG` URL is:
//!
//! 1. environment variable `SPIDAIR_SEARXNG_URL`
//! 2. `web-search.json` `searxngBaseUrl`
//! 3. `spidair-local.json` `searxngUrl`
//! 4. built-in default
//!
//! `searxngHeaders` and `searxngFallbackUrl` in `web-search.json` are read by `spidair-search` itself: the headers go
//! with every `SearXNG` request (a keyed server), and the fallback is searched when the local browser search server in
//! `searxngBaseUrl` refuses the connection.
//!
//! `toolActivation` in `web-search.json`: the string `"off"` registers no web tools; any other value, or no file, is
//! on (Node's eager activation). Setting values are never printed or logged here.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};
use spidair_search::{SearchConfig, WebSearchSettings};
use spidair_types::Tool;

const WEB_SEARCH_FILE: &str = "web-search.json";
const SEARXNG_ENV: &str = "SPIDAIR_SEARXNG_URL";

/// The root object of `agent_dir/web-search.json`. A missing, unreadable or non-object file gives an empty object,
/// so every key reads as unset.
pub fn web_search_settings(agent_dir: &Path) -> Value {
    std::fs::read_to_string(agent_dir.join(WEB_SEARCH_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// The search config for `agent_dir`. `env` is the process environment; see the module docs for the precedence.
/// A broken `web-search.json` is logged by `spidair-search` and ignored.
pub fn search_config(agent_dir: &Path, env: impl Fn(&str) -> Option<String>) -> SearchConfig {
    // A broken file is logged once, by `SearchConfig::load` below.
    let web_url = WebSearchSettings::try_load(agent_dir)
        .ok()
        .and_then(|s| s.searxng_base_url);
    SearchConfig::load(agent_dir, |key| {
        if key == SEARXNG_ENV {
            env(key).filter(|s| !s.is_empty()).or_else(|| web_url.clone())
        } else {
            env(key)
        }
    })
}

/// The web tools for the agent, or none when `web-search.json` sets `toolActivation` to `"off"`. Constructing them
/// starts no browser and opens no connection: the Gemini pool starts on its first question.
pub fn web_tools(agent_dir: &Path, env: impl Fn(&str) -> Option<String>) -> Vec<Arc<dyn Tool>> {
    let off = web_search_settings(agent_dir)
        .get("toolActivation")
        .and_then(Value::as_str)
        == Some("off");
    if off {
        return Vec::new();
    }
    spidair_search::tools(search_config(agent_dir, env))
}
