//! The daemon file: the 0600 check, parsing, and token redaction.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use spidair_browser_view::{Error, read_daemon_info};

fn write_daemon(dir: &tempfile::TempDir, body: &str, mode: u32) -> std::path::PathBuf {
    let path = dir.path().join("daemon.json");
    std::fs::write(&path, body).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    path
}

#[test]
fn reads_a_private_daemon_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_daemon(&dir, r#"{"port":8931,"viewToken":"s3cret","pid":1}"#, 0o600);
    let info = read_daemon_info(&path).expect("0600 is accepted");
    assert_eq!(info.port, 8931);
    assert_eq!(info.token, "s3cret");
}

#[test]
fn refuses_a_group_or_world_readable_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    for mode in [0o644, 0o640, 0o604] {
        let path = write_daemon(&dir, r#"{"port":8931,"viewToken":"s3cret"}"#, mode);
        assert!(
            matches!(read_daemon_info(&path), Err(Error::InsecureFile(_))),
            "mode {mode:o} must be refused"
        );
    }
}

#[test]
fn refuses_a_file_without_port_or_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    for body in [r#"{"viewToken":"x"}"#, r#"{"port":1}"#, r#"{"port":1,"viewToken":""}"#] {
        let path = write_daemon(&dir, body, 0o600);
        assert!(matches!(read_daemon_info(&path), Err(Error::BadDaemonFile)), "{body}");
    }
}

#[test]
fn debug_output_never_shows_the_token() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_daemon(&dir, r#"{"port":8931,"viewToken":"dbg-SECRET-42"}"#, 0o600);
    let info = read_daemon_info(&path).expect("read");
    let shown = format!("{info:?}");
    assert!(shown.contains("8931"));
    assert!(!shown.contains("dbg-SECRET-42"));
}

#[test]
fn missing_file_is_an_io_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(matches!(
        read_daemon_info(dir.path().join("nope.json")),
        Err(Error::Io(_))
    ));
}
