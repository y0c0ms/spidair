//! A closed mic is closed (`mute`, `gate`, the talk key up), through the helper: nothing said then starts an utterance or
//! reaches the speech service, and a stop ends a sentence in the middle.

use super::fixtures::{RATE, samples_for};
use super::p3::{Fake, clip, count_ev, finals, fixed, pump, quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::time::Duration;

/// Speech with the mic closed by `mode` and `shut`, then again after `open`: only the second is heard.
fn closed_then_open(mode: &str, shut: Option<Value>, open: &Value) {
    let stt = Fake::start(fixed("the words"));
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(
        dir.path(),
        "twice.wav",
        &[quiet(300), voice(2500, 41), quiet(3500), voice(1500, 42), quiet(1500)],
    );
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "stt_url": stt.url, "mode": mode })));
    if let Some(shut) = shut {
        rig.send(&shut);
    }
    assert!(rig.wait_for("ready", WAIT).is_some());
    // The start-up check of the vocabulary is two requests of its own.
    let before = pump(&mut rig, Duration::from_secs(4), |_| false);
    assert_eq!(count_ev(&before, "speech_start"), 0, "closed: {before:?}");
    let checks = stt.count();
    rig.send(open);
    let after = pump(&mut rig, Duration::from_secs(10), |e| !finals(e).is_empty());
    assert_eq!(count_ev(&after, "speech_start"), 1, "open: {after:?}");
    assert_eq!(finals(&after).len(), 1);
    assert!(stt.count() > checks);
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}

#[test]
fn a_muted_mic_hears_nothing_until_it_is_unmuted() {
    closed_then_open(
        "open_mic",
        Some(json!({"cmd": "mute", "on": true})),
        &json!({"cmd": "mute", "on": false}),
    );
}

#[test]
fn a_gated_mic_hears_nothing_until_the_gate_opens() {
    closed_then_open(
        "open_mic",
        Some(json!({"cmd": "gate", "on": true})),
        &json!({"cmd": "gate", "on": false}),
    );
}

#[test]
fn push_to_talk_hears_only_with_the_key_down() {
    closed_then_open("push_to_talk", None, &json!({"cmd": "ptt", "down": true}));
}

#[test]
fn a_stop_in_mid_sentence_ends_it_at_once() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("a temp folder: {e}"));
    let mic = clip(dir.path(), "quiet.wav", &[quiet(500)]);
    // Ten seconds of a sentence at 24 kHz.
    let pcm: Vec<u8> = vec![0x10; samples_for(RATE, 10_000) * 3];
    std::fs::write(dir.path().join("long.pcm"), pcm).unwrap_or_else(|e| panic!("write the sentence: {e}"));
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(&json!({ "mic_file": mic, "rig_pcm_dir": dir.path() })));
    rig.send(&json!({"cmd": "play", "gen": 1, "pcm_ref": "long"}));
    assert!(rig.wait_for("speaking", WAIT).is_some());
    rig.send(&json!({"cmd": "stop", "gen": 1}));
    let played = rig.wait_for("played", Duration::from_secs(5)).unwrap_or_default();
    assert_eq!((&played["gen"], &played["reason"]), (&json!(1), &json!("stopped")));
    assert!(rig.finish(WAIT), "the helper did not exit after close");
}
