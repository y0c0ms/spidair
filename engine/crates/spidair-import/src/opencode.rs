//! `OpenCode`: `auth.json` in its data dir (`{"<provider>": {"type": "api", "key"} | {"type": "oauth", ...} |
//! {"type": "wellknown", ...}}`) plus the `provider` map of `opencode.json` / `opencode.jsonc` in its config dir.
//!
//! * `api` -> a key to copy; `oauth` -> "sign in again" (the token is never read out); `wellknown` (a token for an
//!   organisation's well-known endpoint) -> skipped, it has no equivalent here.
//! * A config provider with `options.baseURL` (or the top-level `api`) -> a custom endpoint in the Pi `models.json`
//!   shape. `options.apiKey`: `{env:NAME}` -> the reference `$NAME` (stays in the definition); a literal -> a key to
//!   copy; `{file:...}` (or any other template) -> reported as dropped, and the file is never read.
//!
//! Rows are built here rather than with [`crate::assemble::assemble`]: `OpenCode`'s shapes differ (models are a map with
//! `limit`, the key sits under `options`) so the Pi field filter would drop everything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Map, Value, json};
use spidair_types::Secret;

use crate::assemble::{parse_json, read_text};
use crate::{Endpoint, Found, Harness, HarnessId, ImportError, ImportRow, Paths};

pub(crate) fn read(paths: &Paths) -> Result<Found, ImportError> {
    let mut source: Vec<PathBuf> = Vec::new();
    let mut keys: BTreeMap<String, Secret> = BTreeMap::new();
    let mut oauth: BTreeSet<String> = BTreeSet::new();
    for dir in paths.opencode_data_dirs() {
        let file = paths.join(&dir, &["auth.json"]);
        if let Some(text) = read_text(&file, "OpenCode auth.json")? {
            source.push(file);
            read_auth(&parse_json(&text, "OpenCode auth.json")?, &mut keys, &mut oauth);
        }
    }
    let mut providers: Map<String, Value> = Map::new();
    for dir in paths.opencode_config_dirs() {
        // `.jsonc` first: first seen wins, and opencode loads it after `.json`.
        for name in ["opencode.jsonc", "opencode.json"] {
            let file = paths.join(&dir, &[name]);
            let label = format!("OpenCode {name}");
            if let Some(text) = read_text(&file, &label)? {
                source.push(file);
                let doc = parse_json(&strip_jsonc(&text), &label)?;
                merge_providers(&doc, &mut providers);
            }
        }
    }
    let on_path = paths.on_path("opencode");
    if source.is_empty() && on_path.is_none() {
        return Ok(Found::NotInstalled);
    }
    source.extend(on_path);
    Ok(Found::Installed(Harness {
        id: HarnessId::OpenCode,
        rows: rows(&keys, &oauth, &providers),
        offers: Vec::new(),
        source,
    }))
}

/// Adds the `provider` entries of `doc` that no earlier file defined.
fn merge_providers(doc: &Value, providers: &mut Map<String, Value>) {
    let map = doc.get("provider").and_then(Value::as_object).into_iter().flatten();
    for (id, entry) in map {
        providers.entry(id.clone()).or_insert_with(|| entry.clone());
    }
}

fn read_auth(auth: &Value, keys: &mut BTreeMap<String, Secret>, oauth: &mut BTreeSet<String>) {
    let Some(map) = auth.as_object() else { return };
    for (id, cred) in map {
        if keys.contains_key(id) || oauth.contains(id) {
            continue; // an earlier (higher priority) data dir already has it
        }
        match cred.get("type").and_then(Value::as_str) {
            Some("api") => {
                if let Some(key) = cred.get("key").and_then(Value::as_str).filter(|k| !k.trim().is_empty()) {
                    keys.insert(id.clone(), Secret(key.to_string()));
                }
            }
            Some("oauth") => {
                oauth.insert(id.clone());
            }
            _ => {} // "wellknown" and anything new: nothing to carry over
        }
    }
}

/// What `options.apiKey` is.
enum ApiKey {
    None,
    Literal(String),
    Env(String),
    /// `{file:...}` or another template: not carried over.
    Template,
}

fn classify_key(value: Option<&Value>) -> ApiKey {
    let Some(s) = value.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return ApiKey::None;
    };
    if let Some(name) = s.strip_prefix("{env:").and_then(|r| r.strip_suffix('}'))
        && !name.is_empty()
        && !name.contains(['{', '}'])
    {
        return ApiKey::Env(name.trim().to_string());
    }
    if s.contains("{env:") || s.contains("{file:") {
        return ApiKey::Template;
    }
    ApiKey::Literal(s.to_string())
}

const PROVIDER_MAPPED: [&str; 5] = ["id", "name", "npm", "options", "models"];
const OPTIONS_MAPPED: [&str; 3] = ["apiKey", "baseURL", "headers"];

fn rows(keys: &BTreeMap<String, Secret>, oauth: &BTreeSet<String>, providers: &Map<String, Value>) -> Vec<ImportRow> {
    let ids: BTreeSet<&String> = keys.keys().chain(oauth).chain(providers.keys()).collect();
    ids.into_iter()
        .filter_map(|id| {
            let entry = providers.get(id).and_then(Value::as_object);
            let (endpoint, literal, dropped) = entry.map_or((None, None, Vec::new()), provider);
            let row = ImportRow {
                id: id.clone(),
                key: keys.get(id).cloned().or(literal),
                oauth: oauth.contains(id),
                endpoint,
                dropped,
            };
            // A config entry that overrides a built-in provider and carries nothing over is not a row.
            (row.key.is_some() || row.oauth || row.endpoint.is_some() || !row.dropped.is_empty()).then_some(row)
        })
        .collect()
}

/// One config provider: its endpoint (when it has a base URL), a literal key, and what did not carry over.
fn provider(entry: &Map<String, Value>) -> (Option<Endpoint>, Option<Secret>, Vec<String>) {
    let empty = Map::new();
    let options = entry.get("options").and_then(Value::as_object).unwrap_or(&empty);
    let mut dropped: BTreeSet<String> = BTreeSet::new();
    let literal = match classify_key(options.get("apiKey")) {
        ApiKey::Literal(k) => Some(Secret(k)),
        ApiKey::Template => {
            dropped.insert("options.apiKey".into());
            None
        }
        ApiKey::Env(_) | ApiKey::None => None,
    };
    let base_url = options
        .get("baseURL")
        .or_else(|| entry.get("api"))
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty());
    let Some(base_url) = base_url else {
        // No endpoint to recreate; only the key (if any) is of use.
        return (None, literal, dropped.into_iter().collect());
    };

    dropped.extend(
        entry
            .keys()
            .filter(|k| !PROVIDER_MAPPED.contains(&k.as_str()) && *k != "api")
            .cloned(),
    );
    dropped.extend(
        options
            .keys()
            .filter(|k| !OPTIONS_MAPPED.contains(&k.as_str()))
            .map(|k| format!("options.{k}")),
    );
    let npm = entry.get("npm").and_then(Value::as_str).unwrap_or("");
    let api = if npm == "@ai-sdk/anthropic" {
        "anthropic-messages"
    } else {
        if !npm.is_empty() && npm != "@ai-sdk/openai-compatible" && npm != "@ai-sdk/openai" {
            dropped.insert("npm".into());
        }
        "openai-completions"
    };
    let mut definition = Map::new();
    definition.insert("baseUrl".into(), json!(base_url));
    definition.insert("api".into(), json!(api));
    if let ApiKey::Env(name) = classify_key(options.get("apiKey")) {
        definition.insert("apiKey".into(), json!(format!("${name}")));
    }
    if let Some(headers) = options.get("headers").filter(|h| h.is_object()) {
        definition.insert("headers".into(), headers.clone());
    }
    let models = models(entry.get("models"), &mut dropped);
    if !models.is_empty() {
        definition.insert("models".into(), Value::Array(models));
    }
    (
        Some(Endpoint {
            base_url: base_url.to_string(),
            definition: Value::Object(definition),
        }),
        literal,
        dropped.into_iter().collect(),
    )
}

/// Copies the string literal starting at `chars[i]` (a `"`) to `out`; returns the index after it.
fn copy_string(chars: &[char], mut i: usize, out: &mut impl Extend<char>) -> usize {
    out.extend([chars[i]]);
    i += 1;
    while i < chars.len() {
        let c = chars[i];
        out.extend([c]);
        i += 1;
        if c == '"' {
            break;
        }
        if c == '\\' && i < chars.len() {
            out.extend([chars[i]]);
            i += 1;
        }
    }
    i
}

/// JSONC to JSON: drops `//` and `/* */` comments and trailing commas, outside strings only.
fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match (chars[i], chars.get(i + 1)) {
            ('"', _) => i = copy_string(&chars, i, &mut out),
            ('/', Some('/')) => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i = (i + 2).min(chars.len());
                out.push(' ');
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    drop_trailing_commas(&out)
}

fn drop_trailing_commas(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => i = copy_string(chars, i, &mut out),
            ',' => {
                let next = chars[i + 1..].iter().find(|c| !c.is_whitespace());
                if !matches!(next, Some('}' | ']')) {
                    out.push(',');
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// The `models` map as Pi's model list.
fn models(map: Option<&Value>, dropped: &mut BTreeSet<String>) -> Vec<Value> {
    let empty = Map::new();
    let mut models = Vec::new();
    if let Some(map) = map.and_then(Value::as_object) {
        for (key, model) in map {
            let model = model.as_object().unwrap_or(&empty);
            let mut m = Map::new();
            m.insert(
                "id".into(),
                json!(model.get("id").and_then(Value::as_str).unwrap_or(key)),
            );
            if let Some(name) = model.get("name").and_then(Value::as_str) {
                m.insert("name".into(), json!(name));
            }
            let limit = model.get("limit").and_then(Value::as_object).unwrap_or(&empty);
            if let Some(n) = limit.get("context").filter(|n| n.is_number()) {
                m.insert("contextWindow".into(), n.clone());
            }
            if let Some(n) = limit.get("output").filter(|n| n.is_number()) {
                m.insert("maxTokens".into(), n.clone());
            }
            dropped.extend(
                model
                    .keys()
                    .filter(|k| !["id", "name", "limit"].contains(&k.as_str()))
                    .map(|k| format!("models.{k}")),
            );
            dropped.extend(
                limit
                    .keys()
                    .filter(|k| !["context", "output"].contains(&k.as_str()))
                    .map(|k| format!("models.limit.{k}")),
            );
            models.push(Value::Object(m));
        }
    }
    models
}
