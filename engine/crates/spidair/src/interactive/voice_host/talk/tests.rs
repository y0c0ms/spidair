//! What voice mode says and when, driven by events and a test clock.

use std::time::{Duration, Instant};

use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{VOICE_NOTE, is_spoken};
use spidair_voice::ack::{FAILED_PHRASE, HELD_UP_PHRASE, PROGRESS_PHRASES, SLOW_PHRASES, TOOL_PHRASES, WAITING_PHRASE};

use ext_voice::Control;

use super::{Act, HOLD, Manners, Talk, voice_prompt};

fn talk() -> Talk {
    Talk::new(Manners {
        acknowledge: true,
        progress_every: Duration::from_secs(30),
    })
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What was asked to be synthesised.
fn said(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .filter_map(|a| match a {
            Act::Speak { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn sent(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .filter_map(|a| match a {
            Act::Send(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn shown(acts: &[Act]) -> Vec<&SpeechEvent> {
    acts.iter()
        .filter_map(|a| match a {
            Act::Show(event) => Some(event),
            _ => None,
        })
        .collect()
}

/// The user says `text` at `now`: an utterance of two seconds of voice.
fn utter(talk: &mut Talk, text: &str, now: Instant) -> Vec<Act> {
    let mut out = Vec::new();
    talk.speech_start(now);
    talk.speech_end(2000, now, &mut Vec::new());
    talk.heard(text, 2000, now, &mut out);
    out
}

/// The spoken message reaches the conversation and the run starts.
fn taken(talk: &mut Talk, text: &str, now: Instant) {
    talk.user_message(&format!("[voice] {text}"), now);
    talk.agent_start(&mut Vec::new());
}

/// The agent answers `reply` in one message.
fn answer(talk: &mut Talk, reply: &str, now: Instant) -> Vec<Act> {
    let mut out = Vec::new();
    talk.reply_start();
    talk.reply_delta(reply, now, &mut out);
    talk.reply_end(reply, now, &mut out);
    out
}

#[test]
fn the_voice_note_is_sent_once_and_asks_for_no_format() {
    let first = voice_prompt(false, "hello");
    assert!(first.starts_with(VOICE_NOTE) && first.ends_with("[voice] hello"));
    assert!(is_spoken(&first));
    assert_eq!(voice_prompt(true, "again"), "[voice] again");
    assert!(!VOICE_NOTE.contains("SPOKEN") && !VOICE_NOTE.contains("---"));
}

#[test]
fn a_spoken_message_is_answered_aloud_and_a_typed_one_is_not() {
    let t = Instant::now();
    let mut talk = talk();
    let out = utter(&mut talk, "How are the tests?", t);
    assert_eq!(sent(&out), ["How are the tests?"]);
    taken(&mut talk, "How are the tests?", t);
    assert_eq!(said(&answer(&mut talk, "All green.", t)), ["All green."]);
    talk.agent_end(false, t, &mut Vec::new());
    talk.typed("show me the log");
    talk.user_message("show me the log\n\n<workspace>\n</workspace>", t);
    talk.agent_start(&mut Vec::new());
    assert_eq!(
        said(&answer(&mut talk, "Here it is.", t)),
        Vec::<&str>::new(),
        "typed: the answer stays text"
    );
    let mut out = Vec::new();
    talk.tool_start("bash", t, &mut out);
    talk.tick(t + ms(60_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "and no words from the engine either");
}

#[test]
fn a_message_of_the_engine_keeps_the_turn_spoken() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Run the tests.", t);
    taken(&mut talk, "Run the tests.", t);
    talk.user_message("[job job-1] done: ok", t);
    assert_eq!(said(&answer(&mut talk, "They passed.", t)), ["They passed."]);
}

#[test]
fn the_engine_says_it_is_on_a_tool_that_starts_before_any_words() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Check the pods.", t);
    taken(&mut talk, "Check the pods.", t);
    let mut out = Vec::new();
    talk.tool_start("bash", t + ms(200), &mut out);
    assert_eq!(said(&out), [TOOL_PHRASES[0]]);
    out.clear();
    talk.tool_start("bash", t + ms(400), &mut out);
    talk.tick(t + ms(2000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "once per turn: {out:?}");
}

#[test]
fn no_word_from_the_engine_when_the_reply_spoke_first() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Check the pods.", t);
    taken(&mut talk, "Check the pods.", t);
    assert_eq!(
        said(&answer(&mut talk, "I will look at them.", t)),
        ["I will look at them."]
    );
    let mut out = Vec::new();
    talk.tool_start("bash", t, &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
}

#[test]
fn a_slow_answer_gets_a_word_after_a_second_and_a_half_then_progress_on_long_work() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Why is the build slow?", t);
    taken(&mut talk, "Why is the build slow?", t);
    let mut out = Vec::new();
    talk.tick(t + ms(1400), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "not yet");
    talk.tick(t + ms(1500), &mut out);
    assert_eq!(said(&out), [SLOW_PHRASES[0]]);
    let generation = 1;
    let played_at = t + ms(2500);
    talk.played(generation, "done", played_at, &mut out);
    out.clear();
    talk.tick(played_at + ms(29_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
    talk.tick(played_at + ms(30_000), &mut out);
    assert_eq!(said(&out), [PROGRESS_PHRASES[0]]);
    talk.played(2, "done", played_at + ms(31_000), &mut out);
    out.clear();
    talk.tick(played_at + ms(61_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "the next word waits twice as long");
    talk.tick(played_at + ms(91_000), &mut out);
    assert_eq!(said(&out), [PROGRESS_PHRASES[1]]);
    out.clear();
    talk.agent_end(false, played_at + ms(92_000), &mut out);
    talk.played(3, "done", played_at + ms(93_000), &mut out);
    out.clear();
    talk.tick(played_at + ms(900_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "the run is over");
}

#[test]
fn a_question_on_screen_is_named_and_a_failed_run_is_said() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Deploy it.", t);
    taken(&mut talk, "Deploy it.", t);
    let mut out = Vec::new();
    talk.tool_start("ask_user_question", t, &mut out);
    assert_eq!(said(&out), [WAITING_PHRASE]);
    out.clear();
    talk.agent_end(true, t, &mut out);
    assert_eq!(said(&out), [FAILED_PHRASE]);
}

#[test]
fn a_usage_limit_wait_is_said_once_and_is_not_called_work() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Run the checks.", t);
    taken(&mut talk, "Run the checks.", t);
    let mut out = Vec::new();
    talk.held_up(true, t, &mut out);
    talk.held_up(true, t + ms(60_000), &mut out);
    assert_eq!(said(&out), [HELD_UP_PHRASE]);
    talk.played(1, "done", t + ms(61_000), &mut out);
    out.clear();
    talk.tick(t + ms(3_600_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
    talk.held_up(false, t + ms(3_600_000), &mut out);
    talk.tick(t + ms(3_630_000), &mut out);
    assert_eq!(said(&out), [PROGRESS_PHRASES[0]], "work again");
}

#[test]
fn with_acknowledgements_off_the_engine_says_nothing_of_its_own() {
    let t = Instant::now();
    let mut talk = Talk::new(Manners {
        acknowledge: false,
        progress_every: Duration::from_secs(30),
    });
    utter(&mut talk, "Check the pods.", t);
    taken(&mut talk, "Check the pods.", t);
    let mut out = Vec::new();
    talk.tool_start("bash", t, &mut out);
    talk.tick(t + ms(100_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
}

#[test]
fn an_unfinished_sentence_waits_for_its_rest_and_goes_as_one() {
    let t = Instant::now();
    let mut talk = talk();
    let out = utter(&mut talk, "Also, we need to...", t);
    assert_eq!(sent(&out), Vec::<&str>::new(), "held: {out:?}");
    assert!(shown(&out).contains(&&SpeechEvent::Held("Also, we need to...".into())));
    let out = utter(&mut talk, "raise the limit.", t + ms(1000));
    assert_eq!(sent(&out), ["Also, we need to raise the limit."]);
}

#[test]
fn a_held_sentence_is_sent_when_no_more_comes_but_not_while_the_user_talks() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "and check the", t);
    let mut out = Vec::new();
    talk.speech_start(t + ms(1000));
    talk.tick(t + HOLD + ms(1000), &mut out);
    assert_eq!(sent(&out), Vec::<&str>::new(), "the user is speaking");
    talk.speech_end(100, t + HOLD + ms(1500), &mut Vec::new());
    // What he said was noise: the held words still go, a little later.
    talk.heard(" .", 100, t + HOLD + ms(1600), &mut out);
    talk.tick(t + HOLD * 2 + ms(1400), &mut out);
    assert_eq!(sent(&out), Vec::<&str>::new());
    talk.tick(t + HOLD * 2 + ms(1500), &mut out);
    assert_eq!(sent(&out), ["and check the"]);
}

#[test]
fn a_recognisers_line_breaks_are_not_part_of_the_message() {
    let t = Instant::now();
    let out = utter(&mut talk(), " Go through the list of open\n items we discussed.\n", t);
    assert_eq!(sent(&out), ["Go through the list of open items we discussed."]);
}

#[test]
fn hesitations_alone_are_dropped() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Um...", t);
    let mut out = Vec::new();
    talk.tick(t + HOLD + ms(10), &mut out);
    assert_eq!(sent(&out), Vec::<&str>::new());
    assert!(shown(&out).contains(&&SpeechEvent::Dropped));
}

#[test]
fn the_reply_stays_on_screen_until_the_next_one_has_words() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Check.", t);
    taken(&mut talk, "Check.", t);
    let first = answer(&mut talk, "Looking now.", t);
    assert_eq!(
        shown(&first).iter().filter(|e| ***e == SpeechEvent::NewAnswer).count(),
        1
    );
    // A message with only a tool call, then the final answer: the panel keeps the turn's words together.
    let mut silent = Vec::new();
    talk.reply_start();
    talk.reply_end("", t, &mut silent);
    assert!(
        shown(&silent).is_empty(),
        "a message with no words changes nothing: {silent:?}"
    );
    let last = answer(&mut talk, "Found it.", t);
    assert!(
        !shown(&last).contains(&&SpeechEvent::NewAnswer),
        "the same turn: the words are added"
    );
    assert!(shown(&last).contains(&&SpeechEvent::Produced("Found it.".into())));
}

#[test]
fn new_words_drop_what_was_still_to_be_said_of_the_reply_before() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Status?", t);
    taken(&mut talk, "Status?", t);
    answer(&mut talk, "Two jobs ran. Both passed.", t);
    let out = utter(&mut talk, "And the logs?", t + ms(500));
    assert_eq!(
        out.iter().filter(|a| matches!(a, Act::Stop { .. })).count(),
        2,
        "{out:?}"
    );
}

#[test]
fn stopping_the_speech_silences_the_rest_of_the_turn() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Tell me a story.", t);
    taken(&mut talk, "Tell me a story.", t);
    answer(&mut talk, "Once upon a time. There was a build.", t);
    let mut out = Vec::new();
    talk.stop_speech(t, &mut out);
    assert_eq!(out.iter().filter(|a| matches!(a, Act::Stop { .. })).count(), 2);
    assert_eq!(said(&answer(&mut talk, "And it failed.", t)), Vec::<&str>::new());
    utter(&mut talk, "Go on.", t);
    taken(&mut talk, "Go on.", t);
    assert_eq!(
        said(&answer(&mut talk, "It passed.", t)),
        ["It passed."],
        "the next turn speaks again"
    );
}

#[test]
fn an_interruption_that_was_noise_does_not_silence_the_rest_of_the_turn() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Run the checks.", t);
    taken(&mut talk, "Run the checks.", t);
    answer(&mut talk, "I will run them now.", t);
    let mut out = Vec::new();
    talk.speech_start(t + ms(100));
    talk.barge(t + ms(400), &mut out);
    assert!(out.iter().any(|a| matches!(a, Act::Stop { .. })), "{out:?}");
    talk.speech_end(320, t + ms(600), &mut Vec::new());
    assert_eq!(said(&answer(&mut talk, "All passed.", t + ms(900))), ["All passed."]);
    // Words over the reply do silence it, until they are sent.
    talk.speech_start(t + ms(1000));
    talk.barge(t + ms(1300), &mut out);
    talk.speech_end(900, t + ms(1900), &mut Vec::new());
    assert_eq!(
        said(&answer(&mut talk, "Also the lint.", t + ms(2000))),
        Vec::<&str>::new()
    );
}

/// The reply said aloud comes back through the mic when the canceller lets it through.
#[test]
fn the_reply_heard_back_is_dropped_and_twice_of_it_ends_the_trust_in_the_canceller() {
    let t = Instant::now();
    let mut talk = talk();
    talk.canceller(true);
    utter(&mut talk, "Status?", t);
    taken(&mut talk, "Status?", t);
    answer(
        &mut talk,
        "The database migration finished without any errors today.",
        t,
    );
    let mut out = Vec::new();
    talk.speaking(1, Some(3000), None, t, &mut out);
    let out = utter(
        &mut talk,
        "database migration finished without any errors",
        t + ms(1000),
    );
    assert_eq!(sent(&out), Vec::<&str>::new(), "{out:?}");
    assert!(!out.contains(&Act::Distrust), "once may be chance");
    let out = utter(&mut talk, "migration finished without any errors today", t + ms(1500));
    assert_eq!(sent(&out), Vec::<&str>::new(), "{out:?}");
    assert!(out.contains(&Act::Distrust), "twice is the canceller: {out:?}");
    let out = utter(
        &mut talk,
        "database migration finished without any errors",
        t + ms(1600),
    );
    assert_eq!(
        sent(&out).len(),
        1,
        "with no canceller the mic is closed while a reply plays: these are his words"
    );
}

#[test]
fn words_of_the_users_own_are_not_taken_for_the_reply() {
    let t = Instant::now();
    let mut talk = talk();
    talk.canceller(true);
    utter(&mut talk, "Status?", t);
    taken(&mut talk, "Status?", t);
    answer(&mut talk, "Should I delete the old branch now?", t);
    let mut out = Vec::new();
    talk.speaking(1, Some(2000), None, t, &mut out);
    assert_eq!(
        sent(&utter(&mut talk, "Yes, delete it.", t)),
        ["Yes, delete it."],
        "a short answer"
    );
    assert_eq!(
        sent(&utter(&mut talk, "No, keep that one until the release is out.", t)).len(),
        1
    );
}

/// Five words of the reply are its echo. Four are too few to tell it from a short answer, so they are sent.
#[test]
fn the_shortest_echo_has_five_words() {
    let t = Instant::now();
    for (heard, is_sent) in [
        ("the database migration finished", true),
        ("the database migration finished without", false),
    ] {
        let mut talk = talk();
        talk.canceller(true);
        utter(&mut talk, "Status?", t);
        taken(&mut talk, "Status?", t);
        answer(
            &mut talk,
            "The database migration finished without any errors today.",
            t,
        );
        let mut out = Vec::new();
        talk.speaking(1, Some(3000), None, t, &mut out);
        let out = utter(&mut talk, heard, t + ms(1000));
        // Whole or held for its rest: either way it is the user's.
        let taken_as_his = !sent(&out).is_empty() || shown(&out).iter().any(|e| matches!(e, SpeechEvent::Held(_)));
        assert_eq!(taken_as_his, is_sent, "{heard}: {out:?}");
    }
}

/// The answer was dropped as the reply's echo, and nothing said so.
#[test]
fn an_answer_that_repeats_the_question_is_the_users() {
    let t = Instant::now();
    let question = "Should I delete the old branch now?";
    let asked = |ended: Option<u64>| {
        let mut talk = talk();
        talk.canceller(true);
        utter(&mut talk, "Status?", t);
        taken(&mut talk, "Status?", t);
        answer(&mut talk, question, t);
        let mut out = Vec::new();
        talk.speaking(1, Some(2000), None, t, &mut out);
        if let Some(ended) = ended {
            talk.played(1, "done", t + ms(ended), &mut out);
        }
        talk
    };
    let repeated = "Delete the old branch now, please.";
    let out = utter(&mut asked(Some(2000)), repeated, t + ms(2001));
    assert_eq!(sent(&out), [repeated], "it began after the reply had ended");
    let yes = "Yes, delete the old branch now.";
    let out = utter(&mut asked(None), yes, t + ms(1500));
    assert_eq!(
        sent(&out),
        [yes],
        "said over the reply's last words, with a word of its own first"
    );
    let out = utter(&mut asked(None), repeated, t + ms(1500));
    assert_eq!(sent(&out), Vec::<&str>::new());
    assert!(
        shown(&out)
            .iter()
            .any(|e| matches!(e, SpeechEvent::Notice(text) if text.contains("Say it again"))),
        "a dropped utterance is said: {out:?}"
    );
    // The reply's own first word is no answer.
    let mut talk = talk();
    talk.canceller(true);
    utter(&mut talk, "Status?", t);
    taken(&mut talk, "Status?", t);
    answer(&mut talk, "No tests failed in the last run.", t);
    talk.speaking(1, Some(2000), None, t, &mut Vec::new());
    let out = utter(&mut talk, "no tests failed in the last run", t + ms(500));
    assert_eq!(sent(&out), Vec::<&str>::new(), "{out:?}");
}

/// A cough ended before the transcript of the sentence arrived: the sentence was dropped as "150 ms voiced".
#[test]
fn a_transcript_is_judged_by_its_own_length_and_not_by_the_latest_noise() {
    let t = Instant::now();
    let mut talk = talk();
    let mut out = Vec::new();
    talk.speech_start(t);
    talk.speech_end(3000, t + ms(3000), &mut out);
    talk.speech_start(t + ms(3500));
    talk.speech_end(150, t + ms(4700), &mut out);
    talk.heard("Run the tests again.", 3000, t + ms(5000), &mut out);
    assert_eq!(sent(&out), ["Run the tests again."]);
}

/// The live words of a noise stayed on the panel, over the answers to typed prompts.
#[test]
fn what_was_no_words_leaves_the_panel() {
    let t = Instant::now();
    let mut talk = talk();
    let mut out = Vec::new();
    talk.speech_start(t);
    talk.speech_end(499, t, &mut out);
    assert_eq!(shown(&out), [&SpeechEvent::NotWords]);
    out.clear();
    talk.speech_start(t);
    talk.speech_end(500, t, &mut out);
    assert_eq!(shown(&out), Vec::<&SpeechEvent>::new(), "its text may still come");
    talk.heard("Thank you.", 700, t, &mut out);
    assert_eq!(shown(&out), [&SpeechEvent::NotWords]);
}

/// The panel said "Thinking..." until the next utterance when a run ended with nothing said.
#[test]
fn a_run_that_ends_with_nothing_to_say_is_over_on_the_panel() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Check.", t);
    talk.user_message("[voice] Check.", t);
    let mut out = Vec::new();
    talk.agent_start(&mut out);
    assert_eq!(shown(&out), [&SpeechEvent::Thinking]);
    out.clear();
    talk.agent_end(false, t, &mut out);
    assert_eq!(shown(&out), [&SpeechEvent::AgentIdle]);
    // With a sentence still playing, its end says so, and a run that goes on does not hide it.
    answer(&mut talk, "All green.", t);
    out.clear();
    talk.agent_start(&mut out);
    talk.agent_end(false, t, &mut out);
    assert_eq!(shown(&out), Vec::<&SpeechEvent>::new());
    talk.played(1, "done", t, &mut out);
    assert!(shown(&out).contains(&&SpeechEvent::SpeechDone));
    assert!(!shown(&out).contains(&&SpeechEvent::Thinking));
}

/// What a control phrase or a navigation phrase asked, in the order it was asked.
fn commands(acts: &[Act]) -> (Vec<Control>, Vec<&str>) {
    let mut controls = Vec::new();
    let mut views = Vec::new();
    for act in acts {
        match act {
            Act::Command(control) => controls.push(*control),
            Act::Open(name) => views.push(name.as_str()),
            _ => {}
        }
    }
    (controls, views)
}

#[test]
fn a_control_phrase_and_a_view_name_are_not_sent_to_the_agent() {
    let now = Instant::now();
    for (words, control) in [
        ("What are you doing?", Control::WhatAreYouDoing),
        ("Faster.", Control::Faster),
    ] {
        let out = utter(&mut talk(), words, now);
        assert_eq!(commands(&out), (vec![control], vec![]), "{words}");
        assert_eq!(sent(&out), Vec::<&str>::new(), "{words}");
        assert!(
            shown(&out).iter().any(|e| matches!(e, SpeechEvent::Heard(_))),
            "{words}: it shows what it heard"
        );
        assert!(
            !shown(&out).contains(&&SpeechEvent::Thinking),
            "{words}: no answer is coming"
        );
    }
    let out = utter(&mut talk(), "Show files.", now);
    assert_eq!(commands(&out), (vec![], vec!["files"]));
    assert_eq!(sent(&out), Vec::<&str>::new());
    // Not the name of a view: it is for the agent, as is a control word inside a sentence.
    for words in ["Show me the diff.", "Make it faster."] {
        let out = utter(&mut talk(), words, now);
        assert_eq!(commands(&out), (vec![], vec![]), "{words}");
        assert_eq!(sent(&out), [words], "{words}");
    }
}

#[test]
fn the_run_state_of_a_control_phrase_follows_the_tool_the_speech_and_the_progress_words() {
    let now = Instant::now();
    let mut talk = talk();
    let idle = talk.run_state(false, 1.0, now);
    assert!(!idle.run_active && !idle.speech_playing && idle.current_tool.is_none());
    assert_eq!(
        (idle.speed_quarters, idle.progress_secs, idle.progress_default_secs),
        (4, Some(30), 30)
    );
    assert_eq!(
        (
            talk.run_state(false, 9.0, now).speed_quarters,
            talk.run_state(false, 0.1, now).speed_quarters
        ),
        (8, 3)
    );
    taken(&mut talk, "go", now);
    talk.tool_start("bash", now, &mut Vec::new());
    let busy = talk.run_state(true, 1.25, now + ms(7000));
    assert_eq!(
        (busy.current_tool.as_deref(), busy.elapsed_secs, busy.speed_quarters),
        (Some("bash"), Some(7), 5)
    );
    assert!(busy.speech_playing, "the acknowledgement of the tool is being said");
    assert_eq!(talk.run_state(false, 1.0, now).current_tool, None, "no run, no tool");
    let mut out = Vec::new();
    talk.hush(&mut out);
    assert!(out.iter().any(|a| matches!(a, Act::Stop { .. })), "{out:?}");
    assert!(!talk.run_state(true, 1.0, now).speech_playing);
    talk.tool_end();
    assert_eq!(talk.run_state(true, 1.0, now).current_tool, None);
    talk.tool_start("read", now, &mut Vec::new());
    talk.agent_end(false, now, &mut Vec::new());
    assert_eq!(talk.run_state(true, 1.0, now).current_tool, None, "the run ended");
}

#[test]
fn work_quietly_stops_the_progress_words_and_update_me_brings_them_back() {
    let now = Instant::now();
    let mut talk = talk();
    taken(&mut talk, "go", now);
    let mut out = Vec::new();
    talk.say_line("Nothing is running.".to_owned(), now, &mut out);
    assert_eq!(said(&out), ["Nothing is running."]);
    talk.hush(&mut Vec::new());
    talk.set_progress(None);
    assert_eq!(talk.run_state(true, 1.0, now).progress_secs, None);
    let mut out = Vec::new();
    talk.tick(now + ms(600_000), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
    talk.set_progress(Some(60));
    let state = talk.run_state(true, 1.0, now);
    assert_eq!((state.progress_secs, state.progress_default_secs), (Some(60), 30));
    talk.tick(now + ms(600_000), &mut out);
    assert!(said(&out).iter().any(|line| PROGRESS_PHRASES.contains(line)), "{out:?}");
}
