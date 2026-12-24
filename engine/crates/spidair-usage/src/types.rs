//! The usage data types. Serialized like Node's `/usage` cache and RPC output: camelCase keys, `status` "ok" or
//! "error", optional fields left out when unset.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// One quota window: how much of it is used and when it resets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    /// Shown as the row label, e.g. "5h window".
    pub label: String,
    /// Used share of the window, 0..=100.
    pub utilization_pct: u8,
    /// RFC 3339 reset time, as the provider sent it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Extra text, e.g. "3/50 rem" or "rate-limited".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Whether a provider's live fetch succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Windows and/or balance were read.
    Ok,
    /// The fetch failed; `error` says why.
    Error,
}

/// The usage of one connected provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsage {
    /// The provider id: "anthropic", "anthropic-api", "opencode-go" or "google-antigravity".
    pub id: String,
    /// The display name, e.g. "Anthropic API".
    pub label: String,
    /// Ok or Error.
    pub status: Status,
    /// The quota windows (empty when the provider has none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageWindow>,
    /// Money left or spent, e.g. "Extra usage: $1.20 / $10.00".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    /// A hint that is not an error, e.g. "connected (no window data returned)".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why the live fetch failed. Set on a cached result too, when a refresh failed after a good fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Epoch ms of the cached fetch this result is served from (Node's `cachedAt`); unset for live results.
    #[serde(rename = "cachedAt", skip_serializing_if = "Option::is_none")]
    pub cached_at_ms: Option<u64>,
}

impl ProviderUsage {
    /// A failed fetch with the reason.
    pub(crate) fn failed(id: ProviderId, error: impl Into<String>) -> Self {
        Self {
            id: id.as_str().to_owned(),
            label: id.label().to_owned(),
            status: Status::Error,
            windows: Vec::new(),
            balance: None,
            note: None,
            error: Some(error.into()),
            cached_at_ms: None,
        }
    }

    /// A successful fetch.
    pub(crate) fn ok(id: ProviderId, windows: Vec<UsageWindow>, balance: Option<String>, note: Option<String>) -> Self {
        Self {
            id: id.as_str().to_owned(),
            label: id.label().to_owned(),
            status: Status::Ok,
            windows,
            balance,
            note,
            error: None,
            cached_at_ms: None,
        }
    }
}

/// One entry of the usage cache file: when the live result was fetched, and that result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheEntry {
    /// Epoch ms of the live fetch.
    pub fetched_at: u64,
    /// The successful live result.
    pub result: ProviderUsage,
}

/// The usage cache: provider id to its last successful result.
pub type Cache = BTreeMap<String, CacheEntry>;

/// The connected providers. Unconnected ones never get a value of this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderId {
    /// Claude subscription (OAuth), quota windows.
    Anthropic,
    /// Anthropic API key: rate-limit windows, and the org balance with an admin key.
    AnthropicApi,
    /// `OpenCode Go` subscription.
    OpencodeGo,
    /// Google AI subscription (Antigravity), quota per model family.
    GoogleAntigravity,
}

impl ProviderId {
    /// Every provider, in the order the report lists them.
    pub const ALL: [Self; 4] = [
        Self::Anthropic,
        Self::AnthropicApi,
        Self::OpencodeGo,
        Self::GoogleAntigravity,
    ];

    /// The id used in `auth.json` and in results.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::AnthropicApi => "anthropic-api",
            Self::OpencodeGo => "opencode-go",
            Self::GoogleAntigravity => "google-antigravity",
        }
    }

    /// The display name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::AnthropicApi => "Anthropic API",
            Self::OpencodeGo => "OpenCode Go",
            Self::GoogleAntigravity => "Google Antigravity",
        }
    }

    /// The provider with this id, if any.
    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == id)
    }
}
