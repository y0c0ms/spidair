//! The run state the control phrases act on: VM-61 (stop), VM-62 (cancel), VM-63 (status), VM-64 (progress), VM-65
//! (speed), and the race between a run that ends and a phrase that aborts it.

use ext_voice::{Act, Handled, PhraseRegistry, RunGate, RunState, handle_utterance};
use spidair_ext::registry::Registry;

fn run_state(run_active: bool, speech_playing: bool) -> RunState {
    RunState {
        run_active,
        speech_playing,
        ..RunState::new()
    }
}

fn handle(text: &str, state: &RunState) -> Handled {
    handle_utterance(text, &PhraseRegistry::new(), &mut Registry::new(), state)
}

fn acts(text: &str, state: &RunState) -> Vec<Act> {
    match handle(text, state) {
        Handled::Acts(acts) => acts,
        other => panic!("{text:?} should be a local action, not {other:?}"),
    }
}

#[test]
fn vm61_stop_stops_speech_if_speech_plays_else_aborts_the_run() {
    assert_eq!(acts("stop", &run_state(true, false)), [Act::AbortRun]);
    assert_eq!(acts("stop", &run_state(false, true)), [Act::StopSpeech]);
}

#[test]
fn vm61_stop_with_speech_and_a_run_stops_speech_only() {
    let state = run_state(true, true);
    assert_eq!(acts("stop", &state), [Act::StopSpeech], "the run continues");
    assert!(!acts("hold on", &state).contains(&Act::AbortRun));
}

/// Said a second after the speech had ended, it aborted the run the user wanted to go on quietly.
#[test]
fn im_reading_stops_the_speech_and_never_the_run() {
    assert_eq!(acts("I'm reading", &run_state(true, true)), [Act::StopSpeech]);
    let nothing = [Act::Notice("Nothing to stop.".to_owned())];
    assert_eq!(acts("I'm reading", &run_state(true, false)), nothing);
}

#[test]
fn vm61_stop_with_nothing_playing_and_no_run_says_nothing_to_stop() {
    assert_eq!(
        acts("stop", &run_state(false, false)),
        [Act::Notice("Nothing to stop.".into())]
    );
}

#[test]
fn vm62_cancel_that_and_never_mind_abort_the_run_and_deny_the_question() {
    let mut state = run_state(true, false);
    state.question_pending = true;
    assert_eq!(acts("cancel that", &state), [Act::AbortRun, Act::DenyQuestion]);
    assert_eq!(acts("never mind", &state), [Act::AbortRun, Act::DenyQuestion]);
    let mut speaking = state;
    speaking.speech_playing = true;
    assert_eq!(
        acts("cancel that", &speaking),
        [Act::StopSpeech, Act::AbortRun, Act::DenyQuestion]
    );
}

#[test]
fn vm63_what_are_you_doing_speaks_the_run_state_without_a_model_call() {
    let mut state = run_state(true, false);
    state.current_tool = Some("bash".into());
    state.elapsed_secs = Some(90);
    for text in ["what are you doing", "which step"] {
        let spoken = acts(text, &state);
        let [Act::Say(sentence)] = spoken.as_slice() else {
            panic!("{text:?}: one sentence to speak");
        };
        assert!(sentence.contains("bash") && sentence.contains("90"), "{sentence:?}");
    }
    assert_eq!(
        acts("what are you doing", &run_state(false, false)),
        [Act::Say("Nothing is running.".into())]
    );
}

#[test]
fn vm64_update_me_turns_spoken_progress_on_at_the_setting() {
    let mut state = run_state(true, false);
    assert_eq!(acts("update me", &state), [Act::SetProgress(Some(30))]);
    assert_eq!(acts("keep me posted", &state), [Act::SetProgress(Some(30))]);
    state.progress_default_secs = 45;
    assert_eq!(acts("update me", &state), [Act::SetProgress(Some(45))]);
}

#[test]
fn vm64_work_quietly_turns_it_off_and_the_interval_phrases_change_it() {
    let mut state = run_state(true, false);
    state.progress_secs = Some(30);
    assert_eq!(acts("work quietly", &state), [Act::SetProgress(None)]);
    assert_eq!(acts("just tell me when it's done", &state), [Act::SetProgress(None)]);
    assert_eq!(acts("update me less often", &state), [Act::SetProgress(Some(60))]);
    assert_eq!(acts("every minute", &state), [Act::SetProgress(Some(60))]);
    state.progress_secs = Some(300);
    assert_eq!(
        acts("update me less often", &state),
        [Act::SetProgress(Some(300))],
        "capped at 300 s"
    );
}

#[test]
fn vm65_faster_and_slower_step_by_a_quarter_within_the_limits() {
    let mut state = run_state(true, false);
    state.speed_quarters = 4;
    assert_eq!(acts("faster", &state), [Act::SetSpeed(5)]);
    assert_eq!(acts("slower", &state), [Act::SetSpeed(3)]);
    state.speed_quarters = 8;
    assert_eq!(
        acts("faster", &state),
        [Act::Notice("Speed is at its limit, 2x.".into())]
    );
    state.speed_quarters = 3;
    assert_eq!(
        acts("slower", &state),
        [Act::Notice("Speed is at its limit, 0.75x.".into())]
    );
}

#[test]
fn routing_when_the_run_ends_while_a_phrase_is_handled_aborts_nothing() {
    let gate = RunGate::new();
    gate.begin_run();
    let state = run_state(gate.active(), false);
    assert_eq!(acts("stop", &state), [Act::AbortRun]);
    // The run ends between the decision and its application: the abort finds nothing, and no second abort happens.
    gate.end_run();
    assert!(!gate.abort_if_active());
    assert_eq!(gate.aborts(), 0);
}
