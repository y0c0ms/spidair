//! The settings this crate reads: the `autoVerify` and `effortLadder` blocks of `settings.json`. Pure: the caller parses
//! the file and passes the root object. Unknown keys and values of the wrong type count as unset.

use serde_json::Value;

/// The values the verify and the ladder read from settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerifySettings {
    /// `autoVerify.enabled`: saved on/off; `None` follows the default.
    pub auto_verify: Option<bool>,
    /// `autoVerify.command`: the verify command; blank or unset means none.
    pub command: Option<String>,
    /// `effortLadder.enabled`: saved on/off; `None` follows the default.
    pub ladder: Option<bool>,
    /// `effortLadder.headlessDefault`: a run with no UI has the ladder on unless the saved value says otherwise.
    pub ladder_headless_default: bool,
}

impl VerifySettings {
    /// Reads the two blocks from the root of `settings.json`.
    #[must_use]
    pub fn from_root(root: &Value) -> Self {
        let auto = root.get("autoVerify");
        let ladder = root.get("effortLadder");
        Self {
            auto_verify: auto.and_then(|v| v.get("enabled")).and_then(Value::as_bool),
            command: auto
                .and_then(|v| v.get("command"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            ladder: ladder.and_then(|v| v.get("enabled")).and_then(Value::as_bool),
            ladder_headless_default: ladder.and_then(|v| v.get("headlessDefault")).and_then(Value::as_bool)
                == Some(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_the_node_keys_and_ignores_wrong_types() {
        let s = VerifySettings::from_root(&json!({
            "autoVerify": {"enabled": true, "command": "pytest -q"},
            "effortLadder": {"enabled": false, "headlessDefault": true}
        }));
        assert_eq!(s.auto_verify, Some(true));
        assert_eq!(s.command.as_deref(), Some("pytest -q"));
        assert_eq!(s.ladder, Some(false));
        assert!(s.ladder_headless_default);

        let odd = VerifySettings::from_root(
            &json!({"autoVerify": {"enabled": "yes", "command": 3}, "effortLadder": {"headlessDefault": "true"}}),
        );
        assert_eq!(odd, VerifySettings::default());
        assert_eq!(VerifySettings::from_root(&json!({})), VerifySettings::default());
    }
}
