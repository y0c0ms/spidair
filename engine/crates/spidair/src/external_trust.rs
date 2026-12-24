//! The approval of external provider programs: `trust.json` in the agent dir, Pi's trust format (an object of
//! `true | false | null`), under the key `external-provider:<name>:<JSON array of command + args>`. A changed command
//! or argument list is another key, so it asks again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The store's file name in the agent dir (the same file `/trust` writes).
const FILE: &str = "trust.json";

/// The key of provider `name` running `command` with `args`.
pub(crate) fn key(name: &str, command: &str, args: &[String]) -> String {
    let mut line = vec![command.to_owned()];
    line.extend(args.iter().cloned());
    let line = serde_json::to_string(&line).unwrap_or_default();
    format!("external-provider:{name}:{line}")
}

/// `trust.json` of one agent dir.
pub(crate) struct Store {
    path: PathBuf,
}

impl Store {
    pub(crate) fn new(agent_dir: &Path) -> Self {
        Self {
            path: agent_dir.join(FILE),
        }
    }

    /// Every entry (`None` for a null one). A missing file is empty; a file that is not Pi's format is an error.
    fn read(&self) -> Result<BTreeMap<String, Option<bool>>, String> {
        let shown = self.path.display();
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(format!("cannot read {shown}: {e}")),
        };
        let Ok(Value::Object(entries)) = serde_json::from_str(text.trim_start_matches('\u{feff}')) else {
            return Err(format!(
                "{shown} is not a trust store (expected an object of true/false/null)"
            ));
        };
        let mut data = BTreeMap::new();
        for (key, value) in entries {
            data.insert(
                key.clone(),
                match value {
                    Value::Bool(b) => Some(b),
                    Value::Null => None,
                    _ => return Err(format!("{shown}: the value of \"{key}\" must be true, false or null")),
                },
            );
        }
        Ok(data)
    }

    /// The saved decision for `key`; `None` when there is none.
    pub(crate) fn get(&self, key: &str) -> Result<Option<bool>, String> {
        Ok(self.read()?.get(key).copied().flatten())
    }

    /// Saves `decision` for `key`, keeping the other entries (sorted keys, trailing newline, temp file and rename).
    pub(crate) fn set(&self, key: &str, decision: bool) -> Result<(), String> {
        let mut data = self.read()?;
        data.insert(key.to_owned(), Some(decision));
        let mut text = serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?;
        text.push('\n');
        let shown = self.path.display();
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot write {shown}: {e}"))?;
        }
        let tmp = self.path.with_extension(format!("json.tmp{}", std::process::id()));
        std::fs::write(&tmp, text)
            .and_then(|()| std::fs::rename(&tmp, &self.path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("cannot write {shown}: {e}")
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn key_has_the_name_and_the_json_array() {
        assert_eq!(
            key("fake", "node", &["a b.mjs".into()]),
            r#"external-provider:fake:["node","a b.mjs"]"#
        );
    }

    #[test]
    fn a_changed_command_or_argument_is_a_new_key() {
        let a = key("fake", "node", &["x".into()]);
        assert_ne!(a, key("fake", "node", &["y".into()]));
        assert_ne!(a, key("fake", "bun", &["x".into()]));
        let d = dir();
        let store = Store::new(d.path());
        store.set(&a, true).unwrap();
        assert_eq!(store.get(&a).unwrap(), Some(true));
        assert_eq!(store.get(&key("fake", "node", &["y".into()])).unwrap(), None);
    }

    #[test]
    fn writes_sorted_keys_with_a_newline_and_keeps_other_entries() {
        let d = dir();
        std::fs::write(
            d.path().join("trust.json"),
            r#"{"/work/z":true,"/work/a":null,"/work/m":false}"#,
        )
        .unwrap();
        let store = Store::new(d.path());
        store.set("external-provider:b:[\"x\"]", false).unwrap();
        store.set("external-provider:a:[\"x\"]", true).unwrap();
        let text = std::fs::read_to_string(d.path().join("trust.json")).unwrap();
        assert!(text.ends_with("}\n"));
        let value: serde_json::Map<String, Value> = serde_json::from_str(&text).unwrap();
        let keys: Vec<&String> = value.keys().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        assert_eq!(value["/work/z"], Value::Bool(true));
        assert_eq!(value["/work/a"], Value::Null);
        assert_eq!(value["/work/m"], Value::Bool(false));
        assert_eq!(value["external-provider:b:[\"x\"]"], Value::Bool(false));
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "no temp file is left");
    }

    #[test]
    fn a_file_that_is_not_pi_s_format_is_refused_and_left_alone() {
        let d = dir();
        let path = d.path().join("trust.json");
        for bad in ["[1,2]", "not json", r#"{"k":"yes"}"#] {
            std::fs::write(&path, bad).unwrap();
            let store = Store::new(d.path());
            assert!(store.get("k").is_err(), "{bad}");
            assert!(store.set("k", true).is_err(), "{bad}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }

    /// A folder in place of the file: a saved refusal may be there unseen, so it must not read as "never asked".
    #[test]
    fn a_store_that_cannot_be_read_is_an_error_and_not_an_empty_one() {
        let d = dir();
        std::fs::create_dir(d.path().join("trust.json")).unwrap();
        let err = Store::new(d.path()).get("k").unwrap_err();
        assert!(err.starts_with("cannot read ") && err.contains("trust.json"), "{err}");
    }

    #[test]
    fn a_missing_file_has_no_decision() {
        let d = dir();
        assert_eq!(Store::new(d.path()).get("k").unwrap(), None);
    }
}
