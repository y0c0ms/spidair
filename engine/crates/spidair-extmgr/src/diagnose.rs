//! Diagnostics for `nativeExtensions` config and the extension directories: what the user should fix.

use semver::Version;

use crate::config::ExtConfig;
use crate::discover::Scanned;
use crate::state::{ExtState, resolve};

/// How serious a finding is. An `Error` means an extension will not load; a `Warning` means config names something
/// that does not exist, and nothing breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// An extension is refused or cannot be read.
    Error,
    /// Config names an extension that does not exist.
    Warning,
}

/// One diagnostic line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Error or warning.
    pub level: Level,
    /// The extension the finding is about, when there is one.
    pub extension: Option<String>,
    /// The message, naming the file and line for manifest errors.
    pub message: String,
}

/// Lists what is wrong: manifests that do not parse (file and line), API mismatches, settings that fail the schema,
/// duplicate ids and directory names that differ from the id (all `Error`, from [`resolve`]), and ids in `disabled`,
/// `order` or `settings` that match no extension (`Warning`).
pub fn diagnose(builtin: &[Scanned], user: &[Scanned], config: &ExtConfig, host: &Version) -> Vec<Finding> {
    let entries = resolve(builtin, user, config, host, &[]);
    let mut findings: Vec<Finding> = entries
        .iter()
        .filter_map(|entry| match (entry.state, &entry.message) {
            (ExtState::Discovered | ExtState::Incompatible, Some(message)) => Some(Finding {
                level: Level::Error,
                extension: Some(entry.id.clone()),
                message: message.clone(),
            }),
            (ExtState::Disabled, Some(message)) => Some(Finding {
                level: Level::Warning,
                extension: Some(entry.id.clone()),
                message: message.clone(),
            }),
            _ => None,
        })
        .collect();
    let known: Vec<&str> = builtin.iter().chain(user).map(Scanned::id).collect();
    let unknown = |list: &[String], what: &str, findings: &mut Vec<Finding>| {
        for id in list.iter().filter(|id| !known.contains(&id.as_str())) {
            findings.push(Finding {
                level: Level::Warning,
                extension: Some(id.clone()),
                message: format!("{what} names no extension {id}"),
            });
        }
    };
    unknown(&config.disabled, "nativeExtensions.disabled", &mut findings);
    unknown(&config.order, "nativeExtensions.order", &mut findings);
    let settings_ids: Vec<String> = config.settings.keys().cloned().collect();
    unknown(&settings_ids, "nativeExtensions.settings", &mut findings);
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::{MANIFEST_FILE, builtin_manifests, discover_user};
    use std::fs;

    #[test]
    fn a_clean_setup_has_no_findings() {
        let findings = diagnose(&builtin_manifests(), &[], &ExtConfig::default(), &Version::new(1, 0, 0));
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn a_tempdir_with_good_broken_and_incompatible_extensions() {
        let root = tempfile::tempdir().expect("tempdir");
        let write = |dir: &str, text: &str| {
            fs::create_dir_all(root.path().join(dir)).expect("mkdir");
            fs::write(root.path().join(dir).join("extension.toml"), text).expect("write");
        };
        let manifest = |id: &str, api: &str| {
            format!(
                "id = \"{id}\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"{api}\"\ndefault_on = true\ndescription = \"d\"\n"
            )
        };
        write("good", &manifest("good", "^1"));
        write("broken", "id = \"broken\"\nversion = \n");
        write("newer", &manifest("newer", "^3"));
        write("away", &manifest("away", "^1"));
        let user = discover_user(root.path()).expect("scan");
        let config = ExtConfig {
            disabled: vec!["nope".into()],
            order: vec!["ghost".into()],
            ..ExtConfig::default()
        };
        let findings = diagnose(&builtin_manifests(), &user, &config, &Version::new(1, 0, 0));
        let errors: Vec<&Finding> = findings.iter().filter(|f| f.level == Level::Error).collect();
        assert_eq!(errors.len(), 3, "{findings:?}");
        // Messages carry the path as the OS spells it (`\` on Windows), so build the expected prefix from a `Path`.
        let expected = format!("{}:2: ", root.path().join("broken").join(MANIFEST_FILE).display());
        assert!(
            errors
                .iter()
                .any(|f| f.extension.as_deref() == Some("broken") && f.message.contains(&expected))
        );
        assert!(errors.iter().any(|f| f.message.contains("needs spidair API ^3")));
        assert!(errors.iter().any(|f| f.message.contains("duplicates a built-in")));
        let warnings: Vec<&str> = findings
            .iter()
            .filter(|f| f.level == Level::Warning)
            .map(|f| f.message.as_str())
            .collect();
        assert_eq!(
            warnings,
            [
                "nativeExtensions.disabled names no extension nope",
                "nativeExtensions.order names no extension ghost"
            ]
        );
    }

    #[test]
    fn settings_for_an_unknown_extension_warn_and_bad_settings_error() {
        let mut config = ExtConfig::default();
        config.settings.insert("typo".into(), serde_json::Map::new());
        config.settings.insert(
            "loop-guard".into(),
            serde_json::json!({ "observeAt": 0 })
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let findings = diagnose(&builtin_manifests(), &[], &config, &Version::new(1, 0, 0));
        assert!(
            findings
                .iter()
                .any(|f| f.level == Level::Warning && f.message == "nativeExtensions.settings names no extension typo")
        );
        let err = findings
            .iter()
            .find(|f| f.level == Level::Error)
            .expect("settings error");
        assert_eq!(err.extension.as_deref(), Some("loop-guard"));
        assert!(err.message.starts_with("settings invalid: settings.observeAt"));
    }

    #[test]
    fn an_extension_held_off_by_requires_is_a_warning_that_names_what_it_needs() {
        let root = tempfile::tempdir().expect("tempdir");
        for (dir, requires) in [("base", ""), ("top", "requires = [\"base\"]\n")] {
            fs::create_dir_all(root.path().join(dir)).expect("mkdir");
            let text = format!(
                "id = \"{dir}\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\n{requires}"
            );
            fs::write(root.path().join(dir).join(MANIFEST_FILE), text).expect("write");
        }
        let user = discover_user(root.path()).expect("scan");
        let config = ExtConfig {
            disabled: vec!["base".into()],
            ..ExtConfig::default()
        };
        let findings = diagnose(&builtin_manifests(), &user, &config, &Version::new(1, 0, 0));
        assert_eq!(
            findings,
            [Finding {
                level: Level::Warning,
                extension: Some("top".into()),
                message: "needs base, which is off".into(),
            }]
        );
    }
}
