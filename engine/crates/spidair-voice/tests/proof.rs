//! Proof tests for the voice agent path (design voice-mode.md sections 4.3, 6.2, 7, 8; spec VM-30 to VM-44).
//! Each test is named for the requirement or failure it proves; the trace table is in the change record.

use spidair_voice::ack::{self, AckLedger, PHRASES};
use spidair_voice::answer::ReplyParser;
use spidair_voice::playback::{Accepted, Generation, Playback, SILENCE_LIMIT_MS};
use spidair_voice::speech;
use spidair_voice::tts::{self, NOT_SPOKEN, Speaker};
use spidair_voice::tts_check::{self, CHECK_SENTENCES};
use spidair_voice::turn::{Event, Turn};

/// Whether two speeds are the same to a thousandth.
fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

/// Feeds a text to a parser in `size`-byte steps (on char boundaries) and collects what it speaks.
fn stream(parser: &mut ReplyParser, text: &str, size: usize) -> Vec<String> {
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

// ---- Faster first audio: the first chunk of an answer ends at a clause mark after 12 characters ----

#[test]
fn first_chunk_ends_at_the_first_clause_mark_after_12_characters() {
    assert_eq!(
        speech::first_chunks("Checking the failing pods in the staging namespace, then the logs."),
        ["Checking the failing pods in the staging namespace,", "then the logs."],
        "the first comma after 12 characters ends the first chunk; the rest stays one chunk"
    );
    assert_eq!(
        speech::first_chunks("Sure, I can look at the pods in the staging namespace now."),
        ["Sure, I can look at the pods in the staging namespace now."],
        "a comma within the first 12 characters does not split"
    );
    assert_eq!(
        speech::first_chunks("Two jobs ran, one for the tests and one for the song list."),
        ["Two jobs ran,", "one for the tests and one for the song list."],
        "as short as Agent Hub's first piece"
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
        "a semicolon after 12 characters ends the first chunk"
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

// ---- VM-35 and F11: no cut (operator, 2026-12-28); a long sentence goes to the speech service in pieces ----

#[test]
fn a_long_sentence_is_split_after_a_comma_or_between_two_words() {
    let words = "seven words of a clause stand here ".repeat(9);
    let of = |comma: usize| {
        let mut text = words.clone();
        text.replace_range(comma..=comma, ", ");
        text
    };
    let at = |text: &str| -> Vec<usize> { speech::pieces(text).iter().map(String::len).collect() };
    assert_eq!(at(&of(244)), [245, 69], "after the last comma");
    assert_eq!(at(&of(104)), [105, 209]);
    assert_eq!(at(&of(69)), [297, 17], "a comma so early makes too short a piece");
    let most = "a".repeat(speech::PIECE_MAX_CHARS);
    assert_eq!(
        speech::pieces(&most),
        std::slice::from_ref(&most),
        "one of the longest pieces stays whole"
    );
    assert_eq!(at(&format!("{most}b")), [300, 1], "no space to split at");
    assert_eq!(speech::pieces(" "), Vec::<String>::new());
}

// ---- The engine turns the reply into speech: no marker, no format (operator, 2026-12-22) ----

/// One push and the finish: the reference for the streamed runs.
fn one_push(text: &str) -> Vec<String> {
    let mut parser = ReplyParser::new();
    let mut out = parser.push(text);
    out.extend(parser.finish());
    out
}

#[test]
fn the_whole_reply_is_spoken_without_a_marker() {
    let text = "The tests pass.\n\nThe build is green too.";
    let mut parser = ReplyParser::new();
    let mut spoken = stream(&mut parser, text, 1000);
    spoken.extend(parser.finish());
    assert_eq!(
        spoken,
        vec!["The tests pass.".to_owned(), "The build is green too.".to_owned()]
    );
    assert_eq!(parser.finish(), Vec::<String>::new(), "it is said once");
}

#[test]
fn a_reply_is_spoken_as_plain_words_code_tables_and_links_named() {
    let spoken = one_push(
        "## Result\n\n- tests pass\n- build is green\n\n```\ncargo test\n```\nSee [the log](https://x.example/log).",
    );
    assert_eq!(
        spoken,
        vec![
            "Result.".to_owned(),
            "tests pass.".to_owned(),
            "build is green.".to_owned(),
            "see the code on screen.".to_owned(),
            "See a link".to_owned(),
        ]
    );
}

#[test]
fn an_old_spoken_label_is_not_read_out() {
    assert_eq!(one_push("SPOKEN: All good."), vec!["All good.".to_owned()]);
    let mut parser = ReplyParser::new();
    let none = Vec::<String>::new();
    assert_eq!(parser.push("SPOK"), none, "may still become the label");
    assert_eq!(parser.push("EN: All good. "), none);
    assert_eq!(parser.finish(), vec!["All good.".to_owned()]);
}

#[test]
fn a_sentence_is_spoken_as_soon_as_the_next_one_starts() {
    let mut parser = ReplyParser::new();
    assert_eq!(parser.push("The tests pa"), Vec::<String>::new());
    assert_eq!(parser.push("ss. Second one"), vec!["The tests pass.".to_owned()]);
    assert_eq!(parser.push(" here."), Vec::<String>::new());
    assert_eq!(parser.finish(), vec!["Second one here.".to_owned()]);
}

#[test]
fn the_first_clause_is_spoken_before_its_sentence_ends() {
    let mut parser = ReplyParser::new();
    assert_eq!(
        parser.push("I checked the build logs, three "),
        vec!["I checked the build logs,".to_owned()],
        "the first words go to speech while the sentence is still written"
    );
    assert_eq!(parser.push("tests failed."), Vec::<String>::new());
    assert_eq!(parser.finish(), vec!["three tests failed.".to_owned()]);
}

/// Operator, 2026-12-28: six sentences and 600 characters were spoken, and the questions at the end were not heard.
#[test]
fn a_long_reply_is_spoken_to_its_last_sentence() {
    let sentences: Vec<String> = (1..=200)
        .map(|n| format!("Point {} is plain.", speech::number_words(n)))
        .collect();
    assert_eq!(one_push(&sentences.join(" ")), sentences);
    assert_eq!(one_push(&sentences.join("\n\n")), sentences);
}

/// Each delta was read with everything before it: a reply of 300 KB took minutes of a core.
#[test]
fn a_very_long_reply_is_not_read_again_for_each_part_of_it() {
    let code = "    let value = compute(first, second);\n".repeat(4000);
    let items = "- one more point of the list\n".repeat(4000);
    let prose = "This is one more sentence of the text. ".repeat(4000);
    let text = format!("Here it is:\n```rust\n{code}```\nThe points:\n{items}\n{prose}That is all.");
    let from = std::time::Instant::now();
    let mut parser = ReplyParser::new();
    let mut spoken = stream(&mut parser, &text, 8);
    spoken.extend(parser.finish());
    assert!(from.elapsed().as_secs() < 30, "{:?}", from.elapsed());
    assert_eq!(spoken.len(), 8003);
    assert_eq!(spoken[0], "Here it is see the code on screen.");
    assert_eq!(spoken[1..3], ["The points", "one more point of the list."]);
    assert_eq!(spoken[8002], "That is all.");
}

/// Text is settled sentence by sentence, but not inside what reads as one thing.
#[test]
fn a_full_stop_in_a_table_a_link_or_a_number_does_not_split_it() {
    assert_eq!(
        one_push("Look:\n| a. b | c |\n| d. e | f |\nThen [the docs. here](x) and `a. b` come. See 0.2. 10 is it! Yes"),
        [
            "Look a table,",
            "see the screen.",
            "Then a link and a.",
            "b come.",
            "See zero point two.",
            "ten is it!",
            "Yes"
        ]
    );
}

/// What stands in the brackets of a call is not read, however deep it goes; other brackets are read.
#[test]
fn the_arguments_of_a_call_are_not_read() {
    for (written, spoken) in [
        ("Now run(a, (b) c) and wait.", "Now run and wait."),
        ("Now run(a. b) and wait. Go on.", "Now run and wait. Go on."),
        ("Now run(\"a. b\") and wait. Go on.", "Now run and wait. Go on."),
        ("Now run_(a. b) and wait. Go on.", "Now run and wait. Go on."),
        ("It is run(a)ning now.", "It is running now."),
        ("Now (as we said) it runs.", "Now as we said it runs."),
        ("Now run(a and wait.", "Now run a and wait."),
        ("Use a | b | run(c. D) now. Go on.", "Use a b run now. Go on."),
    ] {
        assert_eq!(speech::pass(written), spoken);
        assert_eq!(one_push(written).join(" "), spoken, "sentence by sentence");
    }
}

/// What is final is spoken at once: an open bracket holds back only what it can still change.
#[test]
fn a_sentence_is_not_held_back_by_what_cannot_change_it() {
    let first = |text: &str| ReplyParser::new().push(text).join(" ");
    assert_eq!(first("It is so (see a. Then b"), "It is so see a.");
    assert_eq!(first("See run(a. Then b"), "", "the call may still end");
    assert_eq!(
        first("| run(a | c |\nIt is done. Then more"),
        "a table, see the screen. It is done."
    );
    assert_eq!(first("Open main.rs now. Then stop"), "Open main dot r s now.");
    assert_eq!(
        first("1. One. Two of it\nAnd three. Then four"),
        "One. Two of it. And three."
    );
}

#[test]
fn text_right_after_a_block_of_code_is_spoken() {
    let spoken = one_push("Run this.\n```\nlet x = 1;\nlet y = 2;\n```\nIt is done.\nAll of it is.\n");
    assert_eq!(
        spoken.join(" "),
        "Run this. see the code on screen. It is done. All of it is."
    );
}

/// A model that never ends its sentence is heard while it writes, and a long table is still named once.
#[test]
fn a_sentence_without_an_end_is_spoken_while_it_is_written() {
    let words = "and so it goes on ".repeat(400);
    let mut parser = ReplyParser::new();
    let spoken = stream(&mut parser, &words, 7);
    assert!(spoken.concat().len() > 5000, "{}", spoken.concat().len());
    let table = "| a. b | c |\n".repeat(400);
    for text in [
        words,
        format!("Look:\n{table}Then\n{table}The end of it is near. Is it?"),
    ] {
        let mut parser = ReplyParser::new();
        let mut streamed = stream(&mut parser, &text, 7);
        streamed.extend(parser.finish());
        assert_eq!(streamed, one_push(&text));
        assert!(!streamed.concat().contains("b c"), "{streamed:?}");
    }
    // No word is lost or cut in two, whatever lines it is written in.
    let lines = "and so it goes on and on\n".repeat(400);
    let words: Vec<&str> = lines.split_whitespace().collect();
    assert_eq!(one_push(&lines).join(" "), words.join(" "));
}

/// A paragraph that ends just before code is spoken at once, before the line that opens it ends.
#[test]
fn a_paragraph_before_code_is_spoken_while_the_code_line_is_still_written() {
    let mut parser = ReplyParser::new();
    assert_eq!(parser.push("Look\n\n```"), vec!["Look".to_owned()]);
    assert_eq!(parser.finish(), vec!["see the code on screen.".to_owned()]);
}

/// The cut for a sentence that never ends is at its place in the text, after the lines before it.
#[test]
fn a_long_sentence_behind_other_lines_is_cut_at_its_own_place() {
    let words: String = (0..600)
        .map(|n| ["alpha ", "be ", "c ", "delta ", "echo ", "f "][n % 6])
        .collect();
    let normal = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    for text in [
        format!("A short first line.\n{words}\nThe end."),
        format!("Title\n{words}\nThe end."),
        format!("{}\n{}\nIt is done.", "one two three four ", words),
    ] {
        let mut parser = ReplyParser::new();
        let mut streamed = stream(&mut parser, &text, 37);
        streamed.extend(parser.finish());
        assert_eq!(streamed, one_push(&text), "{text:.60}");
        assert_eq!(normal(&streamed.join(" ")), normal(&text), "no word is cut: {text:.60}");
    }
    // A long table behind a heading stays one table, named once.
    let table = format!("| a | b |\n{words}\nThe end. Is it?");
    let mut parser = ReplyParser::new();
    let mut streamed = stream(&mut parser, &table, 37);
    streamed.extend(parser.finish());
    assert_eq!(streamed.concat().matches("a table").count(), 1);
    assert_eq!(streamed, one_push(&table));
}

/// The cut of a sentence on a later line is at its own place in the text, not at the start of the first line.
#[test]
fn a_sentence_on_a_later_line_is_cut_where_it_ends() {
    let mut parser = ReplyParser::new();
    let mut got = parser.push("alpha beta gamma delta \nOkay. Next");
    got.extend(parser.finish());
    assert_eq!(got, ["alpha beta gamma delta Okay.".to_owned(), "Next".to_owned()]);
}

/// A call still open on the line before holds back the sentence that follows; the cut is at its own line.
#[test]
fn an_open_call_holds_back_a_sentence_on_a_later_line() {
    let mut parser = ReplyParser::new();
    assert_eq!(
        parser.push("call something big run(a\nOk. Next"),
        Vec::<String>::new(),
        "the call may still close"
    );
    let mut spoken = parser.push("). Done.");
    spoken.extend(parser.finish());
    assert_eq!(spoken, one_push("call something big run(a\nOk. Next). Done."));
}

/// An open bracket or a paragraph without a full stop does not reach into what follows.
#[test]
fn a_paragraph_ends_what_was_left_open_in_it() {
    let spoken =
        one_push("Call `run(a and wait\n\nThen look\n\n# Next\n1. first\n2. second\nand more\n~~~\nx\n~~~\nDone.");
    assert_eq!(
        spoken,
        [
            "Call run a and wait",
            "Then look",
            "Next.",
            "first.",
            "second.",
            "and more see the code on screen.",
            "Done."
        ]
    );
}

#[test]
fn a_period_inside_a_number_does_not_end_a_sentence() {
    // The next delta may be "10": the answer is 0.2.10, a version, not 0.2.
    let mut parser = ReplyParser::new();
    assert_eq!(
        parser.push("Upgrade to 0.2."),
        Vec::<String>::new(),
        "a period at the end of a delta is not a sentence end"
    );
    let mut got = parser.push("10 is out.");
    got.extend(parser.finish());
    assert_eq!(got, vec!["Upgrade to zero point two point ten is out.".to_owned()]);
}

#[test]
fn every_split_point_gives_the_same_speech() {
    let samples = [
        "Upgrade to 0.2.10 now. Then 10 is out.",
        "Upgrade to 0.2. 10 is out.",
        "Upgrade to 0.2.",
        "See [the docs. here](https://example.com/a). Next one!",
        "Call `f(x). y` then stop?",
        "SPOKEN: Plain answer, with a first clause long enough. Second one. Third one here. Fourth.",
        "I looked at the two failing jobs, and both are flaky. Run them again.",
        // A call that opens inside a word: the word before it is not final yet (found by the property test).
        "0.2!a.b(- )~/x\n\n`f(a)",
        // A link closed before an unfinished one: going back to a space must not leave half of the first.
        "---[docs:.one. two:[a. b](https://x.io)[a. b](https://x.io)`x. y` three:",
        // An item behind an empty line, and code behind the old label (found by the property test).
        "\n- one. two and three ",
        "SPOKEN:```\n\nlet x;",
        "Look\n- one. two and three\n",
        "Look at it.\n~~~ a. b\nlet x;\n~~~\nIt is done.",
    ];
    for text in samples {
        let whole = one_push(text);
        for (at, _) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
            let mut parser = ReplyParser::new();
            let mut got = parser.push(&text[..at]);
            got.extend(parser.push(&text[at..]));
            got.extend(parser.finish());
            assert_eq!(got, whole, "split at {at} of {text:?}");
        }
    }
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
