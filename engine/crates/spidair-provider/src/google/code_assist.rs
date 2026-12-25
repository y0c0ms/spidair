//! Cloud Code Assist (`google-gemini-cli` api, the `google-antigravity` provider), ported from omp's
//! `providers/google-gemini-cli.ts`: the Gemini wire format wrapped as
//! `{project, model, request, requestType: "agent", userAgent: "antigravity", requestId}` and posted to
//! `{endpoint}/v1internal:streamGenerateContent?alt=sse`; each SSE chunk is `{response: <Gemini chunk>}`.
//!
//! - Endpoint: Antigravity's daily endpoint `https://daily-cloudcode-pa.googleapis.com` (what the catalog's `baseUrl`
//!   says, or an empty one), with the sandbox `https://daily-cloudcode-pa.sandbox.googleapis.com` tried once when the
//!   daily one answers 429, 404 or 5xx. Any other `model.base_url` (tests, overrides) is the only endpoint.
//! - Headers: `User-Agent: antigravity/{version} {os}/{arch}` (what omp sends for Antigravity streaming calls; the
//!   real client sends nothing else), `Accept: text/event-stream`, `Authorization: Bearer`.
//! - Credentials: [`Auth::Bearer`] whose secret is Pi's JSON `{"token": "...", "projectId": "..."}`. A bare token has
//!   no project, so the request fails with a sign-in message.
//! - Non-Claude models get no `maxOutputTokens` (omp drops it for them).
//! - A 401 ends the stream with a non-retryable error that says the token was rejected.

use std::hash::{BuildHasher, RandomState};

use reqwest::Client;
use serde_json::{Value, json};
use spidair_types::{AssistantEvent, CancelToken, Error, Provider, StreamRequest};
use tokio::sync::mpsc;

use super::{Call, extra_headers, reword_unauthorized, stream_gemini, wire};
use crate::Auth;

const PROVIDER: &str = "google-antigravity";
const DAILY: &str = "https://daily-cloudcode-pa.googleapis.com";
const SANDBOX: &str = "https://daily-cloudcode-pa.sandbox.googleapis.com";
const VERSION: &str = "1.104.0";
const PATH: &str = "/v1internal:streamGenerateContent?alt=sse";

/// The Code Assist provider.
pub(crate) struct CodeAssist {
    pub(crate) client: Client,
    pub(crate) auth: Auth,
}

/// `{response}` of a chunk; an in-stream `{error}` passes through for the shared decoder to report.
fn response(v: &Value) -> Option<&Value> {
    v.get("response").or_else(|| v.get("error").map(|_| v))
}

/// The access token and project of the bearer secret (Pi's `{"token", "projectId"}` JSON).
fn credentials(secret: &str) -> Result<(String, String), Error> {
    let parsed: Option<(String, String)> = serde_json::from_str::<Value>(secret).ok().and_then(|v| {
        let get = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        Some((get("token")?, get("projectId")?))
    });
    parsed.ok_or_else(|| {
        Error::Config(format!(
            "the {PROVIDER} credential has no project id; sign in again: /login {PROVIDER}"
        ))
    })
}

/// Antigravity's user agent: `antigravity/{version} {os}/{arch}` with Go-style names.
fn user_agent() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "x86" => "386",
        "aarch64" => "arm64",
        other => other,
    };
    format!("antigravity/{VERSION} {os}/{arch}")
}

/// The request URL and the fallback URL for the model's `base_url`: the default (empty, or the daily endpoint the
/// catalog names) keeps the sandbox fallback; any other base is the only endpoint.
fn endpoints(base_url: &str) -> (String, Option<String>) {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() || base == DAILY {
        (format!("{DAILY}{PATH}"), Some(format!("{SANDBOX}{PATH}")))
    } else {
        (format!("{base}{PATH}"), None)
    }
}

fn request_id() -> String {
    let h = RandomState::new();
    format!("agent-{:016x}{:016x}", h.hash_one(1u8), h.hash_one(2u8))
}

impl Provider for CodeAssist {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let model = req.model.clone();
        let failed =
            |e: Error, model, cancel| crate::http::start::<super::Chunks>(&self.client, Err(e), model, None, cancel);
        let (token, project) = match credentials(&self.auth.parts().0) {
            Ok(c) => c,
            Err(e) => return failed(e, model, cancel),
        };
        let mut inner = match wire::request_body(&req, &model) {
            Ok(b) => b,
            Err(e) => return failed(e, model, cancel),
        };
        if !model.id.contains("claude")
            && let Some(cfg) = inner.get_mut("generationConfig").and_then(Value::as_object_mut)
        {
            cfg.remove("maxOutputTokens");
            if cfg.is_empty() {
                inner.as_object_mut().map(|o| o.remove("generationConfig"));
            }
        }
        let body = json!({
            "project": project,
            "model": model.id,
            "request": inner,
            "requestType": "agent",
            "userAgent": "antigravity",
            "requestId": request_id(),
        });
        let (url, fallback_url) = endpoints(&model.base_url);
        let value = format!("Bearer {token}");
        let agent = user_agent();
        let mut headers = vec![("user-agent", agent.as_str()), ("accept", "text/event-stream")];
        headers.extend(extra_headers(&model, &req));
        let call = Call {
            url,
            auth: Some(("authorization", &value)),
            headers,
            body: &body,
            unwrap: response,
            fallback_url,
            longest_wait: req.longest_wait,
        };
        reword_unauthorized(stream_gemini(&self.client, &call, req.model.clone(), cancel), PROVIDER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_endpoint_keeps_the_sandbox_fallback() {
        let want = (format!("{DAILY}{PATH}"), Some(format!("{SANDBOX}{PATH}")));
        assert_eq!(endpoints(""), want);
        assert_eq!(endpoints(DAILY), want);
        assert_eq!(endpoints(&format!(" {DAILY}/ ")), want);
    }

    #[test]
    fn another_base_url_is_the_only_endpoint() {
        assert_eq!(
            endpoints("http://127.0.0.1:9/"),
            (
                "http://127.0.0.1:9/v1internal:streamGenerateContent?alt=sse".to_owned(),
                None
            )
        );
        assert_eq!(
            endpoints(SANDBOX).1,
            None,
            "a sandbox base is a deliberate single endpoint"
        );
    }
}
