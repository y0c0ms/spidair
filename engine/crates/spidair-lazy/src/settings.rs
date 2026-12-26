//! Settings of the dormant tools (Node `extensions/lazy-tools/settings.ts`): on by default, one toggle per bundle.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::registry::Bundle;

/// The `lazyTools` settings. An absent field takes its default; a bundle without an entry is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Dormant tools on. Off: every tool is declared as before and no registry is built.
    pub enabled: bool,
    /// Per-bundle toggles by bundle id (`false` keeps that bundle's tools declared as before).
    pub bundles: BTreeMap<String, bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            bundles: BTreeMap::new(),
        }
    }
}

impl Settings {
    /// True when the bundle `id` is on.
    pub fn bundle_on(&self, id: &str) -> bool {
        self.bundles.get(id).copied().unwrap_or(true)
    }

    /// The bundles that stay dormant under these settings: none when the feature is off, else the ones that are on.
    pub fn dormant_bundles(&self, bundles: Vec<Bundle>) -> Vec<Bundle> {
        if !self.enabled {
            return Vec::new();
        }
        bundles
            .into_iter()
            .filter(|bundle| self.bundle_on(bundle.id()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_by_default_and_a_bundle_toggle_turns_one_bundle_off() {
        let settings = Settings::default();
        assert!(settings.enabled && settings.bundle_on("web"));
        let json = serde_json::json!({ "enabled": true, "bundles": { "web": false } });
        let settings: Settings = serde_json::from_value(json).unwrap_or_default();
        assert!(!settings.bundle_on("web"));
        assert!(settings.bundle_on("subagent"));
        let empty: Settings = serde_json::from_value(serde_json::json!({})).unwrap_or_default();
        assert_eq!(empty, Settings::default());
    }

    #[test]
    fn off_keeps_no_bundle_dormant() {
        let off = Settings {
            enabled: false,
            ..Settings::default()
        };
        assert!(
            off.dormant_bundles(vec![Bundle::new("web", &[], Vec::new())])
                .is_empty()
        );
        let web_off = Settings {
            bundles: BTreeMap::from([("web".to_owned(), false)]),
            ..Settings::default()
        };
        let kept = web_off.dormant_bundles(vec![
            Bundle::new("web", &[], Vec::new()),
            Bundle::new("mcp", &[], Vec::new()),
        ]);
        assert_eq!(kept.iter().map(Bundle::id).collect::<Vec<_>>(), ["mcp"]);
    }
}
