//! Lazy connection to one MCP server, over rmcp.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::header::{HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, ContentBlock as McpContent, Tool};
use rmcp::service::{ClientInitializeError, Peer, RunningService, ServiceError};
use rmcp::transport::auth::{AuthClient, AuthorizationManager};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use spidair_types::{CancelToken, ContentBlock};

use crate::McpError;
use crate::auth::{TokenStore, shown, without_query};
use crate::config::ServerSpec;
use crate::connection::Connection;

/// Time allowed for starting the server and finishing the MCP initialize handshake.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Time allowed for all pages of `tools/list`.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

type Session = RunningService<RoleClient, ()>;

/// The text a server's error starts with when it needs a sign-in (see [`login_required`]).
const LOGIN_REQUIRED: &str = "login required";

/// The last failure of a server, as `/mcp` shows it: the message without the server's name, and whether the server asks
/// for a sign-in. It is cleared by the next connect or list that works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    /// What went wrong.
    pub message: String,
    /// The server needs an OAuth sign-in before it can be used.
    pub login_required: bool,
}

/// One MCP server: its spec, and the connection once it is up. Construction does no I/O; the first tool call (or
/// `list_tools`) connects. Dropping the server ends the connection, which kills a stdio child.
pub struct McpServer {
    name: String,
    spec: ServerSpec,
    connection: Connection<Session>,
    /// How long the server may take to list its tools.
    list_limit: Duration,
    /// Directory of the token files (see [`TokenStore`]). `None` means no stored token is used.
    auth_dir: Option<PathBuf>,
    /// False while the server is disabled: no connection is made, and calls are refused with [`McpError::Disabled`].
    enabled: AtomicBool,
    /// The last failure, `None` after a connect or list that worked.
    fault: std::sync::Mutex<Option<Fault>>,
}

/// A tool of a remote server, as listed by `tools/list`.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTool {
    /// Tool name on the server (without the `mcp__<server>__` prefix).
    pub name: String,
    /// Description for the model (empty when the server gives none).
    pub description: String,
    /// JSON Schema of the arguments.
    pub input_schema: Value,
}

/// The result of a `tools/call`.
#[derive(Debug, Clone, PartialEq)]
pub struct CallResult {
    /// Content blocks, in the order the server sent them.
    pub content: Vec<ContentBlock>,
    /// True when the server reports a tool error (the call itself succeeded).
    pub is_error: bool,
}

impl McpServer {
    /// A server that is not connected yet.
    pub fn new(name: impl Into<String>, spec: ServerSpec) -> Self {
        Self {
            name: name.into(),
            spec,
            connection: Connection::none(),
            list_limit: LIST_TIMEOUT,
            auth_dir: None,
            enabled: AtomicBool::new(true),
            fault: std::sync::Mutex::new(None),
        }
    }

    /// Reads the OAuth token of an HTTP server from `<auth_dir>/<name>.json`. Without a stored token the server is
    /// called without one; a 401 then asks for a login.
    #[must_use]
    pub fn with_auth_dir(mut self, auth_dir: PathBuf) -> Self {
        self.auth_dir = Some(auth_dir);
        self
    }

    /// Gives the server `limit` to list its tools, instead of [`LIST_TIMEOUT`].
    #[must_use]
    pub fn with_list_limit(mut self, limit: Duration) -> Self {
        self.list_limit = limit;
        self
    }

    /// Starts disabled when `enabled` is false (the `mcp.json` entry says `"disabled": true`).
    #[must_use]
    pub fn with_enabled(self, enabled: bool) -> Self {
        self.enabled.store(enabled, Ordering::SeqCst);
        self
    }

    /// Whether the server may connect and be called.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Turns the server on or off for this process. Off ends the connection, so the server process stops; calls are
    /// refused until it is turned on again. The flag is stored while the connection slot is held, so a call that gets
    /// the slot after this sees it (see [`McpServer::peer`]).
    pub async fn set_enabled(&self, on: bool) {
        self.connection
            .end_if(|| {
                self.enabled.store(on, Ordering::SeqCst);
                !on
            })
            .await;
    }

    /// Whether a connection is up right now (not while one is being made).
    pub fn connected(&self) -> bool {
        self.connection.is_up()
    }

    /// Ends the connection, if any. The next call or list connects again.
    pub async fn disconnect(&self) {
        self.connection.end_if(|| true).await;
    }

    /// The last failure of this server, if its last connect, list or call failed.
    pub fn fault(&self) -> Option<Fault> {
        self.fault.lock().ok().and_then(|f| f.clone())
    }

    fn note_fault(&self, err: &McpError) {
        let message = match err {
            McpError::Connect { message, .. } | McpError::Protocol { message, .. } | McpError::Call { message, .. } => {
                message.clone()
            }
            other => other.to_string(),
        };
        let message = without_credentials(&message);
        let login_required = message.starts_with(LOGIN_REQUIRED);
        if let Ok(mut fault) = self.fault.lock() {
            *fault = Some(Fault {
                message,
                login_required,
            });
        }
    }

    fn clear_fault(&self) {
        if let Ok(mut fault) = self.fault.lock() {
            *fault = None;
        }
    }

    /// The name of the server in `mcp.json`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// How the server is reached (a local command, or an HTTP endpoint that may need a sign-in).
    pub fn spec(&self) -> &ServerSpec {
        &self.spec
    }

    /// Lists all tools of the server, following pagination. Connects first if needed.
    pub async fn list_tools(&self) -> Result<Vec<RemoteTool>, McpError> {
        let (number, peer) = self.peer().await?;
        // A server may shake hands and then never answer. The start of the engine waits for this list.
        let Ok(listed) = tokio::time::timeout(self.list_limit, peer.list_all_tools()).await else {
            self.connection.end(number).await;
            let err = McpError::Protocol {
                server: self.name.clone(),
                message: format!("no answer to tools/list within {} s", self.list_limit.as_secs()),
            };
            self.note_fault(&err);
            return Err(err);
        };
        let tools = match listed {
            Ok(tools) => tools,
            Err(e) => {
                self.end_if_broken(number, &e).await;
                let err = self.request_failure(&e, |message| McpError::Protocol {
                    server: self.name.clone(),
                    message,
                });
                self.note_fault(&err);
                return Err(err);
            }
        };
        self.clear_fault();
        Ok(tools.into_iter().map(remote_tool).collect())
    }

    /// Calls a tool. `arguments` must be a JSON object (or null for none). Dropping the call when `cancel` fires
    /// makes rmcp send `notifications/cancelled` for the request.
    pub async fn call_tool(&self, tool: &str, arguments: Value, cancel: &CancelToken) -> Result<CallResult, McpError> {
        let mut params = CallToolRequestParams::new(tool.to_owned());
        match arguments {
            Value::Object(map) => params = params.with_arguments(map),
            Value::Null => {}
            _ => {
                return Err(McpError::Call {
                    tool: tool.to_owned(),
                    message: "arguments must be a JSON object".into(),
                });
            }
        }
        let (number, peer) = self.peer().await?;
        // `Peer::call_tool` sends `notifications/cancelled` when its future is dropped before the answer.
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(McpError::Cancelled),
            result = peer.call_tool(params) => result,
        };
        match result {
            Ok(result) => {
                self.clear_fault();
                let mut content: Vec<ContentBlock> = result.content.into_iter().map(content_block).collect();
                // Some servers put the answer only in `structuredContent`: it is the output as one JSON text block.
                if content.is_empty()
                    && let Some(value) = result.structured_content
                {
                    content.push(ContentBlock::text(cap_text(&value.to_string())));
                }
                Ok(CallResult {
                    content,
                    is_error: result.is_error.unwrap_or(false),
                })
            }
            Err(e) => {
                self.end_if_broken(number, &e).await;
                let err = self.request_failure(&e, |message| McpError::Call {
                    tool: tool.to_owned(),
                    message,
                });
                self.note_fault(&err);
                Err(err)
            }
        }
    }

    /// The live connection's number and peer, connecting first when there is none.
    async fn peer(&self) -> Result<(u64, Peer<RoleClient>), McpError> {
        // Asked again once the connection's place is held: a turn-off may have stored the flag while this call waited for it.
        let allowed = || {
            if self.enabled() {
                Ok(())
            } else {
                Err(McpError::Disabled {
                    server: self.name.clone(),
                })
            }
        };
        allowed()?;
        let connect = async {
            let made = self.connect().await;
            match &made {
                Ok(_) => self.clear_fault(),
                Err(err) => self.note_fault(err),
            }
            made
        };
        self.connection
            .reach(allowed, connect, |live| live.peer().clone())
            .await
    }

    async fn connect(&self) -> Result<Session, McpError> {
        let start = async {
            match &self.spec {
                ServerSpec::Stdio { command, args, env } => {
                    let child = spawn_child(command, args, env).map_err(|e| format!("cannot start {command}: {e}"))?;
                    ().serve(child).await.map_err(|e| e.to_string())
                }
                ServerSpec::Http { url, headers } => {
                    let transport = http_transport(&self.name, url, headers, self.auth_dir.as_deref()).await?;
                    ().serve(transport).await.map_err(|e| init_text(&self.name, &e))
                }
            }
        };
        let outcome = match tokio::time::timeout(CONNECT_TIMEOUT, start).await {
            Ok(outcome) => outcome,
            Err(_) => Err(format!("no answer within {} s", CONNECT_TIMEOUT.as_secs())),
        };
        outcome.map_err(|message| McpError::Connect {
            server: self.name.clone(),
            // Cleaned here, not where it is kept: the error itself goes to the panel's notice and to the model.
            message: without_credentials(&message),
        })
    }

    /// The error of a failed request. A 401 that a stored token could not fix is a connect error asking for a login;
    /// other failures are `other`, with the error text.
    fn request_failure(&self, err: &ServiceError, other: impl FnOnce(String) -> McpError) -> McpError {
        if err.auth_challenge().is_some() {
            McpError::Connect {
                server: self.name.clone(),
                message: login_required(&self.name),
            }
        } else {
            other(without_credentials(&err.to_string()))
        }
    }

    /// Forgets connection `number` when its transport is gone, so the next call reconnects.
    async fn end_if_broken(&self, number: u64, err: &ServiceError) {
        let broken = match &self.spec {
            // The pipe to the child is gone for good.
            ServerSpec::Stdio { .. } => matches!(err, ServiceError::TransportClosed | ServiceError::TransportSend(_)),
            // One HTTP request failed (a 500, a 429, a lost connection); the server and the session go on.
            ServerSpec::Http { .. } => matches!(err, ServiceError::TransportClosed),
        };
        if broken {
            self.connection.end(number).await;
        }
    }
}

/// The text with the credentials a library's or a server's message may carry cut out: the query, fragment, user and password
/// of every URL (a URL in an error can carry a token, `?key=`), and the token after `Bearer` (a server that echoes the
/// request). The panel shows the error and the model gets it.
fn without_credentials(text: &str) -> String {
    let mut after_bearer = false;
    text.split(' ')
        .map(|word| {
            // The word may stand against a quote or a brace: `{"auth":"bearer`.
            let last = word.rsplit(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or(word);
            let is_token = std::mem::replace(&mut after_bearer, last.eq_ignore_ascii_case("bearer"));
            if word.contains("://") {
                // A URL may stand in brackets: `for url (http://...)`.
                let (lead, url) = word.split_at(word.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(0));
                format!("{lead}{}", shown(url))
            } else if is_token {
                without_token(word)
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `word`, which follows `Bearer`, with the token it starts with replaced. A short word or one in small letters only is
/// prose (`Bearer authentication`), not a token.
fn without_token(word: &str) -> String {
    let end = word
        .find(|c: char| !(c.is_ascii_alphanumeric() || "-._~+/=".contains(c)))
        .unwrap_or(word.len());
    let (token, rest) = word.split_at(end);
    if token.len() >= 8 && token.bytes().any(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) {
        format!("<redacted>{rest}")
    } else {
        word.to_owned()
    }
}

/// Starts the child with the spec's environment added to ours. Its stderr is discarded so it cannot disturb the
/// protocol, and `kill_on_drop` kills it even if the connection task is aborted.
fn spawn_child(command: &str, args: &[String], env: &BTreeMap<String, String>) -> std::io::Result<TokioChildProcess> {
    let mut cmd = tokio::process::Command::new(program_for(command));
    cmd.args(args).envs(env).kill_on_drop(true);
    let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;
    Ok(transport)
}

/// The program to start for `command`: on Windows a bare name (`npx`, `uvx`) is looked up on `PATH` with `PATHEXT`, so
/// the `.cmd` shims of npm tools start; an explicit path or extension is left as given.
fn program_for(command: &str) -> std::ffi::OsString {
    #[cfg(windows)]
    if let Some(found) = std::env::var_os("PATH")
        .and_then(|path| resolve_command(command, &path, std::env::var_os("PATHEXT").as_deref()))
    {
        return found.into_os_string();
    }
    std::ffi::OsString::from(command)
}

/// Resolves the bare command name `command` on `path` with the `pathext` extensions (Windows), the first existing file
/// in `path` order. `None` for a name with a path or an extension (used as given) or one that is not found.
#[cfg(any(windows, test))]
fn resolve_command(command: &str, path: &std::ffi::OsStr, pathext: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if command.is_empty() || command.contains(['/', '\\']) || Path::new(command).extension().is_some() {
        return None;
    }
    let exts: Vec<String> = pathext.map_or_else(
        || [".com", ".exe", ".bat", ".cmd"].map(str::to_owned).to_vec(),
        |p| {
            p.to_string_lossy()
                .split(';')
                .filter(|e| !e.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        },
    );
    for dir in std::env::split_paths(path) {
        for ext in &exts {
            let candidate = dir.join(format!("{command}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The text of a failed handshake: a 401 that the token could not fix asks for a login.
fn init_text(server: &str, err: &ClientInitializeError) -> String {
    if err.auth_challenge().is_some() {
        login_required(server)
    } else {
        err.to_string()
    }
}

/// The error text of a server that needs a sign-in: the model can start it with the `mcp__spidair__login` tool
/// (interactive sessions), and anyone can with the CLI.
fn login_required(server: &str) -> String {
    format!(
        "{LOGIN_REQUIRED}: call the mcp__spidair__login tool with server \"{server}\" (or run `spidair mcp auth {server}`)"
    )
}

/// Streamable HTTP transport with the static headers and the stored OAuth token. Redirects are not followed: the
/// headers and the token would go to the redirect target too. Error text never includes header or token values.
async fn http_transport(
    server: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    auth_dir: Option<&Path>,
) -> Result<StreamableHttpClientTransport<AuthClient<reqwest::Client>>, String> {
    let mut custom: HashMap<HeaderName, HeaderValue> = HashMap::new();
    for (name, value) in headers {
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("invalid header name {name}"))?;
        let value = HeaderValue::from_str(value).map_err(|_| format!("invalid value for header {name}"))?;
        custom.insert(header, value);
    }
    let client = spidair_http::build_client(|builder| builder.redirect(reqwest::redirect::Policy::none()))
        .map_err(|e| e.to_string())?;
    let mut manager = AuthorizationManager::new(without_query(url))
        .await
        .map_err(|e| e.to_string())?;
    manager.with_client(client.clone()).map_err(|e| e.to_string())?;
    if let Some(dir) = auth_dir {
        let store = TokenStore::new(dir, server).map_err(|e| e.to_string())?;
        manager.set_credential_store(store);
        manager.initialize_from_store().await.map_err(|e| e.to_string())?;
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(custom);
    Ok(StreamableHttpClientTransport::with_client(
        AuthClient::new(client, manager),
        config,
    ))
}

fn remote_tool(tool: Tool) -> RemoteTool {
    RemoteTool {
        name: tool.name.into_owned(),
        description: tool.description.map(Cow::into_owned).unwrap_or_default(),
        input_schema: Value::Object(Arc::unwrap_or_clone(tool.input_schema)),
    }
}

/// Text and images map to their blocks. Other kinds (resource, audio, resource link) keep their JSON as text.
fn content_block(block: McpContent) -> ContentBlock {
    match block {
        McpContent::Text(text) => ContentBlock::text(cap_text(&text.text)),
        McpContent::Image(image) => match spidair_image::fit_base64(&image.data, &image.mime_type) {
            Some((data, mime)) => ContentBlock::image(data, mime),
            None => ContentBlock::text("[Image omitted: it is over the size limit and could not be scaled.]"),
        },
        McpContent::Audio(audio) => ContentBlock::text(format!(
            "[Audio omitted: {} audio, {} bytes of base64 data.]",
            audio.mime_type,
            audio.data.len()
        )),
        McpContent::Resource(embedded) => match embedded.resource {
            rmcp::model::ResourceContents::TextResourceContents { text, .. } => ContentBlock::text(cap_text(&text)),
            rmcp::model::ResourceContents::BlobResourceContents { blob, mime_type, .. } => ContentBlock::text(format!(
                "[Binary resource omitted: {}, {} bytes of base64 data.]",
                mime_type.as_deref().unwrap_or("unknown type"),
                blob.len()
            )),
            _ => ContentBlock::text("[Resource omitted.]"),
        },
        other => ContentBlock::text(cap_text(&serde_json::to_string(&other).unwrap_or_default())),
    }
}

/// Longest text one MCP content block keeps, as a built-in tool's output is capped (50 KiB).
const MAX_TEXT_BYTES: usize = 50 * 1024;

/// `text` as it is when within [`MAX_TEXT_BYTES`], else its start up to a character boundary and a line that says how
/// much the whole was.
fn cap_text(text: &str) -> String {
    if text.len() <= MAX_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Output cut at {MAX_TEXT_BYTES} of {} bytes.]",
        &text[..end],
        text.len()
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_token_after_bearer_is_cut_and_prose_is_not() {
        for (text, shown) in [
            (
                "Authorization: Bearer SECRET-TOKEN-5, retry",
                "Authorization: Bearer <redacted>, retry",
            ),
            (r#"{"auth":"bearer abcd1234"}"#, r#"{"auth":"bearer <redacted>"}"#),
            ("Bearer ABCDEFGH\nnext", "Bearer <redacted>\nnext"),
            ("Bearer abc1234 is short", "Bearer abc1234 is short"),
            ("Bearer authentication is required", "Bearer authentication is required"),
            ("a token abcd1234 alone stays", "a token abcd1234 alone stays"),
            (
                "see (http://u:p@host/x) Bearer t.0ken-99",
                "see (http://host/x) Bearer <redacted>",
            ),
        ] {
            assert_eq!(without_credentials(text), shown, "{text}");
        }
    }

    use super::*;

    #[tokio::test]
    async fn a_server_turned_off_while_a_call_waits_for_its_connection_is_not_started() {
        let spec = ServerSpec::Stdio {
            command: "/nonexistent/never-run".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        let server = Arc::new(McpServer::new("gone", spec));
        // A connection under way holds the slot. A call that read `enabled` before the switch waits for the slot.
        let slot = server.connection.place.lock().await;
        let connecting = Arc::clone(&server);
        let waiting = tokio::spawn(async move { connecting.peer().await.map(|_| ()) });
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The switch stores the flag under the slot, as `set_enabled(false)` does.
        server.enabled.store(false, Ordering::SeqCst);
        drop(slot);
        let err = waiting.await.expect("task").expect_err("refused");
        assert!(matches!(err, McpError::Disabled { .. }), "{err}");
    }

    /// A failed request's error goes to the model as the tool's result: a token in a URL's query is cut there too.
    #[test]
    fn the_error_of_a_failed_request_holds_no_query_string() {
        let spec = ServerSpec::Stdio {
            command: "never-run".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        let data = rmcp::ErrorData::internal_error("no route to http://127.0.0.1:1/mcp?key=SECRET-URL-9 today", None);
        let err =
            McpServer::new("web", spec).request_failure(&ServiceError::McpError(data), |message| McpError::Call {
                tool: "search".into(),
                message,
            });
        let text = err.to_string();
        assert!(!text.contains("SECRET-URL-9"), "{text}");
        assert!(text.contains("http://127.0.0.1:1/mcp today"), "{text}");
    }

    #[test]
    fn a_bare_command_is_resolved_on_path_with_pathext() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("fake.cmd"), "").expect("write");
        let path = dir.path().as_os_str();
        assert_eq!(
            resolve_command("fake", path, Some(std::ffi::OsStr::new(".EXE;.CMD"))),
            Some(dir.path().join("fake.cmd"))
        );
        assert_eq!(resolve_command("missing", path, None), None);
        assert_eq!(
            resolve_command("fake.cmd", path, None),
            None,
            "an explicit extension is used as given"
        );
        assert_eq!(
            resolve_command("bin/fake", path, None),
            None,
            "an explicit path is used as given"
        );
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).expect("mkdir");
        assert_eq!(
            resolve_command("fake", empty.as_os_str(), Some(std::ffi::OsStr::new(".CMD"))),
            None
        );
    }

    #[test]
    fn a_cut_lands_before_a_multibyte_char_that_crosses_the_boundary() {
        let mut text = "a".repeat(MAX_TEXT_BYTES - 1);
        text.push('\u{e9}');
        text.push_str("tail");
        let cut = cap_text(&text);
        let first = cut.lines().next().unwrap_or_default();
        assert_eq!(
            first,
            "a".repeat(MAX_TEXT_BYTES - 1),
            "the boundary char is not split into the kept text"
        );
        assert!(!first.contains('\u{e9}'));
        assert!(cut.contains(&format!("[Output cut at {MAX_TEXT_BYTES} of {} bytes.]", text.len())));
    }
}
