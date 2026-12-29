//! What voice mode says and when, driven by events and a test clock.

use std::time::{Duration, Instant};

use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::{VOICE_NOTE, is_spoken};
use spidair_voice::ack::{FAILED_PHRASE, HELD_UP_PHRASE, PROGRESS_PHRASES, SLOW_PHRASES, TOOL_PHRASES, WAITING_PHRASE};

use ext_voice::Control;

use super::{Act, HOLD, Manners, Talk, Voiced, voice_prompt};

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
