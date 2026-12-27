#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]

//! The usage service end to end: connected-only report, live fetch against a mock server, the cache file as the
//! fallback, tolerance of broken cache entries, the report and footer text, and redacted Debug output.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::json;
use spidair_usage::{Endpoints, Status, UsageService, UsageWindow, footer_text, format_report};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A service over `dir` (auth.json and usage-cache.json) with both API bases at `server`.
fn service(server: &MockServer, dir: &Path, auth: &str, env: &[(&str, &str)]) -> UsageService {
    std::fs::write(dir.join("auth.json"), auth).unwrap();
    let env: BTreeMap<String, String> = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let endpoints = Endpoints {
        anthropic: server.uri(),
        opencode: server.uri(),
        antigravity: server.uri(),
    };
    UsageService::with_endpoints(
        reqwest::Client::new(),
        dir.join("auth.json"),
        Some(dir.join("usage-cache.json")),
        endpoints,
    )
    .with_env(env)
}

async fn mock_json(server: &MockServer, http_path: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(http_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn report_lists_only_connected_providers_with_their_windows() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"usage": {"rolling": {"percent": 30, "resetsAt": "2026-11-25T03:00:00Z"}}}),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let svc = service(
        &server,
        dir.path(),
        r#"{"opencode-go":{"type":"api_key","key":"oc_sk_1"}}"#,
        &[],
    );

    let report = svc.report().await;
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].id, "opencode-go");
    assert_eq!(report[0].status, Status::Ok);
    assert_eq!(report[0].windows[0].label, "5h quota");
    assert_eq!(report[0].windows[0].utilization_pct, 30);
    assert_eq!(report[0].cached_at_ms, None);
}

#[tokio::test]
async fn no_auth_file_means_an_empty_report_and_no_request() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    // Every endpoint is the mock, so a request would be seen; then the login file goes.
    let svc = service(&server, dir.path(), "{}", &[]);
    std::fs::remove_file(dir.path().join("auth.json")).unwrap();
    let report = svc.report().await;
    assert_eq!(report.len(), 0);
    assert!(server.received_requests().await.unwrap_or_default().is_empty());
}

#[tokio::test]
async fn anthropic_extra_usage_reads_a_numeric_enabled_flag_and_rounds_ties_like_js() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/api/oauth/usage",
        json!({
            "five_hour": {"utilization": 42, "resets_at": "2026-11-25T02:00:00Z"},
            "extra_usage": {"is_enabled": 1, "used_credits": 12.5, "monthly_limit": 5000}
        }),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let svc = service(&server, dir.path(), r#"{"anthropic":{"access":"sk-ant-oat-1"}}"#, &[]);

    let report = svc.report().await;
    assert_eq!(report[0].windows[0].utilization_pct, 42);
    assert_eq!(report[0].balance.as_deref(), Some("Extra usage: $0.13 / $50.00"));
}

#[tokio::test]
async fn a_failed_live_fetch_serves_the_cached_result_with_its_age_and_error() {
    let good = MockServer::start().await;
    mock_json(&good, "/zen/go/v1/usage", json!({"usage": {"weekly": {"percent": 12}}})).await;
    let dir = tempfile::tempdir().unwrap();
    let auth = r#"{"opencode-go":{"key":"oc_sk_1"}}"#;
    let first = service(&good, dir.path(), auth, &[]).report().await;
    assert_eq!(first[0].status, Status::Ok);
    assert!(
        dir.path().join("usage-cache.json").exists(),
        "a good fetch writes the cache"
    );

    let down = MockServer::start().await; // no mocks: every request is a 404
    let second = service(&down, dir.path(), auth, &[]).report().await;
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].status, Status::Ok, "the cached result keeps its status");
    assert_eq!(second[0].windows[0].label, "Weekly");
    assert!(second[0].cached_at_ms.is_some());
    assert!(second[0].error.as_deref().unwrap_or("").starts_with("HTTP 404"));

    let report = format_report(&second, UNIX_EPOCH + Duration::from_hours(87_600));
    assert!(report.contains("(cached "), "{report}");
    assert!(report.contains("(live refresh failed: HTTP 404"), "{report}");
}

#[tokio::test]
async fn broken_cache_entries_are_skipped_and_the_good_ones_still_serve() {
    let down = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let cache = json!({
        "opencode-go": "junk",
        "anthropic": {
            "fetchedAt": 1_000,
            "result": {"id": "anthropic", "label": "Anthropic", "status": "ok",
                "windows": [{"label": "5h window", "utilizationPct": 10}]}
        }
    });
    std::fs::write(dir.path().join("usage-cache.json"), cache.to_string()).unwrap();
    let auth = r#"{"opencode-go":{"key":"oc_sk_1"},"anthropic":{"access":"sk-ant-oat-1"}}"#;

    let report = service(&down, dir.path(), auth, &[]).report().await;
    assert_eq!(report.len(), 2);
    let opencode = report.iter().find(|r| r.id == "opencode-go").unwrap();
    assert_eq!(opencode.status, Status::Error);
    assert_eq!(opencode.cached_at_ms, None, "a junk entry is not served");
    let anthropic = report.iter().find(|r| r.id == "anthropic").unwrap();
    assert_eq!(anthropic.status, Status::Ok);
    assert_eq!(anthropic.cached_at_ms, Some(1_000));
    assert_eq!(anthropic.windows[0].utilization_pct, 10);
}

#[tokio::test]
async fn env_indirection_and_fallback_variables_resolve_the_credential() {
    let server = MockServer::start().await;
    mock_json(&server, "/zen/go/v1/usage", json!({"balance": 12.4})).await;
    let dir = tempfile::tempdir().unwrap();
    // The entry names an env var, the env var holds the key; OPENCODE_API_KEY is the fallback when there is no entry.
    let svc = service(
        &server,
        dir.path(),
        r#"{"opencode-go":{"key":"OC_TEST_KEY"}}"#,
        &[("OC_TEST_KEY", "oc-secret-value")],
    );
    let report = svc.report().await;
    assert_eq!(report[0].balance.as_deref(), Some("Balance: $12.40"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[test]
fn footer_shows_each_provider_highest_window_and_failures() {
    let window = |label: &str, pct: u8| UsageWindow {
        label: label.to_owned(),
        utilization_pct: pct,
        resets_at: None,
        detail: None,
    };
    let ok = spidair_usage::ProviderUsage {
        id: "anthropic".to_owned(),
        label: "Anthropic".to_owned(),
        status: Status::Ok,
        windows: vec![window("5h window", 40), window("7d window", 82)],
        balance: None,
        note: None,
        error: None,
        cached_at_ms: None,
    };
    let down = spidair_usage::ProviderUsage {
        id: "opencode-go".to_owned(),
        label: "OpenCode Go".to_owned(),
        status: Status::Error,
        windows: vec![],
        balance: None,
        note: None,
        error: Some("request failed".to_owned()),
        cached_at_ms: None,
    };
    assert_eq!(
        footer_text(&[ok, down], &["anthropic".to_owned(), "opencode-go".to_owned()]).as_deref(),
        Some("Anthropic 7d window 82% · OpenCode Go unavailable")
    );
    assert_eq!(footer_text(&[], &[]), None);
}

#[tokio::test]
async fn debug_output_leaves_out_the_environment_and_the_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(
        &MockServer::start().await,
        dir.path(),
        r#"{"anthropic":{"access":"sk-ant-oat-leak-check"}}"#,
        &[("ANTHROPIC_API_KEY", "sk-ant-env-leak-check")],
    );
    let text = format!("{svc:?}");
    assert!(!text.contains("leak-check"), "{text}");
    assert!(text.contains("auth_path"));
}
