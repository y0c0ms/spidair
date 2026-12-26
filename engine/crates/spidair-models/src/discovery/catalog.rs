//! The catalog's discovery providers (`config/model-profiles.json`; Node's `discoveryProviders`).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

/// Which listed models are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only the gateway's combos (ids without `/`), plus the `keep` list.
    Combos,
    /// Every listed model.
    All,
}

/// A catalog provider that lists its models from its endpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveryProvider {
    /// Provider name (the catalog key, the cache file's suffix).
    pub name: String,
    /// Endpoint base URL; `/models` is appended.
    pub base_url: String,
    /// Which listed models are kept.
    pub scope: Scope,
    /// Model ids kept under [`Scope::Combos`] although they contain `/`.
    pub keep: Vec<String>,
    /// Fields applied on top of a listed model, by its id (shallow, as Node's spread).
    pub overrides: BTreeMap<String, Map<String, Value>>,
}

/// The discovery providers of the catalog file at `catalog`. A missing or unparsable file gives none.
#[must_use]
pub fn catalog_providers(catalog: &Path) -> Vec<DiscoveryProvider> {
    std::fs::read_to_string(catalog)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok())
        .map_or_else(Vec::new, |root| parse_catalog(&root))
}

/// The discovery providers of a parsed catalog: the entries with `"discovery": true` and a `baseUrl`.
#[must_use]
pub fn parse_catalog(root: &Value) -> Vec<DiscoveryProvider> {
    root.get("providers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, entry)| provider(name, entry))
        .collect()
}

fn provider(name: &str, entry: &Value) -> Option<DiscoveryProvider> {
    if entry.get("discovery") != Some(&Value::Bool(true)) {
        return None;
    }
    let base_url = entry.get("baseUrl")?.as_str()?;
    let scope = match entry.get("discoveryScope").and_then(Value::as_str) {
        Some("combos") => Scope::Combos,
        _ => Scope::All,
    };
    let keep = entry
        .get("discoveryKeep")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let overrides = entry
        .get("discoveryOverrides")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, over)| Some((id.clone(), over.as_object()?.clone())))
        .collect();
    Some(DiscoveryProvider {
        name: name.to_owned(),
        base_url: base_url.to_owned(),
        scope,
        keep,
        overrides,
    })
}
