use super::{Answer, Dictation, GIVE_UP, LONGEST, Phase, invented, joined, loudness, meter};
use crate::clients::{ClientError, Endpoint, Stt};
use crate::dsp::FRAME;
use crate::protocol::Event;
use crate::rig::{self, Msg};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

/// A recording with no mic behind it: the test gives the frames and the answers. The service's port is closed.
struct Test {
    d: Dictation,
    t0: Instant,
    at: Duration,
    _rx: Receiver<Msg>,
}

impl Test {
    fn new() -> Self {
        let _ = emitted();
        let (tx, rx) = mpsc::channel();
        let t0 = Instant::now();
        let stt = Stt::new(Endpoint::parse("http://127.0.0.1:1").unwrap(), None, None);
        Self {
            d: Dictation::new(Some(Arc::new(stt)), tx, 7, t0),
            t0,
            at: Duration::ZERO,
            _rx: rx,
        }
    }

    fn now(&self) -> Instant {
        self.t0 + self.at
    }

    /// `ms` of a tone of `amp`, frame by frame.
    fn hear(&mut self, ms: u64, amp: i16) {
        for _ in 0..ms.div_ceil(32) {
            self.at += Duration::from_millis(32);
            let frame: Vec<i16> = (0..FRAME).map(|i| if i % 16 < 8 { amp } else { -amp }).collect();
            self.d.frame(&frame, self.now());
        }
    }

    fn wait(&mut self, ms: u64) {
        self.at += Duration::from_millis(ms);
        self.d.tick(self.now());
    }

    fn answer(&mut self, answer: Answer) {
        let now = self.now();
        self.d.answered(6, Answer::Final(Ok("of the one before".into())), now);
        self.d.answered(7, answer, now);
    }

    fn release(&mut self) {
        self.d.finish(self.now());
        self.hear(224, 3000);
        self.wait(0);
    }
}

/// What was said since the last call.
fn emitted() -> Vec<Event> {
    rig::emitted()
        .into_iter()
        .map(|event| match event {
            Event::Dictation { event } => *event,
            other => panic!("not of the dictation: {other:?}"),
        })
        .collect()
}

/// What was said, without the levels: `kind detail` or `kind: text`.
fn said() -> Vec<String> {
    emitted()
        .into_iter()
        .filter_map(|event| match event {
            Event::Level { .. } => None,
            Event::Notice { kind, detail, .. } => Some(format!("{kind} {detail}")),
            Event::Error { kind, .. } => Some(format!("error {kind}")),
            Event::Transcript { kind, text, .. } => Some(format!("{kind}: {text}")),
            other => Some(format!("{other:?}")),
        })
        .collect()
}

#[test]
fn what_was_said_is_written_down_after_the_key_goes_up() {
    let mut t = Test::new();
    t.hear(2000, 3000);
    let levels: Vec<Event> = emitted();
    assert!(
        matches!(
            levels.first(),
            Some(Event::Level {
                level: 60..=100,
                ms: 32
            })
        ),
        "the first frame says that the mic is open: {levels:?}"
    );
    assert_eq!(levels.len(), 21, "ten a second");
    t.d.finish(t.now());
    assert!(matches!(t.d.phase, Phase::Closing(_)));
    t.hear(96, 3000);
    t.wait(0);
    assert!(
        matches!(t.d.phase, Phase::Closing(_)),
        "the end of the last word is heard"
    );
    t.wait(200);
    assert!(matches!(t.d.phase, Phase::Waiting(_)));
    assert_eq!(t.d.pcm.len(), 66 * FRAME, "all of it, with the tail");
    t.answer(Answer::Final(Ok("Check the pods.\n And the nodes. ".into())));
    assert_eq!(said(), ["final: Check the pods. And the nodes."]);
    t.wait(200_000);
    assert_eq!(said(), Vec::<String>::new(), "said once");
}

#[test]
fn a_mic_that_is_off_or_a_silent_room_is_said_and_nothing_is_sent() {
    let mut t = Test::new();
    t.hear(900, 0);
    assert_eq!(said(), Vec::<String>::new());
    t.hear(200, 0);
    assert_eq!(said(), ["hearing no_sound"]);
    t.hear(500, 5);
    assert_eq!(said(), ["hearing ok"]);
    t.hear(2000, 5);
    assert_eq!(said(), ["hearing quiet"], "a hiss is no voice");
    assert_eq!(t.d.pcm.len(), 8000, "only the last half second is kept");
    t.d.finish(t.now());
    t.wait(300);
    assert_eq!(said(), ["nothing quiet"]);
    assert_eq!(t.d.phase, Phase::Over);
}

#[test]
fn a_mic_that_stops_ends_the_recording_and_keeps_what_was_said() {
    let mut t = Test::new();
    t.hear(1500, 3000);
    t.wait(3000);
    assert_eq!(said(), Vec::<String>::new());
    t.wait(1);
    assert_eq!(said(), ["ended mic"]);
    assert!(matches!(t.d.phase, Phase::Waiting(_)));
    t.answer(Answer::Final(Ok("Half a sentence".into())));
    assert_eq!(said(), ["final: Half a sentence"]);

    let mut never = Test::new();
    never.wait(3000);
    assert_eq!(said(), Vec::<String>::new(), "a mic may take a moment to wake up");
    never.wait(1);
    assert_eq!(said(), ["error no_input"]);
}

#[test]
fn five_minutes_is_the_longest_and_all_of_it_is_written_down() {
    let mut t = Test::new();
    t.d.live_on = false;
    t.hear(299_000, 3000);
    assert_eq!(said(), Vec::<String>::new());
    t.hear(1100, 3000);
    assert_eq!(said(), ["ended longest"]);
    assert!(t.d.pcm.len() >= LONGEST);
    let kept = t.d.pcm.len();
    t.hear(500, 3000);
    assert_eq!(t.d.pcm.len(), kept, "closed");
}

#[test]
fn a_service_that_is_down_is_said_before_the_user_talks_for_nothing() {
    let mut t = Test::new();
    t.hear(200, 3000);
    t.answer(Answer::Down(ClientError::Refused));
    assert_eq!(said(), ["error stt_down"]);
    t.hear(200, 3000);
    assert_eq!(emitted(), [], "the mic is closed");
}

#[test]
fn a_recording_is_sent_again_and_given_up_after_a_while() {
    let mut t = Test::new();
    t.hear(1000, 3000);
    t.release();
    t.answer(Answer::Final(Err(ClientError::Timeout)));
    t.answer(Answer::Final(Err(ClientError::Status(503))));
    assert_eq!(said(), ["stt_waits the service did not answer in time"], "said once");
    t.answer(Answer::Final(Ok("It came.".into())));
    assert_eq!(said(), ["final: It came."]);

    let mut lost = Test::new();
    lost.hear(1000, 3000);
    lost.release();
    lost.answer(Answer::Final(Err(ClientError::Status(400))));
    assert_eq!(said(), ["error stt_lost"], "asking again changes nothing");

    let mut hung = Test::new();
    hung.hear(1000, 3000);
    hung.release();
    hung.wait(u64::try_from(GIVE_UP.as_millis()).unwrap());
    assert_eq!(said(), ["error stt_lost"]);
}

#[test]
fn live_words_go_on_from_the_piece_before_and_stop_when_the_service_fails() {
    let live = |to, text: &str| Answer::Live {
        to,
        result: Ok(text.into()),
    };
    let mut t = Test::new();
    t.hear(1400, 3000);
    assert!(!t.d.live_asked);
    t.hear(200, 3000);
    assert!(t.d.live_asked, "after a second and a half");
    t.hear(3000, 3000);
    assert_eq!(t.d.live_due, 47 * FRAME + 24_000, "one request at a time");
    t.answer(live(47 * FRAME, "Check"));
    t.answer(live(287_999, "Check the"));
    t.answer(live(288_000, "Check the pods"));
    t.answer(live(500_000, "and"));
    t.answer(live(575_000, "and the nodes"));
    assert_eq!(
        said(),
        [
            "partial: Check",
            "partial: Check the",
            "partial: Check the pods",
            "partial: Check the pods and",
            "partial: Check the pods and the nodes"
        ]
    );
    t.answer(live(575_000, "[Music]"));
    t.d.live_asked = false;
    t.answer(Answer::Live {
        to: 0,
        result: Err(ClientError::Timeout),
    });
    let _ = said();
    t.hear(3000, 3000);
    assert!(!t.d.live_asked, "no more of them, and no word about it");
    assert_eq!(said(), Vec::<String>::new());
}

#[test]
fn what_a_recogniser_invents_is_no_text() {
    for text in [
        "",
        "♪",
        "[BLANK_AUDIO]",
        "*coughs* [Music].",
        "Thank you.",
        "Thanks for watching!",
    ] {
        assert!(invented(text, 200), "{text:?}");
    }
    assert!(invented("Thank you.", 299));
    assert!(!invented("Thank you.", 300), "said on purpose");
    for text in [
        "Yes.",
        "Olá, tudo bem?",
        "Привет",
        "a [b",
        "*bold",
        "Use x*y [now] please",
    ] {
        assert!(!invented(text, 100), "{text:?}");
    }
    assert_eq!(joined("a  b", " c\nd "), "a b c d");
}

#[test]
fn the_meter_spans_the_range_people_speak_in() {
    assert_eq!(
        (meter(-100.0), meter(-65.0), meter(-20.0), meter(0.0)),
        (0, 0, 100, 100)
    );
    assert_eq!(meter(-42.5), 50);
    assert_eq!(loudness(&[0; 512]), (-100.0, false));
    assert!(!loudness(&[1; 512]).1 && loudness(&[2; 512]).1);
    assert!((loudness(&[16_384; 512]).0 + 6.02).abs() < 0.01);
}

/// "Thank you." with a second of voice was said; with a tenth of it, or only a murmur, it is what a recogniser writes for
/// silence.
#[test]
fn how_much_voice_there_was_tells_a_thank_you_from_an_invented_one() {
    let after = |ms, amp| {
        let mut t = Test::new();
        t.hear(ms, amp);
        t.hear(1000, 40);
        t.d.finish(t.now());
        t.wait(200);
        t.answer(Answer::Final(Ok("Thank you.".into())));
        said()
    };
    assert_eq!(after(1000, 3000), ["final: Thank you."]);
    assert_eq!(after(100, 3000), ["nothing no_words"]);
    assert_eq!(after(1000, 40), ["nothing no_words"]);
}

#[test]
fn a_service_that_is_busy_is_asked_again_but_not_past_the_end_of_the_wait() {
    let mut busy = Test::new();
    busy.hear(1000, 3000);
    busy.release();
    busy.answer(Answer::Final(Err(ClientError::Status(429))));
    assert_eq!(said(), ["stt_waits the service answered with status 429"]);

    let mut late = Test::new();
    late.hear(1000, 3000);
    late.release();
    late.wait(74_000);
    assert_eq!(said(), Vec::<String>::new());
    late.answer(Answer::Final(Err(ClientError::Timeout)));
    assert_eq!(said(), ["error stt_lost"], "the next try would come too late");
}

#[test]
fn a_sound_is_no_live_word() {
    let mut t = Test::new();
    t.hear(2000, 3000);
    t.answer(Answer::Live {
        to: 24_000,
        result: Ok("[Music]".into()),
    });
    assert_eq!(said(), Vec::<String>::new());
}
