//! Review finding 3 (F1 and F2 probes): the probe's window is 40 to 90 percent of the tone itself, not of the moment the
//! probe was asked. A sentence queued ahead of the probe plays first and the tone follows it; the result comes after the
//! tone, and its ERLE is the same as the probe alone.

use super::{Rig, WAIT, fixtures, open_cmd};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The mic clip (room noise) and the sentence `s1` (2.5 s, 24 kHz) in `dir`; returns the mic and the sentence folder.
fn clip_and_sentence(dir: &Path) -> (PathBuf, PathBuf) {
    let pcm_dir = dir.join("pcm");
    std::fs::create_dir_all(&pcm_dir).expect("create the pcm folder");
    let sentence = fixtures::speech_like_at(fixtures::TTS_RATE, 2500, 21, 0.3);
    std::fs::write(pcm_dir.join("s1.pcm"), fixtures::pcm_bytes(&sentence)).expect("write the sentence");
    let mic = fixtures::write_wav(
        &dir.join("room.wav"),
        &fixtures::room_noise(10_000, 0.0056, 23),
        fixtures::RATE,
    );
    (mic, pcm_dir)
}

fn start(dir: &Path) -> Rig {
    let (mic, pcm_dir) = clip_and_sentence(dir);
    let mut rig = Rig::start(dir);
    rig.send(&open_cmd(&json!({
        "mic_file": mic.display().to_string(),
        "sink": "voice_rig_reference",
        "reference_map": "aux",
        "rig_pcm_dir": pcm_dir.display().to_string()
    })));
    assert!(
        rig.wait_for("ready", WAIT).is_some(),
        "no ready\nstderr:\n{}",
        Rig::stderr(dir)
    );
    rig
}

/// The events in the order they arrive, up to and including the first `probe_result` (or to `timeout`).
fn events_until_result(rig: &mut Rig, timeout: Duration) -> Vec<Value> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Some(event) = rig.next_event(left) else {
            break;
        };
        let done = event["ev"] == "probe_result";
        out.push(event);
        if done {
            break;
        }
    }
    out
}

#[test]
fn f3_probe_window_follows_the_tone_not_the_request() {
    let alone_dir = tempfile::tempdir().expect("a temp folder");
    let mut alone = start(alone_dir.path());
    alone.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    let alone_erle = alone
        .wait_for("probe_result", Duration::from_secs(30))
        .and_then(|v| v["erle_db"].as_f64())
        .unwrap_or(f64::NAN);
    assert!(alone.finish(WAIT), "the helper did not exit after close");

    let queued_dir = tempfile::tempdir().expect("a temp folder");
    let mut queued = start(queued_dir.path());
    queued.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "s1"}));
    queued.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    // The events come in the order the helper wrote them, up to the probe's result: the helper's own timing (frames, not
    // seconds), with an explicit budget for a slow run.
    let events: Vec<Value> = events_until_result(&mut queued, Duration::from_secs(60));
    let played = events
        .iter()
        .position(|v| v["ev"] == "played" && v["gen"] == json!(1) && v["reason"] == json!("done"));
    let result = events.iter().position(|v| v["ev"] == "probe_result");
    let Some(result) = result else {
        panic!(
            "no probe_result after a sentence queued ahead of the probe\nstderr:\n{}",
            Rig::stderr(queued_dir.path())
        );
    };
    assert!(
        played.is_some_and(|p| p < result),
        "the sentence ends before the tone; the probe's result must come after the tone, not before it (F3): {events:?}"
    );
    let queued_erle = events[result]["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(
        (queued_erle - alone_erle).abs() <= 2.0,
        "a sentence ahead of the probe shifted its window: ERLE {queued_erle:.1} dB, the probe alone {alone_erle:.1} dB"
    );
    assert!(queued.finish(WAIT), "the helper did not exit after close");
}

/// The next `error` event of kind `probe_busy` (the other errors are skipped), within `timeout`.
fn wait_probe_busy(rig: &mut Rig, timeout: Duration) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let event = rig.wait_for("error", left)?;
        if event["kind"] == json!("probe_busy") {
            return Some(event);
        }
    }
    None
}

#[test]
fn probe_while_one_is_in_flight_is_refused_with_probe_busy() {
    // Review finding 3: a second probe overwrote the first one's window, so the first result was lost and the window could
    // anchor on the first tone. A probe asked while one is in flight is refused (`probe_busy`); the first is unchanged.
    //
    // The timing is the helper's own, not the wall clock's: the refusal is emitted as soon as the second command is read,
    // which is before the first tone can have played out on the mic clock, and the first `probe_result` comes when its
    // tone has ended on the timeline (frames, not seconds). So the test waits for those events, with no fixed window; a
    // slow run (coverage) only takes longer.
    let alone_dir = tempfile::tempdir().expect("a temp folder");
    let mut alone = start(alone_dir.path());
    alone.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    let alone_erle = alone
        .wait_for("probe_result", Duration::from_secs(30))
        .and_then(|v| v["erle_db"].as_f64())
        .unwrap_or(f64::NAN);
    assert!(alone.finish(WAIT), "the helper did not exit after close");

    let dir = tempfile::tempdir().expect("a temp folder");
    let mut rig = start(dir.path());
    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    rig.send(&json!({"cmd": "probe", "tone_ms": 1500}));
    let busy = wait_probe_busy(&mut rig, WAIT);
    assert!(
        busy.is_some(),
        "the second probe, asked while the first is in flight, is refused with probe_busy\nstderr:\n{}",
        Rig::stderr(dir.path())
    );
    let result = rig.wait_for("probe_result", Duration::from_secs(30));
    let Some(result) = result else {
        panic!(
            "no probe_result for the first probe\nstderr:\n{}",
            Rig::stderr(dir.path())
        );
    };
    let erle = result["erle_db"].as_f64().unwrap_or(f64::NAN);
    assert!(
        (erle - alone_erle).abs() <= 2.0,
        "the refused second probe moved the first window: ERLE {erle:.1} dB, the probe alone {alone_erle:.1} dB"
    );

    // Nothing else is measured: closing the helper ends its output, and no second probe_result is in it.
    rig.send(&json!({"cmd": "close"}));
    let rest: Vec<Value> = rig.drain(WAIT);
    assert!(
        !rest.iter().any(|v| v["ev"] == "probe_result"),
        "two probes back to back give one probe_result (the first): {rest:?}"
    );
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
