//! One question put by voice: its text, its timing, its echo, its re-asks and its race rules (design 10.1, 10.3, 16b
//! F18 to F20; VM-70 to VM-72, VM-78, VM-81, VM-82).

use spidair_voice::answer::{Ask, Destructive, Pick, set_for};
use spidair_voice::question::{
    ANSWER_WINDOW_MS, Heard, LISTEN_DELAY_MS, Outcome, Question, RE_ASK_WINDOW_MS, Step, Turn, approval_text,
    bust_text, destructive_text, echoes_question, names_line, reask_line, targets_of, thinking_text,
};

fn heard(text: &str, opened_ms: u64) -> Heard {
    Heard {
        text: text.to_owned(),
        opened_ms,
        low_confidence: false,
    }
}

/// The text of the destructive `rm` question of these tests, as the bridge reads it.
const DELETE_TEXT: &str =
    "Delete build-cache. This is a destructive command. Say confirm delete to allow it once, or no to refuse.";

/// A destructive `rm` question, read and listening from `end`.
fn delete_question(end: u64) -> Question {
    let set = set_for(Ask::Destructive(Destructive::Delete));
    let question = Question::new(DELETE_TEXT, "delete build-cache", set);
    question.audio_ended(end);
    question
}

#[test]
fn vm70_question_text_by_code() {
    // up to three targets are named, then "and N more"
    let five: Vec<String> = ["a", "b", "c", "d", "e"].iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(names_line(&five), "a, b, c and two more");
    assert_eq!(names_line(&five[..3]), "a, b and c");
    assert_eq!(names_line(&five[..1]), "a");
    assert_eq!(names_line(&[]), "");
    let text = destructive_text(Destructive::Delete, "rm.recursive-force-cwd-self", "rm -rf a b c d e");
    assert!(text.contains("a, b, c and two more"), "{text}");
    assert!(text.contains("Say confirm delete"), "{text}");
    assert!(text.ends_with("or no to refuse."), "{text}");
    // the targets come from the parsed command, the words of the question come from code
    assert_eq!(targets_of("rm -rf --no-preserve-root build-cache"), ["build-cache"]);
    // the model writes none of it: the text is a function of the rule and the command only
    assert_eq!(
        destructive_text(Destructive::Delete, "rm.recursive-force-cwd-self", "rm -rf a b c d e"),
        text
    );
    assert!(approval_text("edit config.json", true).contains("allow for this session"));
    assert!(!approval_text("edit config.json", false).contains("allow for this session"));
}

#[test]
fn vm71_no_listening_while_question_read() {
    let question = Question::new(
        "Edit the file config.json. Say yes, allow once, or no.",
        "edit config.json",
        set_for(Ask::Approval { session: false }),
    );
    assert_eq!(question.listen_from(), None, "no listening while the question is read");
    // an answer during the question's own audio is ignored
    assert_eq!(question.utterance(&heard("yes", 100)), Step::Ignored);
    question.audio_ended(5_000);
    assert_eq!(question.listen_from(), Some(5_000 + LISTEN_DELAY_MS));
    // inside the 300 ms after the audio: ignored too
    // ("deny" is not a word of the question, so the echo rule is not what ignores it)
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
    let question = Question::new(
        DELETE_TEXT,
        "delete build-cache",
        set_for(Ask::Destructive(Destructive::Delete)),
    );
    // the agent's own reading of the phrase, captured while it plays
    assert_eq!(question.utterance(&heard("confirm delete", 50)), Step::Ignored);
    // a deny word the question does not say: not an echo, and still ignored while the question is read
    assert_eq!(question.utterance(&heard("cancel", 60)), Step::Ignored);
    assert!(!question.is_decided());
}

#[test]
fn vm72_timeout_denies() {
    let question = delete_question(1_000);
    let deadline = question.deadline().expect("a deadline once listening opens");
    assert_eq!(deadline, 1_000 + LISTEN_DELAY_MS + ANSWER_WINDOW_MS);
    assert_eq!(question.tick(deadline - 1), Step::Ignored);
    match question.tick(deadline) {
        Step::Decided {
            outcome: Outcome::Timeout,
            line,
        } => assert!(line.contains("no answer within 30 s"), "{line}"),
        other => panic!("expected a timeout, got {other:?}"),
    }
    // decided: nothing later changes it
    assert_eq!(
        question.utterance(&heard("confirm delete", deadline + 1)),
        Step::Ignored
    );
}

#[test]
fn late_transcript_is_a_timeout_not_an_answer() {
    // VM-72: the answer window closes at 30 s after listening opens (300 ms after the audio); a transcript that opened
    // after that is the timeout, whatever it says
    let question = delete_question(0);
    let deadline = question.deadline().expect("a deadline once listening opens");
    let late = question.utterance(&heard("confirm delete", 31_000));
    match late {
        Step::Decided {
            outcome: Outcome::Timeout,
            line,
        } => assert!(line.contains("no answer within 30 s"), "{line}"),
        other => panic!("a late transcript must time out, got {other:?} (deadline {deadline})"),
    }
    assert!(question.is_decided());
}

#[test]
fn echo_captured_after_the_tail_is_ignored() {
    // the agent's own reading of the class phrase, captured 700 ms after listening opened: an echo, not the answer
    let question = delete_question(0);
    let listen = question.listen_from().expect("listening after the audio");
    assert_eq!(
        question.utterance(&heard("confirm delete", listen + 700)),
        Step::Ignored
    );
    assert!(!question.is_decided(), "an echo must not allow the command");
}

#[test]
fn vm78_two_reasks_deny() {
    let question = delete_question(0);
    let first = question.utterance(&heard("confirm delay", 400));
    assert_eq!(
        first,
        Step::ReAsk {
            line: "I did not get that. Say confirm delete, or no.".into()
        }
    );
    question.audio_ended(3_000);
    let second = question.utterance(&heard("confirm deleted", 3_500));
    match second {
        Step::Decided {
            outcome: Outcome::Deny,
            line,
        } => assert!(line.starts_with("Denied: delete build-cache"), "{line}"),
        other => panic!("two re-asks must deny, got {other:?}"),
    }
    assert!(question.is_decided());
}

#[test]
fn reask_names_heard_within_two() {
    let set = set_for(Ask::Destructive(Destructive::Delete));
    assert_eq!(
        reask_line(&set, Some("confirm deleted")),
        "I heard confirm deleted. Say confirm delete, or no."
    );
    assert_eq!(reask_line(&set, None), "I did not get that. Say confirm delete, or no.");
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
    let question_text = DELETE_TEXT;
    // the words of the question are its echo, not an answer
    assert!(echoes_question(question_text, "confirm delete to allow it"));
    assert!(!echoes_question(question_text, "confirm reset"));
    let question = Question::new(
        DELETE_TEXT,
        "delete build-cache",
        set_for(Ask::Destructive(Destructive::Delete)),
    );
    question.audio_ended(0);
    // an utterance that opened inside the echo window and repeats the question is ignored
    assert_eq!(
        question.utterance(&heard("say confirm delete to allow it once", 400)),
        Step::Ignored
    );
    assert!(!question.is_decided());
}

#[test]
fn f20_destructive_phrase_said_by_agent_ignored() {
    // F20: the agent's own speech says the destructive phrase; it must not allow the command
    let question = Question::new(
        DELETE_TEXT,
        "delete build-cache",
        set_for(Ask::Destructive(Destructive::Delete)),
    );
    question.audio_ended(10_000);
    // after the listen delay, inside the echo window
    assert_eq!(question.utterance(&heard("confirm delete", 10_700)), Step::Ignored);
    assert!(!question.is_decided());
    // the user saying it after the echo window is an answer
    let later = question.utterance(&heard("confirm delete", 13_000));
    assert_eq!(
        later,
        Step::Decided {
            outcome: Outcome::Allow(Pick::Once),
            line: String::new()
        }
    );
}

#[test]
fn second_answer_after_denial_ignored() {
    let question = Question::new(
        DELETE_TEXT,
        "delete build-cache",
        set_for(Ask::Destructive(Destructive::Delete)),
    );
    question.audio_ended(0);
    // after the echo window (2 s after the audio ended): "no" is the answer, not the question's own words
    let denied = question.utterance(&heard("no", 2_500));
    assert!(
        matches!(
            denied,
            Step::Decided {
                outcome: Outcome::Deny,
                ..
            }
        ),
        "{denied:?}"
    );
    assert_eq!(question.utterance(&heard("confirm delete", 3_000)), Step::Ignored);
    assert_eq!(question.tick(ANSWER_WINDOW_MS * 2), Step::Ignored);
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

/// "Delete build" was asked, and the answer deleted /data.
#[test]
fn a_question_names_only_targets_that_are_certain() {
    let ask = |rule: &str, command: &str| destructive_text(Destructive::Delete, rule, command);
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
fn a_quick_no_denies_and_a_quick_yes_is_still_ignored() {
    let question = delete_question(1_000);
    assert_eq!(question.utterance(&heard("confirm delete", 2_000)), Step::Ignored);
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
    question.audio_ended(29_000);
    let listen = 29_000 + LISTEN_DELAY_MS;
    assert_eq!(
        question.utterance(&heard(&line, 29_500)),
        Step::Ignored,
        "its own line, heard back"
    );
    assert_eq!(question.deadline(), Some(listen + RE_ASK_WINDOW_MS));
    assert_eq!(question.tick(31_000), Step::Ignored, "still time to answer");
    // An early re-ask keeps the first window.
    let question = delete_question(0);
    let _ = question.utterance(&heard("confirm delay", 3_000));
    question.audio_ended(5_000);
    assert_eq!(question.deadline(), Some(LISTEN_DELAY_MS + ANSWER_WINDOW_MS));
}

/// The words of the question count as its echo for two seconds, and as an answer from then on.
#[test]
fn the_phrase_is_an_answer_from_the_end_of_the_echo_window() {
    let question = delete_question(1_000);
    let window = 1_000 + spidair_voice::question::ECHO_WINDOW_MS;
    assert_eq!(question.utterance(&heard("confirm delete", window - 1)), Step::Ignored);
    assert!(matches!(
        question.utterance(&heard("confirm delete", window)),
        Step::Decided {
            outcome: Outcome::Allow(_),
            ..
        }
    ));
}
