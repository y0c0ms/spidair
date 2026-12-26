//! VM-170: a WAV given as `mic_file` is the capture input. Speech start and end are reported from it, and no device is
//! opened (the environment has none, and an attempt would be an `error` or `device` event).

use super::{Rig, WAIT, device_faults, fixtures, hold_ptt, open_cmd};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A 4 s clip: 0.5 s of room noise, 1.2 s of speech-like signal (500 to 1700 ms), 2.3 s of room noise.
fn clip(dir: &Path) -> PathBuf {
    let samples = fixtures::concat(&[
        fixtures::room_noise(500, 0.0056, 1),
        fixtures::speech_like(1200, 2),
        fixtures::room_noise(2300, 0.0056, 3),
    ]);
    fixtures::write_wav(&dir.join("clip.wav"), &samples, fixtures::RATE)
}

#[test]
fn vm170_mic_file_reports_speech_start_and_end() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = clip(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"mic_file": mic.display().to_string()})));
    hold_ptt(&mut rig);
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir.path())
    );

    let start = rig.wait_for("speech_start", WAIT);
    assert!(
        start.is_some(),
        "no speech_start from the clip (its speech begins at 500 ms)"
    );
    let start_ms = start.as_ref().and_then(|v| v["t_ms"].as_u64()).unwrap_or(0);
    assert!(
        (450..=800).contains(&start_ms),
        "speech_start at {start_ms} ms; the speech begins at 500 ms (150 ms sustained)"
    );

    let end = rig.wait_for("speech_end", WAIT);
    assert!(
        end.is_some(),
        "no speech_end from the clip (its speech ends at 1700 ms, then 1000 ms of silence)"
    );
    let end = end.unwrap_or_default();
    let end_ms = end["t_ms"].as_u64().unwrap_or(0);
    assert!(
        (2600..=3300).contains(&end_ms),
        "speech_end decided at {end_ms} ms; expected about 2700 ms"
    );
    let voiced = end["voiced_ms"].as_u64().unwrap_or(0);
    assert!(
        (1000..=1400).contains(&voiced),
        "voiced_ms {voiced}; the clip has 1200 ms of speech"
    );
    let audio = end["audio_ms"].as_u64().unwrap_or(0);
    assert!(
        (voiced..=1600).contains(&audio),
        "audio_ms {audio} is not the utterance of about 1200 ms"
    );

    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn vm170_mic_file_opens_no_device() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = clip(dir.path());
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"mic_file": mic.display().to_string()})));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open, so the open was not run"
    );
    let events = rig.drain(Duration::from_secs(3));
    let faults = device_faults(&events);
    assert!(
        faults.is_empty(),
        "a device or a device fault was reported with mic_file: {faults:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// A WAV whose `fmt ` chunk is `fmt_size` bytes long (the 16 real bytes, or a short chunk), then a data chunk of `samples`.
fn wav_with_fmt_size(path: &Path, fmt_size: u32, samples: &[i16]) -> PathBuf {
    let data_len = u32::try_from(samples.len() * 2).expect("a clip fits a WAV");
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(4 + 8 + fmt_size + 8 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&fmt_size.to_le_bytes());
    // The first 8 bytes of a PCM fmt body: format, channels, rate. Anything past them is padding of the short chunk.
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&fixtures::RATE.to_le_bytes());
    out.resize(out.len() + (fmt_size as usize).saturating_sub(8), 0);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).expect("write the WAV");
    path.to_path_buf()
}

#[test]
fn wav_fmt_chunk_shorter_than_16_is_a_mic_file_error() {
    // Review finding 1: a fmt chunk of 8 bytes panicked the mic thread at fmt[14]; no mic_file error was sent.
    let dir = tempfile::tempdir().expect("a temp folder");
    let mic = wav_with_fmt_size(
        &dir.path().join("short-fmt.wav"),
        8,
        &fixtures::room_noise(500, 0.0056, 5),
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({"mic_file": mic.display().to_string()})));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready after open\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    let fault = rig.wait_for("error", WAIT);
    let kind = fault.as_ref().map(|v| v["kind"].clone());
    assert_eq!(
        kind,
        Some(json!("mic_file")),
        "a fmt chunk of 8 bytes must be a mic_file error event, not a dead mic thread\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
