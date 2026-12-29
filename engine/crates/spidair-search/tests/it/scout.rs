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
    let details = out.details.clone().expect("details");
    assert_eq!(details["parts"][0]["top"][0]["named"], true, "{details}");
    assert!(
        details["parts"][0]["top"][0]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "named by the caller, verified live"),
        "{details}"
    );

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
#[tokio::test]
async fn github_verify_status_branches_are_reported_live() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/api/v1/crates", json!({"crates": []})).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    mock_get(
        &server,
        "/repos/o/ok",
        json!({
            "full_name": "o/ok",
            "html_url": "https://github.com/o/ok",
            "description": "PDF parser for files",
            "stargazers_count": 123,
            "pushed_at": "2026-01-01T00:00:00Z",
            "archived": false,
            "fork": false,
            "license": {"spdx_id": "MIT"}
        }),
    )
    .await;
    mock_404(&server, "/repos/o/missing").await;
    Mock::given(method("GET"))
        .and(path("/repos/o/rate"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"message":"rate"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/limit"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"message":"limit"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/o/fail"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"message":"boom"})))
        .mount(&server)
        .await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "PDF parser",
            "stack": "rust",
            "parts": [{
                "name": "PDF parser",
                "role": "read PDF objects",
                "candidates": ["o/ok", "o/missing", "o/rate", "o/limit", "o/fail"]
            }]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(
        body.contains("- [o/ok](https://github.com/o/ok) · MIT · last release 2026-01-01 · 123 stars"),
        "{body}"
    );
    assert!(body.contains("dropped o/missing: does not exist"), "{body}");
    assert!(
        body.contains("dropped o/rate: lookup failed (403; GitHub API rate limit or refusal)"),
        "{body}"
    );
    assert!(
        body.contains("dropped o/limit: lookup failed (429; GitHub API rate limit or refusal)"),
        "{body}"
    );
    assert!(body.contains("dropped o/fail: lookup failed (500)"), "{body}");
    assert!(body.contains("named lookup failed"), "{body}");
    assert!(body.contains("4 named candidates do not exist or failed"), "{body}");
}

#[tokio::test]
async fn project_search_degrades_with_status_notes() {
    let fx = fixture("project-llama.json");
    let slug = "ggml-org/llama.cpp";
    for status in [429u16, 403u16, 404u16, 500u16] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        mock_text(&server, "/search", &json!({"results": fx["web_hits"]}).to_string()).await;
        mock_get(&server, &format!("/repos/{slug}"), fx["repo"].clone()).await;
        mock_get(&server, &format!("/repos/{slug}/commits"), fx["commits"].clone()).await;
        Mock::given(method("GET"))
            .and(path(format!("/repos/{slug}/releases")))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message":"no"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/repos/{slug}/git/trees/master")))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({})))
            .mount(&server)
            .await;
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
        assert!(!out.is_error, "{status}: {body}");
        assert!(body.contains("release lookup failed (500)"), "{status}: {body}");
        assert!(body.contains("docs tree lookup failed (500)"), "{status}: {body}");
        let want = if status == 403 || status == 429 {
            format!("issue/PR search refused ({status}; GitHub search rate limit)")
        } else {
            format!("issue/PR search failed ({status})")
        };
        assert!(body.contains(&want), "{status}: {body}");
    }
}
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario test builds the recorded mock server evidence"
)]
async fn project_search_full_shape_hits_versions_and_orders() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/tool";
    mock_text(
        &server,
        "/search",
        &json!({"results": [
            {"title": "doc", "url": "https://github.com/o/tool/blob/main/docs/web-doc.md", "content": "web"},
            {"title": "src", "url": "https://github.com/o/tool/blob/main/src/code.rs", "content": "code"},
            {"title": "elsewhere", "url": "https://example.test/docs/x.md", "content": "x"}
        ]})
        .to_string(),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug,
            "description": "a tool",
            "stargazers_count": 42,
            "pushed_at": "2026-03-05T00:00:00Z",
            "archived": false,
            "default_branch": "main",
            "license": {"spdx_id": "MIT"}
        }),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}/commits"),
        json!([{"commit": {"committer": {"date": "2026-03-05T12:00:00Z"}}}]),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}/releases"),
        json!([
            {"tag_name": "v1", "name": "one", "body": "old", "published_at": "2026-02-01T00:00:00Z"},
            {"tag_name": "v2", "name": "two", "body": "expert disk cache", "published_at": "2026-03-01T00:00:00Z"},
            {"tag_name": "draft", "name": "draft", "body": "expert disk cache", "draft": true, "published_at": "2026-03-10T00:00:00Z"},
            {"tag_name": "v3", "name": "three", "body": "other", "published_at": "2026-03-04T00:00:00Z"}
        ]),
    )
    .await;
    mock_get(
        &server,
        "/search/issues",
        json!({"items": [
            {"number": 10, "title": "expert disk cache open", "body": "", "state": "open",
             "html_url": "https://github.com/o/tool/pull/10", "pull_request": {}},
            {"number": 11, "title": "expert disk cache merged detail", "body": "", "state": "closed",
             "pull_request": {}},
            {"number": 12, "title": "cache disk", "body": "", "state": "closed",
             "pull_request": {"merged_at": "2026-03-03T00:00:00Z"}},
            {"number": 13, "title": "expert cache issue", "body": "", "state": "open"},
            {"number": 14, "title": "disk cache issue", "body": "", "state": "closed"},
            {"number": 15, "title": "unrelated", "body": "nothing", "state": "open"}
        ]}),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}/pulls/11"),
        json!({"merged": true, "merged_at": "2026-03-02T00:00:00Z", "milestone": {"title": "v2"}}),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}/git/trees/main"),
        json!({"tree": [
            {"type": "blob", "path": "docs/expert-cache.md"},
            {"type": "blob", "path": "docs/unreleased-disk.md"},
            {"type": "blob", "path": "docs/expert-cache-notes.md"},
            {"type": "blob", "path": "docs/random.md"},
            {"type": "blob", "path": "src/lib.rs"},
            {"type": "tree", "path": "docs"}
        ]}),
    )
    .await;
    mock_text(
        &server,
        &format!("/{slug}/main/docs/expert-cache.md"),
        "expert disk cache",
    )
    .await;
    mock_text(
        &server,
        &format!("/{slug}/v3/docs/expert-cache.md"),
        "expert disk cache",
    )
    .await;
    mock_text(&server, &format!("/{slug}/main/docs/unreleased-disk.md"), "expert disk").await;
    mock_text(
        &server,
        &format!("/{slug}/main/docs/expert-cache-notes.md"),
        "unrelated",
    )
    .await;
    mock_text(&server, &format!("/{slug}/main/docs/web-doc.md"), "expert disk cache").await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "expert disk cache",
            "project": slug,
            "running_version": "v1"
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: use"), "{body}");
    assert!(
        body.contains("Repository: o/tool · MIT · 42 stars · last commit 2026-03-05 · archived: no · a tool"),
        "{body}"
    );
    assert!(
        body.contains(
            "Version: has it in v2 (first release after the change: v2) · you run v1: not in your version (v2 needed)"
        ),
        "{body}"
    );
    let hits: Vec<&str> = body
        .lines()
        .filter(|l| {
            l.starts_with("- ")
                && (l.contains(" (pull, ")
                    || l.contains(" (doc, ")
                    || l.contains(" (issue, ")
                    || l.contains(" (release, "))
        })
        .collect();
    assert_eq!(hits.len(), 5, "{hits:?}");
    assert_eq!(
        hits.iter()
            .map(|l| l.split_whitespace().nth(1).unwrap())
            .collect::<Vec<_>>(),
        ["#11", "#10", "v2", "#12", "docs/expert-cache.md"],
        "{hits:?}"
    );
    assert!(
        hits[0].contains("#11 (pull, merged, in v2): expert disk cache merged detail (merged 2026-03-02)"),
        "{hits:?}"
    );
    assert!(hits[1].contains("#10 (pull, open)"), "{hits:?}");
    assert!(hits[2].contains("v2 (release, released, in v2): two"), "{hits:?}");
    assert!(
        hits[3].contains("#12 (pull, merged, in v3): cache disk (merged 2026-03-03)"),
        "{hits:?}"
    );
    assert!(
        hits[4].contains("docs/expert-cache.md (doc, in main, in v3)"),
        "{hits:?}"
    );
    let requests = server.received_requests().await.unwrap();
    let paths: Vec<&str> = requests
        .iter()
        .filter_map(|r| r.url.path().strip_prefix("/repos/o/tool"))
        .collect();
    let pulls: Vec<&str> = paths.iter().copied().filter(|p| p.starts_with("/pulls/")).collect();
    assert_eq!(pulls, ["/pulls/11"], "{paths:?}");
    let issues_queries = requests.iter().filter(|r| r.url.path() == "/search/issues").count();
    assert_eq!(issues_queries, 2, "one all-state query and one open query");
    let details = out.details.expect("details");
    assert_eq!(details["verdict"], "use");
    assert_eq!(details["hits"].as_array().unwrap().len(), 5);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario test builds the recorded mock server evidence"
)]
async fn project_search_open_issue_only_and_release_only_versions() {
    // Only an open issue: verdict adapt, naming the open work.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/open";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 1, "pushed_at": "2026-03-05T00:00:00Z", "default_branch": "main"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(
        &server,
        "/search/issues",
        json!({"items": [
            {"number": 21, "title": "expert disk cache issue", "body": "", "state": "open"},
            {"number": 22, "title": "expert disk cache again", "body": "", "state": "open"}
        ]}),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: adapt"), "{body}");
    assert!(
        body.contains("open upstream work #21: adapt it or wait for it"),
        "{body}"
    );
    assert!(body.contains("Version: no release has it"), "{body}");
    assert!(body.contains("you run: not given (pass running_version)"), "{body}");
    // Only a closed issue: hits but not present, no open work -> adapt approach.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 1, "pushed_at": "2026-03-05T00:00:00Z", "default_branch": "main"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(
        &server,
        "/search/issues",
        json!({"items": [
            {"number": 23, "title": "expert disk cache closed", "body": "", "state": "closed"}
        ]}),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(body.contains("### Verdict: adapt"), "{body}");
    assert!(
        body.contains("upstream mentions it but has not merged it: adapt the approach"),
        "{body}"
    );
    // No hits at all: write yourself.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 1, "pushed_at": "2026-03-05T00:00:00Z", "default_branch": "main"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(&server, "/search/issues", json!({"items": []})).await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(body.contains("### Verdict: write yourself"), "{body}");
    assert!(
        body.contains("no issue, pull request, doc or release note mentions it: write it yourself"),
        "{body}"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario test builds the recorded mock server evidence"
)]
async fn scout_node_and_other_stacks_verify_named_and_drop_caps() {
    // node: registry search and named lookup use npm.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    mock_get(
        &server,
        "/-/v1/search",
        json!({"objects": [
            {"package": {
                "name": "left-pad",
                "description": "pads left",
                "date": "2026-01-01T00:00:00Z",
                "links": {"repository": "https://github.com/o/left-pad"}
            }},
            {"package": {
                "name": "right-pad",
                "description": "pads right",
                "date": "2026-01-01T00:00:00Z",
                "links": {"repository": "https://github.com/o/right-pad"}
            }}
        ]}),
    )
    .await;
    mock_get(
        &server,
        "/left-pad",
        json!({
            "description": "pads left",
            "dist-tags": {"latest": "1.0.0"},
            "versions": {"1.0.0": {"license": "MIT"}},
            "time": {"1.0.0": "2026-01-01T00:00:00Z"},
            "repository": {"url": "https://github.com/o/left-pad"}
        }),
    )
    .await;
    mock_get(
        &server,
        "/right-pad",
        json!({
            "description": "pads right",
            "dist-tags": {"latest": "1.0.0"},
            "versions": {"1.0.0": {"license": "MIT"}},
            "time": {"1.0.0": "2026-01-01T00:00:00Z"}
        }),
    )
    .await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "pad left",
            "stack": "node",
            "parts": [{"name": "left pad", "role": "pad strings", "candidates": ["left-pad"]}]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(
        body.contains("- [left-pad](https://www.npmjs.com/package/left-pad) · MIT · last release 2026-01-01"),
        "{body}"
    );
    assert!(
        body.contains("- [right-pad](https://www.npmjs.com/package/right-pad) · MIT · last release 2026-01-01"),
        "{body}"
    );
    assert!(!body.contains("0 named candidates"), "{body}");
    let default_part = text(&run(&tool, json!({"goal": "pad left", "stack": "node", "parts": []})).await);
    assert!(default_part.contains("### pad left:"), "{default_part}");

    // other stack: named candidates get the not-applicable drop reason, no registry query.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "something",
            "stack": "go",
            "parts": [{"name": "thing", "role": "do it", "candidates": ["weird-pkg"]}]
        }),
    )
    .await;
    let body = text(&out);
    assert!(
        body.contains("- dropped weird-pkg: not applicable to this stack"),
        "{body}"
    );

    // eight missing named candidates: one count line and at most five drop lines.
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/api/v1/crates", json!({"crates": []})).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(r"^/repos/o/m[0-7]$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({})))
        .mount(&server)
        .await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "thing",
            "stack": "rust",
            "parts": [{
                "name": "thing",
                "role": "do it",
                "candidates": ["o/m0", "o/m1", "o/m2", "o/m3", "o/m4", "o/m5", "o/m6", "o/m7"]
            }]
        }),
    )
    .await;
    let body = text(&out);
    assert!(body.contains("8 named candidates do not exist or failed"), "{body}");
    assert_eq!(
        body.lines().filter(|l| l.starts_with("- dropped ")).count(),
        5,
        "{body}"
    );
    assert!(body.contains("- dropped o/m4: does not exist"), "{body}");
    assert!(!body.contains("- dropped o/m5:"), "{body}");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario test builds the GitHub and PyPI mocks plus caps"
)]
async fn scout_python_caps_github_verify_and_pypi_to_five() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    // Web hits in descending order; p0 also comes from GitHub search, so it must not be inserted again.
    let hits: Vec<Value> = (0..=9)
        .rev()
        .map(|i| {
            json!({
                "title": format!("p{i}"),
                "url": format!("https://github.com/o/p{i}"),
                "content": "expert disk cache"
            })
        })
        .collect();
    mock_text(&server, "/search", &json!({"results": hits}).to_string()).await;
    mock_get(
        &server,
        "/search/repositories",
        json!({"items": [{
            "full_name": "o/p0",
            "html_url": "https://github.com/o/p0",
            "description": "zero",
            "stargazers_count": 1,
            "pushed_at": "2026-01-01T00:00:00Z"
        }]}),
    )
    .await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(r"^/repos/o/p[0-9]$"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({})))
        .mount(&server)
        .await;
    for i in 1..=5 {
        mock_get(
            &server,
            &format!("/pypi/p{i}/json"),
            json!({"info": {
                "summary": "expert disk cache",
                "license": "MIT"
            }, "releases": {"1.0": [{"upload_time_iso_8601": "2026-01-01T00:00:00Z"}]}}),
        )
        .await;
    }
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "expert disk cache",
            "stack": "python",
            "parts": [{"name": "expert disk", "role": "cache experts on disk"}]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    let requests = server.received_requests().await.unwrap();
    let paths: Vec<String> = requests.iter().map(|r| r.url.path().to_owned()).collect();
    let mut repos: Vec<&str> = paths
        .iter()
        .filter_map(|p| p.strip_prefix("/repos/o/"))
        .filter(|p| p.len() == 2 && p.starts_with('p'))
        .collect();
    repos.sort_unstable();
    assert_eq!(repos, ["p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8"], "{paths:?}");
    let mut pypi: Vec<&str> = paths
        .iter()
        .filter_map(|p| p.strip_prefix("/pypi/").and_then(|p| p.strip_suffix("/json")))
        .collect();
    pypi.sort_unstable();
    pypi.dedup();
    assert_eq!(pypi, ["p1", "p2", "p3", "p4", "p5"], "{paths:?}");
    for i in 1..=5 {
        assert!(
            body.contains(&format!("[p{i}](https://pypi.org/project/p{i}/)")),
            "{body}"
        );
    }
    assert_eq!(
        body.lines().filter(|l| l.starts_with("- dropped o/p")).count(),
        5,
        "{body}"
    );
    assert!(body.contains("- dropped o/p5: does not exist"), "{body}");
    assert!(!body.contains("- dropped o/p6:"), "{body}");
}
#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one scenario test builds the doc and README mocks")]
async fn project_search_doc_only_hits_readme_and_release_version() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/docs";
    mock_text(
        &server,
        "/search",
        &json!({"results": [{
            "title": "readme",
            "url": "https://github.com/o/docs/blob/main/README.md",
            "content": "readme"
        }]})
        .to_string(),
    )
    .await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-03-05T00:00:00Z",
            "default_branch": "main", "description": "docs tool"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(
        &server,
        &format!("/repos/{slug}/releases"),
        json!([{"tag_name": "v2", "name": "two", "body": "other", "published_at": "2026-03-01T00:00:00Z"}]),
    )
    .await;
    mock_get(&server, "/search/issues", json!({"items": []})).await;
    mock_get(
        &server,
        &format!("/repos/{slug}/git/trees/main"),
        json!({"tree": [
            {"type": "blob", "path": "docs/expert-cache.md"},
            {"type": "blob", "path": "docs/expert-cache-notes.md"},
            {"type": "blob", "path": "docs/unreleased-disk.md"},
            {"type": "blob", "path": "docs/random.md"},
            {"type": "tree", "path": "docs"}
        ]}),
    )
    .await;
    for (path, body) in [
        ("docs/expert-cache.md", "expert disk cache"),
        ("docs/expert-cache-notes.md", "unrelated"),
        ("docs/unreleased-disk.md", "expert disk"),
        ("docs/random.md", "unrelated"),
    ] {
        mock_text(&server, &format!("/{slug}/main/{path}"), body).await;
    }
    mock_text(
        &server,
        &format!("/{slug}/v2/docs/expert-cache.md"),
        "expert disk cache",
    )
    .await;
    mock_text(&server, &format!("/{slug}/main/README.md"), "unrelated").await;
    mock_text(&server, &format!("/{slug}/v2/README.md"), "expert disk cache").await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: use"), "{body}");
    assert!(
        body.contains("upstream already documents it: use it (update or port from upstream)"),
        "{body}"
    );
    assert!(body.contains("Version: has it in v2 (in release v2)"), "{body}");
    for want in [
        "- README.md (doc, in main, in v2)",
        "- docs/expert-cache.md (doc, in main, in v2)",
        "- docs/expert-cache-notes.md (doc, in main only)",
        "- docs/unreleased-disk.md (doc, in main only)",
    ] {
        assert!(body.contains(want), "{want} missing in {body}");
    }
    assert!(!body.contains("docs/random.md ("), "{body}");
    let ids: Vec<&str> = body
        .lines()
        .filter(|l| {
            l.starts_with("- ")
                && (l.contains(" (doc, ")
                    || l.contains(" (release, ")
                    || l.contains(" (pull, ")
                    || l.contains(" (issue, "))
        })
        .filter_map(|l| l.split_whitespace().nth(1))
        .collect();
    assert_eq!(
        ids,
        [
            "docs/expert-cache.md",
            "docs/expert-cache-notes.md",
            "docs/unreleased-disk.md",
            "README.md"
        ],
        "{body}"
    );
}

#[tokio::test]
async fn project_search_release_only_uses_release_version() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/rel";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-04-05T00:00:00Z",
            "default_branch": "main", "description": "rel tool"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(
        &server,
        &format!("/repos/{slug}/releases"),
        json!([
            {"tag_name": "v4", "name": "four", "body": "unrelated", "published_at": "2026-03-01T00:00:00Z"},
            {"tag_name": "v5", "name": "five", "body": "expert disk cache", "published_at": "2026-04-01T00:00:00Z"}
        ]),
    )
    .await;
    mock_get(&server, "/search/issues", json!({"items": []})).await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: use"), "{body}");
    assert!(
        body.contains("upstream release notes name it: use it (update or port from upstream)"),
        "{body}"
    );
    assert!(body.contains("Version: has it in v5 (in release v5)"), "{body}");
    assert!(body.contains("- v5 (release, released, in v5): five"), "{body}");
    assert!(!body.contains("v4 (release"), "{body}");
}

#[tokio::test]
async fn project_search_no_matching_items_retries_single_terms() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/none";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-04-05T00:00:00Z",
            "default_branch": "main", "description": "none tool"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(
        &server,
        "/search/issues",
        json!({"items": [{"number": 99, "title": "unrelated", "body": "nothing", "state": "open"}]}),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: write yourself"), "{body}");
    let requests = server.received_requests().await.unwrap();
    let searches = requests.iter().filter(|r| r.url.path() == "/search/issues").count();
    assert_eq!(searches, 5, "two all-state queries and three title fallbacks");
}

#[tokio::test]
async fn project_search_caps_pr_detail_fetches_at_five() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/prs";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-04-05T00:00:00Z",
            "default_branch": "main", "description": "prs"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    let mut items: Vec<Value> = vec![
        json!({
            "number": 1,
            "title": "expert disk cache",
            "body": "",
            "state": "open",
            "pull_request": {}
        }),
        json!({
            "number": 2,
            "title": "expert disk cache",
            "body": "",
            "state": "open",
            "pull_request": {}
        }),
    ];
    for number in 3..=9 {
        items.push(json!({
            "number": number,
            "title": "expert disk cache",
            "body": "",
            "state": "closed",
            "pull_request": {}
        }));
    }
    mock_get(&server, "/search/issues", json!({"items": items})).await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    let requests = server.received_requests().await.unwrap();
    let pulls: Vec<String> = requests
        .iter()
        .filter_map(|r| r.url.path().strip_prefix("/repos/o/prs/pulls/").map(str::to_owned))
        .collect();
    assert_eq!(pulls, ["3", "4", "5", "6", "7"], "{pulls:?}");
    assert!(body.contains("open upstream work #1"), "{body}");
}

#[tokio::test]
async fn project_search_repo_lookup_failure_is_noted() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/badrepo";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    Mock::given(method("GET"))
        .and(path(format!("/repos/{slug}")))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({})))
        .mount(&server)
        .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(&server, "/search/issues", json!({"items": []})).await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("GitHub repository lookup failed (500)"), "{body}");
    assert!(body.contains("Repository: o/badrepo · - · - stars"), "{body}");
}

#[tokio::test]
async fn project_search_open_pr_only_is_open_work() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/openpr";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-04-05T00:00:00Z",
            "default_branch": "main", "description": "open pr"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    mock_get(
        &server,
        "/search/issues",
        json!({"items": [{
            "number": 10,
            "title": "expert disk cache open",
            "body": "",
            "state": "open",
            "pull_request": {}
        }]}),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: adapt"), "{body}");
    assert!(
        body.contains("open upstream work #10: adapt it or wait for it"),
        "{body}"
    );
    assert!(body.contains("- #10 (pull, open): expert disk cache open"), "{body}");
    let details = out.details.expect("details");
    assert_eq!(details["hits"][0]["score"], 1.2);
}

#[tokio::test]
async fn scout_rust_registry_search_supplies_candidates() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    mock_get(
        &server,
        "/api/v1/crates",
        json!({"crates": [{
            "name": "only-crate",
            "description": "expert disk cache",
            "downloads": 5,
            "updated_at": "2026-01-01T00:00:00Z"
        }]}),
    )
    .await;
    mock_get(
        &server,
        "/api/v1/crates/only-crate",
        json!({
            "crate": {
                "name": "only-crate",
                "description": "expert disk cache",
                "downloads": 5,
                "newest_version": "1.0.0"
            },
            "versions": [{"num": "1.0.0", "license": "MIT", "created_at": "2026-01-01T00:00:00Z"}]
        }),
    )
    .await;
    mock_get(
        &server,
        "/api/v1/crates/only-crate/reverse_dependencies",
        json!({"meta": {"total": 0}, "versions": [], "dependencies": []}),
    )
    .await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "expert disk cache",
            "stack": "rust",
            "parts": [{"name": "expert disk cache", "role": "cache experts on disk"}]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(
        body.contains("- [only-crate](https://crates.io/crates/only-crate) · MIT · last release 2026-01-01"),
        "{body}"
    );
}

#[tokio::test]
async fn project_search_open_pr_below_five_closed_hits_is_not_open_work() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let slug = "o/mixed";
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(
        &server,
        &format!("/repos/{slug}"),
        json!({
            "full_name": slug, "stargazers_count": 3, "pushed_at": "2026-04-05T00:00:00Z",
            "default_branch": "main", "description": "mixed"
        }),
    )
    .await;
    mock_get(&server, &format!("/repos/{slug}/commits"), json!([])).await;
    mock_get(&server, &format!("/repos/{slug}/releases"), json!([])).await;
    let mut items: Vec<Value> = (1..=5)
        .map(|number| {
            json!({
                "number": number,
                "title": "expert disk cache",
                "body": "",
                "state": "closed"
            })
        })
        .collect();
    items.push(json!({
        "number": 6,
        "title": "expert",
        "body": "",
        "state": "open",
        "pull_request": {}
    }));
    mock_get(&server, "/search/issues", json!({"items": items})).await;
    mock_get(&server, &format!("/repos/{slug}/git/trees/main"), json!({"tree": []})).await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(&tool, json!({"goal": "expert disk cache", "project": slug})).await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert!(body.contains("### Verdict: adapt"), "{body}");
    assert!(
        body.contains("upstream mentions it but has not merged it: adapt the approach"),
        "{body}"
    );
    assert!(!body.contains("open upstream work #6"), "{body}");
}

#[tokio::test]
async fn scout_github_verify_cap_dedupes_duplicate_repositories() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    let mut items = vec![
        json!({"full_name": "o/dup", "html_url": "https://github.com/o/dup"}),
        json!({"full_name": "O/DUP", "html_url": "https://github.com/O/DUP"}),
    ];
    for i in 2..=9 {
        items.push(json!({"full_name": format!("o/r{i}"), "html_url": format!("https://github.com/o/r{i}")}));
    }
    mock_get(&server, "/search/repositories", json!({"items": items})).await;
    mock_get(&server, "/api/v1/crates", json!({"crates": []})).await;
    Mock::given(method("GET"))
        .and(wiremock::matchers::path_regex(r"^/repos/o/"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({})))
        .mount(&server)
        .await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "thing",
            "stack": "rust",
            "parts": [{"name": "thing", "role": "do it"}]
        }),
    )
    .await;
    assert!(!out.is_error, "{out:?}");
    let requests = server.received_requests().await.unwrap();
    let paths: Vec<String> = requests.iter().map(|r| r.url.path().to_owned()).collect();
    let dup_count = paths.iter().filter(|p| p.eq_ignore_ascii_case("/repos/o/dup")).count();
    assert_eq!(dup_count, 1, "{paths:?}");
    let repo_lookups = paths.iter().filter(|p| p.starts_with("/repos/o/")).count();
    assert_eq!(repo_lookups, 8, "{paths:?}");
}

#[tokio::test]
async fn scout_named_drop_is_not_repeated_for_the_same_search_candidate() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    mock_text(&server, "/search", r#"{"results":[]}"#).await;
    mock_get(&server, "/search/repositories", json!({"items": []})).await;
    mock_get(
        &server,
        "/api/v1/crates",
        json!({"crates": [{"name": "dupname", "description": "expert disk cache"}]}),
    )
    .await;
    mock_404(&server, "/api/v1/crates/dupname").await;
    let tool = reuse_scout_tool(
        config(&server, dir.path().to_path_buf()),
        bases(&server),
        Some(1_795_824_000_000),
    );
    let out = run(
        &tool,
        json!({
            "goal": "expert disk cache",
            "stack": "rust",
            "parts": [{"name": "expert cache", "role": "cache experts on disk", "candidates": ["dupname"]}]
        }),
    )
    .await;
    let body = text(&out);
    assert!(!out.is_error, "{body}");
    assert_eq!(body.matches("dropped dupname: does not exist").count(), 1, "{body}");
}
