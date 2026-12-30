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
    session.speak(say(2, "Hello."));
    assert_eq!(played(&emitted()), [(2, "no_output")]);
    session.synth_done(synth(Some(3), Ok(vec![0; 14_400])));
    assert_eq!(played(&emitted()), [(3, "no_output")]);
    assert!(!session.queue.pending_of(3));
}

fn say(generation: u64, text: &str) -> Request {
    Request {
        generation: Some(generation),
        text: text.into(),
        voice: "v".into(),
        speed: 1.0,
        ahead: false,
    }
}

fn synth(generation: Option<u64>, result: Result<Vec<i16>, ClientError>) -> Synth {
    Synth {
        request: Request {
            generation,
            text: "Checking.".into(),
            voice: "v".into(),
            speed: 1.0,
            ahead: false,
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
    session.speak(say(1, "Checking."));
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

/// The user spoke over the reply: it waits, and goes on from the same sample when it was no words.
#[test]
fn a_held_reply_goes_on_where_it_was_and_may_be_interrupted_again() {
    let mut session = session();
    session.headphones = true;
    session.arm_barge();
    #[expect(clippy::cast_precision_loss, reason = "a small index")]
    let ramp: Vec<f32> = (0..FRAME * 40).map(|i| (i / FRAME) as f32 / 100.0).collect();
    session.queue.enqueue(1, ramp);
    let confirms = |session: &mut Session| {
        let _ = emitted();
        for i in 0..10 {
            session.barge_frame(i * FRAME as u64, true);
        }
        emitted()
            .iter()
            .filter(|e| matches!(e, Event::BargeConfirm { .. }))
            .count()
    };
    session.frame(&[0; FRAME]);
    session.frame(&[0; FRAME]);
    assert_eq!(confirms(&mut session), 1);
    session.hold(true);
    for _ in 0..5 {
        session.frame(&[0; FRAME]);
    }
    assert_eq!(confirms(&mut session), 0, "once for a reply");
    session.hold(false);
    session.frame(&[0; FRAME]);
    assert!(
        !emitted()
            .iter()
            .any(|e| matches!(e, Event::Speaking { .. } | Event::Played { .. })),
        "the same sentence: it neither ended nor began"
    );
    let at = |frame: usize| (session.recorded[frame * FRAME] * 100.0).round();
    assert_eq!([at(1), at(2), at(6), at(7)], [1.0, 0.0, 0.0, 2.0]);
    assert_eq!(confirms(&mut session), 1, "the user may still interrupt");
    // A held reply that is stopped does not hold back the next one.
    session.hold(true);
    session.stop(1);
    session.hold(false);
    session.queue.enqueue(2, vec![0.5; FRAME]);
    session.frame(&[0; FRAME]);
    assert!(session.recorded.last().is_some_and(|s| *s > 0.4));
}

/// A canceller that was just loaded lets the reply through for a moment, and headphones that are being pulled out are
/// speakers already.
#[test]
fn the_mic_is_closed_over_a_reply_until_it_is_known_not_to_hear_it() {
    let mut session = session();
    session.queue.enqueue(1, vec![0.2; FRAME * 300]);
    session.aec = super::Aec::Ok;
    session.converging = super::CONVERGE;
    for _ in 0..super::CONVERGE / FRAME as u64 {
        session.frame(&[0; FRAME]);
        assert!(session.gate_closed);
    }
    session.frame(&[0; FRAME]);
    session.frame(&[0; FRAME]);
    assert!(!session.gate_closed, "8 s of the reply later");
    session.aec = super::Aec::Missing;
    session.headphones = true;
    session.frame(&[0; FRAME]);
    assert!(!session.gate_closed);
    session.devices_changed(Instant::now());
    session.frame(&[0; FRAME]);
    assert!(session.gate_closed, "a device changed: nobody has looked yet");
}

/// The settings of a `configure` line.
fn settings(line: &str) -> crate::protocol::Open {
    match crate::protocol::decode_command(line).unwrap() {
        crate::protocol::Command::Configure(open) => open,
        other => panic!("not settings: {other:?}"),
    }
}

/// A change of the speed or the silence must not interrupt the call: only another device, or what counts as headphones, has
/// the devices opened again. Here no tool can be started, so that shows as an error.
#[test]
fn the_devices_are_opened_again_only_when_a_setting_of_theirs_changed() {
    let settings_of = |device: Option<&str>, headphones: bool, ignores: Option<bool>| {
        let mut open =
            settings(r#"{"cmd":"configure","device_in":null,"device_out":null,"mode":"open_mic","silence_ms":700}"#);
        open.device_out = device.map(str::to_owned);
        open.barge_in_without_canceller = Some(headphones);
        open.ignore_other_audio = ignores;
        open
    };
    let settings = |device, headphones| settings_of(device, headphones, None);
    let mut session = session();
    let mut reopens = |open| {
        let _ = emitted();
        session.configure(&open, Instant::now());
        errors(&emitted()).contains(&"no_output")
    };
    assert!(!reopens(settings(Some("desk"), false)), "the rig has no devices");
    session.live = true;
    let mut reopens = |open| {
        let _ = emitted();
        session.configure(&open, Instant::now());
        (errors(&emitted()).contains(&"no_output"), session.unknown_is_headphones)
    };
    assert_eq!(reopens(settings(Some("desk"), false)), (false, false), "nothing new");
    assert_eq!(reopens(settings(Some("phones"), false)), (true, false));
    assert_eq!(reopens(settings(Some("phones"), true)), (true, true));
    assert_eq!(reopens(settings(Some("phones"), true)), (false, true));
    assert_eq!(reopens(settings_of(Some("phones"), true, Some(false))), (true, true));
    assert_eq!(reopens(settings_of(Some("phones"), true, Some(false))), (false, true));
}

/// The reply is on the speakers too: its words are told from the user's by rules of their own. And the plain mic is as
/// closed as the other one.
#[test]
fn beside_the_mic_the_reply_is_left_out_and_a_closed_mic_keeps_nothing() {
    let mut session = session();
    session.aec = super::Aec::Ok;
    session.turn.start(0, 0);
    session.room_frame(&[7; FRAME]);
    session.plain_frame(&[8; FRAME]);
    session.queue.enqueue(1, vec![0.2; FRAME]);
    session.frame(&[0; FRAME]);
    session.room_frame(&[7; FRAME]);
    for _ in 0..12 {
        session.frame(&[0; FRAME]);
    }
    session.room_frame(&[7; FRAME]);
    session.command(crate::protocol::Command::Mute { on: true });
    session.frame(&[0; FRAME]);
    session.plain_frame(&[9; FRAME]);
    let (room, plain) = session.turn.beside();
    assert_eq!(room, [[7; FRAME], [0; FRAME], [7; FRAME]].concat());
    assert_eq!(plain, [8; FRAME]);
}

/// The room sounds of a reply for 300 ms after its last sample. What is heard then may still be the reply.
#[test]
fn the_user_is_alone_once_the_room_has_fallen_silent() {
    let mut session = session();
    session.aec = super::Aec::Ok;
    session.queue.enqueue(1, vec![0.2; FRAME]);
    let mut alone = Vec::new();
    for _ in 0..13 {
        session.frame(&[0; FRAME]);
        alone.push(session.turn.is_alone());
    }
    // One frame of the reply and 300 ms are 332 ms; what comes out of the front end is a frame old.
    let first = alone.iter().position(|alone| *alone);
    assert_eq!(first, Some(12), "{alone:?}");
}

/// The operator turned the setting off in the file, and voice went on with the old one.
#[test]
fn new_settings_are_taken_over_while_voice_is_on() {
    let mut session = session();
    session.headphones = true;
    session.arm_barge();
    session.queue.enqueue(1, vec![0.2; FRAME * 9]);
    session.frame(&[0; FRAME]);
    assert!(session.barge.armed());
    let line = r#"{"cmd":"configure","device_in":null,"device_out":null,"mode":"open_mic","silence_ms":700,"barge_in":false,"tts_url":"http://127.0.0.1:2"}"#;
    session.configure(&settings(line), Instant::now());
    assert!(!session.barge.armed());
    assert!(session.queue.pending_of(1), "the reply goes on");
    assert_eq!(session.tts_name, "http://127.0.0.1:2");
    assert!(session.tts.is_some());
    for i in 0..10 {
        session.hear(&[SAID; FRAME], i * FRAME as u64, true, true);
    }
    let _ = emitted();
    for i in 10..34 {
        session.hear(&[0.0; FRAME], i * FRAME as u64, true, false);
    }
    assert!(emitted().iter().any(|e| matches!(e, Event::SpeechEnd { .. })), "700 ms");
}

/// The first sentence after a while took the speech service seconds. It is woken while the user still speaks.
#[test]
fn a_speech_service_that_was_idle_is_woken_while_the_user_speaks() {
    let t = Instant::now();
    let mut session = session();
    session.tts = Some(Endpoint::parse("http://127.0.0.1:1").unwrap());
    session.tts_voice = Some(("v".into(), 1.0));
    session.tts_asked = Some(t);
    session.wake_speech(t + super::TTS_COLD);
    assert!(session.speech.is_idle(), "it spoke a minute ago");
    session.wake_speech(t + super::TTS_COLD * 2);
    assert!(!session.speech.is_idle(), "it is asked for a word nobody hears");
}

/// "Yes" is an answer for ten seconds after a reply. After that a sound that short is a cough.
#[test]
fn a_short_word_answers_a_reply_for_ten_seconds() {
    let mut session = session();
    assert!(!session.answers(0), "nothing was said yet");
    session.replied = Some(1000);
    assert!(session.answers(1000 + super::ANSWER_WITHIN - 1));
    assert!(!session.answers(1000 + super::ANSWER_WITHIN));
}

/// What a route makes of the canceller and the headphones, in each combination the route can arrive in.
#[test]
fn a_route_sets_headphones_and_convergence_from_the_canceller_and_the_output() {
    let route = |kind: crate::route::Kind| crate::route::Route {
        sink: Some("speakers".into()),
        label: "Desk Speakers".into(),
        kind,
        source: Some("mic".into()),
        heard: Some("speakers".into()),
    };
    let mut s = session();
    s.unknown_is_headphones = true;
    s.apply_route(&route(crate::route::Kind::Unknown), false);
    assert_eq!((s.headphones, s.aec, s.converging), (true, super::Aec::Missing, 0));
    s.apply_route(&route(crate::route::Kind::Unknown), true);
    assert_eq!(
        (s.headphones, s.aec, s.converging),
        (false, super::Aec::Ok, super::CONVERGE)
    );
    // A speaker output with no canceller is no headphone, and nothing converges.
    s.apply_route(&route(crate::route::Kind::Speakers), false);
    assert_eq!((s.headphones, s.aec, s.converging), (false, super::Aec::Missing, 0));
    // Headphones that were cancelled already: no convergence wait.
    s.apply_route(&route(crate::route::Kind::Headphones), true);
    assert_eq!((s.headphones, s.aec, s.converging), (true, super::Aec::Ok, 0));
}

/// Over music the plain mic is heard, but not while a reply sounds: the mic before the canceller hears the reply.
#[test]
fn the_plain_mic_counts_as_voice_over_music_and_not_over_a_reply() {
    let mut s = session();
    s.ear.hears_for_test(true);
    s.sounds_until = 4096;
    s.timeline = 0;
    s.frame(&[0; FRAME]);
    assert!(!s.was_voiced(), "a reply sounds: the plain mic is not his");
    s.timeline = 8192;
    s.frame(&[0; FRAME]);
    assert!(
        s.was_voiced(),
        "no reply sounds and other audio plays: a voice in the plain mic is his"
    );
    s.ear.hears_for_test(false);
    s.frame(&[0; FRAME]);
    assert!(!s.was_voiced(), "nothing heard in the plain mic");
}
