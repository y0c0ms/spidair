//! Where the spidair config file is, and the `subagents` settings in it. The Node launcher (`lib/json.mjs:32-35`,
//! `spidairConfigPath`) reads `SPIDAIR_CONFIG` when it is set and non-empty, else `config/spidair.config.json` of its own
//! repo. The Rust binary is not in that repo, so the nearest equivalent is the first ancestor of the executable that
//! holds `config/spidair.config.json`: the repo the binary was built or installed in. The current directory is not
//! searched.

use std::path::{Path, PathBuf};

use serde_json::Value;
use spidair_types::log_line;

use crate::settings::Settings;

/// The config file name, relative to the repo root (the directory that holds `config/`).
const CONFIG_FILE: &str = "config/spidair.config.json";

/// The config file to read, or `None` when there is none. `env_config` is the value of `SPIDAIR_CONFIG` (`None` when
/// unset or empty) and wins even when that file does not exist (the Node launcher does not fall back either). `exe` is
/// the running binary; its ancestors are searched, nearest first, for `config/spidair.config.json`.
pub fn locate(env_config: Option<&str>, exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = env_config {
        return Some(PathBuf::from(path));
    }
    exe?.ancestors()
        .skip(1)
        .map(|dir| dir.join(CONFIG_FILE))
        .find(|candidate| candidate.is_file())
}

/// The `subagents` namespace of the config file [`locate`] finds. Unset, unreadable, invalid or not an object: the
/// defaults (flat mode, depth limit 1). When the settings come from the searched file rather than `SPIDAIR_CONFIG`,
/// that file is named on stderr (stdout is the rpc protocol).
pub fn settings(env_config: Option<&str>, exe: Option<&Path>) -> Settings {
    let (settings, searched) = settings_found(env_config, exe);
    if let Some(path) = searched {
        log_line(&format!("subagent settings from {}", path.display()));
    }
    settings
}

/// [`settings`] without the notice: also returns the searched file when the settings came from it (the caller says
/// where the notice goes; the interactive mode keeps stderr clean).
pub fn settings_found(env_config: Option<&str>, exe: Option<&Path>) -> (Settings, Option<PathBuf>) {
    let Some(path) = locate(env_config, exe) else {
        return (Settings::default(), None);
    };
    let settings = settings_in(&path);
    let searched = (env_config.is_none() && settings != Settings::default()).then_some(path);
    (settings, searched)
}

fn settings_in(path: &Path) -> Settings {
    namespace(path).map_or_else(Settings::default, |ns| Settings::from_json(&ns))
}

/// The `subagents` namespace of the JSON file at `path`; `None` when it cannot be read or has none.
pub fn namespace(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok())
        .filter(Value::is_object)
        .and_then(|config| config.get("subagents").cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir under `/tmp`. `locate` walks every ancestor of the binary, so a temp dir under TMPDIR (which may
    /// sit inside a checkout that holds `config/spidair.config.json`) would find that repo's file.
    fn scratch() -> tempfile::TempDir {
        let base = if Path::new("/tmp").is_dir() {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let dir = tempfile::Builder::new().prefix("config-file").tempdir_in(base).unwrap();
        assert!(
            !dir.path().ancestors().any(|d| d.join(CONFIG_FILE).is_file()),
            "{} has a config file above it: the no-config cases cannot run from here",
            dir.path().display()
        );
        dir
    }

    /// Writes an empty config file at `root/config/spidair.config.json` and returns the binary path `root/bin/spidair`
    /// beside it.
    fn layout(root: &Path, with_config: bool) -> PathBuf {
        std::fs::create_dir_all(root.join("bin")).unwrap();
        if with_config {
            std::fs::create_dir_all(root.join("config")).unwrap();
            std::fs::write(root.join(CONFIG_FILE), "{}").unwrap();
        }
        root.join("bin").join("spidair")
    }

    #[test]
    fn rule_table_matches_the_node_launcher() {
        let dir = scratch();
        let with = dir.path().join("with");
        let without = dir.path().join("without");
        let exe = layout(&with, true);
        let exe_without = layout(&without, false);
        let cfg = dir.path().join("custom.json");
        let cfg_str = cfg.to_str().unwrap();
        // (case, SPIDAIR_CONFIG, binary, expected file)
        let table: [(&str, Option<&str>, &Path, Option<PathBuf>); 4] = [
            ("env wins over the repo file", Some(cfg_str), &exe, Some(cfg.clone())),
            (
                "env wins even when the file is missing",
                Some(cfg_str),
                &exe_without,
                Some(cfg.clone()),
            ),
            (
                "unset: the repo file next to the binary",
                None,
                &exe,
                Some(with.join(CONFIG_FILE)),
            ),
            ("unset and no repo file: none", None, &exe_without, None),
        ];
        for (case, var, bin, expected) in table {
            assert_eq!(locate(var, Some(bin)), expected, "{case}");
        }
    }

    #[test]
    fn no_executable_path_means_no_search() {
        assert_eq!(locate(None, None), None);
    }

    #[test]
    fn nearest_ancestor_wins_and_the_cwd_is_not_searched() {
        let dir = scratch();
        let outer = layout(dir.path(), true);
        let inner = dir.path().join("engine").join("target").join("debug");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::create_dir_all(dir.path().join("engine/config")).unwrap();
        std::fs::write(dir.path().join("engine/config/spidair.config.json"), "{}").unwrap();
        let exe = inner.join("spidair");
        assert_eq!(
            locate(None, Some(&exe)),
            Some(dir.path().join("engine").join(CONFIG_FILE)),
            "the nearer file"
        );
        assert_eq!(
            locate(None, Some(&outer)),
            Some(dir.path().join(CONFIG_FILE)),
            "the file beside the binary's repo"
        );
    }

    #[test]
    fn settings_come_from_the_subagents_namespace_of_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spidair.config.json");
        std::fs::write(&file, r#"{"subagents": {"mode": "lead", "maxActiveRuns": 2}}"#).unwrap();
        let s = settings_in(&file);
        assert_eq!(s.mode, crate::settings::Mode::Lead);
        assert_eq!(s.max_active_runs, 2);
        assert_eq!(s.depth_limit(), 3);
    }

    #[test]
    fn a_config_file_saved_with_a_byte_order_mark_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spidair.config.json");
        std::fs::write(&file, "\u{feff}{\"subagents\": {\"maxActiveRuns\": 2}}").unwrap();
        assert_eq!(settings_in(&file).max_active_runs, 2);
    }

    #[test]
    fn missing_bad_or_non_object_config_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.json");
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "{not json").unwrap();
        let array = dir.path().join("array.json");
        std::fs::write(&array, r#"[{"subagents": {"mode": "lead"}}]"#).unwrap();
        let no_namespace = dir.path().join("other.json");
        std::fs::write(&no_namespace, r#"{"models": {}}"#).unwrap();
        for path in [missing, bad, array, no_namespace] {
            assert_eq!(settings_in(&path), Settings::default(), "{}", path.display());
        }
    }

    #[test]
    fn env_names_the_config_file_and_unset_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spidair.config.json");
        std::fs::write(&file, r#"{"subagents": {"mode": "lead"}}"#).unwrap();
        let path = file.to_str().unwrap();
        assert_eq!(settings(Some(path), None).depth_limit(), 3);
        assert_eq!(settings(None, None), Settings::default());
    }

    #[test]
    fn lead_mode_is_found_beside_the_binary_without_env() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(
            dir.path().join("config/spidair.config.json"),
            r#"{"subagents": {"mode": "lead"}}"#,
        )
        .unwrap();
        let exe = dir.path().join("bin/spidair");
        assert_eq!(settings(None, Some(&exe)).depth_limit(), 3);
    }

    /// The host says which file the settings came from, but only when the user did not name it and it changed something.
    #[test]
    fn a_searched_file_is_named_only_when_its_settings_differ_from_the_defaults() {
        let dir = scratch();
        let exe = layout(dir.path(), true);
        let file = dir.path().join(CONFIG_FILE);
        assert_eq!(settings_found(None, Some(&exe)), (Settings::default(), None));
        std::fs::write(&file, r#"{"subagents": {"mode": "lead"}}"#).unwrap();
        let (settings, searched) = settings_found(None, Some(&exe));
        assert_eq!(settings.depth_limit(), 3);
        assert_eq!(searched, Some(file.clone()));
        let (settings, searched) = settings_found(file.to_str(), Some(&exe));
        assert_eq!(settings.depth_limit(), 3);
        assert_eq!(searched, None, "SPIDAIR_CONFIG named it");
    }
}
