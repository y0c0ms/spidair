//! Gemini transports. [`wire`] is the Gemini `generateContent` format shared by all of them; a transport builds its
//! URL, headers and body envelope and hands them to [`stream_gemini`], which sends with the shared retries, decodes
//! the SSE stream and ends it with exactly one `Done` or `Error`.
//!
//! - [`generative`]: the Gemini API with an API key (`google-generative-ai`).
//! - [`code_assist`]: Cloud Code Assist (`google-gemini-cli` api, the `google-antigravity` provider).
//! - [`vertex`]: Vertex AI (`google-vertex` api).

pub(crate) mod code_assist;
pub(crate) mod generative;
pub(crate) mod vertex;
pub(crate) mod wire;

use reqwest::Client;
use serde_json::Value;
use spidair_types::{AssistantEvent, CancelToken, Model};
use tokio::sync::mpsc;

use crate::http::{Cx, Handler, HttpRequest, OnReject};
use crate::sse::SseEvent;

/// Picks the Gemini response chunk out of one SSE `data` JSON: the whole value for the Gemini API and Vertex AI, its
/// `response` field for Code Assist. `None` skips the event.
pub(crate) type Unwrap = fn(&Value) -> Option<&Value>;

/// The Gemini API and Vertex AI send the chunk itself.
#[expect(clippy::unnecessary_wraps, reason = "has the type of Unwrap")]
pub(crate) fn unwrapped(v: &Value) -> Option<&Value> {
    Some(v)
}

/// One streaming Gemini request.
pub(crate) struct Call<'a> {
    /// Full URL (`...:streamGenerateContent?alt=sse`).
    pub(crate) url: String,
    /// The credential header, marked sensitive: name and value.
    pub(crate) auth: Option<(&'a str, &'a str)>,
    /// Other headers: the model's, then the request's (later pairs win).
    pub(crate) headers: Vec<(&'a str, &'a str)>,
    /// The JSON body, envelope included.
    pub(crate) body: &'a Value,
    /// Gets the chunk out of an SSE event.
    pub(crate) unwrap: Unwrap,
    /// Another URL for the same request, tried once when the server answers 429, 404 or 5xx.
    pub(crate) fallback_url: Option<String>,
}

/// Starts `call` on the tokio runtime and returns the events of `model`'s response. A body or header that cannot
/// be built ends the stream at once with an `Error` event.
pub(crate) fn stream_gemini(
    client: &Client,
    call: &Call<'_>,
    model: Model,
    cancel: CancelToken,
) -> mpsc::Receiver<AssistantEvent> {
    let built =
        HttpRequest::new(call.url.clone(), call.headers.iter().copied(), call.auth, call.body).map(|mut req| {
            if let Some(url) = call.fallback_url.clone() {
                let (headers, body) = (req.headers.clone(), req.body.clone());
                req.on_reject = Some(OnReject(Box::new(move |status, _| {
                    (status == 429 || status == 404 || status >= 500).then(|| HttpRequest {
                        url: url.clone(),
                        headers: headers.clone(),
                        body: body.clone(),
                        cache: None,
                        on_reject: None,
                    })
                })));
            }
            (
                req,
                Chunks {
                    state: wire::ChunkState::default(),
                    unwrap: call.unwrap,
                },
            )
        });
    crate::http::start(client, built, model, cancel)
}

/// Feeds SSE events to the chunk state machine.
struct Chunks {
    state: wire::ChunkState,
    unwrap: Unwrap,
}

impl Handler for Chunks {
    fn on_event(&mut self, ev: SseEvent, cx: &mut Cx) -> Result<(), String> {
        let data = ev.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let value: Value = serde_json::from_str(data).map_err(|e| format!("Invalid Gemini stream chunk: {e}"))?;
        match (self.unwrap)(&value) {
            Some(chunk) => self.state.chunk(chunk, cx),
            None => Ok(()),
        }
    }

    fn finish(&mut self, cx: &mut Cx) -> Result<(), String> {
        self.state.finish(cx)
    }
}

/// The request headers: the model's, then the request's.
pub(crate) fn extra_headers<'a>(model: &'a Model, req: &'a spidair_types::StreamRequest) -> Vec<(&'a str, &'a str)> {
    model
        .headers
        .iter()
        .flatten()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(req.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .collect()
}

/// Rewords the final 401 error of `rx` (the server rejected the bearer token) so it says what to do and never
/// carries the server's body; the error stays non-retryable. The host refreshes the token and the next turn
/// reads the new one.
pub(crate) fn reword_unauthorized(
    mut rx: mpsc::Receiver<AssistantEvent>,
    provider: &str,
) -> mpsc::Receiver<AssistantEvent> {
    let (tx, out) = mpsc::channel(64);
    let note = format!(
        "401 the {provider} access token was rejected (expired or revoked); refresh it or sign in again: /login {provider}"
    );
    tokio::spawn(async move {
        while let Some(mut ev) = rx.recv().await {
            if let AssistantEvent::Error { message, retryable, .. } = &mut ev
                && message.error_message.as_deref().is_some_and(|m| m.starts_with("401 "))
            {
                message.error_message = Some(note.clone());
                *retryable = false;
            }
            if tx.send(ev).await.is_err() {
                break;
            }
        }
    });
    out
}
