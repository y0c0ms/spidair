//! Secret-guard settings: the Node `secret-guard` namespace of the config JSON. Invalid values fall back per key.
#![expect(clippy::unnecessary_wraps, reason = "serde deserialize_with needs a Result")]
#![expect(
    missing_docs,
    reason = "the fields are the Node keys, named in the GuardSettings doc"
)]
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// `block` (default), `redact` or `off`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Block,
    Redact,
    Off,
}

/// Guard settings: keys `mode`, `files`, `bareFiles`, `extraNames`, `allow`. `Default` is the Node DEFAULTS.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GuardSettings {
    #[serde(deserialize_with = "or_default")]
    pub mode: Mode,
    #[serde(deserialize_with = "files")]
    pub files: Vec<String>,
    #[serde(deserialize_with = "strings_only")]
    pub bare_files: Vec<String>,
    #[serde(deserialize_with = "strings_only")]
    pub extra_names: Vec<String>,
    #[serde(deserialize_with = "strings_only")]
    pub allow: Vec<String>,
}

#[rustfmt::skip]
impl Default for GuardSettings {
    fn default() -> Self {
        Self { mode: Mode::Block, files: ["~/.omp/agent/.env", "~/.npmrc", ".env", "~/.config/spidair/agent/auth.json"].map(str::to_owned).into(), bare_files: vec![], extra_names: vec![], allow: vec![] }
    }
}

impl GuardSettings {
    /// The `secret-guard` object of a config file; a missing or invalid file, or a non-object, gives the defaults.
    #[rustfmt::skip]
    pub fn from_file(path: &Path) -> Self {
        let Ok(all) = std::fs::read(path).map_err(drop).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(drop)) else { return Self::default() };
        match all.get("secret-guard") { Some(ns @ Value::Object(_)) => serde_json::from_value(ns.clone()).unwrap_or_default(), _ => Self::default() }
    }
}

/// A value that does not parse as `T` takes `T::default()` (an unknown `mode` is `block`, a non-array list is empty).
fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(Value::deserialize(d)
        .ok()
        .and_then(|v| T::deserialize(v).ok())
        .unwrap_or_default())
}

/// A list of strings: a non-array takes empty, non-string entries are dropped.
fn strings_only<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let items: Vec<Value> = or_default(d)?;
    Ok(strings(&items))
}

/// A `files` value that is not an array takes the default list.
fn files<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let items: Option<Vec<Value>> = or_default(d)?;
    Ok(items.as_deref().map_or_else(|| GuardSettings::default().files, strings))
}

fn strings(items: &[Value]) -> Vec<String> {
    items.iter().filter_map(Value::as_str).map(str::to_owned).collect()
}
