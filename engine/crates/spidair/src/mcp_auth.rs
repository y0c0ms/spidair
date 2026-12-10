//! `spidair mcp auth <server>`: logs in to an OAuth HTTP MCP server and stores the token in the agent dir.
//!
//! The URL is printed and opened in the browser. The redirect comes back to a listener on localhost, on an ephemeral
//! port, and is waited for five minutes at most. Only the server name and the expiry are printed; tokens and codes
//! never are. The `mcp__spidair__login` tool runs the same sign-in from a session ([`sign_in`]).

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use spidair_mcp::auth::{AUTH_DIR, Login, TokenStore};
use spidair_mcp::config::{McpConfig, ServerSpec};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use crate::args::McpCommand;
use crate::mcp_refresh;
use crate::oauth;
use crate::oauth_page;
use spidair::config::AgentDir;
use spidair::mcp_tools::MCP_FILE;

/// How long the operator has to finish the login in the browser.
pub(crate) const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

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
    sign_in(agent, server, |url| {
        println!("Open this URL in a browser to log in to {server} (opening it now):\n{url}");
        oauth::open_browser(url);
    })
    .await
}

/// Signs in to the HTTP server `server` of the agent dir's `mcp.json` and stores its token. `show` gets the
/// authorization URL once it is known (to print it, open the browser, or both). The answer is one line that names the
/// server and the expiry, never a token.
pub(crate) async fn sign_in(agent: &Path, server: &str, show: impl FnOnce(&str)) -> Result<String, String> {
    let config = McpConfig::load(&agent.join(MCP_FILE)).map_err(|e| e.to_string())?;
    let Some(ServerSpec::Http { url, .. }) = config.servers.get(server) else {
        return Err(format!("no HTTP server named {server} in {MCP_FILE}"));
    };
    let store = TokenStore::new(&agent.join(AUTH_DIR), server).map_err(|e| e.to_string())?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let login = Login::start(url, store, &format!("http://127.0.0.1:{port}/callback"))
        .await
        .map_err(|e| e.to_string())?;
    show(login.authorization_url());
    let query = tokio::time::timeout(LOGIN_TIMEOUT, wait_for_redirect(&listener))
        .await
        .map_err(|_| "no redirect within 5 minutes; run it again".to_owned())??;
    let expires = login.finish(&query).await.map_err(|e| e.to_string())?;
    Ok(match expires {
        Some(at) => format!("logged in to {server}; access token expires at unix time {at}"),
        None => format!("logged in to {server}; the server gave no token expiry"),
    })
}

/// Accepts connections until one asks for `/callback`, and returns its query string. Other requests get the 404 page,
/// a redirect the authorization server refused the failure page (its query still goes to the login, which reports it).
async fn wait_for_redirect(listener: &TcpListener) -> Result<String, String> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut line = String::new();
        BufReader::new(&mut stream)
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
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
        if let Some(query) = query {
            return Ok(query.to_owned());
        }
    }
}

/// The query string of an HTTP request line that targets `/callback`.
fn callback_query(request_line: &str) -> Option<&str> {
    let target = request_line.split_whitespace().nth(1)?;
    let (path, query) = target.split_once('?')?;
    (path == "/callback").then_some(query)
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

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::{LOGIN_TIMEOUT, callback_query, login, refusal, report, wait_for_redirect};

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
        assert!(!err.is_empty(), "the operator is told what went wrong");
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
            server.await.expect("joined").expect("the query"),
            "code=C1&state=S1",
            "the code and state are handed to the login as they came"
        );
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
            server.await.expect("joined").expect("the query"),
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
    fn the_operator_gets_five_minutes_to_finish() {
        assert_eq!(LOGIN_TIMEOUT, Duration::from_secs(300));
    }
}
