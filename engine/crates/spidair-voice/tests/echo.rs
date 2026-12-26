//! Proof tests for the echo matcher (design voice-mode.md section 5.4; spec VM-56; F6, F20). The agent's own speech is not
//! the user's: a capture is echo when at least 60% of its words are in the last 2 s of spoken text and it opened within 2 s
//! of playback ending.

use spidair_voice::echo::{OPEN_AFTER_END_MS, SHARE_MIN, SpokenTail, WINDOW_MS, is_echo, share, words};

#[test]
fn vm56_words_are_lower_case_and_without_punctuation() {
    assert_eq!(words("The file, is UPDATED!"), ["the", "file", "is", "updated"]);
    assert_eq!(words("  ...  "), Vec::<String>::new());
}

#[test]
fn vm56_the_spoken_tail_is_the_echo_the_capture_repeats() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "The file is updated.");
    assert!(
        is_echo("the file is updated", &tail, 5_500, Some(5_000)),
        "the captured words match the spoken sentence: the agent's echo"
    );
}

#[test]
fn vm56_sixty_percent_of_the_words_is_echo_and_forty_is_not() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "alpha beta gamma");
    let spoken = tail.window(5_000);
    assert!(
        (share("alpha beta gamma x y", &spoken) - 0.6).abs() < 1e-9,
        "3 of 5 words is 60%"
    );
    assert!(
        is_echo("alpha beta gamma x y", &tail, 5_500, Some(5_000)),
        "60% of the words is echo (VM-56: at least 60%)"
    );
    assert!(
        !is_echo("alpha beta x y z", &tail, 5_500, Some(5_000)),
        "2 of 5 words, 40%, is the user's speech"
    );
    assert!((SHARE_MIN - 0.6).abs() < f64::EPSILON);
}

#[test]
fn vm56_each_spoken_word_counts_once() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "yes");
    assert!(
        !is_echo("yes yes yes yes yes", &tail, 5_500, Some(5_000)),
        "one spoken 'yes' does not cover five captured ones (1 of 5 is 20%)"
    );
}

#[test]
fn vm56_only_the_last_two_seconds_of_spoken_text_count() {
    let mut tail = SpokenTail::new();
    tail.record(1_000, "The file is updated.");
    assert_eq!(WINDOW_MS, 2_000);
    assert!(
        tail.window(4_000).is_empty(),
        "spoken text 3 s before the capture is outside the window"
    );
    assert!(
        !is_echo("the file is updated", &tail, 4_000, None),
        "a capture 3 s after the words is not their echo"
    );
}

#[test]
fn vm56_a_capture_opened_later_than_two_seconds_after_playback_is_not_echo() {
    let mut tail = SpokenTail::new();
    // Recorded late enough to be in the window of both captures, so only the playback-end bound can refuse.
    tail.record(7_000, "The file is updated.");
    assert_eq!(OPEN_AFTER_END_MS, 2_000);
    assert!(
        is_echo("the file is updated", &tail, 7_000, Some(5_000)),
        "opened exactly 2 s after the end is within the bound"
    );
    assert!(
        !is_echo("the file is updated", &tail, 7_100, Some(5_000)),
        "opened 2.1 s after the end is not echo"
    );
}

#[test]
fn vm56_a_capture_during_playback_is_within_the_bound() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "The file is updated.");
    assert!(
        is_echo("the file is updated", &tail, 5_200, None),
        "still playing: the capture opened during playback"
    );
}

#[test]
fn vm56_empty_capture_is_not_echo() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "The file is updated.");
    assert!(!is_echo("", &tail, 5_500, Some(5_000)));
    assert!(!is_echo("   ", &tail, 5_500, Some(5_000)));
}

#[test]
fn f20_a_destructive_phrase_said_by_the_agent_is_echo_of_the_question() {
    // The question text is recorded as spoken; the agent's own words of it are not the user's answer (F20).
    let mut tail = SpokenTail::new();
    tail.record(9_000, "Delete the branch? Say delete the branch to confirm.");
    assert!(
        is_echo("delete the branch", &tail, 9_400, Some(9_000)),
        "the phrase the agent just said is ignored: the user must say it (F20)"
    );
}

#[test]
fn f6_the_matcher_is_not_fooled_by_the_user_saying_other_words() {
    let mut tail = SpokenTail::new();
    tail.record(5_000, "The file is updated.");
    assert!(
        !is_echo("no wait stop that one", &tail, 5_300, Some(5_000)),
        "the user's correction shares no words with the reply: an utterance, not echo"
    );
}
