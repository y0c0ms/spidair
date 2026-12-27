//! F9 (design 16b): `ready.aec` says `ok` only once a probe has passed (ERLE of 20 dB or more). The rig's canceller is the
//! software NLMS stub, so before any probe nothing says `ok`; a probe below 20 dB says `failed`. The canceller state is sent
//! again in `ready` after each probe, because only a probe can change it.

use super::{Rig, WAIT, fixtures, open_cmd};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROBE_WAIT: Duration = Duration::from_secs(30);

/// Six seconds of room noise as the mic clip (the rig adds the echo itself).
fn room_clip(dir: &Path) -> PathBuf {
    fixtures::write_wav(
        &dir.join("room.wav"),
        &fixtures::room_noise(6000, 0.0056, 71),
        fixtures::RATE,
    )
}

/// Starts the helper with the reference wiring and returns it with its `ready` event.
fn open_with_map(dir: &Path, reference_map: &str) -> (Rig, Value) {
    let mic = room_clip(dir);
    let mut rig = Rig::start(dir);
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_reference",
        "reference_map": reference_map
    })));
    let ready = rig
        .wait_for("ready", WAIT)
        .unwrap_or_else(|| panic!("no ready after open\nstderr:\n{}", Rig::stderr(dir)));
    (rig, ready)
}

/// Runs the reference probe; returns its ERLE and the `ready` that follows it (the canceller state after the probe).
fn probe_then_ready(rig: &mut Rig, dir: &Path) -> (f64, Value) {
    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    let result = rig
        .wait_for("probe_result", PROBE_WAIT)
        .unwrap_or_else(|| panic!("no probe_result\nstderr:\n{}", Rig::stderr(dir)));
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    let ready = rig.wait_for("ready", WAIT).unwrap_or_else(|| {
        panic!(
            "no ready after the probe: the canceller state is not reported\nstderr:\n{}",
            Rig::stderr(dir)
        )
    });
    (erle, ready)
}

#[test]
fn f9_aec_is_missing_before_a_probe() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (mut rig, ready) = open_with_map(dir.path(), "aux");
    assert_eq!(
        ready["aec"],
        json!("missing"),
        "no probe has run, so the canceller is not known to work (F9): {ready}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f9_aec_is_not_ok_after_a_failing_probe() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (mut rig, _) = open_with_map(dir.path(), "stereo");
    let (erle, ready) = probe_then_ready(&mut rig, dir.path());
    assert!(
        erle < 20.0,
        "the unlinked reference must fail the probe: ERLE {erle:.1} dB"
    );
    assert_eq!(
        ready["aec"],
        json!("failed"),
        "a probe under 20 dB (ERLE {erle:.1}) must not make aec ok (F9): {ready}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f9_aec_is_ok_after_a_passing_probe() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (mut rig, _) = open_with_map(dir.path(), "aux");
    let (erle, ready) = probe_then_ready(&mut rig, dir.path());
    assert!(
        erle >= 20.0,
        "the linked reference must pass the probe: ERLE {erle:.1} dB"
    );
    assert_eq!(
        ready["aec"],
        json!("ok"),
        "a probe at 20 dB or more (ERLE {erle:.1}) sets the canceller to ok: {ready}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
