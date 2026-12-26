//! VM-173, F1, F2: the simulated echo path (design 19.2). The rig plays the reference through a simulated room and adds
//! the echo to the capture. `reference_map: stereo` is the spike's channel mismatch (FL/FR on a pro-audio device, no
//! link, silent reference): it must fail the probe and must not arm barge-in. `aux` is the linked control.
//! `rig_suspend_sink` starts the reference sink SUSPENDED (the spike's failure): it must recover or fail the probe.

use super::{Rig, WAIT, device_faults, fixtures, open_cmd};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROBE_WAIT: Duration = Duration::from_secs(30);

/// The capture clip: room noise, a near-end voice-like sentence at 1.5 s (the second voice of 19.2, about -6 dB of the
/// echo level; the rig adds the echo itself), then room noise. 6 s.
fn near_end_clip(dir: &Path) -> PathBuf {
    let samples = fixtures::concat(&[
        fixtures::room_noise(1500, 0.0056, 11),
        fixtures::speech_like(1500, 12),
        // Long after the voice: the sink moves only with mic frames, and a loaded runner plays the reply late.
        fixtures::room_noise(30_000, 0.0056, 13),
    ]);
    fixtures::write_wav(&dir.join("near-end.wav"), &samples, fixtures::RATE)
}

/// Starts the helper with the reference wiring and the sink state, sends `open` and waits for `ready`. The folder
/// `pcm` holds the sentence `s1` (2.5 s, 24 kHz) for the barge-in case.
fn open_echo(dir: &Path, reference_map: &str, suspended: bool) -> Rig {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, 2500, 21, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    let mic = near_end_clip(dir);
    let mut rig = Rig::start(dir);
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_reference",
        "reference_map": reference_map,
        "rig_suspend_sink": suspended,
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir)
    );
    rig
}

/// Runs the reference probe (1.5 s tone through the simulated path) and returns its `probe_result`.
fn probe(rig: &mut Rig, dir: &Path) -> Value {
    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    rig.wait_for("probe_result", PROBE_WAIT)
        .unwrap_or_else(|| panic!("no probe_result\nstderr:\n{}", Rig::stderr(dir)))
}

#[test]
fn vm173_unlinked_reference_erle_under_20db() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = open_echo(dir.path(), "stereo", false);
    let result = probe(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(
        erle < 20.0,
        "unlinked reference: ERLE {erle:.1} dB; VM-173 needs under 20 dB"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn vm173_unlinked_reference_barge_in_not_armed() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = open_echo(dir.path(), "stereo", false);
    let result = probe(&mut rig, dir.path());
    assert!(
        result["erle_db"].as_f64().is_some_and(|e| e < 20.0),
        "the probe must fail first: {result}"
    );

    // The near-end voice reaches the capture at 1.5 s while the reference plays; barge-in must not confirm it.
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let mut events = rig.drain(Duration::from_secs(5));
    if !events.iter().any(|v| v["ev"] == "played") {
        events.extend(rig.wait_for("played", WAIT));
        events.extend(rig.drain(Duration::from_secs(1)));
    }
    let faults = device_faults(&events);
    assert!(
        faults.is_empty(),
        "a device or a device fault in the echo rig: {faults:?}"
    );
    let barges: Vec<&Value> = events.iter().filter(|v| v["ev"] == "barge_confirm").collect();
    assert!(
        barges.is_empty(),
        "barge-in armed with the reference unlinked: {barges:?}"
    );
    assert!(
        events.iter().any(|v| v["ev"] == "played"),
        "control: the reply played: {events:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f1_linked_control_passes_probe() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = open_echo(dir.path(), "aux", false);
    let result = probe(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    let state = result["reference_state"].as_str().unwrap_or("");
    assert!(
        erle >= 20.0,
        "linked control: ERLE {erle:.1} dB; the probe must pass at 20 dB or more (F1 is the wiring)"
    );
    assert_eq!(state, "running", "linked control: the reference must be running");
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f2_suspended_sink_is_woken_for_the_probe() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = open_echo(dir.path(), "aux", false);
    // The spike's failure: the reference sink is lost before the probe (SUSPENDED).
    rig.send(&json!({"cmd": "rig_suspend"}));
    let result = probe(&mut rig, dir.path());
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    let state = result["reference_state"].as_str().unwrap_or("");
    assert_eq!(
        state, "suspended",
        "the probe reports the sink state it found (F2), not the state after its keep-alive: {result}"
    );
    assert!(
        erle >= 20.0,
        "the keep-alive starts the sink for the tone, so the echo path is measured: ERLE {erle:.1} dB (F2)"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
