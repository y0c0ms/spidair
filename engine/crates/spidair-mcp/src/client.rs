//! Lazy connection to one MCP server, over rmcp.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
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
use tokio::sync::Mutex;

use crate::McpError;
use crate::auth::{TokenStore, without_query};
use crate::config::ServerSpec;

/// Time allowed for starting the server and finishing the MCP initialize handshake.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

type Session = RunningService<RoleClient, ()>;

/// One MCP server: its spec, and the connection once it is up. Construction does no I/O; the first tool call (or
/// `list_tools`) connects. Dropping the server ends the connection, which kills a stdio child.
pub struct McpServer {
    name: String,
    spec: ServerSpec,
    session: Mutex<Option<Session>>,
    /// Directory of the token files (see [`TokenStore`]). `None` means no stored token is used.
    auth_dir: Option<PathBuf>,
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
            session: Mutex::new(None),
            auth_dir: None,
        }
    }

    /// Reads the OAuth token of an HTTP server from `<auth_dir>/<name>.json`. Without a stored token the server is
    /// called without one; a 401 then asks for a login.
    #[must_use]
    pub fn with_auth_dir(mut self, auth_dir: PathBuf) -> Self {
        self.auth_dir = Some(auth_dir);
        self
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
        let peer = self.peer().await?;
        let tools = match peer.list_all_tools().await {
            Ok(tools) => tools,
            Err(e) => {
                self.end_if_broken(&e).await;
                return Err(self.request_failure(&e, |message| McpError::Protocol {
                    server: self.name.clone(),
                    message,
                }));
            }
        };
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
        let peer = self.peer().await?;
        // `Peer::call_tool` sends `notifications/cancelled` when its future is dropped before the answer.
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(McpError::Cancelled),
            result = peer.call_tool(params) => result,
        };
        match result {
            Ok(result) => Ok(CallResult {
                content: result.content.into_iter().map(content_block).collect(),
                is_error: result.is_error.unwrap_or(false),
            }),
            Err(e) => {
                self.end_if_broken(&e).await;
                Err(self.request_failure(&e, |message| McpError::Call {
                    tool: tool.to_owned(),
                    message,
                }))
            }
        }
    }

    /// The peer of the live connection, connecting first when there is none.
    async fn peer(&self) -> Result<Peer<RoleClient>, McpError> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref() {
            return Ok(session.peer().clone());
        }
        let session = self.connect().await?;
        let peer = session.peer().clone();
        *slot = Some(session);
        Ok(peer)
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
            message,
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
            other(err.to_string())
        }
    }

    /// Forgets the connection when the transport is gone, so the next call reconnects.
    async fn end_if_broken(&self, err: &ServiceError) {
        if matches!(err, ServiceError::TransportClosed | ServiceError::TransportSend(_)) {
            self.session.lock().await.take();
        }
    }
}

/// Starts the child with the spec's environment added to ours. Its stderr is discarded so it cannot disturb the
/// protocol, and `kill_on_drop` kills it even if the connection task is aborted.
fn spawn_child(command: &str, args: &[String], env: &BTreeMap<String, String>) -> std::io::Result<TokioChildProcess> {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args).envs(env).kill_on_drop(true);
    let (transport, _stderr) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn()?;
    Ok(transport)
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
        "login required: call the mcp__spidair__login tool with server \"{server}\" (or run `spidair mcp auth {server}`)"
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
        McpContent::Text(text) => ContentBlock::text(text.text),
        McpContent::Image(image) => match spidair_image::fit_base64(&image.data, &image.mime_type) {
            Some((data, mime)) => ContentBlock::image(data, mime),
            None => ContentBlock::text("[Image omitted: it is over the size limit and could not be scaled.]"),
        },
        other => ContentBlock::text(serde_json::to_string(&other).unwrap_or_default()),
    }
}
