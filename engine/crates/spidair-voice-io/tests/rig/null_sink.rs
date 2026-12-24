//! VM-171: a sentence played in rig mode reaches the named null sink, in real time, and no device is opened. The rig
//! keeps what reached the sink in memory (the unit test `sink_capture_keeps_what_reached_the_sink_in_memory`); no audio
//! file is written (V22), which the last test checks.

use super::{Rig, WAIT, device_faults, fixtures, open_cmd};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Writes the sentence as `<pcm_ref>.pcm` (raw s16 little-endian, 24 kHz) and the silent mic clip; returns both paths.
fn fixtures_for(dir: &Path) -> (PathBuf, PathBuf) {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, 1500, 7, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    let mic = fixtures::write_wav(
        &dir.join("mic.wav"),
        &fixtures::room_noise(3000, 0.0056, 8),
        fixtures::RATE,
    );
    (pcm_dir, mic)
}

#[test]
fn vm171_sentence_reaches_named_null_sink() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (pcm_dir, mic) = fixtures_for(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_sink",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir.path())
    );

    let sent = Instant::now();
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let played = rig.wait_for("played", WAIT);
    assert!(played.is_some(), "no played event for generation 1");
    let played = played.unwrap_or_default();
    assert_eq!(played["gen"], json!(1), "played names the generation");
    assert_eq!(played["reason"], json!("done"), "the sentence played to its end");
    // The sink takes 1.5 s of samples at real time: the sentence cannot end sooner.
    assert!(
        sent.elapsed() >= Duration::from_millis(1200),
        "the 1.5 s sentence ended after {:?}: the sink must take it in real time",
        sent.elapsed()
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn vm171_null_sink_opens_no_device() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (pcm_dir, mic) = fixtures_for(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_sink",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open, so the open was not run"
    );
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    assert!(
        rig.wait_for("played", WAIT).is_some(),
        "no played event for generation 1"
    );
    let events = rig.drain(Duration::from_secs(1));
    let faults = device_faults(&events);
    assert!(
        faults.is_empty(),
        "a device or a device fault was reported in rig mode: {faults:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The rig writes no audio file: a `rig_record` path in `open` is not a file the rig creates (audio is never written to
/// disk, design V22; the rig keeps its sink samples in memory).
#[test]
fn p2_rig_writes_no_audio_to_disk() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let (pcm_dir, mic) = fixtures_for(dir.path());
    let record = dir.path().join("voice_rig_sink.wav");
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_sink",
        "rig_pcm_dir": pcm_dir.display().to_string(),
        "rig_record": record.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    assert!(
        rig.wait_for("played", WAIT).is_some(),
        "no played event for generation 1"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");

    let wav_files: Vec<String> = std::fs::read_dir(dir.path())
        .expect("list the temp folder")
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .filter(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                && name != "mic.wav"
        })
        .collect();
    assert!(
        !record.exists() && wav_files.is_empty(),
        "the rig wrote audio to disk: {wav_files:?} (V22: no audio on disk)"
    );
}
