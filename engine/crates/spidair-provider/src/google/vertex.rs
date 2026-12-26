//! Vertex AI (`google-vertex` api), ported from Pi's `api/google-vertex.js`: the Gemini wire format on
//! `POST {baseUrl}/models/{model}:streamGenerateContent?alt=sse`, authenticated with an Application Default
//! Credentials access token in `Authorization: Bearer`.
//!
//! Project and location live in `model.base_url`, so one provider entry is one GCP project:
//! `https://{host}/v1/projects/{project}/locations/{location}/publishers/google`, where `{host}` is
//! `{location}-aiplatform.googleapis.com`, or `aiplatform.googleapis.com` for location `global`. The host side builds
//! it; this transport only appends `/models/{id}:streamGenerateContent?alt=sse`.
//!
//! The access token comes in as [`Auth::Bearer`] (the host refreshes it). A 401 ends the stream with a
//! non-retryable error that says the token was rejected, without the token or the server's body.

use reqwest::Client;
use spidair_types::{AssistantEvent, CancelToken, Provider, StreamRequest};
use tokio::sync::mpsc;

use super::{Call, extra_headers, reword_unauthorized, stream_gemini, unwrapped, wire};
use crate::Auth;

/// The Vertex AI provider.
pub(crate) struct Vertex {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
}

impl Provider for Vertex {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let model = req.model.clone();
        let body = match wire::request_body(&req, &model) {
            Ok(b) => b,
            Err(e) => return crate::http::start::<super::Chunks>(&self.client, Err(e), model, None, cancel),
        };
        let (secret, _) = self.auth.parts();
        let value = format!("Bearer {secret}");
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            model.base_url.trim_end_matches('/'),
            model.id
        );
        let call = Call {
            url,
            auth: Some(("authorization", &value)),
            headers: extra_headers(&model, &req),
            body: &body,
            unwrap: unwrapped,
            fallback_url: None,
            longest_wait: req.longest_wait,
        };
        reword_unauthorized(
            stream_gemini(&self.client, &call, req.model.clone(), cancel),
            "google-vertex",
        )
    }
}
