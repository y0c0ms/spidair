#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on errors"
)]

//! The Google Antigravity quota against a local mock server: the families from the model ids, the per-model rows, the
//! request shape, the errors, and the credential the host hands in.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::json;
use spidair_types::{BoxFuture, Secret};
use spidair_usage::{
    AntigravityCredential, AntigravityLogin, AuthStore, Endpoints, ProviderUsage, Status, Usage, UsageWindow, load_auth,
};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const FIXTURE: &str = include_str!("fixtures/antigravity-models.json");
const TOKEN: &str = "FAKE-AG-TOKEN-0001";
const PROJECT: &str = "fake-project-1";

/// A login that hands out a fixed credential, or fails with its text.
#[derive(Debug)]
struct FakeLogin(Result<(), String>);

impl AntigravityLogin for FakeLogin {
    fn credential(&self) -> BoxFuture<'_, Result<AntigravityCredential, String>> {
        let result = match &self.0 {
            Ok(()) => Ok(AntigravityCredential {
                token: Secret(TOKEN.to_owned()),
                project_id: PROJECT.to_owned(),
            }),
            Err(text) => Err(text.clone()),
        };
        Box::pin(async move { result })
    }
}

fn auth() -> AuthStore {
    let dir = tempfile::tempdir().unwrap();
    let json = r#"{"google-antigravity": {"type": "oauth", "access": "FAKE-AG-STORED-0001", "refresh": "FAKE-AG-REFRESH-0001", "expires": 4102444800000, "projectId": "fake-project-1"}}"#;
    std::fs::write(dir.path().join("auth.json"), json).unwrap();
    load_auth(&dir.path().join("auth.json"))
}

fn usage(server: &MockServer, login: Result<(), String>) -> Usage {
    Usage::with_endpoints(
        reqwest::Client::new(),
        Endpoints {
            anthropic: server.uri(),
            opencode: server.uri(),
            antigravity: server.uri(),
        },
    )
    .with_antigravity_login(Arc::new(FakeLogin(login)))
}

async fn fetch(usage: &Usage) -> ProviderUsage {
    usage
        .fetch_provider("google-antigravity", &auth(), &BTreeMap::new())
        .await
        .expect("connected")
}

/// (label, used percent, reset) of each row.
fn rows(windows: &[UsageWindow]) -> Vec<(String, u8, Option<String>)> {
    windows
        .iter()
        .map(|w| (w.label.clone(), w.utilization_pct, w.resets_at.clone()))
        .collect()
}

fn row(label: &str, pct: u8, reset: &str) -> (String, u8, Option<String>) {
    (label.to_owned(), pct, Some(reset.to_owned()))
}

async fn mock_models(server: &MockServer, body: &str) {
    Mock::given(method("POST"))
        .and(path("/v1internal:fetchAvailableModels"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(body_json(json!({"project": PROJECT})))
        .respond_with(ResponseTemplate::new(200).set_body_string(body.to_owned()))
        .mount(server)
        .await;
}

#[tokio::test]
async fn families_show_their_lowest_share_and_differing_models_get_rows() {
    let server = MockServer::start().await;
    mock_models(&server, FIXTURE).await;
    let got = fetch(&usage(&server, Ok(()))).await;

    assert_eq!(got.status, Status::Ok);
    assert_eq!(got.id, "google-antigravity");
    assert_eq!(got.label, "Google Antigravity");
    assert_eq!(
        rows(&got.windows),
        vec![
            // Gemini: the models differ, so each has a row under the family's (the lowest share, 60 % used).
            row("Gemini", 60, "2026-12-10T05:00:00Z"),
            row("gemini-fake-flash", 10, "2026-12-10T03:00:00Z"),
            row("gemini-fake-pro-high", 60, "2026-12-10T05:00:00Z"),
            // Claude: both models identical, so the family row only.
            row("Claude", 25, "2026-12-10T04:00:00Z"),
            // Other: the model without quota info is left out.
            row("Other models", 0, "2026-12-10T06:00:00Z"),
        ]
    );
    assert_eq!(got.note, None);
}

#[tokio::test]
async fn an_empty_reply_is_connected_without_windows() {
    let server = MockServer::start().await;
    // The mock matches only the bearer token and the project, so a request without them would fail the fetch.
    mock_models(&server, r#"{"models": {}}"#).await;
    let got = fetch(&usage(&server, Ok(()))).await;
    assert_eq!(got.status, Status::Ok);
    assert_eq!(rows(&got.windows), Vec::new());
    assert_eq!(got.note.as_deref(), Some("connected (no quota data returned)"));
}

#[tokio::test]
async fn a_reset_time_without_a_fraction_counts_as_exhausted() {
    let server = MockServer::start().await;
    mock_models(
        &server,
        r#"{"models": {"gemini-fake-spent": {"quotaInfo": {"resetTime": "2026-12-10T07:00:00Z"}}, "gemini-fake-out-of-range": {"quotaInfo": {"remainingFraction": -0.5}}}}"#,
    )
    .await;
    let got = fetch(&usage(&server, Ok(()))).await;
    // The out-of-range fraction has no reset and is clamped to 0, so it is 100 % used too, but without a reset time.
    assert_eq!(
        rows(&got.windows),
        vec![
            ("Gemini".to_owned(), 100, Some("2026-12-10T07:00:00Z".to_owned())),
            ("gemini-fake-out-of-range".to_owned(), 100, None),
            (
                "gemini-fake-spent".to_owned(),
                100,
                Some("2026-12-10T07:00:00Z".to_owned())
            ),
        ]
    );
}

#[tokio::test]
async fn a_refused_token_is_an_error_that_names_no_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1internal:fetchAvailableModels"))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!("token {TOKEN} was rejected")))
        .mount(&server)
        .await;
    let got = fetch(&usage(&server, Ok(()))).await;
    assert_eq!(got.status, Status::Error);
    let error = got.error.unwrap();
    assert_eq!(error, "HTTP 401 (unauthorized / expired token)");
    assert!(!error.contains(TOKEN));
}

#[tokio::test]
async fn a_login_that_cannot_be_read_is_the_error_text() {
    let server = MockServer::start().await;
    let got = fetch(&usage(
        &server,
        Err("google-antigravity login is missing; run /login".to_owned()),
    ))
    .await;
    assert_eq!(got.status, Status::Error);
    assert_eq!(
        got.error.as_deref(),
        Some("google-antigravity login is missing; run /login")
    );
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "no request without a credential"
    );
}

#[tokio::test]
async fn without_a_login_source_the_report_is_an_error() {
    let server = MockServer::start().await;
    let no_login = Usage::with_endpoints(
        reqwest::Client::new(),
        Endpoints {
            anthropic: server.uri(),
            opencode: server.uri(),
            antigravity: server.uri(),
        },
    );
    let got = fetch(&no_login).await;
    assert_eq!(got.status, Status::Error);
    assert_eq!(got.error.as_deref(), Some("no Google sign-in to read the quota with"));
}
