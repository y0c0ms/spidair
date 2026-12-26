//! Race and state tests of the turn (design 4.3, 7, 8; VM-06, VM-30, VM-31, VM-39, VM-40, VM-57, VM-102, VM-106;
//! F12, F15).

use spidair_voice::turn::{Event, Turn};

fn utter(turn: &mut Turn, id: u64, text: &str) {
    turn.apply(Event::UtteranceEnd { id, text: text.into() });
}

#[test]
fn race_stop_while_nothing_plays() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    turn.apply(Event::Stop);
    turn.apply(Event::AudioDone);
    assert!(turn.started().is_empty(), "nothing was playing and nothing plays");
    assert!(
        turn.run_active(),
        "stop with nothing playing does not abort in the state machine (open question 20)"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn race_two_utterances_back_to_back_ack_order() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    utter(&mut turn, 1, "first");
    utter(&mut turn, 2, "second");
    utter(&mut turn, 1, "first again");
    assert_eq!(
        turn.acks_played(),
        vec![1],
        "the first ack plays; the second waits in order"
    );
    turn.apply(Event::AckDone { id: 1 });
    assert_eq!(turn.acks_played(), vec![1, 2], "one ack per utterance, in order");
    turn.apply(Event::AckDone { id: 2 });
    assert_eq!(
        turn.acks_played(),
        vec![1, 2],
        "the repeat of utterance 1 got no second ack"
    );
    assert_eq!(turn.ack_entries(), 0);
    assert!(turn.check().is_ok());
}

#[test]
fn race_voice_off_during_turn_stops_and_drops() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    utter(&mut turn, 1, "read it");
    turn.apply(Event::AckDone { id: 1 });
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "First sentence.".into(),
    });
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Second sentence.".into(),
    });
    turn.apply(Event::VoiceOff);
    assert!(turn.run_active(), "voice off releases speech, not the run");
    let count = turn.started().len();
    turn.apply(Event::AudioDone);
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Third sentence.".into(),
    });
    assert_eq!(turn.started().len(), count, "nothing starts after voice off");
    assert_eq!(turn.notices(), 2, "one contract notice at voice on, one off line");
    assert!(turn.check().is_ok());
}

#[test]
fn race_restart_resume_voice_on_resends_contract() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    assert_eq!(turn.notices(), 1);
    turn.apply(Event::Resume);
    assert_eq!(turn.notices(), 2, "the contract is re-sent after the resume (VM-102)");
    turn.apply(Event::VoiceOff);
    turn.apply(Event::Resume);
    assert_eq!(
        turn.notices(),
        3,
        "voice off after the resume: only the off line, no contract"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn race_interrupt_during_ack() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    utter(&mut turn, 1, "open it");
    turn.apply(Event::Stop);
    assert_eq!(turn.ack_cache_len(), 0, "the stop ends the acknowledgement");
    turn.apply(Event::AckDone { id: 1 });
    assert_eq!(turn.acks_to_session(), 0, "a stopped acknowledgement does not complete");
    assert_eq!(turn.ack_entries(), 0);
    assert!(turn.run_active());
    assert!(turn.check().is_ok());
}

#[test]
fn race_interrupt_during_tts_late_audio_discarded() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "First.".into(),
    });
    turn.apply(Event::Stop);
    // The synthesis of the second sentence returns after the stop.
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Late.".into(),
    });
    assert_eq!(turn.started().len(), 1, "the late audio is not played");
    assert!(
        turn.late_discarded() >= 1,
        "the late audio was seen and discarded (F15)"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn race_interrupt_during_tool_keeps_run() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.start_run();
    turn.apply(Event::ToolStart);
    turn.apply(Event::Stop);
    turn.apply(Event::VoiceOff);
    turn.apply(Event::ToolEnd);
    assert!(
        turn.run_active(),
        "an interruption during a tool call does not abort the run (VM-57)"
    );
    assert!(turn.check().is_ok());
}

#[test]
fn f12_tts_refused_speech_off_text_continues() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    utter(&mut turn, 1, "explain");
    turn.apply(Event::AckDone { id: 1 });
    turn.apply(Event::TtsFailed);
    assert!(!turn.speech_ok(), "speech is off after the refusal");
    let generation = turn.generation();
    turn.apply(Event::TtsReady {
        generation,
        sentence: "Refused.".into(),
    });
    assert_eq!(turn.started().len(), 0);
    turn.apply(Event::AgentAnswer {
        text: "The text answer continues.".into(),
    });
    assert_eq!(turn.assistant_entries(), 1, "text answers continue");
    assert!(turn.check().is_ok());
}

#[test]
fn vm106_steer_delivered_at_tool_boundary() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    utter(&mut turn, 1, "run the tests");
    turn.apply(Event::AckDone { id: 1 });
    turn.apply(Event::ToolStart);
    utter(&mut turn, 2, "just check it, don't change anything");
    assert!(turn.delivered().is_empty(), "a steer waits for the tool boundary");
    turn.apply(Event::ToolEnd);
    assert_eq!(turn.delivered(), ["just check it, don't change anything".to_owned()]);
    assert!(turn.run_active(), "the steer does not start a second run");
    assert!(turn.check().is_ok());
}
