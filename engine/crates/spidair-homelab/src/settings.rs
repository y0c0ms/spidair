//! The `homelab` block of `settings.json`: `enabled` (off unless true), `url` (the Prometheus base URL), `refreshSecs`,
//! `gpu_boxes` (GPU exporter instance -> box name) and `grafana_url` (what `o` opens). A missing or malformed block gives
//! the defaults, so other users never see the tab or a request. The defaults name no host: with `enabled` but no `url`
//! the tab says it is not configured.

use std::collections::BTreeMap;
use std::time::Duration;

/// How often the snapshot is refreshed, unless `refreshSecs` says otherwise.
pub const DEFAULT_REFRESH_SECS: u64 = 30;

/// The shortest refresh accepted: a smaller value is raised to this.
const MIN_REFRESH_SECS: u64 = 5;

/// What the Homelab tab reads from settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomelabSettings {
    /// Whether the tab exists and fetches anything at all.
    pub enabled: bool,
    /// The Prometheus base URL, without a trailing slash; empty when not configured.
    pub url: String,
    /// The pause between two refreshes.
    pub refresh: Duration,
    /// The GPU exporter `instance` (`ip:port`) -> the box it is in. An instance not listed shows as is.
    pub gpu_boxes: BTreeMap<String, String>,
    /// The Grafana the tab's `o` opens, without a trailing slash; empty when not configured.
    pub grafana_url: String,
}

impl HomelabSettings {
    /// Whether a Prometheus URL is set: the tab fetches only then.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        !self.url.is_empty()
    }

    /// The `homelab` block (`serde_json::Value::Null` when absent). Wrong types fall back to the defaults field by field.
    pub fn from_json(block: &serde_json::Value) -> Self {
        let enabled = block
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let url = trimmed_url(block, "url").unwrap_or_default();
        let grafana_url = trimmed_url(block, "grafana_url").unwrap_or_default();
        let secs = block
            .get("refreshSecs")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(DEFAULT_REFRESH_SECS)
            .max(MIN_REFRESH_SECS);
        let gpu_boxes = block
            .get("gpu_boxes")
            .and_then(serde_json::Value::as_object)
            .map_or_else(BTreeMap::new, |boxes| {
                boxes
                    .iter()
                    .filter_map(|(instance, name)| Some((instance.clone(), name.as_str()?.to_owned())))
                    .collect()
            });
        Self {
            enabled,
            url,
            refresh: Duration::from_secs(secs),
            gpu_boxes,
            grafana_url,
        }
    }
}

/// The string at `key`, trimmed of spaces and trailing slashes, when it is a non-empty string.
fn trimmed_url(block: &serde_json::Value, key: &str) -> Option<String> {
    block
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(|url| url.trim().trim_end_matches('/'))
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
}

impl Default for HomelabSettings {
    fn default() -> Self {
        Self::from_json(&serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn absent_block_is_off_and_names_no_host() {
        let settings = HomelabSettings::from_json(&serde_json::Value::Null);
        assert!(!settings.enabled);
        assert_eq!(settings.url, "");
        assert!(!settings.is_configured());
        assert_eq!(settings.refresh, Duration::from_secs(30));
        assert_eq!(settings.grafana_url, "");
        assert!(settings.gpu_boxes.is_empty());
        assert_eq!(settings, HomelabSettings::default());
    }

    #[test]
    fn a_url_makes_the_tab_configured() {
        let settings = HomelabSettings::from_json(&json!({"enabled": true, "url": "http://prom.lan:9090"}));
        assert!(settings.is_configured());
    }

    #[test]
    fn fields_are_read_and_the_urls_lose_their_trailing_slash() {
        let settings = HomelabSettings::from_json(&json!({
            "enabled": true,
            "url": " http://prom.lan:9090/ ",
            "refreshSecs": 60,
            "grafana_url": "http://graf.lan/"
        }));
        assert!(settings.enabled);
        assert_eq!(settings.url, "http://prom.lan:9090");
        assert_eq!(settings.grafana_url, "http://graf.lan");
        assert_eq!(settings.refresh, Duration::from_secs(60));
    }

    #[test]
    fn gpu_boxes_replace_the_default_map_and_skip_non_string_names() {
        let settings = HomelabSettings::from_json(&json!({
            "gpu_boxes": {"198.51.100.6:9879": "node00laptop", "198.51.100.2:9835": 4}
        }));
        assert_eq!(settings.gpu_boxes.len(), 1);
        assert_eq!(
            settings.gpu_boxes.get("198.51.100.6:9879").map(String::as_str),
            Some("node00laptop")
        );
    }

    #[test]
    fn wrong_types_and_short_refreshes_fall_back() {
        let settings = HomelabSettings::from_json(&json!({"enabled": "yes", "url": 7, "refreshSecs": 1}));
        assert!(!settings.enabled, "a string is not a switch");
        assert_eq!(settings.url, "");
        assert_eq!(settings.refresh, Duration::from_secs(MIN_REFRESH_SECS));
    }
}
