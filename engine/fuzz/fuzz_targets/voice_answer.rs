#![no_main]
// Voice answer parser: any STT output (bytes, lossy as UTF-8) must judge without a panic, an allow only for an exact member
// phrase of its closed set, and a destructive question must not be allowed by one utterance; a question must decide at most
// once.
use libfuzzer_sys::fuzz_target;
use spidair_voice::answer::{Ask, Verdict, judge, normalise, set_for};
use spidair_voice::question::{Heard, Outcome, Question, Step};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data).into_owned();
    let asks = [
        Ask::Approval { session: false },
        Ask::Approval { session: true },
        Ask::Destructive,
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
        "Delete build-cache. This is a destructive command. Shall I run it?",
        "delete build-cache",
        Ask::Destructive,
    );
    question.audio_ended(0);
    let heard = Heard {
        text,
        opened_ms: 1_000,
        low_confidence: data.first().is_some_and(|b| b % 5 == 0),
    };
    let first = question.utterance(&heard);
    assert!(
        !matches!(first, Step::Decided { outcome: Outcome::Allow(_), .. }),
        "one utterance allowed a destructive question"
    );
    let second = question.utterance(&heard);
    if question.is_decided() {
        assert_eq!(second, Step::Ignored, "a decided question changes no more");
    }
});
