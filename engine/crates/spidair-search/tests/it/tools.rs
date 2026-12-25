//! The tools through the public API: `tools(cfg)` and the `Tool` trait, with a mocked `SearXNG` and web server.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_search::{Cidr, SearchConfig, tools};
use spidair_types::{Job, Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Tools against `searxng`; Gemini cannot start (no browser), so it fails fast. `fetch_content` may reach the
/// loopback mock servers (`ssrf.allowRanges` 127.0.0.1/32); use [`tool_with_ranges`] for the guard's default.
fn tool(searxng: &MockServer, name: &str) -> Arc<dyn Tool> {
    tool_with_ranges(searxng, name, vec![loopback()])
}

fn loopback() -> Cidr {
    let Ok(range) = "127.0.0.1/32".parse::<Cidr>() else {
        panic!("bad test range")
    };
    range
}

fn tool_with_ranges(searxng: &MockServer, name: &str, ssrf_allow_ranges: Vec<Cidr>) -> Arc<dyn Tool> {
    let cfg = SearchConfig {
        searxng_url: searxng.uri(),
        searxng_fallback_url: None,
        searxng_headers: Vec::new(),
        agent_dir: PathBuf::from("/nonexistent/spidair-search-test"),
        gemini_tabs: 1,
        browser: Some(PathBuf::from("/nonexistent/chrome")),
        ssrf_allow_ranges,
        searxng_timeout: Duration::from_secs(30),
        providers: spidair_search::DEFAULT_PROVIDERS.to_vec(),
    };
    tools(cfg)
        .into_iter()
        .find(|t| t.definition().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
}

async fn call(tool: &Arc<dyn Tool>, args: Value) -> ToolOutcome {
    tool.execute("c1".into(), args, ToolContext::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn done(tool: &Arc<dyn Tool>, args: Value) -> ToolOutput {
    match call(tool, args).await {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => panic!("unexpected job {}", job.receipt),
    }
}

fn pending(outcome: ToolOutcome) -> Job {
    match outcome {
        ToolOutcome::Pending(job) => job,
        ToolOutcome::Done(out) => panic!("unexpected result {out:?}"),
    }
}

fn text(out: &ToolOutput) -> String {
    blocks_text(&out.content)
}

async fn searxng_hits(server: &MockServer, query: &str, hits: Value) {
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", query))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": hits })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn definitions_have_schemas() {
    let server = MockServer::start().await;
    let defs: Vec<_> = tools(SearchConfig {
        searxng_url: server.uri(),
        searxng_fallback_url: None,
        searxng_headers: Vec::new(),
        agent_dir: PathBuf::new(),
        gemini_tabs: 1,
        browser: None,
        ssrf_allow_ranges: Vec::new(),
        searxng_timeout: Duration::from_secs(30),
        providers: spidair_search::DEFAULT_PROVIDERS.to_vec(),
    })
    .iter()
    .map(|t| t.definition())
    .collect();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        &names[..5],
        [
            "web_search",
            "fetch_content",
            "get_search_content",
            "codex_answer",
            "source_check"
        ]
    );
    // `gemini_answer` is listed only in a build with the `gemini` feature.
    assert_eq!(names.contains(&"gemini_answer"), cfg!(feature = "gemini"), "{names:?}");
    assert_eq!(names.len(), if cfg!(feature = "gemini") { 6 } else { 5 });
    assert_eq!(defs[2].parameters["required"], json!(["responseId"]));
    // query or queries: neither is required by the schema, the handler says which one is missing.
    assert_eq!(defs[0].parameters["required"], Value::Null);
    assert_eq!(
        defs[0].parameters["properties"]["mode"]["enum"],
        json!(["web", "answer", "repos"])
    );
    // url or urls: neither is required by the schema, the handler says which one is missing.
    assert_eq!(defs[1].parameters["required"], Value::Null);
    assert_eq!(defs[1].parameters["properties"]["urls"]["maxItems"], json!(10));
    assert_eq!(
        defs[1].parameters["properties"]["mode"]["enum"],
        json!(["readable", "raw"])
    );
}

#[tokio::test]
async fn web_search_returns_a_receipt_then_the_result() {
    let server = MockServer::start().await;
    searxng_hits(
        &server,
        "rust md",
        json!([
            {"title": "htmd", "url": "https://github.com/letmutex/htmd", "content": "HTML to Markdown."},
            {"title": "html2md", "url": "https://docs.rs/html2md", "content": "Converter."}
        ]),
    )
    .await;
    let web = tool(&server, "web_search");
    let started = Instant::now();
    let job = pending(call(&web, json!({"query": "rust md"})).await);
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(
        job.receipt,
        format!(
            "web_search {}: searching \"rust md\" (mode web); the result arrives as a message, keep working",
            job.id
        )
    );
    let out = job.result.await.unwrap();
    let body = text(&out);
    assert!(!out.is_error);
    assert!(body.starts_with("Results for \"rust md\" (searxng, "), "{body}");
    assert!(
        body.contains("\n\n2. html2md\nhttps://docs.rs/html2md\nConverter.\n\n[responseId: "),
        "{body}"
    );
    let details = out.details.unwrap();
    assert_eq!(
        (details["engine"].as_str(), details["cached"].as_bool()),
        (Some("searxng"), Some(false))
    );
    assert!(details["responseId"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(details["hits"][0]["url"], "https://github.com/letmutex/htmd");

    let job = pending(call(&web, json!({"query": "rust md", "max_results": 1})).await);
    let out = job.result.await.unwrap();
    assert!(text(&out).contains("(searxng, cached, "));
    assert!(!text(&out).contains("2. html2md"));
}

#[tokio::test]
async fn search_results_are_stored_whole_and_paged_by_response_id() {
    let server = MockServer::start().await;
    searxng_hits(
        &server,
        "rust md",
        json!([
            {"title": "htmd", "url": "https://github.com/letmutex/htmd", "content": "HTML to Markdown."},
            {"title": "html2md", "url": "https://docs.rs/html2md", "content": "Converter."}
        ]),
    )
    .await;
    let tools = all_tools(&server);
    let job = pending(call(&tools["web_search"], json!({"query": "rust md", "max_results": 1})).await);
    let out = job.result.await.unwrap();
    let id = out.details.as_ref().unwrap()["responseId"].as_str().unwrap().to_owned();
    assert!(!text(&out).contains("2. html2md"), "the reply shows max_results only");

    let get = &tools["get_search_content"];
    let all = done(get, json!({"responseId": id})).await;
    let body = text(&all);
    assert!(body.starts_with("# web search: rust md\n\n1. htmd\n"), "{body}");
    assert!(
        body.contains("\n2. html2md\nhttps://docs.rs/html2md\nConverter."),
        "{body}"
    );
    assert_eq!(all.details.unwrap()["kind"], "search");

    let found = done(
        get,
        json!({"responseId": id, "findText": ["Converter", "nothing"], "findMode": "exact"}),
    )
    .await;
    let body = text(&found);
    assert!(body.contains("Text matches (exact): 1 matches."), "{body}");
    assert!(body.contains("No matches for: \"nothing\"."), "{body}");
    assert_eq!(found.details.unwrap()["matches"], 1);

    let err = done(get, json!({"responseId": "nope"})).await;
    assert!(err.is_error && text(&err).contains("No stored results for responseId \"nope\""));
}

#[tokio::test]
async fn fetch_stores_the_whole_page_even_when_the_reply_is_cut() {
    let server = MockServer::start().await;
    let tools = all_tools(&server);
    let url = page(&server, "/long.txt", "text/plain", &"é".repeat(500)).await;
    let out = done(&tools["fetch_content"], json!({ "url": url, "max_chars": 100 })).await;
    let id = out.details.as_ref().unwrap()["responseId"].as_str().unwrap().to_owned();
    assert!(text(&out).contains("[truncated: 100 of "), "{}", text(&out));

    let get = &tools["get_search_content"];
    let head = format!("# long.txt\n{url}\n\n");
    let page = done(
        get,
        json!({"responseId": id, "offset": head.chars().count(), "limit": 200}),
    )
    .await;
    assert_eq!(text(&page).matches('é').count(), 200);
    let details = page.details.unwrap();
    assert_eq!(
        (details["contentLength"].as_u64(), details["nextOffset"].as_u64()),
        (
            Some(head.chars().count() as u64 + 500),
            Some(head.chars().count() as u64 + 200)
        )
    );

    let found = done(get, json!({"responseId": id, "findText": "é", "findMode": "exact"})).await;
    assert_eq!(found.details.unwrap()["matches"], 500);
}

/// Every tool of `tools()` against `server`.
fn all_tools(server: &MockServer) -> std::collections::HashMap<String, Arc<dyn Tool>> {
    tools(SearchConfig {
        searxng_url: server.uri(),
        searxng_fallback_url: None,
        searxng_headers: Vec::new(),
        agent_dir: PathBuf::from("/nonexistent/spidair-search-test"),
        gemini_tabs: 1,
        browser: Some(PathBuf::from("/nonexistent/chrome")),
        ssrf_allow_ranges: vec![loopback()],
        searxng_timeout: Duration::from_secs(30),
        providers: spidair_search::DEFAULT_PROVIDERS.to_vec(),
    })
    .into_iter()
    .map(|t| (t.definition().name, t))
    .collect()
}

#[tokio::test]
async fn web_search_follows_a_restarted_local_search_server() {
    let agent = tempfile::tempdir().unwrap();
    // The local browser search server the harness learned at startup (standalone so dropping it stops it).
    let older = MockServer::builder().start().await;
    let older_uri = older.uri();
    let older_addr = *older.address();
    let dir = agent.path().join("browser-search");
    std::fs::create_dir_all(&dir).unwrap();
    let advertise = |server: &MockServer| {
        let body = json!({"port": server.address().port(), "pid": std::process::id()});
        std::fs::write(dir.join("server.json"), body.to_string()).unwrap();
    };
    advertise(&older);
    searxng_hits(
        &older,
        "rust md",
        json!([{"title": "older", "url": "https://old.example"}]),
    )
    .await;
    let web_tool = |searxng_url: &str| -> Arc<dyn Tool> {
        tools(SearchConfig {
            searxng_url: searxng_url.to_owned(),
            searxng_fallback_url: None,
            searxng_headers: Vec::new(),
            agent_dir: agent.path().to_path_buf(),
            gemini_tabs: 1,
            browser: Some(PathBuf::from("/nonexistent/chrome")),
            ssrf_allow_ranges: Vec::new(),
            searxng_timeout: Duration::from_secs(30),
            providers: spidair_search::DEFAULT_PROVIDERS.to_vec(),
        })
        .into_iter()
        .find(|t| t.definition().name == "web_search")
        .unwrap()
    };
    let web = web_tool(&older_uri);
    let job = pending(call(&web, json!({"query": "rust md"})).await);
    assert!(text(&job.result.await.unwrap()).contains("1. older"));

    // It stopped, and came back on another port: the next search follows the advertised address.
    // Start the new server before dropping the old one so the two have different ports.
    let newer = MockServer::builder().start().await;
    assert_ne!(older.address().port(), newer.address().port());
    searxng_hits(
        &newer,
        "markdown",
        json!([{"title": "newer", "url": "https://new.example"}]),
    )
    .await;
    drop(older);
    let deadline = Instant::now() + Duration::from_secs(2);
    while std::net::TcpStream::connect_timeout(&older_addr, Duration::from_millis(50)).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the stopped server still accepts connections"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    advertise(&newer);
    let web = web_tool(&older_uri);
    let job = pending(call(&web, json!({"query": "markdown"})).await);
    let out = job.result.await.unwrap();
    assert!(
        text(&out).starts_with("Results for \"markdown\" (searxng, "),
        "{}",
        text(&out)
    );
    assert!(text(&out).contains("1. newer"), "{}", text(&out));
}

#[tokio::test]
async fn bad_arguments_are_errors_for_the_model() {
    let server = MockServer::start().await;
    let web = tool(&server, "web_search");
    for (args, want) in [
        (json!({}), "give query (one search) or queries"),
        (json!({"query": "  "}), "query is empty"),
        (json!({"query": "x", "mode": "images"}), "unknown variant `images`"),
        (json!({"query": "x", "max_results": "ten"}), "invalid type"),
    ] {
        let out = done(&web, args).await;
        assert!(out.is_error && text(&out).contains(want), "{}", text(&out));
    }
    let out = done(&tool(&server, "fetch_content"), json!({"max_chars": 5})).await;
    assert!(
        out.is_error && text(&out).contains("give url (one URL) or urls"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn cancelling_the_job_completes_it_as_cancelled() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(6)))
        .mount(&server)
        .await;
    let job = pending(call(&tool(&server, "web_search"), json!({"query": "slow"})).await);
    let deadline = Instant::now() + Duration::from_secs(2);
    while server.received_requests().await.unwrap_or_default().is_empty() {
        assert!(Instant::now() < deadline, "the search never reached the mock");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = Instant::now();
    job.cancel.cancel();
    let out = job.result.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(out.is_error);
    assert_eq!(text(&out), "web_search \"slow\" cancelled");
}

#[tokio::test]
async fn repos_fall_back_to_github_web_hits() {
    let server = MockServer::start().await;
    searxng_hits(
        &server,
        "site:github.com parse ANSI escape codes in Rust",
        json!([
            {"title": "GitHub - alacritty/vte", "url": "https://github.com/alacritty/vte", "content": "Parser for virtual terminal emulators. Used by Alacritty."},
            {"title": "vte issues", "url": "https://github.com/alacritty/vte/issues/12", "content": "dup"},
            {"title": "ansi topic", "url": "https://github.com/topics/ansi", "content": "topic page"},
            {"title": "GitHub - rust-cli/anstyle", "url": "https://github.com/rust-cli/anstyle", "content": ""}
        ]),
    )
    .await;
    let job = pending(
        call(
            &tool(&server, "web_search"),
            json!({"query": "parse ANSI escape codes in Rust", "mode": "repos"}),
        )
        .await,
    );
    assert!(job.receipt.contains("(mode repos)"), "{}", job.receipt);
    let out = job.result.await.unwrap();
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(
        body.starts_with("Repositories for \"parse ANSI escape codes in Rust\" (searxng via web search, "),
        "{body}"
    );
    assert!(body.contains("; gemini: "), "{body}");
    assert!(
        body.ends_with(
            "\n- alacritty/vte - https://github.com/alacritty/vte - Parser for virtual terminal emulators.\
             \n- rust-cli/anstyle - https://github.com/rust-cli/anstyle - GitHub - rust-cli/anstyle"
        ),
        "{body}"
    );
    let repos = &out.details.unwrap()["repos"];
    assert_eq!(repos.as_array().unwrap().len(), 2);
    assert_eq!(repos[0]["name"], "alacritty/vte");
}

#[tokio::test]
async fn answer_falls_back_to_web_when_gemini_fails() {
    let server = MockServer::start().await;
    searxng_hits(
        &server,
        "what is vte",
        json!([{"title": "vte", "url": "https://docs.rs/vte", "content": "Parser."}]),
    )
    .await;
    let job = pending(
        call(
            &tool(&server, "web_search"),
            json!({"query": "what is vte", "mode": "answer"}),
        )
        .await,
    );
    let out = job.result.await.unwrap();
    let body = text(&out);
    assert!(body.starts_with("Gemini failed ("), "{body}");
    assert!(
        body.contains("web results instead.\n\nResults for \"what is vte\" (searxng, "),
        "{body}"
    );
    let details = out.details.unwrap();
    assert_eq!(details["mode"], "answer");
    assert!(details["geminiError"].is_string());
}

/// Without the `gemini` feature there is no browser: `answer` names the feature in its fallback note.
/// With the `gemini` feature `gemini_answer` is listed with the Node schema, and without a browser it fails as a tool
/// error (no job).
#[cfg(feature = "gemini")]
#[tokio::test]
async fn gemini_answer_is_listed_and_fails_as_an_error_without_a_browser() {
    let server = MockServer::start().await;
    let tools = all_tools(&server);
    let tool = tools.get("gemini_answer").expect("gemini_answer is listed");
    assert_eq!(tool.definition().parameters["required"], json!(["query"]));
    let out = done(tool, json!({"query": "what is vte"})).await;
    assert!(out.is_error);
    assert!(text(&out).starts_with("gemini_answer: "), "{}", text(&out));
}

/// Without the `gemini` feature `gemini_answer` is not listed.
#[cfg(not(feature = "gemini"))]
#[tokio::test]
async fn gemini_answer_is_not_listed_without_the_feature() {
    let server = MockServer::start().await;
    assert!(!all_tools(&server).contains_key("gemini_answer"));
}

#[cfg(not(feature = "gemini"))]
#[tokio::test]
async fn answer_without_the_gemini_feature_names_it() {
    let server = MockServer::start().await;
    searxng_hits(
        &server,
        "what is vte",
        json!([{"title": "vte", "url": "https://docs.rs/vte", "content": "Parser."}]),
    )
    .await;
    let job = pending(
        call(
            &tool(&server, "web_search"),
            json!({"query": "what is vte", "mode": "answer"}),
        )
        .await,
    );
    let out = job.result.await.unwrap();
    let body = text(&out);
    assert!(
        body.starts_with(
            "Gemini failed (unavailable: built without the gemini feature (build spidair with --features gemini)); web results instead."
        ),
        "{body}"
    );
    assert!(body.contains("Results for \"what is vte\" (searxng, "), "{body}");
    assert!(
        out.details.unwrap()["geminiError"]
            .as_str()
            .is_some_and(|e| e.contains("--features gemini"))
    );
}

const ARTICLE: &str = r"<html><head><title>Vte guide</title></head><body><nav>Home | Blog</nav>
    <article><h1>Parsing ANSI escapes</h1>
    <p>Terminals colour text with escape sequences. This guide shows how to parse them in Rust with a small state
    machine that handles CSI, OSC and plain text runs without allocating for every single byte it reads.</p>
    <p>The <code>vte</code> crate implements Paul Williams' parser and calls your <strong>Perform</strong> trait for
    every action, so you only write the handlers you need for your terminal or log viewer.</p></article>
    <footer>Copyright</footer></body></html>";

async fn page(server: &MockServer, route: &str, mime: &str, body: &str) -> String {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.to_owned(), mime))
        .mount(server)
        .await;
    format!("{}{route}", server.uri())
}

#[tokio::test]
async fn fetch_content_returns_markdown() {
    let server = MockServer::start().await;
    let fetch = tool(&server, "fetch_content");
    let url = page(&server, "/guide", "text/html", ARTICLE).await;
    let out = done(&fetch, json!({ "url": url })).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.starts_with("# "), "{body}");
    assert!(body.contains(&format!("\n{url}\n\n")), "{body}");
    assert!(body.contains("**Perform**") && body.contains("`vte`"), "{body}");
    assert_eq!(out.details.unwrap()["truncated"], false);

    let url = page(&server, "/notes.txt", "text/plain; charset=utf-8", "line one\nline two").await;
    let out = done(&fetch, json!({ "url": url })).await;
    let body = text(&out);
    assert!(
        body.starts_with(&format!("# notes.txt\n{url}\n\nline one\nline two\n\n[responseId: ")),
        "{body}"
    );
    assert!(out.details.unwrap()["responseId"].is_string());
}

#[tokio::test]
async fn fetch_content_truncates_and_reports_errors() {
    let server = MockServer::start().await;
    let fetch = tool(&server, "fetch_content");
    let url = page(&server, "/long.txt", "text/plain", &"é".repeat(500)).await;
    let out = done(&fetch, json!({ "url": url, "max_chars": 100 })).await;
    let body = text(&out);
    let total = format!("# long.txt\n{url}\n\n").chars().count() + 500;
    assert!(
        body.contains(&format!(
            "\n\n[truncated: 100 of {total} chars; call again with a larger max_chars]\n\n[responseId: "
        )),
        "{body}"
    );
    assert_eq!(body.split("\n\n[truncated").next().unwrap().chars().count(), 100);
    assert_eq!(out.details.unwrap()["truncated"], true);

    let out = done(&fetch, json!({"url": "file:///etc/hostname"})).await;
    assert!(
        out.is_error && text(&out).contains("only http and https"),
        "{}",
        text(&out)
    );
    let url = page(&server, "/logo.png", "image/png", "png").await;
    let out = done(&fetch, json!({ "url": url })).await;
    assert!(
        out.is_error && text(&out).contains("unsupported content type image/png"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn fetch_content_refuses_loopback_unless_allowed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("internal"))
        .expect(1) // only the allowed call below may reach the server
        .mount(&server)
        .await;
    let guarded = tool_with_ranges(&server, "fetch_content", Vec::new());
    let out = done(&guarded, json!({ "url": format!("{}/admin", server.uri()) })).await;
    assert!(
        out.is_error && text(&out).contains("address blocked: 127.0.0.1 is loopback"),
        "{}",
        text(&out)
    );
    let open = tool_with_ranges(&server, "fetch_content", vec![loopback()]);
    let out = done(&open, json!({ "url": format!("{}/admin", server.uri()) })).await;
    assert!(!out.is_error, "{}", text(&out));
}

#[tokio::test]
async fn fetch_content_stops_on_abort() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(6)))
        .mount(&server)
        .await;
    let ctx = ToolContext::default();
    let cancel = ctx.cancel.clone();
    let fetch = tool(&server, "fetch_content");
    let url = server.uri();
    let handle = tokio::spawn(async move { fetch.execute("c1".into(), json!({"url": url}), ctx).await });
    let deadline = Instant::now() + Duration::from_secs(2);
    while server.received_requests().await.unwrap_or_default().is_empty() {
        assert!(Instant::now() < deadline, "the fetch never reached the mock");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = Instant::now();
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("abort ended the fetch")
        .expect("the task finished");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(res, Err(spidair_types::Error::Aborted)));
}

const HELLO_PDF: &[u8] = include_bytes!("../fixtures/hello.pdf");

/// A response of `mime` with raw `body` bytes at `route`, as its URL.
async fn bytes_page(server: &MockServer, route: &str, mime: &str, body: &[u8]) -> String {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.to_vec(), mime))
        .mount(server)
        .await;
    format!("{}{route}", server.uri())
}

#[tokio::test]
async fn raw_mode_returns_the_body_exactly() {
    let server = MockServer::start().await;
    let source = "<html><body><p>not <b>converted</b></p></body></html>";
    let url = page(&server, "/a.html", "text/html", source).await;
    let fetch = tool(&server, "fetch_content");
    let out = done(&fetch, json!({"url": url, "mode": "raw"})).await;
    assert!(!out.is_error, "{}", text(&out));
    assert!(
        text(&out).starts_with(&format!("# a.html\n{url}\n\n{source}")),
        "{}",
        text(&out)
    );
    let id = out.details.as_ref().unwrap()["responseId"].as_str().unwrap();
    assert!(text(&out).contains(&format!("[responseId: {id};")), "{}", text(&out));
}

#[tokio::test]
async fn raw_mode_refuses_binary_and_suggests_readable() {
    let server = MockServer::start().await;
    let url = bytes_page(&server, "/pic.png", "image/png", &[0x89, b'P', b'N', b'G', 0, 1]).await;
    let out = done(&tool(&server, "fetch_content"), json!({"url": url, "mode": "raw"})).await;
    assert!(out.is_error, "{}", text(&out));
    assert!(
        text(&out).contains("binary body (image/png, 6 bytes)"),
        "{}",
        text(&out)
    );
    assert!(text(&out).contains("mode readable"), "{}", text(&out));
}

#[tokio::test]
async fn readable_mode_extracts_pdf_text_and_sniffs_generic_types() {
    let server = MockServer::start().await;
    let fetch = tool(&server, "fetch_content");
    let url = bytes_page(&server, "/paper.pdf", "application/pdf", HELLO_PDF).await;
    let out = done(&fetch, json!({"url": url})).await;
    assert!(!out.is_error, "{}", text(&out));
    assert!(
        text(&out).contains("Hello from the spidair PDF fixture"),
        "{}",
        text(&out)
    );
    assert!(text(&out).contains("--- page 1 ---"), "{}", text(&out));

    let blob = bytes_page(&server, "/download", "application/octet-stream", HELLO_PDF).await;
    let out = done(&fetch, json!({"url": blob})).await;
    assert!(
        text(&out).contains("Hello from the spidair PDF fixture"),
        "{}",
        text(&out)
    );

    // Raw mode never shows a PDF's bytes.
    let out = done(&fetch, json!({"url": url, "mode": "raw"})).await;
    assert!(
        out.is_error && text(&out).contains("binary body (application/pdf"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn malformed_pdf_is_a_readable_error() {
    let server = MockServer::start().await;
    let broken = include_bytes!("../fixtures/broken.pdf");
    let url = bytes_page(&server, "/broken.pdf", "application/pdf", broken).await;
    let out = done(&tool(&server, "fetch_content"), json!({"url": url})).await;
    assert!(
        out.is_error && text(&out).contains("not a readable PDF"),
        "{}",
        text(&out)
    );
}

#[tokio::test]
async fn batch_reports_each_url_and_keeps_going_past_a_failure() {
    let server = MockServer::start().await;
    let tools = all_tools(&server);
    let fetch = &tools["fetch_content"];
    let good = page(&server, "/one", "text/plain", "first body").await;
    let missing = format!("{}/missing", server.uri());
    let other = page(&server, "/two", "text/plain", "second body").await;
    let out = done(fetch, json!({"urls": [good, missing, other]})).await;
    assert!(!out.is_error, "{}", text(&out));
    let body = text(&out);
    assert!(body.contains("## 1/3 "), "{body}");
    assert!(body.contains("## 2/3 "), "{body}");
    assert!(body.contains("fetch_content "), "{body}");
    assert!(body.contains("404"), "{body}");
    assert!(body.contains("first body") && body.contains("second body"), "{body}");
    let details = out.details.unwrap();
    assert_eq!(details["failed"], 1);
    let results = details["results"].as_array().unwrap();
    let ids: Vec<&str> = results.iter().filter_map(|r| r["responseId"].as_str()).collect();
    assert_eq!(ids.len(), 2, "{results:?}");
    assert_ne!(ids[0], ids[1]);
    // Each responseId reads back its own page.
    let get = &tools["get_search_content"];
    let first = done(get, json!({"responseId": ids[0]})).await;
    assert!(text(&first).contains("first body"), "{}", text(&first));
    let second = done(get, json!({"responseId": ids[1]})).await;
    assert!(text(&second).contains("second body"), "{}", text(&second));
}

#[tokio::test]
async fn batch_is_an_error_only_when_every_url_fails() {
    let server = MockServer::start().await;
    let urls = [format!("{}/x", server.uri()), format!("{}/y", server.uri())];
    let out = done(&tool(&server, "fetch_content"), json!({"urls": urls})).await;
    assert!(out.is_error, "{}", text(&out));
    assert_eq!(out.details.unwrap()["failed"], 2);
}

#[tokio::test]
async fn batch_size_and_url_fields_are_checked() {
    let server = MockServer::start().await;
    let fetch = tool(&server, "fetch_content");
    let eleven: Vec<String> = (0..11).map(|i| format!("{}/p{i}", server.uri())).collect();
    let out = done(&fetch, json!({"urls": eleven})).await;
    assert!(
        out.is_error && text(&out).contains("urls has 11 entries; at most 10"),
        "{}",
        text(&out)
    );
    let out = done(&fetch, json!({"urls": []})).await;
    assert!(out.is_error && text(&out).contains("urls is empty"), "{}", text(&out));
    let out = done(&fetch, json!({})).await;
    assert!(
        out.is_error && text(&out).contains("give url (one URL) or urls"),
        "{}",
        text(&out)
    );
    let out = done(&fetch, json!({"url": "https://a.test/", "urls": ["https://b.test/"]})).await;
    assert!(out.is_error && text(&out).contains("not both"), "{}", text(&out));
    let out = done(&fetch, json!({"url": "https://a.test/", "mode": "markdown"})).await;
    assert!(
        out.is_error && text(&out).contains("unknown variant `markdown`"),
        "{}",
        text(&out)
    );
}
