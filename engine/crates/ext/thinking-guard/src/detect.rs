//! Loop detection for streamed thinking text. Port of `extensions/thinking-guard/detect.ts`.
//!
//! Lengths and indexes are UTF-16 code units, as in the TypeScript (`String.length`, `charCodeAt`). The string rules
//! work on the same tail converted back to text; a lone surrogate at a cut becomes U+FFFD there (residual risk).

use std::collections::{HashMap, HashSet};

use crate::js::{len16, number_text, round};
use crate::repetition::{RepeatFinding, find_sentence_loop};

/// Only the tail is ever inspected. Rules use at most the last `TAIL_CHARS` units.
const TAIL_CHARS: usize = 6000;
const BLOCK_MIN_CHARS: usize = 40;
const BLOCK_REPEATS: usize = 4;
const SENTENCE_WINDOW: usize = 4000;
const SENTENCE_MIN_CHARS: usize = 24;
const SENTENCE_REPEATS: usize = 6;
const NGRAM_WINDOW: usize = 3000;
const NGRAM_SIZE: usize = 5;

/// What a rule found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LoopReport {
    /// A block of `period` units repeats at the tail.
    Block { period: usize },
    /// One sentence repeats `count` times in the recent window.
    Sentence { count: usize },
    /// A sentence or cycle finding from `find_sentence_loop`.
    Repeat(RepeatFinding),
    /// Unique word 5-gram ratio below the threshold.
    Ngram { ratio: f64 },
}

/// Short human text for notices.
pub(crate) fn describe_loop(report: &LoopReport) -> String {
    match report {
        LoopReport::Block { period } => format!("a {period}-character block repeats at the end"),
        LoopReport::Sentence { count } => format!("one sentence repeats {count} times"),
        LoopReport::Repeat(RepeatFinding::Cycle { text, count }) => {
            format!(
                "a cycle of {} sentences repeats {count} times at the end",
                text.split(" | ").count()
            )
        }
        LoopReport::Repeat(RepeatFinding::Sentence { count }) => {
            format!("one sentence repeats {count} times in the recent text")
        }
        LoopReport::Ngram { ratio } => {
            format!(
                "low word 5-gram variety ({}% unique)",
                number_text(round(ratio * 100.0))
            )
        }
    }
}

fn last_units(units: &[u16], n: usize) -> &[u16] {
    &units[units.len().saturating_sub(n)..]
}

/// Runs the four rules on the tail of `units`. Returns the first rule that fires, or None.
pub(crate) fn detect_loop(units: &[u16], unique_ngram_ratio: f64) -> Option<LoopReport> {
    let tail = last_units(units, TAIL_CHARS);
    if let Some(block) = find_block_repeat(tail) {
        return Some(block);
    }
    let window = String::from_utf16_lossy(last_units(tail, SENTENCE_WINDOW));
    if let Some(sentence) = find_sentence_repeat(&window) {
        return Some(sentence);
    }
    let text = String::from_utf16_lossy(tail);
    if let Some(repeat) = find_sentence_loop(&text) {
        return Some(LoopReport::Repeat(repeat));
    }
    find_low_ngram_ratio(&text, unique_ngram_ratio)
}

/// The last 4p units are periodic with period p when `t[j]` === `t[j - p]` for every j in the last 3p units.
pub(crate) fn find_block_repeat(t: &[u16]) -> Option<LoopReport> {
    let n = t.len();
    for period in BLOCK_MIN_CHARS..=n / BLOCK_REPEATS {
        let stop = n - (BLOCK_REPEATS - 1) * period;
        if (stop..n).rev().all(|j| t[j] == t[j - period]) {
            return Some(LoopReport::Block { period });
        }
    }
    None
}

/// Sentences split on `.`, `!`, `?` and newline runs, whitespace collapsed; six equal ones are a loop.
fn find_sentence_repeat(t: &str) -> Option<LoopReport> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for raw in t.split(['.', '!', '?', '\n']) {
        let sentence = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if len16(&sentence) < SENTENCE_MIN_CHARS {
            continue;
        }
        let slot = counts.entry(sentence).or_insert(0);
        *slot += 1;
        if *slot >= SENTENCE_REPEATS {
            return Some(LoopReport::Sentence { count: *slot });
        }
    }
    None
}

#[expect(
    clippy::cast_precision_loss,
    reason = "JavaScript numbers are f64 here; the counts and times involved stay far below 2^53, where f64 is exact"
)]
fn find_low_ngram_ratio(t: &str, min_ratio: f64) -> Option<LoopReport> {
    let units: Vec<u16> = t.encode_utf16().collect();
    if units.len() < NGRAM_WINDOW {
        return None;
    }
    let window = String::from_utf16_lossy(last_units(&units, NGRAM_WINDOW)).to_lowercase();
    let words: Vec<&str> = window.split_whitespace().collect();
    if words.len() < NGRAM_SIZE {
        return None;
    }
    let total = words.len() - NGRAM_SIZE + 1;
    let seen: HashSet<String> = words.windows(NGRAM_SIZE).map(|w| w.join(" ")).collect();
    let ratio = seen.len() as f64 / total as f64;
    (ratio < min_ratio).then_some(LoopReport::Ngram { ratio })
}

/// Feeds thinking chunks and runs `detect_loop` at most once per `every` new units.
pub(crate) struct LoopWatch {
    every: f64,
    unique_ngram_ratio: f64,
    tail: Vec<u16>,
    seen: u64,
    checked_at: u64,
}

impl LoopWatch {
    /// A watch that checks every `every` units with the given n-gram threshold.
    pub(crate) fn new(every: f64, unique_ngram_ratio: f64) -> Self {
        Self {
            every,
            unique_ngram_ratio,
            tail: Vec::new(),
            seen: 0,
            checked_at: 0,
        }
    }

    /// Adds `chunk`. Returns the report when a check at this point finds a loop.
    #[expect(
        clippy::cast_precision_loss,
        reason = "JavaScript numbers are f64 here; the counts and times involved stay far below 2^53, where f64 is exact"
    )]
    pub(crate) fn push(&mut self, chunk: &str) -> Option<LoopReport> {
        if chunk.is_empty() {
            return None;
        }
        self.tail.extend(chunk.encode_utf16());
        self.seen += len16(chunk) as u64;
        if self.tail.len() > 2 * TAIL_CHARS {
            let keep = self.tail.len() - TAIL_CHARS;
            self.tail.drain(..keep);
        }
        if ((self.seen - self.checked_at) as f64) < self.every {
            return None;
        }
        self.checked_at = self.seen;
        detect_loop(&self.tail, self.unique_ngram_ratio)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn prose(n: usize) -> String {
        use std::fmt::Write as _;
        // Distinct words from a fixed generator, no repeated sentence.
        let mut state: u64 = 7;
        let mut out = String::new();
        while out.len() < n {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let _ = write!(out, "w{} ", (state >> 33) % 100_000);
        }
        out
    }

    #[test]
    fn a_block_repeated_four_times_at_the_tail_is_a_loop() {
        let line = "the same thinking line that keeps coming back again and again ";
        let text = format!("{}{}", prose(1000), line.repeat(4));
        assert!(matches!(
            detect_loop(&units(&text), 0.3),
            Some(LoopReport::Block { .. })
        ));
    }

    #[test]
    fn the_same_sentence_six_times_in_the_window_is_a_loop() {
        let text = "Maybe the cached value is stale here. ".repeat(6);
        assert_eq!(detect_loop(&units(&text), 0.3), Some(LoopReport::Sentence { count: 6 }));
    }

    #[test]
    fn low_ngram_variety_is_reported_with_its_ratio() {
        let mut state: u64 = 5;
        let mut text = String::new();
        while text.len() < 3500 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            text.push_str(if (state >> 40) & 1 == 1 { "wait " } else { "no " });
        }
        assert!(matches!(
            detect_loop(&units(&text), 0.3),
            Some(LoopReport::Ngram { .. })
        ));
        assert_eq!(detect_loop(&units(&text), 0.0), None);
    }

    #[test]
    fn distinct_prose_is_not_a_loop() {
        assert_eq!(detect_loop(&units(&prose(5000)), 0.3), None);
    }

    #[test]
    fn describe_names_the_block_period_and_the_cycle_length() {
        assert_eq!(
            describe_loop(&LoopReport::Block { period: 46 }),
            "a 46-character block repeats at the end"
        );
        let cycle = RepeatFinding::Cycle {
            text: "a. | b. | c.".to_string(),
            count: 3,
        };
        assert_eq!(
            describe_loop(&LoopReport::Repeat(cycle)),
            "a cycle of 3 sentences repeats 3 times at the end"
        );
        assert_eq!(
            describe_loop(&LoopReport::Ngram { ratio: 0.2 }),
            "low word 5-gram variety (20% unique)"
        );
    }

    #[test]
    fn the_watch_checks_only_after_enough_new_units() {
        let text = "Maybe the cached value is stale here. ".repeat(6);
        let mut watch = LoopWatch::new(1000.0, 0.3);
        assert_eq!(watch.push(&text), None);
        let mut watch = LoopWatch::new(10.0, 0.3);
        assert_eq!(watch.push(&text), Some(LoopReport::Sentence { count: 6 }));
    }

    #[test]
    fn a_sentence_of_the_minimum_length_counts_and_a_shorter_one_does_not() {
        let long = "y".repeat(SENTENCE_MIN_CHARS);
        assert_eq!(
            find_sentence_repeat(&format!("{long}. ").repeat(6)),
            Some(LoopReport::Sentence { count: 6 })
        );
        let short = "y".repeat(SENTENCE_MIN_CHARS - 1);
        assert_eq!(find_sentence_repeat(&format!("{short}. ").repeat(6)), None);
    }

    #[test]
    fn the_ngram_rule_needs_a_full_window_and_reports_its_exact_ratio() {
        let pattern = "a b c d e f ";
        let full = pattern.repeat(250);
        assert_eq!(full.encode_utf16().count(), NGRAM_WINDOW);
        // 1500 words, 1496 five-grams, six of them distinct.
        let Some(LoopReport::Ngram { ratio }) = find_low_ngram_ratio(&full, 0.5) else {
            panic!("a full window with six distinct 5-grams is a low ratio");
        };
        assert!((ratio - 6.0 / 1496.0).abs() < 1e-12, "{ratio}");
        assert_eq!(
            find_low_ngram_ratio(&pattern.repeat(249), 0.5),
            None,
            "no full window yet"
        );
        assert_eq!(
            find_low_ngram_ratio(&full, 6.0 / 1496.0),
            None,
            "a ratio equal to the threshold is no loop"
        );
    }

    #[test]
    fn a_check_runs_after_exactly_one_interval_and_not_before() {
        let loop_text = "Maybe the cached value is stale here. ".repeat(6);
        let mut watch = LoopWatch::new(228.0, 0.3);
        assert_eq!(watch.push(&loop_text), Some(LoopReport::Sentence { count: 6 }));
        let mut watch = LoopWatch::new(1000.0, 0.3);
        assert_eq!(watch.push(&prose(1500)), None);
        assert_eq!(watch.push(&loop_text), None, "only 228 new units since the last check");
    }

    #[test]
    fn a_long_feed_keeps_its_newest_units_for_the_next_check() {
        let mut watch = LoopWatch::new(1.0, 0.3);
        for _ in 0..3 {
            assert_eq!(watch.push(&prose(5000)), None);
        }
        let loop_text = "Maybe the cached value is stale here. ".repeat(6);
        assert!(watch.push(&loop_text).is_some(), "the newest units still show the loop");
    }
}
