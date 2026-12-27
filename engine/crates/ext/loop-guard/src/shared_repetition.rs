//! Module `shared_repetition` of `loop-guard`: port of `extensions/_shared/repetition.ts`.
//!
//! Sentence rules over the last 40 sentences of at least 25 characters, a chunk rule over prose only (code blocks and
//! table rows are dropped by `ProseFilter`), and `TextLoopWatch`, which checks the streamed text every 500 characters.
//! Lengths and offsets are UTF-16 code units, as in the source: the prose is kept as UTF-16 for the chunk rule.

use std::collections::{HashMap, HashSet};

use crate::js::{collapse_spaces, from_units, is_js_space, len16, trim_start};

/// Sentences shorter than this (UTF-16 units, after whitespace collapse) are not counted.
pub const SENTENCE_MIN_CHARS: usize = 25;
/// The sentence window: the last this many counted sentences.
pub const SENTENCE_WINDOW: usize = 40;
/// Repeats of one sentence in the window that make a loop.
pub const SENTENCE_REPEATS: u64 = 4;
/// The shortest sentence cycle.
pub const CYCLE_MIN_LEN: usize = 2;
/// The longest sentence cycle.
pub const CYCLE_MAX_LEN: usize = 4;
/// Repeats of a sentence cycle at the end that make a loop.
pub const CYCLE_REPEATS: usize = 3;
/// Characters in one chunk of prose.
pub const CHUNK_CHARS: usize = 50;
/// Occurrences of one chunk that make a loop.
pub const CHUNK_REPEATS: u64 = 10;
/// The largest average gap (characters) between the last occurrences of a chunk.
pub const CHUNK_MAX_AVG_GAP: usize = 5 * CHUNK_CHARS;
/// A chunk needs this many letters or digits to count (rules and dividers do not).
const CHUNK_MIN_WORD_CHARS: usize = 10;
/// The prose kept for checks (UTF-16 units).
pub const TEXT_TAIL_CHARS: usize = 6000;
/// A check runs after this many kept characters.
pub const TEXT_CHECK_EVERY: usize = 500;

/// A repeat found at the end of a text. `kind` is `sentence`, `cycle` or `chunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepeatFinding {
    /// `sentence`, `cycle` or `chunk`.
    pub kind: &'static str,
    /// The repeated sentence, the cycle's sentences joined by " | ", or the repeated chunk.
    pub text: String,
    /// The sentence count in the window, the cycle repeats, or the chunk occurrences.
    pub count: u64,
}

/// Splits like `text.split(/(?<=[.!?])\s+|\n+/)`: after a sentence mark and its whitespace run, or at a newline run.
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
        let end = if is_js_space(c) && after_mark {
            run_end(&chars, i, is_js_space)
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

/// Complete sentences of at least `SENTENCE_MIN_CHARS` characters. A last piece with no end mark yet is still
/// streaming, so it is left out.
pub fn split_sentences(text: &str) -> Vec<String> {
    let mut pieces = split_pieces(text);
    let ends_ok = text
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '.' | '!' | '?') || is_js_space(c));
    if !ends_ok {
        pieces.pop();
    }
    pieces
        .into_iter()
        .map(collapse_spaces)
        .filter(|s| len16(s) >= SENTENCE_MIN_CHARS)
        .collect()
}

/// A cycle of one repeated sentence is a sentence repeat, which the sentence rule reports.
fn is_cycle(keys: &[String], len: usize) -> bool {
    let first: HashSet<&String> = keys[..len].iter().collect();
    if first.len() < 2 {
        return false;
    }
    (0..keys.len().saturating_sub(len)).all(|i| keys[i] == keys[i + len])
}

/// The sentence rules over the window at the end of `text`: a cycle of 2..=4 sentences that repeats 3 times at the
/// end, else the last sentence appearing `repeats` times. A finding must end the text (it is current).
pub fn find_sentence_loop(text: &str, repeats: u64) -> Option<RepeatFinding> {
    let all = split_sentences(text);
    let sentences = &all[all.len().saturating_sub(SENTENCE_WINDOW)..];
    let keys: Vec<String> = sentences.iter().map(|s| s.to_lowercase()).collect();
    for len in CYCLE_MIN_LEN..=CYCLE_MAX_LEN {
        let span = CYCLE_REPEATS * len;
        if keys.len() < span {
            break;
        }
        if is_cycle(&keys[keys.len() - span..], len) {
            return Some(RepeatFinding {
                kind: "cycle",
                text: sentences[sentences.len() - len..].join(" | "),
                count: CYCLE_REPEATS as u64,
            });
        }
    }
    let last = keys.last()?;
    let count = keys.iter().filter(|k| *k == last).count() as u64;
    (count >= repeats).then(|| RepeatFinding {
        kind: "sentence",
        text: sentences[sentences.len() - 1].clone(),
        count,
    })
}

/// A chunk needs at least `CHUNK_MIN_WORD_CHARS` ASCII letters or digits.
fn has_words(chunk: &[u16]) -> bool {
    chunk
        .iter()
        .filter(|u| u8::try_from(**u).is_ok_and(|b| b.is_ascii_alphanumeric()))
        .count()
        >= CHUNK_MIN_WORD_CHARS
}

/// The chunk rule over `prose` (UTF-16). The first chunk, in order of first appearance, whose last `repeats`
/// occurrences are close together and not spread over many different stretches of text is the finding.
pub fn find_chunk_loop(prose: &[u16], repeats: u64) -> Option<RepeatFinding> {
    let mut index: HashMap<&[u16], usize> = HashMap::new();
    let mut starts: Vec<(&[u16], Vec<usize>)> = Vec::new();
    for at in 0..prose.len().saturating_sub(CHUNK_CHARS - 1) {
        let chunk = &prose[at..at + CHUNK_CHARS];
        if !has_words(chunk) {
            continue;
        }
        if let Some(&slot) = index.get(chunk) {
            starts[slot].1.push(at);
        } else {
            index.insert(chunk, starts.len());
            starts.push((chunk, vec![at]));
        }
    }
    let repeats_len = usize::try_from(repeats).unwrap_or(usize::MAX);
    for (chunk, occurrences) in &starts {
        if occurrences.len() < repeats_len || repeats_len == 0 {
            continue;
        }
        if let Some(finding) = chunk_finding(prose, chunk, occurrences, repeats, repeats_len) {
            return Some(finding);
        }
    }
    None
}

fn chunk_finding(
    prose: &[u16],
    chunk: &[u16],
    occurrences: &[usize],
    repeats: u64,
    repeats_len: usize,
) -> Option<RepeatFinding> {
    let recent = &occurrences[occurrences.len() - repeats_len..];
    let last = *recent.last()?;
    // The average gap is (last - first) / repeats: compared without division, which is exact for whole numbers.
    if last - recent[0] > CHUNK_MAX_AVG_GAP.saturating_mul(repeats_len) {
        return None;
    }
    if prose.len() - last > CHUNK_MAX_AVG_GAP + CHUNK_CHARS {
        return None;
    }
    let stretches: HashSet<&[u16]> = recent.windows(2).map(|w| &prose[w[0]..w[1]]).collect();
    (2 * stretches.len() as u64 <= repeats).then(|| RepeatFinding {
        kind: "chunk",
        text: from_units(chunk),
        count: occurrences.len() as u64,
    })
}

/// Where the prose filter is within a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Line {
    #[default]
    Undecided,
    Keep,
    Skip,
}

/// Keeps the prose of a streamed text and drops fenced code blocks and table rows. A line is decided by its first three
/// non-space characters (or its newline), so a long line streams through without waiting for its end.
#[derive(Debug, Default)]
pub struct ProseFilter {
    in_fence: bool,
    line: Line,
    head: String,
}

impl ProseFilter {
    /// Returns the kept part of `delta`.
    pub fn push(&mut self, delta: &str) -> String {
        let mut out = String::new();
        for c in delta.chars() {
            if self.consume_decided(c, &mut out) {
                continue;
            }
            self.head.push(c);
            if c != '\n' && len16(trim_start(&self.head)) < 3 {
                continue;
            }
            let keep = self.decide();
            if keep {
                out.push_str(&self.head);
            }
            self.line = match (c == '\n', keep) {
                (true, _) => Line::Undecided,
                (false, true) => Line::Keep,
                (false, false) => Line::Skip,
            };
            self.head.clear();
        }
        out
    }

    /// A character of a line already decided: kept, skipped, or (undecided) left for `push`. True when it was consumed.
    fn consume_decided(&mut self, c: char, out: &mut String) -> bool {
        match self.line {
            Line::Undecided => return false,
            Line::Skip => {
                if c == '\n' {
                    self.line = Line::Undecided;
                }
            }
            Line::Keep => {
                out.push(c);
                if c == '\n' {
                    self.line = Line::Undecided;
                }
            }
        }
        true
    }

    fn decide(&mut self) -> bool {
        let t = trim_start(&self.head);
        if self.in_fence {
            if t.starts_with("```") {
                self.in_fence = false;
            }
            return false;
        }
        if t.starts_with("```") {
            self.in_fence = true;
            return false;
        }
        !t.starts_with('|')
    }
}

/// One streamed text. `push` returns a finding when the kept prose, at a check, ends in a repeat.
#[derive(Debug, Default)]
pub struct TextLoopWatch {
    filter: ProseFilter,
    prose: Vec<u16>,
    since_check: usize,
}

impl TextLoopWatch {
    /// Feeds one streamed delta. `chunk_repeats` and `sentence_repeats` are the rule thresholds.
    pub fn push(&mut self, delta: &str, chunk_repeats: u64, sentence_repeats: u64) -> Option<RepeatFinding> {
        let kept = self.filter.push(delta);
        if kept.is_empty() {
            return None;
        }
        self.prose.extend(kept.encode_utf16());
        if self.prose.len() > 2 * TEXT_TAIL_CHARS {
            let cut = self.prose.len() - TEXT_TAIL_CHARS;
            self.prose.drain(..cut);
        }
        self.since_check += len16(&kept);
        if self.since_check < TEXT_CHECK_EVERY {
            return None;
        }
        self.since_check = 0;
        let tail = &self.prose[self.prose.len().saturating_sub(TEXT_TAIL_CHARS)..];
        find_sentence_loop(&from_units(tail), sentence_repeats).or_else(|| find_chunk_loop(tail, chunk_repeats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn sentences_split_after_marks_and_at_newlines() {
        let text = "The first sentence is long enough.  The second one is also long.\n\nThird line is long enough too.\nTail piece without an end";
        let found = split_sentences(text);
        assert_eq!(
            found,
            vec![
                "The first sentence is long enough.",
                "The second one is also long.",
                "Third line is long enough too."
            ]
        );
        // A text that ends in a mark keeps its last piece.
        assert_eq!(split_sentences("A sentence that is long enough here.").len(), 1);
        assert_eq!(split_sentences(""), Vec::<String>::new());
        // Short pieces are dropped.
        assert_eq!(split_sentences("Too short. Also short."), Vec::<String>::new());
    }

    #[test]
    fn a_repeated_sentence_is_a_loop_only_when_it_ends_the_text() {
        let line = "I will check the file again and again now. ";
        let looping = line.repeat(4);
        let found = find_sentence_loop(&looping, SENTENCE_REPEATS).expect("repeats");
        assert_eq!(found.kind, "sentence");
        assert_eq!(found.count, 4);
        assert!(found.text.starts_with("I will check"));
        // The repeat has stopped: the last sentence is different.
        let stopped = format!("{looping}Now a different closing sentence follows here.");
        assert!(find_sentence_loop(&stopped, SENTENCE_REPEATS).is_none());
        assert!(find_sentence_loop("", SENTENCE_REPEATS).is_none());
    }

    #[test]
    fn a_sentence_cycle_repeats_three_times_at_the_end() {
        let a = "First step is to read the whole file carefully. ";
        let b = "Second step is to edit the parser function now. ";
        let found = find_sentence_loop(&format!("{a}{b}{a}{b}{a}{b}"), 99).expect("cycle");
        assert_eq!(found.kind, "cycle");
        assert_eq!(found.count, 3);
        assert_eq!(found.text.split(" | ").count(), 2);
        // Two sentences in a row that are the same do not form a cycle (the sentence rule decides).
        let same = "Only this sentence repeats here, again. ".repeat(2);
        assert!(find_sentence_loop(&same, 99).is_none());
        // A cycle that is only the window's tail cut short: fewer sentences than the span.
        assert!(find_sentence_loop(&format!("{a}{b}"), 99).is_none());
    }

    #[test]
    fn chunk_loop_needs_close_occurrences_and_few_stretches() {
        let chunk_text = "abcdefgh ijklmnop qrstuvwx yz0123456789 ";
        assert!(chunk_text.len() >= 40);
        let looping = chunk_text.repeat(12);
        let prose = units(&looping);
        let found = find_chunk_loop(&prose, CHUNK_REPEATS).expect("chunk loop");
        assert_eq!(found.kind, "chunk");
        assert!(found.count >= 10);
        // Ten occurrences spread over a long text are not close enough: the filler has no letters or digits, so only
        // the steady line can count, and its occurrences are about 460 characters apart.
        let line = "Here is one fixed line of prose that keeps coming back again.";
        let spread = format!("{line}{}", "-".repeat(400)).repeat(10);
        assert!(find_chunk_loop(&units(&spread), CHUNK_REPEATS).is_none());
        // Too few occurrences.
        assert!(find_chunk_loop(&units(&chunk_text.repeat(3)), CHUNK_REPEATS).is_none());
        // A chunk without enough letters or digits (rules, dividers) is not counted.
        assert!(find_chunk_loop(&units(&"=-=-".repeat(40)), CHUNK_REPEATS).is_none());
        // A chunk too short to exist has no occurrences at all.
        assert!(find_chunk_loop(&units("short"), CHUNK_REPEATS).is_none());
    }

    #[test]
    fn a_chunk_repeat_that_stopped_long_ago_is_not_a_loop() {
        // Twelve occurrences close together, then 400 characters with no letters or digits: the repeat is over.
        let chunk_text = "abcdefgh ijklmnop qrstuvwx yz0123456789 ";
        let text = format!("{}{}", chunk_text.repeat(12), "-".repeat(400));
        assert!(find_chunk_loop(&units(&text), CHUNK_REPEATS).is_none());
    }

    #[test]
    fn chunk_loop_skips_a_chunk_whose_stretches_are_all_different() {
        use std::fmt::Write as _;
        // Ten occurrences, each followed by different text: the stretches between them are all distinct.
        let mut text = String::new();
        for i in 0..10 {
            text.push_str("A shared prefix of the list item that stays the same ");
            write!(text, "distinct item {i} with its own words here ").expect("text");
        }
        assert!(find_chunk_loop(&units(&text), CHUNK_REPEATS).is_none());
        // Repeats 0 is never a loop (the config keeps the thresholds at 1 or more).
        assert!(find_chunk_loop(&units(&text), 0).is_none());
    }

    #[test]
    fn a_blank_line_is_decided_by_its_newline() {
        let mut filter = ProseFilter::default();
        assert_eq!(filter.push("\nab\n"), "\nab\n");
        assert_eq!(filter.push("| x |\n"), "");
    }

    #[test]
    fn prose_filter_drops_fences_and_table_rows() {
        let mut filter = ProseFilter::default();
        let kept =
            filter.push("Intro line of prose.\n```rust\nlet x = 1;\n```\n| a | b |\n| c | d |\nAfter the table.\n");
        assert_eq!(kept, "Intro line of prose.\nAfter the table.\n");
        // A line split across deltas is decided once its first three characters are in.
        let mut filter = ProseFilter::default();
        let mut out = String::new();
        for part in ["| ", "a | b |\n", "text kept", " here\n"] {
            out.push_str(&filter.push(part));
        }
        assert_eq!(out, "text kept here\n");
        // Leading spaces before a fence still count as a fence.
        let mut filter = ProseFilter::default();
        assert_eq!(filter.push("   ```\ncode\n   ```\nok ok ok\n"), "ok ok ok\n");
    }

    #[test]
    fn text_watch_checks_every_500_kept_characters() {
        let line = "The model keeps saying the same sentence over and over again. ";
        let mut watch = TextLoopWatch::default();
        let mut found = None;
        for _ in 0..40 {
            if let Some(f) = watch.push(line, CHUNK_REPEATS, SENTENCE_REPEATS) {
                found = Some(f);
                break;
            }
        }
        let found = found.expect("the text loop is found at a check");
        assert_eq!(found.kind, "sentence");
        // Between checks nothing is reported, even text that holds a loop: four lines are 248 characters, under 500.
        let mut quiet = TextLoopWatch::default();
        assert!(quiet.push(&line.repeat(4), CHUNK_REPEATS, SENTENCE_REPEATS).is_none());
        // Five more pass 500, and the check finds it.
        assert!(quiet.push(&line.repeat(5), CHUNK_REPEATS, SENTENCE_REPEATS).is_some());
        // An empty delta and a table row keep nothing.
        let mut quiet = TextLoopWatch::default();
        assert!(quiet.push("", CHUNK_REPEATS, SENTENCE_REPEATS).is_none());
        assert!(
            quiet
                .push("| table row only |\n", CHUNK_REPEATS, SENTENCE_REPEATS)
                .is_none()
        );
    }

    #[test]
    fn text_watch_keeps_only_the_tail() {
        let mut watch = TextLoopWatch::default();
        let filler = "x".repeat(400);
        for _ in 0..40 {
            let _ = watch.push(&format!("{filler}\n"), CHUNK_REPEATS, SENTENCE_REPEATS);
        }
        assert!(watch.prose.len() <= 2 * TEXT_TAIL_CHARS);
    }

    #[test]
    fn is_cycle_rejects_a_single_repeated_key_and_short_spans() {
        let one: Vec<String> = ["a", "a", "a"].iter().copied().map(String::from).collect();
        assert!(!is_cycle(&one, 2));
        let two: Vec<String> = ["a", "b", "a", "b", "a", "b"]
            .iter()
            .copied()
            .map(String::from)
            .collect();
        assert!(is_cycle(&two, 2));
        let broken: Vec<String> = ["a", "b", "a", "c", "a", "b"]
            .iter()
            .copied()
            .map(String::from)
            .collect();
        assert!(!is_cycle(&broken, 2));
    }
}
