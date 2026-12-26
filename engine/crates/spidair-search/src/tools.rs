//! The agent tools of this crate: `web_search` (always a background job) and `fetch_content` (inline).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Job, JobCompleter, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::codex_tool;
use crate::content_tool;
use crate::ddg_state::{self, Gate};
use crate::fetch_tool::FetchContent;
#[cfg(feature = "gemini")]
use crate::gemini::GeminiPool;
#[cfg(not(feature = "gemini"))]
use crate::gemini_off::GeminiPool;
#[cfg(feature = "gemini")]
use crate::gemini_tool;
use crate::log;
use crate::parallel;
use crate::primary;
use crate::repos::{Repo, parse_repos, repos_prompt};
use crate::source_check;
use crate::store::{self, Kind, Store, Stored};
use crate::tool_common::{def, error, mode_name, parse_args, ready};
use crate::{Cidr, Hit, Provider, SearchConfig, SearchError, SearxngHeader, ddg, searxng, ssrf, with_sources};

/// How long a web result stays cached.
const CACHE_TTL: Duration = Duration::from_mins(10);
const DEFAULT_MAX_RESULTS: usize = 8;
/// The most phrasings one web search may merge (`queries`).
const MAX_QUERIES: usize = 5;
/// The backends a search can name in its details and failures, for the log.
const BACKENDS: [&str; 4] = ["gemini", "searxng", "duckduckgo", "parallel-mcp"];
/// The port file of the local browser search server, under its `browser-search` dir (Node's `PORT_FILE`).
const PORT_FILE: &str = "server.json";
/// The failure of a `SearXNG` search when no URL is configured (the chain goes on to the next provider).
const SEARXNG_NOT_CONFIGURED: &str =
    "no SearXNG URL is configured (SPIDAIR_SEARXNG_URL, or searxngBaseUrl in web-search.json)";
/// First path segments of github.com that are not owners.
const NOT_OWNERS: [&str; 12] = [
    "topics",
    "orgs",
    "features",
    "marketplace",
    "sponsors",
    "collections",
    "search",
    "settings",
    "about",
    "explore",
    "trending",
    "apps",
];

/// The search tools for the agent, sharing one HTTP client and one Gemini pool.
pub fn tools(cfg: SearchConfig) -> Vec<Arc<dyn Tool>> {
    let agent_dir = cfg.agent_dir.clone();
    let shared = Shared::new(cfg, ddg::BASE_URL);
    let fetch = FetchContent::new(
        shared.fetch_client.clone(),
        shared.ssrf_allow.clone(),
        Arc::clone(&shared.store),
        shared.log_dir.clone(),
    );
    let content = content_tool::get_search_content(Arc::clone(&shared.store), shared.log_dir.clone());
    let codex: Arc<dyn Tool> = codex_tool::codex_answer(shared.client.clone(), &agent_dir);
    let check = source_check::tool(shared.fetch_client.clone(), shared.ssrf_allow.clone());
    #[cfg(feature = "gemini")]
    let answer = gemini_tool::gemini_answer(Arc::clone(&shared.gemini));
    let base: Vec<Arc<dyn Tool>> = vec![
        Arc::new(WebSearch(Arc::new(shared))),
        Arc::new(fetch),
        content,
        codex,
        check,
    ];
    #[cfg(not(feature = "gemini"))]
    {
        base
    }
    #[cfg(feature = "gemini")]
    {
        base.into_iter().chain([answer]).collect()
    }
}

/// What both tools share.
struct Shared {
    /// The shared client for `DuckDuckGo`, Parallel, `SearXNG` and the codex tool. Its build error, if any, is reported by
    /// the search that needs it.
    client: Result<reqwest::Client, String>,
    /// The `fetch_content` client, guarded by `ssrf_allow`. Its build error, if any, is reported by the tool.
    fetch_client: Result<reqwest::Client, String>,
    ssrf_allow: Vec<Cidr>,
    /// The `SearXNG` address in use; a local browser search server moves it when it restarts (see `advertised_endpoint`).
    searxng_url: Mutex<String>,
    /// The real `SearXNG` kept next to a local browser search server's address (`searxngFallbackUrl` in
    /// `web-search.json`): searched when nothing local answers. `None` when the file sets none, or when the address in
    /// use is already the real one.
    searxng_fallback_url: Option<String>,
    /// Headers sent with every `SearXNG` request (`searxngHeaders`), e.g. a bearer token for a keyed server.
    searxng_headers: Vec<SearxngHeader>,
    /// The `browser-search` dir of the agent, where a local search server advertises its port; `None` without one.
    browser_search: Option<PathBuf>,
    searxng_timeout: Duration,
    ddg_url: String,
    /// The Parallel MCP server; tests point it at a mock server.
    parallel_url: String,
    /// The providers a search may use, in order, from `web-search.json`. Never empty.
    providers: Vec<Provider>,
    /// Whether the Parallel warning has been shown (the first search that routes through it).
    parallel_noticed: AtomicBool,
    /// Shared with `gemini_answer` (the `gemini` feature) so both tools use one browser pool.
    gemini: Arc<GeminiPool>,
    /// `DuckDuckGo` cooldown and pacing, shared with other processes through this file.
    ddg_state: PathBuf,
    /// Serializes this process's reads and writes of `ddg_state`.
    ddg_lock: Mutex<()>,
    cache: Mutex<HashMap<(String, String), (Instant, Found)>>,
    /// Results by responseId, read by `get_search_content`.
    store: Arc<Store>,
    /// The agent dir of the search log; `None` (no agent dir) skips logging.
    log_dir: Option<PathBuf>,
}

/// Web hits and the engine that found them (several engines' names joined when a merged search used more than one).
#[derive(Debug, Clone)]
struct Found {
    engine: String,
    hits: Vec<Hit>,
    cached: bool,
    /// What to add under the results (Parallel's privacy warning, on the first search it answers).
    notice: Option<&'static str>,
    /// The phrasings of a merged search that no engine answered, each with its failures.
    failed: Vec<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn minutes(d: Duration) -> u64 {
    d.as_secs().div_ceil(60)
}

/// A failure line naming the provider (`searxng: http: HTTP 500`).
fn named(provider: Provider, e: &SearchError) -> String {
    format!("{}: {e}", provider.id())
}

impl Shared {
    fn new(cfg: SearchConfig, ddg_url: &str) -> Self {
        // A fallback only means something next to a local browser search server: the real SearXNG it stands in for.
        let fallback = cfg
            .searxng_fallback_url
            .as_ref()
            .filter(|url| is_local(&cfg.searxng_url) && *url != &cfg.searxng_url)
            .cloned();
        Self {
            ddg_state: ddg_state::path(&cfg.agent_dir),
            log_dir: (!cfg.agent_dir.as_os_str().is_empty()).then(|| cfg.agent_dir.clone()),
            gemini: Arc::new(GeminiPool::new(&cfg)),
            client: spidair_http::build_client(|builder| builder.user_agent(ddg::USER_AGENT))
                .map_err(|e| e.to_string()),
            fetch_client: ssrf::guarded_client(&cfg.ssrf_allow_ranges, |builder| builder.user_agent(ddg::USER_AGENT))
                .map_err(|e| e.to_string()),
            ssrf_allow: cfg.ssrf_allow_ranges,
            searxng_url: Mutex::new(cfg.searxng_url),
            searxng_fallback_url: fallback,
            searxng_headers: cfg.searxng_headers,
            browser_search: (!cfg.agent_dir.as_os_str().is_empty()).then(|| cfg.agent_dir.join("browser-search")),
            searxng_timeout: cfg.searxng_timeout,
            ddg_url: ddg_url.to_owned(),
            parallel_url: parallel::BASE_URL.to_owned(),
            providers: cfg.providers,
            parallel_noticed: AtomicBool::new(false),
            ddg_lock: Mutex::default(),
            cache: Mutex::default(),
            store: Arc::default(),
        }
    }

    /// Web hits for each of `queries` (run together), merged: see [`merge_found`]. One query is searched as it is, from
    /// pages no older than `recency`. Fails only when no query has hits; then the failures name each query.
    async fn web_many(&self, queries: &[String], recency: Option<Recency>) -> Result<Found, Vec<String>> {
        if let [query] = queries {
            return self.web_within(query, recency).await;
        }
        let runs = futures::future::join_all(queries.iter().map(|query| self.web_within(query, recency))).await;
        let mut found = Vec::new();
        let mut failed = Vec::new();
        for (query, run) in queries.iter().zip(runs) {
            match run {
                Ok(hits) => found.push(hits),
                Err(reasons) => failed.push(format!("\"{query}\" ({})", reasons.join("; "))),
            }
        }
        if found.is_empty() {
            return Err(failed);
        }
        Ok(merge_found(&found, failed))
    }

    /// Web hits for `query`, of any age: [`Shared::web_within`].
    async fn web(&self, query: &str) -> Result<Found, Vec<String>> {
        self.web_within(query, None).await
    }

    /// Web hits for `query`, from pages no older than `recency`: cache, then every enabled provider in its order
    /// (`web-search.json` `searchRouting.providers`); on failure, each provider's reason.
    async fn web_within(&self, query: &str, recency: Option<Recency>) -> Result<Found, Vec<String>> {
        let key = (self.chain(), format!("{recency:?} {query}"));
        let cached = lock(&self.cache)
            .get(&key)
            .filter(|(at, _)| at.elapsed() < CACHE_TTL)
            .map(|(_, f)| Found {
                cached: true,
                notice: None,
                ..f.clone()
            });
        if let Some(found) = cached {
            return Ok(found);
        }
        let mut failures = Vec::new();
        for provider in self.providers.iter().copied() {
            match self.one(provider, query, recency).await {
                Ok(mut hits) if !hits.is_empty() => {
                    primary::order(query, &mut hits);
                    let notice = self.notice(provider);
                    return Ok(self.remember(key, provider, hits, notice));
                }
                Ok(_) => failures.push(format!("{}: no results", provider.id())),
                Err(failure) => failures.push(failure),
            }
        }
        Err(failures)
    }

    /// The enabled providers, as the cache key and a line of text (`searxng>duckduckgo`).
    fn chain(&self) -> String {
        self.providers
            .iter()
            .map(|provider| provider.id())
            .collect::<Vec<_>>()
            .join(">")
    }

    /// The note to add under the results of `provider`: Parallel's warning, once.
    fn notice(&self, provider: Provider) -> Option<&'static str> {
        match provider {
            Provider::Parallel if !self.parallel_noticed.swap(true, Ordering::Relaxed) => Some(parallel::WARNING),
            _ => None,
        }
    }

    /// Hits for `query` from one provider. `Err` is the failure line the search reports.
    async fn one(&self, provider: Provider, query: &str, recency: Option<Recency>) -> Result<Vec<Hit>, String> {
        match provider {
            Provider::Searxng => self.searxng(query, recency).await.map_err(|e| named(provider, &e)),
            Provider::DuckDuckGo => self.duckduckgo(query, recency).await,
            Provider::Parallel => {
                let client = self.client.as_ref()?;
                parallel::search(client, &self.parallel_url, query)
                    .await
                    .map_err(|e| named(provider, &e))
            }
        }
    }

    /// `DuckDuckGo` hits, after its pacing and cooldown, which is why a search may not be sent at all; a refusal is
    /// recorded for the next process.
    async fn duckduckgo(&self, query: &str, recency: Option<Recency>) -> Result<Vec<Hit>, String> {
        self.ddg_pace().await?;
        let id = Provider::DuckDuckGo.id();
        let client = self.client.as_ref()?;
        match ddg::search(client, &self.ddg_url, query, recency.map(Recency::ddg_code)).await {
            Ok(hits) if !hits.is_empty() => {
                self.ddg_update(ddg_state::record_success);
                Ok(hits)
            }
            Ok(_) => Ok(Vec::new()),
            Err(SearchError::Blocked(reason)) => {
                let delay = self.ddg_update(|path| ddg_state::record_block(path, ddg_state::now_ms(), &reason));
                Err(format!("{id}: blocked ({reason}), skipped for {} min", minutes(delay)))
            }
            Err(e) => Err(format!("{id}: {e}")),
        }
    }

    /// `SearXNG` hits for `query` at the address the server advertises now. A refusal is retried once, at the port the
    /// local browser search server advertises by then: it closes its browser after 30 idle minutes and may have come
    /// back on another port. When still nothing local answers, `searxngFallbackUrl` (the real `SearXNG`, headers
    /// included) is searched, so a search answers while the browser server is down. A timeout is retried only when
    /// another port is advertised: Windows takes about two seconds to refuse a closed port, so under a shorter
    /// `searxngTimeoutMs` a server that moved shows as a timeout. On the same port the server is there but slow, and
    /// the next provider answers sooner.
    async fn searxng(&self, query: &str, recency: Option<Recency>) -> Result<Vec<Hit>, SearchError> {
        if lock(&self.searxng_url).is_empty() {
            return Err(SearchError::Unavailable(SEARXNG_NOT_CONFIGURED.to_owned()));
        }
        let url = lock(&self.searxng_url).clone();
        let mut result = self.searxng_at(&url, query, recency).await;
        if matches!(result, Err(SearchError::Unreachable(_) | SearchError::Timeout))
            && let Some(retried) = self.retry_advertised(&url, query, recency).await
        {
            result = retried;
        }
        if matches!(result, Err(SearchError::Unreachable(_)))
            && let Some(fallback) = self.searxng_fallback_url.as_deref()
        {
            result = self.searxng_at(fallback, query, recency).await;
        }
        result
    }

    /// Retries `query` at the address advertised now, keeping it only when it answered.
    async fn retry_advertised(
        &self,
        url: &str,
        query: &str,
        recency: Option<Recency>,
    ) -> Option<Result<Vec<Hit>, SearchError>> {
        let fresh = self.advertised_endpoint(url)?;
        let result = self.searxng_at(&fresh, query, recency).await;
        if result.is_ok() {
            lock(&self.searxng_url).clone_from(&fresh);
        }
        Some(result)
    }

    /// One `SearXNG` request at `url`, with the configured headers.
    async fn searxng_at(&self, url: &str, query: &str, recency: Option<Recency>) -> Result<Vec<Hit>, SearchError> {
        let client = self
            .client
            .as_ref()
            .map_err(|e| SearchError::Http(format!("http client: {e}")))?;
        let range = recency.map(Recency::searxng_range);
        let mut hits = searxng::search(client, url, query, self.searxng_timeout, &self.searxng_headers, range).await?;
        if recency == Some(Recency::Week) {
            keep_week(&mut hits, unix_now());
        }
        Ok(hits)
    }

    /// The port the local browser search server advertises now (`<agent dir>/browser-search/server.json`), as an
    /// address, when it names a port other than `url`'s and `url` is local.
    fn advertised_endpoint(&self, url: &str) -> Option<String> {
        let dir = self.browser_search.as_deref().filter(|_| is_local(url))?;
        let port = advertised_port(dir).filter(|port| port_of(url) != Some(*port))?;
        let mut fresh = Url::parse(url).ok()?;
        fresh.set_port(Some(port)).ok()?;
        Some(fresh.to_string())
    }

    /// Waits for `DuckDuckGo`'s pacing and cooldown. `Err` is why the search is not sent.
    async fn ddg_pace(&self) -> Result<(), String> {
        let gate = self.ddg_update(|path| ddg_state::gate(path, ddg_state::now_ms()));
        match gate {
            Gate::Cooling { left, reason } => Err(format!(
                "duckduckgo: skipped, cooling down {} more min after: {reason}",
                minutes(left)
            )),
            Gate::RateLimited => Err(format!("duckduckgo: {}", SearchError::Blocked("rate limited".into()))),
            Gate::Wait(wait) => {
                tokio::time::sleep(wait).await;
                if let Some((left, reason)) = self.ddg_update(|path| ddg_state::cooling(path, ddg_state::now_ms())) {
                    Err(format!(
                        "duckduckgo: skipped, cooling down {} more min after: {reason}",
                        minutes(left)
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Runs `op` on the `DuckDuckGo` state file, one caller at a time in this process.
    fn ddg_update<T>(&self, op: impl FnOnce(&Path) -> T) -> T {
        let _held = lock(&self.ddg_lock);
        op(&self.ddg_state)
    }

    fn remember(
        &self,
        key: (String, String),
        provider: Provider,
        hits: Vec<Hit>,
        notice: Option<&'static str>,
    ) -> Found {
        let found = Found {
            engine: provider.id().to_owned(),
            hits,
            cached: false,
            notice,
            failed: Vec::new(),
        };
        let mut cache = lock(&self.cache);
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
        cache.insert(key, (Instant::now(), found.clone()));
        found
    }

    /// The search log line of a finished `web_search`: the query length, the phrasings, the results shown, the backends.
    fn log_search(&self, args: &SearchArgs, outcome: &str, out: &ToolOutput, started: Instant) {
        let details = out.details.as_ref().unwrap_or(&Value::Null);
        let count = |key: &str| details.get(key).and_then(Value::as_array).map_or(0, Vec::len);
        let fields = json!({
            "query_len": args.label().chars().count(),
            "queries": args.terms().len(),
            "results": count("hits") + count("repos"),
            "backends": backends(details),
            "failures": failure_kinds(details),
        });
        log::write(
            self.log_dir.as_deref(),
            "web_search",
            &mode_name(args.mode),
            outcome,
            started,
            fields,
        );
    }

    async fn search(&self, args: &SearchArgs, cancel: &CancelToken, started: Instant) -> ToolOutput {
        let max = args.max_results.unwrap_or(DEFAULT_MAX_RESULTS).clamp(1, 30);
        match args.mode {
            Mode::Web => {
                let found = self.web_many(&args.terms(), args.recency).await;
                hits_output(&self.store, &args.label(), max, found, started)
            }
            Mode::Answer => self.answer(&args.label(), max, cancel, started).await,
            Mode::Repos => self.repos(&args.label(), max, cancel, started).await,
        }
    }

    async fn answer(&self, query: &str, max: usize, cancel: &CancelToken, started: Instant) -> ToolOutput {
        let err = match self.gemini.ask(query, cancel).await {
            Ok(a) => {
                let cached = if a.cached { ", cached" } else { "" };
                let text = format!(
                    "{}\n\n(gemini, {:.1} s{cached})",
                    with_sources(&a.text, &a.sources),
                    a.secs
                );
                let details =
                    json!({"mode": "answer", "query": query, "engine": "gemini", "secs": a.secs, "cached": a.cached});
                return ToolOutput::text(text).with_details(details);
            }
            Err(e) => e.to_string(),
        };
        let mut out = hits_output(&self.store, query, max, self.web(query).await, started);
        if let Some(text) = out.content.first_mut() {
            *text = spidair_types::ContentBlock::text(format!(
                "Gemini failed ({err}); web results instead.\n\n{}",
                text_of(text)
            ));
        }
        set_detail(&mut out, "mode", json!("answer"));
        set_detail(&mut out, "geminiError", json!(err));
        out
    }

    async fn repos(&self, query: &str, max: usize, cancel: &CancelToken, started: Instant) -> ToolOutput {
        let gemini_failure = match self.gemini.ask(&repos_prompt(query), cancel).await {
            Ok(answer) => {
                let repos = parse_repos(&answer.text);
                if !repos.is_empty() {
                    let how = format!(
                        "gemini, {:.1} s{}",
                        answer.secs,
                        if answer.cached { ", cached" } else { "" }
                    );
                    return repos_output(query, &repos[..repos.len().min(max)], "gemini", &how, None);
                }
                "gemini: no repositories in the answer".to_owned()
            }
            Err(e) => format!("gemini: {e}"),
        };
        let mut failures = vec![gemini_failure];
        match self.web_many(&[format!("site:github.com {query}")], None).await {
            Ok(found) => {
                let repos = github_repos(&found.hits);
                if !repos.is_empty() {
                    let how = format!(
                        "{} via web search, {:.1} s; {}",
                        found.engine.as_str(),
                        secs(started),
                        failures[0]
                    );
                    return repos_output(
                        query,
                        &repos[..repos.len().min(max)],
                        found.engine.as_str(),
                        &how,
                        found.notice,
                    );
                }
                failures.push(format!("{}: no github.com/<owner>/<repo> hits", found.engine.as_str()));
            }
            Err(more) => failures.extend(more),
        }
        ToolOutput::error(format!(
            "web_search found no repositories for \"{query}\": {}",
            failures.join("; ")
        ))
        .with_details(json!({"mode": "repos", "query": query, "failures": failures, "secs": secs(started)}))
    }
}

fn secs(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 10.0).round() / 10.0
}

/// Whether `url` names this machine's local browser search server.
fn is_local(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1"))
}

/// The port `url` names, if it names one.
fn port_of(url: &str) -> Option<u16> {
    Url::parse(url).ok()?.port()
}

/// The port the local browser search server advertises in `dir`, when the file is there and names a usable port.
fn advertised_port(dir: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(dir.join(PORT_FILE)).ok()?;
    let info: Value = serde_json::from_str(&text).ok()?;
    u16::try_from(info.get("port")?.as_u64()?).ok().filter(|port| *port > 0)
}

fn text_of(block: &spidair_types::ContentBlock) -> String {
    spidair_types::blocks_text(std::slice::from_ref(block))
}

fn set_detail(out: &mut ToolOutput, key: &str, value: Value) {
    if let Some(Value::Object(details)) = &mut out.details {
        details.insert(key.to_owned(), value);
    }
}

/// The hits as a numbered `title / url / snippet` list; each item starts with a newline.
fn numbered(hits: &[Hit]) -> String {
    let mut text = String::new();
    for (i, hit) in hits.iter().enumerate() {
        let day = hit
            .published
            .as_deref()
            .map_or_else(String::new, |day| format!(" ({day})"));
        let _ = write!(text, "\n{}. {}{day}\n{}\n{}\n", i + 1, hit.title, hit.url, hit.snippet);
    }
    text
}

/// The hits of several searches, merged: round by round (the first hit of each search, then the second, and so on),
/// each URL once. Cached only when every search was. The engines that answered are named together.
fn merge_found(found: &[Found], failed: Vec<String>) -> Found {
    let mut engines: Vec<&str> = Vec::new();
    for f in found {
        if !engines.contains(&f.engine.as_str()) {
            engines.push(&f.engine);
        }
    }
    let rounds = found.iter().map(|f| f.hits.len()).max().unwrap_or(0);
    let mut hits: Vec<Hit> = Vec::new();
    for round in 0..rounds {
        for hit in found.iter().filter_map(|f| f.hits.get(round)) {
            if !hits.iter().any(|kept| kept.url == hit.url) {
                hits.push(hit.clone());
            }
        }
    }
    Found {
        engine: engines.join(", "),
        hits,
        cached: found.iter().all(|f| f.cached),
        notice: found.iter().find_map(|f| f.notice),
        failed,
    }
}

/// Numbered `title / url / snippet` lists, or the reason each engine failed. The whole result is stored for
/// `get_search_content`; the reply shows the first `max` hits.
fn hits_output(
    store: &Store,
    query: &str,
    max: usize,
    found: Result<Found, Vec<String>>,
    started: Instant,
) -> ToolOutput {
    let secs = secs(started);
    let found = match found {
        Ok(found) => found,
        Err(failures) => {
            return ToolOutput::error(format!(
                "web_search found nothing for \"{query}\": {}",
                failures.join("; ")
            ))
            .with_details(json!({"mode": "web", "query": query, "failures": failures, "secs": secs}));
        }
    };
    let id = store.insert(Stored {
        kind: Kind::Search,
        title: query.to_owned(),
        url: None,
        text: format!("# web search: {query}\n{}", numbered(&found.hits).trim_end()),
    });
    let hits = &found.hits[..found.hits.len().min(max)];
    let cached = if found.cached { ", cached" } else { "" };
    let missed = if found.failed.is_empty() {
        String::new()
    } else {
        format!("\n\nNo results for {}", found.failed.join("; "))
    };
    let notice = found.notice.map_or_else(String::new, |notice| format!("\n\n{notice}"));
    let text = format!(
        "Results for \"{query}\" ({}{cached}, {secs:.1} s):\n{}\n\n{}{missed}{notice}",
        found.engine.as_str(),
        numbered(hits).trim_end(),
        store::note(&id)
    );
    ToolOutput::text(text).with_details(json!({
        "mode": "web", "query": query, "engine": found.engine.as_str(), "cached": found.cached, "secs": secs, "hits": hits,
        "responseId": id, "failed": found.failed,
    }))
}

fn repos_output(query: &str, repos: &[Repo], engine: &str, how: &str, notice: Option<&str>) -> ToolOutput {
    let mut text = format!("Repositories for \"{query}\" ({how}):\n");
    for repo in repos {
        let _ = write!(text, "\n- {} - {} - {}", repo.name, repo.url, repo.line);
    }
    if let Some(notice) = notice {
        let _ = write!(text, "\n\n{notice}");
    }
    let list: Vec<Value> = repos
        .iter()
        .map(|r| json!({"name": r.name, "url": r.url, "line": r.line}))
        .collect();
    ToolOutput::text(text).with_details(json!({"mode": "repos", "query": query, "engine": engine, "repos": list}))
}

/// The repositories github.com hits point into, without duplicates.
fn github_repos(hits: &[Hit]) -> Vec<Repo> {
    let mut repos: Vec<Repo> = Vec::new();
    for repo in hits.iter().filter_map(github_repo) {
        if !repos.iter().any(|r| r.url == repo.url) {
            repos.push(repo);
        }
    }
    repos
}

/// The repository a github.com hit points into (`github.com/<owner>/<repo>[/...]`).
fn github_repo(hit: &Hit) -> Option<Repo> {
    let url = Url::parse(&hit.url).ok()?;
    if !matches!(url.host_str(), Some("github.com" | "www.github.com")) {
        return None;
    }
    let mut segments = url.path_segments()?.filter(|s| !s.is_empty());
    let owner = segments.next()?;
    let repo = segments.next()?.trim_end_matches(".git");
    if repo.is_empty() || NOT_OWNERS.contains(&owner.to_ascii_lowercase().as_str()) {
        return None;
    }
    let name = format!("{owner}/{repo}");
    let source = if hit.snippet.trim().is_empty() {
        &hit.title
    } else {
        &hit.snippet
    };
    let source = source.trim();
    let sentence = source.find(". ").map_or(source, |end| &source[..=end]);
    Some(Repo {
        url: format!("https://github.com/{name}"),
        line: sentence.chars().take(200).collect(),
        name,
    })
}

/// How recent a web search's pages must be (`recency`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Recency {
    Day,
    Week,
    Month,
    Year,
}

impl Recency {
    /// `SearXNG`'s `time_range`. `SearXNG` has no week, so a week is asked as a month and cut back by [`keep_week`].
    fn searxng_range(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week | Self::Month => "month",
            Self::Year => "year",
        }
    }

    /// `DuckDuckGo`'s `df`: its week is a week.
    fn ddg_code(self) -> &'static str {
        match self {
            Self::Day => "d",
            Self::Week => "w",
            Self::Month => "m",
            Self::Year => "y",
        }
    }
}

/// Seconds since the Unix epoch now (0 before it).
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The UTC calendar day of `secs` since the Unix epoch, as `YYYY-MM-DD` (civil-from-days, H. Hinnant's algorithm).
fn utc_day(secs: u64) -> String {
    let z = i64::try_from(secs / 86_400).unwrap_or(i64::MAX) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Drops the hits of a week search that were published more than seven days before `now`. A hit without a day stays.
fn keep_week(hits: &mut Vec<Hit>, now: u64) {
    let cutoff = utc_day(now.saturating_sub(7 * 86_400));
    hits.retain(|hit| hit.published.as_deref().is_none_or(|day| day >= cutoff.as_str()));
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Web,
    Answer,
    Repos,
}

#[derive(Debug, Deserialize)]
struct SearchArgs {
    query: Option<String>,
    queries: Option<Vec<String>>,
    #[serde(default)]
    mode: Mode,
    max_results: Option<usize>,
    /// Web mode only: pages published within this window.
    recency: Option<Recency>,
}

impl SearchArgs {
    /// The phrasings to search: `query`, or `queries`.
    fn terms(&self) -> Vec<String> {
        match (&self.query, &self.queries) {
            (Some(query), _) => vec![query.clone()],
            (None, Some(queries)) => queries.clone(),
            (None, None) => Vec::new(),
        }
    }

    /// The phrasings as one line, for the receipt, the log and the result header.
    fn label(&self) -> String {
        self.terms().join("; ")
    }

    /// The first problem with the arguments: one of `query` or `queries`, non-empty; `queries` in web mode only.
    fn check(&self) -> Result<(), String> {
        match (&self.query, &self.queries) {
            (Some(_), Some(_)) => Err("give query or queries, not both".to_owned()),
            (None, None) => Err("give query (one search) or queries (2 to 5 searches)".to_owned()),
            (Some(query), None) if query.trim().is_empty() => Err("query is empty".to_owned()),
            (None, Some(_)) if !matches!(self.mode, Mode::Web) => {
                Err("queries is for web mode; answer and repos take one query".to_owned())
            }
            (None, Some(queries)) if !(1..=MAX_QUERIES).contains(&queries.len()) => Err(format!(
                "queries takes 1 to {MAX_QUERIES} phrasings, not {}",
                queries.len()
            )),
            (None, Some(queries)) if queries.iter().any(|q| q.trim().is_empty()) => {
                Err("queries has an empty phrasing".to_owned())
            }
            _ => Ok(()),
        }
    }
}

struct WebSearch(Arc<Shared>);

impl WebSearch {
    fn start(&self, args: Value) -> ToolOutcome {
        let args: SearchArgs = match parse_args("web_search", args) {
            Ok(args) => args,
            Err(out) => return ToolOutcome::Done(out),
        };
        if let Err(problem) = args.check() {
            return ToolOutcome::Done(error("web_search", problem));
        }
        if args.recency.is_some() && !matches!(args.mode, Mode::Web) {
            return ToolOutcome::Done(error("web_search", "recency is for web mode"));
        }
        let (mut job, done) = Job::new("");
        job.receipt = format!(
            "web_search {}: searching \"{}\" (mode {}); the result arrives as a message, keep working",
            job.id,
            args.label(),
            mode_name(args.mode)
        );
        tokio::spawn(run_job(Arc::clone(&self.0), args, done));
        ToolOutcome::Pending(job)
    }
}

async fn run_job(shared: Arc<Shared>, args: SearchArgs, done: JobCompleter) {
    let started = Instant::now();
    let (out, outcome) = tokio::select! {
        () = done.cancel.cancelled() => (
            ToolOutput::error(format!("web_search \"{}\" cancelled", args.label())),
            "cancelled",
        ),
        out = shared.search(&args, &done.cancel, started) => {
            let outcome = if out.is_error { "error" } else { "ok" };
            (out, outcome)
        }
    };
    shared.log_search(&args, outcome, &out, started);
    done.complete(out);
}

/// The error kind named in a failure segment.
fn failure_outcome(segment: &str) -> &'static str {
    if segment.contains("blocked") || segment.contains("cooling down") {
        "blocked"
    } else if segment.contains("timed out") || segment.contains("timeout") {
        "timeout"
    } else if segment.contains("cancelled") {
        "cancelled"
    } else {
        "error"
    }
}

/// One provider's failures in a raw failure line, from its `provider:` prefix.
fn provider_failures(raw: &str, provider: &str) -> Vec<(String, &'static str)> {
    let prefix = format!("{provider}:");
    raw.match_indices(&prefix)
        .filter(|(at, _)| {
            raw[..*at]
                .chars()
                .next_back()
                .is_none_or(|c| c == '"' || c == '(' || c == ';' || c == ' ')
        })
        .map(|(at, _)| {
            let rest = &raw[at + prefix.len()..];
            let segment = rest.split("; ").next().unwrap_or(rest);
            (provider.to_owned(), failure_outcome(segment))
        })
        .collect()
}

/// Every failure of a search's details as `(provider, outcome)`, from the provider prefix and the error kind only,
/// never the message or the query text.
fn failure_pairs(details: &Value) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    let failures = details.get("failures").and_then(Value::as_array);
    for pair in failures
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(|raw| {
            BACKENDS
                .iter()
                .flat_map(move |provider| provider_failures(raw, provider))
        })
    {
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
    out
}

/// The failures for the search log: provider and error kind only.
fn failure_kinds(details: &Value) -> Vec<Value> {
    failure_pairs(details)
        .into_iter()
        .map(|(provider, outcome)| json!({"provider": provider, "outcome": outcome}))
        .collect()
}

/// The engines named in a search's details: the one that answered, and those in its failures (`searxng: ...`).
/// Duplicates are dropped; a repos search that answered from web hits does not name Gemini's failure.
fn backends(details: &Value) -> Vec<&'static str> {
    let mut named: Vec<String> = Vec::new();
    if details.get("geminiError").is_some() {
        named.push("gemini".to_owned());
    }
    named.extend(failure_pairs(details).into_iter().map(|(provider, _)| provider));
    named.extend(details.get("engine").and_then(Value::as_str).map(str::to_owned));
    BACKENDS.into_iter().filter(|b| named.iter().any(|n| n == b)).collect()
}

impl WebSearch {
    /// The description the model sees: which providers the search uses now, and what Parallel means for privacy.
    fn description(&self) -> String {
        let mut text = format!(
            "Search the web in the background, through {} (in this order; a provider turned off in the settings is not \
             called).",
            self.0
                .providers
                .iter()
                .map(|provider| provider.id())
                .collect::<Vec<_>>()
                .join(", then ")
        );
        if self.0.providers.contains(&Provider::Parallel) {
            text.push(' ');
            text.push_str(parallel::WARNING);
        }
        text.push_str(
            " A search that ends within about 1.5 s (most web searches) returns its result directly; a slower one \
             (answer mode, a slow provider) returns a job receipt, and its result arrives later as a message, so keep \
             working meanwhile. Modes: web (titles, URLs, snippets; default), answer (a written answer from Gemini), \
             repos (GitHub repositories that solve the problem in query). In web mode, queries (2 to 5 phrasings) search \
             several angles at once and merge the hits. It waits for nothing; gemini_answer, when offered, is the same \
             answer in the foreground (use it when you need the answer before going on).",
        );
        text
    }
}

impl Tool for WebSearch {
    fn definition(&self) -> ToolDef {
        def(
            "web_search",
            &self.description(),
            json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to search for (for repos: the problem to solve)."},
                    "queries": {
                        "type": "array",
                        "items": {"type": "string"},
                        "minItems": 1,
                        "maxItems": MAX_QUERIES,
                        "description": "Web mode only: several phrasings of one question, one per angle. They are searched together and the hits merged; give query or queries, not both."
                    },
                    "recency": {
                        "type": "string", "enum": ["day", "week", "month", "year"],
                        "description": "Web mode: only pages published in the last day, week, month or year, where the engine can filter by date. Operators in query (site:, filetype:, quotes, -word) are passed to the engines as written."
                    },
                    "mode": {"type": "string", "enum": ["web", "answer", "repos"], "description": "Default web."},
                    "max_results": {"type": "integer", "minimum": 1, "maximum": 30, "description": "Default 8."}
                },
                "additionalProperties": false
            }),
        )
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        _ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        ready(self.start(args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use wiremock::matchers::{method, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const RESULTS: &str = include_str!("../tests/fixtures/ddg-results.html");
    const ANOMALY: &str = include_str!("../tests/fixtures/ddg-anomaly.html");

    /// A `Shared` whose `DuckDuckGo` state lives in `dir`.
    fn shared(searxng: &MockServer, ddg: &MockServer, dir: &Path) -> Shared {
        shared_at(&searxng.uri(), &ddg.uri(), dir)
    }

    /// A `Shared` for the `SearXNG` and `DuckDuckGo` addresses, whose state lives in `dir`.
    fn shared_at(searxng_url: &str, ddg_url: &str, dir: &Path) -> Shared {
        let cfg = SearchConfig {
            searxng_url: searxng_url.to_owned(),
            searxng_fallback_url: None,
            searxng_headers: Vec::new(),
            agent_dir: dir.to_path_buf(),
            gemini_tabs: 1,
            browser: Some(PathBuf::from("/nonexistent/chrome")),
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: Duration::from_secs(30),
            providers: crate::DEFAULT_PROVIDERS.to_vec(),
        };
        let mut shared = Shared::new(cfg, ddg_url);
        shared.searxng_timeout = Duration::from_millis(300);
        shared
    }

    async fn mock(server: &MockServer, verb: &str, resp: ResponseTemplate, times: u64) {
        Mock::given(method(verb))
            .respond_with(resp)
            .expect(times)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn empty_searxng_falls_to_duckduckgo_and_results_are_cached() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        mock(
            &searxng,
            "GET",
            ResponseTemplate::new(200).set_body_json(json!({"results": []})),
            1,
        )
        .await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 1).await;
        let shared = shared(&searxng, &ddg, dir.path());
        let found = shared.web("rust md").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits.len(), found.cached),
            ("duckduckgo", 3, false)
        );
        let again = shared.web("rust md").await.unwrap();
        assert_eq!(
            (again.engine.as_str(), again.hits, again.cached),
            ("duckduckgo", found.hits, true)
        );
    }

    /// The JSON body Parallel's MCP server answers a `web_search` call with, as server-sent events.
    fn parallel_answer(title: &str) -> String {
        let payload = json!({"search_id": "search_1", "results": [
            {"url": "https://example.com/p", "title": title, "excerpts": ["an excerpt"]},
        ]});
        let message = json!({"jsonrpc": "2.0", "id": 1, "result": {
            "content": [{"type": "text", "text": payload.to_string()}],
            "structuredContent": {"results": payload["results"]},
            "isError": false,
        }});
        format!("event: message\ndata: {message}\n\n")
    }

    #[tokio::test]
    async fn a_provider_turned_off_is_never_called() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        // SearXNG would answer, but it is not enabled: DuckDuckGo answers and SearXNG is asked nothing.
        mock(
            &searxng,
            "GET",
            ResponseTemplate::new(200).set_body_json(json!({"results": [{"title": "s", "url": "https://s.example"}]})),
            0,
        )
        .await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 1).await;
        let mut shared = shared(&searxng, &ddg, dir.path());
        shared.providers = vec![Provider::DuckDuckGo];
        let found = shared.web("rust md").await.unwrap();
        assert_eq!((found.engine.as_str(), found.hits.len()), ("duckduckgo", 3));
        // The cache answers the same query again, so the mock's one call still holds.
        assert!(shared.web("rust md").await.unwrap().cached);
        assert_eq!(searxng.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn a_turned_off_provider_is_absent_from_the_chain_and_the_failures() {
        let dir = tempfile::tempdir().unwrap();
        let dead = format!("http://127.0.0.1:{}", dead_port());
        let shared = {
            let mut shared = shared_at(&dead, &dead, dir.path());
            shared.providers = vec![Provider::Searxng];
            shared
        };
        let failures = shared.web("q").await.unwrap_err();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].starts_with("searxng: "), "{failures:?}");
        assert_eq!(shared.chain(), "searxng");
    }

    #[tokio::test]
    async fn parallel_answers_when_it_is_on_and_warns_on_its_first_search() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg, parallel) = (
            MockServer::start().await,
            MockServer::start().await,
            MockServer::start().await,
        );
        mock(
            &searxng,
            "GET",
            ResponseTemplate::new(200).set_body_json(json!({"results": []})),
            2,
        )
        .await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 0).await;
        mock(
            &parallel,
            "POST",
            ResponseTemplate::new(200).set_body_string(parallel_answer("P")),
            2,
        )
        .await;
        let mut shared = shared(&searxng, &ddg, dir.path());
        shared.providers = vec![Provider::Searxng, Provider::Parallel];
        shared.parallel_url = parallel.uri();

        let found = shared.web("first").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits[0].title.as_str()),
            ("parallel-mcp", "P")
        );
        assert_eq!(found.notice, Some(parallel::WARNING));
        let out = hits_output(&shared.store, "first", 8, Ok(found), Instant::now());
        assert!(text_of(&out.content[0]).ends_with(parallel::WARNING));
        assert_eq!(out.details.as_ref().unwrap()["engine"], "parallel-mcp");

        // The next search it answers says it once only.
        let again = shared.web("second").await.unwrap();
        assert_eq!(again.notice, None);
        let out = hits_output(&shared.store, "second", 8, Ok(again), Instant::now());
        assert!(!text_of(&out.content[0]).contains(parallel::WARNING));
        assert_eq!(ddg.received_requests().await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn the_description_names_the_enabled_providers() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let mut with_parallel = shared(&searxng, &ddg, dir.path());
        with_parallel.providers = vec![Provider::DuckDuckGo, Provider::Parallel];
        let tool = WebSearch(Arc::new(with_parallel));
        let description = tool.definition().description;
        assert!(
            description.starts_with("Search the web in the background, through duckduckgo, then parallel-mcp"),
            "{description}"
        );
        assert!(description.contains(parallel::WARNING), "{description}");

        let tool = WebSearch(Arc::new(shared(&searxng, &ddg, dir.path())));
        let description = tool.definition().description;
        assert!(
            description.contains("through searxng, then duckduckgo"),
            "{description}"
        );
        assert!(!description.contains(parallel::WARNING), "{description}");
    }

    #[tokio::test]
    async fn slow_searxng_times_out_to_duckduckgo() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(3));
        mock(&searxng, "GET", slow, 1).await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 1).await;
        let shared = shared(&searxng, &ddg, dir.path());
        let out = hits_output(&shared.store, "q", 2, shared.web("q").await, Instant::now());
        let text = text_of(&out.content[0]);
        assert!(text.starts_with("Results for \"q\" (duckduckgo, "), "{text}");
        assert!(text.contains("\n2. html2md"), "{text}");
        assert!(!text.contains("\n3. "), "{text}");
        assert_eq!(out.details.unwrap()["hits"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_restarted_local_search_server_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let ddg = MockServer::start().await;
        // The local search server the harness learned at startup (standalone so dropping it stops it).
        let older = MockServer::builder().start().await;
        let older_uri = older.uri();
        let older_addr = *older.address();
        one_hit(&older, "older").await;
        advertise(dir.path(), port_of(&older_uri).unwrap());
        let shared = shared_at(&older_uri, &ddg.uri(), dir.path());
        assert_eq!(shared.web("rust").await.unwrap().hits[0].title, "older");

        // It stopped, and came back on another port: the next search follows the advertised address.
        let newer = MockServer::builder().start().await;
        assert_ne!(
            port_of(&older_uri),
            port_of(&newer.uri()),
            "the new server is on another port"
        );
        one_hit(&newer, "newer").await;
        drop(older);
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::net::TcpStream::connect_timeout(&older_addr, Duration::from_millis(50)).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the stopped server still accepts connections"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        advertise(dir.path(), port_of(&newer.uri()).unwrap());
        // A fresh client, as a later process or after an idle close: the old connection is gone.
        let shared = shared_at(&older_uri, &ddg.uri(), dir.path());
        let found = shared.web("markdown").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits[0].title.as_str()),
            ("searxng", "newer")
        );
    }

    /// The old port does not refuse in time, as a closed port on Windows under a short timeout.
    #[tokio::test]
    async fn a_local_server_that_moved_is_followed_when_the_old_port_only_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let (older, newer, ddg) = (
            MockServer::start().await,
            MockServer::start().await,
            MockServer::start().await,
        );
        let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(3));
        mock(&older, "GET", slow, 1).await;
        one_hit(&newer, "newer").await;
        advertise(dir.path(), port_of(&newer.uri()).unwrap());
        let shared = shared_at(&older.uri(), &ddg.uri(), dir.path());
        let found = shared.web("markdown").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits[0].title.as_str()),
            ("searxng", "newer")
        );
    }

    /// A `Shared` at `searxng_url` whose `web-search.json` names `fallback` (the real `SearXNG`).
    fn shared_with_fallback(searxng_url: &str, fallback: &str, ddg_url: &str, dir: &Path) -> Shared {
        let cfg = SearchConfig {
            searxng_url: searxng_url.to_owned(),
            searxng_fallback_url: Some(fallback.to_owned()),
            searxng_headers: Vec::new(),
            agent_dir: dir.to_path_buf(),
            gemini_tabs: 1,
            browser: Some(PathBuf::from("/nonexistent/chrome")),
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: Duration::from_secs(30),
            providers: crate::DEFAULT_PROVIDERS.to_vec(),
        };
        let shared = Shared::new(cfg, ddg_url);
        // The config's timeout, not the 300 ms of the tests above: a closed local port fails at the OS's connect
        // timeout (about two seconds on Windows, at once on Linux). A shorter request timeout reports that as
        // `timed out`, which is not retried, so the fallback is never reached.
        shared
    }

    #[tokio::test]
    async fn a_stale_local_port_falls_back_to_the_real_searxng() {
        let dir = tempfile::tempdir().unwrap();
        let ddg = MockServer::start().await;
        let fallback = MockServer::start().await;
        one_hit(&fallback, "real").await;
        // The local browser search server's fixed port, with nothing behind it: what a dead server leaves in
        // web-search.json.
        let dead = format!("http://127.0.0.1:{}", dead_port());
        let shared = shared_with_fallback(&dead, &fallback.uri(), &ddg.uri(), dir.path());
        let found = shared.web("markdown").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits[0].title.as_str()),
            ("searxng", "real")
        );
        assert_eq!(
            ddg.received_requests().await.unwrap().len(),
            0,
            "no keyless fallback needed"
        );
    }

    #[tokio::test]
    async fn the_fallback_is_not_asked_while_the_local_server_answers() {
        let dir = tempfile::tempdir().unwrap();
        let ddg = MockServer::start().await;
        let local = MockServer::start().await;
        one_hit(&local, "local").await;
        let fallback = MockServer::start().await;
        mock(
            &fallback,
            "GET",
            ResponseTemplate::new(200)
                .set_body_json(json!({"results": [{"title": "real", "url": "https://real.example"}]})),
            0,
        )
        .await;
        let shared = shared_with_fallback(&local.uri(), &fallback.uri(), &ddg.uri(), dir.path());
        let found = shared.web("markdown").await.unwrap();
        assert_eq!(found.hits[0].title, "local");
    }

    #[tokio::test]
    async fn no_fallback_is_kept_for_a_remote_searxng() {
        // `searxngFallbackUrl` only stands in for a local browser search server: a real base URL replaces it.
        let dir = tempfile::tempdir().unwrap();
        let shared = shared_with_fallback(
            "https://search.example.test",
            "https://other.example",
            "http://127.0.0.1:1",
            dir.path(),
        );
        assert_eq!(shared.searxng_fallback_url, None);
    }

    #[tokio::test]
    async fn every_backend_refusing_fails_fast_naming_each() {
        let dir = tempfile::tempdir().unwrap();
        let dead = format!("http://127.0.0.1:{}", dead_port());
        let shared = shared_at(&dead, &dead, dir.path());
        let started = Instant::now();
        let failures = shared.web("q").await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(
            answered_nothing(&failures[0], "searxng", "unreachable: "),
            "{failures:?}"
        );
        assert!(answered_nothing(&failures[1], "duckduckgo", "http: "), "{failures:?}");
        let out = hits_output(&shared.store, "q", 8, Err(failures), Instant::now());
        let text = text_of(&out.content[0]);
        assert!(answered_nothing(&text, "searxng", "unreachable: "), "{text}");
        assert!(answered_nothing(&text, "duckduckgo", "http: "), "{text}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    /// Whether the failure behind a backend names it as one nothing answered: a refused connect, or a connect timeout,
    /// which is what Windows reports for a closed local port (it retransmits the SYN for some two seconds first). The
    /// search still fails fast either way, which is what this test is about.
    fn answered_nothing(failures: &str, backend: &str, refusal: &str) -> bool {
        failures.contains(&format!("{backend}: {refusal}")) || failures.contains(&format!("{backend}: timed out"))
    }

    /// A port nothing listens on now (bound, then released).
    fn dead_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    /// The port file of the local browser search server, advertising `port`.
    fn advertise(dir: &Path, port: u16) {
        let file = dir.join("browser-search").join(PORT_FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, json!({"port": port, "pid": std::process::id()}).to_string()).unwrap();
    }

    /// A `SearXNG` that answers every query with one hit titled `title`.
    async fn one_hit(server: &MockServer, title: &str) {
        let body = json!({"results": [{"title": title, "url": "https://example.com/x", "content": "c"}]});
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn blocked_duckduckgo_cools_down_and_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        mock(&searxng, "GET", ResponseTemplate::new(500), 2).await;
        mock(&ddg, "POST", ResponseTemplate::new(202).set_body_string(ANOMALY), 1).await;
        let shared = shared(&searxng, &ddg, dir.path());
        let failures = shared.web("a").await.unwrap_err();
        assert!(failures[0].starts_with("searxng: http: "), "{failures:?}");
        assert_eq!(failures[1], "duckduckgo: blocked (captcha), skipped for 30 min");
        let failures = shared.web("b").await.unwrap_err();
        assert_eq!(
            failures[1],
            "duckduckgo: skipped, cooling down 30 more min after: captcha"
        );
        let out = hits_output(&shared.store, "b", 8, Err(failures), Instant::now());
        assert!(out.is_error);
        assert!(text_of(&out.content[0]).contains("searxng: http: "));
    }

    #[tokio::test]
    async fn repos_fail_names_every_engine() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        mock(
            &searxng,
            "GET",
            ResponseTemplate::new(200).set_body_json(json!({"results": []})),
            1,
        )
        .await;
        mock(&ddg, "POST", ResponseTemplate::new(503), 1).await;
        let out = shared(&searxng, &ddg, dir.path())
            .repos("x", 8, &CancelToken::new(), Instant::now())
            .await;
        let text = text_of(&out.content[0]);
        assert!(out.is_error);
        assert!(text.contains("gemini: "), "{text}");
        assert!(
            text.contains("searxng: no results; duckduckgo: http: HTTP 503"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn repos_from_duckduckgo_without_github_hits() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        mock(&searxng, "GET", ResponseTemplate::new(500), 1).await;
        let page = RESULTS.replace("github.com%2Fletmutex", "gitlab.com%2Fletmutex");
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(page), 1).await;
        let out = shared(&searxng, &ddg, dir.path())
            .repos("x", 8, &CancelToken::new(), Instant::now())
            .await;
        assert!(text_of(&out.content[0]).ends_with("duckduckgo: no github.com/<owner>/<repo> hits"));
    }

    /// The state file of the test's agent dir, after `ddg_state::path`.
    fn state_file(dir: &Path) -> PathBuf {
        ddg_state::path(dir)
    }

    #[tokio::test]
    async fn cooldown_is_persisted_for_the_next_process() {
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let dir = tempfile::tempdir().unwrap();
        mock(&searxng, "GET", ResponseTemplate::new(500), 2).await;
        mock(&ddg, "POST", ResponseTemplate::new(202).set_body_string(ANOMALY), 1).await;
        let first = shared(&searxng, &ddg, dir.path());
        assert!(first.web("a").await.unwrap_err()[1].starts_with("duckduckgo: blocked (captcha)"));
        // A fresh instance on the same agent dir (as another process would be) still refuses to ask DuckDuckGo.
        let second = shared(&searxng, &ddg, dir.path());
        let failures = second.web("b").await.unwrap_err();
        assert_eq!(
            failures[1],
            "duckduckgo: skipped, cooling down 30 more min after: captcha"
        );
        assert!(state_file(dir.path()).exists());
    }

    #[tokio::test]
    async fn corrupt_state_file_is_empty_and_the_search_still_runs() {
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(state_file(dir.path()).parent().unwrap()).unwrap();
        std::fs::write(state_file(dir.path()), "\0 not json").unwrap();
        mock(&searxng, "GET", ResponseTemplate::new(500), 1).await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 1).await;
        let found = shared(&searxng, &ddg, dir.path()).web("rust md").await.unwrap();
        assert_eq!((found.engine.as_str(), found.hits.len()), ("duckduckgo", 3));
    }

    #[tokio::test]
    async fn eleventh_start_in_the_window_fails_fast_across_processes() {
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let dir = tempfile::tempdir().unwrap();
        // Ten starts 10 s apart, ending now: another process spent the window.
        let now = ddg_state::now_ms();
        let mut st = ddg_state::State::default();
        for i in 0..10 {
            st.admit(now - (10 - i) * 10_000);
        }
        ddg_state::save(&state_file(dir.path()), &st);
        mock(&searxng, "GET", ResponseTemplate::new(500), 1).await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 0).await;
        let started = Instant::now();
        let failures = shared(&searxng, &ddg, dir.path()).web("q").await.unwrap_err();
        assert_eq!(failures[1], "duckduckgo: blocked: rate limited");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn second_start_within_the_interval_waits_then_searches() {
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let dir = tempfile::tempdir().unwrap();
        // The last start was 9 s ago: the next one waits about 1 s. The margin is wide so mock-server setup under
        // load (it ran over 50 ms in a loaded gate) cannot use up the wait.
        let mut st = ddg_state::State::default();
        st.admit(ddg_state::now_ms() - 9_000);
        ddg_state::save(&state_file(dir.path()), &st);
        mock(&searxng, "GET", ResponseTemplate::new(500), 1).await;
        mock(&ddg, "POST", ResponseTemplate::new(200).set_body_string(RESULTS), 1).await;
        let started = Instant::now();
        let found = shared(&searxng, &ddg, dir.path()).web("q").await.unwrap();
        assert_eq!(found.engine.as_str(), "duckduckgo");
        assert!(
            started.elapsed() >= Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn utc_days_and_the_week_window() {
        // 2026-12-14 00:00 UTC, and a week before it.
        assert_eq!(utc_day(1_797_206_400), "2026-12-14");
        assert_eq!(utc_day(1_797_206_400 - 86_400), "2026-12-13");
        assert_eq!(utc_day(0), "1970-01-01");
        let hit = |published: Option<&str>| Hit {
            title: "t".into(),
            url: "https://example.com/x".into(),
            snippet: String::new(),
            engine: "searxng".into(),
            published: published.map(str::to_owned),
        };
        let mut hits = vec![
            hit(Some("2026-12-13")),
            hit(Some("2026-12-01")),
            hit(None),
            hit(Some("2026-12-07")),
        ];
        keep_week(&mut hits, 1_797_206_400);
        let kept: Vec<Option<&str>> = hits.iter().map(|h| h.published.as_deref()).collect();
        assert_eq!(kept, [Some("2026-12-13"), None, Some("2026-12-07")]);
    }

    #[tokio::test]
    async fn recency_reaches_searxng_and_duckduckgo() {
        use wiremock::matchers::{body_string_contains, query_param};
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        // SearXNG answers the year search: its time_range is the year's.
        Mock::given(method("GET"))
            .and(query_param("time_range", "year"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "recent", "url": "https://example.com/r", "content": "c", "publishedDate": "2026-12-10"},
            ]})))
            .expect(1)
            .mount(&searxng)
            .await;
        let shared = shared(&searxng, &ddg, dir.path());
        let found = shared.web_within("rust", Some(Recency::Year)).await.unwrap();
        assert_eq!(found.hits[0].published.as_deref(), Some("2026-12-10"));
        // SearXNG has nothing for the week: DuckDuckGo gets the week as its `df`.
        Mock::given(method("GET"))
            .and(query_param("q", "news"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .mount(&searxng)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("df=w"))
            .respond_with(ResponseTemplate::new(200).set_body_string(RESULTS))
            .expect(1)
            .mount(&ddg)
            .await;
        let found = shared.web_within("news", Some(Recency::Week)).await.unwrap();
        assert_eq!(found.engine, "duckduckgo");
    }

    #[test]
    fn backends_are_read_from_the_details() {
        let failed = json!({"failures": ["searxng: no results", "duckduckgo: blocked (captcha), skipped for 30 min"]});
        assert_eq!(backends(&failed), ["searxng", "duckduckgo"]);
        let answer = json!({"engine": "gemini", "mode": "answer"});
        assert_eq!(backends(&answer), ["gemini"]);
        let fallback = json!({"geminiError": "gemini: x", "failures": ["searxng: http: 500"], "engine": "duckduckgo"});
        assert_eq!(backends(&fallback), ["gemini", "searxng", "duckduckgo"]);
        assert_eq!(backends(&json!({"query": "q"})), Vec::<&str>::new());
    }

    #[tokio::test]
    async fn several_phrasings_are_searched_together_and_merged() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        let answers = [
            (
                "alpha",
                json!({"results": [
                    {"title": "a1", "url": "https://a.example/1", "content": "c"},
                    {"title": "shared", "url": "https://example.com/shared", "content": "c"},
                ]}),
            ),
            (
                "beta",
                json!({"results": [
                    {"title": "b1", "url": "https://b.example/1", "content": "c"},
                    {"title": "shared again", "url": "https://example.com/shared", "content": "c"},
                    {"title": "b2", "url": "https://b.example/2", "content": "c"},
                ]}),
            ),
        ];
        for (phrasing, body) in answers {
            Mock::given(method("GET"))
                .and(query_param("q", phrasing))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&searxng)
                .await;
        }
        let shared = shared(&searxng, &ddg, dir.path());
        let found = shared
            .web_many(&["alpha".to_owned(), "beta".to_owned()], None)
            .await
            .unwrap();
        // Round by round, each URL once: the first hit of each phrasing, then the second, and so on.
        let titles: Vec<&str> = found.hits.iter().map(|h| h.title.as_str()).collect();
        assert_eq!(titles, ["a1", "b1", "shared", "b2"]);
        assert_eq!((found.engine.as_str(), found.cached), ("searxng", false));
        assert!(found.failed.is_empty(), "{:?}", found.failed);
    }

    #[tokio::test]
    async fn a_phrasing_nothing_answers_is_named_and_the_others_are_shown() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        Mock::given(method("GET"))
            .and(query_param("q", "alpha"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "a1", "url": "https://a.example/1", "content": "c"},
            ]})))
            .mount(&searxng)
            .await;
        mock(
            &searxng,
            "GET",
            ResponseTemplate::new(200).set_body_json(json!({"results": []})),
            1,
        )
        .await;
        mock(&ddg, "POST", ResponseTemplate::new(503), 1).await;
        let shared = shared(&searxng, &ddg, dir.path());
        let found = shared
            .web_many(&["alpha".to_owned(), "beta".to_owned()], None)
            .await
            .unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.failed.len(), 1, "{:?}", found.failed);
        assert!(
            found.failed[0].starts_with("\"beta\" (searxng: no results"),
            "{:?}",
            found.failed
        );
        let out = hits_output(&shared.store, "alpha; beta", 8, Ok(found), Instant::now());
        assert!(
            text_of(&out.content[0]).contains("No results for \"beta\""),
            "{}",
            text_of(&out.content[0])
        );
    }

    #[test]
    fn queries_need_web_mode_and_one_to_five_phrasings() {
        let check = |args: Value| serde_json::from_value::<SearchArgs>(args).unwrap().check();
        assert!(check(json!({"query": "a"})).is_ok());
        assert!(check(json!({"queries": ["a", "b"]})).is_ok());
        assert!(check(json!({"queries": ["a", "b", "c", "d", "e"]})).is_ok());
        assert!(check(json!({"queries": ["a", "b"], "mode": "web"})).is_ok());
        assert!(
            check(json!({"query": "a", "queries": ["b"]}))
                .unwrap_err()
                .contains("not both")
        );
        assert!(check(json!({})).unwrap_err().contains("give query"));
        assert!(check(json!({"query": "  "})).unwrap_err().contains("empty"));
        assert!(check(json!({"queries": []})).unwrap_err().contains("1 to 5"));
        assert!(
            check(json!({"queries": ["a", "b", "c", "d", "e", "f"]}))
                .unwrap_err()
                .contains("1 to 5")
        );
        assert!(
            check(json!({"queries": ["a", " "]}))
                .unwrap_err()
                .contains("empty phrasing")
        );
        assert!(
            check(json!({"queries": ["a"], "mode": "answer"}))
                .unwrap_err()
                .contains("web mode")
        );
    }

    #[test]
    fn hits_show_their_publication_day() {
        let hit = |title: &str, published: Option<&str>| Hit {
            title: title.into(),
            url: "https://example.com/x".into(),
            snippet: "s".into(),
            engine: "searxng".into(),
            published: published.map(str::to_owned),
        };
        let text = numbered(&[hit("Dated", Some("2026-12-10")), hit("Undated", None)]);
        assert_eq!(
            text,
            "\n1. Dated (2026-12-10)\nhttps://example.com/x\ns\n\n2. Undated\nhttps://example.com/x\ns\n"
        );
    }

    #[test]
    fn github_hits_map_to_repos() {
        let hit = |url: &str, snippet: &str| Hit {
            title: "GitHub - o/r: Title".into(),
            url: url.into(),
            snippet: snippet.into(),
            engine: "searxng".into(),
            published: None,
        };
        let repos = github_repos(&[
            hit("https://github.com/o/r", "Parses ANSI. Fast too."),
            hit("https://github.com/o/r/blob/main/README.md", "dup"),
            hit("https://www.github.com/a/b.git", ""),
            hit("https://github.com/topics/ansi", "topic"),
            hit("https://github.com/solo", "owner only"),
            hit("https://gitlab.com/o/r", "elsewhere"),
            hit("not a url", ""),
        ]);
        let got: Vec<(&str, &str, &str)> = repos
            .iter()
            .map(|r| (r.name.as_str(), r.url.as_str(), r.line.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("o/r", "https://github.com/o/r", "Parses ANSI."),
                ("a/b", "https://github.com/a/b", "GitHub - o/r: Title"),
            ]
        );
    }

    #[test]
    fn failure_kinds_in_the_log_carry_only_provider_and_outcome() {
        let details = json!({"failures": [
            "searxng: error sending request for url (http://gateway.example/search?q=secret+query&format=json): connection refused",
            "duckduckgo: blocked (captcha)"
        ]});
        assert_eq!(
            failure_kinds(&details),
            [
                json!({"provider": "searxng", "outcome": "error"}),
                json!({"provider": "duckduckgo", "outcome": "blocked"})
            ]
        );
        let many = json!({"failures": [
            "\"my private question\" (searxng: http: HTTP 500; duckduckgo: skipped, cooling down 30 more min after: captcha)"
        ]});
        assert_eq!(
            failure_kinds(&many),
            [
                json!({"provider": "searxng", "outcome": "error"}),
                json!({"provider": "duckduckgo", "outcome": "blocked"})
            ]
        );
        assert_eq!(backends(&many), ["searxng", "duckduckgo"]);
    }
    #[tokio::test]
    async fn a_stale_port_file_does_not_redirect_a_live_local_searxng() {
        let dir = tempfile::tempdir().unwrap();
        let ddg = MockServer::start().await;
        let live = MockServer::start().await;
        one_hit(&live, "live").await;
        advertise(dir.path(), dead_port());
        let shared = shared_at(&live.uri(), &ddg.uri(), dir.path());
        let found = shared.web("rust").await.unwrap();
        assert_eq!(
            (found.engine.as_str(), found.hits[0].title.as_str()),
            ("searxng", "live")
        );
    }

    #[tokio::test]
    async fn a_search_waiting_for_its_slot_does_not_send_after_a_block_lands() {
        let dir = tempfile::tempdir().unwrap();
        let (searxng, ddg) = (MockServer::start().await, MockServer::start().await);
        mock(&searxng, "GET", ResponseTemplate::new(500), 0).await;
        // A start 9 s ago makes the next slot about a second away.
        let mut st = ddg_state::State::default();
        st.admit(ddg_state::now_ms() - 9_100);
        let path = state_file(dir.path());
        ddg_state::save(&path, &st);
        let shared = Arc::new(shared(&searxng, &ddg, dir.path()));
        let waiter = Arc::clone(&shared);
        let task = tokio::spawn(async move { waiter.ddg_pace().await });
        // Wait until the wait has been booked, then record a block while it sleeps.
        let deadline = Instant::now() + Duration::from_secs(2);
        while ddg_state::load(&path).starts_count() < 2 {
            assert!(Instant::now() < deadline, "the slot was never booked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ddg_state::record_block(&path, ddg_state::now_ms(), "captcha");
        let result = task.await.unwrap();
        assert!(result.as_ref().is_err_and(|e| e.contains("cooling down")), "{result:?}");
    }

    #[test]
    fn a_failure_is_logged_under_the_provider_that_names_it_with_its_kind() {
        for (raw, want) in [
            ("searxng: HTTP 500", &["error"][..]),
            ("query \"searxng: blocked\"", &["blocked"]),
            ("all failed (searxng: cooling down for 5 min)", &["blocked"]),
            ("a;searxng: timed out", &["timeout"]),
            ("duckduckgo: down; then searxng: request timeout", &["timeout"]),
            // A host or a longer word that only ends in the name is not the provider.
            ("duckduckgo: no route to http://searxng:8080/", &[]),
            ("mysearxng: blocked", &[]),
        ] {
            let got: Vec<&str> = provider_failures(raw, "searxng")
                .into_iter()
                .map(|(_, kind)| kind)
                .collect();
            assert_eq!(got, want, "{raw}");
        }
    }
}
