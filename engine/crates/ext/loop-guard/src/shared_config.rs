//! Module `shared_config` of `loop-guard`: port of `extensions/_shared/config.ts` (`configPath`, `userConfigPath`,
//! `namespaceIn`, `loadConfig`, `saveConfigValue`).
//!
//! Two JSON layers: the repo config, then the user settings, the user layer winning per key. A missing file, bad JSON,
//! or a namespace that is not an object gives no keys. Values are never printed or logged.
//! HOST-READ: `read_namespace` reads the process environment and the two files; the other functions take the
//! environment as an argument so the rules are testable.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

/// Reads one environment variable. Injected so the path rules can be tested without the process environment.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// The temp directory of Node's `os.tmpdir()` on POSIX: TMPDIR, TMP, TEMP, then /tmp; a trailing slash is dropped.
fn tmpdir(env: Env<'_>) -> PathBuf {
    let raw = ["TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .find_map(|key| env(key).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| OsString::from("/tmp"));
    let text = raw.to_string_lossy().into_owned();
    let trimmed = if text.len() > 1 {
        text.strip_suffix('/').unwrap_or(&text)
    } else {
        &text
    };
    PathBuf::from(trimmed)
}

/// `os.homedir()` on POSIX is $HOME. None when it is unset (the layer then reads as empty; see the README).
fn homedir(env: Env<'_>) -> Option<PathBuf> {
    env("HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `configPath()`: $`SPIDAIR_CONFIG` (even when empty, as `??` keeps it), else ~/.config/spidair/config.json.
pub fn config_path(env: Env<'_>) -> Option<PathBuf> {
    match env("SPIDAIR_CONFIG") {
        Some(path) => Some(PathBuf::from(path)),
        None => homedir(env).map(|home| home.join(".config").join("spidair").join("config.json")),
    }
}

/// `userConfigPath()`: $`SPIDAIR_USER_SETTINGS` when set; under node --test (`NODE_TEST_CONTEXT`) a file in the temp
/// dir that never exists; else ~/.config/spidair/user-settings.json.
pub fn user_config_path(env: Env<'_>) -> Option<PathBuf> {
    if let Some(path) = env("SPIDAIR_USER_SETTINGS").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if env("NODE_TEST_CONTEXT").is_some_and(|v| !v.is_empty()) {
        return Some(tmpdir(env).join("spidair-tests-no-user-settings.json"));
    }
    homedir(env).map(|home| home.join(".config").join("spidair").join("user-settings.json"))
}

/// `namespaceIn(path, namespace)`: the namespace object in one file, or an empty map when the file is missing, not
/// JSON, or the namespace is not an object.
fn namespace_in(path: Option<PathBuf>, namespace: &str) -> Map<String, Value> {
    let Some(path) = path else {
        return Map::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(all)) => match all.get(namespace) {
            Some(Value::Object(mine)) => mine.clone(),
            _ => Map::new(),
        },
        _ => Map::new(),
    }
}

/// `loadConfig(namespace, defaults)` without the defaults: the keys of `namespace` from both layers, the user layer
/// winning per key. A key in neither layer is absent; the caller applies its defaults.
pub fn load_config_with(namespace: &str, env: Env<'_>) -> Map<String, Value> {
    let mut merged = namespace_in(config_path(env), namespace);
    merged.extend(namespace_in(user_config_path(env), namespace));
    merged
}

/// The namespace read from the process environment's config paths.
pub fn read_namespace(namespace: &str) -> Map<String, Value> {
    // HOST-READ: process environment (SPIDAIR_CONFIG, SPIDAIR_USER_SETTINGS, NODE_TEST_CONTEXT, HOME, TMPDIR) and the
    // two config files. The engine has no config API in Cx yet.
    load_config_with(namespace, &|key| env::var_os(key))
}

/// `saveConfigValue(namespace, key, value, path)`: sets one key in one namespace and keeps everything else. A file that
/// exists but is not a JSON object is an error and is never overwritten. The write is a temp file, then a rename.
pub fn save_config_value(namespace: &str, key: &str, value: Value, path: &Path) -> io::Result<()> {
    let mut all = match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => return Err(io::Error::other("config is not an object")),
        },
        Err(_) => Map::new(),
    };
    let mut mine = match all.get(namespace) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    mine.insert(key.to_string(), value);
    all.insert(namespace.to_string(), Value::Object(mine));
    let text = serde_json::to_string_pretty(&Value::Object(all)).map_err(io::Error::other)?;
    write_atomic(path, &format!("{text}\n"))
}

/// `writeFileAtomic` of lib/atomic.mjs: a temp file beside the target, then a rename over it. The temp name is the process id
/// and a counter, so two writers of one file (two threads here) never share a temp file.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("lg-config-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn paths_follow_the_node_rules() {
        let vars = env_of(&[("HOME", "/h")]);
        let get = |k: &str| vars.get(k).cloned();
        assert_eq!(config_path(&get), Some(PathBuf::from("/h/.config/spidair/config.json")));
        assert_eq!(
            user_config_path(&get),
            Some(PathBuf::from("/h/.config/spidair/user-settings.json"))
        );

        let vars = env_of(&[
            ("SPIDAIR_CONFIG", ""),
            ("SPIDAIR_USER_SETTINGS", "/u.json"),
            ("HOME", "/h"),
        ]);
        let get = |k: &str| vars.get(k).cloned();
        assert_eq!(config_path(&get), Some(PathBuf::from("")));
        assert_eq!(user_config_path(&get), Some(PathBuf::from("/u.json")));

        let vars = env_of(&[("NODE_TEST_CONTEXT", "1"), ("TMPDIR", "/t/"), ("HOME", "/h")]);
        let get = |k: &str| vars.get(k).cloned();
        assert_eq!(
            user_config_path(&get),
            Some(PathBuf::from("/t/spidair-tests-no-user-settings.json"))
        );
    }

    #[test]
    fn missing_home_and_empty_variables_give_no_paths() {
        let none = env_of(&[]);
        let get = |k: &str| none.get(k).cloned();
        assert_eq!(config_path(&get), None);
        assert_eq!(user_config_path(&get), None);
        assert_eq!(tmpdir(&get), PathBuf::from("/tmp"));
        let empty_tmp = env_of(&[("TMPDIR", ""), ("TMP", "/tp")]);
        let get = |k: &str| empty_tmp.get(k).cloned();
        assert_eq!(tmpdir(&get), PathBuf::from("/tp"));
        let slash = env_of(&[("TMPDIR", "/")]);
        let get = |k: &str| slash.get(k).cloned();
        assert_eq!(tmpdir(&get), PathBuf::from("/"));
    }

    #[test]
    fn the_user_layer_wins_per_key_and_bad_files_give_nothing() {
        let dir = scratch("layers");
        let repo = dir.join("repo.json");
        let user = dir.join("user.json");
        fs::write(&repo, r#"{"loop-guard":{"observeAt":3,"enabled":true},"other":{}}"#).expect("write");
        fs::write(&user, r#"{"loop-guard":{"enabled":false}}"#).expect("write");
        let vars = env_of(&[
            ("SPIDAIR_CONFIG", repo.to_str().expect("utf8")),
            ("SPIDAIR_USER_SETTINGS", user.to_str().expect("utf8")),
        ]);
        let merged = load_config_with("loop-guard", &|k| vars.get(k).cloned());
        assert_eq!(merged.get("observeAt"), Some(&Value::from(3)));
        assert_eq!(merged.get("enabled"), Some(&Value::Bool(false)));

        fs::write(&user, "not json").expect("write");
        let merged = load_config_with("loop-guard", &|k| vars.get(k).cloned());
        assert_eq!(merged.get("enabled"), Some(&Value::Bool(true)));

        fs::write(&user, r#"{"loop-guard":[1]}"#).expect("write");
        let merged = load_config_with("loop-guard", &|k| vars.get(k).cloned());
        assert_eq!(merged.get("observeAt"), Some(&Value::from(3)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_keeps_other_keys_and_refuses_a_file_that_is_not_an_object() {
        let dir = scratch("save");
        let path = dir.join("config.json");
        fs::write(&path, r#"{"loop-guard":{"observeAt":3},"other":1}"#).expect("write");
        save_config_value("loop-guard", "steerAt", Value::from(4), &path).expect("saved");
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(saved["loop-guard"]["observeAt"], Value::from(3));
        assert_eq!(saved["loop-guard"]["steerAt"], Value::from(4));
        assert_eq!(saved["other"], Value::from(1));

        // A new file is created, and a non-object namespace is replaced by an object.
        let fresh = dir.join("fresh.json");
        save_config_value("loop-guard", "enabled", Value::Bool(false), &fresh).expect("created");
        assert_eq!(
            namespace_in(Some(fresh), "loop-guard").get("enabled"),
            Some(&Value::Bool(false))
        );
        fs::write(&path, r#"{"loop-guard":"text"}"#).expect("write");
        save_config_value("loop-guard", "steerAt", Value::from(5), &path).expect("saved");
        assert_eq!(
            namespace_in(Some(path.clone()), "loop-guard").get("steerAt"),
            Some(&Value::from(5))
        );

        fs::write(&path, "[1, 2]").expect("write");
        assert!(save_config_value("loop-guard", "steerAt", Value::from(1), &path).is_err());
        assert_eq!(fs::read_to_string(&path).expect("read"), "[1, 2]");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_that_cannot_be_read_gives_no_keys() {
        let none = env_of(&[]);
        assert!(load_config_with("loop-guard", &|k| none.get(k).cloned()).is_empty());
        // A directory is not a file: reading it fails, and the layer reads as empty.
        let dir = scratch("unreadable");
        let vars = env_of(&[
            ("SPIDAIR_CONFIG", dir.to_str().expect("utf8")),
            ("SPIDAIR_USER_SETTINGS", "/nonexistent/u.json"),
        ]);
        assert!(load_config_with("loop-guard", &|k| vars.get(k).cloned()).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_into_a_missing_directory_is_an_error() {
        let dir = scratch("missing-dir");
        let path = dir.join("no-such-dir").join("config.json");
        assert!(save_config_value("loop-guard", "enabled", Value::Bool(true), &path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_reports_a_failed_rename_and_removes_the_temp_file() {
        let dir = scratch("rename");
        // The target is a directory: the rename over it fails, and the temp file must not be left behind.
        let target = dir.join("target");
        fs::create_dir_all(&target).expect("dir");
        let result = write_atomic(&target, "text");
        assert!(result.is_err());
        let leftovers = fs::read_dir(&dir).expect("read dir").count();
        assert_eq!(leftovers, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_writes_of_one_shared_config_all_land() {
        let dir = env::temp_dir().join(format!("loop-guard-race-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared.json");
        let write = |t: usize, i: usize| {
            write_atomic(&path, &format!("{t}-{i}")).expect("a concurrent write");
        };
        std::thread::scope(|s| {
            let write = &write;
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
        let _ = fs::remove_dir_all(&dir);
    }
}
