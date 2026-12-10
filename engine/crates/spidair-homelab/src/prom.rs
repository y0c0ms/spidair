//! The Prometheus HTTP API, read-only: instant queries and the alert list, each with a 3 s timeout.
//!
//! Two failure kinds: [`PromError::Unreachable`] (no answer: the tunnel is down, the connection refused or timed out)
//! and [`PromError::Rejected`] (an answer that is not a success: a bad query, a non-JSON body).

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// How long one request may take, connect and answer together.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// A series' labels, sorted by name.
pub type Labels = BTreeMap<String, String>;

/// Why a Prometheus request gave no data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromError {
    /// No answer in time, or no connection: the homelab cannot be seen from here right now.
    #[error("Prometheus unreachable ({0})")]
    Unreachable(String),
    /// An answer that says the query failed, or is not what the API promises.
    #[error("Prometheus refused the query ({0})")]
    Rejected(String),
    /// The `homelab` settings enable the tab but name no Prometheus URL: nothing is fetched.
    #[error("no Prometheus URL is configured")]
    NotConfigured,
}

/// One series of an instant query: its labels and its value now.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The series' labels.
    pub labels: Labels,
    /// The value at the query time (`NaN` and infinities pass through).
    pub value: f64,
}

impl Sample {
    /// The label `name`, or `""` when the series does not have it.
    pub fn label(&self, name: &str) -> &str {
        self.labels.get(name).map_or("", String::as_str)
    }
}

/// One alert from `/api/v1/alerts`: its labels, its state (`firing` or `pending`) and when it became active.
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    /// The alert's labels (`alertname`, `severity`, the rule's own labels).
    pub labels: Labels,
    /// `firing` or `pending`.
    pub state: String,
    /// When the alert went active (`None` when the answer leaves it out).
    pub active_at: Option<SystemTime>,
}

/// A read-only client for one Prometheus base URL.
#[derive(Debug, Clone)]
pub struct PromClient {
    http: reqwest::Client,
    base: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    status: String,
    data: Option<T>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct VectorData {
    result: Vec<VectorItem>,
}

#[derive(Deserialize)]
struct VectorItem {
    metric: Labels,
    value: (f64, String),
}

#[derive(Deserialize)]
struct AlertsData {
    alerts: Vec<AlertItem>,
}

#[derive(Deserialize)]
struct AlertItem {
    labels: Labels,
    state: String,
    #[serde(rename = "activeAt")]
    active_at: Option<String>,
}

impl PromClient {
    /// A client for `base_url` (`http://host:port`). Building it does not connect.
    pub fn new(base_url: &str) -> Result<Self, PromError> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(TIMEOUT)
            .build()
            .map_err(|error| PromError::Unreachable(error.to_string()))?;
        Ok(Self {
            http,
            base: base_url.trim_end_matches('/').to_owned(),
        })
    }

    /// The series of the instant query `expr` now. A value that does not parse as a number is a [`PromError::Rejected`].
    pub async fn instant(&self, expr: &str) -> Result<Vec<Sample>, PromError> {
        let data: VectorData = self.get("/api/v1/query", &[("query", expr)]).await?;
        data.result
            .into_iter()
            .map(|item| {
                let value = item
                    .value
                    .1
                    .parse::<f64>()
                    .map_err(|_| PromError::Rejected(format!("value `{}` is not a number", item.value.1)))?;
                Ok(Sample {
                    labels: item.metric,
                    value,
                })
            })
            .collect()
    }

    /// Every alert the Prometheus knows (firing and pending), from `/api/v1/alerts`.
    pub async fn alerts(&self) -> Result<Vec<Alert>, PromError> {
        let data: AlertsData = self.get("/api/v1/alerts", &[]).await?;
        data.alerts
            .into_iter()
            .map(|item| {
                let active_at = item.active_at.as_deref().map(parse_time).transpose()?;
                Ok(Alert {
                    labels: item.labels,
                    state: item.state,
                    active_at,
                })
            })
            .collect()
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str, query: &[(&str, &str)]) -> Result<T, PromError> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .query(query)
            .send()
            .await
            .map_err(|error| PromError::Unreachable(error.to_string()))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|error| PromError::Unreachable(error.to_string()))?;
        let envelope: Envelope<T> = serde_json::from_str(&body)
            .map_err(|error| PromError::Rejected(format!("HTTP {status}, not the API's JSON: {error}")))?;
        match (envelope.status.as_str(), envelope.data) {
            ("success", Some(data)) => Ok(data),
            _ => Err(PromError::Rejected(
                envelope.error.unwrap_or_else(|| format!("HTTP {status}")),
            )),
        }
    }
}

fn parse_time(text: &str) -> Result<SystemTime, PromError> {
    OffsetDateTime::parse(text, &Rfc3339)
        .map(SystemTime::from)
        .map_err(|error| PromError::Rejected(format!("activeAt `{text}`: {error}")))
}
