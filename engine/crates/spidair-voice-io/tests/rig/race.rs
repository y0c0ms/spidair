//! The P2 race tests (VM-170, VM-171, F2, F14-adjacent device loss): a sink suspended before playback, a sink lost in the
//! middle of playback, and a stalled capture source. Each must end with an event (never a hang, never invented silence).

use super::{Rig, WAIT, fixtures, open_cmd};
#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// The sentence `s1` (2.5 s, 24 kHz) and the room folder of a rig run.
fn sentence_folder(dir: &Path, seconds_ms: u32) -> PathBuf {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, seconds_ms, 31, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    pcm_dir
}

/// A silent-room clip of `ms` milliseconds as WAV bytes (the bytes a FIFO carries).
#[cfg(unix)]
fn room_wav_bytes(dir: &Path, ms: u32, seed: u64) -> Vec<u8> {
    let path = fixtures::write_wav(
        &dir.join(format!("room-{seed}.wav")),
        &fixtures::room_noise(ms, 0.0056, seed),
        fixtures::RATE,
    );
    std::fs::read(path).expect("read the fixture WAV")
}

/// Waits for an `error` event of `kind` within `timeout`; the other errors are skipped (the FIFO test uses it: unix only).
#[cfg(unix)]
fn wait_error(rig: &mut Rig, kind: &str, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let event = rig.wait_for("error", left)?;
        if event["kind"] == kind {
            return Some(event);
        }
    }
    None
}

#[test]
fn p2_race_sink_suspended_before_playback_recovers() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let pcm_dir = sentence_folder(dir.path(), 1500);
    let mic = fixtures::write_wav(
        &dir.path().join("mic.wav"),
        &fixtures::room_noise(3000, 0.0056, 41),
        fixtures::RATE,
    );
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

    rig.send(&json!({"cmd": "rig_suspend"}));
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let played = rig.wait_for("played", WAIT).unwrap_or_default();
    assert_eq!(
        played["reason"],
        json!("done"),
        "a suspended sink is started by the keep-alive before play: {played}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn p2_race_sink_suspended_mid_playback_reports_device_lost() {
    let dir = tempfile::tempdir().expect("a temp folder");
    let pcm_dir = sentence_folder(dir.path(), 3000);
    let mic = fixtures::write_wav(
        &dir.path().join("mic.wav"),
        &fixtures::room_noise(6000, 0.0056, 42),
        fixtures::RATE,
    );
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

    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    let _ = rig.drain(Duration::from_millis(400));
    rig.send(&json!({"cmd": "rig_suspend"}));
    let played = rig.wait_for("played", Duration::from_secs(5));
    let played =
        played.unwrap_or_else(|| panic!("no played after the sink was lost: a hang\n{}", Rig::stderr(dir.path())));
    assert_eq!(played["gen"], json!(1), "played names the generation");
    assert_eq!(
        played["reason"],
        json!("device_lost"),
        "the lost sink ends playback with device_lost"
    );
    assert!(
        rig.wait_for("device", Duration::from_secs(2))
            .is_some_and(|d| d["event"] == "lost"),
        "the device loss is also reported"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

/// The FIFO version of the stall (unix only: mkfifo). The same watchdog is tested on every OS by the unit test in
/// `src/rig.rs` (`p2_race_source_stalled_emits_error_not_silence`), which drives the source as a channel that stops sending.
#[cfg(unix)]
#[test]
fn p2_race_source_stalled_emits_error_not_silence() {
    let dir = tempfile::tempdir().expect("a temp folder");
    // A short sentence: a helper that makes up one frame on each 100 ms tick of its loop would play it out in a second.
    let pcm_dir = sentence_folder(dir.path(), 300);
    let fifo = dir.path().join("mic.fifo");
    let made = Command::new("mkfifo").arg(&fifo).status().expect("run mkfifo");
    assert!(made.success(), "mkfifo failed");
    let first = room_wav_bytes(dir.path(), 1000, 43);
    let rest = room_wav_bytes(dir.path(), 1500, 44);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({
        "mic_file": fifo.display().to_string(),
        "sink": "voice_rig_sink",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready\n{}",
        Rig::stderr(dir.path())
    );

    // The writer sends the header and one second, then holds the FIFO open and sends nothing until the test says so. The
    // rest is sent only after the test has checked the stalled sink: no wall-clock window decides when the source resumes.
    let writer_fifo = fifo;
    let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .open(&writer_fifo)
            .expect("open the FIFO");
        out.write_all(&first).expect("write the first second");
        out.flush().expect("flush");
        let _ = resume_rx.recv();
        out.write_all(&rest[44..]).expect("write the rest");
        std::thread::sleep(Duration::from_secs(30));
    });

    // The watchdog's budget is explicit (the helper's own clock is its frames; a slow run takes longer to report).
    let stalled = wait_error(&mut rig, "source_stalled", Duration::from_secs(60));
    assert!(
        stalled.is_some(),
        "a stalled source must report source_stalled\n{}",
        Rig::stderr(dir.path())
    );

    // While the source is stalled the sink does not advance: a sentence queued now does not play out on invented frames.
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    // Four seconds: on invented frames the sentence would have played by now.
    let during = rig.drain(Duration::from_secs(4));
    assert!(
        !during.iter().any(|v| v["ev"] == "played"),
        "a stalled source must not play silence on invented frames: {during:?}"
    );

    // The source resumes: the queued sentence plays to its end.
    let _ = resume_tx.send(());
    let played = rig.wait_for("played", Duration::from_secs(60));
    assert!(
        played.is_some_and(|v| v["reason"] == "done"),
        "the sentence plays once frames resume"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    drop(writer);
}
