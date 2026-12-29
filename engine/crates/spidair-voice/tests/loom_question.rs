//! The race of the question state under loom (`cargo test -p spidair-voice --features loom --test loom_question`):
//! the timeout and an answer arriving together give exactly one outcome.
#![cfg(feature = "loom")]

use spidair_voice::answer::{Ask, Destructive, Pick, set_for};
use spidair_voice::question::{Heard, Outcome, Question, Step};

#[test]
fn question_timeout_and_answer_one_outcome() {
    loom::model(|| {
        let question = std::sync::Arc::new(Question::new(
            "Delete build-cache. Say confirm delete to allow it once, or no to refuse.",
            "delete build-cache",
            set_for(Ask::Destructive(Destructive::Delete)),
        ));
        question.audio_ended(0);
        let deadline = question.deadline().expect("listening after the audio");
        let timer = {
            let question = std::sync::Arc::clone(&question);
            loom::thread::spawn(move || question.tick(deadline))
        };
        let answer = {
            let question = std::sync::Arc::clone(&question);
            loom::thread::spawn(move || {
                question.utterance(&Heard {
                    text: "confirm delete".into(),
                    opened_ms: deadline - 1,
                    low_confidence: false,
                })
            })
        };
        let steps = [timer.join().expect("timer"), answer.join().expect("answer")];
        let decided: Vec<&Outcome> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Decided { outcome, .. } => Some(outcome),
                _ => None,
            })
            .collect();
        assert_eq!(decided.len(), 1, "exactly one outcome, got {steps:?}");
        assert!(
            matches!(decided[0], Outcome::Allow(Pick::Once) | Outcome::Timeout),
            "{steps:?}"
        );
    });
}
