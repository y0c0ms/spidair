//! The `paste-file` settings of the interactive App: `settings.json`'s `paste-file` block and the session's
//! `attachments` folder. Kept out of `interactive.rs`, which is at its size budget.

use std::path::{Path, PathBuf};

use spidair_tui::app::App;
use spidair_tui::paste_file::PasteFileConfig;

use crate::config::Config;

/// The App with the `paste-file` settings of `config` and the attachments folder of the session of `cwd`.
pub(crate) fn apply(app: App, config: &Config, cwd: &Path) -> App {
    let (cfg, attachments) = settings(config, cwd);
    app.with_paste_file(cfg, attachments)
}

/// The `paste-file` settings and the attachments folder of the session of `cwd` (`<sessions dir>/attachments`; `None`
/// when the sessions dir cannot be resolved, so a save fails and the prompt is sent inline).
fn settings(config: &Config, cwd: &Path) -> (PasteFileConfig, Option<PathBuf>) {
    let cfg = PasteFileConfig::from_json(&config.settings().paste_file);
    let attachments = config.sessions_dir(cwd).ok().map(|dir| attachments_of(&dir));
    (cfg, attachments)
}

/// The attachments folder of a session directory: where the pasted blocks of its sessions are saved.
pub(crate) fn attachments_of(sessions_dir: &Path) -> PathBuf {
    sessions_dir.join("attachments")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use spidair_tui::paste_file::PasteFileConfig;

    use super::settings;
    use crate::config::{AgentDir, Config, Env};

    /// The config of an agent dir with `settings` written to its `settings.json` (no env overrides).
    fn config_with_settings(settings: Option<&str>) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(text) = settings {
            std::fs::write(dir.path().join("settings.json"), text).unwrap();
        }
        let config = Config::load(AgentDir::new(dir.path()), Env::fixed(Vec::<(String, String)>::new())).unwrap();
        (dir, config)
    }

    #[test]
    fn paste_file_settings_default_without_settings() {
        let (_dir, config) = config_with_settings(None);
        let cwd = Path::new("/work/project");
        let (cfg, attachments) = settings(&config, cwd);
        assert_eq!(cfg, PasteFileConfig::default());
        assert_eq!(attachments, Some(config.sessions_dir(cwd).unwrap().join("attachments")));
    }

    #[test]
    fn paste_file_settings_read_from_settings_json() {
        let (_dir, config) = config_with_settings(Some(r#"{"paste-file": {"minLines": 12, "ask": false}}"#));
        let (cfg, _) = settings(&config, Path::new("/work/project"));
        assert_eq!(
            cfg,
            PasteFileConfig {
                enabled: true,
                min_lines: 12,
                ask: false,
            }
        );
    }
}
