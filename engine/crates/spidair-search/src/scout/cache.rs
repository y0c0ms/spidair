//! The reply and facts caches of `reuse_scout`: one JSON file per key under `<agent dir>/reuse-scout/cache`, the same
//! place and shape Node uses (`extensions/reuse-scout/cache.ts`). An expired, corrupt or missing file is a miss. Cache
//! errors never fail a call.

#![expect(
    clippy::cast_precision_loss,
    reason = "cache timestamps are epoch milliseconds in f64, as Node numbers"
)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::types::{PartSpec, Source};

/// The lifetime of a cached reply.
pub(crate) const CACHE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_owned())
}

fn sha256_hex(text: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(text.as_bytes()) {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// sha256 hex of the fixed request shape (version 2). The allow-list is sorted, so its order does not matter. The key
/// shape is Node's, so a reply cached by Node is found by the engine.
pub(crate) fn cache_key(stack: &str, part: &PartSpec, allow: &[String]) -> String {
    let mut sorted = allow.to_vec();
    sorted.sort();
    let allowed: Vec<String> = sorted.iter().map(|s| json_string(s)).collect();
    let shape = format!(
        "{{\"version\":2,\"stack\":{},\"part\":{{\"name\":{},\"role\":{}}},\"allow\":[{}]}}",
        json_string(stack),
        json_string(&part.name),
        json_string(&part.role),
        allowed.join(",")
    );
    sha256_hex(&shape)
}

/// sha256 hex of the fixed facts request shape (version 1), as Node's `factsCacheKey` writes it.
pub(crate) fn facts_cache_key(source: Source, name: &str, repo: Option<&str>, dependents: bool) -> String {
    let repo = repo.map_or_else(|| "null".to_owned(), json_string);
    let shape = format!(
        "{{\"version\":1,\"source\":{},\"name\":{},\"repo\":{repo},\"dependents\":{dependents}}}",
        json_string(source.as_str()),
        json_string(name)
    );
    sha256_hex(&shape)
}

fn cache_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join("reuse-scout").join("cache")
}

/// Keys are hex digests; anything else is refused, so a key can never name a path outside the cache.
fn file_for(agent_dir: &Path, key: &str) -> Option<PathBuf> {
    let valid =
        (1..=128).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then(|| cache_dir(agent_dir).join(format!("{key}.json")))
}

/// The cached value, or `None` when missing, corrupt, expired or on any error.
pub(crate) fn cache_get<T: DeserializeOwned>(key: &str, agent_dir: &Path, now_ms: i64, ttl_ms: i64) -> Option<T> {
    if agent_dir.as_os_str().is_empty() {
        return None;
    }
    let file = file_for(agent_dir, key)?;
    let raw = fs::read_to_string(&file).ok()?;
    let entry: Value = if let Ok(entry) = serde_json::from_str(&raw) {
        entry
    } else {
        let _ = fs::remove_file(&file);
        return None;
    };
    let saved_at = entry.get("savedAt").and_then(Value::as_f64).filter(|v| v.is_finite());
    let Some(saved_at) = saved_at else {
        let _ = fs::remove_file(&file);
        return None;
    };
    let Some(value) = entry.get("value") else {
        let _ = fs::remove_file(&file);
        return None;
    };
    let age = now_ms as f64 - saved_at;
    if age < 0.0 || age > ttl_ms as f64 {
        let _ = fs::remove_file(&file);
        return None;
    }
    serde_json::from_value::<T>(value.clone()).ok()
}

/// Stores the value with the current time. Directory mode 0700 and file mode 0600 on Unix; written to a temp file and
/// renamed in place. Errors are swallowed.
pub(crate) fn cache_put<T: Serialize>(key: &str, value: &T, agent_dir: &Path, now_ms: i64) {
    if agent_dir.as_os_str().is_empty() {
        return;
    }
    let Some(file) = file_for(agent_dir, key) else {
        return;
    };
    let dir = cache_dir(agent_dir);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{key}.{}.{seq}.tmp", std::process::id()));
    let Ok(body) = serde_json::to_string(&serde_json::json!({"savedAt": now_ms, "value": value})) else {
        return;
    };
    if let Err(_e) = make_dir(&dir) {
        return;
    }
    if write_private(&tmp, body.as_bytes()).is_err() {
        let _ = fs::remove_file(&tmp);
        return;
    }
    if fs::rename(&tmp, &file).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn make_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(body)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scout::types::Verdict;

    #[test]
    fn cache_key_is_stable_and_matches_node_shape() {
        let part = PartSpec {
            name: "PDF parser".into(),
            role: "read PDF objects".into(),
            candidates: None,
        };
        let a = cache_key("rust", &part, &["MIT".into(), "Apache-2.0".into()]);
        let b = cache_key("rust", &part, &["Apache-2.0".into(), "MIT".into()]);
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        let shape = "{\"version\":2,\"stack\":\"rust\",\"part\":{\"name\":\"PDF parser\",\"role\":\"read PDF objects\"},\"allow\":[\"Apache-2.0\",\"MIT\"]}";
        assert_eq!(a, sha256_hex(shape));
    }

    #[test]
    fn reply_round_trips_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let key = "abc123";
        let value = serde_json::json!({"verdict": "WRITE"});
        cache_put(key, &value, dir.path(), 1_000);
        assert_eq!(cache_get::<Value>(key, dir.path(), 1_000, 100), Some(value));
        assert_eq!(cache_get::<Value>(key, dir.path(), 1_200, 100), None);
        // The expired file was removed.
        assert!(!dir.path().join("reuse-scout/cache/abc123.json").exists());
    }

    #[test]
    fn corrupt_or_bad_key_is_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("reuse-scout/cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("bad.json"), "{not json").unwrap();
        assert_eq!(cache_get::<Value>("bad", dir.path(), 1, 100), None);
        assert!(!cache.join("bad.json").exists());
        assert_eq!(cache_get::<Value>("../escape", dir.path(), 1, 100), None);
    }

    #[test]
    fn a_node_shaped_verdict_deserializes() {
        let part = PartSpec {
            name: "x".into(),
            role: "y".into(),
            candidates: None,
        };
        let result = crate::scout::types::PartResult {
            part,
            verdict: Verdict::Borrow,
            reasons: vec!["use x".into()],
            top: Vec::new(),
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["verdict"], "BORROW");
        let back: crate::scout::types::PartResult = serde_json::from_value(value).unwrap();
        assert_eq!(back.verdict, Verdict::Borrow);
    }

    #[test]
    fn cache_constants_and_facts_key_are_exact() {
        assert_eq!(CACHE_TTL_MS, 86_400_000);
        assert_eq!(
            facts_cache_key(Source::Crates, "serde", Some("serde-rs/serde"), true),
            "4ab326f2e648abf5914ae8ec8d5465bcceb2234269b793dc0814b2527dc008ff"
        );
        assert_eq!(
            facts_cache_key(Source::Crates, "serde", Some("serde-rs/serde"), false).len(),
            64
        );
        assert_ne!(
            facts_cache_key(Source::Crates, "serde", Some("serde-rs/serde"), true),
            facts_cache_key(Source::Crates, "serde", None, true)
        );
    }

    #[test]
    fn file_for_accepts_only_safe_keys() {
        let dir = Path::new("/tmp/scout-test");
        let ok = |key: &str| file_for(dir, key);
        assert_eq!(ok("abc_-123"), Some(dir.join("reuse-scout/cache/abc_-123.json")));
        assert_eq!(ok("a_b"), Some(dir.join("reuse-scout/cache/a_b.json")));
        assert_eq!(ok("a-b"), Some(dir.join("reuse-scout/cache/a-b.json")));
        assert_eq!(ok(""), None);
        assert_eq!(ok("a.b"), None);
        assert_eq!(ok("a/b"), None);
        assert_eq!(ok("../escape"), None);
        assert_eq!(ok(&"a".repeat(129)), None);
        assert!(ok(&"b".repeat(128)).is_some());
        assert_eq!(ok("_"), Some(dir.join("reuse-scout/cache/_.json")));
    }

    #[test]
    fn cache_get_ttl_edges_and_future_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let key = "edge";
        let value = serde_json::json!({"ok": true});
        cache_put(key, &value, dir.path(), 1_000);
        assert_eq!(cache_get::<Value>(key, dir.path(), 1_000, 100), Some(value.clone()));
        assert_eq!(cache_get::<Value>(key, dir.path(), 1_100, 100), Some(value));
        assert_eq!(cache_get::<Value>(key, dir.path(), 999, 100), None);
    }
}
