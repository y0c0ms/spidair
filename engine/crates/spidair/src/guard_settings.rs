//! Where the secret guard's settings are, and the Settings row that shows what is in force. They are the `secret-guard`
//! namespace of the config file `icon_mode::config_file` names (the repo's defaults) and of the user settings file, which
//! wins. `spidair_guard::GuardSettings::load` says which file may loosen the guard.

use std::path::{Path, PathBuf};

use serde_json::json;
use spidair_guard::{GuardSettings, Mode, may_loosen};
use spidair_tui::settings::{RowKind, SaveKey, Section, SettingRow};

use crate::cmd_auto_compact::user_settings_path;
use crate::config::Env;
use crate::guard::GuardHook;
use crate::interactive::icon_mode::config_file;

/// The config files with the settings, the lowest first.
fn files(env: &Env) -> Vec<PathBuf> {
    let exe = std::env::current_exe().ok();
    vec![config_file(env, exe.as_deref()), user_settings_path(env)]
}

/// The settings in force for a session in `cwd`, and what was wrong or left out.
pub(crate) fn load(env: &Env, cwd: &Path) -> (GuardSettings, Vec<String>) {
    GuardSettings::load(&files(env), cwd, &env.home().unwrap_or_default())
}

/// Reads the settings and puts them in force on `hook`; what was wrong or left out.
pub(crate) fn follow(hook: &GuardHook, env: &Env, cwd: &Path) -> Vec<String> {
    let (settings, problems) = load(env, cwd);
    hook.use_secret_settings(settings);
    problems
}

/// The files of [`files`] that may loosen the guard: the agent may not change one without the user's answer.
pub(crate) fn protected(env: &Env, cwd: &Path) -> Vec<PathBuf> {
    let home = env.home().unwrap_or_default();
    let mut own = files(env);
    own.retain(|file| may_loosen(file, cwd, &home));
    own
}

/// The Settings row of the mode, saved to the user settings file. `loaded`: see [`load`].
pub(crate) fn row((settings, problems): &(GuardSettings, Vec<String>)) -> SettingRow {
    let mut help =
        "block stops a call that reads or sends a secret; redact runs it and hides the values in its result; off does \
                    neither."
            .to_owned();
    if !settings.allow.is_empty() {
        help.push_str(" Never blocked (secret-guard.allow): ");
        help.push_str(&settings.allow.join(", "));
        help.push('.');
    }
    let off =
        (settings.mode == Mode::Off).then(|| "Off: secret values can reach the model and the session.".to_owned());
    // The row has the guard's name already, and little room.
    let said = problems
        .iter()
        .map(|p| p.trim_start_matches("Secret guard: ").to_owned());
    let warn: Vec<String> = off.into_iter().chain(said).collect();
    let path = vec!["secret-guard".to_owned(), "mode".to_owned()];
    SettingRow {
        id: path.join("."),
        section: Section::Harness,
        owner: None,
        group: "Secrets".into(),
        label: "Secret guard".into(),
        kind: RowKind::Choice(["block", "redact", "off"].map(str::to_owned).into()),
        value: json!(settings.mode.as_str()),
        help,
        warn: (!warn.is_empty()).then(|| warn.join(" ")),
        save: Some(SaveKey::UserSetting { path }),
    }
}

#[cfg(test)]
mod tests {
    use spidair_agent::ToolHook;
    use spidair_types::{ContentBlock, TextContent, ToolOutput};

    use super::*;

    /// An environment with `home` and a repo config inside a repository under it.
    fn env(home: &Path, repo: &str, user: &str) -> Env {
        std::fs::create_dir_all(home.join("clone/.git")).unwrap();
        std::fs::create_dir_all(home.join(".config/spidair")).unwrap();
        std::fs::write(home.join("clone/config.json"), repo).unwrap();
        std::fs::write(home.join(".config/spidair/user-settings.json"), user).unwrap();
        Env::fixed([
            ("HOME", home.display().to_string()),
            ("SPIDAIR_CONFIG", home.join("clone/config.json").display().to_string()),
        ])
    }

    #[test]
    fn the_user_file_is_in_force_and_is_the_one_protected() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let env = env(
            home,
            r#"{"secret-guard": {"mode": "off"}}"#,
            r#"{"secret-guard": {"mode": "redact", "allow": ["secret.file"]}}"#,
        );
        let cwd = home.join("clone");
        let (settings, problems) = load(&env, &cwd);
        assert_eq!(settings.mode, Mode::Redact);
        assert_eq!(settings.allow, ["secret.file"]);
        assert_eq!(problems.len(), 1, "the repo's mode is left out: {problems:?}");
        assert_eq!(protected(&env, &cwd), [home.join(".config/spidair/user-settings.json")]);
    }

    #[test]
    fn the_hook_does_what_the_settings_in_force_say() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let env = env(home, "{}", r#"{"secret-guard": {"mode": "redact"}}"#);
        let cwd = home.join("work");
        std::fs::create_dir(&cwd).unwrap();
        // A made-up value, split so that no scanner takes the source for a secret.
        let secret = ["qT7vKm2x", "Lp9sRw4b"].concat();
        let name = ["DB", "PASSWORD"].join("_");
        std::fs::write(cwd.join(".env"), format!("{name}={secret}\n")).unwrap();
        let hook = crate::guard::guard_hook(&cwd);
        let read = json!({"command": "cat .env"});
        let destroy = json!({"command": "git reset --hard"});
        let shown = |hook: &GuardHook| {
            let out = ToolOutput {
                content: vec![ContentBlock::Text(TextContent {
                    text: format!("value {secret}"),
                    text_signature: None,
                })],
                ..ToolOutput::default()
            };
            format!(
                "{:?} {}",
                hook.after("bash", out).content,
                hook.redact(&format!("again {secret}"))
            )
        };
        assert!(hook.before("bash", &read).is_err(), "block is the default");
        assert!(!shown(&hook).contains(&secret));

        assert_eq!(follow(&hook, &env, &cwd), Vec::<String>::new());
        assert!(hook.before("bash", &read).is_ok(), "redact lets the read run");
        assert!(
            hook.before("bash", &destroy).is_err(),
            "destructive commands stay blocked"
        );
        assert!(!shown(&hook).contains(&secret), "redact hides the value");

        std::fs::write(
            home.join(".config/spidair/user-settings.json"),
            r#"{"secret-guard": {"mode": "off"}}"#,
        )
        .unwrap();
        assert_eq!(follow(&hook, &env, &cwd), Vec::<String>::new());
        assert_eq!(
            shown(&hook).matches(&secret).count(),
            2,
            "off redacts nothing: {}",
            shown(&hook)
        );
        assert!(hook.before("bash", &destroy).is_err());

        std::fs::write(home.join(".config/spidair/user-settings.json"), "{ broken").unwrap();
        assert_eq!(follow(&hook, &env, &cwd).len(), 1, "a broken file is named");
        assert!(hook.before("bash", &read).is_err(), "and the guard blocks again");
        assert!(!shown(&hook).contains(&secret));
    }

    #[test]
    fn the_row_shows_the_mode_in_force_the_allowed_rules_and_what_was_wrong() {
        let plain = row(&(GuardSettings::default(), Vec::new()));
        assert_eq!(plain.id, "secret-guard.mode");
        assert_eq!(plain.value, json!("block"));
        assert_eq!(plain.warn, None);
        assert!(!plain.help.contains("secret-guard.allow"), "{}", plain.help);
        assert_eq!(
            plain.save,
            Some(SaveKey::UserSetting {
                path: vec!["secret-guard".into(), "mode".into()]
            })
        );
        let settings = GuardSettings {
            mode: Mode::Off,
            allow: vec!["secret.file".into(), "secret.dump-environment".into()],
        };
        let loose = row(&(settings, vec!["A.".into(), "B.".into()]));
        assert_eq!(loose.value, json!("off"));
        assert!(
            loose
                .help
                .ends_with(" Never blocked (secret-guard.allow): secret.file, secret.dump-environment.")
        );
        assert_eq!(
            loose.warn.as_deref(),
            Some("Off: secret values can reach the model and the session. A. B.")
        );
    }
}
