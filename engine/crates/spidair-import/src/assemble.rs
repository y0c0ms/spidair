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

/// Reads a text file (see [`decode_text`]). `Ok(None)` when it does not exist; an unreadable or undecodable file is an
/// error that names `label`.
pub fn read_text(path: &Path, label: &str) -> Result<Option<String>, ImportError> {
    match std::fs::read(path) {
        Ok(bytes) => decode_text(&bytes)
            .map(Some)
            .ok_or_else(|| ImportError::new(label, "not valid UTF-8 or UTF-16 text")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ImportError::new(label, format!("cannot be read ({})", e.kind()))),
    }
}

/// The text of a file's bytes: UTF-8, with a UTF-8 byte order mark dropped; or UTF-16 when it starts with a UTF-16 byte
/// order mark. Windows PowerShell 5.1 writes UTF-16LE with `Out-File` and `>`, so a file edited that way is common there.
/// `None` when the bytes are neither.
fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(bytes.to_vec()).ok()
}

/// UTF-16 code units of `bytes` (two bytes each, in the order `unit` reads) as a string; `None` for an odd length or an
/// unpaired surrogate.
fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    char::decode_utf16(pairs.iter().map(|&pair| unit(pair)))
        .collect::<Result<String, _>>()
        .ok()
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

#[cfg(test)]
mod tests {
    use super::decode_text;

    fn utf16le(text: &str) -> Vec<u8> {
        [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    }

    fn utf16be(text: &str) -> Vec<u8> {
        [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect()
    }

    #[test]
    fn utf16_with_its_byte_order_mark_decodes_in_either_order() {
        assert_eq!(decode_text(&utf16le("{\"a\":\"é\"}")).as_deref(), Some("{\"a\":\"é\"}"));
        assert_eq!(decode_text(&utf16be("{\"a\":\"é\"}")).as_deref(), Some("{\"a\":\"é\"}"));
    }

    #[test]
    fn utf8_with_or_without_its_byte_order_mark_decodes() {
        assert_eq!(decode_text(b"{}").as_deref(), Some("{}"));
        assert_eq!(decode_text(b"\xEF\xBB\xBF{}").as_deref(), Some("{}"));
    }

    #[test]
    fn bytes_that_are_neither_do_not_decode() {
        assert_eq!(decode_text(b"\xFF\xFE{"), None, "an odd number of UTF-16 bytes");
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x00, 0xD8]), None, "an unpaired surrogate");
        assert_eq!(
            decode_text(b"\xFF\xFEnot"),
            None,
            "the UTF-16 mark followed by UTF-8 is not UTF-16"
        );
        assert_eq!(decode_text(&[0xC3, 0x28]), None, "invalid UTF-8");
    }
}
