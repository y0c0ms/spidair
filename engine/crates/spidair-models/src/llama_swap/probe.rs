//! HTTP probes of llama-swap roots over reqwest. Every request carries its own total timeout, which bounds DNS,
//! connect, headers and body. `GET /v1/models` is required, `GET /running` optional. Probes run concurrently.

use std::time::Duration;

use futures::future::{join, join_all};
use reqwest::{Client, header::ACCEPT};
use serde_json::Value;

use super::normalize_root;

/// How long one probe may take (Node: 1.5 s).
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long the connection test may take (Node: 5 s).
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

const FETCH_FAILED: &str = "fetch failed";
const TIMED_OUT: &str = "The operation was aborted due to timeout";

/// A root that answered `/v1/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Server root (without `/v1`).
    pub root: String,
    /// Model ids it lists.
    pub models: Vec<String>,
    /// Model names of `/running`; empty when that endpoint is missing or fails.
    pub running: Vec<String>,
}

/// A client that ignores proxy variables, as Node's fetch does for these local servers.
fn client() -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .build()
        .map_err(|_| FETCH_FAILED.to_owned())
}

/// The error text of a failed request, as Node's fetch reports it: a timeout, or a failed fetch.
fn error_text(e: &reqwest::Error) -> String {
    if e.is_timeout() { TIMED_OUT } else { FETCH_FAILED }.to_owned()
}

/// One GET that must answer 2xx with JSON. Non-2xx: `HTTP <status>`.
async fn get_json(client: &Client, url: &str, timeout: Duration) -> Result<Value, String> {
    let reply = client
        .get(url)
        .header(ACCEPT, "application/json")
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| error_text(&e))?;
    let status = reply.status();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    let body = reply.text().await.map_err(|e| error_text(&e))?;
    serde_json::from_str(&body).map_err(|e| e.to_string())
}

/// The model ids of `GET /v1/models` (`{ "data": [{ "id": ... }] }`).
fn model_ids(body: &Value) -> Result<Vec<String>, String> {
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "not an OpenAI model list".to_owned())?;
    Ok(data
        .iter()
        .filter_map(|m| m.get("id")?.as_str().map(str::to_owned))
        .collect())
}

/// The model names of `GET /running` (an array of `{ "model": ... }`), best effort.
fn running_ids(body: &Value) -> Vec<String> {
    body.as_array().map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter_map(|m| m.get("model")?.as_str().map(str::to_owned))
            .collect()
    })
}

/// Probes one root: `/v1/models` must answer; `/running` is optional. `None` when the root does not answer.
async fn probe(client: &Client, root: &str, timeout: Duration) -> Option<Found> {
    let models_url = format!("{root}/v1/models");
    let running_url = format!("{root}/running");
    let (models, running) = join(
        get_json(client, &models_url, timeout),
        get_json(client, &running_url, timeout),
    )
    .await;
    let models = model_ids(&models.ok()?).ok()?;
    Some(Found {
        root: root.to_owned(),
        models,
        running: running.map_or_else(|_| Vec::new(), |body| running_ids(&body)),
    })
}

/// Probes every distinct root (after [`normalize_root`]) concurrently, each with `timeout`. Returns the ones that
/// answered, in input order. Roots that do not parse are skipped.
pub async fn detect(roots: &[String], timeout: Duration) -> Vec<Found> {
    let Ok(client) = client() else {
        return Vec::new();
    };
    let mut distinct: Vec<String> = Vec::new();
    for root in roots.iter().filter_map(|r| normalize_root(r)) {
        if !distinct.contains(&root) {
            distinct.push(root);
        }
    }
    join_all(distinct.iter().map(|root| probe(&client, root, timeout)))
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// The connection test: `GET /v1/models` within `timeout`. Returns the model ids, or the error text.
pub async fn connection_test(root: &str, timeout: Duration) -> Result<Vec<String>, String> {
    let client = client()?;
    let body = get_json(&client, &format!("{root}/v1/models"), timeout).await?;
    model_ids(&body)
}
