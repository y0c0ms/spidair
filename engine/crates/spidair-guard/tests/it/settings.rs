//! Secret-guard settings read from the Node config file: defaults, the `secret-guard` namespace, per-key fallbacks.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use spidair_guard::{GuardSettings, Mode};

fn write_config(dir: &Path, body: &str) -> io::Result<PathBuf> {
    let path = dir.join("config.json");
    fs::write(&path, body)?;
    Ok(path)
}

#[test]
fn defaults_match_the_node_defaults() {
    // ports secret-guard/index.ts: DEFAULTS (mode block, four files, empty lists)
    let d = GuardSettings::default();
    assert_eq!(d.mode, Mode::Block);
    assert_eq!(
        d.files,
        [
            "~/.omp/agent/.env",
            "~/.npmrc",
            ".env",
            "~/.config/spidair/agent/auth.json"
        ]
    );
    assert_eq!(d.bare_files, Vec::<String>::new());
    assert_eq!(d.extra_names, Vec::<String>::new());
    assert_eq!(d.allow, Vec::<String>::new());
}

#[test]
fn reads_the_secret_guard_namespace_and_keeps_defaults_for_missing_keys() {
    // ports secret-guard/index.ts: loadConfig reads the namespace; missing keys take DEFAULTS
    let dir = tempfile::tempdir().unwrap();
    let body = r#"{"other": {"mode": "off"}, "secret-guard": {"mode": "redact", "allow": ["OMNI_KEY", 3]}}"#;
    let path = write_config(dir.path(), body).unwrap();
    let s = GuardSettings::from_file(&path);
    assert_eq!(s.mode, Mode::Redact);
    assert_eq!(s.allow, ["OMNI_KEY"]);
    assert_eq!(s.files, GuardSettings::default().files);
}

#[test]
fn invalid_values_fall_back_per_key_as_node_does() {
    // ports secret-guard/index.ts: parseConfig (unknown mode is block; non-array list takes its fallback)
    let dir = tempfile::tempdir().unwrap();
    let body =
        r#"{"secret-guard": {"mode": "OFF", "files": "/etc/passwd", "bareFiles": 1, "extraNames": ["A", null]}}"#;
    let path = write_config(dir.path(), body).unwrap();
    let s = GuardSettings::from_file(&path);
    assert_eq!(s.mode, Mode::Block);
    assert_eq!(s.files, GuardSettings::default().files);
    assert_eq!(s.bare_files, Vec::<String>::new());
    assert_eq!(s.extra_names, ["A"]);
}

#[test]
fn missing_or_broken_files_give_the_defaults() {
    // ports secret-guard/index.ts: a missing config, invalid JSON or a non-object namespace gives DEFAULTS
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        GuardSettings::from_file(&dir.path().join("none.json")),
        GuardSettings::default()
    );
    let broken = write_config(dir.path(), "{not json").unwrap();
    assert_eq!(GuardSettings::from_file(&broken), GuardSettings::default());
    let array = write_config(dir.path(), r#"{"secret-guard": ["off"]}"#).unwrap();
    assert_eq!(GuardSettings::from_file(&array), GuardSettings::default());
}
