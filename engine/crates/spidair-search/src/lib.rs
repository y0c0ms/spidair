//! Web search for the agent: `SearXNG`, `DuckDuckGo` and Parallel search, page fetch to markdown, Gemini answers from a
//! warm browser pool (LEAN-CORE.md "Background tool calls": slow Gemini questions run as background jobs), and `OpenAI`
//! Codex answers (`codex_answer`) through the `openai-codex` login Pi stores, with its own server-side web search.
//!
//! # Settings
//!
//! Read from the agent dir (`$SPIDAIR_AGENT_DIR`, else `~/.config/spidair/agent`). For each key the first source that
//! sets it wins:
//!
//! 1. environment variable (`SPIDAIR_SEARXNG_URL`, `SPIDAIR_BROWSER`)
//! 2. `spidair-local.json` (`searxngUrl`, `browser`, `geminiTabs`; unreadable or malformed = ignored, as before)
//! 3. `web-search.json` (`searxngBaseUrl`, `ssrf.allowRanges`, `allowHttpBaseUrls`, `searchRouting.providers`,
//!    `searxngHeaders`, `searxngFallbackUrl`)
//! 4. built-in default
//!
//! `ssrf.allowRanges`, `allowHttpBaseUrls`, `searchRouting.providers`, `searxngHeaders` and `searxngFallbackUrl` have
//! no env var or local key, so they resolve as web-search > default. `searxngHeaders` go with every `SearXNG` request
//! (a bearer token for a keyed server, e.g. `https://search.example.test`); the values may be secrets and are never
//! printed. `searxngFallbackUrl` is the real `SearXNG` addressed next to a local browser search server's URL: it is
//! searched when that server refuses the connection. `searchRouting.providers` is the one list both engines route through: the ids
//! this engine implements are [`Provider::ALL`], and a provider it does not name is never called. [`set_provider_enabled`]
//! writes that list for the `/settings` panel. A missing `web-search.json` gives the defaults. A malformed file, a wrong
//! type or an invalid CIDR is an error from [`WebSearchSettings::try_load`]; [`WebSearchSettings::load`] makes it a
//! startup notice and uses the defaults. Unknown keys are ignored.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod codex;
mod codex_tool;
mod config;
mod content_tool;
mod ddg;
mod ddg_state;
mod fetch;
mod fetch_tool;
mod find;
#[cfg(feature = "gemini")]
pub mod gemini;
#[cfg(not(feature = "gemini"))]
mod gemini_off;
mod gemini_tool;
mod github;
mod log;
mod parallel;
mod pdf;
mod primary;
pub mod repos;
mod scout;
mod searxng;
mod source_check;
mod ssrf;
mod store;
mod tool_common;
mod tools;

pub use config::{
    Cidr, ConfigError, DEFAULT_PROVIDERS, Provider, SearchConfig, SearxngHeader, WebSearchSettings, agent_dir,
    set_provider_enabled,
};
pub use parallel::WARNING as PARALLEL_WARNING;
pub use scout::Bases;
pub use tools::{reuse_scout_tool, tools};

/// Ends the headless browsers this process started, with all of their processes. The engine calls it as it exits, in
/// every mode; a build without the `gemini` feature starts none.
#[cfg(feature = "gemini")]
pub fn stop_browsers() {
    gemini::stop_browsers();
}

/// Ends the headless browsers this process started: none in a build without the `gemini` feature.
#[cfg(not(feature = "gemini"))]
pub fn stop_browsers() {}

use serde::{Deserialize, Serialize};

/// One search result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Hit {
    /// Page title.
    pub title: String,
    /// Page URL.
    pub url: String,
    /// Short text from the result page.
    pub snippet: String,
    /// The [`Provider`] id that found it (`searxng`, `duckduckgo`, `parallel-mcp`), or the engine `SearXNG` reports.
    pub engine: String,
    /// The day the page was published (`2026-12-10`), when the engine reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
}

/// A page Gemini's answer was grounded in, as the answer page cites it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// The title the page or the answer page shows for it; may be empty.
    #[serde(default)]
    pub title: String,
    /// Page URL.
    pub url: String,
}

/// `text` followed by the sources the answer cited, one per line; an answer with none says so. The text of both
/// `gemini_answer` and `web_search`'s answer mode, whose description promises the sources.
pub(crate) fn with_sources(text: &str, sources: &[Source]) -> String {
    let text = text.trim();
    if sources.is_empty() {
        return format!("{text}\n\nSources:\n(none came back with this answer)");
    }
    let lines: Vec<String> = sources
        .iter()
        .map(|source| {
            if source.title.is_empty() {
                format!("- {}", source.url)
            } else {
                format!("- {} \u{2014} {}", source.title, source.url)
            }
        })
        .collect();
    format!("{text}\n\nSources:\n{}", lines.join("\n"))
}

/// Why a search, fetch or Gemini question failed.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// Network or HTTP status failure.
    #[error("http: {0}")]
    Http(String),
    /// Nothing answered at the address: the server is down (refused, reset), not slow.
    #[error("unreachable: {0}")]
    Unreachable(String),
    /// The site refused us (captcha, rate limit).
    #[error("blocked: {0}")]
    Blocked(String),
    /// The response could not be parsed.
    #[error("parse: {0}")]
    Parse(String),
    /// The backend is not available (not configured, no browser, not logged in).
    #[error("unavailable: {0}")]
    Unavailable(String),
    /// The request took too long.
    #[error("timed out")]
    Timeout,
    /// The caller cancelled.
    #[error("cancelled")]
    Cancelled,
}
