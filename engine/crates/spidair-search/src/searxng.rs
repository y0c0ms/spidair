//! `SearXNG` JSON search (`GET {base}/search?q=..&format=json`).

use std::time::Duration;

use reqwest::header::ACCEPT;
use serde::Deserialize;

use crate::{Hit, SearchError, SearxngHeader};

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    results: Vec<Item>,
    /// `[engine, reason]` pairs of upstream engines that failed.
    #[serde(default)]
    unresponsive_engines: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    /// `2026-12-10T08:30:00` when the engine knows the page's date, else absent or empty.
    #[serde(default, rename = "publishedDate")]
    published_date: Option<String>,
}

/// The calendar day of a `SearXNG` `publishedDate` (`2026-12-10T08:30:00` gives `2026-12-10`); `None` when it does not
/// start with a day.
fn calendar_day(published: &str) -> Option<String> {
    let day = published.get(..10)?;
    let shape_ok = day.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        _ => b.is_ascii_digit(),
    });
    shape_ok.then(|| day.to_owned())
}

/// Searches `query` at `base_url`, giving up after `timeout`, with `headers` on the request (`searxngHeaders` from
/// `web-search.json`; a keyed `SearXNG` needs an `Authorization`). `time_range` (`day`, `month` or `year`) limits the
/// pages to that window when it is given. `Accept: application/json` is sent unless the configured headers set it. No
/// results is `Ok(vec![])`, unless upstream engines failed: then `Unavailable` names them. A request nothing answered
/// is `Unreachable`.
pub(crate) async fn search(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    timeout: Duration,
    headers: &[SearxngHeader],
    time_range: Option<&str>,
) -> Result<Vec<Hit>, SearchError> {
    let url = format!("{}/search", base_url.trim_end_matches('/'));
    let mut params = vec![("q", query), ("format", "json")];
    if let Some(range) = time_range {
        params.push(("time_range", range));
    }
    let mut request = client.get(url).query(&params).timeout(timeout);
    if !headers.iter().any(|header| header.name() == ACCEPT) {
        request = request.header(ACCEPT, "application/json");
    }
    for header in headers {
        request = request.header(header.name().as_str(), header.value().as_bytes());
    }
    let mut resp = send(&request).await?;
    if GATEWAY_RETRY.contains(&resp.status().as_u16()) {
        // A gateway in front of SearXNG answers 502 to 504 while its upstream restarts or stalls: one more try.
        tokio::time::sleep(GATEWAY_PAUSE).await;
        resp = send(&request).await?;
    }
    let resp = resp.error_for_status().map_err(|e| http_error(&e))?;
    let body: Response = resp.json().await.map_err(|e| match http_error(&e) {
        SearchError::Http(msg) => SearchError::Parse(msg),
        other => other,
    })?;
    if body.results.is_empty() && !body.unresponsive_engines.is_empty() {
        let failed: Vec<String> = body
            .unresponsive_engines
            .iter()
            .map(|(engine, reason)| format!("{engine} ({reason})"))
            .collect();
        return Err(SearchError::Unavailable(format!(
            "no results, failing: {}",
            failed.join(", ")
        )));
    }
    Ok(body
        .results
        .into_iter()
        .filter(|item| !item.url.is_empty())
        .map(|item| Hit {
            title: item.title.trim().to_owned(),
            url: item.url,
            snippet: item.content.trim().to_owned(),
            engine: "searxng".to_owned(),
            published: item.published_date.as_deref().and_then(calendar_day),
        })
        .collect())
}

/// Gateway answers that are retried once: the search gateway in front of `SearXNG` answers them while its upstream restarts.
const GATEWAY_RETRY: [u16; 3] = [502, 503, 504];
/// The pause before that retry.
const GATEWAY_PAUSE: Duration = Duration::from_millis(500);

/// One send of `request`: a connect failure is `Unreachable`, other failures are [`http_error`]s. The response's status is
/// the caller's to judge.
async fn send(request: &reqwest::RequestBuilder) -> Result<reqwest::Response, SearchError> {
    let attempt = request
        .try_clone()
        .ok_or_else(|| SearchError::Http("the request cannot be sent twice".to_owned()))?;
    attempt.send().await.map_err(|e| {
        if e.is_connect() {
            SearchError::Unreachable(causes(&e))
        } else {
            http_error(&e)
        }
    })
}

/// A reqwest failure as a [`SearchError`], with its cause chain (`error sending request: connection refused`).
pub(crate) fn http_error(e: &reqwest::Error) -> SearchError {
    if e.is_timeout() {
        return SearchError::Timeout;
    }
    SearchError::Http(causes(e))
}

/// `e` and its causes as one line (`error sending request: tcp connect error: Connection refused`).
pub(crate) fn causes(e: &reqwest::Error) -> String {
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        msg = format!("{msg}: {cause}");
        source = cause.source();
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TIMEOUT: Duration = Duration::from_secs(30);

    async fn run(server: &MockServer, timeout: Duration) -> Result<Vec<Hit>, SearchError> {
        run_with(server, timeout, &[]).await
    }

    async fn run_with(
        server: &MockServer,
        timeout: Duration,
        headers: &[SearxngHeader],
    ) -> Result<Vec<Hit>, SearchError> {
        search(
            &reqwest::Client::new(),
            &format!("{}/", server.uri()),
            "rust md",
            timeout,
            headers,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn a_publication_date_is_kept_as_its_calendar_day() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "dated", "url": "https://a.example/1", "content": "c", "publishedDate": "2026-12-10T08:30:00"},
                {"title": "null", "url": "https://a.example/2", "content": "c", "publishedDate": null},
                {"title": "other form", "url": "https://a.example/3", "content": "c", "publishedDate": "10/12/2026"},
            ]})))
            .mount(&server)
            .await;
        let hits = run(&server, TIMEOUT).await.unwrap();
        let days: Vec<Option<&str>> = hits.iter().map(|h| h.published.as_deref()).collect();
        assert_eq!(days, [Some("2026-12-10"), None, None]);
    }

    #[tokio::test]
    async fn maps_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("q", "rust md"))
            .and(query_param("format", "json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": " htmd ", "url": "https://github.com/letmutex/htmd", "content": "HTML to md", "engine": "bing"},
                {"title": "no url"}
            ]})))
            .expect(1)
            .mount(&server)
            .await;
        let hits = run(&server, TIMEOUT).await.unwrap();
        assert_eq!(
            hits,
            [Hit {
                title: "htmd".into(),
                url: "https://github.com/letmutex/htmd".into(),
                snippet: "HTML to md".into(),
                engine: "searxng".into(),
                published: None,
            }]
        );
    }

    #[tokio::test]
    async fn empty_status_bad_json_and_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert_eq!(run(&server, TIMEOUT).await.unwrap(), []);

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [],
                "unresponsive_engines": [["brave", "Suspended: too many requests"], ["duckduckgo", "CAPTCHA"]]})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let err = run(&server, TIMEOUT).await.unwrap_err().to_string();
        assert_eq!(
            err,
            "unavailable: no results, failing: brave (Suspended: too many requests), duckduckgo (CAPTCHA)"
        );

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let err = run(&server, TIMEOUT).await.unwrap_err();
        assert!(matches!(&err, SearchError::Http(m) if m.contains("500")), "{err}");

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(matches!(run(&server, TIMEOUT).await, Err(SearchError::Parse(_))));

        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        let err = run(&server, Duration::from_millis(200)).await.unwrap_err();
        assert!(matches!(err, SearchError::Timeout), "{err}");
    }

    #[tokio::test]
    async fn configured_timeout_from_web_search_json() {
        let agent = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        std::fs::write(
            agent.path().join("web-search.json"),
            format!(r#"{{"searxngBaseUrl":"{}","searxngTimeoutMs":200}}"#, server.uri()),
        )
        .unwrap();
        let cfg = crate::SearchConfig::load(agent.path(), |_| None);
        assert_eq!(cfg.searxng_timeout, Duration::from_millis(200));

        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"results": []}))
                    .set_delay(Duration::from_secs(2)),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let start = std::time::Instant::now();
        let err = search(
            &reqwest::Client::new(),
            &cfg.searxng_url,
            "q",
            cfg.searxng_timeout,
            &cfg.searxng_headers,
            None,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SearchError::Timeout), "{err}");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());

        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .mount(&server)
            .await;
        assert_eq!(
            search(
                &reqwest::Client::new(),
                &cfg.searxng_url,
                "q",
                cfg.searxng_timeout,
                &cfg.searxng_headers,
                None,
            )
            .await
            .unwrap(),
            []
        );
    }

    /// The headers of a `web-search.json` that names them, through the config the engine reads.
    fn headers_from(agent: &std::path::Path, headers: &serde_json::Value) -> Vec<SearxngHeader> {
        std::fs::write(
            agent.join("web-search.json"),
            json!({"searxngHeaders": headers}).to_string(),
        )
        .unwrap();
        crate::SearchConfig::load(agent, |_| None).searxng_headers
    }

    #[tokio::test]
    async fn sends_searxng_headers_with_a_default_accept() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(header("authorization", "Bearer [REDACTED:Bearer Token]"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .expect(1)
            .mount(&server)
            .await;
        let agent = tempfile::tempdir().unwrap();
        let headers = headers_from(
            agent.path(),
            &json!({"Authorization": "Bearer [REDACTED:Bearer Token]"}),
        );
        assert_eq!(run_with(&server, TIMEOUT, &headers).await.unwrap(), []);
    }

    #[tokio::test]
    async fn a_configured_accept_replaces_the_default() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(header("accept", "application/vnd.example+json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .expect(1)
            .mount(&server)
            .await;
        let agent = tempfile::tempdir().unwrap();
        let headers = headers_from(agent.path(), &json!({"accept": "application/vnd.example+json"}));
        assert_eq!(run_with(&server, TIMEOUT, &headers).await.unwrap(), []);
    }

    #[tokio::test]
    async fn no_configured_headers_sends_only_accept() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(run(&server, TIMEOUT).await.unwrap(), []);
        let requests = server.received_requests().await.unwrap();
        // `host` and `accept-encoding` are the transport's own.
        let sent: Vec<&str> = requests[0]
            .headers
            .keys()
            .map(reqwest::header::HeaderName::as_str)
            .filter(|name| !matches!(*name, "host" | "accept-encoding"))
            .collect();
        assert_eq!(sent, ["accept"]);
    }

    #[tokio::test]
    async fn connection_refused_names_the_cause() {
        // A port that was just free: closed ports refuse at once everywhere, while port 1 is silently dropped on
        // some hosts (WSL), which turns the refusal into a timeout.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = search(
            &reqwest::Client::new(),
            &format!("http://127.0.0.1:{port}"),
            "q",
            TIMEOUT,
            &[],
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, SearchError::Unreachable(m) if m.contains("onnect")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn an_http_status_is_not_unreachable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        assert!(matches!(run(&server, TIMEOUT).await, Err(SearchError::Http(_))));
    }

    #[tokio::test]
    async fn a_gateway_error_is_retried_once() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"title": "after the retry", "url": "https://a.example/1", "content": "c"}
            ]})))
            .expect(1)
            .mount(&server)
            .await;
        let hits = run(&server, TIMEOUT).await.unwrap();
        assert_eq!(hits[0].title, "after the retry");

        // A gateway that stays down gets two requests, not more.
        let down = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(502))
            .expect(2)
            .mount(&down)
            .await;
        let err = run(&down, TIMEOUT).await.unwrap_err();
        assert!(matches!(&err, SearchError::Http(m) if m.contains("502")), "{err}");
    }

    #[tokio::test]
    async fn another_server_error_is_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        assert!(run(&server, TIMEOUT).await.is_err());
    }
}
