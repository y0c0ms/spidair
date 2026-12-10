//! llama-swap's runtime endpoints, ported from Node `extensions/node-guard/llamaswap.ts`: `GET /running` (what the
//! server holds now) and `GET /unload` (stop every model it runs). Both are plain HTTP on the server root.
//!
//! A malformed `/running` payload is a protocol error, never an empty list: a missing or non-array `running` field, or
//! an entry without a string `model` and `state`, fails the call, so a broken server cannot look idle.

use std::time::Duration;

use reqwest::Client;
use serde_json::Value;

/// How long one call may take (Node `DEFAULT_TIMEOUT_MS`).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(3000);

/// What llama-swap reports about a model, from `/running`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningModel {
    /// The llama-swap model id.
    pub model: String,
    /// `ready`, `starting`, `stopping` (llama-swap's own words), or whatever a newer server reports.
    pub state: String,
    /// Seconds the model stays loaded while idle, when the server reports one.
    pub ttl: Option<u64>,
    /// The command llama-swap started for the model, when reported.
    pub cmd: Option<String>,
}

/// The states the UI distinguishes (llama-swap's `ready`, `starting`, `stopping`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Loaded and serving.
    Ready,
    /// Loading: a request waits for it.
    Starting,
    /// Leaving: a request waits or reloads it.
    Stopping,
    /// Another state, shown as it came.
    Other,
}

impl State {
    /// The state named by `state`, case as llama-swap spells it.
    #[must_use]
    pub fn parse(state: &str) -> Self {
        match state {
            "ready" => Self::Ready,
            "starting" => Self::Starting,
            "stopping" => Self::Stopping,
            _ => Self::Other,
        }
    }

    /// What a local model that is not idle says (nothing for `ready` and unknown states), so the panel does not show
    /// a loading or leaving model as if it were idle.
    #[must_use]
    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::Starting => Some("starting"),
            Self::Stopping => Some("stopping"),
            Self::Ready | Self::Other => None,
        }
    }
}

impl RunningModel {
    /// The state as [`State`].
    #[must_use]
    pub fn kind(&self) -> State {
        State::parse(&self.state)
    }
}

/// The state of `model` in `running`, or `None` when it is not listed. A `stopping` entry still counts: it is leaving.
#[must_use]
pub fn state_of(running: &[RunningModel], model: &str) -> Option<State> {
    running.iter().find(|r| r.model == model).map(RunningModel::kind)
}

/// The models of a `GET /running` body: `{ "running": [{ "model", "state", "ttl", "cmd" }] }`. A missing or malformed
/// list is an error, not an empty list (Node `parseRunning`).
pub fn parse_running(body: &Value) -> Result<Vec<RunningModel>, String> {
    let list = body
        .get("running")
        .and_then(Value::as_array)
        .ok_or_else(|| "llama-swap: /running has no running array".to_owned())?;
    list.iter()
        .map(|entry| {
            let model = entry.get("model").and_then(Value::as_str);
            let state = entry.get("state").and_then(Value::as_str);
            let (Some(model), Some(state)) = (model, state) else {
                return Err("llama-swap: /running entry without model or state".to_owned());
            };
            Ok(RunningModel {
                model: model.to_owned(),
                state: state.to_owned(),
                ttl: entry.get("ttl").and_then(Value::as_u64),
                cmd: entry.get("cmd").and_then(Value::as_str).map(str::to_owned),
            })
        })
        .collect()
}

/// A client that ignores proxy variables, as Node's fetch does for these local servers.
fn client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .build()
        .map_err(|_| "fetch failed".to_owned())
}

/// The error text of a failed call, as Node's fetch reports it; a non-2xx status is the path and the status.
fn error_text(path: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "llama-swap: the operation timed out".to_owned()
    } else {
        format!("llama-swap {path}: fetch failed")
    }
}

/// One GET; a non-2xx status is an error, as Node's `call` does.
async fn get(client: &Client, base_url: &str, path: &str, timeout: Duration) -> Result<String, String> {
    let url = format!("{}{path}", base_url.trim_end_matches('/'));
    let reply = client
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| error_text(path, &e))?;
    let status = reply.status();
    if !status.is_success() {
        return Err(format!("llama-swap {path}: HTTP {}", status.as_u16()));
    }
    reply.text().await.map_err(|e| error_text(path, &e))
}

/// The models `base_url` holds now. A malformed body is a protocol error (see [`parse_running`]).
pub async fn running(base_url: &str, timeout: Duration) -> Result<Vec<RunningModel>, String> {
    let body = get(&client()?, base_url, "/running", timeout).await?;
    let json: Value = serde_json::from_str(&body).map_err(|e| format!("llama-swap /running: {e}"))?;
    parse_running(&json)
}

/// Stops every model the server runs. llama-swap answers `OK`; the body is not checked, a non-2xx status is an error.
pub async fn unload(base_url: &str, timeout: Duration) -> Result<(), String> {
    get(&client()?, base_url, "/unload", timeout).await.map(|_| ())
}
