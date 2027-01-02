//! Property tests of the JSON line decoder (P2, design 4.2): any bytes decode to a value or to an error, never a panic,
//! and every valid line round-trips.

use proptest::prelude::*;
use spidair_voice_io::protocol::{Command, Event, Open, command_line, decode_command, decode_event, event_line};

fn text() -> impl Strategy<Value = String> {
    "[ -~]{0,24}"
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        (text(), text()).prop_map(|(aec, reference_state)| Event::Ready { aec, reference_state }),
        (-1.0e6f64..1.0e6, text()).prop_map(|(erle_db, reference_state)| Event::ProbeResult {
            erle_db,
            reference_state
        }),
        (any::<u64>(), proptest::option::of(any::<u64>())).prop_map(|(t_ms, utt)| Event::SpeechStart { t_ms, utt }),
        (
            any::<u64>(),
            any::<u64>(),
            any::<u64>(),
            proptest::option::of(any::<u64>())
        )
            .prop_map(|(t_ms, voiced_ms, audio_ms, utt)| Event::SpeechEnd {
                t_ms,
                voiced_ms,
                audio_ms,
                utt
            }),
        (text(), text(), any::<u64>(), proptest::option::of(any::<u64>())).prop_map(|(kind, text, voiced, utt)| {
            Event::Transcript {
                kind,
                text,
                voiced_ms: Some(voiced),
                alone_ms: None,
                faint: false,
                utt,
            }
        }),
        (text(), text(), proptest::option::of(any::<u64>())).prop_map(|(kind, detail, utt)| Event::Notice {
            kind,
            detail,
            utt
        }),
        (any::<u64>(), any::<u64>(), text()).prop_map(|(generation, t_ms, reason)| Event::Played {
            generation,
            t_ms,
            reason
        }),
        (text(), text()).prop_map(|(event, name)| Event::Device { event, name }),
        (text(), text()).prop_map(|(kind, detail)| Event::Error { kind, detail }),
        (any::<u8>(), any::<u64>()).prop_map(|(level, ms)| Event::Dictation {
            event: Box::new(Event::Level { level, ms }),
        }),
    ]
}

fn command() -> impl Strategy<Value = Command> {
    prop_oneof![
        any::<u32>().prop_map(|tone_ms| Command::Probe { tone_ms }),
        (any::<u64>(), text()).prop_map(|(generation, pcm_ref)| Command::Play { generation, pcm_ref }),
        any::<u64>().prop_map(|generation| Command::Stop { generation }),
        any::<bool>().prop_map(|on| Command::Gate { on }),
        any::<bool>().prop_map(|down| Command::Ptt { down }),
        any::<bool>().prop_map(|on| Command::Mute { on }),
        Just(Command::Discard),
        any::<bool>().prop_map(|down| Command::Dictate { down }),
        any::<bool>().prop_map(|on| Command::Hold { on }),
        Just(Command::RigSuspend),
        Just(Command::Close),
        (text(), any::<u32>()).prop_map(|(mode, silence_ms)| Command::Open(Open {
            device_in: None,
            device_out: None,
            mode,
            silence_ms,
            mic_file: Some("clip.wav".into()),
            sink: None,
            reference_map: None,
            rig_suspend_sink: Some(true),
            rig_pcm_dir: None,
            stt_url: None,
            stt_model: None,
            stt_fallback_url: None,
            tts_url: None,
            barge_in: None,
            barge_in_without_canceller: None,
            ignore_other_audio: None,
            phrase_dir: None,
        })),
    ]
}

proptest! {
    /// Any bytes, read as text, decode to an event or to an error: no panic.
    #[test]
    fn proptest_decode_event_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        let line = String::from_utf8_lossy(&bytes);
        let _ = decode_event(&line);
        let _ = decode_command(&line);
    }

    /// Any JSON object-shaped text decodes or fails cleanly.
    #[test]
    fn proptest_decode_json_shapes_never_panic(key in "[a-z_]{0,8}", value in text()) {
        let line = format!("{{\"ev\":\"{key}\",\"cmd\":\"{value}\"}}");
        let _ = decode_event(&line);
        let _ = decode_command(&line);
    }

    /// A valid event line round-trips, and is one line.
    #[test]
    fn proptest_event_line_round_trips(ev in event()) {
        let line = event_line(&ev);
        prop_assert_eq!(line.matches('\n').count(), 1);
        prop_assert_eq!(decode_event(&line).expect("a valid line decodes"), ev);
    }

    /// A valid command line round-trips, and is one line.
    #[test]
    fn proptest_command_line_round_trips(cmd in command()) {
        let line = command_line(&cmd);
        prop_assert_eq!(line.matches('\n').count(), 1);
        prop_assert_eq!(decode_command(&line).expect("a valid line decodes"), cmd);
    }
}
