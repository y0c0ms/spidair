//! Proof tests for the voice agent path (design voice-mode.md sections 4.3, 6.2, 7, 8; spec VM-30 to VM-44).
//! Each test is named for the requirement or failure it proves; the trace table is in the change record.

use spidair_voice::ack::{self, AckLedger, PHRASES};
use spidair_voice::answer::{MISSING_MARKER_CHARS, MISSING_MARKER_WORDS, SpokenParser};
use spidair_voice::playback::{Accepted, Generation, Playback, SILENCE_LIMIT_MS};
use spidair_voice::speech::{self, Cutter};
use spidair_voice::tts::{self, NOT_SPOKEN, Speaker};
use spidair_voice::tts_check::{self, CHECK_SENTENCES};
use spidair_voice::turn::{Event, Turn};

/// Whether two speeds are the same to a thousandth.
fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// Feeds a text to a parser in `size`-byte steps (on char boundaries) and collects what it speaks.
fn stream(parser: &mut SpokenParser, text: &str, size: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + size).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        out.extend(parser.push(&text[start..end]));
        start = end;
    }
    out
}

// ---- VM-34: the speech text pass ----

#[test]
fn vm34_version_and_path_spoken() {
    assert_eq!(
        speech::pass("Upgrade to 0.2.10 in src/main.rs."),
        "Upgrade to zero point two point ten in the file main dot r s."
    );
}

#[test]
fn vm34_fenced_code_and_tables_and_links() {
    let fenced = speech::pass("Run this:\n```sh\nls -la /tmp\n```\nThen stop.");
    assert!(fenced.contains("see the code on screen"), "{fenced}");
    assert!(!fenced.contains("ls"), "{fenced}");
    let table = speech::pass("| a | b |\n|---|---|\n| 1 | 2 |");
    assert_eq!(table, "a table, see the screen.");
    let link = speech::pass("See [the docs](https://example.com/docs) for more.");
    assert!(link.contains("a link"), "{link}");
    assert!(!link.contains("http") && !link.contains("example"), "{link}");
}

#[test]
fn vm34_times_numbers_and_marks() {
    assert_eq!(
        speech::pass("Open 02:00-09:30 daily."),
        "Open two to nine thirty daily."
    );
    assert_eq!(
        speech::pass("We ran 42 tests and 35% passed."),
        "We ran forty two tests and thirty five percent passed."
    );
    assert_eq!(speech::pass("**Bold** and _it_ and `x`."), "Bold and it and x.");
    let call = speech::pass("Call `fetch_user()` now.");
    assert!(call.contains("fetch") && !call.contains('('), "{call}");
    assert!(speech::pass("Id 1234567890123456 ok.").contains("a long number, see the screen"));
}

#[test]
fn vm34_long_letter_run_next_to_a_dot_is_not_read_out() {
    // The gate (docs/VOICE.md) refuses a run of 24 or more letters and digits: the dotted name is capped too.
    let out = speech::pass("abcdefghijklmnopqrstuvwxyz.ext");
    assert!(
        out.split(|c: char| !c.is_ascii_alphanumeric()).all(|t| t.len() < 24),
        "{out}"
    );
    assert!(out.ends_with("ext"), "the extension is still spoken: {out}");
}

#[test]
fn vm34_number_words() {
    assert_eq!(speech::number_words(0), "zero");
    assert_eq!(speech::number_words(13), "thirteen");
    assert_eq!(speech::number_words(120), "one hundred twenty");
    assert_eq!(speech::number_words(1_000_005), "one million five");
}

// ---- Faster first audio: the first chunk of an answer ends at a clause mark after 20 characters ----

#[test]
fn first_chunk_ends_at_the_first_clause_mark_after_20_characters() {
    assert_eq!(
        speech::first_chunks("Checking the failing pods in the staging namespace, then the logs."),
        ["Checking the failing pods in the staging namespace,", "then the logs."],
        "the first comma after 20 characters ends the first chunk; the rest stays one chunk"
    );
    assert_eq!(
        speech::first_chunks("Sure, I can look at the pods in the staging namespace now."),
        ["Sure, I can look at the pods in the staging namespace now."],
        "a comma within the first 20 characters does not split"
    );
}

#[test]
fn first_chunk_keeps_numbers_and_times_whole_and_splits_at_semicolons_and_colons() {
    assert_eq!(
        speech::first_chunks("The total in the report for last year was 1,200 units."),
        ["The total in the report for last year was 1,200 units."],
        "a comma with no space after it is not a mark (numbers are read as words anyway)"
    );
    assert_eq!(
        speech::first_chunks("Three checks ran on the cluster today; two of them failed on staging."),
        [
            "Three checks ran on the cluster today;",
            "two of them failed on staging."
        ],
        "a semicolon after 20 characters ends the first chunk"
    );
    assert_eq!(
        speech::first_chunks("Meeting notes for the release review: nothing is blocked."),
        ["Meeting notes for the release review:", "nothing is blocked."],
        "a colon followed by a space ends the first chunk"
    );
    assert_eq!(
        speech::first_chunks("Meeting notes for the release review,"),
        ["Meeting notes for the release review,"],
        "a mark with no words after it does not split the sentence"
    );
}

// ---- VM-35 and F11: the cut ----

#[test]
fn vm35_cut_on_sentence_boundary() {
    let sentences: Vec<String> = [
        "One is here.",
        "Two is here.",
        "Three is here.",
        "Four is here.",
        "Five is here.",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(speech::cut(&sentences), &sentences[..3]);
}

#[test]
fn f11_long_answer_cut_at_three_sentences_and_400_chars() {
    let long = "a".repeat(150);
    let sentences = vec![format!("{long}."), format!("{long}."), format!("{long}.")];
    let kept = speech::cut(&sentences);
    assert_eq!(kept.len(), 2, "the third sentence would pass 400 characters");
    let total: usize = kept.iter().map(|s| s.chars().count()).sum::<usize>() + 1;
    assert!(total <= 400, "{total}");
    let mut cutter = Cutter::new();
    assert!(cutter.accept("Short one."));
    assert!(cutter.accept("Short two."));
    assert!(cutter.accept("Short three."));
    assert!(!cutter.accept("Short four."));
}

// ---- VM-32: the spoken block ----

#[test]
fn vm32_spoken_block_read_full_answer_shown() {
    let mut parser = SpokenParser::new();
    let text = "SPOKEN: The tests pass. --- Full: the long text follows here.";
    let spoken = stream(&mut parser, text, 1000);
    assert_eq!(spoken, vec!["The tests pass.".to_owned()]);
    assert_eq!(parser.finish(), Vec::<String>::new());
    assert_eq!(parser.full_answer(), text, "the whole answer stays on screen");
}

#[test]
fn vm32_block_streams_sentence_by_sentence() {
    let mut parser = SpokenParser::new();
    assert_eq!(parser.push("SPOKEN: The tests pa"), Vec::<String>::new());
    assert_eq!(parser.push("ss. Second one"), vec!["The tests pass.".to_owned()]);
    assert_eq!(
        parser.push(" here.\n---\nFull text."),
        vec!["Second one here.".to_owned()]
    );
    assert_eq!(parser.finish(), Vec::<String>::new());
}

#[test]
fn vm32_block_ends_at_blank_line_without_rule() {
    let mut parser = SpokenParser::new();
    let spoken = stream(&mut parser, "SPOKEN: Only this one.\n\nFull answer after.", 7);
    assert_eq!(spoken, vec!["Only this one.".to_owned()]);
}

/// One push and the finish: the reference for the streamed runs.
fn one_push(text: &str) -> Vec<String> {
    let mut parser = SpokenParser::new();
    let mut out = parser.push(text);
    out.extend(parser.finish());
    out
}

#[test]
fn vm32_a_period_inside_a_number_does_not_end_a_sentence() {
    // The next delta may be "10": the answer is 0.2.10, a version, not 0.2.
    let mut parser = SpokenParser::new();
    assert!(
        parser.push("SPOKEN: Upgrade to 0.2.").is_empty(),
        "a period at the end of a delta is not a sentence end"
    );
    assert_eq!(
        parser.push("10 is out.\n---\nFull text."),
        vec!["Upgrade to zero point two point ten is out.".to_owned()]
    );
}

#[test]
fn vm32_every_split_point_gives_the_same_sentences() {
    let samples = [
        "SPOKEN: Upgrade to 0.2.10 now. Then 10 is out.\n---\nFull text.",
        "SPOKEN: Upgrade to 0.2. 10 is out.\n---\nFull.",
        "SPOKEN: Upgrade to 0.2.",
        "SPOKEN: See [the docs. here](https://example.com/a). Next one!\n\nFull.",
        "SPOKEN: Call `f(x). y` then stop?\n---\n",
        "Plain answer without a marker. Second one. Third one here. Fourth.",
    ];
    for text in samples {
        let whole = one_push(text);
        for (at, _) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
            let mut parser = SpokenParser::new();
            let mut got = parser.push(&text[..at]);
            got.extend(parser.push(&text[at..]));
            got.extend(parser.finish());
            assert_eq!(got, whole, "split at {at} of {text:?}");
        }
    }
}

#[test]
fn vm33_marker_after_the_limit_is_a_missing_marker() {
    // The marker comes after 40 words: a stream sees no marker in time, so one push must not find it either.
    let text = format!("{}SPOKEN: Late block. --- Full.", "word ".repeat(45));
    let whole = one_push(&text);
    assert!(whole.first().is_some_and(|s| s.starts_with("word")), "{whole:?}");
    for at in text.char_indices().map(|(at, _)| at) {
        let mut parser = SpokenParser::new();
        let mut got = parser.push(&text[..at]);
        got.extend(parser.push(&text[at..]));
        got.extend(parser.finish());
        assert_eq!(got, whole, "split at {at}");
    }
}

// ---- F10 and VM-33: the missing marker ----

#[test]
fn f10_missing_marker_speaks_first_two_sentences() {
    let words = [
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
        "twenty one",
        "twenty two",
        "twenty three",
        "twenty four",
        "twenty five",
        "twenty six",
        "twenty seven",
        "twenty eight",
        "twenty nine",
        "thirty",
    ];
    let answer: String = words
        .iter()
        .map(|w| format!("Sentence {w} is plain. "))
        .collect::<Vec<_>>()
        .concat();
    let mut parser = SpokenParser::new();
    let spoken = stream(&mut parser, &answer, 9);
    assert_eq!(
        spoken,
        vec!["Sentence one is plain.".to_owned(), "Sentence two is plain.".to_owned()]
    );
    assert!(parser.finish().is_empty(), "the rest is not spoken");
}

#[test]
fn vm33_missing_marker_after_40_words_or_400_chars() {
    assert_eq!(MISSING_MARKER_WORDS, 40);
    assert_eq!(MISSING_MARKER_CHARS, 400);
    let mut parser = SpokenParser::new();
    // Nine sentences of four words, then three more words: 39 words without a marker.
    let nine = "Alpha beta gamma delta. ".repeat(9);
    assert_eq!(parser.push(&nine), Vec::<String>::new());
    assert!(parser.push("Alpha beta gamma").is_empty(), "39 words: still waiting");
    let spoken = parser.push(" delta.");
    assert_eq!(
        spoken,
        vec![
            "Alpha beta gamma delta.".to_owned(),
            "Alpha beta gamma delta.".to_owned()
        ]
    );
}

#[test]
fn vm33_short_answer_without_marker_is_spoken_at_end() {
    let mut parser = SpokenParser::new();
    assert_eq!(parser.push("Hello there."), Vec::<String>::new());
    assert_eq!(parser.finish(), vec!["Hello there.".to_owned()]);
}

// ---- VM-30 and VM-31: the acknowledgement ----

#[test]
fn vm30_ack_chosen_by_code_from_fixed_set() {
    for seq in 0..50 {
        assert!(PHRASES.contains(&ack::choose(seq)));
    }
    assert_ne!(
        ack::choose(0),
        ack::choose(1),
        "consecutive utterances get different phrases"
    );
}

#[test]
fn vm30_one_ack_per_utterance() {
    let mut ledger = AckLedger::default();
    assert!(ledger.take(7));
    assert!(!ledger.take(7));
    assert!(ledger.take(8));
}

#[test]
fn vm31_ack_not_sent_and_not_stored() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.apply(Event::UtteranceEnd {
        id: 1,
        text: "open the file".into(),
    });
    turn.apply(Event::AckDone { id: 1 });
    assert_eq!(
        turn.acks_to_session(),
        1,
        "the acknowledgement reaches the session path, so the check below is not empty"
    );
    assert_eq!(turn.ack_entries(), 0, "an acknowledgement is never an assistant entry");
    assert_eq!(turn.assistant_entries(), 0);
    turn.apply(Event::AgentAnswer { text: "Done.".into() });
    assert_eq!(turn.assistant_entries(), 1, "only the answer is stored");
    assert!(turn.check().is_ok());
}

// ---- VM-37, VM-38, F22: voice, speed ----

#[test]
fn vm38_default_voice_am_michael() {
    assert_eq!(tts::voice_for(None), "am_michael");
    assert_eq!(tts::voice_for(Some("  ")), "am_michael");
    assert_eq!(tts::voice_for(Some("af_bella")), "af_bella");
    let body = tts::request_body("Hi.", "am_michael", 1.0);
    assert_eq!(body["voice"], "am_michael");
    assert_eq!(body["input"], "Hi.");
    assert_eq!(
        body.as_object().map(serde_json::Map::len),
        Some(3),
        "input, voice and speed only"
    );
}

#[test]
fn vm37_faster_applies_to_next_sentence() {
    assert_eq!(tts::stepped(1.0, true), 1.25);
    assert_eq!(tts::stepped(1.0, false), 0.75);
    let mut speaker = Speaker::new();
    let before = speaker.request("First.", "am_michael");
    speaker.set_speed(tts::stepped(speaker.speed(), true));
    let after = speaker.request("Second.", "am_michael");
    assert_eq!(before["speed"], 1.0, "a sentence already requested keeps its speed");
    assert_eq!(after["speed"], 1.25, "the next sentence is requested at 1.25");
}

#[test]
fn f22_speed_outside_bounds_is_clamped() {
    assert!(close(tts::clamp_speed(3.0), tts::SPEED_MAX));
    assert!(close(tts::clamp_speed(0.1), tts::SPEED_MIN));
    assert_eq!(tts::clamp_speed(f32::NAN), 1.0);
    assert_eq!(tts::stepped(2.0, true), 2.0);
}

// ---- VM-43 and F3: the sentence duration and synthesis ----

#[test]
fn vm43_bad_duration_not_played() {
    let sixty = "a".repeat(60);
    // 0.01 s of audio for 60 characters: far below 0.04 s per character.
    let samples = 240;
    assert!(!tts::duration_ok(60, samples, tts::SAMPLE_RATE));
    assert_eq!(tts::check_audio(&sixty, Ok(samples)), Err(NOT_SPOKEN));
    // Far more than 0.12 s per character plus the fixed padding is too long (a runaway, not the service's padding of a
    // short sentence: 0.8 s for four characters plays since 2026-12-21, "Done." was refused).
    assert_eq!(tts::check_audio("abcd", Ok(5 * 24_000)), Err(NOT_SPOKEN));
    assert!(tts::check_audio("abcd", Ok(4 * 24_000 / 5)).is_ok());
    // 0.07 s per character plays.
    assert!(tts::check_audio("abcd", Ok(4 * 24_000 * 7 / 100)).is_ok());
}

#[test]
fn f3_garbled_or_failed_sentence_not_played() {
    assert_eq!(tts::check_audio("A sentence.", Err("HTTP 500")), Err(NOT_SPOKEN));
    assert_eq!(
        tts::check_audio("", Ok(1000)),
        Err(NOT_SPOKEN),
        "nothing to say is not played"
    );
}

// ---- VM-36: the voice check ----

#[test]
fn vm36_check_sentences_are_ten_plain_sentences() {
    assert_eq!(CHECK_SENTENCES.len(), 10);
    assert!(CHECK_SENTENCES.iter().all(|s| s.ends_with('.') && s.is_ascii()));
}

#[test]
fn vm36_word_error_rate_and_insertions() {
    assert_eq!(tts_check::word_errors("The cat sat.", "the cat sat"), (0, 0, 3));
    assert_eq!(tts_check::word_errors("the cat sat", "the cat"), (1, 0, 3));
    assert_eq!(tts_check::word_errors("the cat", "the big cat"), (1, 1, 2));
}

fn ten_pairs(wrong_per_sentence: &[usize]) -> Vec<(String, String)> {
    (0..10)
        .map(|i| {
            let reference: Vec<String> = (0..10).map(|w| format!("w{w}")).collect();
            let mut hypothesis = reference.clone();
            for slot in hypothesis.iter_mut().take(wrong_per_sentence[i]) {
                *slot = "x".into();
            }
            (reference.join(" "), hypothesis.join(" "))
        })
        .collect()
}

#[test]
fn vm36_garbled_voice_keeps_speech_off() {
    // 22 wrong words of 100: 22 percent, above the 15 percent limit.
    let garbled = ten_pairs(&[3, 3, 2, 2, 2, 2, 2, 2, 2, 2]);
    let outcome = tts_check::judge(&garbled);
    assert!((outcome.wer - 0.22).abs() < 1e-9, "{outcome:?}");
    assert!(!outcome.passed, "speech stays off");
    // 10 wrong words: 10 percent passes.
    assert!(tts_check::judge(&ten_pairs(&[1; 10])).passed);
}

#[test]
fn vm36_an_inserted_word_fails_the_check() {
    let mut pairs = ten_pairs(&[0; 10]);
    pairs[4].1.push_str(" extra");
    let outcome = tts_check::judge(&pairs);
    assert_eq!(outcome.inserted, 1);
    assert!(!outcome.passed, "no inserted words");
}

#[test]
fn vm36_check_runs_synthesis_and_transcription_at_speed_and_voice() {
    let seen = std::sync::Mutex::new(Vec::new());
    let outcome = tts_check::run(
        1.25,
        "am_michael",
        |text, speed, voice| {
            seen.lock().unwrap().push((speed, voice.to_owned()));
            Ok(text.as_bytes().to_vec())
        },
        |bytes| Ok(String::from_utf8_lossy(bytes).into_owned()),
    );
    assert!(outcome.passed);
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.len(), 10);
    assert!(seen.iter().all(|(s, v)| (*s - 1.25).abs() < 1e-6 && v == "am_michael"));
    let refused = tts_check::run(
        1.0,
        "am_michael",
        |_, _, _| Err("refused".into()),
        |_| Ok(String::new()),
    );
    assert!(!refused.passed, "a failed synthesis fails the check");
}

// ---- VM-39, VM-40, VM-44, F7, F15: playback by generation ----

#[test]
fn vm39_stop_mid_answer_drops_rest() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    for s in ["one.", "two.", "three.", "four."] {
        assert_eq!(play.enqueue(generation, s), Accepted::Queued);
    }
    assert_eq!(play.next_sentence().map(|(_, s)| s), Some("one.".to_owned()));
    assert_eq!(play.next_sentence().map(|(_, s)| s), Some("two.".to_owned()));
    assert_eq!(play.stop(), 2, "sentences three and four are dropped");
    assert!(play.next_sentence().is_none());
    assert_eq!(play.enqueue(generation, "three."), Accepted::Discarded);
    assert!(
        play.next_sentence().is_none(),
        "sentences three and four are never played"
    );
}

#[test]
fn vm40_late_audio_discarded() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    play.stop();
    assert_eq!(play.enqueue(generation, "late sentence."), Accepted::Discarded);
    assert!(play.next_sentence().is_none());
    let fresh = play.begin_answer();
    assert_eq!(play.enqueue(fresh, "new answer."), Accepted::Queued);
    assert_eq!(Generation(fresh.0), play.current());
}

#[test]
fn f15_late_audio_after_stop_is_discarded() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    assert_eq!(play.enqueue(generation, "first."), Accepted::Queued);
    assert_eq!(play.stop(), 1);
    assert_eq!(
        play.enqueue(generation, "slow result."),
        Accepted::Discarded,
        "the TTS returned after the stop"
    );
    assert_eq!(play.queued(), 0);
}

#[test]
fn vm44_nothing_queued_after_user_leaves() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    play.enqueue(generation, "current.");
    play.enqueue(generation, "later.");
    // 29 s of silence: the queue stays.
    assert_eq!(play.tick(29_000, 0, 0), 0);
    // 30 s after the last sentence started and no voice: the queue is dropped; the current sentence is not in it.
    assert_eq!(play.tick(SILENCE_LIMIT_MS + 1, 0, 0), 2);
    assert!(play.next_sentence().is_none());
}

#[test]
fn vm44_late_audio_after_the_silence_drop_is_discarded() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    play.enqueue(generation, "current.");
    assert_eq!(play.tick(SILENCE_LIMIT_MS + 1, 0, 0), 1);
    assert_eq!(
        play.enqueue(generation, "slow synthesis."),
        Accepted::Discarded,
        "the silence dropped the generation: audio that returns later is not played"
    );
    assert_eq!(play.queued(), 0);
}

#[test]
fn f7_user_voice_keeps_the_queue() {
    let mut play = Playback::new();
    let generation = play.begin_answer();
    play.enqueue(generation, "still here.");
    // The user spoke 20 s ago: silence is 20 s, not 31 s.
    assert_eq!(play.tick(31_000, 0, 11_000), 0);
    assert!(play.next_sentence().is_some());
}

// ---- VM-06, VM-101, VM-102, F17: the contract notice ----
// (the notice module is in ext-voice; its proof tests are in ext/voice/tests/notice.rs)

// ---- VM-190, VM-195: voice off leaves the idle state ----

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "one story of the cache lifetime, read top to bottom"
)]
fn vm195_caches_freed_on_off() {
    let mut turn = Turn::new();
    turn.apply(Event::VoiceOn);
    turn.apply(Event::UtteranceEnd {
        id: 1,
        text: "first".into(),
    });
    turn.apply(Event::AckDone { id: 1 });
    turn.apply(Event::TtsReady {
        generation: 0,
        sentence: "One.".into(),
    });
    turn.apply(Event::TtsReady {
        generation: 0,
        sentence: "Two.".into(),
    });
    assert_eq!(turn.tts_cache_len(), 2, "one sentence playing and one queued are held");
    assert_eq!(turn.ack_cache_len(), 0, "a played acknowledgement is not held");
    turn.apply(Event::AudioDone);
    assert_eq!(
        turn.tts_cache_len(),
        1,
        "the played sentence is released; the queued one is held"
    );
    turn.apply(Event::AudioDone);
    assert_eq!(turn.tts_cache_len(), 0, "nothing is held once the audio has played");
    turn.apply(Event::UtteranceEnd {
        id: 2,
        text: "second".into(),
    });
    assert_eq!(turn.ack_cache_len(), 1, "the acknowledgement is held while it plays");
    turn.apply(Event::AckDone { id: 2 });
    assert_eq!(turn.transcript_len(), 1, "the steer waits for the tool boundary");
    turn.apply(Event::ToolStart);
    turn.apply(Event::ToolEnd);
    assert_eq!(
        turn.delivered().len(),
        1,
        "the steer was delivered at the tool boundary"
    );
    turn.apply(Event::TtsReady {
        generation: 0,
        sentence: "Three.".into(),
    });
    turn.apply(Event::UtteranceEnd {
        id: 3,
        text: "third".into(),
    });
    assert_eq!(turn.tts_cache_len(), 1, "a sentence is playing");
    assert_eq!(turn.ack_cache_len(), 1, "an acknowledgement is queued behind it");
    assert!(turn.transcript_len() > 0, "the steer waits for the tool boundary");
    turn.apply(Event::VoiceOff);
    assert_eq!(turn.tts_cache_len(), 0, "the TTS audio cache is freed");
    assert_eq!(turn.ack_cache_len(), 0, "the acknowledgement PCM cache is freed");
    assert_eq!(turn.transcript_len(), 0, "the transcript buffers are freed");
    assert_eq!(turn.timer_count(), 0, "the turn timer is cancelled");
    assert!(turn.check().is_ok());
}

#[test]
fn vm190_no_turn_timer_when_off() {
    let mut turn = Turn::new();
    turn.apply(Event::UtteranceEnd {
        id: 1,
        text: "ignored".into(),
    });
    assert_eq!(turn.timer_count(), 0, "voice off: an utterance arms no turn timer");
    turn.apply(Event::VoiceOn);
    turn.apply(Event::UtteranceEnd {
        id: 2,
        text: "hello".into(),
    });
    assert_eq!(turn.timer_count(), 1, "voice on: the utterance arms one turn timer");
    turn.apply(Event::UtteranceEnd {
        id: 3,
        text: "again".into(),
    });
    assert_eq!(
        turn.timer_count(),
        1,
        "the next utterance cancels the timer of the one before"
    );
    turn.apply(Event::VoiceOff);
    assert_eq!(turn.timer_count(), 0, "voice off: no turn timer handle remains");
}
