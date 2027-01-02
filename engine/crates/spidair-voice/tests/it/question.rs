//! One question put by voice: its text, its timing, its echo, its re-asks and its two-step guard (design 10.1, 10.3, 16b
//! F18 to F20; VM-70 to VM-72, VM-74, VM-78, VM-81, VM-82).

use spidair_voice::answer::{Ask, Pick, normalise, set_for};
use spidair_voice::question::{
    ANSWER_WINDOW_MS, ECHO_WINDOW_MS, Heard, LISTEN_DELAY_MS, Outcome, Question, RE_ASK_WINDOW_MS, Step, Turn,
    bust_text, confirm_line, echoes_question, names_line, reask_line, targets_of, thinking_text,
};

/// The text of a destructive question's read-out.
fn destructive_text(rule: &str, command: &str) -> String {
    spidair_voice::question::destructive_text(rule, command).text
}

/// The text of an approval's read-out.
fn approval_text(summary: &str) -> String {
    spidair_voice::question::approval_text(summary).text
}

/// The text of the secret rule's read-out.
fn secret_text() -> String {
    spidair_voice::question::secret_text().text
}

fn heard(text: &str, opened_ms: u64) -> Heard {
    Heard {
        text: text.to_owned(),
        opened_ms,
        low_confidence: false,
    }
}

/// The text of the destructive `rm` question of these tests, as the bridge reads it.
const DELETE_TEXT: &str = "Delete build-cache. This is a destructive command. Shall I run it?";

/// The line read after the first accept of the `rm` question of these tests.
const CONFIRM: &str = "This will happen: delete build-cache. Say it once more and it runs.";

/// A destructive `rm` question, read and listening from `end`.
fn delete_question(end: u64) -> Question {
    let question = Question::new(DELETE_TEXT, "delete build-cache", Ask::Destructive);
    question.audio_ended(end);
    question
}

fn is_allow(step: &Step) -> bool {
    matches!(
        step,
        Step::Decided {
            outcome: Outcome::Allow(_),
            ..
        }
    )
}

#[test]
fn vm70_question_text_by_code() {
    // up to three targets are named, then "and N more"
    let five: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(names_line(&five), "a, b, c and two more");
    assert_eq!(names_line(&five[..3]), "a, b and c");
    assert_eq!(names_line(&five[..1]), "a");
    assert_eq!(names_line(&[]), "");
    let text = destructive_text("rm.recursive-force-cwd-self", "rm -rf a b c d e");
    assert!(text.starts_with("Delete a, b, c and two more."), "{text}");
    assert!(
        text.ends_with("This is a destructive command. Shall I run it?"),
        "{text}"
    );
    // the targets come from the parsed command, the words of the question come from code
    assert_eq!(targets_of("rm -rf --no-preserve-root build-cache"), ["build-cache"]);
    // the model writes none of it: the text is a function of the rule and the command only
    assert_eq!(
        destructive_text("rm.recursive-force-cwd-self", "rm -rf a b c d e"),
        text
    );
    assert_eq!(
        approval_text("edit config.json"),
        "edit config.json. Is that all right?"
    );
    assert_eq!(
        secret_text(),
        "This command reads a file that can hold secrets. Shall I run it?"
    );
}

/// The read-outs of approval, destructive and secret questions, and the confirm line, hold no allow or deny phrase of any
/// set: a quick answer said after them would be taken for their echo (VM-82).
#[test]
fn no_built_read_out_names_an_allow_or_deny_phrase() {
    let mut texts = vec![
        destructive_text("rm.recursive-force-cwd-self", "rm -rf build-cache"),
        destructive_text("git.push-force", "git push --force origin main"),
        destructive_text("kill.all-processes", "kill -1"),
        destructive_text("mv.overwrite", "mv a.txt b.txt"),
        destructive_text("shell.unparsed", "echo x"),
        destructive_text("rm.recursive-force-cwd-self", "rm -rf a b c d e"),
        secret_text(),
        confirm_line("Delete build-cache"),
        confirm_line("Run a command on a.txt and b.txt"),
        approval_text("edit `src/a.rs`"),
        approval_text("bash `./build.sh`"),
    ];
    texts.push(approval_text("edit `src/a.rs`"));
    let phrases: Vec<&str> = [Ask::Approval { session: true }, Ask::Destructive, Ask::SecretThirdTry]
        .into_iter()
        .flat_map(|ask| {
            let set = set_for(ask);
            set.allow
                .iter()
                .map(|(phrase, _)| *phrase)
                .chain(set.deny.iter().copied())
                .collect::<Vec<_>>()
        })
        .collect();
    for text in &texts {
        let words = format!(" {} ", normalise(text));
        for phrase in &phrases {
            assert!(
                !words.contains(&format!(" {phrase} ")),
                "{phrase:?} is named by {text:?}"
            );
        }
    }
}

#[test]
fn vm71_no_listening_while_question_read() {
    let question = Question::new(
        "Edit the file config.json. Is that all right?",
        "edit config.json",
        Ask::Approval { session: false },
    );
    assert_eq!(question.listen_from(), None, "no listening while the question is read");
    // an answer during the question's own audio is ignored
    assert_eq!(question.utterance(&heard("yes", 100)), Step::Ignored);
    question.audio_ended(5_000);
    assert_eq!(question.listen_from(), Some(5_000 + LISTEN_DELAY_MS));
    // inside the 300 ms after the audio: ignored too
    assert_eq!(question.utterance(&heard("deny", 5_100)), Step::Ignored);
    assert!(!question.is_decided());
    // after the echo window (2 s after the audio ended): judged
    assert_eq!(
        question.utterance(&heard("yes", 7_500)),
        Step::Decided {
            outcome: Outcome::Allow(Pick::Once),
            line: String::new()
        }
    );
}

#[test]
fn answer_during_question_audio_is_ignored() {
    let question = delete_question(10_000);
    let read = Question::new(DELETE_TEXT, "delete build-cache", Ask::Destructive);
    // the agent's own reading of the accept, captured while it plays
    assert_eq!(read.utterance(&heard("accept", 50)), Step::Ignored);
    // a deny word while the question is read: still ignored
    assert_eq!(read.utterance(&heard("cancel", 60)), Step::Ignored);
    assert!(!read.is_decided());
    assert_eq!(question.listen_from(), Some(10_000 + LISTEN_DELAY_MS));
}

#[test]
fn vm72_timeout_denies() {
    let question = delete_question(1_000);
    let deadline = question.deadline().expect("a deadline once listening opens");
    assert_eq!(deadline, 1_000 + LISTEN_DELAY_MS + ANSWER_WINDOW_MS);
    assert_eq!(ANSWER_WINDOW_MS, 60_000, "the screen dialog's own wait (28 Dec)");
    assert_eq!(question.tick(deadline - 1), Step::Ignored);
    match question.tick(deadline) {
        Step::Decided {
            outcome: Outcome::Timeout,
            line,
        } => assert!(line.contains("no answer within 60 s"), "{line}"),
        other => panic!("expected a timeout, got {other:?}"),
    }
    // decided: nothing later changes it
    assert_eq!(question.utterance(&heard("accept", deadline + 1)), Step::Ignored);
}

#[test]
fn late_transcript_is_a_timeout_not_an_answer() {
    // VM-72: the answer window closes 60 s after listening opens (300 ms after the audio); a transcript that opened
    // after that is the timeout, whatever it says
    let question = delete_question(0);
    let deadline = question.deadline().expect("a deadline once listening opens");
    match question.utterance(&heard("accept", deadline + 700)) {
        Step::Decided {
            outcome: Outcome::Timeout,
            line,
        } => assert!(line.contains("no answer within 60 s"), "{line}"),
        other => panic!("a late transcript must time out, got {other:?}"),
    }
    assert!(question.is_decided());
}

#[test]
fn vm74_two_accepts_run_a_destructive_command() {
    let question = delete_question(0);
    // the first accept does not decide: the read-back of what will happen, then listening opens again
    assert_eq!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm {
            line: CONFIRM.to_owned()
        }
    );
    assert!(!question.is_decided());
    assert_eq!(question.listen_from(), None, "the read-back plays: nothing is heard");
    question.audio_ended(1_000);
    assert_eq!(question.listen_from(), Some(1_000 + LISTEN_DELAY_MS));
    assert!(matches!(
        question.utterance(&heard("accept", 1_400)),
        Step::Decided {
            outcome: Outcome::Allow(Pick::Once),
            ..
        }
    ));
    assert!(question.is_decided());
}

#[test]
fn accept_400_ms_after_the_audio_ended_counts_as_the_first_accept() {
    // the question has no echo word "accept": a quick answer is not swallowed by the echo rule
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
}

#[test]
fn the_first_accept_or_a_capture_during_the_re_read_never_counts_as_the_second() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    // the first accept's own utterance, delivered again, and one captured while the read-back plays
    assert_eq!(question.utterance(&heard("accept", 400)), Step::Ignored);
    assert_eq!(question.utterance(&heard("accept", 500)), Step::Ignored);
    question.audio_ended(3_000);
    // captured after the read-back ended but before listening opened again
    assert_eq!(question.utterance(&heard("accept", 3_100)), Step::Ignored);
    assert!(!question.is_decided());
    assert!(is_allow(&question.utterance(&heard("accept", 3_400))));
}

#[test]
fn the_second_accept_must_open_after_the_new_listen() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(2_000);
    // a capture that opened while the read-back was playing, and ended after it, is not a second accept
    assert_eq!(question.utterance(&heard("accept", 1_900)), Step::Ignored);
    assert!(!question.is_decided());
}

#[test]
fn a_second_accept_of_a_destructive_question_is_not_taken_as_the_echo_of_the_first() {
    // the echo rule covers the read-back's words: "accept" is not one of them, so the second accept counts
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    assert!(is_allow(&question.utterance(&heard("accept", 1_500))));
}

#[test]
fn accept_then_silence_is_a_timeout() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    let deadline = question.deadline().expect("a deadline");
    match question.tick(deadline) {
        Step::Decided {
            outcome: Outcome::Timeout,
            line,
        } => assert!(line.contains("within 60 s"), "{line}"),
        other => panic!("one accept then silence is a timeout, got {other:?}"),
    }
}

#[test]
fn accept_then_reject_denies() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    match question.utterance(&heard("reject", 1_500)) {
        Step::Decided {
            outcome: Outcome::Deny,
            line,
        } => assert!(line.starts_with("Denied: delete build-cache"), "{line}"),
        other => panic!("a reject at the second step denies, got {other:?}"),
    }
}

#[test]
fn a_reject_denies_at_the_first_step_too() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("reject", 400)),
        Step::Decided {
            outcome: Outcome::Deny,
            ..
        }
    ));
}

#[test]
fn yes_never_allows_a_destructive_question() {
    let question = delete_question(0);
    // yes, allow and allow once are re-asks at either step, and the re-ask says the phrase to use
    assert_eq!(
        question.utterance(&heard("yes", 2_500)),
        Step::ReAsk {
            line: "I did not get that. Say accept, or reject.".into()
        }
    );
    question.audio_ended(3_000);
    // a second re-ask (the question has had two): denied, never allowed
    assert!(matches!(
        question.utterance(&heard("allow once", 3_500)),
        Step::Decided {
            outcome: Outcome::Deny,
            ..
        }
    ));
}

#[test]
fn negation_re_asks_at_the_first_step() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("don't accept", 400)),
        Step::ReAsk { .. }
    ));
    assert!(!question.is_decided());
}

#[test]
fn negation_at_the_second_step_re_asks_and_keeps_the_first_accept() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    match question.utterance(&heard("accept, no", 1_500)) {
        Step::ReAsk { line } => assert_eq!(
            line,
            "I did not get that. The second answer is asked for. Say accept, or reject."
        ),
        other => panic!("a negation at the second step is a re-ask, got {other:?}"),
    }
    assert!(!question.is_decided());
    // the first accept still stands: the next accept, heard after the re-ask's echo window, is the second answer
    question.audio_ended(2_000);
    assert!(is_allow(&question.utterance(&heard("accept", 4_100))));
}

#[test]
fn accept_accept_in_one_utterance_is_a_re_ask_never_two_answers() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept accept", 400)),
        Step::ReAsk { .. }
    ));
    assert!(!question.is_decided());
    // at the second step too: one utterance with two accepts is not the second answer
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    assert!(matches!(
        question.utterance(&heard("accept accept", 1_500)),
        Step::ReAsk { .. }
    ));
    assert!(!question.is_decided());
}

#[test]
fn vm78_two_re_asks_deny_across_both_steps() {
    let question = delete_question(0);
    assert_eq!(
        question.utterance(&heard("confirm delay", 400)),
        Step::ReAsk {
            line: "I did not get that. Say accept, or reject.".into()
        }
    );
    question.audio_ended(3_000);
    // the accept is said after the echo window of the re-ask, which names the word
    assert!(matches!(
        question.utterance(&heard("accept", 5_100)),
        Step::Confirm { .. }
    ));
    question.audio_ended(6_000);
    // the second re-ask, in the second step: the whole question has had two
    match question.utterance(&heard("confirm deleted", 6_500)) {
        Step::Decided {
            outcome: Outcome::Deny,
            line,
        } => {
            assert!(line.starts_with("Denied: delete build-cache"), "{line}");
            assert!(line.contains("Two answers were not understood"), "{line}");
        }
        other => panic!("two re-asks must deny, got {other:?}"),
    }
    assert!(question.is_decided());
}

#[test]
fn reask_names_heard_within_two() {
    let set = set_for(Ask::Destructive);
    assert_eq!(
        reask_line(&set, Some("accent"), false),
        "I heard accent. Say accept, or reject."
    );
    assert_eq!(
        reask_line(&set, None, false),
        "I did not get that. Say accept, or reject."
    );
    assert_eq!(
        reask_line(&set, None, true),
        "I did not get that. The second answer is asked for. Say accept, or reject."
    );
}

#[test]
fn vm81_cost_question_reads_dollars() {
    assert!(thinking_text(0.42).contains("$0.42"), "{}", thinking_text(0.42));
    assert!(thinking_text(0.42).contains("switch now, compact then switch, keep the level, or no"));
    assert!(bust_text(0.42).contains("$0.42"), "{}", bust_text(0.42));
    assert!(bust_text(0.42).contains("go ahead, compact first, not yet, or no"));
}

#[test]
fn vm82_question_echo_is_not_answer() {
    assert!(echoes_question(DELETE_TEXT, "shall I run it"));
    assert!(!echoes_question(DELETE_TEXT, "accept"));
    let question = delete_question(0);
    // an utterance that opened inside the echo window and repeats the question is ignored
    assert_eq!(
        question.utterance(&heard("this is a destructive command", 400)),
        Step::Ignored
    );
    assert!(!question.is_decided());
}

#[test]
fn the_echo_of_the_confirm_line_is_ignored_and_the_second_accept_still_counts() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(3_000);
    // the agent's own read-back, heard back inside the echo window
    assert_eq!(
        question.utterance(&heard("this will happen delete build cache say it once more", 3_400)),
        Step::Ignored
    );
    assert!(!question.is_decided());
    assert!(is_allow(&question.utterance(&heard("accept", 3_600))));
}

#[test]
fn the_echo_of_a_re_ask_line_is_ignored() {
    let question = delete_question(0);
    let Step::ReAsk { line } = question.utterance(&heard("confirm delay", 400)) else {
        panic!("a plain re-ask");
    };
    question.audio_ended(3_000);
    // its own line, heard back: not an answer and not a re-ask
    assert_eq!(question.utterance(&heard(&line, 3_500)), Step::Ignored);
    assert!(!question.is_decided());
}

#[test]
fn a_quick_no_denies_and_the_question_words_are_ignored() {
    let question = delete_question(1_000);
    // the question's own words, after the listen delay and inside the echo window: an echo
    assert_eq!(question.utterance(&heard("shall i run it", 2_000)), Step::Ignored);
    match question.utterance(&heard("no", 2_000)) {
        Step::Decided {
            outcome: Outcome::Deny, ..
        } => {}
        other => panic!("a no is an answer at any time, got {other:?}"),
    }
}

#[test]
fn a_re_ask_is_not_its_own_answer_and_leaves_time_for_one() {
    let question = delete_question(0);
    let Step::ReAsk { line } = question.utterance(&heard("confirm delay", 20_000)) else {
        panic!("not understood: asked again");
    };
    // read late: the window must still leave RE_ASK_WINDOW_MS after the line
    question.audio_ended(55_000);
    let listen = 55_000 + LISTEN_DELAY_MS;
    assert_eq!(
        question.utterance(&heard(&line, 55_500)),
        Step::Ignored,
        "its own line, heard back"
    );
    assert_eq!(question.deadline(), Some(listen + RE_ASK_WINDOW_MS));
    assert_eq!(question.tick(65_000), Step::Ignored, "still time to answer");
    // an early re-ask keeps the first window
    let question = delete_question(0);
    let _ = question.utterance(&heard("confirm delay", 3_000));
    question.audio_ended(5_000);
    assert_eq!(question.deadline(), Some(LISTEN_DELAY_MS + ANSWER_WINDOW_MS));
}

#[test]
fn the_read_back_gives_at_least_the_re_ask_window_too() {
    // read late: the second accept's window runs at least RE_ASK_WINDOW_MS from the new listen
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 50_000)),
        Step::Confirm { .. }
    ));
    question.audio_ended(55_000);
    assert_eq!(question.deadline(), Some(55_000 + LISTEN_DELAY_MS + RE_ASK_WINDOW_MS));
    assert!(is_allow(&question.utterance(&heard("accept", 55_400))));
}

#[test]
fn non_destructive_question_takes_one_accept() {
    let question = Question::new(
        "Edit config.json. Is that all right?",
        "edit config.json",
        Ask::Approval { session: false },
    );
    question.audio_ended(0);
    assert_eq!(
        question.utterance(&heard("accept", 400)),
        Step::Decided {
            outcome: Outcome::Allow(Pick::Once),
            line: String::new()
        }
    );
}

#[test]
fn the_question_names_its_phrases_only_in_a_re_ask() {
    let question = Question::new(
        "Edit config.json. Is that all right?",
        "edit config.json",
        Ask::Approval { session: true },
    );
    question.audio_ended(0);
    assert_eq!(
        question.utterance(&heard("maybe later", 400)),
        Step::ReAsk {
            line: "I did not get that. Say accept, allow for this session, or reject.".into()
        }
    );
}

#[test]
fn a_question_names_only_targets_that_are_certain() {
    let ask = |rule: &str, command: &str| destructive_text(rule, command);
    let rm = "rm.recursive-force-outside-cwd";
    for command in [
        "ls build && rm -rf /data",
        "echo hi; rm -rf /data",
        "sudo rm -rf build",
        "rm -rf \"my folder\"",
        "rm -rf $HOME/build",
        "rm -rf build*",
        "rm -rf build\nrm -rf /data",
    ] {
        let text = ask(rm, command);
        assert!(
            text.starts_with("Delete what the command on screen names."),
            "{command}: {text}"
        );
    }
    assert!(ask(rm, "rm -rf /data/photos").starts_with("Delete /data/photos."));
    assert!(ask(rm, "rm -rf build\n").starts_with("Delete build."));
    let force = "git.push-force";
    assert!(ask(force, "git push --force origin main").starts_with("Push with force to origin and main."));
    assert!(ask(force, "git -C /repo push --force origin main").starts_with("Push with force to what the command"));
    assert!(ask("git.push-delete", "git push --delete origin old").starts_with("Delete on the remote origin and old."));
}

#[test]
fn second_question_waits_for_first() {
    let mut turn = Turn::default();
    let first = turn.ticket();
    let second = turn.ticket();
    assert!(turn.try_start(first));
    assert!(
        !turn.try_start(second),
        "the second question waits while the first is active"
    );
    turn.finish(first);
    assert!(turn.try_start(second));
    turn.finish(second);
}

/// The words of the question count as its echo for two seconds, and an accept after that is an answer.
#[test]
fn the_question_words_are_an_echo_until_the_echo_window_ends() {
    let question = delete_question(1_000);
    let window = 1_000 + ECHO_WINDOW_MS;
    assert_eq!(question.utterance(&heard("shall i run it", window - 1)), Step::Ignored);
    assert_eq!(
        question.utterance(&heard("shall i run it", window)),
        Step::ReAsk {
            line: "I did not get that. Say accept, or reject.".into()
        }
    );
}

#[test]
fn confirm_line_names_no_phrase_of_its_own() {
    assert_eq!(
        confirm_line("Delete build-cache"),
        "This will happen: Delete build-cache. Say it once more and it runs."
    );
}

/// The low-confidence re-ask in the second step says that the second answer is the one asked for, as the other re-asks do.
#[test]
fn a_low_confidence_re_ask_in_the_second_step_says_so() {
    let question = delete_question(0);
    assert!(matches!(
        question.utterance(&heard("accept", 400)),
        Step::Confirm { .. }
    ));
    question.audio_ended(1_000);
    let low = Heard {
        text: "accept".to_owned(),
        opened_ms: 1_500,
        low_confidence: true,
    };
    assert_eq!(
        question.utterance(&low),
        Step::ReAsk {
            line: "I did not hear that clearly. The second answer is asked for. Say accept, or reject.".into()
        }
    );
    assert!(!question.is_decided(), "the first accept still stands");
}

/// Second review, E: after `--` a word that starts with `-` is a target too.
#[test]
fn a_target_after_double_dash_is_not_dropped() {
    assert_eq!(targets_of("rm a -- -b"), ["a", "-b"]);
}

#[test]
fn a_find_and_a_shred_are_read_as_deletes_and_a_stash_names_no_target() {
    for rule in ["find.delete", "shred.approval", "rm.approval"] {
        let text = spidair_voice::question::destructive_text(rule, "x").text;
        assert!(text.starts_with("Delete "), "{rule}: {text}");
    }
    let stash = spidair_voice::question::destructive_text("git.stash", "git stash drop").text;
    assert!(stash.contains("what the command on screen names"), "{stash}");
}
