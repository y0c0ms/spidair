//! Turns a harness's raw credentials and provider definitions into [`ImportRow`]s (port of Node `sources.mjs`).
//! Shared by every reader that has providers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};
use spidair_types::Secret;
use yaml_rust2::Yaml;

use crate::{Endpoint, ImportError, ImportRow};

/// Fields Pi understands on a provider.
const PROVIDER_FIELDS: [&str; 7] = [
    "baseUrl",
    "api",
    "authHeader",
    "headers",
    "compat",
    "models",
    "modelOverrides",
];
/// Fields Pi understands on a model.
const MODEL_FIELDS: [&str; 13] = [
    "id",
    "name",
    "api",
    "baseUrl",
    "reasoning",
    "thinkingLevelMap",
    "input",
    "inputLimits",
    "cost",
    "contextWindow",
    "maxTokens",
    "headers",
    "compat",
];

/// A key value is a literal secret unless it is an env reference (`$NAME`) or a command (`!cmd`).
pub fn is_literal_secret(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && !s.starts_with(['$', '!']))
}

fn pick(obj: &Map<String, Value>, fields: &[&str]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|f| obj.get(*f).map(|v| ((*f).to_string(), v.clone())))
        .collect()
}

/// One source provider entry as a Pi definition (no apiKey) and the harness-only fields that did not carry over
/// (sorted). The apiKey and `auth` are handled by the caller, not reported.
pub fn to_definition(entry: &Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let mut dropped: BTreeSet<String> = entry
        .keys()
        .filter(|k| !PROVIDER_FIELDS.contains(&k.as_str()) && *k != "apiKey" && *k != "auth")
        .cloned()
        .collect();
    let mut definition = pick(entry, &PROVIDER_FIELDS);
    if let Some(models) = entry.get("models").and_then(Value::as_array) {
        let models = models
            .iter()
            .map(|m| {
                let empty = Map::new();
                let model = m.as_object().unwrap_or(&empty);
                dropped.extend(
                    model
                        .keys()
                        .filter(|k| !MODEL_FIELDS.contains(&k.as_str()))
                        .map(|k| format!("models.{k}")),
                );
                Value::Object(pick(model, &MODEL_FIELDS))
            })
            .collect();
        definition.insert("models".into(), Value::Array(models));
    }
    (definition, dropped.into_iter().collect())
}

/// One row per provider id (sorted): `key` is a live key to copy; `oauth` means a sign-in must be redone here;
/// `endpoint` is a custom endpoint to recreate (absent for built-in overrides, which have no baseUrl).
pub fn assemble(
    keys: &BTreeMap<String, Secret>,
    oauth: &BTreeSet<String>,
    definitions: &Map<String, Value>,
) -> Vec<ImportRow> {
    let ids: BTreeSet<&String> = keys.keys().chain(oauth).chain(definitions.keys()).collect();
    ids.into_iter()
        .map(|id| {
            let entry = definitions.get(id).and_then(Value::as_object);
            let base_url = entry
                .and_then(|e| e.get("baseUrl"))
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty());
            let configured = entry.and_then(|e| e.get("apiKey"));
            // A literal key goes to the key store. A reference stays in the endpoint, which is what resolves it.
            let literal = configured
                .filter(|k| is_literal_secret(k))
                .and_then(Value::as_str)
                .map(|k| Secret(k.to_string()));
            let reference = configured.filter(|k| k.is_string() && !is_literal_secret(k));
            let (endpoint, dropped) = match (entry, base_url) {
                (Some(entry), Some(url)) => {
                    let (mut definition, dropped) = to_definition(entry);
                    if let Some(r) = reference {
                        definition.insert("apiKey".into(), r.clone());
                    }
                    (
                        Some(Endpoint {
                            base_url: url.to_string(),
                            definition: Value::Object(definition),
                        }),
                        dropped,
                    )
                }
                _ => (None, Vec::new()),
            };
            ImportRow {
                id: id.clone(),
                key: keys.get(id).cloned().or(literal),
                oauth: oauth.contains(id),
                endpoint,
                dropped,
            }
        })
        .collect()
}

/// The `providers` object of a parsed models file (empty when absent or not an object).
pub fn provider_map(doc: &Value) -> Map<String, Value> {
    doc.get("providers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Reads a text file, dropping a UTF-8 BOM. `Ok(None)` when it does not exist; an unreadable file is an error that
/// names `label`.
pub fn read_text(path: &Path, label: &str) -> Result<Option<String>, ImportError> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
            String::from_utf8(bytes.to_vec())
                .map(Some)
                .map_err(|_| ImportError::new(label, "not valid UTF-8"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ImportError::new(label, format!("cannot be read ({})", e.kind()))),
    }
}

/// Parses JSON text; the error names `label` and never quotes the text.
pub fn parse_json(text: &str, label: &str) -> Result<Value, ImportError> {
    serde_json::from_str(text).map_err(|_| ImportError::new(label, "not valid JSON"))
}

/// A YAML value as JSON (map keys that are not strings are written out; aliases and bad values become null).
pub fn yaml_to_json(y: &Yaml) -> Value {
    match y {
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::Real(r) => r
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Array(a) => Value::Array(a.iter().map(yaml_to_json).collect()),
        Yaml::Hash(h) => Value::Object(
            h.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Yaml::String(s) => s.clone(),
                        other => yaml_to_json(other).to_string(),
                    };
                    (key, yaml_to_json(v))
                })
                .collect(),
        ),
        _ => Value::Null,
    }
}
