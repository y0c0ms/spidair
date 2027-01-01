//! The `fetch_content` tool: one page or a batch of up to [`MAX_FETCH_URLS`] pages, each stored for
//! `get_search_content` under its own responseId. Inline, not a job.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{BoxFuture, CancelToken, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};

use crate::log;
use crate::store::{self, Kind, Store, Stored};
use crate::tool_common::{def, error, mode_name, parse_args};
use crate::{Cidr, SearchError, fetch, github};

const NAME: &str = "fetch_content";
const DEFAULT_MAX_CHARS: usize = 20_000;
/// The most URLs one call takes in `urls`.
const MAX_FETCH_URLS: usize = 10;

#[derive(Debug, Deserialize)]
struct FetchArgs {
    url: Option<String>,
    urls: Option<Vec<String>>,
    #[serde(default)]
    mode: fetch::Mode,
    max_chars: Option<usize>,
}

/// The URLs of a `fetch_content` call, and whether they came as a batch (`urls`). Exactly one of `url` and `urls`.
fn fetch_targets(url: Option<String>, urls: Option<Vec<String>>) -> Result<(Vec<String>, bool), String> {
    match (url, urls) {
        (Some(_), Some(_)) => Err("give url or urls, not both".to_owned()),
        (None, None) => Err(format!("give url (one URL) or urls (1 to {MAX_FETCH_URLS} URLs)")),
        (Some(url), None) => Ok((vec![url], false)),
        (None, Some(urls)) if urls.is_empty() => Err(format!("urls is empty; give 1 to {MAX_FETCH_URLS} URLs")),
        (None, Some(urls)) if urls.len() > MAX_FETCH_URLS => Err(format!(
            "urls has {} entries; at most {MAX_FETCH_URLS} per call",
            urls.len()
        )),
        (None, Some(urls)) => Ok((urls, true)),
    }
}

/// One URL's result: the text shown to the model, its details, whether it was fetched, and its log entry.
struct Fetched {
    text: String,
    details: Value,
    ok: bool,
    target: Value,
}

impl Fetched {
    fn failed(url: &str, e: &SearchError) -> Self {
        Self {
            text: format!("{NAME} {url}: {e}"),
            details: json!({"url": url, "error": e.to_string()}),
            ok: false,
            target: log::target(url, log::error_outcome(e), 0, ""),
        }
    }
}

/// The log entries of a call: one per URL, each with `outcome` (`error`, `cancelled`) and no bytes.
fn uniform_targets(urls: &[String], outcome: &str) -> Vec<Value> {
    urls.iter().map(|u| log::target(u, outcome, 0, "")).collect()
}

/// One line of the search log for a fetch: the URLs asked, how many came back, the bytes, and each URL's host, path
/// and outcome. The outcome is `ok` when any URL came back, else the first failure's.
fn log_fetch(agent_dir: Option<&Path>, mode: fetch::Mode, started: Instant, targets: &[Value]) {
    let ok = targets.iter().filter(|t| t["outcome"] == "ok").count();
    let bytes: u64 = targets.iter().filter_map(|t| t["bytes"].as_u64()).sum();
    let outcome = if ok > 0 {
        "ok"
    } else {
        targets.iter().find_map(|t| t["outcome"].as_str()).unwrap_or("error")
    };
    let fields = json!({"urls": targets.len(), "ok": ok, "bytes": bytes, "targets": targets.to_vec()});
    log::write(agent_dir, NAME, &mode_name(mode), outcome, started, fields);
}

/// The output of a batch: each URL under its own header, failures inline. An error only when every URL failed.
fn batch_output(urls: &[String], results: Vec<Fetched>) -> ToolOutput {
    let n = results.len();
    let failed = results.iter().filter(|r| !r.ok).count();
    let text = urls
        .iter()
        .zip(&results)
        .enumerate()
        .map(|(i, (url, r))| format!("## {}/{n} {url}\n{}", i + 1, r.text))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    let details: Vec<Value> = results.into_iter().map(|r| r.details).collect();
    let out = if failed == n {
        ToolOutput::error(text)
    } else {
        ToolOutput::text(text)
    };
    out.with_details(json!({"results": details, "failed": failed}))
}

/// `fetch_content`: the shared fetch client (built with the SSRF guard), its allowed ranges, and the result store.
pub(crate) struct FetchContent {
    client: Result<reqwest::Client, String>,
    ssrf_allow: Vec<Cidr>,
    store: Arc<Store>,
    github: github::Bases,
    /// The agent dir of the search log; `None` skips logging.
    log_dir: Option<PathBuf>,
}

impl FetchContent {
    pub(crate) fn new(
        client: Result<reqwest::Client, String>,
        ssrf_allow: Vec<Cidr>,
        store: Arc<Store>,
        log_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            client,
            ssrf_allow,
            store,
            github: github::Bases::default(),
            log_dir,
        }
    }

    /// The same tool, reading GitHub from `bases` (tests point it at a mock server).
    #[cfg(test)]
    pub(crate) fn with_bases(mut self, bases: github::Bases) -> Self {
        self.github = bases;
        self
    }

    /// The page for `url`: a GitHub file, issue or pull request in readable mode through [`github`]; anything else
    /// (and every raw-mode fetch, which returns the URL's body as it is) through [`fetch::fetch_page`].
    async fn page(&self, client: &reqwest::Client, url: &str, mode: fetch::Mode) -> Result<fetch::Page, SearchError> {
        match github::parse(url) {
            Some(target) if mode == fetch::Mode::Readable => {
                let fetcher = github::Fetcher {
                    client,
                    allow: &self.ssrf_allow,
                    bases: &self.github,
                };
                fetcher.fetch(url, &target).await
            }
            _ => fetch::fetch_page(client, &self.ssrf_allow, url, mode).await,
        }
    }

    /// Fetches one URL and stores the whole page for `get_search_content`; the text is cut at `max` chars.
    async fn fetch_one(&self, client: &reqwest::Client, url: &str, mode: fetch::Mode, max: usize) -> Fetched {
        let page = match self.page(client, url, mode).await {
            Ok(page) => page,
            Err(e) => return Fetched::failed(url, &e),
        };
        let full = format!("# {}\n{}\n\n{}", page.title, page.url, page.text);
        let cut_note = if page.cut {
            format!(
                "\n\n[the page is larger than {} MiB and was cut]",
                fetch::MAX_BODY >> 20
            )
        } else {
            String::new()
        };
        let total = full.chars().count();
        // The source's own inline cap (a GitHub file) applies on top of max_chars; a larger max_chars cannot lift it.
        let limit = page.inline_limit.map_or(max, |cap| cap.min(max));
        let shown = if total > limit {
            let cut: String = full.chars().take(limit).collect();
            let hint = if limit < max {
                "the file is cut at its inline limit; get_search_content reads the rest by responseId"
            } else {
                "call again with a larger max_chars"
            };
            format!("{cut}\n\n[truncated: {limit} of {total} chars; {hint}]")
        } else {
            full.clone()
        };
        // The whole page is stored, so get_search_content can read past the cut.
        let id = self.store.insert(Stored {
            kind: Kind::Fetch,
            title: page.title.clone(),
            url: Some(page.url.clone()),
            text: full,
        });
        Fetched {
            text: format!("{shown}{cut_note}\n\n{}", store::note(&id)),
            details: json!({
                "url": page.url, "title": page.title, "chars": total, "truncated": total > limit,
                "cut": page.cut, "responseId": id,
            }),
            ok: true,
            target: log::target(url, "ok", page.bytes, &page.mime),
        }
    }

    async fn run(&self, args: Value, cancel: CancelToken) -> spidair_types::Result<ToolOutcome> {
        let args: FetchArgs = match parse_args(NAME, args) {
            Ok(args) => args,
            Err(out) => return Ok(ToolOutcome::Done(out)),
        };
        let started = Instant::now();
        let log_dir = self.log_dir.as_deref();
        let (urls, batch) = match fetch_targets(args.url, args.urls) {
            Ok(targets) => targets,
            Err(e) => return Ok(ToolOutcome::Done(error(NAME, e))),
        };
        let client = match &self.client {
            Ok(client) => client,
            Err(e) => {
                log_fetch(log_dir, args.mode, started, &uniform_targets(&urls, "error"));
                return Ok(ToolOutcome::Done(error(NAME, e)));
            }
        };
        let max = args.max_chars.unwrap_or(DEFAULT_MAX_CHARS).max(1);
        let all = futures::future::join_all(urls.iter().map(|url| self.fetch_one(client, url, args.mode, max)));
        let results = tokio::select! {
            () = cancel.cancelled() => {
                log_fetch(log_dir, args.mode, started, &uniform_targets(&urls, "cancelled"));
                return Err(spidair_types::Error::Aborted);
            }
            results = all => results,
        };
        let targets: Vec<Value> = results.iter().map(|r| r.target.clone()).collect();
        log_fetch(log_dir, args.mode, started, &targets);
        if batch {
            return Ok(ToolOutcome::Done(batch_output(&urls, results)));
        }
        let Some(one) = results.into_iter().next() else {
            return Ok(ToolOutcome::Done(error(NAME, "no result")));
        };
        let out = if one.ok {
            ToolOutput::text(one.text)
        } else {
            ToolOutput::error(one.text)
        };
        Ok(ToolOutcome::Done(out.with_details(one.details)))
    }
}

impl Tool for FetchContent {
    fn definition(&self) -> ToolDef {
        def(
            NAME,
            "Fetch web pages (http or https). Give url for one page, or urls (1 to 10) for several; each is fetched \
                on its own and reported under its own header, and a failure does not stop the others. mode readable \
                (default): the main content as markdown (HTML is reduced to the article, JSON is pretty-printed, PDFs \
                become their text). mode raw: the body exactly as received, for source, JSON or text; binary bodies \
                are refused. Long pages are cut at max_chars; each whole page stays readable with get_search_content, \
                by its responseId.",
            json!({
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "One http or https URL (or use urls)."},
                    "urls": {
                        "type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": MAX_FETCH_URLS,
                        "description": "1 to 10 http or https URLs (or use url)."
                    },
                    "mode": {"type": "string", "enum": ["readable", "raw"], "description": "Default readable."},
                    "max_chars": {"type": "integer", "minimum": 1, "description": "Per URL. Default 20000."}
                },
                "additionalProperties": false
            }),
        )
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(self.run(args, ctx.cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_need_exactly_one_of_url_and_urls() {
        let one = || Some("https://a.test/".to_owned());
        let many = |n: usize| Some((0..n).map(|i| format!("https://a.test/{i}")).collect::<Vec<_>>());
        assert_eq!(
            fetch_targets(one(), None),
            Ok((vec!["https://a.test/".to_owned()], false))
        );
        assert!(fetch_targets(one(), many(1)).unwrap_err().contains("not both"));
        assert!(fetch_targets(None, None).unwrap_err().contains("give url"));
        assert!(fetch_targets(None, Some(Vec::new())).unwrap_err().contains("is empty"));
        assert_eq!(
            fetch_targets(None, many(MAX_FETCH_URLS)).unwrap().0.len(),
            MAX_FETCH_URLS
        );
        let err = fetch_targets(None, many(MAX_FETCH_URLS + 1)).unwrap_err();
        assert_eq!(err, "urls has 11 entries; at most 10 per call");
        assert_eq!(fetch_targets(None, many(2)).map(|(_, batch)| batch), Ok(true));
    }

    use std::str::FromStr;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::github::{Bases, MAX_INLINE_CHARS};
    use crate::store::{Kind, note};

    /// The tool with GitHub read from `server`, and the store it writes to.
    fn github_tool(server: &MockServer) -> (FetchContent, Arc<Store>) {
        let allow = vec![Cidr::from_str("127.0.0.1/32").unwrap()];
        let store = Arc::new(Store::default());
        let bases = Bases {
            api: server.uri(),
            raw: server.uri(),
        };
        let tool = FetchContent::new(
            Ok(crate::ssrf::guarded_client(&allow, |builder| builder).unwrap()),
            allow,
            Arc::clone(&store),
            None,
        )
        .with_bases(bases);
        (tool, store)
    }

    async fn fetch_github(tool: &FetchContent, url: &str, max: usize) -> Fetched {
        let client = tool.client.clone().unwrap();
        tool.fetch_one(&client, url, fetch::Mode::Readable, max).await
    }

    #[tokio::test]
    async fn a_cut_page_says_it_was_cut_in_the_output_and_details() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(vec![b'a'; fetch::MAX_BODY + 1], "text/plain"))
            .mount(&server)
            .await;
        let allow = vec![Cidr::from_str("127.0.0.1/32").unwrap()];
        let tool = FetchContent::new(
            Ok(crate::ssrf::guarded_client(&allow, |builder| builder).unwrap()),
            allow,
            Arc::new(Store::default()),
            None,
        );
        let client = tool.client.clone().unwrap();
        let out = tool
            .fetch_one(&client, &format!("{}/big", server.uri()), fetch::Mode::Raw, 1_000_000)
            .await;
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("larger than 5 MiB and was cut"), "{}", out.text);
        assert_eq!(out.details["cut"], true);
    }

    #[tokio::test]
    async fn github_file_is_stored_whole_under_its_response_id() {
        let server = MockServer::start().await;
        let body = "line of a file\n".repeat(40);
        Mock::given(method("GET"))
            .and(path("/acme/tool/main/notes.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.clone(), "text/plain"))
            .expect(1)
            .mount(&server)
            .await;
        let (tool, store) = github_tool(&server);
        let url = "https://github.com/acme/tool/blob/main/notes.txt";
        let out = fetch_github(&tool, url, 100_000).await;
        assert!(out.ok, "{}", out.text);
        let id = out.details["responseId"].as_str().unwrap();
        assert!(out.text.contains(&note(id)), "{}", out.text);
        let stored = store.get(id).unwrap();
        assert_eq!(stored.kind, Kind::Fetch);
        assert_eq!(stored.url.as_deref(), Some(url));
        assert!(stored.text.starts_with("# acme/tool - notes.txt\n"), "{}", stored.text);
        assert!(stored.text.contains(body.trim_end()), "{}", stored.text);
    }

    #[tokio::test]
    async fn github_file_past_the_inline_limit_is_cut_with_a_note() {
        let server = MockServer::start().await;
        let body = "a".repeat(MAX_INLINE_CHARS + 500);
        Mock::given(method("GET"))
            .and(path("/acme/tool/main/big.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.clone(), "text/plain"))
            .mount(&server)
            .await;
        let (tool, store) = github_tool(&server);
        let out = fetch_github(&tool, "https://github.com/acme/tool/blob/main/big.txt", 1_000_000).await;
        assert!(out.ok, "{}", out.text);
        assert!(out.text.contains("[truncated: 100000 of"), "{}", out.text);
        assert!(out.text.contains("cut at its inline limit"), "{}", out.text);
        assert_eq!(out.details["truncated"], true);
        assert!(out.text.matches('a').count() < body.len(), "the inline text is cut");
        let id = out.details["responseId"].as_str().unwrap();
        assert!(
            store.get(id).unwrap().text.contains(&body),
            "the store keeps the whole file"
        );
    }

    #[tokio::test]
    async fn github_file_under_a_small_max_chars_asks_for_a_larger_one() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/acme/tool/main/small.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("x".repeat(300), "text/plain"))
            .mount(&server)
            .await;
        let (tool, _store) = github_tool(&server);
        let out = fetch_github(&tool, "https://github.com/acme/tool/blob/main/small.txt", 50).await;
        assert!(out.text.contains("call again with a larger max_chars"), "{}", out.text);
    }

    #[tokio::test]
    async fn github_rate_limit_is_a_failed_result() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/repos/acme/tool/issues/1"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let (tool, _store) = github_tool(&server);
        let out = fetch_github(&tool, "https://github.com/acme/tool/issues/1", 20_000).await;
        assert!(!out.ok);
        assert!(out.text.contains("unauthenticated rate limit"), "{}", out.text);
    }

    #[tokio::test]
    async fn a_page_exactly_as_long_as_max_chars_is_not_cut() {
        let server = MockServer::start().await;
        let body = "y".repeat(120);
        Mock::given(method("GET"))
            .and(path("/plain.txt"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.clone(), "text/plain"))
            .mount(&server)
            .await;
        let (tool, _store) = github_tool(&server);
        let url = format!("{}/plain.txt", server.uri());
        let full = format!("# plain.txt\n{url}\n\n{body}");
        let out = fetch_github(&tool, &url, full.chars().count()).await;
        assert!(out.ok, "{}", out.text);
        assert!(!out.text.contains("[truncated"), "{}", out.text);
    }
}
