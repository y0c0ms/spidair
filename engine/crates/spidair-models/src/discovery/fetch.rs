//! The files and the HTTP side of discovery: the stored key (`auth.json`), the cache and `GET {baseUrl}/models`.
//! Errors name the URL, never the key.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use spidair_types::{Error, Result, Secret};

use super::wire::{Found, parse_models};

/// The `api_key` a provider has in `<agent>/auth.json` (the file `/login` writes), when it is non-empty. A file that
/// does not parse gives none.
pub(super) fn stored_key(agent_dir: &Path, provider: &str) -> Option<Secret> {
    let text = std::fs::read_to_string(agent_dir.join("auth.json")).ok()?;
    let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let cred = root.get(provider)?;
    if cred.get("type").and_then(Value::as_str) != Some("api_key") {
        return None;
    }
    let key = cred.get("key")?.as_str().filter(|k| !k.is_empty())?;
    Some(Secret(key.to_owned()))
}

fn cache_file(agent_dir: &Path, provider: &str) -> PathBuf {
    agent_dir.join("cache").join(format!("discovery-{provider}.json"))
}

/// The cached models of `provider`, when the cache was written for `base_url` and is not empty.
pub(super) fn read_cache(agent_dir: &Path, provider: &str, base_url: &str) -> Option<Vec<Found>> {
    let text = std::fs::read_to_string(cache_file(agent_dir, provider)).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    if record.get("baseUrl").and_then(Value::as_str) != Some(base_url) {
        return None;
    }
    let models: Vec<Found> = serde_json::from_value(record.get("models")?.clone()).ok()?;
    (!models.is_empty()).then_some(models)
}

/// Saves `models` for later startups. Empty lists are not saved; write failures are ignored (an unwritable cache
/// never blocks discovery).
pub(super) fn write_cache(agent_dir: &Path, provider: &str, base_url: &str, models: &[Found]) {
    if models.is_empty() {
        return;
    }
    let file = cache_file(agent_dir, provider);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let record = serde_json::json!({ "baseUrl": base_url, "models": models });
    let _ = std::fs::write(file, record.to_string());
}

/// GET `{base_url}/models`, with the key as a bearer token when there is one.
pub(super) async fn fetch(base_url: &str, key: Option<&Secret>, timeout: Duration) -> Result<Vec<Found>> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let client = spidair_http::client().map_err(|e| Error::Config(format!("http client: {}", e.without_url())))?;
    let mut request = client.get(&url).timeout(timeout);
    if let Some(key) = key {
        request = request.bearer_auth(&key.0);
    }
    let response = request.send().await.map_err(|e| {
        let retryable = e.is_timeout() || e.is_connect();
        Error::provider(None, format!("GET {url}: {}", e.without_url()), retryable)
    })?;
    let status = response.status();
    if !status.is_success() {
        let retryable = status.is_server_error() || status.as_u16() == 429;
        return Err(Error::provider(
            Some(status.as_u16()),
            format!("GET {url} answered {}", status.as_u16()),
            retryable,
        ));
    }
    let text = response
        .text()
        .await
        .map_err(|e| Error::provider(None, format!("GET {url}: {}", e.without_url()), false))?;
    let body: Value = serde_json::from_str(&text)
        .map_err(|_| Error::provider(None, format!("GET {url} did not return JSON"), false))?;
    parse_models(&body)
        .ok_or_else(|| Error::provider(None, format!("GET {url}: the models response has no data array"), false))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    /// A cache record cut off at any byte (a crash in the middle of its write) is read as no cache, so discovery asks the
    /// server again; the whole record is read back.
    #[test]
    fn a_cache_record_cut_at_any_byte_is_read_as_no_cache() {
        let dir = tempfile::tempdir().unwrap();
        let models: Vec<Found> = serde_json::from_value(json!([{
            "id": "m1", "name": "M one", "reasoning": false, "input": ["text"],
            "contextWindow": 1000, "maxTokens": 100
        }]))
        .unwrap();
        write_cache(dir.path(), "p", "http://h", &models);
        let file = cache_file(dir.path(), "p");
        let whole = fs::read(&file).unwrap();
        assert!(
            read_cache(dir.path(), "p", "http://h").is_some(),
            "the whole record is read"
        );
        for cut in 0..whole.len() {
            fs::write(&file, &whole[..cut]).unwrap();
            assert!(
                read_cache(dir.path(), "p", "http://h").is_none(),
                "a record cut at byte {cut} is read"
            );
        }
    }
}
