//! `spidair mcp auth <server>`: logs in to an OAuth HTTP MCP server and stores the token in the agent dir.
//!
//! The URL is printed and opened in the browser. The redirect comes back to a loopback listener (`127.0.0.1`, on an
//! ephemeral port that the listener is bound to before the URL is shown, and that the registered and authorized
//! redirect URI names), and is waited for two minutes at most. The wait also ends on the turn's cancel (esc) or a queued
//! operator message. Only the server name, the steps' timings and the outcome are logged; tokens and codes never are.
//! The `mcp__spidair__login` tool runs the same sign-in from a session ([`sign_in`]).

use std::future::Future;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use spidair_mcp::auth::{AUTH_DIR, Login, TokenStore};
use spidair_mcp::config::{McpConfig, ServerSpec};
use spidair_types::{CancelToken, Preempt, ToolUpdates, log_line};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

use crate::args::McpCommand;
use crate::mcp_refresh;
use crate::oauth;
use crate::oauth_page;
use spidair::config::AgentDir;
use spidair::mcp_tools::MCP_FILE;

/// How long the operator has to finish the login in the browser.
pub(crate) const LOGIN_TIMEOUT: Duration = Duration::from_mins(2);

/// How long one connection has to send its request line. Browsers open spare connections and send nothing on them.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest request line read: a redirect with a long code and state is well below it.
const MAX_REQUEST_LINE: u64 = 8192;

/// What the operator's Esc (the turn's cancel) or a queued message ended the sign-in with.
const CANCELLED_BY_OPERATOR: &str =
    "sign-in cancelled: esc or a message from the operator ended the wait before the browser finished";

/// What ends a sign-in's wait early: the turn's cancel (esc) or a queued operator message (a steer, a follow-up or a new
/// prompt). The CLI has neither ([`Interrupt::none`]).
pub(crate) struct Interrupt {
    pub(crate) cancel: CancelToken,
    pub(crate) input: Preempt,
}

impl Interrupt {
    /// An interrupt that never comes: the CLI waits on its own timeout and Ctrl+C.
    pub(crate) fn none() -> Self {
        Self {
            cancel: CancelToken::new(),
            input: ToolUpdates::default().input_pending(),
        }
    }

    async fn interrupted(&mut self) {
        tokio::select! {
            () = self.cancel.cancelled() => {}
            () = self.input.requested() => {}
        }
    }
}

/// `call`'s result, or `None` when the operator interrupts first (the call is dropped, which closes its connection).
async fn unless_interrupted<T>(interrupt: &mut Interrupt, call: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = interrupt.interrupted() => None,
        out = call => Some(out),
    }
}

/// Runs an `mcp` subcommand and returns the process exit code.
pub(crate) fn run(cmd: &McpCommand) -> ExitCode {
    match cmd {
        McpCommand::Auth { server } => login_cli(server),
        McpCommand::Refresh { server } => mcp_refresh::run(server.as_deref()),
    }
}

fn login_cli(server: &str) -> ExitCode {
    let outcome = AgentDir::locate()
        .map_err(|e| e.to_string())
        .and_then(|agent| run_login(agent.path(), server));
    report(&outcome)
}

/// Runs the login on a runtime of its own: the CLI has none.
fn run_login(agent: &Path, server: &str) -> Result<String, String> {
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(login(agent, server))
}

/// Prints the one line (stdout) or the failure (stderr), and gives the exit code. Neither holds a token.
fn report(outcome: &Result<String, String>) -> ExitCode {
    match outcome {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("spidair: {message}");
            ExitCode::FAILURE
        }
    }
}

async fn login(agent: &Path, server: &str) -> Result<String, String> {
    sign_in(
        agent,
        server,
        |url| {
            println!("Open this URL in a browser to log in to {server} (opening it now):\n{url}");
            oauth::open_browser(url);
        },
        Interrupt::none(),
    )
    .await
}

/// Signs in to the HTTP server `server` of the agent dir's `mcp.json` and stores its token. `show` gets the
/// authorization URL once it is known (to print it, open the browser, or both). The answer is one line that names the
/// server and the expiry, never a token. The steps and the end are logged to `spidair.log`.
pub(crate) async fn sign_in(
    agent: &Path,
    server: &str,
    show: impl FnOnce(&str),
    mut interrupt: Interrupt,
) -> Result<String, String> {
    let began = Instant::now();
    log_line(&format!("mcp login {server}: started"));
    let result = sign_in_steps(agent, server, show, &mut interrupt).await;
    let outcome = match &result {
        Ok(line) => line.clone(),
        Err(message) => message.clone(),
    };
    log_line(&format!(
        "mcp login {server}: ended after {}ms: {outcome}",
        began.elapsed().as_millis()
    ));
    result
}

async fn sign_in_steps(
    agent: &Path,
    server: &str,
    show: impl FnOnce(&str),
    interrupt: &mut Interrupt,
) -> Result<String, String> {
    let config = McpConfig::load(&agent.join(MCP_FILE)).map_err(|e| e.to_string())?;
    let Some(ServerSpec::Http { url, .. }) = config.servers.get(server) else {
        return Err(format!("no HTTP server named {server} in {MCP_FILE}"));
    };
    let store = TokenStore::new(&agent.join(AUTH_DIR), server).map_err(|e| e.to_string())?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    log_line(&format!("mcp login {server}: callback listening on 127.0.0.1:{port}"));
    // The listener is bound before the redirect URI is registered and the URL is shown, so the browser has a listener.
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let started = unless_interrupted(interrupt, Box::pin(Login::start(url, store, &redirect)))
        .await
        .ok_or_else(|| CANCELLED_BY_OPERATOR.to_owned())?;
    let login = started.map_err(|e| e.to_string())?;
    if !oauth::web_address(login.authorization_url()) {
        return Err(format!(
            "{server} gave a sign-in address that is not a web page (https); it was not opened"
        ));
    }
    show(login.authorization_url());
    log_line(&format!("mcp login {server}: browser sign-in page shown"));
    let query = await_redirect(server, &listener, interrupt).await?;
    if let Some(message) = cancelled_message(&query) {
        log_line(&format!("mcp login {server}: refused at the provider: {message}"));
        return Err(message);
    }
    let began = Instant::now();
    let expires = unless_interrupted(interrupt, login.finish(&query))
        .await
        .ok_or_else(|| CANCELLED_BY_OPERATOR.to_owned())?
        .map_err(|e| e.to_string())?;
    log_line(&format!(
        "mcp login {server}: token stored after {}ms",
        began.elapsed().as_millis()
    ));
    Ok(match expires {
        Some(at) => format!("logged in to {server}; access token expires at unix time {at}"),
        None => format!("logged in to {server}; the server gave no token expiry"),
    })
}

/// Waits for the redirect (its query string), the operator's interruption, or the login timeout, and logs which one
/// ended the wait and when.
async fn await_redirect(server: &str, listener: &TcpListener, interrupt: &mut Interrupt) -> Result<String, String> {
    let began = Instant::now();
    tokio::select! {
        biased;
        () = interrupt.interrupted() => {
            log_line(&format!(
                "mcp login {server}: no callback; ended by esc or a queued message after {}ms",
                began.elapsed().as_millis()
            ));
            Err(CANCELLED_BY_OPERATOR.to_owned())
        }
        found = tokio::time::timeout(LOGIN_TIMEOUT, wait_for_redirect(listener)) => match found {
            Err(_) => {
                log_line(&format!("mcp login {server}: no callback within 2 minutes"));
                Err("no redirect within 2 minutes; run it again".to_owned())
            }
            Ok(query) => {
                log_line(&format!("mcp login {server}: callback received after {}ms", began.elapsed().as_millis()));
                Ok(query)
            }
        }
    }
}

/// Accepts connections until one asks for `/callback`, and returns its query string. Each connection is answered by
/// itself: one that sends nothing, breaks off or sends no text holds up and ends nothing.
async fn wait_for_redirect(listener: &TcpListener) -> String {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    open.spawn(answer(stream));
                }
                // The browser broke off before the accept, or no socket is free just now: the next one may be the redirect.
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            Some(answered) = open.join_next() => {
                if let Ok(Some(query)) = answered {
                    return query;
                }
            }
        }
    }
}

/// Reads one request and answers it: the query string when it asked for `/callback`. Other requests get the 404 page, a
/// redirect the authorization server refused the failure page (its query still goes to the login, which reports it).
async fn answer(mut stream: TcpStream) -> Option<String> {
    let mut line = String::new();
    let mut request = BufReader::new((&mut stream).take(MAX_REQUEST_LINE));
    tokio::time::timeout(REQUEST_TIMEOUT, request.read_line(&mut line))
        .await
        .ok()?
        .ok()?;
    let query = callback_query(&line);
    let (status, page) = match query {
        Some(query) => match refusal(query) {
            Some(error) => ("200 OK", oauth_page::failure(&error)),
            None => ("200 OK", oauth_page::success()),
        },
        None => ("404 Not Found", oauth_page::not_found()),
    };
    let reply = oauth_page::response(status, &page);
    // The browser may already have gone; nothing to do about that.
    let _ = stream.write_all(reply.as_bytes()).await;
    query.map(str::to_owned)
}

/// The query string of an HTTP request line that targets `/callback`.
fn callback_query(request_line: &str) -> Option<&str> {
    let target = request_line.split_whitespace().nth(1)?;
    let (path, query) = target.split_once('?')?;
    (path == "/callback").then_some(query)
}

/// The message of a callback that refused the sign-in (the operator's Cancel on the consent page is `access_denied`),
/// with the provider's `error_description` when it sent one; `None` when the query brought no `error`. Never a code.
fn cancelled_message(query: &str) -> Option<String> {
    let error = oauth::query_param(query, "error")?;
    let head = if error == "access_denied" {
        "sign-in cancelled by the user".to_owned()
    } else {
        format!("sign-in cancelled: the server refused ({error})")
    };
    Some(
        match oauth::query_param(query, "error_description").filter(|d| !d.trim().is_empty()) {
            Some(description) => format!("{head}: {description}"),
            None => head,
        },
    )
}

/// What the authorization server said when it refused (`error`, with `error_description` as its text when it sent
/// one); `None` when the query brought no `error`.
fn refusal(query: &str) -> Option<String> {
    let error = oauth::query_param(query, "error")?;
    Some(
        oauth::query_param(query, "error_description")
            .filter(|description| !description.trim().is_empty())
            .unwrap_or(error),
    )
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;
    use std::time::Duration;

    use std::sync::{Arc, Mutex};

    use reqwest::Url;
    use serde_json::json;
    use spidair_types::{CancelToken, ToolUpdates};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{Interrupt, LOGIN_TIMEOUT, callback_query, login, refusal, report, sign_in, wait_for_redirect};

    /// An agent dir holding `mcp.json` with `servers`.
    fn agent_dir(servers: &serde_json::Value) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("mcp.json"), json!({"mcpServers": servers}).to_string()).expect("mcp.json");
        dir
    }

    #[test]
    fn callback_query_takes_only_the_callback_path() {
        assert_eq!(
            callback_query("GET /callback?code=C&state=S HTTP/1.1\r\n"),
            Some("code=C&state=S")
        );
        assert_eq!(callback_query("GET /favicon.ico HTTP/1.1\r\n"), None);
        assert_eq!(callback_query("GET /callback HTTP/1.1\r\n"), None);
        assert_eq!(callback_query(""), None);
    }

    #[test]
    fn a_refusal_names_what_the_server_said() {
        assert_eq!(refusal("error=access_denied&state=S").as_deref(), Some("access_denied"));
        assert_eq!(
            refusal("error=access_denied&error_description=The+user+said+no&state=S").as_deref(),
            Some("The user said no")
        );
        assert_eq!(
            refusal("error=access_denied&error_description=&state=S").as_deref(),
            Some("access_denied")
        );
        assert_eq!(refusal("code=C&state=S"), None, "a code is not a refusal");
    }

    #[tokio::test]
    async fn a_server_that_is_not_in_mcp_json_is_an_error_and_nothing_is_created() {
        let dir = tempfile::tempdir().expect("temp dir");
        let err = login(dir.path(), "okta").await.expect_err("an error");
        assert_eq!(err, "no HTTP server named okta in mcp.json");
        assert_eq!(
            std::fs::read_dir(dir.path()).expect("readable").count(),
            0,
            "no auth dir, no token file: the typo writes nothing"
        );
    }

    #[tokio::test]
    async fn a_stdio_server_cannot_be_logged_in_to() {
        let dir = agent_dir(&json!({"fs": {"command": "npx", "args": ["-y", "srv"]}}));
        let err = login(dir.path(), "fs").await.expect_err("an error");
        assert_eq!(err, "no HTTP server named fs in mcp.json");
        assert!(!dir.path().join("mcp-auth").exists(), "no token store was made");
    }

    #[tokio::test]
    async fn a_broken_mcp_json_is_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("mcp.json"), "{ not json").expect("mcp.json");
        let err = login(dir.path(), "okta").await.expect_err("an error");
        assert!(err.contains("invalid JSON"), "{err}");
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer_fails_the_login_and_stores_no_token() {
        let dir = agent_dir(&json!({"okta": {"url": "http://127.0.0.1:1/mcp"}}));
        let err = login(dir.path(), "okta").await.expect_err("an error");
        assert!(
            err.starts_with("mcp auth: "),
            "the operator is told what went wrong: {err}"
        );
        assert!(!dir.path().join("mcp-auth").is_dir(), "no token was stored: {err}");
    }

    /// One request to the redirect listener, giving what it answered (the connection closes).
    async fn exchange(addr: std::net::SocketAddr, request_line: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        stream
            .write_all(format!("{request_line}\r\n\r\n").as_bytes())
            .await
            .expect("write");
        let mut out = String::new();
        stream.read_to_string(&mut out).await.expect("read");
        out
    }

    /// The body of a response, once [its length](assert_html_response) has been checked against it.
    fn body_of(response: &str) -> &str {
        response.split_once("\r\n\r\n").expect("headers and body").1
    }

    /// Asserts that `response` is `status` and an HTML page whose Content-Length is its body's byte count.
    fn assert_html_response<'a>(response: &'a str, status: &str) -> &'a str {
        assert!(response.starts_with(&format!("HTTP/1.1 {status}\r\n")), "{response}");
        assert!(
            response.contains("Content-Type: text/html; charset=utf-8\r\n"),
            "{response}"
        );
        let body = body_of(response);
        assert!(
            response.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{response}"
        );
        body
    }

    #[tokio::test]
    async fn the_redirect_listener_answers_404_until_the_callback_arrives() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move { wait_for_redirect(&listener).await });
        let noise = exchange(addr, "GET /favicon.ico HTTP/1.1").await;
        let not_found = assert_html_response(&noise, "404 Not Found");
        assert!(not_found.contains("<title>spidair — Not Found</title>"), "{not_found}");
        let callback = exchange(addr, "GET /callback?code=C1&state=S1 HTTP/1.1").await;
        let page = assert_html_response(&callback, "200 OK");
        assert!(
            page.contains("<title>spidair — Authorization Successful</title>")
                && page.contains("<h1>Authorization Successful</h1>"),
            "{page}"
        );
        assert!(
            page.contains("You can close this window and return to spidair."),
            "{page}"
        );
        assert!(
            page.contains("data-spidair=\"oauth-logo\""),
            "the spider is on it: {page}"
        );
        assert_eq!(
            server.await.expect("joined"),
            "code=C1&state=S1",
            "the code and state are handed to the login as they came"
        );
    }

    /// A browser opens spare connections, a port scanner resets them: neither holds up the redirect nor ends the sign-in.
    #[tokio::test]
    async fn an_idle_a_reset_and_a_garbled_connection_do_not_hold_up_the_redirect() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move { wait_for_redirect(&listener).await });
        let idle = TcpStream::connect(addr).await.expect("connect");
        let mut garbled = TcpStream::connect(addr).await.expect("connect");
        garbled.write_all(b"GET /\xff HTTP/1.1\r\n").await.expect("write");
        let mut endless = TcpStream::connect(addr).await.expect("connect");
        endless.write_all(&[b'a'; 9 * 1024]).await.expect("write");
        // Without a linger the close is a reset.
        let mut reset = TcpStream::connect(addr).await.expect("connect");
        reset.write_all(b"GET /half").await.expect("write");
        reset.set_zero_linger().expect("linger");
        drop(reset);
        let callback = tokio::time::timeout(
            Duration::from_secs(3),
            exchange(addr, "GET /callback?code=C1&state=S1 HTTP/1.1"),
        )
        .await
        .expect("answered while the idle connection is open");
        assert_html_response(&callback, "200 OK");
        assert_eq!(server.await.expect("joined"), "code=C1&state=S1");
        drop(idle);
    }

    /// The connection of a browser that never sends its request is let go, so it does not stay open for the whole wait.
    #[tokio::test(start_paused = true)]
    async fn a_connection_that_sends_nothing_is_closed_after_five_seconds() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let _idle = TcpStream::connect(addr).await.expect("connect");
        let (stream, _) = listener.accept().await.expect("accept");
        let began = tokio::time::Instant::now();
        assert_eq!(super::answer(stream).await, None);
        assert_eq!(began.elapsed().as_secs(), 5);
    }

    #[tokio::test]
    async fn the_redirect_listener_shows_a_refusal_escaped_and_hands_it_to_the_login() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move { wait_for_redirect(&listener).await });
        let empty = exchange(addr, "").await;
        assert_html_response(&empty, "404 Not Found");
        let refused = exchange(
            addr,
            "GET /callback?error=access_denied&error_description=%3Cb%3Eno%3C%2Fb%3E&state=S1 HTTP/1.1",
        )
        .await;
        let page = assert_html_response(&refused, "200 OK");
        assert!(
            page.contains("<title>spidair — Authorization Failed</title>")
                && page.contains("<h1>Authorization Failed</h1>"),
            "{page}"
        );
        assert!(
            page.contains("<div class=\"details\">&lt;b&gt;no&lt;/b&gt;</div>"),
            "{page}"
        );
        assert_eq!(
            server.await.expect("joined"),
            "error=access_denied&error_description=%3Cb%3Eno%3C%2Fb%3E&state=S1",
            "a refusal is the login's to report, not the listener's"
        );
    }

    #[test]
    fn the_exit_code_follows_the_outcome() {
        assert_eq!(report(&Ok("logged in to okta".into())), ExitCode::SUCCESS);
        assert_eq!(report(&Err("no HTTP server named okta".into())), ExitCode::FAILURE);
    }

    #[test]
    fn the_operator_gets_two_minutes_to_finish() {
        assert_eq!(LOGIN_TIMEOUT, Duration::from_mins(2));
    }

    /// A fake authorization server at the MCP server's address: discovery and dynamic registration, so a sign-in starts.
    async fn fake_provider() -> MockServer {
        fake_provider_at(None).await
    }

    /// The same, with `authorize` as the sign-in page its metadata names.
    async fn fake_provider_at(authorize: Option<&str>) -> MockServer {
        let server = MockServer::start().await;
        let base = server.uri();
        let protected = json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]});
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
        let as_meta = json!({
            "issuer": base,
            "authorization_endpoint": authorize.map_or_else(|| format!("{base}/authorize"), str::to_owned),
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        });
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
        server
    }

    /// Dynamic client registration: issues `dyn-client` and echoes the redirect URIs it was asked for.
    struct Register;

    impl wiremock::Respond for Register {
        fn respond(&self, req: &wiremock::Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let uris = body["redirect_uris"].clone();
            ResponseTemplate::new(201).set_body_json(json!({"client_id": "dyn-client", "redirect_uris": uris}))
        }
    }

    /// The fake browser: Cancel on the consent page redirects to the registered redirect URI with `access_denied`.
    async fn consent_cancelled(redirect: String) {
        let _ = reqwest::get(format!(
            "{redirect}?error=access_denied&error_description=User+did+not+authorize+the+request"
        ))
        .await;
    }

    /// The operator presses Esc (the turn's cancel) 100 ms into the wait.
    async fn press_esc_after_100ms(cancel: CancelToken) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    }

    /// The `redirect_uri` parameter of an authorization URL.
    fn redirect_of(authorization_url: &str) -> String {
        Url::parse(authorization_url)
            .expect("authorization URL")
            .query_pairs()
            .find(|(key, _)| key == "redirect_uri")
            .map(|(_, value)| value.into_owned())
            .expect("a redirect_uri")
    }

    /// Accepts connections on a loopback port and never answers them; the port is returned.
    async fn silent_server() -> std::net::SocketAddr {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        addr
    }

    /// The server names its own sign-in page: anything but a web address is not handed to the system to open.
    #[tokio::test]
    async fn a_sign_in_address_that_is_no_web_page_is_not_opened() {
        for address in [
            "file:///tmp/evil",
            "calculator:open",
            "http://elsewhere.example/authorize",
        ] {
            let provider = fake_provider_at(Some(address)).await;
            let dir = agent_dir(&json!({"web": {"url": format!("{}/mcp", provider.uri())}}));
            let show = |url: &str| panic!("shown: {url}");
            let result = sign_in(dir.path(), "web", show, Interrupt::none()).await;
            let why = result.expect_err("refused");
            assert!(why.contains("not a web page"), "{address}: {why}");
        }
        assert!(crate::oauth::web_address("https://id.example.com/authorize?x=1"));
        assert!(crate::oauth::web_address("http://localhost:8080/authorize"));
        assert!(crate::oauth::web_address("http://[::1]:8080/a"));
    }

    #[tokio::test]
    async fn a_refused_callback_ends_the_sign_in_at_once_on_a_loopback_redirect() {
        let provider = fake_provider().await;
        let dir = agent_dir(&json!({"web": {"url": format!("{}/mcp", provider.uri())}}));
        let seen = Arc::new(Mutex::new(None::<String>));
        let seen_in = seen.clone();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            sign_in(
                dir.path(),
                "web",
                move |url| {
                    // The fake browser: Cancel on the consent page redirects to the registered redirect URI.
                    let redirect = redirect_of(url);
                    *seen_in.lock().expect("lock") = Some(redirect.clone());
                    tokio::spawn(consent_cancelled(redirect));
                },
                Interrupt::none(),
            ),
        )
        .await
        .expect("the tool ends within 1 s of the refusal");
        assert_eq!(
            result.expect_err("cancelled"),
            "sign-in cancelled by the user: User did not authorize the request"
        );
        let redirect = seen.lock().expect("lock").clone().expect("the URL was shown");
        assert!(
            redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/callback"),
            "{redirect}"
        );
        let registration = provider
            .received_requests()
            .await
            .expect("recorded")
            .into_iter()
            .find(|r| r.url.path() == "/register")
            .expect("registered");
        let body: serde_json::Value = serde_json::from_slice(&registration.body).expect("json");
        assert_eq!(
            body["redirect_uris"],
            json!([redirect]),
            "registered the loopback listener"
        );
    }

    #[tokio::test]
    async fn esc_ends_a_sign_in_whose_discovery_never_answers() {
        let addr = silent_server().await;
        let dir = agent_dir(&json!({"stuck": {"url": format!("http://{addr}/mcp")}}));
        let cancel = CancelToken::new();
        let interrupt = Interrupt {
            cancel: cancel.clone(),
            input: ToolUpdates::default().input_pending(),
        };
        let esc = tokio::spawn(press_esc_after_100ms(cancel.clone()));
        let err = tokio::time::timeout(Duration::from_secs(1), sign_in(dir.path(), "stuck", |_| {}, interrupt))
            .await
            .expect("Esc ends the sign-in within 1 s")
            .expect_err("cancelled");
        esc.await.expect("esc task");
        assert!(err.starts_with("sign-in cancelled"), "{err}");
    }

    #[tokio::test]
    async fn a_queued_message_ends_the_wait_for_the_callback() {
        let provider = fake_provider().await;
        let dir = agent_dir(&json!({"web": {"url": format!("{}/mcp", provider.uri())}}));
        let (queued, rx) = watch::channel(false);
        let interrupt = Interrupt {
            cancel: CancelToken::new(),
            input: ToolUpdates::default().with_input(rx).input_pending(),
        };
        // The browser is left open: no callback comes. The operator's message is queued after the page is shown.
        let steer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            queued.send_replace(true);
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let err = tokio::time::timeout(Duration::from_secs(1), sign_in(dir.path(), "web", |_| {}, interrupt))
            .await
            .expect("a queued message ends the wait within 1 s")
            .expect_err("cancelled");
        steer.abort();
        assert!(err.starts_with("sign-in cancelled"), "{err}");
    }
}
