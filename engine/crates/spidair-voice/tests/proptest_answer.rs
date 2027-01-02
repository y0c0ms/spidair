//! Property tests of the closed-set matcher (VM-73 to VM-75): an allow only for an exact member, and the edit-distance
//! rule (within 2 names what was heard, beyond 2 is a plain re-ask).

use proptest::prelude::*;
use spidair_voice::answer::{Ask, Verdict, edit_distance, judge, normalise, set_for};
use spidair_voice::question::{Heard, LISTEN_DELAY_MS, Outcome, Question, Step};

fn any_ask() -> impl Strategy<Value = Ask> {
    prop_oneof![
        Just(Ask::Approval { session: false }),
        Just(Ask::Approval { session: true }),
        Just(Ask::Destructive),
        Just(Ask::SecretThirdTry),
        Just(Ask::Thinking),
        Just(Ask::Bust),
    ]
}

/// Words that STT output is made of, with the ones the matcher cares about (negations, the accept and reject words, near
/// misses).
fn utterance() -> impl Strategy<Value = String> {
    let words = prop::sample::select(vec![
        "accept", "accent", "except", "reject", "dont", "confirm", "delete", "deleted", "delay", "yes", "no", "not",
        "don't", "allow", "once", "cancel", "that", "stop", "ok", "não", "switch", "now", "keep", "the", "level", "go",
        "ahead", "compact", "first", "yet", "", "uh",
    ]);
    let punct = prop::sample::select(vec!["", ",", ".", "!", "?", "'", "-"]);
    prop::collection::vec((words, punct), 0..6).prop_map(|parts| {
        parts
            .into_iter()
            .map(|(word, p)| format!("{word}{p}"))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

proptest! {
    #[test]
    fn allow_only_for_exact_member_phrase(ask in any_ask(), text in utterance()) {
        let set = set_for(ask);
        if let Verdict::Allow(pick) = judge(&set, &text) {
            let normal = normalise(&text);
            let member = set.allow.iter().any(|(phrase, p)| *phrase == normal && *p == pick);
            prop_assert!(member, "{text:?} allowed {pick:?} without being a member of {ask:?}");
        }
    }

    #[test]
    fn any_input_allowed_only_as_member(
        ask in any_ask(),
        text in prop_oneof![".{0,40}", "[a-z ,.!?]{1,20}"],
        index in any::<prop::sample::Index>(),
    ) {
        let set = set_for(ask);
        // Noise alone, and noise after or before a member phrase: random text alone almost never allows.
        let (phrase, _) = index.get(&set.allow);
        for input in [text.clone(), format!("{phrase} {text}"), format!("{text} {phrase}")] {
            if let Verdict::Allow(_) = judge(&set, &input) {
                prop_assert!(set.allow.iter().any(|(p, _)| *p == normalise(&input)), "{input:?}");
            }
        }
    }

    #[test]
    fn edit_distance_rule_names_only_within_two(ask in any_ask(), text in utterance()) {
        let set = set_for(ask);
        let normal = normalise(&text);
        if normal.is_empty() || matches!(judge(&set, &text), Verdict::Ignored) {
            return Ok(());
        }
        let nearest = set
            .allow
            .iter()
            .map(|(phrase, _)| *phrase)
            .chain(set.deny.iter().copied())
            .map(|phrase| edit_distance(&normal, phrase))
            .min()
            .unwrap_or(usize::MAX);
        match judge(&set, &text) {
            Verdict::ReAsk { heard } => {
                if nearest <= 2 {
                    prop_assert_eq!(heard, Some(text.trim().to_owned()), "a near miss names what was heard");
                } else {
                    prop_assert_eq!(heard, None, "a plain re-ask names nothing");
                }
            }
            Verdict::Allow(_) | Verdict::Deny => {
                prop_assert!(set.allow.iter().any(|(p, _)| *p == normal) || set.deny.contains(&normal.as_str()));
            }
            Verdict::Ignored => {}
        }
    }

    #[test]
    fn edit_distance_is_a_metric(a in "[a-z ]{0,12}", b in "[a-z ]{0,12}", c in "[a-z ]{0,12}") {
        prop_assert_eq!(edit_distance(&a, &b), edit_distance(&b, &a));
        prop_assert_eq!(edit_distance(&a, &a), 0);
        prop_assert!(edit_distance(&a, &b) <= a.chars().count().max(b.chars().count()));
        prop_assert!(edit_distance(&a, &b) >= a.chars().count().abs_diff(b.chars().count()));
        prop_assert_eq!(edit_distance(&a, &b) == 0, a == b);
        prop_assert!(edit_distance(&a, &c) <= edit_distance(&a, &b) + edit_distance(&b, &c));
    }

    /// A destructive set allows only the exact word `accept`, one accept at a time (VM-74).
    #[test]
    fn destructive_set_allows_only_accept(text in utterance()) {
        if let Verdict::Allow(_) = judge(&set_for(Ask::Destructive), &text) {
            prop_assert_eq!(normalise(&text), "accept", "{:?} allowed a destructive question", text);
        }
    }

    /// No single utterance allows a destructive question, whatever it says, whenever it was captured (VM-74): the
    /// first accept reads the read-back, and only a second utterance after it can allow.
    #[test]
    fn no_single_utterance_allows_a_destructive_question(
        text in utterance(),
        opened in 0u64..5_000,
        low_confidence in any::<bool>(),
    ) {
        let question = Question::new(
            "Delete build-cache. This is a destructive command. Shall I run it?",
            "delete build-cache",
            Ask::Destructive,
        );
        question.audio_ended(0);
        let step = question.utterance(&Heard {
            text,
            opened_ms: LISTEN_DELAY_MS + opened,
            low_confidence,
        });
        prop_assert!(
            !matches!(step, Step::Decided { outcome: Outcome::Allow(_), .. }),
            "one utterance allowed a destructive question: {step:?}"
        );
    }
}
