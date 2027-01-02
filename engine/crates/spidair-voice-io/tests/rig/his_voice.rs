//! His turn ends when he stops, although somebody goes on (operator, 2027-01-02): the clip is one voice to the detector,
//! and the fake service says whose each window is.

use super::p3::{Fake, Policy, Reply, Stamped, clip, finals, pump, quiet, voice};
use super::{Rig, WAIT, open_cmd};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn asks_for_a_speaker(body: &[u8]) -> bool {
    body.windows(13).any(|w| w == b"speaker_score")
}

/// A service whose answers name a speaker; the first `his` windows asked about are him, if it `knows` the question.
fn scorer(his: usize, knows: bool) -> Policy {
    let asked = AtomicUsize::new(0);
    Arc::new(move |seen, _| {
        let text = if asks_for_a_speaker(&seen.body) && knows {
            let him = asked.fetch_add(1, Ordering::SeqCst) < his;
            json!({"speaker": {"match": him}})
        } else {
            json!({"text": "Check the pods.", "speaker": {"score": 0.6, "accepted": true}})
        };
        Reply {
            status: 200,
            text: text.to_string(),
            delay: Duration::ZERO,
        }
    })
}

/// 14 s of voice, then quiet: the events up to the first final, and the audio of its utterance in ms.
fn heard(policy: Policy) -> (Vec<Stamped>, u64, Fake) {
    let dir = tempfile::tempdir().expect("a temp folder");
    let stt = Fake::start(policy);
    let mic = clip(dir.path(), "two.wav", &[quiet(500), voice(14_000, 4), quiet(4000)]);
    let mut rig = Rig::start(dir.path());
    rig.send(&open_cmd(
        &json!({"mic_file": mic, "stt_url": stt.url, "silence_ms": 1000}),
    ));
    let events = pump(&mut rig, WAIT * 3, |e| !finals(e).is_empty());
    let audio = of(&events, "speech_end").first().and_then(|e| e["audio_ms"].as_u64());
    assert!(rig.finish(WAIT), "the helper did not exit after close");
    let audio = audio.unwrap_or_else(|| panic!("no end: {events:?}"));
    (events, audio, stt)
}

fn of(events: &[Stamped], ev: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|(_, v)| v["ev"] == ev)
        .map(|(_, v)| v.clone())
        .collect()
}

#[test]
fn the_turn_ends_when_the_voice_is_no_longer_his() {
    let (events, audio, _) = heard(scorer(8, true));
    assert!((4000..10_000).contains(&audio), "{audio} ms: {events:?}");
}

#[test]
fn a_service_that_cannot_be_asked_is_asked_once_and_silence_ends_the_turn() {
    let (events, audio, stt) = heard(scorer(0, false));
    assert!(audio > 13_000, "{audio} ms: {events:?}");
    let asked = stt.requests().iter().filter(|r| asks_for_a_speaker(&r.body)).count();
    assert_eq!(asked, 1);
}
