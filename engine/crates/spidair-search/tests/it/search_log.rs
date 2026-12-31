//! The search log through the public API: one line per `web_search`, `fetch_content` and `get_search_content` call,
//! written to `<agent_dir>/search/search.log`, and never the query, a body, a header, or a URL's query string.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_search::{Cidr, SearchConfig, tools};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const QUERY: &str = "zzsecretquerywords rust";
const BODY: &str = "<html><head><title>Page</title></head><body><p>BODYTEXTMARK here</p></body></html>";

fn loopback() -> Cidr {
    let Ok(range) = "127.0.0.1/32".parse::<Cidr>() else {
        panic!("bad test range")
    };
    range
}

fn cfg(searxng: &MockServer, agent_dir: &Path) -> SearchConfig {
    SearchConfig {
        searxng_url: searxng.uri(),
        searxng_fallback_url: None,
        searxng_headers: Vec::new(),
        agent_dir: agent_dir.to_path_buf(),
        gemini_tabs: 1,
        browser: Some(PathBuf::from("/nonexistent/chrome")),
        ssrf_allow_ranges: vec![loopback()],
        searxng_timeout: Duration::from_secs(30),
        providers: spidair_search::DEFAULT_PROVIDERS.to_vec(),
    }
}

fn tool(cfg: SearchConfig, name: &str) -> Arc<dyn Tool> {
    tools(cfg)
        .into_iter()
        .find(|t| t.definition().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
}

async fn done(tool: &Arc<dyn Tool>, args: Value) -> ToolOutput {
    let outcome = tool
        .execute("c1".into(), args, ToolContext::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    match outcome {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => panic!("unexpected job {}", job.receipt),
    }
}

/// `web_search` is a background job: wait for its result message.
async fn finished_search(tool: &Arc<dyn Tool>, args: Value) -> ToolOutput {
    let outcome = tool
        .execute("c1".into(), args, ToolContext::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ToolOutcome::Pending(job) = outcome else {
        panic!("web_search should be a job");
    };
    job.result.await.unwrap_or_else(|_| panic!("job dropped"))
}

/// The lines of the log under `agent_dir`, parsed; empty when there is no log.
fn log_lines(agent_dir: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(agent_dir.join("search").join("search.log")) else {
        return Vec::new();
    };
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON: {l}: {e}")))
        .collect()
}

#[tokio::test]
async fn web_search_writes_one_line_without_the_query() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("not-yet-there");
    let searxng = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", QUERY))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
            {"title": "A", "url": "https://a.test/x?y=SECRETQ", "content": "snip A", "engine": "bing"},
            {"title": "B", "url": "https://b.test/", "content": "snip B", "engine": "bing"}
        ]})))
        .mount(&searxng)
        .await;
    let out = finished_search(&tool(cfg(&searxng, &agent), "web_search"), json!({"query": QUERY})).await;
    assert!(!out.is_error);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line["tool"], "web_search");
    assert_eq!(line["mode"], "web");
    assert_eq!(line["outcome"], "ok");
    assert_eq!(line["query_len"], QUERY.chars().count());
    assert_eq!(line["results"], 2);
    assert_eq!(line["backends"], json!(["searxng"]));
    assert!(line["ts"].as_u64().is_some());
    assert!(line["duration_ms"].as_u64().is_some());
    let raw = std::fs::read_to_string(agent.join("search").join("search.log")).unwrap();
    assert!(!raw.contains("zzsecretquery"), "query text in the log: {raw}");
    assert!(!raw.contains("snip A"), "snippet text in the log: {raw}");
    assert!(!raw.contains("127.0.0.1"), "searxng address in the log: {raw}");
}

#[tokio::test]
async fn fetch_writes_one_line_with_host_path_and_size_only() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    let site = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/page.html"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(BODY, "text/html; charset=utf-8"))
        .mount(&site)
        .await;
    let url = format!(
        "http://user:hunter2@{}/page.html?token=SECRETQ#frag-SECRETF",
        site.address()
    );
    let out = done(&tool(cfg(&site, &agent), "fetch_content"), json!({"url": url})).await;
    assert!(!out.is_error, "{:?}", out.content);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line["tool"], "fetch_content");
    assert_eq!(line["mode"], "readable");
    assert_eq!(line["outcome"], "ok");
    assert_eq!((line["urls"].as_u64(), line["ok"].as_u64()), (Some(1), Some(1)));
    assert_eq!(line["bytes"], BODY.len());
    let target = &line["targets"][0];
    assert_eq!(target["host"], "127.0.0.1");
    assert_eq!(target["path"], "/page.html");
    assert_eq!(target["mime"], "text/html");
    assert_eq!(target["outcome"], "ok");
    let raw = std::fs::read_to_string(agent.join("search").join("search.log")).unwrap();
    for secret in ["SECRETQ", "SECRETF", "hunter2", "token=", "BODYTEXTMARK", "frag"] {
        assert!(!raw.contains(secret), "{secret} in the log: {raw}");
    }
}

#[tokio::test]
async fn a_failing_fetch_logs_its_error_kind() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    let site = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&site)
        .await;
    // No loopback range: the SSRF guard refuses the fetch, which logs as blocked.
    let mut blocked_cfg = cfg(&site, &agent);
    blocked_cfg.ssrf_allow_ranges.clear();
    let out = done(
        &tool(blocked_cfg, "fetch_content"),
        json!({"urls": [format!("{}/missing", site.uri()), format!("{}/missing", site.uri())]}),
    )
    .await;
    assert!(out.is_error);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["outcome"], "blocked");
    assert_eq!((lines[0]["urls"].as_u64(), lines[0]["ok"].as_u64()), (Some(2), Some(0)));

    let out = done(
        &tool(cfg(&site, &agent), "fetch_content"),
        json!({"url": format!("{}/missing", site.uri())}),
    )
    .await;
    assert!(out.is_error);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["outcome"], "error");
    assert_eq!(lines[1]["targets"][0]["outcome"], "error");
    assert_eq!(lines[1]["targets"][0]["path"], "/missing");
}

#[tokio::test]
async fn get_search_content_logs_its_store_id() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    let site = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/p"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(BODY, "text/html"))
        .mount(&site)
        .await;
    // One tool set shares one result store, as the agent does.
    let all = tools(cfg(&site, &agent));
    let named = |name: &str| all.iter().find(|t| t.definition().name == name).unwrap().clone();
    let fetched = done(&named("fetch_content"), json!({"url": format!("{}/p", site.uri())})).await;
    let id = fetched.details.unwrap()["responseId"].as_str().unwrap().to_owned();
    let out = done(
        &named("get_search_content"),
        json!({"responseId": id, "findText": "BODYTEXTMARK"}),
    )
    .await;
    assert!(!out.is_error, "{:?}", out.content);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["tool"], "get_search_content");
    assert_eq!(lines[1]["mode"], "none");
    assert_eq!(lines[1]["outcome"], "ok");
    assert_eq!(lines[1]["response_id"], id.as_str());
    assert_eq!(lines[1]["request"], "find");
}

#[tokio::test]
async fn a_log_write_failure_does_not_fail_the_call() {
    let dir = tempfile::tempdir().unwrap();
    // The agent dir is a file, so the search dir cannot be created.
    let agent = dir.path().join("agent-is-a-file");
    std::fs::write(&agent, "x").unwrap();
    let site = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/p"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(BODY, "text/html"))
        .mount(&site)
        .await;
    let out = done(
        &tool(cfg(&site, &agent), "fetch_content"),
        json!({"url": format!("{}/p", site.uri())}),
    )
    .await;
    assert!(!out.is_error, "{:?}", out.content);
    assert!(!agent.join("search").exists());
}

#[tokio::test]
async fn a_failed_queries_search_logs_no_phrasing_and_names_every_backend() {
    let dir = tempfile::tempdir().unwrap();
    let agent = dir.path().join("agent");
    let searxng = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&searxng)
        .await;
    // DuckDuckGo is cooling down, so both phrasings fail at once without waiting for a slot.
    std::fs::create_dir_all(agent.join("search")).unwrap();
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    std::fs::write(
        agent.join("search").join("duckduckgo-cooldown.json"),
        json!({"strikes": 1, "blocked_until_ms": now + 600_000, "reason": "captcha", "starts_ms": []}).to_string(),
    )
    .unwrap();
    let out = finished_search(
        &tool(cfg(&searxng, &agent), "web_search"),
        json!({"queries": ["my private question", "another one"]}),
    )
    .await;
    assert!(out.is_error);
    let lines = log_lines(&agent);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["backends"], json!(["searxng", "duckduckgo"]));
    let raw = std::fs::read_to_string(agent.join("search").join("search.log")).unwrap();
    for phrase in ["my private question", "another one"] {
        assert!(!raw.contains(phrase), "{phrase} in the log: {raw}");
    }
}
