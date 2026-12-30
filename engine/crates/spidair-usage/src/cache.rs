//! The usage cache file `<agent dir>/usage-cache.json`: `{ "<provider id>": { "fetchedAt", "result" } }`, as Node
//! writes it (pretty-printed, two spaces).

use std::path::Path;

use serde_json::Value;

use crate::types::Cache;

/// The cache at `path`. A missing or broken file gives an empty cache (the welcome screen reads it, no network). A
/// broken entry is skipped and the others are kept, as Node reads them.
pub fn read_cache(path: &Path) -> Cache {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Cache::new();
    };
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(&text) else {
        return Cache::new();
    };
    raw.into_iter()
        .filter_map(|(id, v)| Some((id, serde_json::from_value(v).ok()?)))
        .collect()
}

/// Writes the cache, creating the parent dir. Errors are ignored: the cache is a fallback, not a result.
pub(crate) fn write_cache(path: &Path, cache: &Cache) {
    let Ok(text) = serde_json::to_string_pretty(cache) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, text);
}
