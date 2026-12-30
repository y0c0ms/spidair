//! Fake MCP server used by the client tests (stdio and streamable HTTP).
//!
//! Speaks MCP over stdio (newline-delimited JSON-RPC on stdin/stdout, built on rmcp's server side). Only protocol
//! messages go to stdout; nothing is logged. Tools:
//! - `echo {text}`: the text back.
//! - `add {a, b}`: the sum, as text.
//! - `fail {}`: a tool error (`isError: true`), not a protocol error.
//! - `slow {ms}`: sleeps `ms` milliseconds, stops when the client cancels, then answers `slept <ms>`.
//! - `image {}`: one 1x1 PNG image block.
//!
//! With `FAKE_MCP_SILENT_LIST` set, `tools/list` is never answered.
//! With `FAKE_MCP_SLOW_FILE` set, `slow` writes `started` there, then `cancelled` when the client cancels.
//!
//! Any other tool name is a JSON-RPC error (invalid params).

use std::{future::Future, sync::Arc, time::Duration};

use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    transport::stdio,
};
use serde_json::{Value, json};

/// 1x1 transparent PNG, base64.
const PNG_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

#[derive(Clone, Copy, Default)]
struct FakeServer;

/// Object schema from a `json!` literal.
fn schema(value: Value) -> Arc<JsonObject> {
    Arc::new(match value {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    })
}

fn tools() -> Vec<Tool> {
    let mut out = vec![
        Tool::new(
            "echo",
            "Echo the text back",
            schema(json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            })),
        ),
        Tool::new(
            "add",
            "Add two numbers",
            schema(json!({
                "type": "object",
                "properties": {"a": {"type": "number"}, "b": {"type": "number"}},
                "required": ["a", "b"]
            })),
        ),
        Tool::new(
            "fail",
            "Always fails",
            schema(json!({"type": "object", "properties": {}})),
        ),
        Tool::new(
            "slow",
            "Sleep, then answer",
            schema(json!({
                "type": "object",
                "properties": {"ms": {"type": "integer", "minimum": 0}},
                "required": ["ms"]
            })),
        ),
        Tool::new(
            "image",
            "Return a small image",
            schema(json!({"type": "object", "properties": {}})),
        ),
    ];
    if std::env::var_os("FAKE_MCP_EXTRA").is_some() {
        for name in ["structured", "big", "audio", "blob", "resource"] {
            out.push(Tool::new(
                name,
                "Extra tool",
                schema(json!({"type": "object", "properties": {}})),
            ));
        }
    }
    out
}

fn text_result(text: impl Into<String>) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text)]).into()
}

/// Argument `name` as a number, or an invalid-params error.
fn number_arg(args: &JsonObject, name: &str) -> Result<f64, ErrorData> {
    args.get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| ErrorData::invalid_params(format!("argument `{name}` must be a number"), None))
}

/// Milliseconds for `slow`: a non-negative integer.
fn ms_arg(args: &JsonObject) -> Result<u64, ErrorData> {
    args.get("ms")
        .and_then(Value::as_u64)
        .ok_or_else(|| ErrorData::invalid_params("argument `ms` must be a non-negative integer", None))
}

/// Writes where `slow` is to the file named by `FAKE_MCP_SLOW_FILE`, when set: a test cannot see it otherwise.
fn note_slow(state: &str) {
    if let Some(path) = std::env::var_os("FAKE_MCP_SLOW_FILE") {
        let _ = std::fs::write(path, state);
    }
}

/// Sleep for `ms`, unless the client cancels first. A cancelled call sends no result (rmcp drops it).
async fn slow(ms: u64, cancelled: impl Future<Output = ()>) -> Result<CallToolResponse, ErrorData> {
    note_slow("started");
    tokio::select! {
        () = cancelled => {
            note_slow("cancelled");
            Err(ErrorData::internal_error("cancelled", None))
        }
        () = tokio::time::sleep(Duration::from_millis(ms)) => Ok(text_result(format!("slept {ms}"))),
    }
}

impl ServerHandler for FakeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(Implementation::new(
            "spidair-mcp-fake-server",
            env!("CARGO_PKG_VERSION"),
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if std::env::var_os("FAKE_MCP_SILENT_LIST").is_some() {
            std::future::pending::<()>().await;
        }
        Ok(ListToolsResult {
            tools: tools(),
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        match request.name.as_ref() {
            "echo" => {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ErrorData::invalid_params("argument `text` must be a string", None))?;
                Ok(text_result(text))
            }
            "add" => {
                let sum = number_arg(&args, "a")? + number_arg(&args, "b")?;
                Ok(text_result(sum.to_string()))
            }
            "fail" => Ok(CallToolResult::error(vec![ContentBlock::text("deliberate failure")]).into()),
            // Not listed: the server dies under the call.
            "die" => std::process::exit(3),
            "slow" => {
                let ms = ms_arg(&args)?;
                slow(ms, context.ct.cancelled()).await
            }
            "image" => Ok(CallToolResult::success(vec![ContentBlock::image(PNG_1X1, "image/png")]).into()),
            "structured" => {
                let mut result = CallToolResult::structured(json!({"n": 1}));
                result.content.clear();
                Ok(result.into())
            }
            "big" => Ok(text_result("x".repeat(1024 * 1024))),
            "audio" => Ok(CallToolResult::success(vec![ContentBlock::audio("QUJDRA==", "audio/wav")]).into()),
            "resource" => {
                let resource: rmcp::model::ResourceContents = serde_json::from_value(json!({
                    "uri": "file:///note.txt", "mimeType": "text/plain", "text": "the resource text"
                }))
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                Ok(
                    CallToolResult::success(vec![ContentBlock::Resource(rmcp::model::EmbeddedResource::new(
                        resource,
                    ))])
                    .into(),
                )
            }
            "blob" => {
                let resource: rmcp::model::ResourceContents = serde_json::from_value(json!({
                    "uri": "file:///report.pdf", "mimeType": "application/pdf", "blob": "QUJDRA=="
                }))
                .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
                Ok(
                    CallToolResult::success(vec![ContentBlock::Resource(rmcp::model::EmbeddedResource::new(
                        resource,
                    ))])
                    .into(),
                )
            }
            other => Err(ErrorData::invalid_params(format!("unknown tool `{other}`"), None)),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let running = FakeServer.serve(stdio()).await?;
    running.waiting().await?;
    Ok(())
}
