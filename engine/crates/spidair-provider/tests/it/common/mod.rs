//! A scripted HTTP server for provider tests: each connection gets the next reply; requests are recorded.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on errors"
)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use spidair_types::{AssistantEvent, AssistantMessage, CancelToken, Model, Provider, StreamRequest};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What the server answers.
pub(crate) enum Reply {
    /// 200 `text/event-stream`, the chunks written one by one (with a short pause between them).
    Sse(Vec<String>),
    /// A status with headers and body.
    Status(u16, Vec<(&'static str, &'static str)>, String),
    /// The connection is closed with no answer (a server or a network that is down).
    Down,
    /// 200, the chunks, then the connection stays open.
    Hang(Vec<String>),
}

/// A recorded request.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub(crate) path: String,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: serde_json::Value,
    /// The body as it came, byte for byte.
    pub(crate) raw: Vec<u8>,
}

pub(crate) struct Mock {
    pub(crate) url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    pub(crate) async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let reply = queue.lock().unwrap().pop_front();
                tokio::spawn(serve(sock, reply, log.clone()));
            }
        });
        Self { url, seen }
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

async fn serve(mut sock: TcpStream, reply: Option<Reply>, log: Arc<Mutex<Vec<Seen>>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = sock.read(&mut chunk).await.unwrap();
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let path = lines.next().unwrap().split(' ').nth(1).unwrap().to_owned();
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_lowercase(), v.to_owned()))
        .collect();
    let len: usize = headers.get("content-length").map_or(0, |v| v.parse().unwrap());
    while buf.len() < head_end + len {
        let n = sock.read(&mut chunk).await.unwrap();
        buf.extend_from_slice(&chunk[..n]);
    }
    let raw = buf[head_end..head_end + len].to_vec();
    let body = serde_json::from_slice(&raw).unwrap_or_default();
    log.lock().unwrap().push(Seen {
        path,
        headers,
        body,
        raw,
    });
    match reply.expect("no reply left") {
        Reply::Status(code, headers, body) => {
            let mut out = format!(
                "HTTP/1.1 {code} X\r\nconnection: close\r\ncontent-length: {}\r\n",
                body.len()
            );
            for (k, v) in headers {
                out.extend([k, ": ", v, "\r\n"]);
            }
            out.push_str("\r\n");
            out.push_str(&body);
            let _ = sock.write_all(out.as_bytes()).await;
        }
        Reply::Sse(chunks) => {
            write_sse(&mut sock, &chunks).await;
        }
        Reply::Down => return,
        Reply::Hang(chunks) => {
            write_sse(&mut sock, &chunks).await;
            tokio::time::sleep(Duration::from_mins(1)).await;
        }
    }
    let _ = sock.shutdown().await;
}

async fn write_sse(sock: &mut TcpStream, chunks: &[String]) {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let _ = sock.write_all(head.as_bytes()).await;
    for c in chunks {
        let _ = sock.write_all(c.as_bytes()).await;
        let _ = sock.flush().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// An SSE event with a name.
pub(crate) fn event(name: &str, data: &serde_json::Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// An SSE data-only event.
pub(crate) fn data(data: &serde_json::Value) -> String {
    format!("data: {data}\n\n")
}

/// Runs `req` and collects all events.
pub(crate) async fn collect(provider: &dyn Provider, req: StreamRequest) -> Vec<AssistantEvent> {
    let mut rx = provider.stream(req, CancelToken::new());
    let mut out = Vec::new();
    while let Some(ev) = rx.recv().await {
        out.push(ev);
    }
    out
}

/// The final message, reason and retryable flag of an event list.
pub(crate) fn last(events: &[AssistantEvent]) -> (&AssistantMessage, bool) {
    match events.last().unwrap() {
        AssistantEvent::Done { message, .. } => (message, false),
        AssistantEvent::Error { message, retryable, .. } => (message, *retryable),
        other => panic!("stream ended with {other:?}"),
    }
}

/// A model of `api` served by the mock.
pub(crate) fn model(api: &str, url: &str) -> Model {
    Model {
        id: "m1".into(),
        name: "m1".into(),
        api: api.into(),
        provider: "test".into(),
        base_url: url.into(),
        reasoning: true,
        input: vec![spidair_types::InputModality::Text, spidair_types::InputModality::Image],
        context_window: 200_000,
        max_tokens: 32_000,
        cost: spidair_types::ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
            tiers: None,
        },
        ..Model::default()
    }
}
