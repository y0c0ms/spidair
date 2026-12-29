//! Web tool registration and settings against temp agent dirs.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on setup errors")]

use std::path::Path;

use serde_json::json;
use spidair::tools::{search_config, web_tools};
use spidair_types::{CancelToken, Tool, ToolContext, ToolOutcome, ToolUpdates, blocks_text};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// No `SearXNG` URL is built in: the search chain has none until the settings name one.
const DEFAULT_URL: &str = "";

fn no_env(_: &str) -> Option<String> {
    None
}

fn env_searxng(url: &'static str) -> impl Fn(&str) -> Option<String> {
    move |key| (key == "SPIDAIR_SEARXNG_URL").then(|| url.to_owned())
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

fn names(tools: &[std::sync::Arc<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|t| t.definition().name).collect()
}

/// The web tools registered by default; `gemini_answer` joins them only under the `gemini` feature.
fn expected_names() -> Vec<&'static str> {
    let mut expected = vec![
        "web_search",
        "fetch_content",
        "get_search_content",
        "codex_answer",
        "source_check",
        "reuse_scout",
    ];
    if cfg!(feature = "gemini") {
        expected.push("gemini_answer");
    }
    expected
}

#[test]
fn no_files_registers_the_web_tools() {
    let dir = tempfile::tempdir().unwrap();
    let tools = web_tools(dir.path(), no_env);
    assert_eq!(names(&tools), expected_names());
    assert_eq!(
        names(&tools).iter().any(|n| n == "gemini_answer"),
        cfg!(feature = "gemini"),
        "gemini_answer is registered only under the gemini feature"
    );
}

#[test]
fn tool_activation_off_registers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "web-search.json", r#"{"toolActivation":"off"}"#);
    assert!(web_tools(dir.path(), no_env).is_empty());
}

#[test]
fn other_tool_activation_values_stay_on() {
    for json in [
        r#"{"toolActivation":"eager"}"#,
        r#"{"toolActivation":"OFF"}"#,
        r#"{"toolActivation":3}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "web-search.json", json);
        assert_eq!(web_tools(dir.path(), no_env).len(), expected_names().len(), "{json}");
    }
}

#[test]
fn web_search_json_url_is_used_when_env_is_unset() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web-search.json",
        r#"{"searxngBaseUrl":"http://web-search:1"}"#,
    );
    assert_eq!(search_config(dir.path(), no_env).searxng_url, "http://web-search:1");
}

#[test]
fn env_url_wins_over_web_search_json() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web-search.json",
        r#"{"searxngBaseUrl":"http://web-search:1"}"#,
    );
    assert_eq!(
        search_config(dir.path(), env_searxng("http://env:2")).searxng_url,
        "http://env:2"
    );
}

#[test]
fn empty_env_url_does_not_hide_web_search_json() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web-search.json",
        r#"{"searxngBaseUrl":"http://web-search:1"}"#,
    );
    assert_eq!(
        search_config(dir.path(), env_searxng("")).searxng_url,
        "http://web-search:1"
    );
}

#[test]
fn web_search_json_url_wins_over_spidair_local_json() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web-search.json",
        r#"{"searxngBaseUrl":"http://web-search:1"}"#,
    );
    write(dir.path(), "spidair-local.json", r#"{"searxngUrl":"http://local:3"}"#);
    assert_eq!(search_config(dir.path(), no_env).searxng_url, "http://web-search:1");
    // The env value still wins over both files.
    assert_eq!(
        search_config(dir.path(), env_searxng("http://env:2")).searxng_url,
        "http://env:2"
    );
}

#[test]
fn keyed_searxng_headers_and_the_local_fallback_are_read() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "web-search.json",
        r#"{"searxngBaseUrl":"http://127.0.0.1:18765","searxngFallbackUrl":"https://search.example.test",
            "searxngHeaders":{"Authorization":"Bearer [REDACTED:Bearer Token]"}}"#,
    );
    let cfg = search_config(dir.path(), no_env);
    assert_eq!(cfg.searxng_url, "http://127.0.0.1:18765");
    assert_eq!(cfg.searxng_fallback_url.as_deref(), Some("https://search.example.test"));
    assert_eq!(cfg.searxng_headers.len(), 1);
    assert_eq!(cfg.searxng_headers[0].name().as_str(), "authorization");
    assert!(!format!("{cfg:?}").contains("REDACTED"), "the token is not printed");
}

#[test]
fn spidair_local_json_is_used_without_web_search_url() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "spidair-local.json", r#"{"searxngUrl":"http://local:3"}"#);
    assert_eq!(search_config(dir.path(), no_env).searxng_url, "http://local:3");
}

#[test]
fn malformed_web_search_json_falls_back_to_defaults() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "web-search.json", "{not json");
    assert_eq!(search_config(dir.path(), no_env).searxng_url, DEFAULT_URL);
    assert_eq!(names(&web_tools(dir.path(), no_env)), expected_names());
}

#[test]
fn non_object_web_search_json_is_on_with_defaults() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "web-search.json", r#"["toolActivation","off"]"#);
    assert_eq!(search_config(dir.path(), no_env).searxng_url, DEFAULT_URL);
    assert_eq!(web_tools(dir.path(), no_env).len(), expected_names().len());
}

fn tool(tools: &[std::sync::Arc<dyn Tool>], name: &str) -> std::sync::Arc<dyn Tool> {
    tools.iter().find(|t| t.definition().name == name).unwrap().clone()
}

fn ctx(cwd: &Path) -> ToolContext {
    ToolContext {
        cwd: cwd.to_path_buf(),
        cancel: CancelToken::new(),
        updates: ToolUpdates::channel().0,
    }
}

#[tokio::test]
async fn web_search_job_result_is_stored_and_get_search_content_reads_it() {
    let searxng = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "htmd markdown"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": [
            {"title": "htmd: HTML to Markdown", "url": "https://github.com/letmutex/htmd", "content": "A converter."},
            {"title": "Markdown in Rust", "url": "https://example.test/markdown-in-rust", "content": "A guide."}
        ]})))
        .mount(&searxng)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = searxng.uri();
    let env = move |key: &str| (key == "SPIDAIR_SEARXNG_URL").then(|| url.clone());
    let tools = web_tools(dir.path(), env);

    // web_search is a background job: the call ends with a receipt, the result comes on the job's channel.
    let search = tool(&tools, "web_search")
        .execute("call_1".into(), json!({"query": "htmd markdown"}), ctx(dir.path()))
        .await
        .unwrap();
    let ToolOutcome::Pending(job) = search else {
        panic!("web_search must be a background job");
    };
    assert!(
        job.receipt.contains("the result arrives as a message"),
        "{}",
        job.receipt
    );
    let result = job.result.await.unwrap();
    assert!(!result.is_error, "{}", blocks_text(&result.content));
    let id = result.details.as_ref().unwrap()["responseId"]
        .as_str()
        .unwrap()
        .to_owned();

    // get_search_content reads the stored hits by responseId: a page, then a find.
    let get = tool(&tools, "get_search_content");
    let ToolOutcome::Done(page) = get
        .execute("call_2".into(), json!({"responseId": id}), ctx(dir.path()))
        .await
        .unwrap()
    else {
        panic!("get_search_content is inline");
    };
    let text = blocks_text(&page.content);
    assert!(!page.is_error, "{text}");
    assert!(text.contains("# web search: htmd markdown"), "{text}");
    assert!(text.contains("https://example.test/markdown-in-rust"), "{text}");

    let ToolOutcome::Done(found) = get
        .execute(
            "call_3".into(),
            json!({"responseId": id, "findText": "Markdown in Rust"}),
            ctx(dir.path()),
        )
        .await
        .unwrap()
    else {
        panic!("get_search_content is inline");
    };
    let found = blocks_text(&found.content);
    assert!(found.contains("Text matches (case-insensitive): 1 matches."), "{found}");
    assert!(
        found.contains("Markdown in Rust https://example.test/markdown-in-rust A guide."),
        "{found}"
    );

    // An id the store does not hold is an error the model can read.
    let ToolOutcome::Done(missing) = get
        .execute("call_4".into(), json!({"responseId": "nope"}), ctx(dir.path()))
        .await
        .unwrap()
    else {
        panic!("get_search_content is inline");
    };
    assert!(missing.is_error);
    assert!(
        blocks_text(&missing.content).contains("No stored results"),
        "{missing:?}"
    );
}
