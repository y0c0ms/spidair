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

use std::time::Duration;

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
    /// The longest time the request may wait (`StreamRequest::longest_wait`).
    pub(crate) longest_wait: Option<Duration>,
}

/// Starts `call` on the tokio runtime and returns the events of `model`'s response. A body or header that cannot
/// be built ends the stream at once with an `Error` event.
/// Whether a rejected request is sent to the fallback URL: a rate limit, a model not found there, or a server error.
fn falls_back(status: u16) -> bool {
    status == 429 || status == 404 || status >= 500
}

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
                    falls_back(status).then(|| HttpRequest {
                        url: url.clone(),
                        headers: headers.clone(),
                        body: body.clone(),
                        cache: None,
                        on_reject: None,
                        bearer: None,
                        longest_wait: None,
                        origins: Vec::new(),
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
    crate::http::start(client, built, model, call.longest_wait, cancel)
}

/// Feeds SSE events to the chunk state machine.
#[derive(Clone)]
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
        .chain(crate::opencode_headers(model, req))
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use spidair_types::StreamRequest;

    use super::*;

    #[expect(clippy::unnecessary_wraps, reason = "the Unwrap type of a chunk returns an Option")]
    fn identity(v: &Value) -> Option<&Value> {
        Some(v)
    }

    #[test]
    fn a_rejected_request_falls_back_on_a_rate_limit_a_missing_model_or_a_server_error() {
        for status in [429, 404, 500, 503] {
            assert!(falls_back(status), "{status} falls back");
        }
        for status in [200, 400, 401, 403, 499] {
            assert!(!falls_back(status), "{status} does not");
        }
    }

    #[test]
    fn an_opencode_request_carries_the_session_header() {
        let model = Model {
            provider: "opencode".into(),
            base_url: "https://opencode.ai/zen/v1".into(),
            ..Model::default()
        };
        let mut req = StreamRequest {
            session_id: Some("sess-1".into()),
            ..StreamRequest::default()
        };
        assert_eq!(
            extra_headers(&model, &req),
            [("x-opencode-client", "spidair"), ("x-opencode-session", "sess-1")]
        );
        req.session_id = None;
        assert_eq!(
            extra_headers(&model, &req),
            [("x-opencode-client", "spidair")],
            "no session id: none is invented"
        );
        let other = Model {
            provider: "google".into(),
            ..Model::default()
        };
        req.session_id = Some("sess-1".into());
        assert!(
            extra_headers(&other, &req).is_empty(),
            "another provider does not get it"
        );
    }

    #[test]
    fn the_model_headers_come_before_the_request_headers() {
        let model = Model {
            headers: Some(BTreeMap::from([("x-model".to_owned(), "1".to_owned())])),
            ..Model::default()
        };
        let req = StreamRequest {
            headers: BTreeMap::from([("x-request".to_owned(), "2".to_owned())]),
            ..StreamRequest::default()
        };
        assert_eq!(extra_headers(&model, &req), [("x-model", "1"), ("x-request", "2")]);
        assert_eq!(
            extra_headers(&Model::default(), &StreamRequest::default()),
            Vec::<(&str, &str)>::new()
        );
    }

    #[test]
    fn an_empty_or_done_event_is_skipped_and_anything_else_must_be_json() {
        let model = Model::default();
        let mut cx = Cx::new(&model);
        let mut chunks = Chunks {
            state: wire::ChunkState::default(),
            unwrap: identity,
        };
        for data in ["", "   ", "[DONE]"] {
            let ev = SseEvent {
                event: None,
                data: data.to_owned(),
            };
            assert!(chunks.on_event(ev, &mut cx).is_ok(), "{data:?} is skipped");
        }
        let ev = SseEvent {
            event: None,
            data: "not json".to_owned(),
        };
        let err = chunks.on_event(ev, &mut cx).unwrap_err();
        assert!(err.starts_with("Invalid Gemini stream chunk"), "{err}");
    }
}
