//! Config loader. Port of `extensions/_shared/config.ts` (`configPath`, `userConfigPath`, `namespaceIn`, `loadConfig`).
//!
//! Two JSON layers, each read once per call: the repo config, then the user settings. The user layer wins per key.
//! A missing file, bad JSON, or a namespace that is not an object gives no keys. Values are never printed or logged.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use serde_json::{Map, Value};

/// Reads one environment variable. Injected so the path rules can be tested without touching the process env.
pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// `os.tmpdir()` on POSIX: TMPDIR, TMP, TEMP, then /tmp; a trailing slash is dropped.
fn tmpdir(env: Env<'_>) -> PathBuf {
    let raw = ["TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .find_map(|key| env(key).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| OsString::from("/tmp"));
    let text: String = raw.to_string_lossy().into_owned();
    let trimmed: &str = if text.len() > 1 {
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

/// The repo config: $`SPIDAIR_CONFIG`, else ~/.config/spidair/config.json.
pub(crate) fn config_path(env: Env<'_>) -> Option<PathBuf> {
    match env("SPIDAIR_CONFIG") {
        Some(path) => Some(PathBuf::from(path)),
        None => homedir(env).map(|home| home.join(".config").join("spidair").join("config.json")),
    }
}

/// The user settings: $`SPIDAIR_USER_SETTINGS`; under node --test (`NODE_TEST_CONTEXT`) a file in the temp dir that
/// never exists; else ~/.config/spidair/user-settings.json.
pub(crate) fn user_config_path(env: Env<'_>) -> Option<PathBuf> {
    if let Some(path) = env("SPIDAIR_USER_SETTINGS").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    if env("NODE_TEST_CONTEXT").is_some_and(|v| !v.is_empty()) {
        return Some(tmpdir(env).join("spidair-tests-no-user-settings.json"));
    }
    homedir(env).map(|home| home.join(".config").join("spidair").join("user-settings.json"))
}

/// The namespace object in one file, or an empty map when the file is missing, not JSON, or the namespace is not an object.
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

/// The keys of `namespace` from both layers, the user layer winning per key. Keys not in a layer are absent; the
/// caller applies its defaults for them.
pub(crate) fn read_namespace_with(namespace: &str, env: Env<'_>) -> Map<String, Value> {
    let mut merged = namespace_in(config_path(env), namespace);
    merged.extend(namespace_in(user_config_path(env), namespace));
    merged
}

/// Reads `namespace` from the process environment's config paths.
pub(crate) fn read_namespace(namespace: &str) -> Map<String, Value> {
    // HOST-READ: process environment (SPIDAIR_CONFIG, SPIDAIR_USER_SETTINGS, NODE_TEST_CONTEXT, HOME, TMPDIR) and the
    // two config files. The engine has no config API in Cx yet.
    read_namespace_with(namespace, &|key| env::var_os(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect()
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
    fn the_user_layer_wins_per_key_and_bad_files_give_nothing() {
        let dir = env::temp_dir().join(format!("tg-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let repo = dir.join("repo.json");
        let user = dir.join("user.json");
        fs::write(
            &repo,
            r#"{"thinking-guard":{"maxInterventions":3,"enabled":true},"other":{}}"#,
        )
        .expect("write");
        fs::write(&user, r#"{"thinking-guard":{"enabled":false}}"#).expect("write");
        let vars = env_of(&[
            ("SPIDAIR_CONFIG", repo.to_str().expect("utf8")),
            ("SPIDAIR_USER_SETTINGS", user.to_str().expect("utf8")),
        ]);
        let merged = read_namespace_with("thinking-guard", &|k| vars.get(k).cloned());
        assert_eq!(merged.get("maxInterventions"), Some(&Value::from(3)));
        assert_eq!(merged.get("enabled"), Some(&Value::Bool(false)));

        fs::write(&user, "not json").expect("write");
        let merged = read_namespace_with("thinking-guard", &|k| vars.get(k).cloned());
        assert_eq!(merged.get("enabled"), Some(&Value::Bool(true)));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tmpdir_tests {
    use super::*;
    use std::collections::HashMap;

    fn vars_of(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), OsString::from(v)))
            .collect()
    }

    #[test]
    fn tmpdir_is_the_first_set_variable_without_a_trailing_slash() {
        let vars = vars_of(&[("TMP", "/t/"), ("TEMP", "/e")]);
        let get = |k: &str| vars.get(k).cloned();
        assert_eq!(
            tmpdir(&get).to_str(),
            Some("/t"),
            "PathBuf equality ignores a slash, so compare the text"
        );
        let empty = vars_of(&[("TMPDIR", ""), ("TEMP", "/e")]);
        let get = |k: &str| empty.get(k).cloned();
        assert_eq!(tmpdir(&get), PathBuf::from("/e"), "an empty variable is not set");
        let root = vars_of(&[("TMPDIR", "/")]);
        let get = |k: &str| root.get(k).cloned();
        assert_eq!(tmpdir(&get), PathBuf::from("/"), "a lone slash is kept");
        let nothing = vars_of(&[]);
        let get = |k: &str| nothing.get(k).cloned();
        assert_eq!(tmpdir(&get), PathBuf::from("/tmp"));
    }

    #[test]
    fn read_namespace_reads_the_namespace_of_the_repo_config() {
        let dir = env::temp_dir().join(format!("tg-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, r#"{"thinking-guard": {"enabled": false}}"#).unwrap();
        let vars = vars_of(&[("SPIDAIR_CONFIG", path.to_str().unwrap())]);
        let get = |k: &str| vars.get(k).cloned();
        let namespace = read_namespace_with("thinking-guard", &get);
        assert_eq!(namespace.get("enabled"), Some(&Value::Bool(false)));
    }
}
