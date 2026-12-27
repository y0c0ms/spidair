//! The Codex answer against a fake backend: the request shape, the event stream and its citations, the refusals, the
//! status errors, the token refresh, and the missing login. No real network, no real credential: the fixtures are a
//! temporary `auth.json` and a local server, and no test prints a token.

use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use spidair_types::{CancelToken, ToolContext, ToolOutcome};
use tempfile::TempDir;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::codex::auth::{self, ACCOUNT_CLAIM, PROVIDER};

/// The account id the fixture tokens carry.
const ACCOUNT: &str = "acct-fake";
/// The refresh token of the fixture login. Not a secret.
const REFRESH: &str = "refresh-fake";
/// The refresh token the fake token endpoint rotates to. Not a secret.
const REFRESH_NEW: &str = "refresh-new";

/// The access token of the fixtures: an unsigned JWT whose payload carries the `ChatGPT` account id. Not a secret.
fn access() -> String {
    access_with("base")
}

fn access_with(extra: &str) -> String {
    let claims = json!({ACCOUNT_CLAIM: {"chatgpt_account_id": ACCOUNT}, "extra": extra});
    format!("header.{}.signature", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

/// A temporary agent dir holding the `auth.json` of the fixtures.
fn agent_dir(expires_in_ms: i64, with_login: bool) -> TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    if with_login {
        let auth = json!({
            PROVIDER: {
                "type": "oauth",
                "access": access(),
                "refresh": REFRESH,
                "expires": auth::now_ms() + expires_in_ms,
                "accountId": ACCOUNT,
            },
            "other-provider": {"type": "api_key", "key": "FAKE-KEY-OTHER-0001"}
        });
        std::fs::write(dir.path().join("auth.json"), auth.to_string()).expect("auth.json");
    }
    dir
}

/// The answer asked for through the fake server, with a login that is not expired.
async fn ask_on(server: &MockServer, dir: &TempDir) -> Result<Answer, SearchError> {
    ask_on_cancelling(server, dir, &CancelToken::new()).await
}

async fn ask_on_cancelling(server: &MockServer, dir: &TempDir, cancel: &CancelToken) -> Result<Answer, SearchError> {
    let opts = Opts {
        endpoints: Endpoints {
            responses: format!("{}/codex/responses", server.uri()),
            token: format!("{}/oauth/token", server.uri()),
        },
        auth_file: dir.path().join("auth.json"),
        timeout: Duration::from_secs(10),
    };
    ask(&reqwest::Client::new(), &opts, "which LTS is current?", cancel).await
}

/// One server-sent event.
fn event(value: &Value) -> String {
    format!("data: {value}\n\n")
}

/// The events of an answer that searched and cited two pages, one of them with `OpenAI`'s marketing parameter.
fn searched_events() -> String {
    [
        json!({"type": "response.created", "response": {"id": "resp_1", "model": "gpt-5.2-codex"}}),
        json!({"type": "response.web_search_call.in_progress"}),
        json!({"type": "response.output_item.done", "item": {"type": "web_search_call", "action": {"sources": [
            {"type": "url", "url": "https://example.com/lts?utm_source=openai", "title": "The LTS page"},
            {"type": "url", "url": "https://example.org/second"},
        ]}}}),
        json!({"type": "response.output_text.delta", "delta": "The current LTS is"}),
        json!({"type": "response.output_item.done", "item": {"type": "message", "content": [{
            "type": "output_text",
            "text": "The current LTS is 6.0.",
            "annotations": [
                {"type": "url_citation", "url": "https://example.com/lts?utm_source=openai", "title": "The LTS page", "start_index": 0, "end_index": 10},
                {"type": "url_citation", "url": "https://example.net/third", "title": "A third page"},
            ],
        }]}}),
        json!({"type": "response.completed", "response": {"id": "resp_1", "model": "gpt-5.2-codex", "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}}),
    ]
    .into_iter()
    .map(|value| event(&value))
    .collect()
}

#[test]
fn the_request_is_the_codex_web_search_request() {
    let body = body("which LTS is current?");
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert_eq!(body["include"], json!(["web_search_call.action.sources"]));
    assert_eq!(
        body["tools"],
        json!([{"type": "web_search", "search_context_size": "high"}])
    );
    assert_eq!(body["tool_choice"], json!({"type": "web_search"}));
    assert_eq!(body["input"][0]["role"], "user");
    assert_eq!(body["input"][0]["content"][0]["type"], "input_text");
    assert_eq!(body["input"][0]["content"][0]["text"], "which LTS is current?");
    assert!(
        body["instructions"]
            .as_str()
            .is_some_and(|i| i.contains("Search the web"))
    );
}

#[tokio::test]
async fn an_answer_with_citations_returns_its_text_and_its_pages() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let access = access();
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .and(header("authorization", format!("Bearer {access}")))
        .and(header("chatgpt-account-id", ACCOUNT))
        .and(header("originator", ORIGINATOR))
        .and(header("accept", "text/event-stream"))
        .and(body_string_contains("which LTS is current?"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(searched_events(), "text/event-stream"))
        .mount(&server)
        .await;
    let answer = ask_on(&server, &dir).await.expect("an answer");
    assert_eq!(answer.text, "The current LTS is 6.0.");
    assert_eq!(
        answer.sources,
        [
            Source {
                title: "The LTS page".to_owned(),
                url: "https://example.com/lts".to_owned()
            },
            Source {
                title: "https://example.org/second".to_owned(),
                url: "https://example.org/second".to_owned()
            },
            Source {
                title: "A third page".to_owned(),
                url: "https://example.net/third".to_owned()
            },
        ],
        "the marketing parameter is stripped, the pages keep the order they arrived in, each once"
    );
    assert_eq!(answer.model, "gpt-5.2-codex");
}

#[tokio::test]
async fn the_deltas_are_the_answer_when_no_finished_item_arrives() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events = [
        json!({"type": "response.web_search_call.completed"}),
        json!({"type": "response.output_text.delta", "delta": "Split "}),
        json!({"type": "response.output_text.delta", "delta": "across events."}),
        json!({"type": "response.completed", "response": {"model": "gpt-5.2-codex"}}),
    ]
    .into_iter()
    .map(|value| event(&value))
    .collect::<String>();
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let answer = ask_on(&server, &dir).await.expect("an answer");
    assert_eq!(answer.text, "Split across events.");
    assert_eq!(answer.sources, []);
}

#[tokio::test]
async fn an_answer_without_a_web_search_is_refused() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events = [
        json!({"type": "response.created", "response": {"model": "gpt-5.2-codex"}}),
        json!({"type": "response.output_item.done", "item": {"type": "message", "content": [
            {"type": "output_text", "text": "From memory: 6.0."}
        ]}}),
        json!({"type": "response.completed", "response": {"model": "gpt-5.2-codex"}}),
    ]
    .into_iter()
    .map(|value| event(&value))
    .collect::<String>();
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("a refusal");
    assert_eq!(err.to_string(), format!("unavailable: {NO_SEARCH}"));
}

#[tokio::test]
async fn a_rejected_login_says_what_to_use_instead() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(401).set_body_string("{\"error\":\"unauthorized\"}"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("a rejected login");
    let text = err.to_string();
    assert!(text.contains("HTTP 401"), "{text}");
    assert!(
        text.contains("use gemini_answer or web_search"),
        "the model is told what it can do instead: {text}"
    );
    assert!(
        !text.contains(&access()) && !text.contains(REFRESH),
        "no token in {text}"
    );
}

#[tokio::test]
async fn a_rate_limit_is_its_own_error() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(429).set_body_string("usage limit reached"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("a rate limit");
    assert!(matches!(err, SearchError::Blocked(_)), "{err:?}");
    assert!(err.to_string().contains("usage limit reached"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_login_is_refreshed_and_written_back() {
    let server = MockServer::start().await;
    let dir = agent_dir(-60 * 1000, true);
    let new_access = access_with("refreshed");
    let new_refresh = "refresh-new-other";
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains(format!("refresh_token={REFRESH}")))
        .and(body_string_contains("client_id=app_EMoamEEZ73f0CkXaXp7hrann"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": new_access,
            "refresh_token": new_refresh,
            "expires_in": 3600,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .and(header("authorization", format!("Bearer {new_access}")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(searched_events(), "text/event-stream"))
        .mount(&server)
        .await;
    let before = auth::now_ms();
    let answer = ask_on(&server, &dir).await.expect("an answer");
    assert_eq!(answer.text, "The current LTS is 6.0.");
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("auth.json")).expect("auth.json")).expect("JSON");
    let entry = &stored[PROVIDER];
    assert_eq!(entry["type"], "oauth");
    assert_eq!(entry["access"], new_access, "the new token is stored and sent");
    assert_eq!(entry["refresh"], new_refresh, "the rotated refresh token is kept");
    assert_eq!(entry["accountId"], ACCOUNT);
    assert_eq!(
        stored["other-provider"],
        json!({"type": "api_key", "key": "FAKE-KEY-OTHER-0001"}),
        "other logins in auth.json are untouched"
    );
    let expires = entry["expires"].as_i64().expect("a whole number of milliseconds");
    assert!(
        (expires - (before + 3_600_000)).abs() < 10_000,
        "expires_in seconds become milliseconds, not seconds: {expires}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(dir.path().join("auth.json"))
            .expect("auth.json")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "auth.json stays owner-only");
    }
    assert!(!dir.path().join("auth.json.lock").exists(), "the lock is released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_with_six_minutes_left_is_not_refreshed_and_four_minutes_is() {
    let server = MockServer::start().await;
    let token_mock = Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access_with("refreshed"),
            "refresh_token": "refresh-new",
            "expires_in": 3600,
        })))
        .expect(1)
        .mount_as_scoped(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(searched_events(), "text/event-stream"))
        .mount(&server)
        .await;
    let six = agent_dir(6 * 60 * 1000, true);
    ask_on(&server, &six).await.expect("an answer without refresh");
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == "/oauth/token")
            .count(),
        0,
        "six minutes left is more than the five-minute margin"
    );
    let four = agent_dir(4 * 60 * 1000, true);
    ask_on(&server, &four).await.expect("an answer after refresh");
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path() == "/oauth/token")
            .count(),
        1,
        "four minutes left is inside the five-minute margin"
    );
    drop(token_mock);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_token_whose_new_access_token_has_no_account_id_keeps_the_stored_one() {
    let server = MockServer::start().await;
    let dir = agent_dir(-60 * 1000, true);
    let bare_access = format!(
        "header.{}.signature",
        URL_SAFE_NO_PAD.encode(json!({"sub": "someone"}).to_string())
    );
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": bare_access,
            "refresh_token": "refresh-bare",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .and(header("authorization", format!("Bearer {bare_access}")))
        .and(header("chatgpt-account-id", ACCOUNT))
        .respond_with(ResponseTemplate::new(200).set_body_raw(searched_events(), "text/event-stream"))
        .mount(&server)
        .await;
    let answer = ask_on(&server, &dir).await.expect("the stored account id is kept");
    assert_eq!(answer.text, "The current LTS is 6.0.");
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("auth.json")).expect("auth.json")).expect("JSON");
    assert_eq!(stored[PROVIDER]["accountId"], ACCOUNT);
}

/// The lock of the sign-in file in `dir`, as a holder with the pid `owner` left it when it last touched it `ago`.
#[cfg(unix)]
fn left_lock(dir: &TempDir, owner: u32, ago: Duration) -> PathBuf {
    let lock = dir.path().join("auth.json.lock");
    std::fs::create_dir_all(&lock).unwrap();
    std::fs::write(lock.join("owner"), owner.to_string()).unwrap();
    let touched = std::time::SystemTime::now() - ago;
    std::fs::File::open(&lock).unwrap().set_modified(touched).unwrap();
    lock
}

/// The engine's sign-in takes the same lock and names its pid in it. A holder that died is taken over at once; one that lives is
/// taken over only when it has not touched the lock for two minutes; and a live one is waited for.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_of_a_dead_or_hung_holder_is_taken_over_and_a_live_one_waited_for() {
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    gone.wait().unwrap();
    let (dead, live) = (gone.id(), std::process::id());
    let (now, long_ago) = (Duration::ZERO, Duration::from_secs(180));
    for (owner, ago, taken) in [(dead, now, true), (live, long_ago, true), (live, now, false)] {
        let server = MockServer::start().await;
        let dir = agent_dir(-60 * 1000, true);
        let lock = left_lock(&dir, owner, ago);
        let fresh = ResponseTemplate::new(200).set_body_json(json!({
            "access_token": access_with("refreshed"),
            "refresh_token": REFRESH_NEW,
            "expires_in": 3600,
        }));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(fresh)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/codex/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(searched_events(), "text/event-stream"))
            .mount(&server)
            .await;
        let what = format!("owner alive: {}, touched {ago:?} ago", owner == live);
        let answer = tokio::time::timeout(Duration::from_secs(3), ask_on(&server, &dir)).await;
        assert_eq!(answer.is_ok(), taken, "{what}");
        assert_eq!(
            lock.join("owner").exists(),
            !taken,
            "{what}: a live holder's lock is left alone"
        );
    }
}

/// The holder touches the lock before its longest step, so the two minutes count from there.
#[cfg(unix)]
#[test]
fn a_holder_that_goes_on_makes_its_lock_fresh_again() {
    let dir = agent_dir(60 * 60 * 1000, true);
    let lock = auth::Lock::acquire(&dir.path().join("auth.json")).expect("free");
    let folder = dir.path().join("auth.json.lock");
    let old = std::time::SystemTime::now() - Duration::from_secs(100);
    std::fs::File::open(&folder).unwrap().set_modified(old).unwrap();
    lock.keep_fresh().unwrap();
    let age = std::fs::metadata(&folder).unwrap().modified().unwrap().elapsed();
    assert!(age.unwrap_or_default() < Duration::from_secs(50));
}

/// A holder that slept past the two minutes and goes on does not remove the lock of the one that took over.
#[test]
fn a_codex_holder_that_was_taken_over_leaves_the_new_lock_alone() {
    let dir = agent_dir(60 * 60 * 1000, true);
    let lock = auth::Lock::acquire(&dir.path().join("auth.json")).expect("free");
    let owner = dir.path().join("auth.json.lock/owner");
    std::fs::write(&owner, "4242\n7").unwrap();
    drop(lock);
    assert_eq!(std::fs::read_to_string(&owner).unwrap(), "4242\n7");
}

/// Esc while the token server answers: it has rotated the token, so the new one must reach the file all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_a_refresh_does_not_lose_the_rotated_login() {
    let server = MockServer::start().await;
    let dir = agent_dir(-60 * 1000, true);
    let rotated = json!({"access_token": access(), "refresh_token": REFRESH_NEW, "expires_in": 3600});
    let answer = ResponseTemplate::new(200)
        .set_body_json(rotated)
        .set_delay(Duration::from_millis(600));
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(answer)
        .mount(&server)
        .await;
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stop.cancel();
    });
    let asked = Instant::now();
    let auth_file = dir.path().join("auth.json");
    let url = format!("{}/oauth/token", server.uri());
    let refused = auth::token(&reqwest::Client::new(), &url, &auth_file, &cancel).await;
    assert!(matches!(refused, Err(SearchError::Cancelled)));
    assert!(
        asked.elapsed() < Duration::from_millis(550),
        "the caller does not wait for it"
    );
    for _ in 0..100 {
        if std::fs::read_to_string(&auth_file)
            .expect("auth.json")
            .contains(REFRESH_NEW)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the rotated refresh token is lost");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_the_login_cannot_survive_is_an_error_without_a_token() {
    let server = MockServer::start().await;
    let dir = agent_dir(-60 * 1000, true);
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(400).set_body_string("invalid_grant"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("a rejected refresh");
    let text = err.to_string();
    assert!(text.contains("invalid_grant"), "{text}");
    assert!(text.contains("use gemini_answer or web_search"), "{text}");
    assert!(!text.contains(REFRESH), "no refresh token in {text}");
    // The entry is left as it was: a failed refresh writes nothing.
    let stored = std::fs::read_to_string(dir.path().join("auth.json")).expect("auth.json");
    assert!(stored.contains(REFRESH));
}

#[tokio::test]
async fn a_missing_login_says_how_to_log_in() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, false);
    let err = ask_on(&server, &dir).await.expect_err("no login");
    let text = err.to_string();
    assert!(
        text.contains("codex_answer is not configured on this machine") && text.contains("openai-codex"),
        "{text}"
    );
    // Whole words: the message carries a random temp dir path, which can itself contain "Pi" (CI run 48781221558:
    // `.tmp3T2NPi`).
    let names_pi = text.split(|c: char| !c.is_alphanumeric()).any(|word| word == "Pi");
    assert!(
        !names_pi && !text.contains("/login"),
        "nothing the agent cannot act on, and no other product's login: {text}"
    );
    assert!(matches!(err, SearchError::Unavailable(_)), "{err:?}");
}

#[tokio::test]
async fn a_login_that_is_not_an_oauth_entry_is_no_login() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, false);
    // Everything an OAuth login holds, so only the type tells them apart.
    std::fs::write(
        dir.path().join("auth.json"),
        json!({PROVIDER: {
            "type": "api_key",
            "access": access(),
            "refresh": REFRESH,
            "expires": auth::now_ms() + 60 * 60 * 1000,
        }})
        .to_string(),
    )
    .expect("auth.json");
    let err = ask_on(&server, &dir).await.expect_err("no login");
    assert!(
        err.to_string()
            .contains("codex_answer is not configured on this machine"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_the_answer_stream_is_honoured() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let dir = agent_dir(60 * 60 * 1000, true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let _ = socket.read(&mut buf).await;
        let one = event(&json!({"type": "response.web_search_call.completed"}));
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{one}");
        socket.write_all(head.as_bytes()).await.expect("write");
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let opts = Opts {
        endpoints: Endpoints {
            responses: format!("http://{addr}/codex/responses"),
            token: "http://127.0.0.1:1/oauth/token".to_owned(),
        },
        auth_file: dir.path().join("auth.json"),
        timeout: Duration::from_secs(10),
    };
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        stop.cancel();
    });
    let started = Instant::now();
    let err = ask(&reqwest::Client::new(), &opts, "q", &cancel)
        .await
        .expect_err("cancelled");
    assert!(matches!(err, SearchError::Cancelled), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the cancel landed in the read loop"
    );
}

#[tokio::test]
async fn an_error_event_is_an_error_naming_its_code() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events = event(&json!({"type": "error", "code": "server_error", "message": "backend unavailable"}));
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("an error event");
    assert!(err.to_string().contains("server_error: backend unavailable"), "{err}");
}

#[test]
fn utm_marker_is_stripped_and_other_urls_are_kept() {
    assert_eq!(strip_utm("https://a.test/x?utm_source=openai"), "https://a.test/x");
    assert_eq!(
        strip_utm("https://a.test/x?q=1&utm_source=openai"),
        "https://a.test/x?q=1"
    );
    assert_eq!(
        strip_utm("https://a.test/x?utm_source=other"),
        "https://a.test/x?utm_source=other"
    );
    assert_eq!(strip_utm("not a url"), "not a url");
}

#[test]
fn sources_of_the_same_page_appear_once_with_the_better_title() {
    let mut sources = Vec::new();
    add_source(&mut sources, "https://a.test/x", "https://a.test/x");
    add_source(&mut sources, "Real title", "https://a.test/x?utm_source=openai");
    add_source(&mut sources, "https://a.test/x", "https://a.test/x");
    assert_eq!(
        sources,
        [Source {
            title: "Real title".to_owned(),
            url: "https://a.test/x".to_owned()
        }]
    );
}

#[test]
fn the_answers_links_fill_in_when_the_stream_carried_no_page() {
    assert_eq!(
        links_in("See [the LTS page](https://a.test/lts) and https://b.test/x."),
        [
            Source {
                title: "the LTS page".to_owned(),
                url: "https://a.test/lts".to_owned()
            },
            Source {
                title: "https://b.test/x".to_owned(),
                url: "https://b.test/x".to_owned()
            },
        ]
    );
    assert_eq!(links_in("no links here"), []);
    assert_eq!(links_in("nothttp"), []);
}

#[test]
fn an_answer_with_neither_text_nor_pages_is_an_error() {
    let collected = Collected {
        searched: true,
        terminal: true,
        ..Collected::default()
    };
    let err = collected.finish(Instant::now()).expect_err("empty");
    assert_eq!(err.to_string(), "parse: Codex returned no answer and no sources");
}

#[test]
fn an_excerpt_is_the_first_line_shortened() {
    assert_eq!(excerpt("  boom\nsecond line  "), "boom");
    assert_eq!(excerpt(""), "");
    assert_eq!(excerpt(&"x".repeat(300)).len(), 203);
}

#[tokio::test]
async fn the_auth_file_path_of_a_tool_without_an_agent_dir_is_empty() {
    // The tool still builds (its login error then names no file), which keeps the tool list stable.
    let tool = crate::codex_tool::codex_answer(Ok(reqwest::Client::new()), Path::new(""));
    let outcome = tool
        .execute("c".to_owned(), json!({"query": "q"}), ToolContext::default())
        .await
        .expect("an outcome");
    let ToolOutcome::Done(out) = outcome else {
        panic!("expected a result")
    };
    let text = spidair_types::blocks_text(&out.content);
    assert!(out.is_error && text.contains("(no openai-codex login in );"), "{text}");
}

/// The account id of the fixture token, decoded from its payload as the module does it.
#[test]
fn the_account_id_is_read_from_the_access_token() {
    assert_eq!(auth::account_id(&access()).as_deref(), Some(ACCOUNT));
    assert_eq!(auth::account_id("not-a-jwt"), None);
    assert_eq!(auth::account_id("a.b.c"), None, "a payload that is not JSON");
}

#[tokio::test]
async fn a_stream_that_ends_without_a_final_event_is_refused_as_incomplete() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events = [
        json!({"type": "response.created", "response": {"id": "resp_2", "model": "gpt-created"}}),
        json!({"type": "response.web_search_call.completed"}),
        json!({"type": "response.output_text.delta", "delta": "Answer."}),
    ]
    .into_iter()
    .map(|value| event(&value))
    .collect::<String>();
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("an incomplete answer");
    assert!(err.to_string().contains("incomplete"), "{err}");
}

#[tokio::test]
async fn an_incomplete_response_is_refused_with_its_reason() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events = [
        json!({"type": "response.web_search_call.completed"}),
        json!({"type": "response.output_text.delta", "delta": "Partial"}),
        json!({"type": "response.incomplete", "response": {"model": "gpt-5.2-codex", "incomplete_details": {"reason": "max_output_tokens"}}}),
    ]
    .into_iter()
    .map(|value| event(&value))
    .collect::<String>();
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("an incomplete answer");
    let text = err.to_string();
    assert!(
        text.contains("incomplete") && text.contains("max_output_tokens"),
        "{text}"
    );
}

#[tokio::test]
async fn a_failed_response_is_an_error_naming_its_code() {
    let server = MockServer::start().await;
    let dir = agent_dir(60 * 60 * 1000, true);
    let events =
        event(&json!({"type": "response.failed", "response": {"error": {"code": "server_error", "message": "boom"}}}));
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
        .mount(&server)
        .await;
    let err = ask_on(&server, &dir).await.expect_err("a failed response");
    assert!(
        err.to_string().contains("Codex request failed: server_error: boom"),
        "{err}"
    );
}

#[test]
fn the_answer_time_is_rounded_to_a_tenth_of_a_second() {
    let collected = Collected {
        searched: true,
        deltas: "An answer.".to_owned(),
        terminal: true,
        ..Collected::default()
    };
    // 2.36 s before the finish: 23.6 tenths round to 24, which is 2.4 s.
    let started = Instant::now()
        .checked_sub(Duration::from_millis(2_360))
        .expect("an instant 2 s back");
    let answer = collected.finish(started).expect("an answer");
    assert_eq!(answer.secs, 2.4);
}

#[test]
fn a_real_title_is_not_replaced_by_a_later_different_one() {
    let mut sources = Vec::new();
    add_source(&mut sources, "First title", "https://a.test/x");
    add_source(&mut sources, "Other title", "https://a.test/x");
    assert_eq!(
        sources,
        [Source {
            title: "First title".to_owned(),
            url: "https://a.test/x".to_owned()
        }]
    );
}

#[tokio::test]
async fn the_answer_is_read_up_to_its_final_event_wherever_the_stream_puts_it() {
    let searched = event(&json!({"type": "response.web_search_call.completed"}));
    let created = event(&json!({"type": "response.created", "response": {"model": "gpt-created"}}));
    let delta = event(&json!({"type": "response.output_text.delta", "delta": "Answer."}));
    let completed = json!({"type": "response.completed"});
    let error = event(&json!({"type": "error", "message": "after the end"}));
    for (what, stream) in [
        (
            "no blank line after the last event",
            format!("{searched}{created}{delta}data: {completed}"),
        ),
        (
            "events after the final one are not read",
            format!("{searched}{created}{delta}{}{error}", event(&completed)),
        ),
    ] {
        let server = MockServer::start().await;
        let dir = agent_dir(60 * 60 * 1000, true);
        Mock::given(method("POST"))
            .and(path("/codex/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream"))
            .mount(&server)
            .await;
        let answer = ask_on(&server, &dir).await.expect(what);
        assert_eq!(answer.text, "Answer.", "{what}");
        assert_eq!(
            answer.model, "gpt-created",
            "{what}: the model `response.created` named"
        );
    }
}
