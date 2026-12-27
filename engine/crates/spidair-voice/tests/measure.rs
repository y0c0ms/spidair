//! Headless measurements of the agent path, fake sink (no speech service is reached). Ignored by default:
//! `cargo test -p spidair-voice --test measure -- --ignored --nocapture`. Writes the numbers to
//! `VOICE_METRICS_OUT` (default ~/works/voice-metrics-p4-20261220.json). Nothing here is a speech measurement; the
//! TTS round trip uses a loopback fake, so its word error rate is 0 by construction and is recorded as such.

use std::time::Instant;

use spidair_voice::tts_check;
use spidair_voice::turn::{Event, Turn};

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

#[test]
#[ignore = "measurement: run with --ignored"]
fn measure_agent_path_headless() {
    // 1. Acknowledgement latency: from the end-of-utterance decision to the acknowledgement chosen and queued.
    let mut ack_ms = Vec::new();
    for id in 0..2000u64 {
        let mut turn = Turn::new();
        turn.apply(Event::VoiceOn);
        let t0 = Instant::now();
        turn.apply(Event::UtteranceEnd {
            id,
            text: "open the file".into(),
        });
        let started = turn.acks_played();
        ack_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(started, vec![id], "the acknowledgement starts at the decision");
    }
    let ack_max = ack_ms.iter().copied().fold(0.0_f64, f64::max);
    // 2. End of speech to first audio, from the decision: the same path with the fake sink (the first sentence queued
    //    and started in the same call).
    let mut first_audio_ms = Vec::new();
    for _ in 0..2000 {
        let mut turn = Turn::new();
        turn.apply(Event::VoiceOn);
        turn.start_run();
        let generation = turn.generation();
        let t0 = Instant::now();
        turn.apply(Event::TtsReady {
            generation,
            sentence: "The tests pass.".into(),
        });
        assert_eq!(turn.started().len(), 1);
        first_audio_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    // 3. TTS round trip at the three speeds, loopback fake (no synthesis, no transcription).
    let mut round_trip = Vec::new();
    for speed in [1.0_f32, 1.25, 1.5] {
        let outcome = tts_check::run(
            speed,
            "am_michael",
            |text, _, _| Ok(text.as_bytes().to_vec()),
            |bytes| Ok(String::from_utf8_lossy(bytes).into_owned()),
        );
        round_trip.push(format!(
            "{{\"speed\":{speed},\"wer\":{},\"inserted\":{}}}",
            outcome.wer, outcome.inserted
        ));
        assert!(outcome.passed);
    }
    let json = format!(
        "{{\"date\":\"2026-12-20\",\"sink\":\"fake (in-process, no speech service reached)\",\"services\":\"down or not configured: not measured\",\"ack_latency_ms\":{{\"median\":{:.4},\"max\":{:.4},\"target_ms\":150,\"n\":{}}},\"end_of_speech_to_first_audio_ms\":{{\"median\":{:.4},\"note\":\"in-process queue path only; not a speech measurement\"}},\"tts_round_trip_loopback\":[{}],\"private_clips\":\"skipped: VOICE_PRIVATE_CLIPS unset\"}}\n",
        median(ack_ms.clone()),
        ack_max,
        ack_ms.len(),
        median(first_audio_ms),
        round_trip.join(",")
    );
    let out = std::env::var("VOICE_METRICS_OUT").unwrap_or_else(|_| {
        format!(
            "{}/build/voice-metrics-p4-20261220.json",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    std::fs::write(&out, &json).expect("write the metrics file");
    println!("{json}");
}
