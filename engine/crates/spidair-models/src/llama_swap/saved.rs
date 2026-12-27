//! The saved llama-swap entry in the spidair config file (namespace `llama-swap`) and its provider config.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};
use spidair_types::settings_file::{self, FileKind};
use spidair_types::{InputModality, ModelCost, ModelDefinition, ModelsConfig, ProviderConfig, Result, Secret};

use super::PROVIDER;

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
    Ok(settings_file::read_object(path)?)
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

/// Writes the llama-swap namespace of the config at `path` and keeps every other namespace as the file has it now. A broken
/// config file is an error and is left as it is.
pub fn save_saved(value: &SavedLlamaSwap, path: &Path) -> Result<()> {
    settings_file::change_object(path, FileKind::Secret, |config| {
        config.insert(
            NAMESPACE.to_owned(),
            serde_json::json!({ "baseUrl": value.base_url, "models": value.models }),
        );
        Ok(())
    })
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

    fn saved(base_url: &str) -> SavedLlamaSwap {
        SavedLlamaSwap {
            base_url: base_url.into(),
            models: vec!["m".into()],
        }
    }

    #[test]
    fn a_save_replaces_the_file_and_never_rewrites_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.json");
        save_saved(&saved("http://old"), &path).unwrap();
        let reader = spidair_types::open_shared(&path).unwrap();
        save_saved(&saved("http://new"), &path).unwrap();
        let seen = std::io::read_to_string(reader).unwrap();
        assert!(
            seen.contains("http://old") && !seen.contains("http://new"),
            "a reader that had the file open still reads the whole old one: {seen:?}"
        );
    }

    #[test]
    fn a_save_waits_for_another_writer_and_both_edits_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.json");
        std::fs::write(&path, "{}").unwrap();
        let lock = spidair_types::lock_for_write(&path).unwrap();
        let mut theirs = read_config(&path).unwrap();
        let (done, saved_signal) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                save_saved(&saved("http://mine"), &path).unwrap();
                done.send(()).unwrap();
            });
            // The bound only gives an unlocked save the time to finish. A locked one waits up to 5 s for the lock
            // (`settings_file`), ten times this, and then gives up with an error.
            let early = saved_signal.recv_timeout(std::time::Duration::from_millis(500));
            theirs.insert("other".into(), Value::from(1));
            std::fs::write(&path, serde_json::to_string(&theirs).unwrap()).unwrap();
            drop(lock);
            assert!(early.is_err(), "the save did not wait for the writer holding the lock");
        });
        assert_eq!(load_saved(&path).unwrap(), Some(saved("http://mine")));
        assert_eq!(read_config(&path).unwrap().get("other"), Some(&Value::from(1)));
    }

    /// One load while writers replace the file: the whole saved entry. On Windows an open can fail for the moment of a
    /// rename, so a file that "cannot" be read is read again; a torn one does not parse, which is not that.
    fn load_whole(path: &Path) -> SavedLlamaSwap {
        loop {
            match load_saved(path) {
                Err(e) if cfg!(windows) && e.to_string().contains("cannot read") => std::thread::yield_now(),
                got => return got.expect("a whole file").expect("the saved entry"),
            }
        }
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
        write(0, 0);
        let read = || {
            let back = load_whole(&path);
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
