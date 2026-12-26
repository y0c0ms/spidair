//! The saved llama-swap entry in the spidair config file (namespace `llama-swap`) and its provider config.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde_json::{Map, Value};
use spidair_types::{Error, InputModality, ModelCost, ModelDefinition, ModelsConfig, ProviderConfig, Result, Secret};

use super::{PROVIDER, platform};

/// The config namespace of the saved entry.
pub const NAMESPACE: &str = "llama-swap";
/// Context window of every llama-swap model (the Node registration's value).
const CONTEXT_WINDOW: u64 = 131_072;
/// Output limit of every llama-swap model.
const MAX_TOKENS: u64 = 32_768;

/// The saved server: root without `/v1` and the model ids it listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedLlamaSwap {
    /// Server root, for example `http://127.0.0.1:8080`.
    pub base_url: String,
    /// Model ids.
    pub models: Vec<String>,
}

/// The whole config object. A missing file is empty; an unreadable, invalid or non-object file is an error, so the
/// caller can report it and the file is never overwritten.
fn read_config(path: &Path) -> Result<Map<String, Value>> {
    let text = match spidair_types::open_shared(path).and_then(std::io::read_to_string) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e.into()),
    };
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))? {
        Value::Object(map) => Ok(map),
        _ => Err(Error::Config(format!(
            "spidair config {} is not a JSON object",
            path.display()
        ))),
    }
}

/// The saved entry at `path`, or `None` when there is none. A broken config file is an error.
pub fn load_saved(path: &Path) -> Result<Option<SavedLlamaSwap>> {
    let config = read_config(path)?;
    let Some(mine) = config.get(NAMESPACE).and_then(Value::as_object) else {
        return Ok(None);
    };
    let Some(base_url) = mine.get("baseUrl").and_then(Value::as_str) else {
        return Ok(None);
    };
    let models = mine
        .get("models")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    Ok(Some(SavedLlamaSwap {
        base_url: base_url.to_owned(),
        models,
    }))
}

/// Writes the llama-swap namespace of the config at `path` and keeps every other namespace. Atomic (temp file, then
/// rename), mode 0600 on unix. A broken config file is an error and is left as it is.
pub fn save_saved(value: &SavedLlamaSwap, path: &Path) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // The read, the merge and the rename under one lock: two writers neither rename at once nor lose each other's namespace.
    let _lock = spidair_types::lock_for_write(path)?;
    let mut config = read_config(path)?;
    config.insert(
        NAMESPACE.to_owned(),
        serde_json::json!({ "baseUrl": value.base_url, "models": value.models }),
    );
    let mut text = serde_json::to_string_pretty(&config)?;
    text.push('\n');
    let tmp = spidair_types::temp_beside(path);
    let written = platform::create_private(&tmp).and_then(|mut file| file.write_all(text.as_bytes()));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    spidair_types::replace_file(&tmp, path)?;
    Ok(())
}

/// The engine provider config for the saved entry: an OpenAI-compatible provider named [`PROVIDER`] at `<root>/v1`,
/// key `none`, every model text-only with no cost (Node `registerSavedLlamaSwap`). `None` when there are no models.
pub fn models_config(saved: &SavedLlamaSwap) -> Option<ModelsConfig> {
    if saved.models.is_empty() {
        return None;
    }
    let models = saved
        .models
        .iter()
        .map(|id| ModelDefinition {
            id: id.clone(),
            name: Some(id.clone()),
            reasoning: Some(false),
            input: Some(vec![InputModality::Text]),
            context_window: Some(CONTEXT_WINDOW),
            max_tokens: Some(MAX_TOKENS),
            cost: Some(ModelCost::default()),
            ..ModelDefinition::default()
        })
        .collect();
    let provider = ProviderConfig {
        base_url: Some(format!("{}/v1", saved.base_url)),
        api: Some("openai-completions".to_owned()),
        api_key: Some(Secret("none".to_owned())),
        models: Some(models),
        ..ProviderConfig::default()
    };
    Some(ModelsConfig {
        providers: BTreeMap::from([(PROVIDER.to_owned(), provider)]),
        ..ModelsConfig::default()
    })
}

#[cfg(test)]
mod unreadable_tests {
    use super::*;

    #[test]
    fn a_config_path_that_is_not_a_file_is_an_error_not_an_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_config(dir.path()).is_err(),
            "an unreadable config is never overwritten as empty"
        );
    }

    #[test]
    fn the_models_config_keeps_each_models_name_reasoning_input_and_cost() {
        let saved = SavedLlamaSwap {
            base_url: "http://127.0.0.1:8080".into(),
            models: vec!["m1".into()],
        };
        let config = serde_json::to_value(models_config(&saved).unwrap()).unwrap();
        let text = config.to_string();
        for field in [
            "\"name\":\"m1\"",
            "\"reasoning\":false",
            "\"input\":[\"text\"]",
            "\"cost\":",
        ] {
            assert!(text.contains(field), "{field} missing from {text}");
        }
    }

    /// One load of the saved entry while writers replace the file; a miss waits a millisecond.
    fn load_or_wait(path: &Path) -> Option<SavedLlamaSwap> {
        let got = load_saved(path).ok().flatten();
        if got.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        got
    }

    #[test]
    fn concurrent_saves_of_one_llama_swap_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.json");
        let write = |t: usize, i: usize| {
            let value = SavedLlamaSwap {
                base_url: format!("http://h{t}"),
                models: vec![format!("m{i}")],
            };
            save_saved(&value, &path).expect("a concurrent save");
        };
        let read = || {
            let back = (0..1000)
                .find_map(|_| load_or_wait(&path))
                .expect("the saved file never read back");
            assert!(back.base_url.starts_with("http://h"), "a whole saved entry: {back:?}");
        };
        std::thread::scope(|s| {
            let write = &write;
            let read = &read;
            s.spawn(move || (0..400).for_each(|_| read()));
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
    }
}
