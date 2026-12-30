//! The external editor with fake editors: a temp shell script that writes to the file it is given (`$1`).

#![cfg(unix)]

use std::io;
use std::path::Path;

use spidair_tui::external_editor::{FALLBACK_NOTICE, choose, edit_with};

/// The command that runs a script with `body` and the file's path as `$1`: `sh <path>`. The script is not made
/// executable and never exec'd: a script written just before an `exec` can fail with `ETXTBSY` ("Text file busy"),
/// because another test thread's fork holds the script's write descriptor until that child execs. `sh` only reads it.
fn script(dir: &Path, name: &str, body: &str) -> io::Result<String> {
    let path = dir.join(name);
    std::fs::write(&path, format!("{body}\n"))?;
    Ok(format!("sh {}", path.display()))
}

#[test]
fn text_round_trips_through_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    // Reads the text back and appends to it, so the edit is visible in the result.
    let editor = script(dir.path(), "append.sh", r#"printf '%s and more' "$(cat "$1")" > "$1""#).unwrap();
    assert_eq!(edit_with(&editor, "draft").unwrap(), Some("draft and more".into()));
}

#[test]
fn an_unchanged_text_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let editor = script(dir.path(), "noop.sh", "true").unwrap();
    assert_eq!(edit_with(&editor, "same").unwrap(), None);
    // The editor's added newline does not make a change either.
    let add_newline = script(dir.path(), "newline.sh", r#"printf 'same\n' > "$1""#).unwrap();
    assert_eq!(edit_with(&add_newline, "same").unwrap(), None);
}

#[test]
fn the_trailing_newline_the_editor_adds_is_trimmed_as_pi_does() {
    let dir = tempfile::tempdir().unwrap();
    let editor = script(dir.path(), "kept.sh", r#"printf 'kept\n' > "$1""#).unwrap();
    assert_eq!(edit_with(&editor, "draft").unwrap(), Some("kept".into()));
    // Only one newline goes; a second one is part of the text.
    let two = script(dir.path(), "two.sh", r#"printf 'a\n\n' > "$1""#).unwrap();
    assert_eq!(edit_with(&two, "draft").unwrap(), Some("a\n".into()));
    // A byte-order mark is not part of the text.
    let bom = script(dir.path(), "bom.sh", r#"printf '\357\273\277bom\n' > "$1""#).unwrap();
    assert_eq!(edit_with(&bom, "draft").unwrap(), Some("bom".into()));
}

#[test]
fn a_non_zero_exit_is_an_error_so_the_text_stays() {
    let dir = tempfile::tempdir().unwrap();
    // The editor writes something before it fails: the failure still wins.
    let editor = script(dir.path(), "fails.sh", r#"printf 'lost' > "$1"; exit 3"#).unwrap();
    let err = edit_with(&editor, "keep me").unwrap_err();
    assert!(err.to_string().contains("exited with code 3"), "{err}");
    assert!(err.to_string().contains("prompt unchanged"), "{err}");
}

#[test]
fn a_missing_editor_is_an_error_that_names_it() {
    let err = edit_with("/nonexistent/spidair-editor", "x").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert!(err.to_string().contains("/nonexistent/spidair-editor"), "{err}");
    assert!(edit_with("   ", "x").is_err());
}

#[test]
fn missing_visual_and_editor_falls_back_to_nano_with_a_notice() {
    let choice = choose(None, None);
    assert_eq!(choice.command, "nano");
    assert!(choice.fallback);
    assert!(
        FALLBACK_NOTICE.contains("VISUAL") && FALLBACK_NOTICE.contains("EDITOR") && FALLBACK_NOTICE.contains("nano")
    );
    // Empty values count as unset, as Pi's `||` does.
    assert!(choose(Some(""), Some("  ")).fallback);
}

#[test]
fn visual_wins_over_editor_and_an_empty_visual_falls_through() {
    assert_eq!(choose(Some("code --wait"), Some("vi")).command, "code --wait");
    assert!(!choose(Some("code --wait"), Some("vi")).fallback);
    assert_eq!(choose(Some(""), Some("vi")).command, "vi");
    assert_eq!(choose(None, Some(" vi ")).command, "vi");
}
