//! The Claude Code reader.

use std::fs;

use spidair_import::{Found, HarnessId, Offer, Paths, read};

fn paths(home: &std::path::Path, path: &str) -> Paths {
    let home = home.display().to_string();
    let path = path.to_string();
    Paths::from_env(
        &|k| match k {
            "HOME" => Some(home.clone()),
            "PATH" => Some(path.clone()),
            _ => None,
        },
        false,
    )
}

#[test]
fn nothing_there_is_not_installed() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(
        read(HarnessId::ClaudeCode, &paths(t.path(), "")).unwrap(),
        Found::NotInstalled
    );
}

#[test]
fn claude_dir_means_installed_with_one_sign_in_offer() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join(".claude")).unwrap();
    let Found::Installed(h) = read(HarnessId::ClaudeCode, &paths(t.path(), "")).unwrap() else {
        panic!("not found")
    };
    assert_eq!(h.rows, []);
    assert_eq!(
        h.offers,
        vec![Offer::SignIn {
            provider: "anthropic".into(),
            label: "Sign in to Anthropic (Claude Pro/Max) in the browser".into()
        }]
    );
    assert_eq!(Found::Installed(h).summary(), "1 sign-in");
}

#[cfg(unix)]
#[test]
fn claude_on_path_alone_is_enough() {
    let t = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    fs::write(bin.path().join("claude"), "").unwrap();
    let found = read(
        HarnessId::ClaudeCode,
        &paths(t.path(), &bin.path().display().to_string()),
    )
    .unwrap();
    assert!(matches!(found, Found::Installed(_)));
}

#[test]
fn credentials_files_are_never_read() {
    // The file holds a fake token; the reader must neither fail on it (it is not JSON) nor surface it.
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join(".claude");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(".credentials.json"), "FAKE-TOKEN-CLAUDE-0001 not json").unwrap();
    let found = read(HarnessId::ClaudeCode, &paths(t.path(), "")).unwrap();
    assert!(!format!("{found:?}").contains("FAKE-TOKEN-CLAUDE-0001"));
    let Found::Installed(h) = found else {
        panic!("not found")
    };
    assert!(h.source.iter().all(|p| !p.ends_with(".credentials.json")));
}
