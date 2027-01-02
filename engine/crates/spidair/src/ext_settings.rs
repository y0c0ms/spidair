//! Hands each extension its `nativeExtensions.settings` object: at start, and again when `settings.json` changes it,
//! whoever wrote it (the Settings tab, `spidair ext settings`, an editor).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use spidair_extmgr::ExtConfig;

/// The settings file of a run and what each extension was last given from it.
pub(crate) struct SettingsFeed {
    path: PathBuf,
    /// Whether the file has been looked at.
    read: bool,
    /// Its modification time and length then; `None` when there was no file.
    stamp: Option<(SystemTime, u64)>,
    given: BTreeMap<String, Value>,
}

impl SettingsFeed {
    pub(crate) fn new(agent_dir: &Path) -> Self {
        Self {
            path: agent_dir.join("settings.json"),
            read: false,
            stamp: None,
            given: BTreeMap::new(),
        }
    }

    /// The `(extension, settings)` to hand over now, out of `names`: all of them the first time, later those whose
    /// object changed. Each is the saved object, unchecked, as the built-ins' constructors get it (`ext doctor`
    /// checks it). After the start, a file that is gone or does not
    /// read as JSON changes nothing.
    pub(crate) fn changes<'a>(&mut self, names: impl Iterator<Item = &'a str>) -> Vec<(String, Value)> {
        let stamp = fs::metadata(&self.path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let first = !self.read;
        if !first && (stamp.is_none() || self.stamp == stamp) {
            return Vec::new();
        }
        self.read = true;
        self.stamp = stamp;
        let config = match read_config(&self.path) {
            Some(config) => config,
            None if first => ExtConfig::default(),
            None => return Vec::new(),
        };
        let mut changes = Vec::new();
        for name in names {
            let settings = Value::Object(config.settings.get(name).cloned().unwrap_or_default());
            if self.given.get(name) != Some(&settings) {
                self.given.insert(name.to_owned(), settings.clone());
                changes.push((name.to_owned(), settings));
            }
        }
        changes
    }
}

/// The config of the settings file at `path` (a missing file is an empty one); `None` when it does not read.
fn read_config(path: &Path) -> Option<ExtConfig> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(ExtConfig::default()),
        Err(_) => return None,
    };
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    ExtConfig::from_settings_value(&value).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const KEEPS: &[&str] = &["keeps"];

    #[test]
    fn a_missing_file_gives_every_extension_empty_settings_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let mut feed = SettingsFeed::new(dir.path());
        assert_eq!(feed.changes(KEEPS.iter().copied()), [("keeps".to_owned(), json!({}))]);
        assert_eq!(feed.changes(KEEPS.iter().copied()), Vec::new());
    }

    #[test]
    fn a_file_that_does_not_read_at_start_gives_every_extension_empty_settings() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), "{ half").unwrap();
        let mut feed = SettingsFeed::new(dir.path());
        assert_eq!(feed.changes(KEEPS.iter().copied()), [("keeps".to_owned(), json!({}))]);
    }

    #[test]
    fn a_file_that_stops_reading_changes_nothing_after_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"nativeExtensions": {"settings": {"keeps": {"n": 1}}}}"#).unwrap();
        let mut feed = SettingsFeed::new(dir.path());
        assert_eq!(feed.changes(KEEPS.iter().copied()).len(), 1);
        fs::write(&path, "{ half").unwrap();
        assert_eq!(feed.changes(KEEPS.iter().copied()), Vec::new());
    }

    #[test]
    fn a_missing_file_reads_as_empty_and_an_unreadable_one_does_not_read() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_config(&dir.path().join("settings.json")),
            Some(ExtConfig::default())
        );
        assert_eq!(read_config(dir.path()), None, "a directory is not a settings file");
    }
}
