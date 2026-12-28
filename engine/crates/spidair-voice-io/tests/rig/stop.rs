//! Review finding 7: the probe's tone is not a playback generation. The probe used the generation id `u64::MAX`, so a `stop`
//! of `u64::MAX` dropped the tone while the probe still waited for it, and the saturated floor let a later sentence of
//! `u64::MAX` play after its stop. A stop of that id must be harmless to the probe and must refuse its sentences.

use super::{Rig, WAIT, fixtures, open_cmd};
use serde_json::json;
use std::time::Duration;

/// The generation id the probe used to take (`u64::MAX`).
const MAX_GEN: u64 = u64::MAX;

fn mic_and_sentence(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, 1500, 81, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    let mic = fixtures::write_wav(
        &dir.join("room.wav"),
        &fixtures::room_noise(8000, 0.0056, 82),
        fixtures::RATE,
    );
    (mic, pcm_dir)
}

#[test]
fn f7_stop_max_gen_keeps_the_probe_tone() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (mic, pcm_dir) = mic_and_sentence(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_reference",
        "reference_map": "aux",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready\n{}",
        Rig::stderr(dir.path())
    );

    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    rig.send(&json!({"cmd": "stop", "gen": MAX_GEN}));
    let result = rig.wait_for("probe_result", Duration::from_secs(30));
    let erle = result.as_ref().and_then(|r| r["erle_db"].as_f64()).unwrap_or(f64::NAN);
    assert!(
        erle >= 20.0,
        "a stop of generation `u64::MAX` must not drop the probe tone: ERLE {erle:.1} dB (the linked probe passes at 20 dB or more)"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn f7_stop_max_gen_is_refused_and_harmless() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (mic, pcm_dir) = mic_and_sentence(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_sink",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready\n{}",
        Rig::stderr(dir.path())
    );

    // `u64::MAX` is not a generation: its stop and its sentence are refused with an error and change nothing. Then
    // generation 2 is played: it must play to its end (a stop that reached it, or a sentence of u64::MAX queued ahead of
    // it, would leave it unplayed or delayed; the timing is not checked, the rig runs slower than real time in a debug
    // build).
    rig.send(&json!({"cmd": "stop", "gen": MAX_GEN}));
    rig.send(&json!({"cmd": "play", "gen": MAX_GEN, "pcm_ref": "s1"}));
    rig.send(&json!({"cmd": "play", "gen": 2, "pcm_ref": "s1"}));
    let refused = rig.wait_for("error", Duration::from_secs(30));
    assert!(
        refused
            .as_ref()
            .is_some_and(|v| v["kind"] == json!("reserved_generation")),
        "`u64::MAX` is refused with an error of kind reserved_generation: {refused:?}"
    );
    let done = rig.wait_for("played", Duration::from_secs(30));
    assert!(
        done.as_ref()
            .is_some_and(|v| v["gen"] == json!(2) && v["reason"] == json!("done")),
        "generation 2 must play to its end after the refused `u64::MAX`: {done:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
