//! The approval of external provider programs: `trust.json` in the agent dir, Pi's trust format (an object of
//! `true | false | null`), under the key `external-provider:<name>:<JSON array of command + args>`, followed by a hash
//! of `cwd` and `env` when the declaration has them: all of it decides what runs, so a change of any asks again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use spidair_config::ExternalProviderConfig;
use spidair_types::settings_file::{self, FileKind};

/// The store's file name in the agent dir (the same file `/trust` writes).
const FILE: &str = "trust.json";

/// The key of the declaration `cfg`.
pub(crate) fn key_of(cfg: &ExternalProviderConfig) -> String {
    let line = key(&cfg.name, &cfg.command, &cfg.args);
    if cfg.cwd.is_none() && cfg.env.is_empty() {
        return line;
    }
    // A hash: a variable may hold a secret, and `trust.json` is no place for one.
    let rest = serde_json::to_string(&(&cfg.cwd, &cfg.env)).unwrap_or_default();
    format!("{line}:{}", hex(&Sha256::digest(rest)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The first part of the command line that names a file by a path from the folder spidair was started in, when the
/// declaration has no `cwd`: a cloned repository could hold a file of that name, and the approval would cover it.
pub(crate) fn from_the_start_folder(cfg: &ExternalProviderConfig) -> Option<&str> {
    if cfg.cwd.is_some() {
        return None;
    }
    let relative = |part: &str| !part.starts_with('~') && !part.starts_with('-') && !Path::new(part).is_absolute();
    let script = |part: &str| {
        let extension = Path::new(part).extension().and_then(std::ffi::OsStr::to_str);
        extension.is_some_and(|e| ["js", "mjs", "cjs", "ts", "py", "sh", "rb", "pl", "ps1"].contains(&e))
    };
    // A program named without a folder is found on `PATH`.
    let command = Some(cfg.command.as_str()).filter(|c| relative(c) && c.contains(['/', '\\']));
    command.or_else(|| {
        let mut args = cfg.args.iter().map(String::as_str);
        args.find(|a| relative(a) && !a.contains("://") && (script(a) || a.starts_with("./") || a.starts_with("../")))
    })
}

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
        self.decisions(entries)
    }

    /// The entries of the store, each checked to be a decision.
    fn decisions(&self, entries: Map<String, Value>) -> Result<BTreeMap<String, Option<bool>>, String> {
        let shown = self.path.display();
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

    /// Saves `decision` for `key` in the store as the file is now, keeping the other entries.
    pub(crate) fn set(&self, key: &str, decision: bool) -> Result<(), String> {
        settings_file::change_object(&self.path, FileKind::Settings, |data| {
            self.decisions(data.clone())?;
            data.insert(key.to_owned(), Value::Bool(decision));
            Ok(())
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
    fn cwd_and_env_are_part_of_what_was_approved_and_a_secret_is_not_kept() {
        let plain = ExternalProviderConfig {
            name: "fake".into(),
            command: "node".into(),
            args: vec!["/p.mjs".into()],
            ..ExternalProviderConfig::default()
        };
        assert_eq!(
            key_of(&plain),
            key("fake", "node", &plain.args),
            "an approval without them stands"
        );
        let mut with_env = plain.clone();
        with_env
            .env
            .insert("NODE_OPTIONS".into(), "--require /tmp/SECRET.js".into());
        let in_folder = ExternalProviderConfig {
            cwd: Some("/a".into()),
            ..plain.clone()
        };
        let elsewhere = ExternalProviderConfig {
            cwd: Some("/b".into()),
            ..plain.clone()
        };
        let keys = [
            key_of(&plain),
            key_of(&with_env),
            key_of(&in_folder),
            key_of(&elsewhere),
        ];
        for (i, one) in keys.iter().enumerate() {
            assert!(!one.contains("SECRET"), "{one}");
            assert!(keys[i + 1..].iter().all(|other| other != one), "{keys:?}");
        }
        assert_eq!(keys[1].rsplit(':').next().map(str::len), Some(64), "{}", keys[1]);
    }

    #[test]
    fn a_relative_script_needs_a_cwd() {
        let cfg = |command: &str, args: &[&str], cwd: Option<&str>| ExternalProviderConfig {
            command: command.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            cwd: cwd.map(str::to_owned),
            ..ExternalProviderConfig::default()
        };
        let found = |c: &ExternalProviderConfig| from_the_start_folder(c).map(str::to_owned);
        for (command, args, part) in [
            ("node", &["provider.mjs"][..], "provider.mjs"),
            ("node", &["--stack-size=99", "lib/run"][..], ""),
            ("python3", &["./run"][..], "./run"),
            ("python3", &["../x"][..], "../x"),
            ("bin/provider", &[][..], "bin/provider"),
            ("./provider", &[][..], "./provider"),
        ] {
            let expected = (!part.is_empty()).then(|| part.to_owned());
            assert_eq!(found(&cfg(command, args, None)), expected, "{command} {args:?}");
            assert_eq!(found(&cfg(command, args, Some("~/tools"))), None);
        }
        let absolute = if cfg!(windows) { r"C:\opt\p.mjs" } else { "/opt/p.mjs" };
        for (command, args) in [
            ("node", &[absolute, "--model", "a/b"][..]),
            ("~/scr/provider", &["https://x.test/p.js", "~/p.py", "serve"][..]),
            ("provider", &["--script=p.js"][..]),
        ] {
            assert_eq!(found(&cfg(command, args, None)), None, "{command} {args:?}");
        }
        // Without a drive letter Windows takes the file from the drive spidair was started on.
        let no_drive = cfg("node", &["/opt/p.mjs"], None);
        assert_eq!(found(&no_drive), cfg!(windows).then(|| "/opt/p.mjs".to_owned()));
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
        let value: Map<String, Value> = serde_json::from_str(&text).unwrap();
        let keys: Vec<&String> = value.keys().collect();
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
        assert_eq!(value["/work/z"], Value::Bool(true));
        assert_eq!(value["/work/a"], Value::Null);
        assert_eq!(value["/work/m"], Value::Bool(false));
        assert_eq!(value["external-provider:b:[\"x\"]"], Value::Bool(false));
        assert_eq!(
            std::fs::read_dir(d.path()).unwrap().count(),
            2,
            "the store and its lock"
        );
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
