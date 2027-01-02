//! OAuth for HTTP MCP servers, against a fake authorization server and MCP endpoint (wiremock). Covers the login
//! (discovery, dynamic registration, PKCE, state), the stored token (bearer, refresh, file mode, refusal of a
//! world-readable file) and the login prompt when there is no usable token.

#![expect(clippy::expect_used, reason = "test fixtures: a bad fixture should fail the test")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use rmcp::model::ProtocolVersion;
use rmcp::transport::auth::{CredentialStore, StoredCredentials};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use spidair_mcp::auth::{Login, TokenStore};
use spidair_mcp::client::McpServer;
use spidair_mcp::config::ServerSpec;
use spidair_types::{CancelToken, ContentBlock};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// What the fake authorization server issued, and what it saw.
#[derive(Default)]
struct Issued {
    /// (code, PKCE challenge) for each authorization request.
    codes: Vec<(String, String)>,
    /// Refresh-token grants answered.
    refreshes: usize,
}

/// The MCP endpoint: answers JSON-RPC over HTTP, and wants one of `accept` as the bearer token.
struct Mcp {
    accept: Vec<&'static str>,
    resource: String,
}

impl Respond for Mcp {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let bearer = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if !bearer.is_some_and(|t| self.accept.contains(&t)) {
            let challenge = format!("Bearer resource_metadata=\"{}\"", self.resource);
            return ResponseTemplate::new(401).insert_header("www-authenticate", challenge.as_str());
        }
        let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
            return ResponseTemplate::new(400);
        };
        let result = match body["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": ProtocolVersion::V_2025_06_18.to_string(),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0"}
            }),
            Some("notifications/initialized") => return ResponseTemplate::new(202),
            Some("tools/list") => json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
            Some("tools/call") => {
                let said = body["params"]["arguments"]["text"].as_str().unwrap_or("?");
                json!({"content": [{"type": "text", "text": format!("echo: {said}")}]})
            }
            _ => return ResponseTemplate::new(400),
        };
        let reply = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
        ResponseTemplate::new(200).set_body_json(reply)
    }
}

/// The fake authorization server (metadata, registration, authorize, token) and MCP endpoint, mounted on one server.
struct Fake {
    server: MockServer,
    issued: Arc<Mutex<Issued>>,
}

impl Fake {
    fn base(&self) -> String {
        self.server.uri()
    }

    fn mcp_url(&self) -> String {
        format!("{}/mcp", self.base())
    }

    async fn start(accept: Vec<&'static str>) -> Self {
        let server = MockServer::start().await;
        let base = server.uri();
        let resource = format!("{base}/mcp");
        let issued = Arc::new(Mutex::new(Issued::default()));
        let protected = json!({"resource": resource, "authorization_servers": [base]});
        let as_meta = json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        });
        for route in [
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-protected-resource/mcp",
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(protected.clone()))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(as_meta))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/register"))
            .respond_with(Register)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/authorize"))
            .respond_with(Authorize { issued: issued.clone() })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(Token { issued: issued.clone() })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(405))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(Mcp { accept, resource })
            .mount(&server)
            .await;
        Self { server, issued }
    }
}

/// Dynamic client registration: issues `dyn-client` and echoes the redirect URIs it was asked for.
struct Register;

impl Respond for Register {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let uris = body["redirect_uris"].clone();
        ResponseTemplate::new(201).set_body_json(json!({"client_id": "dyn-client", "redirect_uris": uris}))
    }
}

/// The authorization endpoint: redirects to the client's redirect URI with a fresh code and the same state.
struct Authorize {
    issued: Arc<Mutex<Issued>>,
}

impl Respond for Authorize {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let query: BTreeMap<String, String> = req.url.query_pairs().into_owned().collect();
        let (Some(redirect), Some(state), Some(challenge)) = (
            query.get("redirect_uri"),
            query.get("state"),
            query.get("code_challenge"),
        ) else {
            return ResponseTemplate::new(400);
        };
        let mut issued = self.issued.lock().expect("lock");
        let code = format!("code-{}", issued.codes.len() + 1);
        issued.codes.push((code.clone(), challenge.clone()));
        let location = format!("{redirect}?code={code}&state={state}");
        ResponseTemplate::new(302).insert_header("location", location.as_str())
    }
}

/// The token endpoint: checks the PKCE verifier for `authorization_code`, and the refresh token for `refresh_token`.
struct Token {
    issued: Arc<Mutex<Issued>>,
}

impl Token {
    fn tokens(access: &str, refresh: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access,
            "token_type": "bearer",
            "expires_in": 3600,
            "refresh_token": refresh,
        }))
    }
}

impl Respond for Token {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let form: BTreeMap<String, String> = Url::parse(&format!("http://x/?{}", String::from_utf8_lossy(&req.body)))
            .map(|u| u.query_pairs().into_owned().collect())
            .unwrap_or_default();
        match form.get("grant_type").map(String::as_str) {
            Some("authorization_code") => {
                let verifier = form.get("code_verifier").map_or("", String::as_str);
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                let issued = self.issued.lock().expect("lock");
                let known = issued
                    .codes
                    .iter()
                    .any(|(code, expected)| Some(code) == form.get("code") && *expected == challenge);
                if known {
                    Token::tokens("access-1", "refresh-1")
                } else {
                    ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"}))
                }
            }
            Some("refresh_token") if form.get("refresh_token").map(String::as_str) == Some("refresh-1") => {
                self.issued.lock().expect("lock").refreshes += 1;
                Token::tokens("access-2", "refresh-2")
            }
            _ => ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})),
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// A stored token file body. Times are Unix seconds.
fn creds(access: &str, refresh: &str, received_at: u64, expires_in: u64) -> StoredCredentials {
    serde_json::from_value(json!({
        "client_id": "dyn-client",
        "token_response": {
            "access_token": access,
            "token_type": "bearer",
            "expires_in": expires_in,
            "refresh_token": refresh,
        },
        "granted_scopes": [],
        "token_received_at": received_at,
        "issuer": null,
    }))
    .expect("stored credentials")
}

async fn save(dir: &Path, server: &str, creds: StoredCredentials) -> TokenStore {
    let store = TokenStore::new(dir, server).expect("store");
    store.save(creds).await.expect("save");
    store
}

fn web(fake: &Fake, dir: &Path) -> McpServer {
    let spec = ServerSpec::Http {
        url: fake.mcp_url(),
        headers: BTreeMap::new(),
    };
    McpServer::new("web", spec).with_auth_dir(dir.to_owned())
}

/// Does `text` hold any of the token values the fake issues?
fn holds_token(text: &str) -> bool {
    ["access-1", "access-2", "refresh-1", "refresh-2"]
        .iter()
        .any(|t| text.contains(t))
}

#[tokio::test]
async fn no_token_asks_for_login_without_token_text() {
    let fake = Fake::start(vec!["access-1"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let err = web(&fake, dir.path())
        .list_tools()
        .await
        .expect_err("401 without token");
    let text = err.to_string();
    assert!(
        text.contains("login required")
            && text.contains("mcp__spidair__login")
            && text.contains("spidair mcp auth web"),
        "{text}"
    );
    assert!(!holds_token(&text), "{text}");
}

#[tokio::test]
async fn stored_token_is_sent_and_list_works() {
    let fake = Fake::start(vec!["access-1"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    save(dir.path(), "web", creds("access-1", "refresh-1", now(), 3600)).await;
    let tools = web(&fake, dir.path()).list_tools().await.expect("list with bearer");
    assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["echo"]);
    assert_eq!(
        fake.issued.lock().expect("lock").refreshes,
        0,
        "a valid token is not refreshed"
    );
}

#[tokio::test]
async fn expired_token_refreshes_once_and_request_succeeds() {
    let fake = Fake::start(vec!["access-2"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    // Received at the epoch with a one-hour lifetime: long expired.
    let store = save(dir.path(), "web", creds("access-1", "refresh-1", 0, 3600)).await;
    let tools = web(&fake, dir.path()).list_tools().await.expect("list after refresh");
    assert_eq!(tools.len(), 1);
    assert_eq!(fake.issued.lock().expect("lock").refreshes, 1);
    let stored = store.expires_at().expect("reads");
    assert!(
        stored.is_some_and(|at| at > now() - 5),
        "refreshed token has a new expiry: {stored:?}"
    );
    let text = std::fs::read_to_string(store.path()).expect("token file");
    assert!(
        text.contains("access-2") && text.contains("refresh-2"),
        "file holds the new tokens"
    );
}

/// A server that revoked a token answers 401 before the token's own expiry: it is refreshed once, and the call goes on.
#[tokio::test]
async fn a_token_rejected_before_its_expiry_is_refreshed_once_and_the_call_succeeds() {
    let fake = Fake::start(vec!["access-2"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    save(dir.path(), "web", creds("access-1", "refresh-1", now(), 3600)).await;
    let server = web(&fake, dir.path());
    let result = server
        .call_tool("echo", json!({"text": "hi"}), &CancelToken::new())
        .await
        .expect("the call after the refresh");
    let [ContentBlock::Text(text)] = &result.content[..] else {
        panic!("{result:?}")
    };
    assert_eq!((text.text.as_str(), result.is_error), ("echo: hi", false));
    server.list_tools().await.expect("the same session goes on");
    assert_eq!(
        fake.issued.lock().expect("lock").refreshes,
        1,
        "one refresh for all of it"
    );
}

#[tokio::test]
async fn a_refused_refresh_asks_for_a_login_without_token_text() {
    let fake = Fake::start(vec!["access-2"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    save(dir.path(), "web", creds("access-1", "refresh-9", now(), 3600)).await;
    let err = web(&fake, dir.path())
        .list_tools()
        .await
        .expect_err("nothing to sign in with");
    let text = err.to_string();
    assert!(text.contains("login required"), "{text}");
    assert!(!holds_token(&text) && !text.contains("refresh-9"), "{text}");
}

/// A server with an API key header: it is on every request, and a server that redirects gets neither the key nor the
/// request to where it points.
#[tokio::test]
async fn the_configured_headers_are_sent_and_a_redirect_is_not_followed() {
    let elsewhere = MockServer::start().await;
    let redirecting = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", format!("{}/mcp", elsewhere.uri()).as_str()))
        .mount(&redirecting)
        .await;
    let spec = ServerSpec::Http {
        url: format!("{}/mcp", redirecting.uri()),
        headers: BTreeMap::from([("X-Key".to_owned(), "QZX-HEADER-1".to_owned())]),
    };
    let err = McpServer::new("web", spec)
        .list_tools()
        .await
        .expect_err("a redirect is no answer");
    assert!(!err.to_string().contains("QZX-HEADER-1"), "{err}");
    let asked = redirecting.received_requests().await.expect("recorded");
    assert!(!asked.is_empty());
    for request in &asked {
        let key = request.headers.get("x-key").and_then(|v| v.to_str().ok());
        assert_eq!(key, Some("QZX-HEADER-1"));
    }
    assert!(elsewhere.received_requests().await.expect("recorded").is_empty());
}

#[tokio::test]
async fn a_header_value_that_cannot_be_sent_is_refused_by_name_only() {
    let spec = ServerSpec::Http {
        url: "http://127.0.0.1:1/mcp".into(),
        headers: BTreeMap::from([("X-Key".to_owned(), "QZX-HEADER-2\n".to_owned())]),
    };
    let err = McpServer::new("web", spec)
        .list_tools()
        .await
        .expect_err("refused")
        .to_string();
    assert!(err.contains("invalid value for header X-Key"), "{err}");
    assert!(!err.contains("QZX-HEADER-2"), "{err}");
}

#[tokio::test]
async fn login_stores_token_with_mode_600_and_pkce() {
    let fake = Fake::start(vec!["access-1"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let store = TokenStore::new(dir.path(), "web").expect("store");
    let redirect = "http://127.0.0.1:9/callback";
    let login = Login::start(&fake.mcp_url(), store.clone(), redirect)
        .await
        .expect("start");
    let auth_url = login.authorization_url().to_owned();
    assert!(auth_url.contains("code_challenge_method=S256"), "{auth_url}");
    // The browser: follow the authorize URL without following its redirect.
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let reply = browser.get(&auth_url).send().await.expect("authorize");
    let location = reply
        .headers()
        .get("location")
        .expect("redirect")
        .to_str()
        .expect("ascii")
        .to_owned();
    let query = Url::parse(&location)
        .expect("redirect url")
        .query()
        .expect("query")
        .to_owned();
    let expires = login.finish(&query).await.expect("finish");
    assert!(expires.is_some_and(|at| at > now()), "{expires:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.path()).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let tools = web(&fake, dir.path()).list_tools().await.expect("list after login");
    assert_eq!(tools.len(), 1);
}

#[tokio::test]
async fn login_refuses_state_that_does_not_match() {
    let fake = Fake::start(vec!["access-1"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let store = TokenStore::new(dir.path(), "web").expect("store");
    let login = Login::start(&fake.mcp_url(), store.clone(), "http://127.0.0.1:9/callback")
        .await
        .expect("start");
    let err = login
        .finish("code=code-1&state=not-the-state")
        .await
        .expect_err("state mismatch");
    assert!(err.to_string().contains("state does not match"), "{err}");
    assert!(!store.path().exists(), "no token stored after a refused state");
}

#[cfg(unix)]
#[tokio::test]
async fn world_readable_token_file_is_refused_with_path_only() {
    use std::os::unix::fs::PermissionsExt;
    let fake = Fake::start(vec!["access-1"]).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let store = save(dir.path(), "web", creds("access-1", "refresh-1", now(), 3600)).await;
    std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let err = web(&fake, dir.path()).list_tools().await.expect_err("refused");
    let text = err.to_string();
    assert!(
        text.contains("web.json") && text.contains("readable by other users"),
        "{text}"
    );
    assert!(!holds_token(&text), "{text}");
}

#[tokio::test]
async fn debug_output_has_no_token_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = save(dir.path(), "web", creds("access-1", "refresh-1", now(), 3600)).await;
    let loaded = store.load().await.expect("load").expect("present");
    let text = format!("{store:?} {loaded:?}");
    assert!(!holds_token(&text), "{text}");
    assert!(text.contains("dyn-client"), "{text}");
}

#[tokio::test]
async fn a_token_expires_its_lifetime_after_it_was_received() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = save(dir.path(), "web", creds("access-1", "refresh-1", 1_700_000_000, 3600)).await;
    assert_eq!(store.expires_at().expect("reads"), Some(1_700_003_600));
}

/// "No token" would send the user to sign in again; the file that is in the way has to be named.
#[tokio::test]
async fn a_token_file_that_cannot_be_opened_is_an_error_and_not_a_missing_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_dir = dir.path().join("mcp-auth");
    let store = TokenStore::new(&auth_dir, "web").expect("store");
    // What refuses the open differs: Windows calls a path through a file "not found", and opens no folder.
    if cfg!(windows) {
        std::fs::create_dir_all(store.path()).expect("mkdir");
    } else {
        std::fs::write(&auth_dir, "a file where the folder belongs").expect("write");
    }
    let err = store.expires_at().expect_err("cannot be opened").to_string();
    assert!(err.contains("web.json"), "{err}");
}

#[tokio::test]
async fn clearing_a_token_removes_its_file_and_says_so_when_it_cannot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = save(dir.path(), "web", creds("access-1", "refresh-1", now(), 3600)).await;
    store.clear().await.expect("removed");
    assert!(!store.path().exists());
    store.clear().await.expect("nothing to remove is fine");
    // Something that is no token file: it stays, and the caller hears of it.
    std::fs::create_dir(store.path()).expect("mkdir");
    let err = store.clear().await.expect_err("a folder is not removed").to_string();
    assert!(err.contains("web.json"), "{err}");
    assert!(store.path().is_dir());
}
