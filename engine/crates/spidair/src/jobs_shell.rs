//! The Jobs tab's shell in Settings: the Shell row of the Jobs group (`jobs.shell` in settings.json) and the program the
//! tab's shell starts with, resolved by `spidair_tui::panel::side::jobs::shell_detect`. A change applies at the next
//! shell start; a running shell is not stopped. `SPIDAIR_SHELL` overrides the setting and the row says so.

use serde_json::{Value, json};
use spidair_tui::panel::side::jobs::shell_detect::{
    Detected, Host, Resolution, Source, SystemHost, detected, missing_notice, resolve,
};
use spidair_tui::settings::{RowKind, SaveKey, Section, SettingRow};

/// The settings.json path of the Jobs tab's shell.
const KEY: [&str; 2] = ["jobs", "shell"];

/// The shell saved at `jobs.shell`, when there is one.
pub(crate) fn saved(settings: &Value) -> Option<&str> {
    settings.get(KEY[0])?.get(KEY[1])?.as_str()
}

/// The program the Jobs tab's shell starts with: `SPIDAIR_SHELL` when set, else the saved shell when it exists, else the
/// detected default (see `shell_detect::resolve`).
pub(crate) fn startup(settings: &Value, environment: Option<&str>) -> Resolution {
    resolve(&SystemHost, detected(), saved(settings), environment)
}

/// The Shell row of the Jobs group. Its choices are the shells `found` on this machine, each shown with its path, and the
/// shell in use is always one of them. A saved shell that is not an existing file shows the default with a warning.
/// `SPIDAIR_SHELL` overrides the row: it shows the variable's program, is labelled as set by it, and saves nothing.
pub(crate) fn row(host: &dyn Host, settings: &Value, found: &Detected, environment: Option<&str>) -> SettingRow {
    let resolution = resolve(host, found, saved(settings), environment);
    let (label, kind, save, help) = if resolution.source == Source::Environment {
        (
            "Shell · set by SPIDAIR_SHELL",
            RowKind::Choice(vec![resolution.program.clone()]),
            None,
            format!(
                "SPIDAIR_SHELL names {} and overrides this row, so a change here has no effect while it is set. Takes effect at \
                 the next shell start.",
                resolution.program
            ),
        )
    } else {
        let mut choices = found.choices.clone();
        if !choices.contains(&resolution.program) {
            choices.insert(0, resolution.program.clone());
        }
        (
            "Shell",
            RowKind::Choice(choices),
            Some(SaveKey::Setting {
                path: KEY.map(str::to_owned).to_vec(),
            }),
            format!(
                "The shell of the Jobs tab's shell, one of the shells found on this machine (shown with its path). Unset: the \
                 detected default, {}. Takes effect at the next shell start; a running shell is not stopped. SPIDAIR_SHELL \
                 overrides it.",
                found.default
            ),
        )
    };
    SettingRow {
        id: KEY.join("."),
        section: Section::Harness,
        owner: None,
        group: "Jobs".into(),
        label: label.into(),
        kind,
        value: json!(resolution.program),
        help,
        warn: missing_notice(&resolution),
        save,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// A host whose only files are the ones named: a shell exists when its path is one of them.
    struct Files(HashSet<&'static str>);

    impl Host for Files {
        fn var(&self, _name: &str) -> Option<String> {
            None
        }
        fn windows(&self) -> bool {
            false
        }
        fn is_file(&self, path: &str) -> bool {
            self.0.contains(path)
        }
        fn read(&self, _path: &str) -> Option<String> {
            None
        }
        fn subdirs(&self, _dir: &str) -> Vec<String> {
            Vec::new()
        }
    }

    fn found() -> Detected {
        Detected {
            default: "/bin/zsh".to_owned(),
            choices: vec!["/bin/zsh".to_owned(), "/bin/bash".to_owned(), "/bin/sh".to_owned()],
        }
    }

    fn host() -> Files {
        Files(["/bin/zsh", "/bin/bash", "/bin/sh"].into_iter().collect())
    }

    #[test]
    fn the_row_is_the_jobs_shell_key_in_the_harness_jobs_group() {
        let row = row(&host(), &json!({}), &found(), None);
        assert_eq!(row.id, "jobs.shell");
        assert_eq!(row.section, Section::Harness);
        assert_eq!(row.group, "Jobs");
        assert_eq!(row.label, "Shell");
        assert_eq!(row.value, json!("/bin/zsh"), "unset: the detected default");
        assert_eq!(
            row.save,
            Some(SaveKey::Setting {
                path: vec!["jobs".into(), "shell".into()]
            })
        );
        assert_eq!(row.warn, None);
    }

    #[test]
    fn a_saved_shell_that_exists_is_the_value_and_one_that_is_gone_falls_back_with_a_warning() {
        let saved_bash = row(&host(), &json!({"jobs": {"shell": "/bin/bash"}}), &found(), None);
        assert_eq!(saved_bash.value, json!("/bin/bash"));
        let gone = row(&host(), &json!({"jobs": {"shell": "/opt/fish"}}), &found(), None);
        assert_eq!(gone.value, json!("/bin/zsh"));
        assert_eq!(
            gone.warn.as_deref(),
            Some("shell /opt/fish is not found: /bin/zsh is used")
        );
    }

    #[test]
    fn spidair_shell_overrides_the_row_which_saves_nothing() {
        let row = row(
            &host(),
            &json!({"jobs": {"shell": "/bin/bash"}}),
            &found(),
            Some("/bin/sh"),
        );
        assert_eq!(row.label, "Shell · set by SPIDAIR_SHELL");
        assert_eq!(row.value, json!("/bin/sh"));
        assert_eq!(row.save, None);
        assert_eq!(row.kind, RowKind::Choice(vec!["/bin/sh".into()]));
        assert!(row.help.contains("SPIDAIR_SHELL names /bin/sh"), "{}", row.help);
    }

    #[test]
    fn the_startup_program_is_the_environment_then_the_saved_then_the_default() {
        // The saved shell must exist on this machine (startup reads the real file system), so it is a file of the test.
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("custom-shell");
        std::fs::write(&shell, "").unwrap();
        let saved = shell.to_string_lossy().into_owned();
        let settings = json!({"jobs": {"shell": saved}});
        let env = startup(&settings, Some("/bin/sh"));
        assert_eq!(env.program, "/bin/sh");
        assert_eq!(env.source, Source::Environment);
        let saved_shell = startup(&settings, None);
        assert_eq!(saved_shell.program, saved);
        assert_eq!(saved_shell.source, Source::Saved);
    }

    /// The Jobs group as the Settings tab lists it, for the snapshot: each row's label, value, warning and help.
    fn group_text(rows: &[SettingRow]) -> String {
        rows.iter()
            .map(|row| {
                let choices = match &row.kind {
                    RowKind::Choice(list) => list.join(" | "),
                    other => format!("{other:?}"),
                };
                format!(
                    "{} · {} = {}\n  choices: {choices}\n  warn: {}\n  help: {}",
                    row.group,
                    row.label,
                    row.value,
                    row.warn.as_deref().unwrap_or("-"),
                    row.help
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_jobs_group_snapshot_shows_the_shell_in_use_and_the_choices_with_their_paths() {
        let unset = row(&host(), &json!({}), &found(), None);
        let gone = row(&host(), &json!({"jobs": {"shell": "/opt/fish"}}), &found(), None);
        let set_by_env = row(&host(), &json!({}), &found(), Some("/bin/sh"));
        let text = format!(
            "unset\n{}\n\nsaved and missing\n{}\n\nset by SPIDAIR_SHELL\n{}",
            group_text(&[unset]),
            group_text(&[gone]),
            group_text(&[set_by_env])
        );
        assert_eq!(
            text,
            "unset\nJobs · Shell = \"/bin/zsh\"\n  choices: /bin/zsh | /bin/bash | /bin/sh\n  warn: -\n  help: The shell of the Jobs tab's shell, one of the shells found on this machine (shown with its path). Unset: the detected default, /bin/zsh. Takes effect at the next shell start; a running shell is not stopped. SPIDAIR_SHELL overrides it.\n\nsaved and missing\nJobs · Shell = \"/bin/zsh\"\n  choices: /bin/zsh | /bin/bash | /bin/sh\n  warn: shell /opt/fish is not found: /bin/zsh is used\n  help: The shell of the Jobs tab's shell, one of the shells found on this machine (shown with its path). Unset: the detected default, /bin/zsh. Takes effect at the next shell start; a running shell is not stopped. SPIDAIR_SHELL overrides it.\n\nset by SPIDAIR_SHELL\nJobs · Shell · set by SPIDAIR_SHELL = \"/bin/sh\"\n  choices: /bin/sh\n  warn: -\n  help: SPIDAIR_SHELL names /bin/sh and overrides this row, so a change here has no effect while it is set. Takes effect at the next shell start."
        );
    }
}
