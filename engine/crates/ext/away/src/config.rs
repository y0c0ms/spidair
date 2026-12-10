//! The `away` config namespace: `_shared/config.ts` `loadConfig` and away's `readAwayConfig`, read with `std::fs` from the
//! same files (`SPIDAIR_CONFIG` or `~/.config/spidair/config.json`, then `SPIDAIR_USER_SETTINGS` or
//! `~/.config/spidair/user-settings.json`; the user layer wins per key). Values are never printed or logged.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::logic::{DEFAULT_STALL_MINUTES, js_number};

pub(crate) const AWAY_NAMESPACE: &str = "away";

/// The resolved `AwayConfig` (index.ts).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AwayConfig {
    pub(crate) stall_minutes: f64,
    /// Repos whose branch heads count as progress. Empty: the session's working directory.
    pub(crate) watch_repos: Vec<String>,
    /// Directories whose newest file mtime counts as progress.
    pub(crate) watch_paths: Vec<String>,
    /// pi-subagents' run folders. `None`: the default run folders, where they exist.
    pub(crate) watch_subagent_dirs: Option<Vec<String>>,
}

impl Default for AwayConfig {
    fn default() -> Self {
        Self {
            stall_minutes: DEFAULT_STALL_MINUTES,
            watch_repos: Vec::new(),
            watch_paths: Vec::new(),
            watch_subagent_dirs: None,
        }
    }
}

/// The raw keys as the files spell them. Serde fills a missing key with its default (the TypeScript defaults).
#[derive(Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RawAway {
    stall_minutes: Value,
    watch_repos: Value,
    watch_paths: Value,
    watch_subagent_dirs: Value,
}

impl Default for RawAway {
    fn default() -> Self {
        Self {
            stall_minutes: json!(DEFAULT_STALL_MINUTES),
            watch_repos: json!([]),
            watch_paths: json!([]),
            watch_subagent_dirs: Value::Null,
        }
    }
}

/// The two files `readAwayConfig()` reads, and the stamp (mtime and length) each had when they were last read. The
/// watchdog looks at the stamps on each tick and reads the files again only when one moved, so a path added to the
/// config during a session counts from the next tick.
#[derive(Debug, Clone)]
pub(crate) struct ConfigFiles {
    /// The repo config, then the user settings (the user layer wins per key).
    paths: [PathBuf; 2],
    stamps: [Option<(SystemTime, u64)>; 2],
}

impl ConfigFiles {
    /// The two files of this environment (`configPath()`, `userConfigPath()`). Nothing is read yet.
    pub(crate) fn from_env() -> Self {
        Self::at(config_path(), user_config_path())
    }

    /// The two files at `config` and `user`. Nothing is read yet.
    pub(crate) fn at(config: PathBuf, user: PathBuf) -> Self {
        Self {
            paths: [config, user],
            stamps: [None, None],
        }
    }

    /// `readAwayConfig()` from the files. The stamps are taken first, so a write during the read is seen by the next look.
    pub(crate) fn read(&mut self) -> AwayConfig {
        self.stamps = self.current_stamps();
        read_away_config(&self.paths)
    }

    /// The config as the files say now, when one of them changed since the last read. `None` when neither did.
    pub(crate) fn reread_if_changed(&mut self) -> Option<AwayConfig> {
        (self.current_stamps() != self.stamps).then(|| self.read())
    }

    fn current_stamps(&self) -> [Option<(SystemTime, u64)>; 2] {
        self.paths.each_ref().map(|path| {
            let meta = fs::metadata(path).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        })
    }
}

/// `readAwayConfig()`: defaults, then the repo config, then the user settings. Missing or invalid files count as empty.
fn read_away_config(paths: &[PathBuf; 2]) -> AwayConfig {
    let mut merged = Map::new();
    merged.insert("stallMinutes".into(), json!(DEFAULT_STALL_MINUTES));
    merged.insert("watchRepos".into(), json!([]));
    merged.insert("watchPaths".into(), json!([]));
    for layer in paths.iter().map(|path| namespace_in(path, AWAY_NAMESPACE)) {
        merged.extend(layer);
    }
    let raw: RawAway = serde_json::from_value(Value::Object(merged)).unwrap_or_default();
    let minutes = js_number(&raw.stall_minutes);
    AwayConfig {
        stall_minutes: if minutes.is_finite() && minutes > 0.0 {
            minutes
        } else {
            DEFAULT_STALL_MINUTES
        },
        watch_repos: string_list(&raw.watch_repos),
        watch_paths: string_list(&raw.watch_paths),
        watch_subagent_dirs: raw
            .watch_subagent_dirs
            .as_array()
            .map(|_| string_list(&raw.watch_subagent_dirs)),
    }
}

/// `configPath()` in _shared/config.ts.
fn config_path() -> PathBuf {
    match env::var_os("SPIDAIR_CONFIG") {
        Some(path) => PathBuf::from(path),
        None => home().join(".config").join("spidair").join("config.json"),
    }
}

/// `userConfigPath()` in _shared/config.ts. Under a Node test (`NODE_TEST_CONTEXT`) the user file is a tmp path.
fn user_config_path() -> PathBuf {
    if let Some(path) = env::var_os("SPIDAIR_USER_SETTINGS") {
        return PathBuf::from(path);
    }
    if env::var_os("NODE_TEST_CONTEXT").is_some() {
        return env::temp_dir().join("spidair-tests-no-user-settings.json");
    }
    home().join(".config").join("spidair").join("user-settings.json")
}

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The namespace object of one file, or an empty map when the file is missing, not JSON, or the namespace is not an object.
fn namespace_in(path: &Path, namespace: &str) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Map::new();
    };
    let Ok(all) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    match all.get(namespace) {
        Some(Value::Object(mine)) => mine.clone(),
        _ => Map::new(),
    }
}

/// `stringList`: the non-blank strings of an array, unchanged. Anything else is empty.
fn string_list(v: &Value) -> Vec<String> {
    match v.as_array() {
        Some(items) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .collect(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_stall_time_must_be_positive_else_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let none = dir.path().join("missing.json");
        for (value, expect) in [
            ("5", 5.0),
            ("0", DEFAULT_STALL_MINUTES),
            ("-2", DEFAULT_STALL_MINUTES),
            ("\"x\"", DEFAULT_STALL_MINUTES),
        ] {
            let text = format!(r#"{{"away": {{"stallMinutes": {value}}}}}"#);
            let repo = write(&dir, "repo.json", &text);
            assert_eq!(
                read_away_config(&[repo, none.clone()]).stall_minutes,
                expect,
                "stallMinutes {value}"
            );
        }
    }

    #[test]
    fn the_user_settings_override_the_repo_config() {
        let dir = tempfile::tempdir().unwrap();
        let repo = write(&dir, "repo.json", r#"{"away": {"stallMinutes": 5}}"#);
        let user = write(&dir, "user.json", r#"{"away": {"stallMinutes": 9}}"#);
        assert_eq!(read_away_config(&[repo, user]).stall_minutes, 9.0);
    }

    #[test]
    fn home_is_the_home_variable_and_the_settings_live_under_it() {
        let expected_home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        assert_eq!(home(), expected_home);
        let dir = expected_home.join(".config").join("spidair");
        if env::var_os("SPIDAIR_CONFIG").is_none() {
            assert_eq!(config_path(), dir.join("config.json"));
        }
        if env::var_os("SPIDAIR_USER_SETTINGS").is_none() && env::var_os("NODE_TEST_CONTEXT").is_none() {
            assert_eq!(user_config_path(), dir.join("user-settings.json"));
        }
    }
}
