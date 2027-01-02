//! What voice mode says and when, driven by events and a test clock.

use std::time::{Duration, Instant};

use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{VOICE_NOTE, is_spoken};
use spidair_voice::ack::{FAILED_PHRASE, HELD_UP_PHRASE, PROGRESS_PHRASES, SLOW_PHRASES, TOOL_PHRASES, WAITING_PHRASE};

use ext_voice::Control;

use spidair_voice::answer::REST_ON_SCREEN;
use spidair_voice::tts::Pace;

use super::{Act, HOLD, Line, Manners, Talk, Voiced, voice_prompt};

fn talk() -> Talk {
    Talk::new(Manners {
        acknowledge: true,
        progress_every: Duration::from_secs(30),
        interrupts: true,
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

fn voice(ms: u64, alone_ms: Option<u64>) -> Voiced {
    Voiced {
        ms,
        alone_ms,
        faint: false,
    }
}

/// The user says `text` at `now`: an utterance of two seconds of voice.
fn utter(talk: &mut Talk, text: &str, now: Instant) -> Vec<Act> {
    let mut out = Vec::new();
    talk.speech_start(now);
    talk.speech_end(2000, now, &mut Vec::new());
    talk.heard(text, voice(2000, None), now, &mut out);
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
    let first = voice_prompt(Some(VOICE_NOTE), "hello");
    assert!(first.starts_with(VOICE_NOTE) && first.ends_with("[voice] hello"));
    assert!(is_spoken(&first));
    assert_eq!(voice_prompt(None, "again"), "[voice] again");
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
fn a_slow_answer_gets_a_word_within_a_second_then_progress_on_long_work() {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Why is the build slow?", t);
    taken(&mut talk, "Why is the build slow?", t);
    let mut out = Vec::new();
    talk.tick(t + ms(699), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new(), "not yet");
    talk.tick(t + ms(700), &mut out);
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
        interrupts: true,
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
    talk.heard(" .", voice(100, None), t + HOLD + ms(1600), &mut out);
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

/// What was asked of the playback: `hold`, `go on`, or `stop` for each sentence dropped.
fn playback(acts: &[Act]) -> Vec<&'static str> {
    acts.iter()
        .filter_map(|a| match a {
            Act::Hold(true) => Some("hold"),
            Act::Hold(false) => Some("go on"),
            Act::Stop { .. } => Some("stop"),
            _ => None,
        })
        .collect()
}

/// A reply of one sentence of three seconds plays since `t`; the mic is open over it.
fn replying(reply: &str, t: Instant) -> Talk {
    let mut talk = talk();
    talk.open_mic(true);
    utter(&mut talk, "Status?", t);
    taken(&mut talk, "Status?", t);
    answer(&mut talk, reply, t);
    talk.speaking(1, Some(3000), None, t, &mut Vec::new());
    talk
}

/// He speaks over the reply from `at` on, for `voiced` ms, and the recogniser hears `text` 400 ms later.
fn over_it(talk: &mut Talk, text: &str, at: Instant, voiced: u64) -> Vec<Act> {
    let mut out = Vec::new();
    talk.speech_start(at + ms(160));
    talk.barge(at + ms(260), &mut out);
    talk.speech_end(voiced, at + ms(voiced), &mut out);
    talk.heard(text, voice(voiced, None), at + ms(voiced + 400), &mut out);
    out
}

/// A cough cut the reply, and the rest of it was never heard.
#[test]
fn an_interruption_that_was_noise_only_holds_the_reply() {
    let t = Instant::now();
    let mut talk = replying("I will run them all now.", t);
    let mut out = Vec::new();
    talk.speech_start(t + ms(300));
    talk.barge(t + ms(400), &mut out);
    talk.barge(t + ms(450), &mut out);
    assert_eq!(playback(&out), ["hold"], "once");
    // What the agent writes meanwhile waits behind it.
    assert_eq!(said(&answer(&mut talk, "All passed.", t + ms(500))), ["All passed."]);
    talk.speech_end(160, t + ms(600), &mut out);
    assert_eq!(playback(&out), ["hold", "go on"]);
    assert!(shown(&out).contains(&&SpeechEvent::Resumed) && !shown(&out).contains(&&SpeechEvent::Interrupted));
    // The helper finds no words in a longer noise.
    out.clear();
    talk.speech_start(t + ms(1000));
    talk.barge(t + ms(1300), &mut out);
    talk.speech_end(900, t + ms(1900), &mut out);
    assert_eq!(playback(&out), ["hold"], "words may still come");
    talk.not_words(t + ms(2200), &mut out);
    assert_eq!(playback(&out), ["hold", "go on"]);
}

/// The reply stood still for five seconds: which of its words may come back moves with it.
#[test]
fn after_a_wait_the_words_of_the_reply_sound_later() {
    let t = Instant::now();
    let after_a_wait = |text: &str, at: u64| {
        // "running" sounds in the last fifth of three seconds.
        let mut talk = replying("The new version is installed and running.", t);
        let mut out = Vec::new();
        talk.speech_start(t);
        talk.barge(t + ms(300), &mut out);
        talk.speech_end(600, t + ms(2300), &mut out);
        talk.not_words(t + ms(5300), &mut out);
        out.clear();
        talk.speech_start(t + ms(at));
        talk.speech_end(600, t + ms(at), &mut out);
        talk.heard(text, voice(600, None), t + ms(at), &mut out);
        sent(&out).len()
    };
    assert_eq!(after_a_wait("running", 6500), 1, "it was not said yet: his own word");
    assert_eq!(after_a_wait("running", 7900), 0, "it was just said");
    assert_eq!(after_a_wait("the new version", 5400), 0);
}

#[test]
fn new_settings_change_how_often_it_speaks_and_forget_the_old_phrases() {
    let mut talk = talk();
    talk.set_progress(None);
    talk.set_manners(talk.manners);
    assert_eq!(
        talk.asked_every(),
        None,
        "another setting changed: what he asked for by voice stays"
    );
    let slower = Manners {
        progress_every: Duration::from_secs(60),
        ..talk.manners
    };
    talk.set_manners(slower);
    assert_eq!(talk.asked_every(), Some(60));
    talk.phrase_ready("Checking.".to_owned());
    assert_eq!(talk.told().1, 1);
    talk.phrases_gone();
    assert_eq!(talk.told().1, 0, "they were made with the old voice");
}

#[test]
fn words_over_the_reply_end_it_and_are_sent() {
    let t = Instant::now();
    let mut talk = replying("I will run them all now.", t);
    let out = over_it(&mut talk, "Wait, only the lint.", t + ms(500), 1200);
    assert_eq!(playback(&out), ["hold", "stop", "go on"], "nothing is left to go on");
    assert_eq!(sent(&out), ["Wait, only the lint."]);
    assert!(shown(&out).contains(&&SpeechEvent::Interrupted));
    // Half a sentence of his ends it too: it is not talked over.
    let mut talk = replying("I will run them all now.", t);
    let out = over_it(&mut talk, "Wait, we need to...", t + ms(500), 1200);
    assert_eq!(playback(&out), ["hold", "stop", "go on"]);
    assert_eq!(sent(&out), Vec::<&str>::new());
}

/// The recogniser is down: the reply does not wait for good.
#[test]
fn a_held_reply_goes_on_when_no_words_come() {
    let t = Instant::now();
    let mut talk = replying("I will run them all now.", t);
    let mut out = Vec::new();
    talk.speech_start(t);
    talk.barge(t + ms(300), &mut out);
    talk.tick(t + ms(60_000), &mut out);
    assert_eq!(playback(&out), ["hold"], "he is speaking");
    talk.speech_end(5000, t + ms(60_000), &mut out);
    talk.tick(t + ms(67_999), &mut out);
    assert_eq!(playback(&out), ["hold"]);
    talk.tick(t + ms(68_000), &mut out);
    assert_eq!(playback(&out), ["hold", "go on"]);
}

/// An utterance during which the reply never fell silent.
fn utter_over(talk: &mut Talk, text: &str, at: Instant) -> Vec<Act> {
    let mut out = Vec::new();
    talk.speech_start(at);
    talk.speech_end(900, at, &mut out);
    talk.heard(text, voice(900, Some(0)), at, &mut out);
    out
}

/// On speakers the canceller leaves a rest of the reply, and the recogniser makes any word of it ("school.").
#[test]
fn what_falls_silent_with_the_reply_was_the_reply() {
    let t = Instant::now();
    for (text, alone, is_sent) in [
        ("school.", Some(0), 0),
        ("and you will not have to go to the people", Some(199), 0),
        ("and you will not have to go to the people", Some(200), 1),
        ("Go ahead.", Some(0), 1),
        // Headphones, or no reply when it began.
        ("school.", None, 1),
    ] {
        // Too broken a sound to hold the reply: it is told apart all the same.
        let mut unheld = replying("The build took four minutes.", t);
        let mut out = Vec::new();
        unheld.speech_start(t + ms(660));
        unheld.speech_end(900, t + ms(1500), &mut out);
        unheld.heard(text, voice(900, alone), t + ms(1900), &mut out);
        assert_eq!(sent(&out).len(), is_sent, "not held, {text} {alone:?}: {out:?}");
        // With barge-in off the reply does not wait for him: his words over it are his.
        unheld.set_manners(Manners {
            interrupts: false,
            ..unheld.manners
        });
        assert_eq!(
            sent(&utter_over(&mut unheld, "Rename the old folder.", t + ms(2000))).len(),
            1
        );
        let mut talk = replying("The build took four minutes.", t);
        let mut out = Vec::new();
        talk.speech_start(t + ms(660));
        talk.barge(t + ms(760), &mut out);
        talk.speech_end(900, t + ms(1500), &mut out);
        talk.heard(text, voice(900, alone), t + ms(1900), &mut out);
        assert_eq!(sent(&out).len(), is_sent, "{text} {alone:?}: {out:?}");
        let last = if is_sent == 0 { "hold go on" } else { "hold stop go on" };
        assert_eq!(playback(&out).join(" "), last, "{text} {alone:?}");
    }
}

/// A canceller that fails is given up at once; a rest of the reply now and then does not end the interruptions for good.
#[test]
fn two_echoes_end_the_trust_only_when_they_come_close_together() {
    let t = Instant::now();
    for (apart, given_up) in [(59_999, true), (60_000, false)] {
        let mut talk = replying("The build took four minutes.", t);
        talk.speaking(1, Some(120_000), None, t, &mut Vec::new());
        assert!(!utter_over(&mut talk, "to the wall of the room", t).contains(&Act::Distrust));
        let again = utter_over(&mut talk, "one more of the floor", t + ms(apart));
        assert_eq!(again.contains(&Act::Distrust), given_up, "{apart} ms apart: {again:?}");
        let third = utter_over(&mut talk, "and to the law of it", t + ms(apart + 1));
        assert_eq!(third.contains(&Act::Distrust), !given_up, "told once");
    }
}

/// "Yeah." was what the recogniser made of the rest of the reply. His own is as loud as he is.
#[test]
fn a_faint_yes_over_the_reply_was_the_reply() {
    let t = Instant::now();
    for (text, faint, is_sent) in [
        ("Yeah.", true, 0),
        ("Yeah.", false, 1),
        ("No.", true, 0),
        ("No.", false, 1),
    ] {
        let mut talk = replying("The build took four minutes.", t);
        let mut out = Vec::new();
        talk.speech_start(t + ms(660));
        talk.barge(t + ms(760), &mut out);
        talk.speech_end(300, t + ms(960), &mut out);
        let heard = Voiced {
            faint,
            ..voice(300, Some(0))
        };
        talk.heard(text, heard, t + ms(1300), &mut out);
        assert_eq!(sent(&out).len(), is_sent, "{text} faint {faint}: {out:?}");
        let told = shown(&out).iter().any(|e| matches!(e, SpeechEvent::Notice(_)));
        assert!(!told, "nobody spoke: nobody is asked to say it again");
    }
}

/// "the new version." and "and song, song." were sent as his prompts, and cut the reply (27 December).
#[test]
fn a_piece_of_the_reply_is_never_a_prompt_and_does_not_end_it() {
    let t = Instant::now();
    let version = "The new version is installed and running.";
    // It did not hold the reply: more of it is heard.
    let mut talk = replying(version, t);
    let mut out = Vec::new();
    talk.speech_start(t + ms(1300));
    talk.speech_end(1300, t + ms(2500), &mut out);
    talk.heard("is installed and running", voice(1300, None), t + ms(2900), &mut out);
    assert_eq!((sent(&out).len(), playback(&out).len()), (0, 0), "{out:?}");
    for (reply, piece, at) in [
        (version, "the new version.", 100),
        ("It plays a song and another song and ends.", "and song, song.", 900),
        (version, "running", 2200),
        // A word of it misheard.
        (version, "the new virgin", 100),
    ] {
        let mut talk = replying(reply, t);
        let out = over_it(&mut talk, piece, t + ms(at), 700);
        assert_eq!(sent(&out), Vec::<&str>::new(), "{piece}: {out:?}");
        assert_eq!(playback(&out), ["hold", "go on"], "{piece}");
        // Its last words may come back when it has ended, whether the mic was open over it or not.
        for open in [true, false] {
            let mut talk = replying(reply, t);
            talk.open_mic(open);
            talk.played(1, "done", t + ms(3000), &mut Vec::new());
            let last = reply.split_whitespace().last().unwrap_or_default();
            for (after, is_sent) in [(100, 0), (1900, 0), (4000, 1)] {
                let mut again = Vec::new();
                talk.speech_start(t + ms(3000 + after));
                talk.speech_end(600, t + ms(3700 + after), &mut again);
                talk.heard(last, voice(600, None), t + ms(3900 + after), &mut again);
                assert_eq!(sent(&again).len(), is_sent, "{last} after {after} ms: {again:?}");
                assert!(!again.contains(&Act::Distrust), "after the reply it may have been him");
            }
        }
    }
}

/// The words `text` said from `from` to `to` ms into a reply of three seconds, with no hold: whether they are his.
fn is_his(talk: &mut Talk, text: &str, t: Instant, (from, to): (u64, u64)) -> bool {
    let mut out = Vec::new();
    talk.speech_start(t + ms(from));
    talk.speech_end(600, t + ms(to), &mut out);
    talk.heard(text, voice(600, None), t + ms(to), &mut out);
    !sent(&out).is_empty()
}

/// The speech service says when each word ends. Without that, or with times that are not those of the words, they are taken
/// to be spread over the sentence by their length.
#[test]
fn a_word_counts_as_said_when_the_speech_service_says_it_was() {
    let t = Instant::now();
    for (ends, his) in [
        (Some(vec![2000, 2500, 3000]), true),
        (Some(vec![2000]), false),
        (None, false),
    ] {
        let mut talk = talk();
        talk.open_mic(true);
        utter(&mut talk, "Status?", t);
        taken(&mut talk, "Status?", t);
        answer(&mut talk, "Alpha bravo charlie.", t);
        talk.speaking(1, Some(3000), ends.clone(), t, &mut Vec::new());
        assert_eq!(is_his(&mut talk, "Bravo.", t, (1200, 1500)), his, "{ends:?}");
    }
}

/// How much of a likeness makes an echo depends on whether the reply still sounded, and on whether the mic was open to it.
#[test]
fn what_is_like_the_reply_is_its_echo_only_where_the_mic_could_hear_it() {
    let t = Instant::now();
    let reply = "The new version is installed and running.";
    let ended = |open: bool| {
        let mut talk = replying(reply, t);
        talk.open_mic(open);
        talk.played(1, "done", t + ms(3000), &mut Vec::new());
        talk
    };
    // Five words are held against the whole sentences.
    assert!(!is_his(
        &mut replying(reply, t),
        "the new version is installed",
        t,
        (500, 2000)
    ));
    // With the mic closed over the reply they were said after it.
    assert!(is_his(
        &mut ended(false),
        "version is installed and running",
        t,
        (3400, 5000)
    ));
    // One word of three is another: over the reply it was misheard, after it, or with the mic closed, it is his.
    let other = "installed and ruined";
    assert!(!is_his(&mut replying(reply, t), other, t, (1500, 2900)));
    assert!(is_his(&mut ended(true), other, t, (3100, 3900)));
    // "No" is an answer, unless the reply has just said it.
    let no = "No tests failed in the last run.";
    assert!(!is_his(&mut replying(no, t), "No tests.", t, (100, 900)));
    assert!(is_his(&mut replying(reply, t), "No.", t, (100, 900)));
    let mut closed = replying(reply, t);
    closed.open_mic(false);
    assert!(is_his(&mut closed, other, t, (1500, 2900)));
}

/// "One moment." is for silence: not after something was heard, and not the same words each time.
#[test]
fn a_word_for_a_slow_answer_is_said_only_into_silence_and_changes() {
    let t = Instant::now();
    let mut heard = replying("All is well.", t);
    heard.played(1, "done", t + ms(900), &mut Vec::new());
    let mut out = Vec::new();
    heard.tick(t + ms(1500), &mut out);
    assert_eq!(
        said(&out),
        Vec::<&str>::new(),
        "the reply was heard, and the agent works on"
    );
    let mut slow = talk();
    let mut phrases = Vec::new();
    for turn in 0..3u32 {
        let at = t + Duration::from_secs(20) * turn;
        utter(&mut slow, "And now?", at);
        taken(&mut slow, "And now?", at);
        out.clear();
        slow.tick(at + ms(700), &mut out);
        phrases.extend(said(&out).into_iter().map(str::to_owned));
    }
    assert_eq!(phrases, SLOW_PHRASES);
}

#[test]
fn the_users_short_answers_get_through_over_a_reply_and_behind_it() {
    let t = Instant::now();
    let question = "Should I delete the old branch, or keep the new version?";
    for (said, voiced) in [
        ("Yes.", 300),
        ("No.", 260),
        ("Delete it.", 600),
        ("Yes, delete it.", 900),
    ] {
        let mut talk = replying(question, t);
        let out = over_it(&mut talk, said, t + ms(2600), voiced);
        assert_eq!(sent(&out), [said], "{out:?}");
        let mut talk = replying(question, t);
        talk.played(1, "done", t + ms(3000), &mut Vec::new());
        let mut out = Vec::new();
        talk.speech_start(t + ms(3300));
        talk.speech_end(voiced, t + ms(4000), &mut out);
        talk.heard(said, voice(voiced, None), t + ms(4200), &mut out);
        assert_eq!(sent(&out), [said]);
    }
    let mut talk = replying(question, t);
    let out = over_it(&mut talk, "Stop.", t + ms(1000), 350);
    assert_eq!(commands(&out).0, [Control::Stop]);
    assert_eq!(
        playback(&out),
        ["hold"],
        "the control ends it: nothing more of it is heard"
    );
    talk.hush(&mut Vec::new());
    // Words the reply used long ago are his.
    let mut talk = replying(question, t);
    talk.speaking(1, Some(9000), None, t, &mut Vec::new());
    let out = over_it(&mut talk, "Should I?", t + ms(8000), 500);
    assert_eq!(sent(&out), ["Should I?"]);
}

/// He heard no acknowledgement: the reply's first sentence was with the speech service for 3 to 12 seconds.
#[test]
fn a_ready_phrase_is_said_ahead_of_a_reply_that_is_still_being_made() {
    let t = Instant::now();
    let ahead = |out: &[Act]| {
        out.iter()
            .filter_map(|a| match a {
                Act::Speak { text, ahead: true, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let slow = |ready: &[&str]| {
        let mut talk = talk();
        for phrase in ready {
            talk.phrase_ready((*phrase).to_owned());
        }
        utter(&mut talk, "Status?", t);
        taken(&mut talk, "Status?", t);
        answer(&mut talk, "Two jobs ran. Both passed.", t + ms(400));
        let mut out = Vec::new();
        talk.tick(t + ms(699), &mut out);
        assert_eq!(said(&out), Vec::<&str>::new());
        talk.tick(t + ms(700), &mut out);
        talk.tick(t + ms(5000), &mut out);
        (talk, out)
    };
    let (mut talk, out) = slow(&[SLOW_PHRASES[1], TOOL_PHRASES[0]]);
    assert_eq!(ahead(&out), [SLOW_PHRASES[1]], "the one that is ready, once");
    // The helper had it no more: nobody waits for it.
    talk.played(3, "not_ready", t + ms(5100), &mut Vec::new());
    assert!(talk.run_state(true, 1.0, t).speech_playing);
    let (_, out) = slow(&[]);
    assert_eq!(
        said(&out),
        Vec::<&str>::new(),
        "none ready: it would come behind the reply"
    );
    // The reply was heard in time: no words before it.
    let mut quick = replying("All is well.", t);
    quick.phrase_ready(SLOW_PHRASES[0].to_owned());
    let mut out = Vec::new();
    quick.tick(t + ms(900), &mut out);
    assert_eq!(said(&out), Vec::<&str>::new());
}

/// The reply said aloud comes back through the mic when the canceller lets it through.
#[test]
fn the_reply_heard_back_is_dropped_and_twice_of_it_ends_the_trust_in_the_canceller() {
    let t = Instant::now();
    let mut talk = talk();
    talk.open_mic(true);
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
    talk.open_mic(true);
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

/// The answer was dropped as the reply's echo, and nothing said so.
#[test]
fn an_answer_that_repeats_the_question_is_the_users() {
    let t = Instant::now();
    let question = "Should I delete the old branch now?";
    let asked = |ended: Option<u64>| {
        let mut talk = talk();
        talk.open_mic(true);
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
    talk.open_mic(true);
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
    talk.heard("Run the tests again.", voice(3000, None), t + ms(5000), &mut out);
    assert_eq!(sent(&out), ["Run the tests again."]);
}

/// The live words of a noise stayed on the panel, over the answers to typed prompts.
#[test]
fn what_was_no_words_leaves_the_panel() {
    let t = Instant::now();
    let mut talk = talk();
    let mut out = Vec::new();
    talk.speech_start(t);
    talk.speech_end(199, t, &mut out);
    assert_eq!(shown(&out), [&SpeechEvent::NotWords]);
    out.clear();
    talk.speech_start(t);
    talk.speech_end(200, t, &mut out);
    assert_eq!(shown(&out), Vec::<&SpeechEvent>::new(), "its text may still come");
    talk.heard("Thank you.", voice(700, None), t, &mut out);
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
    talk.say_line("Nothing is running.", now, &mut out);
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

/// Stands in for the helper: plays what it is given, one sentence after the other, in a voice of 15 characters a second at
/// speed 1.0.
struct Player {
    now: Instant,
    speed: f64,
    /// How fast the voice itself talks, in the audio it makes.
    voice: f64,
    queue: Vec<(u64, String, f64)>,
    heard: Vec<String>,
    /// The panel's words of the reply.
    panel: Vec<String>,
    /// The most speech it ever had, in seconds.
    most: f64,
    log: Vec<String>,
}

impl Player {
    fn new(now: Instant, speed: f64) -> Self {
        Self {
            now,
            speed,
            voice: 1.0,
            queue: Vec::new(),
            heard: Vec::new(),
            panel: Vec::new(),
            most: 0.0,
            log: Vec::new(),
        }
    }

    fn take(&mut self, acts: Vec<Act>) {
        for act in acts {
            match act {
                Act::Speak { generation, text, .. } => {
                    let chars = f64::from(u32::try_from(text.chars().count()).unwrap());
                    self.queue.push((generation, text, chars / 15.0 / self.voice));
                }
                Act::Stop { generation } => self.queue.retain(|(queued, ..)| *queued != generation),
                Act::Show(SpeechEvent::NewAnswer) => self.panel.clear(),
                Act::Show(SpeechEvent::Produced(text)) => {
                    self.panel.extend(text.split_whitespace().map(str::to_owned));
                }
                Act::Show(SpeechEvent::Unsaid(words)) => self.panel.truncate(self.panel.len() - words),
                Act::Log(line) => self.log.push(line),
                _ => {}
            }
        }
        self.most = self
            .most
            .max(self.queue.iter().map(|(.., seconds)| seconds / self.speed).sum());
    }

    /// The next sentence begins: its generation and how long it lasts.
    fn begin(&mut self, talk: &mut Talk) -> Option<(u64, Duration)> {
        let (generation, text, seconds) = self.queue.first()?.clone();
        // The helper times the audio as it was made; it plays at the speed in use.
        let made = Duration::from_secs_f64(seconds);
        let lasts = made.div_f64(self.speed);
        let mut out = Vec::new();
        self.heard.push(text);
        talk.speaking(
            generation,
            Some(u64::try_from(made.as_millis()).unwrap()),
            None,
            self.now,
            &mut out,
        );
        self.take(out);
        Some((generation, lasts))
    }

    fn end(&mut self, talk: &mut Talk, (generation, lasts): (u64, Duration), reason: &str) {
        let mut out = Vec::new();
        self.now += lasts;
        self.queue.retain(|(queued, ..)| *queued != generation);
        talk.played(generation, reason, self.now, &mut out);
        self.take(out);
    }

    /// Plays until nothing is left, or for `at_most`.
    fn play(&mut self, talk: &mut Talk, at_most: Duration) {
        let until = self.now + at_most;
        while self.now < until
            && let Some(sentence) = self.begin(talk)
        {
            self.end(talk, sentence, "done");
        }
    }
}

const FOR_EVER: Duration = Duration::from_secs(100_000);

/// A conversation in which the user asked something, and who plays the answers.
fn asked(speed: f64) -> (Talk, Player) {
    let t = Instant::now();
    let mut talk = talk();
    utter(&mut talk, "Explain it to me.", t);
    taken(&mut talk, "Explain it to me.", t);
    let mut player = Player::new(t, speed);
    at_speed(&mut talk, &mut player, speed);
    (talk, player)
}

fn at_speed(talk: &mut Talk, player: &mut Player, speed: f64) {
    let mut out = Vec::new();
    player.speed = speed;
    talk.tempo(speed, player.now, &mut out);
    player.take(out);
}

/// The agent writes `reply` a few letters at a time, far faster than it is read out.
fn written(talk: &mut Talk, player: &mut Player, reply: &str) {
    let mut out = Vec::new();
    talk.reply_start();
    let letters: Vec<char> = reply.chars().collect();
    for part in letters.chunks(7) {
        talk.reply_delta(&part.iter().collect::<String>(), player.now, &mut out);
    }
    talk.reply_end(reply, player.now, &mut out);
    player.take(out);
}

/// The words of a number: every sentence of a test reply is another one.
fn nth(n: u64) -> String {
    spidair_voice::speech::number_words(n)
}

/// A reply of `count` sentences of about 75 characters, five seconds each at speed 1.0.
fn sentences(count: u64) -> Vec<String> {
    let of = |n| {
        format!(
            "Step {} of the plan was looked at with care and it can be done as it is.",
            nth(n)
        )
    };
    (1..=count).map(of).collect()
}

/// Operator, 28 December 2026: "Let the answer speak." The questions at the end of a long reply were never heard.
#[test]
fn a_reply_of_three_minutes_is_read_to_its_last_sentence() {
    let (mut talk, mut player) = asked(1.0);
    let mut reply = sentences(40);
    reply.push("Do you want me to do that now?".to_owned());
    written(&mut talk, &mut player, &reply.join(" "));
    let from = player.now;
    player.play(&mut talk, FOR_EVER);
    assert!(player.now - from > Duration::from_secs(180), "{:?}", player.now - from);
    assert_eq!(player.heard, reply);
    assert!(
        player.most < 30.0,
        "the helper never has more than the next sentences: {} s",
        player.most
    );
    assert!(!talk.is_reading());
}

/// The helper has two sentences behind the one that plays, and 20 s of speech at least: no more is made than that.
#[test]
fn the_helper_gets_the_next_sentences_and_no_more() {
    let given = |lengths: &[usize]| {
        let (mut talk, mut player) = asked(1.0);
        let mut out = Vec::new();
        talk.reply_start();
        let lines = lengths.iter().map(|chars| "a".repeat(*chars)).collect();
        talk.say(1, lines, player.now, &mut out);
        player.take(out);
        player.queue.len()
    };
    // 155 characters are 10 s.
    assert_eq!(given(&[31; 20]), 10, "2 s each");
    assert_eq!(given(&[310; 20]), 3, "20 s each");
    assert_eq!(given(&[155, 93, 62, 31, 31]), 3, "20 s to the point");
    assert_eq!(given(&[155, 93, 61, 31, 31]), 4);
}

/// What is kept is 20 minutes at the highest speed, to the character.
#[test]
fn a_reply_is_kept_up_to_twice_what_can_be_read_out() {
    let (mut talk, player) = asked(2.0);
    let mut out = Vec::new();
    talk.reply_start();
    // The helper has 7 of them, 37,200 characters wait.
    talk.say(1, vec!["a".repeat(100); 379], player.now, &mut out);
    assert_eq!(talk.waiting.len(), 372);
    assert!(talk.reply.is_some());
    talk.say(1, vec!["a".to_owned()], player.now, &mut out);
    assert!(talk.reply.is_none());
}

#[test]
fn a_reply_that_runs_away_is_read_for_ten_minutes_at_any_speed() {
    let mut read = Vec::new();
    for speed in [1.0, 2.0] {
        let (mut talk, mut player) = asked(speed);
        let all = sentences(400);
        written(&mut talk, &mut player, &all.join(" "));
        let from = player.now;
        player.play(&mut talk, FOR_EVER);
        let seconds = (player.now - from).as_secs();
        assert!((590..=615).contains(&seconds), "{seconds} s at {speed}");
        assert_eq!(player.heard.pop().as_deref(), Some(REST_ON_SCREEN));
        assert_eq!(player.heard, all[..player.heard.len()], "whole sentences, in order");
        assert_eq!(
            player.panel.join(" "),
            player.heard.join(" "),
            "the panel shows what is read out"
        );
        read.push(player.heard.concat().len());
    }
    assert!(
        (read[0] * 2).abs_diff(read[1]) < read[0] / 20,
        "twice as much at twice the speed: {read:?} characters"
    );
}

#[test]
fn ten_minutes_are_ten_minutes_when_the_speed_changes_on_the_way() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(400).join(" "));
    let from = player.now;
    player.play(&mut talk, Duration::from_secs(300));
    at_speed(&mut talk, &mut player, 2.0);
    player.play(&mut talk, FOR_EVER);
    let seconds = (player.now - from).as_secs();
    assert!((590..=615).contains(&seconds), "{seconds} s");
    assert_eq!(player.heard.last().map(String::as_str), Some(REST_ON_SCREEN));
}

/// The estimate follows the voice in use: one that speaks half as fast says half as much in ten minutes.
#[test]
fn a_slow_voice_is_read_for_ten_minutes_too() {
    let (mut talk, mut player) = asked(1.0);
    player.voice = 0.5;
    written(&mut talk, &mut player, &sentences(400).join(" "));
    let from = player.now;
    player.play(&mut talk, FOR_EVER);
    let seconds = (player.now - from).as_secs();
    assert!((590..=640).contains(&seconds), "{seconds} s");
    let mut out = Vec::new();
    talk.voice_changed(player.now, &mut out);
    assert_eq!(talk.pace, Pace::default(), "nothing is known of another voice");
}

/// Finding delta-c0de0461-3#9: one very long sentence was cut, and nothing said so.
#[test]
fn a_sentence_without_an_end_is_read_in_pieces_and_cut_with_a_word_about_it() {
    let step = |n| format!("step {} goes on, ", nth(n));
    let (mut talk, mut player) = asked(1.0);
    let long = format!("First {}and that is all.", (1..=60).map(step).collect::<String>());
    written(&mut talk, &mut player, &long);
    player.play(&mut talk, FOR_EVER);
    assert_eq!(player.heard.join(" "), long, "a minute and a half: no word is lost");
    assert!(player.heard.iter().all(|piece| piece.chars().count() <= 300));

    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &(1..=900).map(step).collect::<String>());
    let from = player.now;
    player.play(&mut talk, FOR_EVER);
    let seconds = (player.now - from).as_secs();
    assert!((625..=655).contains(&seconds), "{seconds} s");
    assert_eq!(player.heard.last().map(String::as_str), Some(REST_ON_SCREEN));
}

/// A sentence that ends soon after the ten minutes is finished.
#[test]
fn the_sentence_at_the_ten_minutes_is_finished() {
    let (mut talk, mut player) = asked(1.0);
    let end = format!(
        "And then {}.",
        "it is said once more, ".repeat(30).trim_end_matches(", ")
    );
    let mut before = sentences(200);
    while before.join(" ").len() > 585 * 15 {
        before.pop();
    }
    let reply = format!("{} {end} Never said.", before.join(" "));
    written(&mut talk, &mut player, &reply);
    player.play(&mut talk, FOR_EVER);
    let heard = player.heard.join(" ");
    assert!(heard.ends_with(&format!("{end} {REST_ON_SCREEN}")), "{heard}");
}

#[test]
fn a_stop_in_the_middle_of_a_long_reply_ends_it() {
    type Stop = fn(&mut Talk, Instant, &mut Vec<Act>);
    let stops: [(&str, Stop); 3] = [
        ("Esc, the mic key", Talk::stop_speech),
        ("the word stop", |talk, _, out| talk.hush(out)),
        ("his next words", |talk, now, out| {
            out.extend(utter(talk, "What about the tests?", now));
        }),
    ];
    for (how, stop) in stops {
        let (mut talk, mut player) = asked(1.0);
        let all = sentences(100).join(" ");
        let (first, rest) = all.split_at(all.len() / 2);
        let mut out = Vec::new();
        talk.reply_start();
        talk.reply_delta(first, player.now, &mut out);
        player.take(out);
        player.play(&mut talk, Duration::from_secs(60));
        let playing = player.begin(&mut talk);
        assert!(playing.is_some() && talk.is_reading(), "{how}");
        let mut out = Vec::new();
        stop(&mut talk, player.now, &mut out);
        assert!(shown(&out).contains(&&SpeechEvent::Interrupted), "{how}: {out:?}");
        // The reply is still being written.
        talk.reply_delta(rest, player.now, &mut out);
        talk.reply_end(&all, player.now, &mut out);
        assert_eq!(said(&out), Vec::<&str>::new(), "{how}");
        player.take(out);
        assert!(
            player.queue.is_empty() && !talk.is_reading(),
            "{how}: {:?}",
            player.queue
        );
        let mut out = Vec::new();
        talk.played(1000, "done", player.now, &mut out);
        assert_eq!(said(&out), Vec::<&str>::new(), "{how}");
    }
}

/// "Faster" said into a long reply takes no sentence back: what the helper has is played faster.
#[test]
fn a_new_speed_takes_nothing_back_and_nothing_is_said_twice() {
    let (mut talk, mut player) = asked(1.0);
    let all = sentences(30);
    written(&mut talk, &mut player, &all.join(" "));
    player.play(&mut talk, Duration::from_secs(30));
    let playing = player.begin(&mut talk).unwrap();
    let held: Vec<u64> = player.queue.iter().map(|(generation, ..)| *generation).collect();
    let mut out = Vec::new();
    player.speed = 2.0;
    talk.tempo(2.0, player.now, &mut out);
    assert!(
        !out.iter().any(|act| matches!(act, Act::Stop { .. })),
        "nothing is made again"
    );
    player.take(out);
    let kept: Vec<u64> = player.queue.iter().map(|(generation, ..)| *generation).collect();
    assert!(kept.starts_with(&held), "{kept:?} after {held:?}");
    assert_eq!(kept[0], playing.0, "the sentence being heard goes on");
    player.end(&mut talk, playing, "done");
    player.play(&mut talk, FOR_EVER);
    assert_eq!(player.heard, all);
    assert_eq!(player.panel.join(" "), all.join(" "));
}

/// The question on screen is named after the reply that leads to it, not in the middle of it.
#[test]
fn what_the_engine_has_to_say_waits_for_the_end_of_the_reply() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(20).join(" "));
    let mut out = Vec::new();
    talk.tool_start("ask_user_question", player.now, &mut out);
    player.take(out);
    player.play(&mut talk, FOR_EVER);
    assert_eq!(player.heard.len(), 21);
    assert_eq!(player.heard.last().map(String::as_str), Some(WAITING_PHRASE));
}

/// A reply behind one that was cut is read, for ten minutes of its own, and the panel shows its words.
#[test]
fn the_reply_after_one_that_was_cut_is_read() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(300).join(" "));
    written(&mut talk, &mut player, "This is the second one. It is short.");
    player.play(&mut talk, FOR_EVER);
    let end: Vec<&str> = player.heard.iter().rev().take(3).map(String::as_str).collect();
    assert_eq!(end, ["It is short.", "This is the second one.", REST_ON_SCREEN]);
    assert!(
        player
            .panel
            .join(" ")
            .ends_with("as it is. This is the second one. It is short.")
    );
}

/// A model that repeats itself for ever: what can never be read out is not kept.
#[test]
fn a_reply_without_an_end_is_not_kept_in_memory() {
    let (mut talk, mut player) = asked(2.0);
    written(
        &mut talk,
        &mut player,
        &"The same sentence is written over and over again. ".repeat(8000),
    );
    let waits: usize = talk.waiting.iter().map(Line::chars).sum();
    assert!((30_000..45_000).contains(&waits), "{waits} characters");
    player.play(&mut talk, FOR_EVER);
    assert_eq!(player.heard.last().map(String::as_str), Some(REST_ON_SCREEN));
}

/// With the speech service gone each of the sentences of a long reply would be tried, and its failure shown.
#[test]
fn a_reply_that_cannot_be_played_is_given_up() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(50).join(" "));
    let fail = |talk: &mut Talk, player: &mut Player| {
        let generation = player.queue[0].0;
        player.end(talk, (generation, Duration::ZERO), "failed");
    };
    fail(&mut talk, &mut player);
    fail(&mut talk, &mut player);
    player.play(&mut talk, Duration::from_secs(1));
    assert_eq!(player.heard.len(), 1, "one that is played starts the count again");
    for _ in 0..3 {
        fail(&mut talk, &mut player);
    }
    let left = player.queue.len();
    player.play(&mut talk, FOR_EVER);
    assert_eq!(player.heard.len(), 1 + left, "only what the helper had already");
    assert!(player.log.iter().any(|line| line.contains("cannot be played")));
}

/// The connection broke in a long reply and the request was sent again: the new text is not read after all of the old.
#[test]
fn a_reply_that_broke_off_is_not_read_to_its_end() {
    let (mut talk, mut player) = asked(1.0);
    let all = sentences(30);
    let mut out = Vec::new();
    talk.reply_start();
    talk.reply_delta(&all.join(" "), player.now, &mut out);
    talk.reply_broke(&mut out);
    player.take(out);
    let given = player.queue.len();
    assert!((3..8).contains(&given), "{given}");
    written(&mut talk, &mut player, "Once more.");
    player.play(&mut talk, FOR_EVER);
    let mut expected = all[..given].to_vec();
    expected.push("Once more.".to_owned());
    assert_eq!(player.heard, expected);
    assert_eq!(player.panel.join(" "), expected.join(" "));
}

/// The operator's log of 28 December 2026, 19:16:41.446 to 19:16:44.642: "Let me think." was said, 480 ms later the mic
/// heard 544 ms of voice, the reply was held, and the same words went to the agent as a steer.
#[test]
fn an_acknowledgement_heard_back_is_not_a_prompt() {
    let phrase = "Let me think.";
    for (heard, ends_at) in [(phrase, Some(1200)), (phrase, None), ("Let me sink.", None)] {
        let t = Instant::now();
        let mut talk = talk();
        talk.open_mic(true);
        utter(&mut talk, "Why is the build slow?", t);
        taken(&mut talk, "Why is the build slow?", t);
        let mut out = Vec::new();
        talk.say_line(phrase, t, &mut out);
        talk.speaking(1, Some(1190), None, t + ms(10), &mut out);
        talk.speech_start(t + ms(489));
        talk.barge(t + ms(591), &mut out);
        if let Some(at) = ends_at {
            talk.played(1, "done", t + ms(at), &mut out);
        }
        out.clear();
        talk.speech_end(544, t + ms(2890), &mut out);
        talk.heard(heard, voice(544, None), t + ms(3196), &mut out);
        assert_eq!(sent(&out), Vec::<&str>::new(), "{heard} {ends_at:?}");
    }
}

/// Second review, F: a question whose audio had not begun when the speed changed is not said after it was decided.
#[test]
fn a_decided_question_taken_back_by_a_speed_change_is_not_said() {
    let (mut talk, mut player) = asked(1.0);
    let mut out = Vec::new();
    talk.open_question(player.now, &mut out);
    talk.ask_say("Shall I run it?", player.now, &mut out);
    player.take(out);
    at_speed(&mut talk, &mut player, 1.5);
    let mut out = Vec::new();
    talk.close_question(player.now, &mut out);
    player.take(out);
    player.play(&mut talk, FOR_EVER);
    assert!(
        !player.heard.iter().any(|text| text.contains("Shall I run it")),
        "{:?}",
        player.heard
    );
}

/// A new speed re-times the sentence in the helper's hands and the reading count that holds it.
#[test]
fn a_new_speed_re_times_the_sentence_in_the_helpers_hands_and_the_reading_count() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(1).join(" "));
    let (generation, _) = player.begin(&mut talk).expect("a sentence plays");
    let before = talk
        .pending
        .iter()
        .find(|s| s.generation == generation)
        .expect("pending")
        .seconds;
    let reading = talk.reading.seconds;
    let mut out = Vec::new();
    talk.tempo(2.0, player.now, &mut out);

    let sentence = talk
        .pending
        .iter()
        .find(|s| s.generation == generation)
        .expect("pending");
    assert!(
        (sentence.seconds - before * 0.5).abs() < 1e-9,
        "{} after {before}",
        sentence.seconds
    );
    assert!(
        (talk.reading.seconds - (reading - before * 0.5)).abs() < 1e-6,
        "the reading count moves with it: {} after {reading}",
        talk.reading.seconds
    );
}

/// A new speed ends the words of the sentence playing sooner or later by the ratio of the speeds, from the time passed.
#[test]
fn a_new_speed_ends_the_words_left_of_the_sentence_playing_by_the_ratio() {
    let (mut talk, mut player) = asked(1.0);
    written(&mut talk, &mut player, &sentences(1).join(" "));
    player.begin(&mut talk).expect("a sentence plays");
    let (start, ends) = {
        let entry = talk.played.last().expect("it is played");
        (entry.start, entry.ends.clone())
    };
    let passed = ends[ends.len() / 2];
    let mut out = Vec::new();
    talk.tempo(2.0, start + Duration::from_millis(passed), &mut out);
    // Half of what is left, rounded up.
    let want: Vec<u64> = ends
        .iter()
        .map(|&word_end| {
            if word_end > passed {
                passed + (word_end - passed).div_ceil(2)
            } else {
                word_end
            }
        })
        .collect();
    assert_eq!(
        talk.played.last().expect("played").ends,
        want,
        "the words left end sooner"
    );
}

/// A sentence takes the audio it was made with over the speed it plays at.
#[test]
fn a_sentence_takes_its_audio_over_the_speed_it_plays_at() {
    let (mut talk, mut player) = asked(2.0);
    written(&mut talk, &mut player, &sentences(1).join(" "));
    let made = player.queue[0].2;
    let (generation, lasts) = player.begin(&mut talk).expect("a sentence plays");
    let said = talk
        .pending
        .iter()
        .find(|s| s.generation == generation)
        .expect("pending")
        .seconds;
    assert!((said - made / 2.0).abs() < 2e-3, "{said} s at 2x of {made} s made");
    assert!(
        (lasts.as_secs_f64() - made / 2.0).abs() < 2e-3,
        "{lasts:?} at 2x of {made} s"
    );
    let last_word_ends = talk.played.last().expect("played").ends.last().copied().expect("words");
    let audio = Duration::from_secs_f64(made / 2.0).as_millis();
    assert!(
        u128::from(last_word_ends).abs_diff(audio) <= 2,
        "the last word ends with the sentence: {last_word_ends} ms of {audio}"
    );
}

/// While a question is on screen the engine says no words of its own, and does not keep them for later.
#[test]
fn a_failed_run_is_not_told_while_a_question_is_on_screen() {
    let (mut talk, mut player) = asked(1.0);
    let mut out = Vec::new();
    talk.open_question(player.now, &mut out);
    talk.agent_end(true, player.now, &mut out);
    talk.close_question(player.now, &mut out);
    player.take(out);
    player.play(&mut talk, FOR_EVER);
    assert!(
        !player.heard.iter().any(|text| text.contains(FAILED_PHRASE)),
        "{:?}",
        player.heard
    );
}

#[test]
fn a_question_takes_back_the_unheard_reply_and_is_said_next() {
    let t = Instant::now();
    let mut talk = replying("One sentence here. Another sentence follows. A third one too.", t);
    let mut acts = Vec::new();
    talk.open_question(t, &mut acts);
    let stopped = acts.iter().filter(|act| matches!(act, Act::Stop { .. })).count();
    assert!(stopped > 0, "{acts:?}");
    talk.ask_say("Delete x. Shall I run it?", t, &mut acts);
    assert_eq!(said(&acts), ["Delete x. Shall I run it?"]);
    // the reply is not lost: it is said after the question
    let mut after = Vec::new();
    talk.close_question(t, &mut after);
    assert!(!said(&after).is_empty(), "{after:?}");
}
