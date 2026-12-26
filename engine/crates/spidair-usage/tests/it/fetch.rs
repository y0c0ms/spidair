#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on errors"
)]

//! The three fetchers against a local mock server: happy paths, HTTP errors, and the cache fallback.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use spidair_usage::{AuthStore, Endpoints, ProviderUsage, Status, Usage, load_auth};
use wiremock::matchers::{header, header_regex, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const OAUTH_TOKEN: &str = "tok-oauth-secret";
const API_KEY: &str = "sk-ant-api03-secret";

fn store(json: &str) -> AuthStore {
    let dir = tempfile::tempdir().unwrap();
    auth_in(dir.path(), json)
}

/// Writes `auth.json` into `dir` and loads it.
fn auth_in(dir: &Path, json: &str) -> AuthStore {
    std::fs::write(dir.join("auth.json"), json).unwrap();
    load_auth(&dir.join("auth.json"))
}

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

fn usage(server: &MockServer) -> Usage {
    Usage::with_endpoints(
        reqwest::Client::new(),
        Endpoints {
            anthropic: server.uri(),
            opencode: server.uri(),
            antigravity: server.uri(),
        },
    )
}

async fn mock_json(server: &MockServer, http_path: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(http_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

async fn mock_status(server: &MockServer, http_path: &str, status: u16, body: &str) {
    Mock::given(method("GET"))
        .and(path(http_path))
        .respond_with(ResponseTemplate::new(status).set_body_string(body.to_owned()))
        .mount(server)
        .await;
}

async fn one(usage: &Usage, id: &str, auth: &AuthStore, pairs: &[(&str, &str)]) -> ProviderUsage {
    usage.fetch_provider(id, auth, &env(pairs)).await.expect("connected")
}

#[tokio::test]
async fn oauth_reads_windows_and_extra_usage() {
    let server = MockServer::start().await;
    // The fetcher must send the bearer token and the beta and user-agent headers; otherwise the mock answers 404.
    Mock::given(method("GET"))
        .and(path("/api/oauth/usage"))
        .and(header("authorization", format!("Bearer {OAUTH_TOKEN}").as_str()))
        .and(header("user-agent", "claude-code/2.1.0"))
        // The beta list is comma-joined; an exact header matcher would not find one of its items.
        .and(header_regex("anthropic-beta", "oauth-2025-04-20"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "five_hour": {"utilization": 42.4, "resets_at": "2026-05-01T14:05:00+02:00"},
            // A percent, as the live endpoint sends it: 1 is 1 %, not a fraction that reads as 100 %.
            "seven_day": {"utilization": 1, "resets_at": "2026-05-05T00:00:00Z"},
            "seven_day_sonnet": {"utilization": "n/a"},
            "extra_usage": {"is_enabled": true, "used_credits": 1234, "monthly_limit": 5000}
        })))
        .mount(&server)
        .await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;

    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.label, "Anthropic");
    let windows: Vec<(&str, u8)> = res
        .windows
        .iter()
        .map(|w| (w.label.as_str(), w.utilization_pct))
        .collect();
    assert_eq!(windows, vec![("5h window", 42), ("7d window", 1)]);
    assert_eq!(res.windows[0].resets_at.as_deref(), Some("2026-05-01T14:05:00+02:00"));
    assert_eq!(res.balance.as_deref(), Some("Extra usage: $12.34 / $50.00"));
    assert!(res.note.is_none());
    assert!(res.error.is_none());
}

#[tokio::test]
async fn oauth_without_data_says_so() {
    let server = MockServer::start().await;
    mock_json(&server, "/api/oauth/usage", json!({})).await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.note.as_deref(), Some("connected (no window data returned)"));
}

#[tokio::test]
async fn oauth_401_is_an_expired_token_without_the_secret() {
    let server = MockServer::start().await;
    mock_status(&server, "/api/oauth/usage", 401, "{\"error\": \"invalid\"}").await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.status, Status::Error);
    assert_eq!(res.error.as_deref(), Some("HTTP 401 (unauthorized / expired token)"));
}

#[tokio::test]
async fn html_403_from_a_proxy_is_named_as_one() {
    let server = MockServer::start().await;
    mock_status(&server, "/api/oauth/usage", 403, "<!DOCTYPE html><html>corpprx</html>").await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 403 (blocked by proxy/firewall)"));
}

#[tokio::test]
async fn error_body_is_cut_and_a_echoed_credential_is_redacted() {
    let server = MockServer::start().await;
    let body = format!("bad   token\n{OAUTH_TOKEN} {}", "x".repeat(200));
    mock_status(&server, "/api/oauth/usage", 500, &body).await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    let error = res.error.unwrap();
    assert!(error.starts_with("HTTP 500: bad token ***"), "{error}");
    assert!(error.chars().count() <= "HTTP 500: ".len() + 100, "{error}");
    assert!(!error.contains(OAUTH_TOKEN));
}

#[tokio::test]
async fn api_key_reads_rate_limit_headers_and_balance() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("x-api-key", API_KEY))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("anthropic-ratelimit-requests-limit", "100")
                .insert_header("anthropic-ratelimit-requests-remaining", "25")
                .insert_header("anthropic-ratelimit-requests-reset", "2026-05-01T12:01:00Z")
                .insert_header("anthropic-ratelimit-tokens-limit", "1000")
                .insert_header("anthropic-ratelimit-tokens-remaining", "1000")
                .insert_header("anthropic-organization-credit-balance", "12.5")
                .set_body_json(json!({"data": []})),
        )
        .mount(&server)
        .await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;

    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.label, "Anthropic API");
    assert_eq!(res.windows.len(), 2);
    assert_eq!(res.windows[0].label, "Req limit");
    assert_eq!(res.windows[0].utilization_pct, 75);
    assert_eq!(res.windows[0].detail.as_deref(), Some("25/100 rem"));
    assert_eq!(res.windows[0].resets_at.as_deref(), Some("2026-05-01T12:01:00Z"));
    assert_eq!(res.windows[1].label, "Tok limit");
    assert_eq!(res.windows[1].utilization_pct, 0);
    assert_eq!(res.balance.as_deref(), Some("Balance: $12.50"));
}

#[tokio::test]
async fn admin_key_reads_the_cost_report_balance() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/organizations/cost_report"))
        .and(header("x-api-key", "sk-ant-admin-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"remaining_balance_usd": 7.5})))
        .mount(&server)
        .await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(
        &usage(&server),
        "anthropic-api",
        &auth,
        &[("ANTHROPIC_ADMIN_KEY", "sk-ant-admin-secret")],
    )
    .await;
    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.balance.as_deref(), Some("Balance: $7.50"));
    assert_eq!(res.windows, Vec::<spidair_usage::UsageWindow>::new());
    assert!(res.note.is_none());
}

#[tokio::test]
async fn admin_key_falls_back_to_the_latest_spend() {
    let server = MockServer::start().await;
    let body = json!({"data": [{"results": [{"amount": "250"}]}]});
    mock_json(&server, "/v1/organizations/cost_report", body).await;
    let auth = store(r#"{"anthropic-api": {"key": "sk-ant-admin-literal"}}"#);
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;
    assert_eq!(res.balance.as_deref(), Some("Recent spend: $2.50"));
}

#[tokio::test]
async fn api_key_without_headers_is_valid_with_a_hint() {
    let server = MockServer::start().await;
    mock_json(&server, "/v1/models", json!({})).await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;
    assert_eq!(
        res.note.as_deref(),
        Some("API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)")
    );
}

#[tokio::test]
async fn api_key_401_is_reported() {
    let server = MockServer::start().await;
    mock_status(&server, "/v1/models", 401, "{}").await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 401 (unauthorized / expired token)"));
}

/// The body captured from `https://opencode.ai/zen/go/v1/usage` on 2026-12-01: `percent` is a 0..100 percentage, so
/// `1` is one percent. A "looks like a fraction, multiply by 100" guess in `clamp_pct` reported 100 % for this account
/// (and Node's `clampPct` has the same bug), which is what the operator saw in the footer.
#[tokio::test]
async fn opencode_percent_is_a_percentage_not_a_fraction() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"usage": {
            "rolling": {"status": "ok", "percent": 1, "resetsAt": "2026-12-01T15:12:15.000Z"},
            "weekly": {"status": "ok", "percent": 11, "resetsAt": "2026-12-07T00:00:00.000Z"},
            "monthly": {"status": "ok", "percent": 5, "resetsAt": "2026-12-30T20:33:02.000Z"}
        }}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "OPENCODE_KEY_NAME"}}"#);
    let res = one(
        &usage(&server),
        "opencode-go",
        &auth,
        &[("OPENCODE_KEY_NAME", "oc-secret")],
    )
    .await;
    let got: Vec<(&str, u8)> = res
        .windows
        .iter()
        .map(|w| (w.label.as_str(), w.utilization_pct))
        .collect();
    assert_eq!(
        got,
        vec![("5h quota", 1), ("Weekly", 11), ("Monthly", 5)],
        "1 % stays 1 %, not 100 %"
    );
}

#[tokio::test]
async fn opencode_falls_back_to_the_second_url_and_reads_both_shapes() {
    let server = MockServer::start().await;
    mock_status(&server, "/zen/go/v1/usage", 500, "down").await;
    mock_json(
        &server,
        "/api/usage",
        json!({"usage": {
            "rolling": {"percent": 12.0, "resets_at": "2026-05-01T13:00:00Z"},
            "weekly": {"used": 30, "limit": 100, "status": "rate-limited"},
            "monthly": {"utilization": 90},
            "credits_remaining": 3
        }}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "OPENCODE_KEY_NAME"}}"#);
    let res = one(
        &usage(&server),
        "opencode-go",
        &auth,
        &[("OPENCODE_KEY_NAME", "oc-secret")],
    )
    .await;

    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.label, "OpenCode Go");
    let got: Vec<(&str, u8, Option<&str>)> = res
        .windows
        .iter()
        .map(|w| (w.label.as_str(), w.utilization_pct, w.detail.as_deref()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("5h quota", 12, None),
            ("Weekly", 30, Some("rate-limited")),
            ("Monthly", 90, None),
        ]
    );
    assert_eq!(res.windows[0].resets_at.as_deref(), Some("2026-05-01T13:00:00Z"));
    assert_eq!(res.balance.as_deref(), Some("Balance: $3.00"));
}

#[tokio::test]
async fn opencode_top_level_window_is_the_quota() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"utilization": 33, "resetAt": "2026-05-02T00:00:00Z"}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.windows.len(), 1);
    assert_eq!(res.windows[0].label, "Quota");
    assert_eq!(res.windows[0].utilization_pct, 33);
    assert_eq!(res.windows[0].resets_at.as_deref(), Some("2026-05-02T00:00:00Z"));
}

#[tokio::test]
async fn opencode_proxy_403_stops_the_search_at_once() {
    let server = MockServer::start().await;
    mock_status(&server, "/zen/go/v1/usage", 403, "Blocked by firewall").await;
    // The second URL must not be asked: the mock expects zero calls and fails the test when it gets one.
    Mock::given(method("GET"))
        .and(path("/api/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 403 (blocked by proxy/firewall)"));
}

#[tokio::test]
async fn opencode_unreadable_replies_report_the_last_error() {
    let server = MockServer::start().await;
    mock_status(&server, "/zen/go/v1/usage", 200, "not json").await;
    // /api/usage is unmatched: wiremock answers 404 with no body.
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 404"));
}

#[tokio::test]
async fn opencode_empty_object_is_connected_without_data() {
    let server = MockServer::start().await;
    mock_json(&server, "/zen/go/v1/usage", json!({"usage": {}})).await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.note.as_deref(), Some("connected"));
}

#[tokio::test]
async fn unconnected_or_unknown_providers_give_none() {
    let server = MockServer::start().await;
    let auth = store("{}");
    let fetcher = usage(&server);
    assert!(fetcher.fetch_provider("anthropic", &auth, &env(&[])).await.is_none());
    assert!(
        fetcher
            .fetch_provider("no-such-provider", &auth, &env(&[]))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn fetch_all_serves_the_cache_when_a_live_fetch_fails() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("usage-cache.json");
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));

    // First run: a good live fetch writes the cache.
    let good = MockServer::start().await;
    mock_json(
        &good,
        "/api/oauth/usage",
        json!({"five_hour": {"utilization": 60, "resets_at": "2026-05-01T14:00:00Z"}}),
    )
    .await;
    let first = usage(&good).fetch_all(&auth, &env(&[]), Some(&cache)).await;
    assert_eq!(first.len(), 1);
    assert!(first[0].cached_at_ms.is_none());

    let written: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    let entry = &written["anthropic"];
    assert!(entry["fetchedAt"].as_u64().unwrap() > 0, "{written}");
    assert_eq!(entry["result"]["id"], "anthropic");
    assert_eq!(entry["result"]["status"], "ok");
    assert_eq!(entry["result"]["windows"][0]["label"], "5h window");
    assert_eq!(entry["result"]["windows"][0]["utilizationPct"], 60);
    assert!(
        !written.to_string().contains(OAUTH_TOKEN),
        "the cache holds no credential"
    );

    // Second run: the provider is down. The cached good result is served, marked, with the error.
    let down = MockServer::start().await;
    let second = usage(&down).fetch_all(&auth, &env(&[]), Some(&cache)).await;
    let res = &second[0];
    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.windows[0].utilization_pct, 60);
    assert_eq!(res.error.as_deref(), Some("HTTP 404"));
    assert_eq!(res.cached_at_ms, Some(entry["fetchedAt"].as_u64().unwrap()));
    // Nothing changed on the live side, so the file is left as it was.
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(after, written);
}

#[tokio::test]
async fn failed_fetch_without_cache_is_an_error_result() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("usage-cache.json");
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let down = MockServer::start().await;
    let res = usage(&down).fetch_all(&auth, &env(&[]), Some(&cache)).await;
    assert_eq!(res[0].status, Status::Error);
    assert!(res[0].cached_at_ms.is_none());
    assert!(!cache.exists(), "nothing good to write");
}

#[tokio::test]
async fn cache_write_errors_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    // The cache's parent is a file, so the cache cannot be created: the results must still come back.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let cache = blocker.join("usage-cache.json");
    let server = MockServer::start().await;
    mock_json(&server, "/api/oauth/usage", json!({"seven_day": {"utilization": 5}})).await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = usage(&server).fetch_all(&auth, &env(&[]), Some(&cache)).await;
    assert_eq!(res[0].status, Status::Ok);
    assert_eq!(res[0].windows[0].label, "7d window");
}

#[tokio::test]
async fn no_connected_providers_means_no_results_and_no_cache_file() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("usage-cache.json");
    let server = MockServer::start().await;
    let res = usage(&server).fetch_all(&store("{}"), &env(&[]), Some(&cache)).await;
    assert_eq!(res, Vec::<ProviderUsage>::new());
    assert!(!cache.exists());
}

#[tokio::test]
async fn oauth_window_without_extra_usage_has_no_note() {
    let server = MockServer::start().await;
    mock_json(&server, "/api/oauth/usage", json!({"five_hour": {"utilization": 10}})).await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.windows.len(), 1);
    assert!(res.balance.is_none());
    assert!(res.note.is_none(), "a reply with a window has nothing to note");
}

#[tokio::test]
async fn api_key_does_not_read_a_balance_from_the_body() {
    let server = MockServer::start().await;
    mock_json(&server, "/v1/models", json!({"remaining_balance_usd": 7.5})).await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;
    assert!(res.balance.is_none(), "only an admin key reads the cost report");
    assert_eq!(
        res.note.as_deref(),
        Some("API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)")
    );
}

#[tokio::test]
async fn rate_limit_window_with_a_zero_limit_is_left_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("anthropic-ratelimit-requests-limit", "0")
                .insert_header("anthropic-ratelimit-requests-remaining", "0")
                .set_body_json(json!({})),
        )
        .mount(&server)
        .await;
    let auth = store(&format!(r#"{{"anthropic-api": {{"key": "{API_KEY}"}}}}"#));
    let res = one(&usage(&server), "anthropic-api", &auth, &[]).await;
    assert!(res.windows.is_empty(), "a zero limit has no share to show");
    assert_eq!(
        res.note.as_deref(),
        Some("API key valid (set ANTHROPIC_ADMIN_KEY for org credit balance)")
    );
}

#[tokio::test]
async fn html_error_page_without_a_doctype_is_named_as_html() {
    let server = MockServer::start().await;
    mock_status(&server, "/api/oauth/usage", 500, "<html><body>Oops</body></html>").await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 500"));
}

#[tokio::test]
async fn server_error_mentioning_a_proxy_keeps_its_own_status() {
    let server = MockServer::start().await;
    mock_status(&server, "/api/oauth/usage", 500, "upstream proxy timed out").await;
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&usage(&server), "anthropic", &auth, &[]).await;
    assert_eq!(res.error.as_deref(), Some("HTTP 500: upstream proxy timed out"));
}

#[tokio::test]
async fn refused_connection_is_a_request_failure_that_names_no_url() {
    // Loopback only: the port was bound and released just now, so nothing listens on it and the connect is refused.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let fetcher = Usage::with_endpoints(
        reqwest::Client::new(),
        Endpoints {
            anthropic: format!("http://127.0.0.1:{port}"),
            opencode: format!("http://127.0.0.1:{port}"),
            antigravity: format!("http://127.0.0.1:{port}"),
        },
    );
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let res = one(&fetcher, "anthropic", &auth, &[]).await;
    assert_eq!(res.status, Status::Error);
    assert_eq!(res.error.as_deref(), Some("request failed"));
}

#[tokio::test]
async fn opencode_server_error_naming_a_proxy_still_tries_the_second_url() {
    let server = MockServer::start().await;
    mock_status(&server, "/zen/go/v1/usage", 500, "proxy overloaded").await;
    mock_json(&server, "/api/usage", json!({"usage": {"rolling": {"percent": 7}}})).await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.status, Status::Ok);
    assert_eq!(res.windows.len(), 1);
    assert_eq!(res.windows[0].utilization_pct, 7);
}

#[tokio::test]
async fn opencode_null_reply_is_an_error_on_both_urls() {
    let server = MockServer::start().await;
    mock_json(&server, "/zen/go/v1/usage", Value::Null).await;
    mock_json(&server, "/api/usage", Value::Null).await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.status, Status::Error);
    assert_eq!(
        res.error.as_deref(),
        Some("Cannot read properties of null (reading 'usage')")
    );
}

#[tokio::test]
async fn opencode_array_usage_has_no_windows_even_with_top_level_fields() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"usage": [], "utilization": 40, "credits_remaining": 3}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.status, Status::Ok);
    assert!(res.windows.is_empty(), "an array holds no windows");
    assert!(res.balance.is_none());
    assert_eq!(res.note.as_deref(), Some("connected"));
}

#[tokio::test]
async fn opencode_window_without_balance_has_no_note() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"usage": {"rolling": {"percent": 7}}}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert_eq!(res.windows.len(), 1);
    assert!(res.note.is_none(), "a reply with a window has nothing to note");
}

#[tokio::test]
async fn opencode_window_with_a_zero_limit_is_left_out() {
    let server = MockServer::start().await;
    mock_json(
        &server,
        "/zen/go/v1/usage",
        json!({"usage": {"weekly": {"used": 5, "limit": 0}}}),
    )
    .await;
    let auth = store(r#"{"opencode-go": {"key": "oc-literal"}}"#);
    let res = one(&usage(&server), "opencode-go", &auth, &[]).await;
    assert!(res.windows.is_empty(), "a zero limit has no share to show");
    assert_eq!(res.note.as_deref(), Some("connected"));
}

#[tokio::test]
async fn a_cached_error_result_is_not_served_in_place_of_the_failure() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("usage-cache.json");
    let stored = json!({"anthropic": {"fetchedAt": 1_000, "result": {
        "id": "anthropic", "label": "Anthropic", "status": "error",
        "windows": [{"label": "5h window", "utilizationPct": 10}], "error": "old"
    }}});
    std::fs::write(&cache, stored.to_string()).unwrap();
    let auth = store(&format!(r#"{{"anthropic": {{"access": "{OAUTH_TOKEN}"}}}}"#));
    let down = MockServer::start().await;
    let res = usage(&down).fetch_all(&auth, &env(&[]), Some(&cache)).await;
    assert_eq!(res[0].status, Status::Error);
    assert_eq!(res[0].windows, Vec::<spidair_usage::UsageWindow>::new());
    assert_eq!(res[0].cached_at_ms, None);
    assert_eq!(res[0].error.as_deref(), Some("HTTP 404"));
}
