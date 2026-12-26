#![no_main]
// Voice answer parser: any STT output (bytes, lossy as UTF-8) must judge without a panic, an allow only for an exact member
// phrase of its closed set, and a question must decide at most once.
use libfuzzer_sys::fuzz_target;
use spidair_voice::answer::{Ask, Destructive, Verdict, judge, normalise, set_for};
use spidair_voice::question::{Heard, Question};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data).into_owned();
    let asks = [
        Ask::Approval { session: false },
        Ask::Approval { session: true },
        Ask::Destructive(Destructive::Delete),
        Ask::Destructive(Destructive::Command),
        Ask::SecretThirdTry,
        Ask::Thinking,
        Ask::Bust,
    ];
    for ask in asks {
        let set = set_for(ask);
        if let Verdict::Allow(pick) = judge(&set, &text) {
            assert!(
                set.allow.iter().any(|(phrase, p)| *phrase == normalise(&text) && *p == pick),
                "allowed {text:?} as {ask:?} without being a member"
            );
        }
    }
    let question = Question::new(
        "Delete build-cache. Say confirm delete to allow it once, or no to refuse.",
        "delete build-cache",
        set_for(Ask::Destructive(Destructive::Delete)),
    );
    question.audio_ended(0);
    let heard = Heard {
        text,
        opened_ms: 1_000,
        low_confidence: data.first().is_some_and(|b| b % 5 == 0),
    };
    let first = question.utterance(&heard);
    let second = question.utterance(&heard);
    if question.is_decided() {
        assert_eq!(second, spidair_voice::question::Step::Ignored, "a decided question changes no more");
    }
    let _ = first;
});
