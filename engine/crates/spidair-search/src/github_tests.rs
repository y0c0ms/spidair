use std::str::FromStr;

use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const LOOPBACK: &str = "127.0.0.1/32";

fn blob(owner: &str, name: &str, git_ref: &str, file: &str) -> Target {
    Target::Blob {
        repo: Repo::new(owner, name).unwrap(),
        git_ref: git_ref.to_owned(),
        path: file.to_owned(),
    }
}

fn issue(owner: &str, name: &str, number: u64) -> Target {
    Target::Issue {
        repo: Repo::new(owner, name).unwrap(),
        number,
    }
}

fn pull(owner: &str, name: &str, number: u64) -> Target {
    Target::Pull {
        repo: Repo::new(owner, name).unwrap(),
        number,
    }
}

#[test]
fn parses_the_pages_it_reads() {
    let cases = [
        (
            "https://github.com/acme/tool/blob/main/src/lib.rs",
            Some(blob("acme", "tool", "main", "src/lib.rs")),
        ),
        (
            "https://www.github.com/acme/tool/blob/v1.2/docs/a%20b.md?plain=1#L3",
            Some(blob("acme", "tool", "v1.2", "docs/a%20b.md")),
        ),
        (
            "https://github.com/acme/tool.git/blob/abc/x",
            Some(blob("acme", "tool", "abc", "x")),
        ),
        (
            "https://github.com/acme/tool/issues/12",
            Some(issue("acme", "tool", 12)),
        ),
        (
            "https://github.com/acme/tool/issues/12/",
            Some(issue("acme", "tool", 12)),
        ),
        (
            "https://github.com/acme/tool/issues/12#issuecomment-9",
            Some(issue("acme", "tool", 12)),
        ),
        ("https://github.com/acme/tool/pull/3/", Some(pull("acme", "tool", 3))),
        ("http://github.com/acme/tool/pull/3?x=1", Some(pull("acme", "tool", 3))),
        // Not read by this module: the readable path runs.
        ("https://github.com/acme/tool", None),
        ("https://github.com/acme/tool/", None),
        ("https://github.com/acme/tool/tree/main/src", None),
        ("https://github.com/acme/tool/blob/main", None),
        ("https://github.com/acme/tool/pull/3/files", None),
        ("https://github.com/acme/tool/issues/12/comments", None),
        ("https://github.com/acme/tool/issues/abc", None),
        ("https://github.com/acme/tool/issues/0", None),
        ("https://github.com/acme/tool/releases/tag/v1", None),
        ("https://example.com/acme/tool/issues/12", None),
        ("https://gist.github.com/acme/tool/blob/main/x", None),
        ("file://github.com/acme/tool/issues/12", None),
        ("https://github.com/-bad/tool/issues/1", None),
        ("https://github.com/a--b/tool/issues/1", None),
        ("https://github.com/acme/../issues/1", None),
        ("https://github.com/acme/tool/issues/1.5", None),
        ("not a url", None),
    ];
    for (url, want) in cases {
        assert_eq!(parse(url), want, "{url}");
    }
}

#[test]
fn repo_names_follow_github_rules() {
    assert!(Repo::new("a", "b").is_some());
    assert!(Repo::new(&"a".repeat(39), "b").is_some());
    assert!(Repo::new(&"a".repeat(40), "b").is_none());
    assert!(Repo::new("", "b").is_none());
    assert!(Repo::new("a", "").is_none());
    assert!(Repo::new("a", "..").is_none());
    assert!(Repo::new("a", &"r".repeat(101)).is_none());
}

#[test]
fn fences_grow_past_the_longest_backtick_run() {
    assert_eq!(fenced("x"), "```\nx\n```");
    assert_eq!(fenced("a ``` b"), "````\na ``` b\n````");
}

fn file_mock(route: &str, body: &str) -> Mock {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body.to_owned(), "text/plain; charset=utf-8"))
}

/// Fetches `url` from the mock server, which stands for both the API and the raw host.
async fn run(server: &MockServer, url: &str) -> Result<Page, SearchError> {
    let target = parse(url).expect("a GitHub page this module reads");
    let allow = [Cidr::from_str(LOOPBACK).unwrap()];
    let client = ssrf::guarded_client(&allow, |builder| builder).unwrap();
    let bases = Bases {
        api: server.uri(),
        raw: server.uri(),
    };
    Fetcher {
        client: &client,
        allow: &allow,
        bases: &bases,
    }
    .fetch(url, &target)
    .await
}

#[tokio::test]
async fn blob_comes_from_the_raw_host_in_a_fence() {
    let server = MockServer::start().await;
    file_mock("/acme/tool/v1/src/lib.rs", "fn main() {}")
        .expect(1)
        .mount(&server)
        .await;
    let url = "https://github.com/acme/tool/blob/v1/src/lib.rs";
    let page = run(&server, url).await.unwrap();
    assert_eq!(page.title, "acme/tool - src/lib.rs");
    assert_eq!(page.url, url);
    assert_eq!(page.text, "**src/lib.rs** at `v1`\n\n```\nfn main() {}\n```");
    assert_eq!(page.inline_limit, Some(MAX_INLINE_CHARS));
}

#[tokio::test]
async fn blob_missing_or_binary_is_an_error() {
    let server = MockServer::start().await;
    let url = "https://github.com/acme/tool/blob/main/gone.txt";
    Mock::given(method("GET"))
        .and(path("/acme/tool/main/gone.txt"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let err = run(&server, url).await.unwrap_err();
    assert!(err.to_string().contains("404"), "{err}");
    Mock::given(method("GET"))
        .and(path("/acme/tool/main/logo.png"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(vec![0x89, 0, 1], "image/png"))
        .mount(&server)
        .await;
    let err = run(&server, "https://github.com/acme/tool/blob/main/logo.png")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("binary body"), "{err}");
}

#[tokio::test]
async fn issue_shows_body_and_comments_with_the_api_headers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/7"))
        .and(header("accept", ACCEPT))
        .and(header("user-agent", USER_AGENT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "Crash on start", "state": "closed", "closed_at": "2026-01-03T00:00:00Z",
            "user": {"login": "ann"}, "created_at": "2026-01-01T00:00:00Z", "body": "It panics."
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/7/comments"))
        .and(query_param("per_page", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"user": {"login": "bob"}, "created_at": "2026-01-02T00:00:00Z", "body": "Same here."},
            {"user": {"login": "cy"}, "created_at": "2026-01-02T01:00:00Z", "body": ""}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let page = run(&server, "https://github.com/acme/tool/issues/7").await.unwrap();
    assert_eq!(page.title, "acme/tool#7: Crash on start");
    let want = "- type: issue\n- state: closed, closed 2026-01-03T00:00:00Z\n- author: ann\n- created: \
        2026-01-01T00:00:00Z\n\n## Body\nIt panics.\n\n## Comments (first page, up to 100)\n\
        ### bob 2026-01-02T00:00:00Z\nSame here.\n\n### cy 2026-01-02T01:00:00Z\n(empty)";
    assert_eq!(page.text, want);
}

#[tokio::test]
async fn issue_without_body_or_comments() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/8"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "Empty", "state": "open", "user": {"login": "ann"}, "created_at": "t", "body": null
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/8/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let page = run(&server, "https://github.com/acme/tool/issues/8").await.unwrap();
    assert!(page.text.contains("## Body\n(empty)"), "{}", page.text);
    assert!(
        page.text.ends_with("## Comments (first page, up to 100)\nnone"),
        "{}",
        page.text
    );
}

#[tokio::test]
async fn pull_shows_review_comments_and_changed_files() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/pulls/3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "Add retry", "state": "closed", "merged_at": "2026-02-01T00:00:00Z", "draft": false,
            "user": {"login": "dev"}, "created_at": "2026-01-30T00:00:00Z", "body": "Retries 3 times.",
            "base": {"ref": "main"}, "head": {"ref": "retry"},
            "additions": 12, "deletions": 2, "changed_files": 2
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/3/comments"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"user": {"login": "rev"}, "created_at": "t1", "body": "Nice."}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/pulls/3/comments"))
        .and(query_param("per_page", "100"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"user": {"login": "rev"}, "created_at": "t2", "body": "Use backoff.", "path": "src/net.rs", "line": 40}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/pulls/3/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"filename": "src/net.rs", "status": "modified", "additions": 10},
            {"filename": "src/retry.rs", "status": "added", "additions": 2}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    let page = run(&server, "https://github.com/acme/tool/pull/3").await.unwrap();
    assert_eq!(page.title, "acme/tool#3: Add retry");
    let want = "- type: pull request\n- state: closed, merged 2026-02-01T00:00:00Z\n- author: dev\n- branch: main <- \
        retry\n- changes: +12 -2, 2 files\n- created: 2026-01-30T00:00:00Z\n\n## Body\nRetries 3 times.\n\n\
        ## Changed files (first page, up to 100 of 2 in total)\n- modified src/net.rs\n- added src/retry.rs\n\n\
        ## Review comments (first page, up to 100)\n### rev t2 on src/net.rs:40\nUse backoff.\n\n\
        ## Comments (first page, up to 100)\n### rev t1\nNice.";
    assert_eq!(page.text, want);
}

#[tokio::test]
async fn api_404_and_rate_limit_are_errors_without_retry() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/404"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let err = run(&server, "https://github.com/acme/tool/issues/404")
        .await
        .unwrap_err();
    assert!(matches!(err, SearchError::Http(_)), "{err}");
    assert!(err.to_string().contains("404"), "{err}");

    for status in [403, 429] {
        let server = MockServer::start().await;
        // A pull request fetches four endpoints at once; each one refuses, so whichever error lands first is the same.
        for api_path in [
            "/repos/acme/tool/pulls/9",
            "/repos/acme/tool/issues/9/comments",
            "/repos/acme/tool/pulls/9/comments",
            "/repos/acme/tool/pulls/9/files",
        ] {
            Mock::given(method("GET"))
                .and(path(api_path))
                .respond_with(ResponseTemplate::new(status).set_body_string("API rate limit exceeded"))
                .mount(&server)
                .await;
        }
        let err = run(&server, "https://github.com/acme/tool/pull/9").await.unwrap_err();
        assert!(matches!(err, SearchError::Blocked(_)), "{err}");
        let text = err.to_string();
        assert!(text.contains("unauthenticated rate limit"), "{text}");
        assert!(text.contains("Wait before trying again"), "{text}");
        assert!(
            !text.contains("rate limit exceeded"),
            "the reply body is not echoed: {text}"
        );

        // An issue asks for one endpoint first: exactly one request shows that the refusal is not retried.
        Mock::given(method("GET"))
            .and(path("/repos/acme/tool/issues/10"))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
        let err = run(&server, "https://github.com/acme/tool/issues/10")
            .await
            .unwrap_err();
        assert!(matches!(err, SearchError::Blocked(_)), "{err}");
    }
}

#[tokio::test]
async fn non_json_api_reply_is_a_parse_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/tool/issues/5"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&server)
        .await;
    let err = run(&server, "https://github.com/acme/tool/issues/5").await.unwrap_err();
    assert!(matches!(err, SearchError::Parse(_)), "{err}");
}

#[test]
fn default_bases_are_github() {
    let bases = Bases::default();
    assert_eq!(bases.api, "https://api.github.com");
    assert_eq!(bases.raw, "https://raw.githubusercontent.com");
}
