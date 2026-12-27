//! What the session keeps, drops and says when the mic is closed, the speech service refuses, or a device tool stops.

use super::{Endpoint, FRAME, Session};
use crate::clients::{ClientError, Stt};
use crate::protocol::Event;
use crate::rig::{Synth, emitted};
use crate::speak_queue::{Audio, Request};
use crate::transcribe::{Done, Turn};
use spidair_voice::tts::SAMPLE_RATE;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOUD: f32 = 0.9;
const SAID: f32 = 0.2;

/// A session with a speech service that is asked nothing (its port is closed).
fn session() -> Session {
    let mut session = Session::for_test();
    let stt = Stt::new(Endpoint::parse("http://127.0.0.1:1").unwrap(), None, None);
    session.turn = Turn::new(Some(Arc::new(stt)), std::sync::mpsc::channel().0);
    session.ptt_mode = false;
    session
}

/// `n` frames of `level` from frame `at` on; the next frame's number.
fn hear(session: &mut Session, at: u64, n: u64, level: f32, forwarded: bool) -> u64 {
    for i in at..at + n {
        session.hear(&[level; FRAME], i * FRAME as u64, forwarded, forwarded);
    }
    at + n
}

fn errors(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { kind, .. } => Some(kind.as_str()),
            _ => None,
        })
        .collect()
}

fn played(events: &[Event]) -> Vec<(u64, &str)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Played { generation, reason, .. } => Some((*generation, reason.as_str())),
            _ => None,
        })
        .collect()
}

/// The utterance began up to a second before the unmute: private words were sent to the speech service.
#[test]
fn an_utterance_holds_nothing_that_was_said_while_the_mic_was_closed() {
    let mut session = session();
    let at = hear(&mut session, 0, 4, SAID, true);
    let at = hear(&mut session, at, 60, LOUD, false);
    let at = hear(&mut session, at, 4, SAID, true);
    assert!(session.turn.heard().is_none(), "four frames are no start");
    let at = hear(&mut session, at, 2, SAID, true);
    let heard = session.turn.heard().expect("the utterance is open");
    assert_eq!(heard.len(), 6 * FRAME, "what was said since the mic opened");
    assert!(heard.iter().all(|s| *s < 7000), "and nothing from before");
    // A mute in the middle closes it.
    hear(&mut session, at, 1, LOUD, false);
    assert!(session.turn.heard().is_none());
}

#[test]
fn the_mic_stays_closed_for_the_audio_still_on_its_way_when_it_is_opened() {
    let mut session = session();
    assert!(!session.shut());
    session.switches.mute = true;
    assert!(session.shut());
    session.switches.mute = false;
    assert_eq!([session.shut(), session.shut(), session.shut()], [true, true, false]);
    session.switches.gate = true;
    assert!(session.shut());
    session.switches.gate = false;
    let _ = (session.shut(), session.shut());
    assert!(!session.shut());
    session.ptt_mode = true;
    assert!(session.shut(), "the talk key is up");
    session.switches.ptt = true;
    let _ = (session.shut(), session.shut());
    assert!(!session.shut(), "the talk key is down");
}

#[test]
fn what_is_said_while_the_service_is_down_is_not_put_before_the_next_utterance() {
    let mut session = session();
    let at = hear(&mut session, 0, 4, LOUD, true);
    let refuse = |result| Done::Final {
        seq: 0,
        voiced_ms: 1000,
        result,
    };
    session.stt_done(refuse(Err(ClientError::Refused)));
    let at = hear(&mut session, at, 20, LOUD, true);
    session.stt_done(refuse(Ok("back".into())));
    let at = hear(&mut session, at, 4, SAID, true);
    assert!(session.turn.heard().is_none(), "the run of before is forgotten");
    hear(&mut session, at, 1, SAID, true);
    let heard = session.turn.heard().expect("the utterance is open");
    assert_eq!(heard.len(), 5 * FRAME);
    assert_eq!(errors(&emitted()), ["stt_down"]);
}

/// The capture tool stopped: the open utterance was never closed, and voice stayed on, deaf.
#[test]
fn a_mic_that_stops_closes_the_utterance_and_is_said_once() {
    let mut session = session();
    session.live = true;
    session.mic_live = true;
    hear(&mut session, 0, 20, SAID, true);
    let _ = emitted();
    let t = Instant::now();
    let told = session.mic_fault("parec stopped".into(), t);
    assert!(
        matches!(told, Some(Event::Error { kind, detail }) if kind == "source_stalled" && detail == "parec stopped")
    );
    assert!(matches!(emitted()[..], [Event::SpeechEnd { .. }]));
    assert!(!session.mic_live(), "no watchdog while it is opened again");
    assert_eq!(session.mic_fault("again".into(), t), None);
    assert_eq!(session.mic_lost("again".into(), t), None);
    // A frame: it is back.
    session.frame(&[0; FRAME]);
    session.frame(&[0; FRAME]);
    let back = emitted()
        .iter()
        .filter(|e| matches!(e, Event::Notice { kind, .. } if kind == "mic_back"))
        .count();
    assert_eq!(back, 1);
    // No frame for twelve seconds: it is not.
    assert!(session.mic_fault("parec stopped".into(), t).is_some());
    assert!(!session.follow_devices(t));
    assert_eq!(errors(&emitted()), Vec::<&str>::new());
    assert!(!session.follow_devices(t + Duration::from_secs(12)));
    assert_eq!(errors(&emitted()), ["no_input"]);
}

#[test]
fn a_clip_that_cannot_be_read_is_named_and_closes_the_utterance() {
    let mut session = session();
    hear(&mut session, 0, 20, SAID, true);
    let _ = emitted();
    let told = session.mic_fault("read failed".into(), Instant::now());
    assert!(matches!(told, Some(Event::Error { kind, .. }) if kind == "mic_file"));
    assert!(matches!(emitted()[..], [Event::SpeechEnd { .. }]));
}

/// The sentences were reported as spoken when nothing played them.
#[test]
fn with_no_speaker_sentences_wait_for_the_repair_and_are_then_reported_as_not_played() {
    let mut session = session();
    session.live = true;
    session.repair.following = true;
    session.tts = Some(Endpoint::parse("http://127.0.0.1:1").unwrap());
    session.queue.enqueue(1, vec![0.5; FRAME]);
    let t = Instant::now();
    assert_eq!(session.output_fault("paplay stopped".into(), t), None);
    assert!(session.devices_due.is_some() && session.repair.stale);
    session.frame(&[0; FRAME]);
    assert!(session.queue.pending_of(1), "it waits");
    assert_eq!(played(&emitted()), []);
    let told = session.output_fault("paplay stopped".into(), t + Duration::from_secs(1));
    assert!(matches!(told, Some(Event::Error { kind, .. }) if kind == "no_output"));
    assert_eq!(played(&emitted()), [(1, "no_output")]);
    assert!(session.repair.stale, "a device event opens them again");
    session.speak(2, "Hello.".into(), "v".into(), 1.0);
    assert_eq!(played(&emitted()), [(2, "no_output")]);
    session.synth_done(synth(Some(3), Ok(vec![0; 14_400])));
    assert_eq!(played(&emitted()), [(3, "no_output")]);
    assert!(!session.queue.pending_of(3));
}

fn synth(generation: Option<u64>, result: Result<Vec<i16>, ClientError>) -> Synth {
    Synth {
        request: Request {
            generation,
            text: "Checking.".into(),
            voice: "v".into(),
            speed: 1.0,
        },
        elapsed: Duration::ZERO,
        result: result.map(|pcm| crate::clients::Timed {
            pcm,
            word_ends_ms: None,
        }),
    }
}

/// The host waits for the end of every sentence: one failure kept the panel on "Speaking" and the progress words silent.
#[test]
fn a_sentence_that_cannot_be_spoken_is_reported_as_failed() {
    let mut session = session();
    session.speak(1, "Checking.".into(), "v".into(), 1.0);
    let events = emitted();
    assert_eq!(errors(&events), ["tts_down"], "no speech service");
    assert_eq!(played(&events), [(1, "failed")]);
    session.synth_done(synth(Some(2), Err(ClientError::Status(500))));
    assert_eq!(played(&emitted()), [(2, "failed")]);
    session.synth_done(synth(Some(3), Ok(vec![0; 10])));
    assert_eq!(played(&emitted()), [(3, "failed")], "audio far too short for its text");
    session.synth_done(synth(None, Err(ClientError::Status(500))));
    assert_eq!(emitted(), [], "a phrase rendered in advance is nobody's sentence");
    session.synth_done(synth(Some(4), Ok(vec![0; 14_400])));
    assert_eq!(played(&emitted()), [], "a good one plays first");
    assert!(session.queue.pending_of(4));
    assert_eq!(session.audio_ms[&4], 600, "14,400 samples at 24 kHz");
    session.synth_done(synth(Some(4), Ok(vec![0; 14_400])));
    assert_eq!(session.audio_ms[&4], 1200, "a second sentence of it adds to the length");
    // A stopped sentence leaves nothing behind for a later one.
    session.stop(5);
    session.synth_done(synth(Some(5), Ok(vec![0; 14_400])));
    assert!(!session.audio_ms.contains_key(&5));
}

/// A short first word is not five voiced frames in a row: 400 ms from before the onset are kept, and no more.
#[test]
fn an_utterance_starts_four_tenths_of_a_second_before_its_onset() {
    let mut session = session();
    let frame = |i: u64| i * FRAME as u64;
    for i in 0..40 {
        session.hear(&[LOUD; FRAME], frame(i), true, false);
    }
    for i in 40..45 {
        session.hear(&[SAID; FRAME], frame(i), true, true);
    }
    let heard = session.turn.heard().expect("the utterance is open");
    assert_eq!(heard.len(), 6400 + 5 * FRAME);
    assert_eq!(heard.iter().filter(|s| **s < 7000).count(), 5 * FRAME);
}

#[test]
fn a_speaker_that_stops_again_after_five_seconds_is_repaired_again() {
    let mut session = session();
    session.repair.following = true;
    let t = Instant::now();
    assert_eq!(session.output_fault("paplay stopped".into(), t), None);
    let later = t + super::OUTPUT_RETRY;
    assert_eq!(session.output_fault("paplay stopped".into(), later), None);
    let soon = later + super::OUTPUT_RETRY.checked_sub(Duration::from_millis(1)).unwrap();
    assert!(session.output_fault("paplay stopped".into(), soon).is_some());
}

#[test]
fn a_sound_server_that_went_away_is_asked_again_after_a_while() {
    let mut session = session();
    let t = Instant::now();
    session.watch_ended(t);
    assert_eq!(session.devices_due, Some(t + super::AGAIN));
}

/// The app is told how long a sentence sounds when its playback starts: the word highlight and the barge rules go by it.
#[test]
fn a_sentence_is_announced_with_the_length_of_its_audio() {
    let mut session = session();
    // One and a half seconds, so that a length in whole seconds or a remainder of the division shows.
    let samples = SAMPLE_RATE as usize * 3 / 2;
    session.queue_audio(
        7,
        Audio {
            pcm: vec![0; samples],
            word_ends_ms: None,
        },
    );
    emitted();
    session.track_playback(Some(7), 0);
    let announced: Vec<(u64, Option<u64>)> = emitted()
        .iter()
        .filter_map(|e| match e {
            Event::Speaking {
                generation, audio_ms, ..
            } => Some((*generation, *audio_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(announced, [(7, Some(1500))]);
}

/// A sentence plays at the loudness the speech service sent: half of full scale stays half of full scale.
#[test]
fn a_sentence_plays_at_the_loudness_the_speech_service_sent() {
    let mut session = session();
    let pcm = vec![i16::MAX / 2 + 1; 600];
    session.queue_audio(
        7,
        Audio {
            pcm,
            word_ends_ms: None,
        },
    );
    let played = session.queue.take(100).samples;
    assert_eq!(played, vec![0.5_f32; 100]);
}
