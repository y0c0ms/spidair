//! The `nativeExtensions` key of `settings.json`: which extensions are off, the load order, and each one's settings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The key in `settings.json` that holds this config.
const SETTINGS_KEY: &str = "nativeExtensions";

/// The `nativeExtensions` config. Missing fields default to empty; an unknown field is ignored.
///
/// Enabled means: not in `disabled`, and, for a built-in, its manifest says `default_on`. A user extension is enabled
/// unless it is in `disabled`: installing it is the opt-in.
/// Load order is `order` first (in the given order), then the built-ins in their default order, then user
/// extensions in directory-name order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtConfig {
    /// Ids switched off, whatever their manifest says.
    pub disabled: Vec<String>,
    /// Ids that set the load order. They do not enable anything.
    pub order: Vec<String>,
    /// Per-extension settings, checked against each extension's schema.
    pub settings: BTreeMap<String, Map<String, Value>>,
}

impl ExtConfig {
    /// Reads `nativeExtensions` from the root of `settings.json`. A missing or null key gives the empty config.
    pub fn from_settings_value(root: &Value) -> Result<Self, serde_json::Error> {
        match root.get(SETTINGS_KEY) {
            None | Some(Value::Null) => Ok(Self::default()),
            Some(value) => serde_json::from_value(value.clone()),
        }
    }

    /// Writes this config into the `nativeExtensions` key of `root` and returns the root. Other keys are kept; a root
    /// that is not an object is replaced by one.
    pub fn into_settings_value(&self, root: Value) -> Value {
        let mut map = match root {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        map.insert(SETTINGS_KEY.to_string(), serde_json::to_value(self).unwrap_or_default());
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_missing_key_is_the_empty_config() {
        let cfg = ExtConfig::from_settings_value(&json!({ "theme": "dark" })).expect("default");
        assert_eq!(cfg, ExtConfig::default());
        let null = ExtConfig::from_settings_value(&json!({ "nativeExtensions": null })).expect("null");
        assert_eq!(null, ExtConfig::default());
    }

    #[test]
    fn pis_own_extensions_array_is_not_ours_and_is_ignored() {
        // Pi's `extensions` setting is an array of strings such as "-builtin:mcp"; it is not read here.
        let root = json!({ "extensions": ["-builtin:mcp"], "theme": "dark" });
        assert_eq!(
            ExtConfig::from_settings_value(&root).expect("ignored"),
            ExtConfig::default()
        );
        let written = ExtConfig::default().into_settings_value(root);
        assert_eq!(
            written["extensions"],
            json!(["-builtin:mcp"]),
            "the other key is kept as it was"
        );
        assert!(written["nativeExtensions"].is_object());
    }

    #[test]
    fn reads_camel_case_keys_and_ignores_unknown_ones() {
        let root = json!({
            "nativeExtensions": {
                "disabled": ["loop-guard"],
                "order": ["herdr", "mine"],
                "settings": { "thinking-guard": { "maxInterventions": 3 } },
                "futureKey": true
            }
        });
        let cfg = ExtConfig::from_settings_value(&root).expect("parses");
        assert_eq!(cfg.disabled, ["loop-guard"]);
        assert_eq!(cfg.order, ["herdr", "mine"]);
        assert_eq!(cfg.settings["thinking-guard"]["maxInterventions"], 3);
    }

    #[test]
    fn a_wrong_shape_is_an_error() {
        assert!(ExtConfig::from_settings_value(&json!({ "nativeExtensions": { "disabled": "away" } })).is_err());
    }

    #[test]
    fn writing_keeps_the_other_keys_and_round_trips() {
        let cfg = ExtConfig {
            disabled: vec!["away".into()],
            order: vec![],
            settings: BTreeMap::new(),
        };
        let root = cfg.into_settings_value(json!({ "theme": "dark" }));
        assert_eq!(root["theme"], "dark");
        assert_eq!(ExtConfig::from_settings_value(&root).expect("back"), cfg);
    }

    #[test]
    fn a_non_object_root_is_replaced() {
        let root = ExtConfig::default().into_settings_value(Value::Null);
        assert!(root["nativeExtensions"]["disabled"].is_array());
    }
}
