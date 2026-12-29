//! `reuse_scout` through the public API with recorded answers: the library flow (regression case pdf-parser) and the
//! project-change flow (llama.cpp experts loaded from disk: docs/moe-cache.md and #33248).

#![expect(
    clippy::expect_used,
    reason = "test helpers fail the test loudly; the recorded project test mounts its mock responses inline"
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use spidair_search::{Bases, Provider, SearchConfig, reuse_scout_tool};
use spidair_types::{Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("reuse-scout")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("fixture JSON")
}

fn bases(server: &MockServer) -> Bases {
    let uri = server.uri();
    Bases {
        crates: uri.clone(),
        npm: uri.clone(),
        pypi: uri,
        github: server.uri(),
        raw: server.uri(),
        docs_rs: server.uri(),
    }
}

fn config(server: &MockServer, agent_dir: PathBuf) -> SearchConfig {
    SearchConfig {
        searxng_url: server.uri(),
        searxng_fallback_url: None,
        searxng_headers: Vec::new(),
        agent_dir,
        gemini_tabs: 1,
        browser: Some(PathBuf::from("/nonexistent/chrome")),
        ssrf_allow_ranges: Vec::new(),
        searxng_timeout: Duration::from_secs(5),
        providers: vec![Provider::Searxng],
    }
}

async fn mock_get(server: &MockServer, p: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mock_text(server: &MockServer, p: &str, body: &str) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_string(body.to_owned()))
        .mount(server)
        .await;
}

async fn mock_404(server: &MockServer, p: &str) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})))
        .mount(server)
        .await;
}

async fn run(tool: &Arc<dyn Tool>, args: Value) -> ToolOutput {
    match tool
        .execute("c1".into(), args, ToolContext::default())
        .await
        .expect("tool result")
    {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(job) => panic!("unexpected job {}", job.receipt),
    }
}

fn text(out: &ToolOutput) -> String {
    blocks_text(&out.content)
}

fn hit_lines(out: &str) -> usize {
    out.lines().filter(|l| l.starts_with("- [")).count()
}

#[tokio::test]
async fn library_flow_uses_recorded_pdf_answer_and_drops_the_invented_crate() {
    let fx = fixture("library-pdf.json");
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(
        &server,
        "/search",
        r#"{"results":[{"title":"PDF text extraction","url":"https://example.test/pdf","content":"PDF text extraction"}]}"#,
    )
    .await;
    mock_get(&server, "/api/v1/crates", json!({"crates": []})).await;
    mock_get(&server, "/api/v1/crates/lopdf", fx["crate"].clone()).await;
    mock_404(&server, "/api/v1/crates/invented-crate-xyz").await;
    mock_get(
        &server,
        "/api/v1/crates/lopdf/reverse_dependencies",
        fx["reverse_dependencies"].clone(),
    )
    .await;
    mock_get(&server, "/api/v1/crates/pdf-extract", fx["dependent_crate"].clone()).await;
    mock_text(
        &server,
        "/lopdf/latest/lopdf/all.html",
        fx["docs_html"].as_str().unwrap(),
    )
    .await;
    mock_text(&server, "/repos/J-F-Liu/lopdf/readme", fx["readme"].as_str().unwrap()).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;

    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        fx["fixed_now_ms"].as_i64(),
    );
    let args = json!({
        "goal": fx["goal"],
        "stack": fx["stack"],
        "parts": [fx["part"]],
    });
    let out = run(&tool, args.clone()).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### PDF parser: adapt"), "{body}");
    assert!(
        body.contains("- [lopdf](https://crates.io/crates/lopdf) · MIT · last release 2026-11-04 · 33666205 downloads"),
        "{body}"
    );
    assert!(body.contains("dropped invented-crate-xyz: does not exist"), "{body}");
    assert!(body.contains("1 named candidates do not exist or failed"), "{body}");
    assert_eq!(hit_lines(&body), 1, "{body}");
    assert!(body.contains("cached: no"), "{body}");

    // The second call is a cache hit and says so.
    let again = text(&run(&tool, args).await);
    assert!(again.contains("cached: yes"), "{again}");
}

#[tokio::test]
async fn a_source_over_8mb_is_dropped_as_answer_too_large_and_the_others_go_on() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(
        &server,
        "/search",
        r#"{"results":[{"title":"PDF","url":"https://example.test/pdf","content":"PDF parser"}]}"#,
    )
    .await;
    mock_get(&server, "/api/v1/crates", json!({"crates": []})).await;
    let huge = "x".repeat(8 * 1024 * 1024 + 16);
    Mock::given(method("GET"))
        .and(path("/api/v1/crates/huge-crate"))
        .respond_with(ResponseTemplate::new(200).set_body_string(huge))
        .mount(&server)
        .await;
    mock_get(
        &server,
        "/api/v1/crates/lopdf",
        json!({
            "crate": {
                "name": "lopdf",
                "description": "A Rust library for PDF document manipulation.",
                "downloads": 33_666_205,
                "newest_version": "0.38.0",
                "repository": "https://github.com/J-F-Liu/lopdf",
                "keywords": ["pdf"],
                "categories": ["text-processing"]
            },
            "versions": [{"num": "0.38.0", "license": "MIT", "created_at": "2026-11-04T02:14:10Z"}]
        }),
    )
    .await;
    mock_get(
        &server,
        "/api/v1/crates/lopdf/reverse_dependencies",
        json!({"meta": {"total": 0}, "versions": [], "dependencies": []}),
    )
    .await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;

    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_798_502_400_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "PDF parser",
            "stack": "rust",
            "parts": [{
                "name": "PDF parser",
                "role": "read PDF objects, xref and object streams",
                "candidates": ["huge-crate", "lopdf"]
            }]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("dropped huge-crate: answer too large"), "{body}");
    assert!(body.contains("- [lopdf](https://crates.io/crates/lopdf)"), "{body}");
}

#[tokio::test]
async fn project_change_finds_the_merged_pr_and_the_doc_and_names_the_versions() {
    let fx = fixture("project-llama.json");
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "ggml-org/llama.cpp";
    mock_text(&server, "/search", &json!({"results": fx["web_hits"]}).to_string()).await;
    mock_get(&server, &format!("/repos/{slug}"), fx["repo"].clone()).await;
    mock_get(&server, &format!("/repos/{slug}/commits"), fx["commits"].clone()).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), fx["releases"].clone()).await;
    mock_get(&server, "/search/issues", fx["search"].clone()).await;
    mock_get(
        &server,
        &format!("/repos/{slug}/pulls/33248"),
        fx["pulls"]["33248"].clone(),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/master"), fx["tree"].clone()).await;
    let docs = fx["docs"].as_object().unwrap();
    for (doc_path, body) in docs {
        mock_text(&server, &format!("/{slug}/master/{doc_path}"), body.as_str().unwrap()).await;
    }
    // Only docs/moe-cache.md is in release b7200; the other docs 404 at the release tag.
    let in_release = fx["doc_in_release"]["b7200"].as_array().unwrap();
    for path in in_release.iter().filter_map(Value::as_str) {
        mock_text(&server, &format!("/{slug}/b7200/{path}"), docs[path].as_str().unwrap()).await;
    }

    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        fx["fixed_now_ms"].as_i64(),
    );
    let out = run(
        &tool,
        json!({
            "goal": fx["goal"],
            "project": fx["project"],
            "running_version": fx["running_version"],
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: use"), "{body}");
    assert!(body.contains("#33248 (pull, merged"), "{body}");
    assert!(body.contains("docs/moe-cache.md (doc, in main, in b7200)"), "{body}");
    assert!(body.contains("Version: has it in b7200"), "{body}");
    assert!(body.contains("you run b7100: not in your version"), "{body}");
    assert!(
        body.contains("Repository: ggml-org/llama.cpp · MIT · 89234 stars · last commit 2026-12-28 · archived: no"),
        "{body}"
    );
    // At most five hits, and both the merged PR and the doc are among them.
    let lines: Vec<&str> = body.lines().filter(|l| l.starts_with("- ")).collect();
    let hits: Vec<&&str> = lines
        .iter()
        .filter(|l| {
            l.contains(" (pull, ") || l.contains(" (doc, ") || l.contains(" (issue, ") || l.contains(" (release, ")
        })
        .collect();
    assert!(hits.len() <= 5, "{hits:?}");
    assert!(hits.iter().any(|l| l.contains("#33248")), "{hits:?}");
    assert!(hits.iter().any(|l| l.contains("docs/moe-cache.md")), "{hits:?}");
    assert!(hits.iter().any(|l| l.contains("#33301 (issue, open")), "{hits:?}");
    let details = out.details.expect("details");
    assert_eq!(details["mode"], "project");
    assert_eq!(details["verdict"], "use");
    let ids: Vec<&str> = details["hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["id"].as_str())
        .collect();
    assert!(ids.contains(&"#33248"), "{ids:?}");
    assert!(ids.contains(&"docs/moe-cache.md"), "{ids:?}");
}
