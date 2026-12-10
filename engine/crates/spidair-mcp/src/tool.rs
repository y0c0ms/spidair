//! Wrapper that exposes a remote MCP tool as a spidair tool. Tools are built by [`crate::bundle::McpBundle::load`];
//! nothing here connects to a server by itself. A call runs in its own task, so a slow call can be moved to the
//! background (see [`SLOW_AFTER`]) and aborting the task drops the call, which rmcp reports to the server as cancelled.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use spidair_types::{
    BoxFuture, CancelToken, Error, Job, JobCompleter, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
};
use tokio::task::{JoinError, JoinHandle};

use crate::McpError;
use crate::client::{CallResult, McpServer, RemoteTool};

/// How long a call may run before `execute` returns [`ToolOutcome::Pending`] and the result follows as a message.
pub const SLOW_AFTER: Duration = Duration::from_secs(2);

/// The name the model sees for a remote tool: `mcp__<server>__<tool>`.
pub fn tool_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

/// True when `name` matches the provider's tool name rule, `^[a-zA-Z0-9_-]{1,64}$`. Checked on the full
/// [`tool_name`], so the server and tool parts share the 64 characters.
pub fn valid_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A tool of one remote server, as a spidair tool. Its siblings share the same server connection.
pub struct McpTool {
    server: Arc<McpServer>,
    remote: RemoteTool,
}

impl McpTool {
    /// Wraps `remote`, a tool listed by `server`.
    pub fn new(server: Arc<McpServer>, remote: RemoteTool) -> Self {
        Self { server, remote }
    }
}

impl Tool for McpTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: tool_name(self.server.name(), &self.remote.name),
            description: self.remote.description.clone(),
            parameters: self.remote.input_schema.clone(),
            ..Default::default()
        }
    }

    fn execute(
        &self,
        _call_id: String,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'_, spidair_types::Result<ToolOutcome>> {
        let label = tool_name(self.server.name(), &self.remote.name);
        Box::pin(run(
            self.server.clone(),
            self.remote.name.clone(),
            label,
            args,
            ctx.cancel,
        ))
    }
}

type CallTask = JoinHandle<Result<CallResult, McpError>>;

/// Runs the call for up to [`SLOW_AFTER`]. Cancelling before that aborts it; a slower call goes to the background.
async fn run(
    server: Arc<McpServer>,
    tool: String,
    label: String,
    args: Value,
    cancel: CancelToken,
) -> spidair_types::Result<ToolOutcome> {
    let mut call = tokio::spawn(async move { server.call_tool(&tool, args, &CancelToken::new()).await });
    let finished = tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        finished = tokio::time::timeout(SLOW_AFTER, &mut call) => Some(finished),
    };
    match finished {
        None => {
            call.abort();
            Err(Error::Aborted)
        }
        Some(Ok(joined)) => Ok(ToolOutcome::Done(output(joined))),
        Some(Err(_elapsed)) => Ok(ToolOutcome::Pending(background(call, &label))),
    }
}

/// A job whose result a watcher task delivers. Cancelling the job aborts the call.
fn background(call: CallTask, label: &str) -> Job {
    let (job, completer) = Job::new(format!("{label} is running; the result arrives as a message"));
    tokio::spawn(watch(call, completer));
    job
}

async fn watch(mut call: CallTask, completer: JobCompleter) {
    let finished = tokio::select! {
        biased;
        () = completer.cancel.cancelled() => None,
        joined = &mut call => Some(joined),
    };
    let output = match finished {
        None => {
            call.abort();
            ToolOutput::error("cancelled")
        }
        Some(joined) => output(joined),
    };
    // A dropped job has no receiver left; the task ends either way.
    completer.complete(output);
}

/// Maps the outcome of a call to a tool result. Errors keep their text, which never holds secret values.
fn output(joined: Result<Result<CallResult, McpError>, JoinError>) -> ToolOutput {
    match joined {
        Ok(Ok(result)) => ToolOutput {
            content: result.content,
            details: None,
            is_error: result.is_error,
        },
        Ok(Err(McpError::Cancelled)) => ToolOutput::error("cancelled"),
        Ok(Err(err)) => ToolOutput::error(err.to_string()),
        Err(_) => ToolOutput::error("mcp call task failed"),
    }
}
