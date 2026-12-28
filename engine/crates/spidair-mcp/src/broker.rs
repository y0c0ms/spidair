//! The parent-owned MCP broker. The main session owns the MCP connections; child sessions reach them through a local
//! endpoint, so a child never starts a server of its own. One server process serves every child connected to the
//! broker, because all of them call through the same [`McpBundle`]s.
//!
//! The endpoint is a unix socket on unix and a named pipe on Windows (see [`endpoint_in`]). Both carry the same
//! protocol.
//!
//! Wire format: newline-delimited JSON (see [`crate::broker_proto`]). Requests:
//! - `{"id", "op": "list"}` -> `{"id", "ok": true, "tools": [{"server", "name", "description", "input_schema"}]}`
//!   for the allowed servers, from the bundles' cache (no server starts).
//! - `{"id", "op": "call", "server", "tool", "args"}` -> `{"id", "ok": true, "content", "is_error"}` or
//!   `{"id", "ok": false, "error"}`. A disallowed or unknown server is an error, and starts nothing.
//! - `{"op": "cancel", "target": <id>}`: aborts that call's task, which drops the remote call (rmcp sends the MCP
//!   cancel). No reply. Unknown targets are ignored.
//!
//! Calls run concurrently, one task each; replies may come out of order. When a child disconnects, its calls are
//! aborted. Only the broker's own [`BrokerHandle`] keeps the endpoint alive: dropping it stops the broker and removes
//! the socket file (unix; a named pipe has no file).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use spidair_types::CancelToken;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use crate::McpError;
use crate::broker_proto::{LineRead, MAX_LINE, Reply, Request, WireTool, read_line_capped, reply_line};
use crate::bundle::McpBundle;
use crate::client::McpServer;
use crate::tool::{tool_name, valid_tool_name};

/// Which servers a broker offers. Fixed when the broker is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allow {
    /// Every configured server.
    All,
    /// No server.
    None,
    /// The named servers only.
    Servers(BTreeSet<String>),
}

impl Allow {
    /// True when `server` may be listed and called through this broker.
    pub fn allows(&self, server: &str) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Servers(names) => names.contains(server),
        }
    }

    /// Parses an allow list: `["all"]` allows all, `[]` or `["none"]` allows none, and any other list names servers.
    /// `all` and `none` stand alone; a server name must be a valid tool-name part (see [`valid_tool_name`]).
    pub fn parse(items: &[String]) -> Result<Self, McpError> {
        let keyword = items.iter().any(|s| s == "all" || s == "none");
        match items {
            [] => Ok(Self::None),
            [one] if one == "all" => Ok(Self::All),
            [one] if one == "none" => Ok(Self::None),
            _ if keyword => Err(McpError::Config(
                "broker allow list: 'all' and 'none' stand alone, not with server names".into(),
            )),
            _ => items
                .iter()
                .map(|name| {
                    if valid_tool_name(name) {
                        Ok(name.clone())
                    } else {
                        Err(McpError::Config(format!(
                            "broker allow list: invalid server name {name:?}"
                        )))
                    }
                })
                .collect::<Result<BTreeSet<_>, _>>()
                .map(Self::Servers),
        }
    }
}

/// A running broker. Dropping it stops accepting, ends the connections and removes the socket file (unix).
pub struct BrokerHandle {
    socket: PathBuf,
    state: Arc<State>,
    shutdown: CancelToken,
    accept: JoinHandle<()>,
}

impl BrokerHandle {
    /// The endpoint the broker listens on: a unix socket path, or a named pipe name.
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Remote calls in flight right now, over all children.
    pub fn active_calls(&self) -> usize {
        self.state.active.load(Ordering::SeqCst)
    }
}

impl Drop for BrokerHandle {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.accept.abort();
        // Best effort: the socket may already be gone. A named pipe is not a file: it goes with its last instance.
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// What a broker serves. Shared by the accept loop and every connection.
struct State {
    bundles: Vec<McpBundle>,
    allow: Allow,
    active: AtomicUsize,
}

impl State {
    /// The server of an allowed bundle, or `None` (no server is started either way).
    fn server(&self, name: &str) -> Option<Arc<McpServer>> {
        if !self.allow.allows(name) {
            return None;
        }
        self.bundles
            .iter()
            .find(|b| b.name() == name)
            .map(|b| b.server().clone())
    }

    /// The cached tools of the allowed servers. Reads cache files only.
    fn list(&self) -> Vec<WireTool> {
        self.bundles
            .iter()
            .filter(|b| self.allow.allows(b.name()))
            .flat_map(|b| {
                let prefix = tool_name(b.name(), "");
                b.definitions().into_iter().filter_map(move |def| {
                    let name = def.name.strip_prefix(&prefix)?.to_owned();
                    Some(WireTool {
                        server: b.name().to_owned(),
                        name,
                        description: def.description,
                        input_schema: def.parameters,
                    })
                })
            })
            .collect()
    }
}

/// Counts one remote call while it lives (the count drops when the call's task ends or is aborted).
struct ActiveCall(Arc<State>);

impl ActiveCall {
    fn start(state: &Arc<State>) -> Self {
        state.active.fetch_add(1, Ordering::SeqCst);
        Self(state.clone())
    }
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The endpoint a broker in `dir` listens on, which the child receives through its environment.
///
/// On unix it is a socket path in `dir`, named `<entry id>.sock` (the name the subagents code has always used). `dir`
/// must be a directory the broker owns (see [`bind`]).
///
/// On Windows it is the named pipe `\\.\pipe\spidair-mcp-<pid>-<16 hex chars>`. `dir` is not used: pipe names live in
/// their own namespace, not in a directory. The 64 random bits come from the OS random source, so a local user cannot
/// guess the name, and the name is handed to the child only through its environment.
///
/// Windows access control (the crate forbids `unsafe`, so there is no custom SDDL): the pipe is created with the
/// default security descriptor of this user's process, `reject_remote_clients` refuses SMB clients, and
/// `first_pipe_instance` makes a bind fail if the name already exists (no squatting). Per Microsoft's
/// `CreateNamedPipe` documentation that default DACL grants full control to the creator owner, `LocalSystem` and the
/// administrators, and read access to Everyone and anonymous; a write-capable open by another local non-admin user is
/// therefore refused. A read-only open by another user is not refused, which lets such a user occupy an instance
/// (a denial of service), but cannot send a request. This is reasoning from the documentation, not something tested
/// on a Windows machine with other local users.
pub fn endpoint_in(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        dir.join(format!("{}.sock", spidair_types::ids::new_entry_id()))
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        PathBuf::from(windows::pipe_name())
    }
}

/// Binds the broker to `socket` (an endpoint from [`endpoint_in`]) and starts serving. `bundles` are the parent's
/// bundles; the same bundles (clones share one server connection) may back several brokers with different `allow`
/// lists.
///
/// Unix: the socket's directory is created, or set, to mode 0700 (the broker owns it: pass a directory of its own),
/// and the socket is 0600. A socket path that a live broker answers on is refused; a stale socket file (no listener)
/// is replaced.
///
/// Windows: the named pipe is created with `first_pipe_instance`; a name that already exists is refused. See
/// [`endpoint_in`] for what protects it.
#[cfg_attr(
    not(unix),
    expect(clippy::unused_async, reason = "the Windows pipe is bound without awaiting anything")
)]
pub async fn bind(socket: &Path, bundles: Vec<McpBundle>, allow: Allow) -> Result<BrokerHandle, McpError> {
    let state = Arc::new(State {
        bundles,
        allow,
        active: AtomicUsize::new(0),
    });
    let shutdown = CancelToken::new();
    #[cfg(unix)]
    let accept = {
        let listener = unix::listen(socket).await?;
        tokio::spawn(unix::accept_loop(listener, state.clone(), shutdown.clone()))
    };
    #[cfg(windows)]
    let accept = {
        let first = windows::listen(socket)?;
        tokio::spawn(windows::accept_loop(
            first,
            socket.to_owned(),
            state.clone(),
            shutdown.clone(),
        ))
    };
    Ok(BrokerHandle {
        socket: socket.to_owned(),
        state,
        shutdown,
        accept,
    })
}

/// Serves one connection until the child disconnects or the broker stops; then its calls are aborted.
async fn serve<S: AsyncRead + AsyncWrite + Send + 'static>(state: Arc<State>, stream: S, shutdown: CancelToken) {
    let (read, write) = tokio::io::split(stream);
    let (tx, rx) = mpsc::channel::<String>(WRITE_QUEUE);
    tokio::spawn(write_lines(write, rx));
    let mut calls: Calls = HashMap::new();
    let mut reader = BufReader::new(read);
    let mut buf = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            next = read_line_capped(&mut reader, &mut buf, MAX_LINE) => next,
        };
        match next {
            Ok(LineRead::Line) if buf.iter().all(u8::is_ascii_whitespace) => {}
            Ok(LineRead::Line) => handle(&state, &tx, &mut calls, &buf).await,
            Ok(LineRead::TooLong) => {
                send_reply(&tx, Reply::error(None, "request line is larger than 16 MiB; refused")).await;
            }
            Ok(LineRead::Eof) | Err(_) => break,
        }
    }
    for call in calls.values() {
        call.abort();
    }
}

const WRITE_QUEUE: usize = 64;

/// The in-flight calls of one connection, by request id.
type Calls = HashMap<u64, AbortHandle>;

async fn write_lines<W: AsyncWrite + Unpin>(mut write: W, mut rx: mpsc::Receiver<String>) {
    while let Some(line) = rx.recv().await {
        if write.write_all(line.as_bytes()).await.is_err() {
            break;
        }
    }
}

async fn send_reply(tx: &mpsc::Sender<String>, reply: Reply) {
    // The writer is gone only when the child is; there is no one left to tell.
    let _ = tx.send(reply_line(&reply)).await;
}

/// Answers one request line. Every failure is an error reply; nothing here ends the connection.
async fn handle(state: &Arc<State>, tx: &mpsc::Sender<String>, calls: &mut Calls, line: &[u8]) {
    let req: Request = match serde_json::from_slice(line) {
        Ok(req) => req,
        Err(e) => return send_reply(tx, Reply::error(None, format!("bad request: {e}"))).await,
    };
    match req.op.as_str() {
        "list" => match req.id {
            Some(id) => send_reply(tx, Reply::tools(id, state.list())).await,
            None => send_reply(tx, Reply::error(None, "list needs an id")).await,
        },
        "call" => call(state, tx, calls, req).await,
        "cancel" => match req.target {
            Some(target) => {
                if let Some(call) = calls.remove(&target) {
                    call.abort();
                }
            }
            None => send_reply(tx, Reply::error(None, "cancel needs a target")).await,
        },
        other => send_reply(tx, Reply::error(req.id, format!("unknown op {other}"))).await,
    }
}

/// Starts a remote call in its own task. The reply is sent when the call ends; an aborted call sends nothing.
async fn call(state: &Arc<State>, tx: &mpsc::Sender<String>, calls: &mut Calls, req: Request) {
    let Some(id) = req.id else {
        return send_reply(tx, Reply::error(None, "call needs an id")).await;
    };
    let (Some(server_name), Some(tool)) = (req.server, req.tool) else {
        return send_reply(tx, Reply::error(Some(id), "call needs a server and a tool")).await;
    };
    let Some(server) = state.server(&server_name) else {
        return send_reply(
            tx,
            Reply::error(Some(id), "MCP server is not available to this session"),
        )
        .await;
    };
    calls.retain(|_, call| !call.is_finished());
    if calls.contains_key(&id) {
        return send_reply(tx, Reply::error(Some(id), "call id is already in use")).await;
    }
    let active = ActiveCall::start(state);
    let tx = tx.clone();
    let args = req.args;
    let task = tokio::spawn(async move {
        let _active = active;
        // A token that never fires: the call ends only by its future being dropped (the abort path).
        let reply = match server.call_tool(&tool, args, &CancelToken::new()).await {
            Ok(result) => Reply::content(id, result.content, result.is_error),
            Err(e) => Reply::error(Some(id), e.to_string()),
        };
        send_reply(&tx, reply).await;
    });
    calls.insert(id, task.abort_handle());
}

#[cfg(unix)]
mod unix {
    use std::fs::{DirBuilder, Permissions};
    use std::io::ErrorKind;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::net::{UnixListener, UnixStream};

    use super::{CancelToken, McpError, Path, State, serve};

    /// Socket paths must fit `sun_path` (104 bytes on macOS, 108 on Linux, NUL included); 104 keeps both working.
    const SOCKET_PATH_MAX: usize = 104;
    const ACCEPT_RETRY: Duration = Duration::from_millis(50);

    /// Creates the private directory, claims the socket path (refusing a live broker), and binds it at mode 0600.
    pub(super) async fn listen(socket: &Path) -> Result<UnixListener, McpError> {
        let fail =
            |what: &dyn std::fmt::Display| McpError::Config(format!("broker socket {}: {what}", socket.display()));
        if socket.as_os_str().as_encoded_bytes().len() >= SOCKET_PATH_MAX {
            return Err(fail(&format_args!("path is longer than {SOCKET_PATH_MAX} bytes")));
        }
        let dir = socket
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .ok_or_else(|| fail(&"path needs a directory part"))?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .and_then(|()| std::fs::set_permissions(dir, Permissions::from_mode(0o700)))
            .map_err(|e| fail(&e))?;
        // Held until the socket is bound: two brokers that both saw a stale socket would remove each other's.
        let path = socket.to_path_buf();
        let _claim = tokio::task::spawn_blocking(move || spidair_types::lock_for_write(&path))
            .await
            .map_err(|e| fail(&e))?
            .map_err(|e| fail(&e))?;
        claim(socket).await.map_err(|e| fail(&e))?;
        let listener = UnixListener::bind(socket).map_err(|e| fail(&e))?;
        if let Err(e) = std::fs::set_permissions(socket, Permissions::from_mode(0o600)) {
            drop(listener);
            let _ = std::fs::remove_file(socket);
            return Err(fail(&e));
        }
        Ok(listener)
    }

    /// Clears the way for a new socket: nothing there is fine, a stale socket is removed, and anything else (a live
    /// broker, a regular file) is an error.
    async fn claim(socket: &Path) -> Result<(), String> {
        let meta = match std::fs::symlink_metadata(socket) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        if !meta.file_type().is_socket() {
            return Err("exists and is not a socket".into());
        }
        match UnixStream::connect(socket).await {
            Ok(_) => Err("a broker is already listening there".into()),
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                std::fs::remove_file(socket).map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    pub(super) async fn accept_loop(listener: UnixListener, state: Arc<State>, shutdown: CancelToken) {
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(serve(state.clone(), stream, shutdown.clone()));
                    }
                    // Out of file descriptors and the like: wait a little rather than spin.
                    Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                },
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    use super::{CancelToken, McpError, Path, State, serve};

    const ACCEPT_RETRY: Duration = Duration::from_millis(50);

    /// `\\.\pipe\spidair-mcp-<pid>-<16 hex chars>`: 64 random bits from the OS, so the name cannot be guessed.
    #[expect(
        clippy::expect_used,
        reason = "no random bytes means no safe name: fail rather than use a guessable one"
    )]
    pub(super) fn pipe_name() -> String {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("the OS random source is available");
        format!(
            r"\\.\pipe\spidair-mcp-{}-{:016x}",
            std::process::id(),
            u64::from_le_bytes(bytes)
        )
    }

    /// Creates the first instance of the pipe. `first_pipe_instance` makes this fail if the name already exists.
    pub(super) fn listen(name: &Path) -> Result<NamedPipeServer, McpError> {
        create(name, true).map_err(|e| McpError::Config(format!("broker pipe {}: {e}", name.display())))
    }

    fn create(name: &Path, first: bool) -> std::io::Result<NamedPipeServer> {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create(name)
    }

    /// Accepts children on the pipe. Each connected instance is served in its own task, and the next instance is
    /// created before that task starts, so a new child can always connect.
    pub(super) async fn accept_loop(first: NamedPipeServer, name: PathBuf, state: Arc<State>, shutdown: CancelToken) {
        let mut listening = Some(first);
        loop {
            let Some(server) = listening.take().or_else(|| create(&name, false).ok()) else {
                // Could not make an instance (resources, say): wait a little rather than spin.
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            };
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                connected = server.connect() => match connected {
                    Ok(()) => {
                        listening = create(&name, false).ok();
                        tokio::spawn(serve(state.clone(), server, shutdown.clone()));
                    }
                    Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                },
            }
        }
    }
}
