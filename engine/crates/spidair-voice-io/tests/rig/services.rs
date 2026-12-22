//! Review finding 8 (F12, F13 at the helper): a speech service that refuses the connection makes the helper emit
//! `error {kind: tts_down}` or `error {kind: stt_down}`, with no text in it. The client-level refusals are in
//! `tests/clients.rs`; these check the helper's own event.
//! Unix only: the refusal comes from a released loopback port, which the windows-gnu runner does not refuse in time (see
//! `refusing_url` in `tests/clients.rs`). The mapping of a refusal to its event is checked on every OS in src/clients.rs.

#![cfg(unix)]

use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::time::Instant;

/// A port nothing listens on: bound, then released.
fn refusing_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = listener.local_addr().expect("the local address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

/// The next `error` event of `kind` within `timeout`; the other errors are skipped.
fn wait_error(rig: &mut Rig, kind: &str) -> Option<Value> {
    let deadline = Instant::now() + WAIT;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let event = rig.wait_for("error", left)?;
        if event["kind"] == json!(kind) {
            return Some(event);
        }
    }
    None
}

#[test]
fn f13_helper_stt_refused_emits_stt_down() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"stt_url": refusing_url()})));
    let event = wait_error(&mut rig, "stt_down");
    assert!(
        event.is_some(),
        "F13: a refusing STT endpoint must make the helper emit stt_down\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    let event = event.unwrap_or_default();
    assert_eq!(
        event["detail"],
        json!("the service refused the connection"),
        "the detail names the failure, with no text: {event}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f12_helper_tts_refused_emits_tts_down() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"tts_url": refusing_url()})));
    let event = wait_error(&mut rig, "tts_down");
    assert!(
        event.is_some(),
        "F12: a refusing TTS service must make the helper emit tts_down\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    let event = event.unwrap_or_default();
    assert_eq!(
        event["detail"],
        json!("the service refused the connection"),
        "the detail names the failure, with no text: {event}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
