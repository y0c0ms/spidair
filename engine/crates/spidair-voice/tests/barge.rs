//! Proof tests for barge-in (design voice-mode.md sections 5.3, 5.4, 5.5, 16b, 19.2; spec VM-50 to VM-58, VM-190; F1, F2, F6,
//! F7, F9, F15). Each test is named for the requirement or failure it proves; the trace table is in the P5 change record.
//! The race tests (barge-in during ack, during TTS synthesis, during a tool call, stop while nothing plays, back-to-back
//! utterances, voice off during a turn) are at the end.

use spidair_voice::barge::{Action, BARGE_OFF_NOTICE, Barge, CONFIRM_MS, FRAME_MS, PROBE_EVERY_MS};
use spidair_voice::playback::{Accepted, Playback};
use spidair_voice::turn::{Event, Turn};
use spidair_voice::{AecState, Mode, ModeSetting, resolve_mode};

/// Feeds `frames` capture frames from `start`; returns the first action taken.
fn feed(barge: &mut Barge, start: u64, frames: u64, voiced: bool, echo: bool) -> Option<Action> {
    let mut first = None;
    for i in 0..frames {
        if let Some(action) = barge.frame(start + i * FRAME_MS, voiced, echo) {
            first.get_or_insert(action);
        }
    }
    first
}

/// Voice on, the probe passed at 0 ms, and a reply playing as generation 1.
fn armed_and_playing() -> Barge {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    assert!(
        barge.probe_result(AecState::Ok, 0).is_none(),
        "a passing probe has no notice"
    );
    barge.playback_started(1);
    barge
}

/// The number of frames that make `CONFIRM_MS` of voice: the first whole count at or above the bound.
fn frames_for_confirm() -> u64 {
    CONFIRM_MS.div_ceil(FRAME_MS)
}

// ---- VM-50: barge-in only with a healthy reference ----

#[test]
fn vm50_barge_not_armed_when_the_probe_failed() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Failed, 0);
    barge.playback_started(1);
    assert!(!barge.armed(), "the last probe failed: barge-in is not armed");
    assert!(
        feed(&mut barge, 0, 20, true, false).is_none(),
        "640 ms of the user's voice during the reply confirms nothing"
    );
}

#[test]
fn vm50_barge_not_armed_before_any_probe() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.playback_started(1);
    assert!(!barge.armed(), "no probe has passed yet");
    assert!(feed(&mut barge, 0, 20, true, false).is_none());
}

#[test]
fn vm50_barge_armed_only_by_a_passing_probe_and_the_setting() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Ok, 0);
    assert!(barge.armed(), "a passing probe arms barge-in with the setting on");
    let mut off = Barge::new(false);
    off.voice_on(0);
    off.probe_result(AecState::Ok, 0);
    assert!(!off.armed(), "voice.bargeIn off never arms barge-in");
}

// ---- VM-51: 250 ms of the user's voice confirms a barge-in ----

/// Headphones (`voice.bargeInWithoutCanceller`): barge-in is armed by the setting alone, with no probe. The setting
/// survives a voice off and on, and `voice.bargeIn` off still disarms it.
#[test]
fn headphones_arm_barge_in_without_a_probe_and_only_with_the_setting() {
    let mut barge = Barge::new(true).without_canceller(true);
    barge.voice_on(0);
    assert!(barge.armed(), "armed with the headphones setting and no probe");
    barge.voice_off();
    barge.voice_on(0);
    assert!(barge.armed(), "the setting holds across voice off and on");

    let mut plain = Barge::new(true);
    plain.voice_on(0);
    assert!(!plain.armed(), "no probe and no headphones setting: not armed");

    let mut disallowed = Barge::new(false).without_canceller(true);
    disallowed.voice_on(0);
    assert!(!disallowed.armed(), "voice.bargeIn off disarms it");
}

#[test]
fn vm51_250_ms_of_voice_confirms_and_224_ms_does_not() {
    let mut barge = armed_and_playing();
    assert!(
        feed(&mut barge, 1_000, 7, true, false).is_none(),
        "224 ms of voice is not yet 250 ms"
    );
    let action = feed(&mut barge, 1_000 + 7 * FRAME_MS, 1, true, false);
    assert_eq!(
        action,
        Some(Action::Confirm {
            generation: 1,
            onset_ms: 1_000,
        }),
        "256 ms of voice confirms, with the onset of the voice"
    );
    assert_eq!(frames_for_confirm(), 8, "the rule counts eight 32 ms frames");
}

#[test]
fn vm51_voice_run_broken_by_silence_starts_again() {
    let mut barge = armed_and_playing();
    assert!(feed(&mut barge, 0, 5, true, false).is_none());
    assert!(
        feed(&mut barge, 5 * FRAME_MS, 1, false, false).is_none(),
        "a silent frame"
    );
    assert!(
        feed(&mut barge, 6 * FRAME_MS, 5, true, false).is_none(),
        "five more voiced frames are not 250 ms"
    );
}

#[test]
fn vm51_audio_matching_the_agent_speech_never_confirms() {
    let mut barge = armed_and_playing();
    assert!(
        feed(&mut barge, 0, 40, true, true).is_none(),
        "voiced audio that the echo matcher holds as the agent's own speech is not a barge-in (VM-56)"
    );
}

#[test]
fn vm51_confirm_is_given_once_per_generation() {
    let mut barge = armed_and_playing();
    assert!(feed(&mut barge, 0, 8, true, false).is_some());
    assert!(
        feed(&mut barge, 8 * FRAME_MS, 20, true, false).is_none(),
        "a second confirm for the same generation is not given"
    );
}

/// What interrupted the reply was a cough, and it goes on: the user may still interrupt it.
#[test]
fn a_reply_that_goes_on_may_be_interrupted_again() {
    let mut barge = armed_and_playing();
    assert!(feed(&mut barge, 0, 8, true, false).is_some());
    barge.playback_resumed(1);
    assert!(
        feed(&mut barge, 10 * FRAME_MS, 7, true, false).is_none(),
        "it counts anew"
    );
    assert!(feed(&mut barge, 17 * FRAME_MS, 1, true, false).is_some());
}

#[test]
fn vm51_no_confirm_when_nothing_plays() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Ok, 0);
    assert!(
        feed(&mut barge, 0, 20, true, false).is_none(),
        "the user's voice with no reply playing is an utterance, not a barge-in"
    );
}

// ---- VM-52, VM-57: a confirmed barge-in stops speech and keeps the run ----

#[test]
fn vm52_confirmed_barge_stops_speech_and_keeps_the_run() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "The file is updated.".into(),
    });
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Then the tests run.".into(),
    });
    assert_eq!(turn.started().len(), 1, "the first sentence plays");
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Ok, 0);
    barge.playback_started(generation);
    let action = feed(&mut barge, 0, 8, true, false);
    assert!(
        matches!(action, Some(Action::Confirm { .. })),
        "the barge-in is confirmed"
    );
    turn.apply(Event::BargeIn);
    turn.apply(Event::AudioDone);
    assert_eq!(turn.started().len(), 1, "the second sentence is not played");
    assert!(turn.generation() > generation, "a new generation is current");
    assert!(turn.run_active(), "the run is kept (VM-57)");
    assert!(turn.check().is_ok());
}

#[test]
fn vm52_correction_after_a_barge_is_a_steer() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    turn.apply(Event::BargeIn);
    turn.apply(Event::UtteranceEnd {
        id: 7,
        text: "no, the other file".into(),
    });
    turn.apply(Event::ToolStart);
    turn.apply(Event::ToolEnd);
    assert_eq!(
        turn.delivered(),
        ["no, the other file".to_owned()],
        "the user's words after the barge-in are sent as a steer, at the tool boundary"
    );
    assert!(turn.run_active(), "the correction does not start a second run");
}

#[test]
fn vm57_barge_never_aborts_the_run() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    turn.apply(Event::ToolStart);
    let generation = turn.generation();
    let mut barge = armed_and_playing();
    barge.playback_started(generation);
    let action = feed(&mut barge, 0, 8, true, false);
    assert!(matches!(action, Some(Action::Confirm { .. })));
    turn.apply(Event::BargeIn);
    assert!(turn.run_active(), "the run is still active afterwards (VM-57)");
    turn.apply(Event::ToolEnd);
    assert!(turn.run_active(), "the run ends only with the agent's answer");
    assert_eq!(turn.assistant_entries(), 0);
}

// ---- VM-53: a failed probe turns barge-in and open mic off, with the notice ----

#[test]
fn vm53_failed_probe_turns_barge_in_and_open_mic_off_with_the_notice() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    let notice = barge.probe_result(AecState::Failed, 0);
    assert_eq!(notice, Some("Barge-in off: echo reference not active"));
    assert_eq!(BARGE_OFF_NOTICE, "Barge-in off: echo reference not active");
    assert!(!barge.armed(), "barge-in is off");
    assert_eq!(
        barge.listening_mode(),
        Mode::PushToTalk,
        "push to talk after a failed probe"
    );
    assert!(
        resolve_mode(ModeSetting::OpenMic, AecState::Failed).is_err(),
        "open mic is refused without a healthy canceller"
    );
}

#[test]
fn vm53_passing_probe_offers_open_mic_and_barge_in() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    assert!(barge.probe_result(AecState::Ok, 0).is_none());
    assert_eq!(barge.listening_mode(), Mode::OpenMic);
    assert!(barge.armed(), "barge-in is offered");
}

#[test]
fn vm53_failed_probe_during_an_answer_stops_nothing() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Still speaking.".into(),
    });
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Failed, 10_000);
    assert_eq!(
        turn.started().len(),
        1,
        "the sentence keeps playing; the next answer runs in half-duplex"
    );
    assert_eq!(turn.generation(), generation, "no stop");
}

// ---- VM-54: the probe runs at start, before each answer, and every 60 s ----

#[test]
fn vm54_probe_at_start_before_each_answer_and_every_60_s() {
    let mut barge = Barge::new(true);
    assert!(!barge.probe_due(0), "voice off: no probe is due");
    barge.voice_on(0);
    assert!(barge.probe_due(0), "at start");
    barge.probe_result(AecState::Ok, 0);
    assert!(!barge.probe_due(PROBE_EVERY_MS - 1), "not due before 60 s");
    assert!(barge.probe_due(PROBE_EVERY_MS), "due at 60 s");
    barge.probe_result(AecState::Ok, PROBE_EVERY_MS);
    barge.before_answer(PROBE_EVERY_MS + 1_000);
    assert!(barge.probe_due(PROBE_EVERY_MS + 1_000), "due before each answer");
    barge.probe_result(AecState::Ok, PROBE_EVERY_MS + 1_000);
    assert!(
        !barge.probe_due(PROBE_EVERY_MS + 2_000),
        "the probe is not due again at once"
    );
}

#[test]
fn vm54_probe_due_before_an_answer_after_two_minutes_without_one() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    barge.probe_result(AecState::Ok, 0);
    let answer_at = 120_000;
    assert!(barge.probe_due(answer_at), "two minutes is past the 60 s interval");
    barge.probe_result(AecState::Ok, answer_at);
    assert!(!barge.probe_due(answer_at + 1_000), "just probed: nothing is due");
    barge.before_answer(answer_at + 1_000);
    assert!(
        barge.probe_due(answer_at + 1_000),
        "a probe runs before the first sentence"
    );
}

// ---- VM-190: the barge module holds no timer with voice off ----

#[test]
fn vm190_barge_timers_off() {
    let mut barge = Barge::new(true);
    assert_eq!(barge.timer_count(), 0, "voice off: the barge module holds no timer");
    assert!(
        feed(&mut barge, 0, 20, true, false).is_none(),
        "voice off: nothing is armed"
    );
    barge.voice_on(0);
    assert_eq!(barge.timer_count(), 1, "voice on: the probe timer is armed");
    barge.voice_off();
    assert_eq!(barge.timer_count(), 0, "voice off again: no timer remains");
    assert!(!barge.armed(), "voice off disarms barge-in");
}

// ---- VM-55 is in the helper's gate (tests/p5/gate.rs); VM-56 is in tests/echo.rs ----

// ---- F7: the user leaves mid-answer ----

#[test]
fn f7_user_leaves_mid_answer_nothing_later_plays_and_no_barge_fires_on_silence() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    assert_eq!(play.enqueue(generation, "The rest of the sentence."), Accepted::Queued);
    assert_eq!(play.enqueue(generation, "A later sentence."), Accepted::Queued);
    let mut barge = armed_and_playing();
    // 30 s with no voice and no sentence start: the queue is dropped (VM-44); the current sentence is not in it.
    assert_eq!(play.tick(30_001, 0, 0), 2);
    assert!(
        play.next_sentence().is_none(),
        "nothing is queued after the user leaves"
    );
    assert!(
        feed(&mut barge, 30_000, 40, false, false).is_none(),
        "silence after the user leaves confirms no barge-in"
    );
}

// ---- F9: no working canceller: push to talk, no open mic, no barge-in ----

#[test]
fn f9_missing_canceller_no_barge_and_push_to_talk() {
    let mut barge = Barge::new(true);
    barge.voice_on(0);
    assert!(!barge.armed(), "no probe ever ran: the canceller is missing");
    assert_eq!(barge.listening_mode(), Mode::PushToTalk);
    barge.playback_started(1);
    assert!(
        feed(&mut barge, 0, 20, true, false).is_none(),
        "no barge-in without a reference"
    );
    assert!(resolve_mode(ModeSetting::OpenMic, AecState::Missing).is_err());
}

// ---- F15: late audio after a barge-in is discarded ----

#[test]
fn f15_late_audio_after_barge_in_is_discarded() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::BargeIn);
    turn.apply(Event::TtsReady {
        generation,
        sentence: "A slow sentence of the stopped generation.".into(),
    });
    assert!(turn.started().is_empty(), "the late sentence is not played");
    assert!(
        turn.late_discarded() >= 1,
        "the late sentence is seen and discarded (F15)"
    );
    assert!(turn.check().is_ok());
}

// ---- Race tests (design 19.1; the barge-in rules against the turn) ----

#[test]
fn race_barge_in_during_ack_keeps_run_and_one_ack_per_utterance() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.apply(Event::UtteranceEnd {
        id: 1,
        text: "explain it".into(),
    });
    turn.start_run();
    assert_eq!(turn.acks_played(), vec![1], "the acknowledgement is playing");
    turn.apply(Event::BargeIn);
    assert!(turn.run_active(), "the run is kept");
    assert_eq!(
        turn.ack_entries(),
        0,
        "an acknowledgement is never an assistant entry (VM-31)"
    );
    turn.apply(Event::AckDone { id: 1 });
    turn.apply(Event::UtteranceEnd {
        id: 2,
        text: "wait, the other one".into(),
    });
    assert_eq!(turn.acks_played(), vec![1, 2], "one acknowledgement per utterance");
    assert!(turn.check().is_ok());
}

#[test]
fn race_barge_in_during_tts_synthesis_discards_the_sentence() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    // The sentence is still being synthesised when the user talks over the reply.
    turn.apply(Event::BargeIn);
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Synthesised too late.".into(),
    });
    assert!(turn.started().is_empty(), "nothing of the stopped generation plays");
    assert!(turn.run_active());
    assert!(turn.check().is_ok());
}

#[test]
fn race_barge_in_during_a_tool_call_does_not_abort_the_run() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    turn.apply(Event::ToolStart);
    turn.apply(Event::BargeIn);
    assert!(turn.run_active(), "the run is not aborted during a tool call");
    turn.apply(Event::ToolEnd);
    assert!(turn.run_active());
    turn.apply(Event::AgentAnswer { text: "Done.".into() });
    assert_eq!(
        turn.assistant_entries(),
        1,
        "the agent's answer is written at the end of the run"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn race_stop_while_nothing_plays_is_harmless() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let before = turn.generation();
    turn.apply(Event::BargeIn);
    assert_eq!(turn.started(), &[] as &[(u64, String)]);
    assert!(turn.run_active());
    assert!(
        turn.generation() > before,
        "the stop takes a new generation, as for any stop"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn race_back_to_back_utterances_with_a_barge_between_keep_order() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.apply(Event::UtteranceEnd {
        id: 1,
        text: "first".into(),
    });
    turn.apply(Event::AckDone { id: 1 });
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Reply one.".into(),
    });
    turn.apply(Event::BargeIn);
    turn.apply(Event::UtteranceEnd {
        id: 2,
        text: "second".into(),
    });
    turn.apply(Event::UtteranceEnd {
        id: 3,
        text: "third".into(),
    });
    assert_eq!(
        turn.acks_played(),
        vec![1, 2],
        "the second acknowledgement plays; the third waits in order"
    );
    turn.apply(Event::AckDone { id: 2 });
    assert_eq!(turn.acks_played(), vec![1, 2, 3], "order is kept");
    assert!(turn.check().is_ok());
}

#[test]
fn race_voice_off_during_a_turn_stops_speech_and_keeps_the_run() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Speaking.".into(),
    });
    turn.apply(Event::VoiceOff);
    assert!(turn.run_active(), "voice off does not abort the run (VM-57)");
    assert_eq!(turn.timer_count(), 0, "VM-190");
    assert!(turn.check().is_ok());
}
