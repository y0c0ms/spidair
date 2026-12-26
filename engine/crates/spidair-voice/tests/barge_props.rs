//! Property tests of the barge-in rule against the turn (design 5.4, 5.5, 19.1; VM-50 to VM-52, VM-57; F6, F9, F15). A random
//! sequence of frames, probe results, playback and stops is applied to the rule and to the turn; after every step:
//! a confirm needs an armed rule and a playing generation, a generation is confirmed at most once, the run is never
//! aborted by a barge-in, and the turn's invariants hold.

use proptest::prelude::*;
use spidair_voice::AecState;
use spidair_voice::barge::{Action, Barge, FRAME_MS};
use spidair_voice::turn::{Event, Turn};

#[derive(Clone, Debug)]
enum Step {
    /// A run of equal frames, long enough to confirm when it is voiced and not echo.
    Frames {
        voiced: bool,
        echo: bool,
        count: u64,
    },
    Probe(AecState),
    PlayStart,
    PlayEnd,
    Stop,
    Answer,
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (prop::bool::weighted(0.8), prop::bool::weighted(0.2), 1u64..20)
            .prop_map(|(voiced, echo, count)| Step::Frames { voiced, echo, count }),
        1 => prop_oneof![Just(AecState::Ok), Just(AecState::Failed)].prop_map(Step::Probe),
        1 => Just(Step::PlayStart),
        1 => Just(Step::PlayEnd),
        1 => Just(Step::Stop),
        1 => Just(Step::Answer),
    ]
}

/// One capture frame into the rule; a confirm is checked and applied to the turn.
fn frame(
    rule: &mut Barge,
    turn: &mut Turn,
    confirmed: &mut Vec<u64>,
    (now, voiced, echo): (u64, bool, bool),
    playing: bool,
) -> Result<(), TestCaseError> {
    let armed = rule.armed();
    if let Some(Action::Confirm { generation, .. }) = rule.frame(now, voiced, echo) {
        prop_assert!(armed, "a confirm with barge-in not armed");
        prop_assert!(playing, "a confirm with nothing playing");
        prop_assert!(
            !confirmed.contains(&generation),
            "generation {generation} confirmed twice"
        );
        confirmed.push(generation);
        // The stop reaches the sink later (PlayEnd or Stop): frames still come while it plays.
        turn.apply(Event::BargeIn);
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn proptest_barge_rule_invariants_hold(steps in proptest::collection::vec(step_strategy(), 0..200)) {
        let mut rule = Barge::new(true);
        let mut turn = Turn::new();
        rule.voice_on(0);
        turn.apply(Event::VoiceOn);
        turn.start_run();
        let mut now = 0u64;
        let mut playing = false;
        let mut confirmed: Vec<u64> = Vec::new();
        for step in steps {
            now += FRAME_MS;
            match step {
                Step::Frames { voiced, echo, count } => {
                    for _ in 0..count {
                        now += FRAME_MS;
                        frame(&mut rule, &mut turn, &mut confirmed, (now, voiced, echo), playing)?;
                    }
                }
                Step::Probe(aec) => {
                    rule.probe_result(aec, now);
                }
                Step::PlayStart => {
                    if !playing {
                        rule.playback_started(turn.generation());
                        playing = true;
                    }
                }
                Step::PlayEnd => {
                    rule.playback_stopped();
                    playing = false;
                }
                Step::Stop => {
                    turn.apply(Event::Stop);
                    rule.playback_stopped();
                    playing = false;
                }
                Step::Answer => {
                    rule.before_answer(now);
                }
            }
            prop_assert!(turn.run_active(), "no barge-in or stop aborts the run (VM-57)");
            prop_assert!(turn.check().is_ok(), "turn invariant: {:?}", turn.check());
        }
    }
}
