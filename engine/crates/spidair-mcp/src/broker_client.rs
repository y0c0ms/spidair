//! The child side of the MCP broker: one connection to the parent's socket, shared by all the tools it lists. A call
//! follows the same rules as [`crate::tool::McpTool`]: an answer within [`SLOW_AFTER`] is the result, a cancel
//! aborts the call on both sides, and a slower call moves to the background as a [`Job`]. The endpoint is a unix
//! socket on unix and a named pipe on Windows (see [`crate::broker::endpoint_in`]).

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use spidair_types::{BoxFuture, CancelToken, Job, JobCompleter, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tokio::task::JoinHandle;

/// Windows reports a named pipe whose instances are all busy as `ERROR_PIPE_BUSY` (231): the client waits and retries.
#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;
#[cfg(windows)]
const PIPE_BUSY_RETRY: std::time::Duration = std::time::Duration::from_millis(20);
#[cfg(windows)]
const PIPE_BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

use crate::McpError;
use crate::broker_proto::{LineRead, MAX_LINE, Reply, Request, WireTool, read_line_capped};
use crate::tool::{SLOW_AFTER, tool_name, valid_tool_name};

/// Replies waiting for their request id.
type Pending = Mutex<Option<HashMap<u64, oneshot::Sender<Reply>>>>;

/// One connection to a broker. Requests from several tools share it; replies are matched by id. When the connection
/// ends, every waiting call fails and later calls fail at once.
pub struct BrokerClient {
    writer: AsyncMutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: Arc<Pending>,
    next_id: AtomicU64,
    reader: JoinHandle<()>,
}

impl Drop for BrokerClient {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl BrokerClient {
    /// Connects to the broker listening on `socket`: a unix socket path, or a named pipe name (see
    /// [`crate::broker::endpoint_in`]).
    pub async fn connect(socket: &Path) -> Result<Self, McpError> {
        let fail =
            |e: std::io::Error| McpError::Config(format!("cannot reach the MCP broker at {}: {e}", socket.display()));
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(socket).await.map_err(fail)?;
            Ok(Self::over(stream))
        }
        #[cfg(windows)]
        {
            let pipe = open_pipe(socket).await.map_err(fail)?;
            Ok(Self::over(pipe))
        }
    }

    /// Wraps a connected stream and starts reading its replies.
    fn over<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S) -> Self {
        let (read, write) = tokio::io::split(stream);
        let pending: Arc<Pending> = Arc::new(Mutex::new(Some(HashMap::new())));
        let reader = tokio::spawn(read_replies(read, pending.clone()));
        Self {
            writer: AsyncMutex::new(Box::new(write)),
            pending,
            next_id: AtomicU64::new(1),
            reader,
        }
    }

    /// The broker's cached tools of the servers it allows.
    pub(crate) async fn list(&self) -> Result<Vec<WireTool>, McpError> {
        let id = self.next_id();
        let req = Request {
            id: Some(id),
            op: "list".into(),
            ..Request::default()
        };
        let reply = self.request(id, req).await?;
        if reply.ok {
            Ok(reply.tools.unwrap_or_default())
        } else {
            Err(McpError::Protocol {
                server: "broker".into(),
                message: reply.error.unwrap_or_else(|| "list failed".into()),
            })
        }
    }

    /// Sends a call and returns the receiver of its reply. `Err` when the request cannot be sent.
    async fn start_call(
        &self,
        server: &str,
        tool: &str,
        args: Value,
    ) -> Result<(u64, oneshot::Receiver<Reply>), McpError> {
        let id = self.next_id();
        let req = Request {
            id: Some(id),
            op: "call".into(),
            server: Some(server.to_owned()),
            tool: Some(tool.to_owned()),
            args,
            ..Request::default()
        };
        let rx = self.register(id);
        if let Err(e) = self.write(&req).await {
            self.unregister(id);
            return Err(e);
        }
        Ok((id, rx))
    }

    /// Asks the broker to abort call `id`, and forgets its reply. Sending failures are ignored: a dead connection
    /// has no call left to abort.
    pub(crate) async fn cancel(&self, id: u64) {
        self.unregister(id);
        let req = Request {
            op: "cancel".into(),
            target: Some(id),
            ..Request::default()
        };
        let _ = self.write(&req).await;
    }

    /// Sends a request with `id` and waits for its reply.
    async fn request(&self, id: u64, req: Request) -> Result<Reply, McpError> {
        let rx = self.register(id);
        if let Err(e) = self.write(&req).await {
            self.unregister(id);
            return Err(e);
        }
        rx.await.map_err(|_| closed())
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Makes room for the reply to `id`. On a closed connection the receiver closes at once.
    fn register(&self, id: u64) -> oneshot::Receiver<Reply> {
        let (tx, rx) = oneshot::channel();
        if let Some(map) = table(&self.pending).as_mut() {
            map.insert(id, tx);
        }
        rx
    }

    fn unregister(&self, id: u64) {
        if let Some(map) = table(&self.pending).as_mut() {
            map.remove(&id);
        }
    }

    /// Writes one request line. Requests over the line limit are refused here, since the broker would refuse them.
    async fn write(&self, req: &Request) -> Result<(), McpError> {
        let mut line = serde_json::to_string(req).map_err(|e| broken(&e.to_string()))?;
        if line.len() > MAX_LINE {
            return Err(broken("request is larger than 16 MiB"));
        }
        line.push('\n');
        let mut writer = self.writer.lock().await;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| broken(&e.to_string()))
    }
}

/// Opens the named pipe, waiting out a busy broker (see `ERROR_PIPE_BUSY`) for up to [`PIPE_BUSY_WAIT`].
#[cfg(windows)]
async fn open_pipe(socket: &Path) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let deadline = std::time::Instant::now() + PIPE_BUSY_WAIT;
    loop {
        match ClientOptions::new().open(socket) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && std::time::Instant::now() < deadline => {
                tokio::time::sleep(PIPE_BUSY_RETRY).await;
            }
            other => return other,
        }
    }
}

/// Locks the pending table, ignoring poison (its contents stay valid).
fn table(pending: &Pending) -> MutexGuard<'_, Option<HashMap<u64, oneshot::Sender<Reply>>>> {
    pending.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Routes replies to their waiting calls. Ends (and fails every waiting call) when the stream ends or breaks.
async fn read_replies<R: AsyncRead + Unpin>(read: R, pending: Arc<Pending>) {
    let mut reader = BufReader::new(read);
    let mut buf = Vec::new();
    loop {
        match read_line_capped(&mut reader, &mut buf, MAX_LINE).await {
            Ok(LineRead::Line) if buf.iter().all(u8::is_ascii_whitespace) => {}
            Ok(LineRead::Line) => match serde_json::from_slice::<Reply>(&buf) {
                Ok(reply) => deliver(&pending, reply),
                // A line that is not a reply means the broker is not speaking the protocol: stop trusting it.
                Err(_) => break,
            },
            Ok(LineRead::TooLong | LineRead::Eof) | Err(_) => break,
        }
    }
    // Dropping the senders wakes every waiting call with an error; later registrations find no table.
    *table(&pending) = None;
}

/// Hands a reply to the call waiting for its id. A reply nobody waits for (its call was cancelled) is dropped.
fn deliver(pending: &Pending, reply: Reply) {
    let Some(id) = reply.id else { return };
    let waiter = table(pending).as_mut().and_then(|map| map.remove(&id));
    if let Some(waiter) = waiter {
        let _ = waiter.send(reply);
    }
}

fn closed() -> McpError {
    broken("connection to the MCP broker closed")
}

fn broken(message: &str) -> McpError {
    McpError::Call {
        tool: "broker".into(),
        message: message.to_owned(),
    }
}

/// Connects to the broker at `socket`, lists its tools and returns them as spidair tools named `mcp__<server>__<tool>`.
/// All of them share the one connection.
pub async fn broker_tools(socket: &Path) -> Result<Vec<Arc<dyn Tool>>, McpError> {
    let client = Arc::new(BrokerClient::connect(socket).await?);
    let listed = client.list().await?;
    Ok(listed
        .into_iter()
        .filter(|t| valid_tool_name(&tool_name(&t.server, &t.name)))
        .map(|t| {
            Arc::new(McpBrokerTool {
                client: client.clone(),
                server: t.server,
                name: t.name,
                description: t.description,
                parameters: t.input_schema,
            }) as Arc<dyn Tool>
        })
        .collect())
}

/// A remote tool reached through the broker. Built by [`broker_tools`].
pub struct McpBrokerTool {
    client: Arc<BrokerClient>,
    server: String,
    name: String,
    description: String,
    parameters: Value,
}

impl Tool for McpBrokerTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: tool_name(&self.server, &self.name),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            ..Default::default()
        }
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        Box::pin(run(
            self.client.clone(),
            self.server.clone(),
            self.name.clone(),
            args,
            ctx.cancel,
        ))
    }
}

/// Waits up to [`SLOW_AFTER`] for the reply. A cancel first aborts the call; a slower call goes to the background.
async fn run(
    client: Arc<BrokerClient>,
    server: String,
    tool: String,
    args: Value,
    cancel: CancelToken,
) -> spidair_types::Result<ToolOutcome> {
    let (id, mut rx) = match client.start_call(&server, &tool, args).await {
        Ok(started) => started,
        Err(e) => return Ok(ToolOutcome::Done(ToolOutput::error(e.to_string()))),
    };
    let finished = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        finished = tokio::time::timeout(SLOW_AFTER, &mut rx) => Some(finished),
    };
    match finished {
        None => {
            client.cancel(id).await;
            Err(spidair_types::Error::Aborted)
        }
        Some(Ok(reply)) => Ok(ToolOutcome::Done(reply_output(reply.map_err(|_| closed())))),
        Some(Err(_elapsed)) => {
            let label = tool_name(&server, &tool);
            Ok(ToolOutcome::Pending(background(client, id, rx, &label)))
        }
    }
}

/// A job whose result a watcher task delivers. Cancelling the job aborts the call on the broker.
fn background(client: Arc<BrokerClient>, id: u64, rx: oneshot::Receiver<Reply>, label: &str) -> Job {
    let (job, completer) = Job::new(format!("{label} is running; the result arrives as a message"));
    tokio::spawn(watch(client, id, rx, completer));
    job
}

async fn watch(client: Arc<BrokerClient>, id: u64, mut rx: oneshot::Receiver<Reply>, completer: JobCompleter) {
    let output = tokio::select! {
        biased;
        () = completer.cancel.cancelled() => {
            client.cancel(id).await;
            ToolOutput::error("cancelled")
        }
        reply = &mut rx => reply_output(reply.map_err(|_| closed())),
    };
    // A dropped job has no receiver left; the task ends either way.
    completer.complete(output);
}

/// Maps a reply to a tool result. Error replies keep their text, which never holds secret values.
fn reply_output(reply: Result<Reply, McpError>) -> ToolOutput {
    match reply {
        Ok(Reply {
            ok: true,
            content,
            is_error,
            ..
        }) => ToolOutput {
            content: content.unwrap_or_default(),
            details: None,
            is_error,
        },
        Ok(Reply { error, .. }) => ToolOutput::error(error.unwrap_or_else(|| "mcp broker call failed".into())),
        Err(e) => ToolOutput::error(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_connection_error_text() {
        assert_eq!(
            closed().to_string(),
            "mcp tool broker: connection to the MCP broker closed"
        );
    }

    /// A client and the broker's end of its connection.
    fn connected() -> (BrokerClient, tokio::io::DuplexStream) {
        let (ours, brokers) = tokio::io::duplex(1 << 16);
        (BrokerClient::over(ours), brokers)
    }

    #[tokio::test]
    async fn a_blank_line_from_the_broker_does_not_end_the_connection() {
        let (client, brokers) = connected();
        let (read, mut write) = tokio::io::split(brokers);
        let answer = async {
            let mut line = Vec::new();
            read_line_capped(&mut BufReader::new(read), &mut line, MAX_LINE)
                .await
                .unwrap();
            write
                .write_all(b"\n{\"id\":1,\"ok\":true,\"tools\":[]}\n")
                .await
                .unwrap();
        };
        let (listed, ()) = tokio::join!(client.list(), answer);
        assert_eq!(listed.unwrap(), []);
    }

    /// The broker sends no reply to an aborted call, so nothing would ever take it off the table.
    #[tokio::test]
    async fn a_cancelled_call_is_not_waited_for_any_more() {
        let (client, _brokers) = connected();
        let (id, _reply) = client.start_call("s", "t", Value::Null).await.unwrap();
        assert_eq!(table(&client.pending).as_ref().map(HashMap::len), Some(1));
        client.cancel(id).await;
        assert_eq!(table(&client.pending).as_ref().map(HashMap::len), Some(0));
    }

    #[tokio::test]
    async fn a_request_may_be_16_mib_long_and_no_longer() {
        let (client, brokers) = connected();
        let empty = r#"{"id":1,"op":"call","server":"s","tool":"t","args":{"text":""}}"#;
        let args = |len: usize| serde_json::json!({"text": "x".repeat(len - empty.len())});
        let read = tokio::spawn(async move {
            let mut line = Vec::new();
            let read = read_line_capped(&mut BufReader::new(brokers), &mut line, 16_777_216).await;
            (read.unwrap(), line.len())
        });
        client
            .start_call("s", "t", args(16_777_216))
            .await
            .expect("16 MiB are sent");
        assert_eq!(read.await.unwrap(), (LineRead::Line, 16_777_216));
        let refused = client.start_call("s", "t", args(16_777_217)).await.unwrap_err();
        assert_eq!(refused.to_string(), "mcp tool broker: request is larger than 16 MiB");
    }
}
