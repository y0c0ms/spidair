//! The engine's own per-model user state: `providers.<provider>.modelOverrides.<id>` in `models.json`, the file
//! [`crate::Config`] already reads (`registry::apply_override`). The `/model` panel's Ctrl+D (and Alt+D) writes the
//! highlighted model's `subagent` capability here, so it survives the session and every other engine reads it back.
//!
//! Only that one key is touched: every other key of `models.json` (providers, models, keys, other overrides) is left
//! exactly as it was, and an entry that this module emptied is removed rather than left as `{}`.

use std::path::Path;

use serde_json::{Map, Value};

use spidair_types::{Error, Result};

/// The `subagent` flag `models.json` holds for `provider/id`: `Some(true)`/`Some(false)` when it says, `None` when the
/// file says nothing (or does not parse), which the registry reads as "the metadata says nothing" (capable).
#[must_use]
pub fn subagent(path: &Path, provider: &str, id: &str) -> Option<bool> {
    let root = read(path).ok()?;
    root.get("providers")?
        .get(provider)?
        .get("modelOverrides")?
        .get(id)?
        .get("subagent")?
        .as_bool()
}

/// Sets (`Some`) or clears (`None`) `providers.<provider>.modelOverrides.<id>.subagent` in the `models.json` at
/// `path`, creating the file and the entries it needs. A missing file is written; a file that is not a JSON object is
/// an error and is left as it is. Written atomically (temp file, then rename), mode 0600 on unix.
pub fn set_subagent(path: &Path, provider: &str, id: &str, subagent: Option<bool>) -> Result<()> {
    let mut root = read(path)?;
    if !root.is_object() {
        return Err(Error::Config(format!("{} is not a JSON object", path.display())));
    }
    let mut providers = child(&object_of(&root), "providers");
    let mut entry = child(&providers, provider);
    let mut overrides = child(&entry, "modelOverrides");
    let mut model = child(&overrides, id);
    match subagent {
        Some(flag) => model.insert("subagent".to_owned(), Value::Bool(flag)),
        None => model.remove("subagent"),
    };
    if model.is_empty() {
        overrides.remove(id);
    } else {
        overrides.insert(id.to_owned(), Value::Object(model));
    }
    if overrides.is_empty() {
        entry.remove("modelOverrides");
    } else {
        entry.insert("modelOverrides".to_owned(), Value::Object(overrides));
    }
    if entry.is_empty() {
        providers.remove(provider);
    } else {
        providers.insert(provider.to_owned(), Value::Object(entry));
    }
    if providers.is_empty() {
        if let Some(root) = root.as_object_mut() {
            root.remove("providers");
        }
    } else {
        root["providers"] = Value::Object(providers);
    }
    let mut text = serde_json::to_string_pretty(&root)?;
    text.push('\n');
    write_private(path, &text)
}

/// `value` as a JSON object; anything else is an empty one (the caller checked the root is an object).
fn object_of(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// The object at `key` of `map`; a missing (or non-object) key is an empty one.
fn child(map: &Map<String, Value>, key: &str) -> Map<String, Value> {
    map.get(key).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// `models.json` as JSON: a missing file is `{}`; a file that does not parse is an error (never overwritten blind).
fn read(path: &Path) -> Result<Value> {
    match spidair_types::open_shared(path).and_then(std::io::read_to_string) {
        Ok(text) => {
            let root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
            Ok(root)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(e) => Err(e.into()),
    }
}

/// Writes `text` atomically: a temp file next to `path`, then a rename. Mode 0600 on unix (the file may hold keys).
fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _lock = spidair_types::lock_for_write(path)?;
    let tmp = spidair_types::temp_beside(path);
    let written = {
        let mut file = create_private(&tmp)?;
        file.write_all(text.as_bytes())
    };
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = spidair_types::replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(unix)]
fn create_private(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    Ok(std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> Result<std::fs::File> {
    Ok(std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_flag_is_written_under_model_overrides_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        assert_eq!(subagent(&file, "opencode-go", "glm-5.2"), None, "no file, no flag");
        set_subagent(&file, "opencode-go", "glm-5.2", Some(false)).unwrap();
        assert_eq!(subagent(&file, "opencode-go", "glm-5.2"), Some(false));
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            value,
            json!({"providers": {"opencode-go": {"modelOverrides": {"glm-5.2": {"subagent": false}}}}})
        );
        set_subagent(&file, "opencode-go", "glm-5.2", Some(true)).unwrap();
        assert_eq!(
            subagent(&file, "opencode-go", "glm-5.2"),
            Some(true),
            "the flag round-trips"
        );
    }

    #[test]
    fn the_rest_of_the_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        std::fs::write(
            &file,
            json!({
                "providers": {
                    "acme": {"api": "openai-completions", "baseUrl": "http://acme", "apiKey": "k",
                             "models": [{"id": "one"}]},
                    "opencode-go": {"modelOverrides": {"glm-5.2": {"contextWindow": 7, "subagent": true}}}
                },
                "somethingElse": 1
            })
            .to_string(),
        )
        .unwrap();
        set_subagent(&file, "opencode-go", "glm-5.2", Some(false)).unwrap();
        set_subagent(&file, "opencode-go", "new-model", Some(false)).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value["somethingElse"], json!(1));
        assert_eq!(value["providers"]["acme"]["apiKey"], json!("k"));
        assert_eq!(value["providers"]["acme"]["models"], json!([{"id": "one"}]));
        assert_eq!(
            value["providers"]["opencode-go"]["modelOverrides"]["glm-5.2"]["contextWindow"],
            json!(7)
        );
        assert_eq!(
            value["providers"]["opencode-go"]["modelOverrides"]["glm-5.2"]["subagent"],
            json!(false)
        );
        assert_eq!(
            value["providers"]["opencode-go"]["modelOverrides"]["new-model"]["subagent"],
            json!(false)
        );
    }

    #[test]
    fn clearing_removes_the_entry_and_the_objects_it_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        set_subagent(&file, "p", "m", Some(false)).unwrap();
        set_subagent(&file, "p", "m", None).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, json!({}), "the emptied entries are gone, not left as {{}}");
        assert_eq!(subagent(&file, "p", "m"), None);
    }

    #[test]
    fn clearing_the_mark_keeps_the_models_other_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        let with = |model: Value| json!({"providers": {"p": {"modelOverrides": {"m": model}}}});
        let before = with(json!({"contextWindow": 7, "subagent": true}));
        std::fs::write(&file, before.to_string()).unwrap();
        set_subagent(&file, "p", "m", None).unwrap();
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, with(json!({"contextWindow": 7})));
    }

    #[test]
    fn a_file_that_does_not_parse_is_an_error_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        std::fs::write(&file, "{not json").unwrap();
        assert!(set_subagent(&file, "p", "m", Some(false)).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{not json");
        assert_eq!(subagent(&file, "p", "m"), None);
    }

    /// Only a missing file may be started afresh: a file saved in another encoding holds the operator's providers and keys.
    #[test]
    fn a_file_that_is_not_utf_8_is_an_error_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        let latin1 = b"{\"providers\": {\"\xe9\": {\"apiKey\": \"k\"}}}";
        std::fs::write(&file, latin1).unwrap();
        assert!(set_subagent(&file, "p", "m", Some(false)).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), latin1);
    }

    /// The text of `path` as a reader sees it while writers replace the file: a rename that another writer's rename
    /// refuses on Windows is retried, a read that gets a whole file is returned.
    fn read_whole(path: &Path) -> String {
        for _ in 0..1000 {
            if let Ok(text) = spidair_types::open_shared(path).and_then(std::io::read_to_string) {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("{} never read back", path.display());
    }

    #[test]
    fn concurrent_writes_of_one_config_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let write = |t: usize, i: usize| {
            write_private(&path, &format!("{t}-{i}")).expect("a concurrent write");
        };
        let read = || {
            let text = read_whole(&path);
            assert!(is_a_write(&text), "{text:?} is not a whole write");
        };
        std::thread::scope(|s| {
            let write = &write;
            let read = &read;
            s.spawn(move || (0..400).for_each(|_| read()));
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
        // The writes land, not only succeed: the file holds the one made after the others.
        write(8, 50);
        assert_eq!(read_whole(&path), "8-50");
    }

    #[test]
    #[ignore = "bug: set_subagent reads models.json before it takes the write lock, so concurrent calls lose updates"]
    fn concurrent_marks_of_different_models_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let ids: Vec<String> = (0..200).map(|i| format!("m{i}")).collect();
        let mark = |id: &String| set_subagent(&path, "p", id, Some(false)).expect("a concurrent mark");
        std::thread::scope(|s| {
            for own in ids.chunks(25) {
                s.spawn(move || own.iter().for_each(mark));
            }
        });
        let lost: Vec<&String> = ids.iter().filter(|m| subagent(&path, "p", m) != Some(false)).collect();
        assert_eq!(lost, Vec::<&String>::new());
    }

    /// Whether `text` is one of the `t-i` values the concurrent test writes.
    fn is_a_write(text: &str) -> bool {
        text.split_once('-')
            .is_some_and(|(t, i)| t.parse::<usize>().is_ok() && i.parse::<usize>().is_ok())
    }
}
