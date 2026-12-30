//! Keyless `DuckDuckGo` search through its plain HTML endpoint (as Node's `lib/browser-search/engines/duckduckgo.mjs`).
//!
//! Results are `a.result__a` (title, `//duckduckgo.com/l/?uddg=<target>` redirect) and `.result__snippet`. A captcha
//! ("anomaly") or rate limit page is [`SearchError::Blocked`].

use std::time::Duration;

use dom_query::Document;
use reqwest::Url;

use crate::searxng::http_error;
use crate::{Hit, SearchError};

/// The HTML endpoint.
pub(crate) const BASE_URL: &str = "https://html.duckduckgo.com/html/";
/// A current desktop browser; the endpoint refuses obvious bots.
pub(crate) const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/138.0.0.0 Safari/537.36";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Searches `query` at `base_url`.
pub(crate) async fn search(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    df: Option<&str>,
) -> Result<Vec<Hit>, SearchError> {
    let mut form = vec![("q", query), ("b", "")];
    if let Some(df) = df {
        form.push(("df", df));
    }
    let resp = client
        .post(base_url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .form(&form)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| http_error(&e))?;
    let status = resp.status();
    let html = resp.text().await.map_err(|e| http_error(&e))?;
    match parse(&html) {
        Err(SearchError::Parse(_)) if status == 429 || status == 403 => {
            Err(SearchError::Blocked(format!("HTTP {status}")))
        }
        Err(SearchError::Parse(_)) if !status.is_success() => Err(SearchError::Http(format!("HTTP {status}"))),
        other => other,
    }
}

/// The hits of a results page; `Blocked` for a captcha or rate limit page, `Parse` for a page we do not know.
pub(crate) fn parse(html: &str) -> Result<Vec<Hit>, SearchError> {
    let doc = Document::from(html);
    let base = Url::parse(BASE_URL).map_err(|e| SearchError::Parse(e.to_string()))?;
    let mut hits: Vec<Hit> = Vec::new();
    for result in &doc.select(".result") {
        let link = result.select("a.result__a").first();
        let Some(url) = link.attr("href").and_then(|href| target(&base, &href)) else {
            continue;
        };
        let title = clean(&link.text());
        if title.is_empty() || hits.iter().any(|h| h.url == url) {
            continue;
        }
        hits.push(Hit {
            title,
            url,
            snippet: clean(&result.select(".result__snippet").first().text()),
            engine: "duckduckgo".to_owned(),
            published: None,
        });
    }
    if !hits.is_empty() || doc.select(".no-results").exists() {
        return Ok(hits);
    }
    let lower = html.to_lowercase();
    if lower.contains("anomaly-modal") || lower.contains("bots use duckduckgo") {
        return Err(SearchError::Blocked("captcha".to_owned()));
    }
    if lower.contains("too many requests") {
        return Err(SearchError::Blocked("rate limited".to_owned()));
    }
    Err(SearchError::Parse("unrecognized DuckDuckGo page".to_owned()))
}

/// The real target of a result link: decodes the `/l/?uddg=` redirect; `None` for ads, other links into
/// `DuckDuckGo`, and non-http targets.
fn target(base: &Url, href: &str) -> Option<String> {
    let mut url = base.join(href).ok()?;
    if is_ddg(&url) && url.path().starts_with("/l/") {
        let uddg = url.query_pairs().find(|(k, _)| k == "uddg")?.1;
        url = Url::parse(&uddg).ok()?;
    }
    (matches!(url.scheme(), "http" | "https") && !is_ddg(&url)).then(|| url.to_string())
}

fn is_ddg(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|h| h == "duckduckgo.com" || h.ends_with(".duckduckgo.com"))
}

fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const RESULTS: &str = include_str!("../tests/fixtures/ddg-results.html");
    const ANOMALY: &str = include_str!("../tests/fixtures/ddg-anomaly.html");
    const NO_RESULTS: &str = include_str!("../tests/fixtures/ddg-noresults.html");

    #[test]
    fn parses_results_page() {
        let hits = parse(RESULTS).unwrap();
        let urls: Vec<&str> = hits.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/letmutex/htmd",
                "https://docs.rs/html2md/latest/html2md/?search=a&b=2",
                "https://crates.io/crates/mdka",
            ]
        );
        assert_eq!(
            hits[0].title,
            "GitHub - letmutex/htmd: A turndown.js inspired HTML to Markdown converter for Rust"
        );
        assert_eq!(
            hits[0].snippet,
            "A turndown.js inspired HTML to Markdown converter for Rust. Fast and dependency light."
        );
        assert_eq!(hits[1].title, "html2md \u{2014} Rust & HTML");
        assert_eq!(
            hits[1].snippet,
            "Library to convert simple html documents into markdown flavor."
        );
        assert!(hits.iter().all(|h| h.engine == "duckduckgo"));
    }

    #[test]
    fn detects_blocks_and_empty_pages() {
        assert!(matches!(parse(ANOMALY), Err(SearchError::Blocked(r)) if r == "captcha"));
        assert!(matches!(parse("<p>Too Many Requests</p>"), Err(SearchError::Blocked(r)) if r == "rate limited"));
        assert_eq!(parse(NO_RESULTS).unwrap(), []);
        assert!(matches!(parse("<p>hello</p>"), Err(SearchError::Parse(_))));
    }

    #[tokio::test]
    async fn posts_the_form_with_a_browser_agent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("q=rust+md"))
            .respond_with(ResponseTemplate::new(200).set_body_string(RESULTS))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        assert_eq!(search(&client, &server.uri(), "rust md", None).await.unwrap().len(), 3);
        let sent = &server.received_requests().await.unwrap()[0];
        assert_eq!(sent.headers.get("user-agent").unwrap(), USER_AGENT);

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(202).set_body_string(ANOMALY))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(matches!(
            search(&client, &server.uri(), "q", None).await,
            Err(SearchError::Blocked(_))
        ));

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(
            matches!(search(&client, &server.uri(), "q", None).await, Err(SearchError::Blocked(r)) if r == "HTTP 429 Too Many Requests")
        );

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert!(matches!(
            search(&client, &server.uri(), "q", None).await,
            Err(SearchError::Http(_))
        ));
    }

    #[test]
    fn a_bot_check_named_only_by_its_text_is_blocked() {
        assert!(matches!(
            parse("<p>Bots use DuckDuckGo too</p>"),
            Err(SearchError::Blocked(r)) if r == "captcha"
        ));
    }

    #[test]
    fn a_ddg_link_that_is_not_a_redirect_is_no_target_and_others_are_not_decoded() {
        let base = Url::parse(BASE_URL).unwrap();
        assert_eq!(target(&base, "https://duckduckgo.com/about"), None);
        assert_eq!(
            target(&base, "https://example.com/l/?uddg=https%3A%2F%2Fa.test%2Fx").as_deref(),
            Some("https://example.com/l/?uddg=https%3A%2F%2Fa.test%2Fx")
        );
    }

    #[tokio::test]
    async fn a_success_with_an_unknown_page_is_a_parse_error_not_an_http_one() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<p>hello</p>"))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        assert!(matches!(
            search(&client, &server.uri(), "q", None).await,
            Err(SearchError::Parse(_))
        ));
    }
}
