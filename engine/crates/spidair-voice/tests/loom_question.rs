//! The race of the question state under loom (`cargo test -p spidair-voice --features loom --test loom_question`):
//! the timeout and an answer arriving together give exactly one outcome, and a first accept never allows.
#![cfg(feature = "loom")]

use spidair_voice::answer::Ask;
use spidair_voice::question::{Heard, Outcome, Question, Step};

#[test]
fn question_timeout_and_answer_one_outcome() {
    loom::model(|| {
        let question = std::sync::Arc::new(Question::new(
            "Delete build-cache. This is a destructive command. Shall I run it?",
            "delete build-cache",
            Ask::Destructive,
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
                    text: "accept".into(),
                    opened_ms: deadline - 1,
                    low_confidence: false,
                })
            })
        };
        let steps = [timer.join().expect("timer"), answer.join().expect("answer")];
        // the first accept is a read-back, not a decision: the only decision a race can make is the timeout
        let decided: Vec<&Outcome> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Decided { outcome, .. } => Some(outcome),
                _ => None,
            })
            .collect();
        assert!(decided.len() <= 1, "at most one outcome, got {steps:?}");
        assert!(
            decided.iter().all(|outcome| **outcome == Outcome::Timeout),
            "a first accept never allows: {steps:?}"
        );
        assert!(
            steps.iter().all(|step| !matches!(
                step,
                Step::Decided {
                    outcome: Outcome::Allow(_),
                    ..
                }
            )),
            "{steps:?}"
        );
    });
}
