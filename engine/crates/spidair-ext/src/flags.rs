//! Flag resolution for extensions (`getFlag`).
//!
//! `getFlag(name)` returns the CLI value when the flag was passed, otherwise the registered default, otherwise
//! nothing. A boolean flag passed without a value reads `true`.

/// A resolved extension flag value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagValue {
    /// A boolean flag value.
    Bool(bool),
    /// A text flag value.
    Text(String),
}

/// Parse a boolean flag's raw CLI text with the same rule the host uses: trimmed, case-insensitive, and one of
/// `1`/`true`/`yes`/`on` or `0`/`false`/`no`/`off`.
fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Turn the CLI form of a flag into a value.
///
/// With no raw value, a boolean flag reads `true` and a text flag has no value. With a raw value, a boolean is
/// parsed by the host rule and returns `None` when the text is not a recognised boolean (the host rejects that
/// at load time). A text flag returns the raw text unchanged.
#[must_use]
pub fn cli_value(is_bool: bool, raw: Option<&str>) -> Option<FlagValue> {
    match (is_bool, raw) {
        (true, None) => Some(FlagValue::Bool(true)),
        (false, None) => None,
        (true, Some(text)) => parse_bool(text).map(FlagValue::Bool),
        (false, Some(text)) => Some(FlagValue::Text(text.to_string())),
    }
}

/// Resolve a flag: the CLI value wins, then the registered default, then nothing.
#[must_use]
pub fn resolve(cli: Option<FlagValue>, default: Option<FlagValue>) -> Option<FlagValue> {
    cli.or(default)
}
