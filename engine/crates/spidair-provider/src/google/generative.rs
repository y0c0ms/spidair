//! The Gemini API with an API key (`google-generative-ai`, the `google` provider), ported from Pi's
//! `api/google-generative-ai.js`: `POST {baseUrl}/models/{model}:streamGenerateContent?alt=sse` with the key in
//! `x-goog-api-key`.

use reqwest::Client;
use spidair_types::{AssistantEvent, CancelToken, Provider, StreamRequest};
use tokio::sync::mpsc;

use super::{Call, extra_headers, stream_gemini, unwrapped, wire};
use crate::Auth;

/// The Gemini API provider.
pub(crate) struct Generative {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
}

impl Provider for Generative {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let model = req.model.clone();
        let body = match wire::request_body(&req, &model) {
            Ok(b) => b,
            Err(e) => return crate::http::start::<super::Chunks>(&self.client, Err(e), model, None, cancel),
        };
        let (secret, bearer) = self.auth.parts();
        let (name, value) = if bearer {
            ("authorization", format!("Bearer {secret}"))
        } else {
            ("x-goog-api-key", secret)
        };
        let url = format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            model.base_url.trim_end_matches('/'),
            model.id
        );
        let call = Call {
            url,
            auth: Some((name, &value)),
            headers: extra_headers(&model, &req),
            body: &body,
            unwrap: unwrapped,
            fallback_url: None,
            longest_wait: req.longest_wait,
        };
        stream_gemini(&self.client, &call, req.model.clone(), cancel)
    }
}
