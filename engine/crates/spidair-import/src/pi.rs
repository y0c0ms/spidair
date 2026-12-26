//! Pi: `auth.json` (`{type: "api_key", key}` or `{type: "oauth"}`) plus the `models.json` providers.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use spidair_types::Secret;

use crate::assemble::{assemble, parse_json, provider_map, read_text, strip_jsonc};
use crate::{Found, Harness, HarnessId, ImportError, Paths};

pub(crate) fn read(paths: &Paths) -> Result<Found, ImportError> {
    for dir in paths.pi_dirs() {
        let (auth_file, models_file) = (paths.join(&dir, &["auth.json"]), paths.join(&dir, &["models.json"]));
        let auth = read_text(&auth_file, "Pi auth.json")?;
        let models = read_text(&models_file, "Pi models.json")?;
        if auth.is_none() && models.is_none() {
            continue;
        }
        let mut source = Vec::new();
        let (mut keys, mut oauth) = (BTreeMap::new(), BTreeSet::new());
        if let Some(text) = auth {
            source.push(auth_file);
            read_auth(&parse_json(&text, "Pi auth.json")?, &mut keys, &mut oauth);
        }
        let mut defs = serde_json::Map::new();
        if let Some(text) = models {
            source.push(models_file);
            defs = provider_map(&parse_json(&strip_jsonc(&text), "Pi models.json")?);
        }
        let rows = assemble(&keys, &oauth, &defs);
        return Ok(Found::Installed(Harness {
            id: HarnessId::Pi,
            rows,
            offers: Vec::new(),
            source,
        }));
    }
    Ok(Found::NotInstalled)
}

fn read_auth(auth: &Value, keys: &mut BTreeMap<String, Secret>, oauth: &mut BTreeSet<String>) {
    let Some(map) = auth.as_object() else { return };
    for (id, cred) in map {
        match cred.get("type").and_then(Value::as_str) {
            Some("api_key") => {
                if let Some(key) = cred.get("key").and_then(Value::as_str).filter(|k| !k.trim().is_empty()) {
                    keys.insert(id.clone(), Secret(key.to_string()));
                }
            }
            Some("oauth") => {
                oauth.insert(id.clone());
            }
            _ => {}
        }
    }
}
