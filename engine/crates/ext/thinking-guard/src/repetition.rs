//! Sentence rules from `extensions/_shared/repetition.ts` (`splitSentences`, `findSentenceLoop`), the part that
//! thinking-guard's `detect.ts` uses. The chunk rule and the prose filter belong to loop-guard and are not ported.
//!
//! A finding is current: it must end the text, so a repeat that has already stopped is not a loop.

use std::collections::HashSet;

use crate::js::len16;

const SENTENCE_MIN_CHARS: usize = 25;
const SENTENCE_WINDOW: usize = 40;
const SENTENCE_REPEATS: usize = 4;
const CYCLE_MIN_LEN: usize = 2;
const CYCLE_MAX_LEN: usize = 4;
const CYCLE_REPEATS: usize = 3;

/// A repeat found at the end of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepeatFinding {
    /// The last sentence appears `count` times in the window.
    Sentence { count: usize },
    /// A cycle of sentences (joined by " | " in `text`) repeats `count` times at the end.
    Cycle { text: String, count: usize },
}

/// Splits `text` the way `/(?<=[.!?])\s+|\n+/` does: after a sentence mark and its whitespace run, or at a newline run.
fn split_pieces(text: &str) -> Vec<&str> {
    fn run_end(chars: &[(usize, char)], from: usize, keep: impl Fn(char) -> bool) -> usize {
        let mut j = from;
        while j < chars.len() && keep(chars[j].1) {
            j += 1;
        }
        j
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        let after_mark = i > 0 && matches!(chars[i - 1].1, '.' | '!' | '?');
        let end = if c.is_whitespace() && after_mark {
            run_end(&chars, i, char::is_whitespace)
        } else if c == '\n' {
            run_end(&chars, i, |x| x == '\n')
        } else {
            i += 1;
            continue;
        };
        pieces.push(&text[start..at]);
        start = chars.get(end).map_or(text.len(), |(byte, _)| *byte);
        i = end;
    }
    pieces.push(&text[start..]);
    pieces
}

/// Complete sentences of at least 25 characters. A last piece with no end mark yet is still streaming, so it is left out.
pub(crate) fn split_sentences(text: &str) -> Vec<String> {
    let mut pieces = split_pieces(text);
    let ends_complete = text
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | '!' | '?') || c.is_whitespace());
    if !ends_complete {
        pieces.pop();
    }
    pieces
        .into_iter()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| len16(s) >= SENTENCE_MIN_CHARS)
        .collect()
}

/// A cycle of one repeated sentence is a sentence repeat, which the sentence rule reports.
fn is_cycle(keys: &[String], len: usize) -> bool {
    let first: HashSet<&str> = keys[..len].iter().map(String::as_str).collect();
    if first.len() < 2 {
        return false;
    }
    (0..keys.len() - len).all(|i| keys[i] == keys[i + len])
}

/// Runs the cycle rule, then the sentence rule, over the last 40 sentences of `text`.
pub(crate) fn find_sentence_loop(text: &str) -> Option<RepeatFinding> {
    let all = split_sentences(text);
    let sentences = &all[all.len().saturating_sub(SENTENCE_WINDOW)..];
    let keys: Vec<String> = sentences.iter().map(|s| s.to_lowercase()).collect();
    for len in CYCLE_MIN_LEN..=CYCLE_MAX_LEN {
        let span = CYCLE_REPEATS * len;
        if keys.len() < span {
            break;
        }
        if is_cycle(&keys[keys.len() - span..], len) {
            let text = sentences[sentences.len() - len..].join(" | ");
            return Some(RepeatFinding::Cycle {
                text,
                count: CYCLE_REPEATS,
            });
        }
    }
    let last = keys.last()?;
    let count = keys.iter().filter(|k| *k == last).count();
    (count >= SENTENCE_REPEATS).then_some(RepeatFinding::Sentence { count })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distinct(n: usize) -> Vec<String> {
        let subjects = [
            "reader", "writer", "cache", "parser", "router", "builder", "linker", "loader", "socket", "queue",
        ];
        (0..n)
            .map(|i| {
                format!(
                    "The {} number {i} reports value {} today.",
                    subjects[i % subjects.len()],
                    (i * 37) % 101
                )
            })
            .collect()
    }

    #[test]
    fn a_sentence_that_comes_back_every_few_sentences_is_a_loop() {
        let same = "The parser needs the cache flag set before the build starts.";
        let f = distinct(8);
        let text = [
            same, &f[0], &f[1], same, &f[2], &f[3], &f[4], same, &f[5], &f[6], &f[7], same,
        ]
        .join(" ");
        assert_eq!(find_sentence_loop(&text), Some(RepeatFinding::Sentence { count: 4 }));
    }

    #[test]
    fn a_three_sentence_cycle_at_the_end_is_a_loop() {
        let cycle = [
            "Check the cache before the build runs.",
            "Read the log for the failing step.",
            "Then retry the build once.",
        ];
        let mut parts = distinct(4);
        for _ in 0..3 {
            parts.extend(cycle.iter().map(ToString::to_string));
        }
        let finding = find_sentence_loop(&parts.join(" "));
        assert!(
            matches!(finding, Some(RepeatFinding::Cycle { count: 3, .. })),
            "{finding:?}"
        );
    }

    #[test]
    fn distinct_sentences_are_not_a_loop() {
        assert_eq!(find_sentence_loop(&distinct(120).join(" ")), None);
    }

    #[test]
    fn an_incomplete_last_piece_is_left_out() {
        assert_eq!(
            split_sentences("A complete sentence of some length. and a tail without an end").len(),
            1
        );
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    fn keys(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_string()).collect()
    }

    #[test]
    fn pieces_break_after_a_sentence_mark_or_at_a_newline_run() {
        assert_eq!(split_pieces("One. Two!\n\nThree"), vec!["One.", "Two!", "Three"]);
        assert_eq!(split_pieces("alpha\nbeta"), vec!["alpha", "beta"]);
        assert_eq!(
            split_pieces("One. "),
            vec!["One.", ""],
            "a trailing run ends at the text"
        );
    }

    #[test]
    fn a_streaming_last_sentence_is_left_out_until_it_ends() {
        let done = "Alpha beta gamma delta epsilon. Tiny. ";
        assert_eq!(split_sentences(done), vec!["Alpha beta gamma delta epsilon."]);
        let streaming = "Alpha beta gamma delta epsilon. A longer still streaming sentence";
        assert_eq!(split_sentences(streaming), vec!["Alpha beta gamma delta epsilon."]);
    }

    #[test]
    fn a_cycle_needs_two_distinct_sentences_repeating_to_the_end() {
        assert!(
            !is_cycle(&keys(&["a", "a", "a", "a"]), 2),
            "one sentence is a sentence repeat"
        );
        assert!(is_cycle(&keys(&["a", "b", "a", "b"]), 2));
        assert!(
            !is_cycle(&keys(&["a", "b", "a", "b", "c"]), 2),
            "the last sentence breaks it"
        );
    }

    #[test]
    fn a_cycle_of_two_sentences_repeated_three_times_is_found_at_the_end() {
        let a = "The first sentence goes here.";
        let b = "The second sentence goes here.";
        let text = format!("{a} {b} ").repeat(3);
        assert_eq!(
            find_sentence_loop(&text),
            Some(RepeatFinding::Cycle {
                text: format!("{a} | {b}"),
                count: 3,
            })
        );
        let five = format!("{}{a} ", format!("{a} {b} ").repeat(2));
        assert_eq!(
            find_sentence_loop(&five),
            None,
            "five sentences hold no three cycles of two"
        );
    }
}
