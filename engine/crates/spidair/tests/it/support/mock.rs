//! A mock Anthropic Messages API that answers every request by routing on its parsed body.
//!
//! The swarm tests need replies that depend on the run that asks (the manager, a lead, a worker), so the route gets the
//! whole request body and returns a [`Reply`]. Requests are recorded in arrival order. Plain HTTP/1.1 on 127.0.0.1, one
//! request per connection. The SSE shapes match what the real provider parses (see `spidair-rpc`'s mock for the same
//! events with a script instead of a route).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the mock answers to one request.
pub(crate) enum Reply {
    /// A text block (`stop_reason` `end_turn`).
    Text(String),
    /// A text block whose `message_start` reports `input_tokens` as the request's input size (the agent counts
    /// `input + output + cache` of the last reply as the context size, so this is how a test crosses a threshold).
    Sized { text: String, input_tokens: u64 },
    /// One `tool_use` block with this input (`stop_reason` `tool_use`).
    ToolUse { name: String, input: Value },
    /// A non-2xx JSON error. The provider retries 408, 409, 429 and 5xx, so the failing runs use 400.
    Error { status: u16, body: String },
    /// A non-2xx JSON error with response headers (a used-up usage window names its reset there).
    Refusal {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    /// Never answered: the connection stays open until the client closes it (a run the test stops).
    Hold,
}

type Route = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;
type Requests = Arc<Mutex<Vec<Value>>>;

/// A running mock. Dropping it does not stop the accept loop until the runtime shuts down.
pub(crate) struct Mock {
    base_url: String,
    requests: Requests,
}

impl Mock {
    /// Binds `127.0.0.1` on a free port; every request is answered by `route`.
    #[expect(
        clippy::expect_used,
        reason = "a test server that cannot bind must fail the test loudly"
    )]
    pub(crate) async fn start(route: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind 127.0.0.1:0");
        let addr = listener.local_addr().expect("local address");
        let route: Route = Arc::new(route);
        let requests: Requests = Arc::default();
        let (route_shared, requests_shared) = (Arc::clone(&route), Arc::clone(&requests));
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                tokio::spawn(serve(sock, Arc::clone(&route_shared), Arc::clone(&requests_shared)));
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
        }
    }

    /// `http://127.0.0.1:PORT`, no `/v1`: the provider appends `/v1/messages`.
    pub(crate) fn base_url(&self) -> String {
        self.base_url.clone()
    }

    /// The parsed bodies of the requests served so far, in order.
    pub(crate) fn requests(&self) -> Vec<Value> {
        lock(&self.requests).clone()
    }
}

fn lock(requests: &Requests) -> MutexGuard<'_, Vec<Value>> {
    requests.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn serve(mut sock: TcpStream, route: Route, requests: Requests) {
    let body = match read_body(&mut sock).await {
        Ok(body) => body,
        Err(why) => {
            let _ = sock.write_all(&http(400, &format!("mock: {why}"))).await;
            return;
        }
    };
    let (reply, n) = {
        let mut recorded = lock(&requests);
        recorded.push(body.clone());
        (route(&body), recorded.len())
    };
    if let Reply::Hold = reply {
        // Stays open until the client closes its end (the runner kills the child when the test stops the run).
        let mut sink = [0u8; 256];
        while matches!(sock.read(&mut sink).await, Ok(read) if read > 0) {}
        return;
    }
    let _ = sock.write_all(&render(&reply, n)).await;
    let _ = sock.shutdown().await;
}

/// Reads one request: the head, then `Content-Length` bytes of JSON body.
async fn read_body(sock: &mut TcpStream) -> Result<Value, String> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        fill(sock, &mut buf).await?;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let len: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        fill(sock, &mut buf).await?;
    }
    serde_json::from_slice(&buf[head_end..head_end + len]).map_err(|e| format!("body is not JSON: {e}"))
}

async fn fill(sock: &mut TcpStream, buf: &mut Vec<u8>) -> Result<(), String> {
    let mut chunk = [0u8; 4096];
    let read = sock.read(&mut chunk).await.map_err(|e| format!("read: {e}"))?;
    if read == 0 {
        return Err("connection closed before the request was complete".into());
    }
    buf.extend_from_slice(&chunk[..read]);
    Ok(())
}

/// The full HTTP response for a reply. `n` is the request number, used for tool call ids.
fn render(reply: &Reply, n: usize) -> Vec<u8> {
    match reply {
        Reply::Text(text) => sse(&text_events(text, 10)),
        Reply::Sized { text, input_tokens } => sse(&text_events(text, *input_tokens)),
        Reply::ToolUse { name, input } => sse(&tool_events(&format!("toolu_{n}"), name, input)),
        Reply::Error { status, body } => http(*status, body),
        Reply::Refusal { status, headers, body } => http_with(*status, headers, body),
        // `serve` never renders a hold: the connection is kept open instead.
        Reply::Hold => Vec::new(),
    }
}

fn http(status: u16, body: &str) -> Vec<u8> {
    http_with(status, &[], body)
}

fn http_with(status: u16, headers: &[(String, String)], body: &str) -> Vec<u8> {
    let mut extra = String::new();
    for (name, value) in headers {
        extra.extend([name, ": ", value, "\r\n"]);
    }
    format!(
        "HTTP/1.1 {status} Mock Error\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn sse(events: &[String]) -> Vec<u8> {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let mut out = head.as_bytes().to_vec();
    for ev in events {
        out.extend_from_slice(ev.as_bytes());
    }
    out
}

fn text_events(text: &str, input_tokens: u64) -> Vec<String> {
    let mut events = vec![
        message_start(input_tokens),
        block_start(&json!({"type": "text", "text": ""})),
    ];
    for piece in halves(text) {
        events.push(block_delta(&json!({"type": "text_delta", "text": piece})));
    }
    events.push(block_stop());
    events.extend(message_end("end_turn"));
    events
}

fn tool_events(id: &str, name: &str, input: &Value) -> Vec<String> {
    let mut events = vec![
        message_start(10),
        block_start(&json!({"type": "tool_use", "id": id, "name": name, "input": {}})),
    ];
    let json = input.to_string();
    for piece in halves(&json) {
        events.push(block_delta(&json!({"type": "input_json_delta", "partial_json": piece})));
    }
    events.push(block_stop());
    events.extend(message_end("tool_use"));
    events
}

/// Splits `s` in two at a character boundary (the second half may be empty for one-character strings).
fn halves(s: &str) -> Vec<&str> {
    let mid = s.char_indices().nth(s.chars().count() / 2).map_or(s.len(), |(i, _)| i);
    [&s[..mid], &s[mid..]].into_iter().filter(|p| !p.is_empty()).collect()
}

fn event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

fn message_start(input_tokens: u64) -> String {
    event(
        "message_start",
        &json!({"type": "message_start", "message": {"id": "msg_mock", "model": "mock",
            "usage": {"input_tokens": input_tokens, "output_tokens": 1}}}),
    )
}

/// Every block is content block 0: one block per reply.
fn block_start(block: &Value) -> String {
    event(
        "content_block_start",
        &json!({"type": "content_block_start", "index": 0, "content_block": block}),
    )
}

fn block_delta(delta: &Value) -> String {
    event(
        "content_block_delta",
        &json!({"type": "content_block_delta", "index": 0, "delta": delta}),
    )
}

fn block_stop() -> String {
    event("content_block_stop", &json!({"type": "content_block_stop", "index": 0}))
}

fn message_end(stop_reason: &str) -> Vec<String> {
    vec![
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": stop_reason}, "usage": {"output_tokens": 5}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ]
}

// ---- helpers for routes: read the conversation of a request body ----

fn messages(body: &Value) -> &[Value] {
    body["messages"].as_array().map_or(&[], Vec::as_slice)
}

/// The text parts of a message `content` (a string, or blocks: `text` directly, `tool_result` by its content).
pub(crate) fn texts(content: &Value) -> Vec<String> {
    match content {
        Value::String(s) => vec![s.clone()],
        Value::Array(blocks) => blocks
            .iter()
            .flat_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(str::to_owned).into_iter().collect(),
                Some("tool_result") => texts(&b["content"]),
                _ => vec![],
            })
            .collect(),
        _ => vec![],
    }
}

/// The text of the last user message (the prompt of the run's latest request, or the text beside a tool result).
pub(crate) fn last_user_text(body: &Value) -> String {
    messages(body)
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| texts(&m["content"]).join("\n"))
        .unwrap_or_default()
}

/// The text of the first user message: the task of a run (or the prompt of a print run).
pub(crate) fn first_user_text(body: &Value) -> String {
    messages(body)
        .iter()
        .find(|m| m["role"] == "user")
        .map(|m| texts(&m["content"]).join("\n"))
        .unwrap_or_default()
}

/// The first word of the first user message: the role the test gave the run (`manager`, `lead-1`, `worker-a`...).
pub(crate) fn role(body: &Value) -> String {
    first_user_text(body)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Every user-side text of the conversation (prompts, follow-ups and tool results), joined with newlines.
pub(crate) fn user_text(body: &Value) -> String {
    messages(body)
        .iter()
        .filter(|m| m["role"] == "user")
        .flat_map(|m| texts(&m["content"]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of each tool result of the conversation, in order.
pub(crate) fn tool_results(body: &Value) -> Vec<String> {
    messages(body)
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter(|b| b["type"] == "tool_result")
        .map(|b| texts(&b["content"]).join("\n"))
        .collect()
}

/// How many model turns the conversation has had (one assistant message per turn).
pub(crate) fn turns(body: &Value) -> usize {
    messages(body).iter().filter(|m| m["role"] == "assistant").count()
}

/// The run ids (`run-` plus letters and digits) in `text`, in order.
pub(crate) fn run_ids(text: &str) -> Vec<String> {
    text.match_indices("run-")
        .map(|(i, _)| {
            text[i..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect::<String>()
        })
        .collect()
}
