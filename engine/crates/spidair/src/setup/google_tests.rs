//! Provider build for the Google routes: `google-antigravity` from a stored login (Code Assist) and a Vertex model from
//! gcloud ADC, against fake servers. Fake values only.

use std::path::Path;

use serde_json::{Value, json};
use spidair::config::AuthSource;
use spidair_import::Paths;
use spidair_types::{CancelToken, Model, Secret, StreamRequest, UserMessage};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::google_adc::AdcSource;
use crate::google_oauth::{ClientLookup, ClientMissing, Endpoints, fake_client};

const ACCESS: &str = "FAKE-G-ACCESS-0001";
const NEW_ACCESS: &str = "FAKE-G-ACCESS-0002";
const ADC: &str = "FAKE-ADC-ACCESS-0001";
const FAR: i64 = 4_102_444_800_000;

fn sse() -> ResponseTemplate {
    let chunk = json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hello there"}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}});
    let wrapped = json!({"response": chunk});
    ResponseTemplate::new(200).set_body_raw(format!("data: {wrapped}\n\ndata: {chunk}\n\n"), "text/event-stream")
}

fn model(provider: &str, api: &str, base_url: String) -> Model {
    Model {
        id: "gemini-3-flash-preview".into(),
        name: "m".into(),
        provider: provider.into(),
        api: api.into(),
        base_url,
        context_window: 100_000,
        max_tokens: 8_000,
        ..Model::default()
    }
}

fn write_login(store: &Path, expires: i64) {
    let login = json!({"google-antigravity": {"type": "oauth", "access": ACCESS, "refresh": "FAKE-G-REFRESH-0001",
        "expires": expires, "projectId": "fake-proj-1"}});
    std::fs::write(store, login.to_string()).unwrap();
}

fn oauth_auth(store: &Path, expires: i64) -> AuthSource {
    AuthSource::OAuthAccess {
        token: Secret(ACCESS.into()),
        expires_ms: expires,
        store: store.to_owned(),
    }
}

fn endpoints(server: &MockServer) -> Endpoints {
    Endpoints {
        token_url: format!("{}/token", server.uri()),
        code_assist: server.uri(),
        client: ClientLookup::fixed(fake_client()),
        ..Endpoints::default()
    }
}

/// The whole stream of one `hi` turn, as JSON text.
async fn run(provider: &dyn Provider, model: &Model) -> String {
    let mut req = StreamRequest::new(model.clone());
    req.messages = vec![UserMessage::new("hi").into()];
    let mut rx = provider.stream(req, CancelToken::new());
    let mut seen = Vec::new();
    while let Some(event) = rx.recv().await {
        seen.push(event);
    }
    serde_json::to_string(&seen).unwrap()
}

fn no_adc() -> AdcSource {
    panic!("a Code Assist model does not read ADC")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_antigravity_login_builds_a_code_assist_provider() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1internal:streamGenerateContent"))
        .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
        .respond_with(sse())
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("auth.json");
    write_login(&store, FAR);
    let m = model("google-antigravity", "google-gemini-cli", server.uri());
    let auth = oauth_auth(&store, FAR);
    let p = build_provider_in(&m, Some(&auth), CacheOptions::default(), &endpoints(&server), no_adc).unwrap();
    let out = run(p.as_ref(), &m).await;
    assert!(out.contains("hello there"), "{out}");
    let seen = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&seen[0].body).unwrap();
    assert_eq!(
        body["project"], "fake-proj-1",
        "the stored project goes with the request"
    );
    assert!(!out.contains(ACCESS), "no token in the events");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_antigravity_login_is_refreshed_before_the_first_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": NEW_ACCESS, "expires_in": 3600})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:streamGenerateContent"))
        .and(header("authorization", format!("Bearer {NEW_ACCESS}").as_str()))
        .respond_with(sse())
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("auth.json");
    write_login(&store, 1);
    let m = model("google-antigravity", "google-gemini-cli", server.uri());
    let auth = oauth_auth(&store, 1);
    let p = build_provider_in(&m, Some(&auth), CacheOptions::default(), &endpoints(&server), no_adc).unwrap();
    assert!(run(p.as_ref(), &m).await.contains("hello there"));
    let stored = crate::google_oauth::stored(&store).unwrap().unwrap();
    assert_eq!(stored.tokens.access.0, NEW_ACCESS, "the refreshed login is stored");
    assert_eq!(stored.project_id, "fake-proj-1", "the project is kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_refresh_keeps_the_stored_token_and_the_request_says_it_was_rejected() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1internal:streamGenerateContent"))
        .respond_with(ResponseTemplate::new(401).set_body_string("{}"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("auth.json");
    write_login(&store, 1);
    let m = model("google-antigravity", "google-gemini-cli", server.uri());
    let auth = oauth_auth(&store, 1);
    let p = build_provider_in(&m, Some(&auth), CacheOptions::default(), &endpoints(&server), no_adc).unwrap();
    let out = run(p.as_ref(), &m).await;
    assert!(
        out.contains("rejected") && out.contains("/login google-antigravity"),
        "{out}"
    );
    assert!(!out.contains(ACCESS), "no token in the events");
    let seen = server.received_requests().await.unwrap();
    let sent = seen
        .iter()
        .find(|r| r.url.path() == "/v1internal:streamGenerateContent")
        .expect("the stream request");
    let authorization = sent.headers.get("authorization").and_then(|v| v.to_str().ok());
    let want = format!("Bearer {ACCESS}");
    assert_eq!(authorization, Some(want.as_str()), "the stored token is the one sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_login_without_an_oauth_client_says_what_to_set() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("auth.json");
    write_login(&store, 1);
    let m = model("google-antigravity", "google-gemini-cli", "http://127.0.0.1:1".into());
    let auth = oauth_auth(&store, 1);
    let missing = ClientMissing {
        looked: vec!["the environment".into()],
    };
    let ep = Endpoints {
        client: ClientLookup::missing(missing.clone()),
        ..Endpoints::default()
    };
    let err = build_provider_in(&m, Some(&auth), CacheOptions::default(), &ep, no_adc)
        .err()
        .expect("an error");
    assert!(err.to_string().contains(&missing.to_string()), "{err}");
    // A valid login needs no client to be used.
    write_login(&store, FAR);
    let auth = oauth_auth(&store, FAR);
    assert!(build_provider_in(&m, Some(&auth), CacheOptions::default(), &ep, no_adc).is_ok());
}

#[test]
fn a_missing_antigravity_login_is_a_config_error_naming_login() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("auth.json");
    let m = model("google-antigravity", "google-gemini-cli", String::new());
    let auth = oauth_auth(&store, FAR);
    let err = build_provider_in(&m, Some(&auth), CacheOptions::default(), &Endpoints::default(), no_adc)
        .err()
        .unwrap();
    assert!(
        matches!(&err, Error::Config(t) if t.contains("/login google-antigravity")),
        "{err}"
    );
}

fn paths(bin: &Path, config: &Path) -> Paths {
    Paths {
        home: None,
        appdata: None,
        localappdata: None,
        xdg_data: None,
        xdg_config: None,
        path_dirs: vec![bin.to_path_buf()],
        windows: false,
        pi_agent_dir: None,
        cloudsdk_config: Some(config.to_path_buf()),
        gemini_direct: None,
    }
}

#[cfg(unix)]
fn fake_gcloud(bin: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let file = bin.join("gcloud");
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_vertex_model_without_a_key_gets_its_token_from_gcloud_adc() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(
            "/v1/projects/fake-proj-1/locations/global/publishers/google/models/gemini-3-flash-preview:streamGenerateContent",
        ))
        .and(header("authorization", format!("Bearer {ADC}").as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                format!(
                    "data: {}\n\n",
                    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "vertex ok"}]}, "finishReason": "STOP"}]})
                ),
                "text/event-stream",
            ),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    fake_gcloud(dir.path(), &format!("echo {ADC}"));
    let base = format!(
        "{}/v1/projects/fake-proj-1/locations/global/publishers/google",
        server.uri()
    );
    let m = model("google-vertex:fake-proj-1", "google-vertex", base);
    let source = AdcSource::with_paths(paths(dir.path(), dir.path()));
    let p = build_provider_in(&m, None, CacheOptions::default(), &Endpoints::default(), || source).unwrap();
    let out = run(p.as_ref(), &m).await;
    assert!(out.contains("vertex ok"), "{out}");
    assert!(!out.contains(ADC), "no token in the events");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_adc_failure_names_the_gcloud_login_command() {
    let dir = tempfile::tempdir().unwrap();
    fake_gcloud(dir.path(), "exit 1");
    let m = model("google-vertex:p", "google-vertex", "http://127.0.0.1:9".into());
    let source = AdcSource::with_paths(paths(dir.path(), dir.path()));
    let err = build_provider_in(&m, None, CacheOptions::default(), &Endpoints::default(), || source)
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("gcloud auth application-default login"), "{err}");
    assert!(err.starts_with("config: google-vertex: Google ADC"), "{err}");
}

#[test]
fn a_keyless_model_of_another_api_does_not_read_adc() {
    let m = model("local", "openai-completions", "http://127.0.0.1:9/v1".into());
    build_provider_in(&m, None, CacheOptions::default(), &Endpoints::default(), no_adc).unwrap();
}
