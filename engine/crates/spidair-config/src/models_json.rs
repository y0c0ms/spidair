//! The engine's own per-model user state: `providers.<provider>.modelOverrides.<id>` in `models.json`, the file
//! [`crate::Config`] already reads (`registry::apply_override`). The `/model` panel's Ctrl+D (and Alt+D) writes the
//! highlighted model's `subagent` capability here, so it survives the session and every other engine reads it back.
//!
//! Only that one key is touched: every other key of `models.json` (providers, models, keys, other overrides) is left
//! exactly as it was, and an entry that this module emptied is removed rather than left as `{}`.

use std::path::Path;

use serde_json::{Map, Value};

use spidair_types::Result;
use spidair_types::settings_file::{self, FileKind};

/// The `subagent` flag `models.json` holds for `provider/id`: `Some(true)`/`Some(false)` when it says, `None` when the
/// file says nothing (or does not parse), which the registry reads as "the metadata says nothing" (capable).
#[must_use]
pub fn subagent(path: &Path, provider: &str, id: &str) -> Option<bool> {
    let root = settings_file::read_object(path).ok()?;
    root.get("providers")?
        .get(provider)?
        .get("modelOverrides")?
        .get(id)?
        .get("subagent")?
        .as_bool()
}

/// Sets (`Some`) or clears (`None`) `providers.<provider>.modelOverrides.<id>.subagent` in the `models.json` at
/// `path`, creating the file and the entries it needs. The rest of the file is kept as it is at that moment. A file that is
/// not a JSON object is an error and is left alone. Mode 0600 on unix.
pub fn set_subagent(path: &Path, provider: &str, id: &str, subagent: Option<bool>) -> Result<()> {
    settings_file::change_object(path, FileKind::Secret, |root| {
        // A model of the file's own `models` list may say `subagent: true` itself: clearing the override alone would
        // leave it marked, so an explicit `false` is written then, and the panel shows "not marked".
        let own_marked = root
            .get("providers")
            .and_then(|p| p.get(provider))
            .and_then(|p| p.get("models"))
            .and_then(Value::as_array)
            .is_some_and(|models| {
                models.iter().any(|m| {
                    m.get("id").and_then(Value::as_str) == Some(id) && m.get("subagent") == Some(&Value::Bool(true))
                })
            });
        let mut providers = child(root, "providers");
        let mut entry = child(&providers, provider);
        let mut overrides = child(&entry, "modelOverrides");
        let mut model = child(&overrides, id);
        match subagent {
            Some(flag) => model.insert("subagent".to_owned(), Value::Bool(flag)),
            None if own_marked => model.insert("subagent".to_owned(), Value::Bool(false)),
            None => model.remove("subagent"),
        };
        put_or_remove(&mut overrides, id, model);
        put_or_remove(&mut entry, "modelOverrides", overrides);
        put_or_remove(&mut providers, provider, entry);
        put_or_remove(root, "providers", providers);
        Ok(())
    })
}

/// Sets `map[key]` to `value`; an empty one is removed instead.
fn put_or_remove(map: &mut Map<String, Value>, key: &str, value: Map<String, Value>) {
    if value.is_empty() {
        map.remove(key);
    } else {
        map.insert(key.to_owned(), Value::Object(value));
    }
}

/// The object at `key` of `map`; a missing (or non-object) key is an empty one.
fn child(map: &Map<String, Value>, key: &str) -> Map<String, Value> {
    map.get(key).and_then(Value::as_object).cloned().unwrap_or_default()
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

    /// A model whose own definition says `subagent: true` stays marked unless an explicit `false` is written.
    #[test]
    fn taking_the_mark_off_a_model_that_says_it_itself_writes_false() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        std::fs::write(
            &file,
            json!({"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://acme", "apiKey": "k",
                     "models": [{"id": "m", "subagent": true}]}}})
            .to_string(),
        )
        .unwrap();
        set_subagent(&file, "acme", "m", None).unwrap();
        assert_eq!(
            subagent(&file, "acme", "m"),
            Some(false),
            "an explicit false overrides the model's own true"
        );
    }

    /// Another model of the file that says `subagent: true` does not make clearing this model's override write an
    /// explicit `false`: only a model of that id that says so is kept marked against itself.
    #[test]
    fn clearing_another_model_writes_no_false_because_a_different_model_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        std::fs::write(
            &file,
            json!({"providers": {"acme": {"api": "openai-completions", "baseUrl": "http://acme", "apiKey": "k",
                     "models": [{"id": "other", "subagent": true}]}}})
            .to_string(),
        )
        .unwrap();
        set_subagent(&file, "acme", "m", None).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("\"subagent\":false"), "{text}");
        assert_eq!(subagent(&file, "acme", "m"), None);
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

    /// Sessions mark models at the same time while one reads: every mark stays, and no read sees half a file.
    #[test]
    fn marks_set_at_the_same_time_all_stay() {
        const SESSIONS: usize = 8;
        const MARKS: usize = 20;
        let dir = tempfile::tempdir().unwrap();
        let path = &dir.path().join("models.json");
        set_subagent(path, "first", "m", Some(true)).unwrap();
        let read = || drop(serde_json::from_str::<Value>(&read_whole(path)).expect("a whole file"));
        let mark = |session: usize, mark: usize| {
            set_subagent(path, "p", &format!("{session}-{mark}"), Some(false)).expect("a mark");
        };
        std::thread::scope(|s| {
            s.spawn(move || (0..200).for_each(|_| read()));
            for session in 0..SESSIONS {
                s.spawn(move || (0..MARKS).for_each(|n| mark(session, n)));
            }
        });
        let value: Value = serde_json::from_str(&read_whole(path)).unwrap();
        let marks = value["providers"]["p"]["modelOverrides"].as_object().unwrap();
        assert_eq!(marks.len(), SESSIONS * MARKS);
    }

    #[test]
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
}
