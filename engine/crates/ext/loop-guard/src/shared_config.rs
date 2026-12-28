//! Module `shared_config` of `loop-guard`: port of `extensions/_shared/config.ts` (`configPath`, `userConfigPath`,
//! `namespaceIn`, `loadConfig`).
//!
//! Two JSON layers: the repo config, then the user settings, the user layer winning per key. A missing file, bad JSON,
//! or a namespace that is not an object gives no keys. Values are never printed or logged.
//! HOST-READ: `read_namespace` reads the process environment and the two files; the other functions take the
//! environment as an argument so the rules are testable.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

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
}
