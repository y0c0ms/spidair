//! A fake view server on 127.0.0.1:0 for the client tests. It checks the token in the query like the real daemon.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

/// One scripted server message: a text frame, or a clean close.
pub(crate) enum Out {
    Text(String),
    Close,
}

/// The fake server: its URL, the text frames the client sent, and its task.
pub(crate) struct FakeServer {
    pub(crate) url: String,
    pub(crate) commands: mpsc::UnboundedReceiver<String>,
    pub(crate) task: JoinHandle<()>,
}

/// Binds a loopback listener and returns it with its `ws://` URL.
pub(crate) async fn bind() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    (listener, format!("ws://127.0.0.1:{port}/view"))
}

/// Accepts one connection and completes the handshake only if its query carries `token`.
pub(crate) async fn accept_checked(listener: &TcpListener, token: &'static str) -> Option<WebSocketStream<TcpStream>> {
    let (stream, _) = listener.accept().await.ok()?;
    let expected = format!("token={token}");
    #[expect(
        clippy::result_large_err,
        reason = "the handshake callback type fixes the error type"
    )]
    let check = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().query() == Some(expected.as_str()) {
            return Ok(resp);
        }
        Err(Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(None)
            .expect("response"))
    };
    accept_hdr_async(stream, check).await.ok()
}

/// Starts a server that accepts only `token`, sends `script` in order, then records the client's text frames.
pub(crate) async fn spawn(token: &'static str, script: Vec<Out>) -> FakeServer {
    let (listener, url) = bind().await;
    let (tx, commands) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let Some(mut ws) = accept_checked(&listener, token).await else {
            return;
        };
        for out in script {
            let sent = match out {
                Out::Text(text) => ws.send(Message::text(text)).await,
                Out::Close => {
                    let _ = ws.send(Message::Close(None)).await;
                    break;
                }
            };
            if sent.is_err() {
                return;
            }
        }
        while let Some(Ok(message)) = ws.next().await {
            if let Message::Text(text) = message {
                let _ = tx.send(text.to_string());
            }
        }
    });
    FakeServer { url, commands, task }
}

/// A frame message with the given sequence number and JPEG bytes (base64 on the wire).
pub(crate) fn frame_json(seq: u64, jpeg_b64: &str) -> String {
    format!(
        r#"{{"v":1,"type":"frame","seq":{seq},"tabId":7,"url":"https://example.test/","title":"Example","ts":1700000000123,"width":640,"height":480,"jpeg":"{jpeg_b64}"}}"#
    )
}
