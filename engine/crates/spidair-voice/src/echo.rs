//! The echo matcher: the agent's own speech is not the user's (VM-56, F6, F20). A capture is the agent's echo when at least 60% of
//! its words appear in the last 2 s of spoken text and it opened within 2 s of playback ending. The matcher uses the spoken
//! text, not the audio (design 5.4). Used on a capture's words by the turn, and on a question's text (F20).

use std::collections::{HashMap, VecDeque};
use std::ops::Range;

/// The spoken text the matcher looks back over (VM-56: the last 2 s).
pub const WINDOW_MS: u64 = 2_000;
/// The share of the captured words that must appear in the spoken text (VM-56: 60%).
pub const SHARE_MIN: f64 = 0.6;
/// A capture opened later than this after playback ended is not echo (VM-56: 2 s).
pub const OPEN_AFTER_END_MS: u64 = 2_000;

/// The words of a text, lower case, punctuation removed.
#[must_use]
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The spoken text, with the time each sentence ended on the caller's clock.
#[derive(Debug, Default)]
pub struct SpokenTail {
    entries: VecDeque<(u64, Vec<String>)>,
}

impl SpokenTail {
    /// Nothing spoken yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A sentence was spoken and ended at `ended_ms`. Text older than the window is dropped.
    pub fn record(&mut self, ended_ms: u64, text: &str) {
        self.entries.push_back((ended_ms, words(text)));
        while self
            .entries
            .front()
            .is_some_and(|(at, _)| at.saturating_add(WINDOW_MS) < ended_ms)
        {
            self.entries.pop_front();
        }
    }

    /// The words spoken within the window before `now_ms` (inclusive at both ends).
    #[must_use]
    pub fn window(&self, now_ms: u64) -> Vec<String> {
        let from = now_ms.saturating_sub(WINDOW_MS);
        self.entries
            .iter()
            .filter(|(at, _)| *at >= from && *at <= now_ms)
            .flat_map(|(_, words)| words.iter().cloned())
            .collect()
    }
}

/// The captured words found in the spoken words, and the captured word count. Each spoken word counts once.
fn matched(captured: &str, spoken: &[String]) -> (usize, usize) {
    let cap = words(captured);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for word in spoken {
        *counts.entry(word.as_str()).or_insert(0) += 1;
    }
    let mut hits = 0;
    for word in &cap {
        if let Some(count) = counts.get_mut(word.as_str())
            && *count > 0
        {
            *count -= 1;
            hits += 1;
        }
    }
    (hits, cap.len())
}

/// The share of the captured words found in the spoken words (0 for an empty capture).
#[must_use]
#[expect(clippy::cast_precision_loss, reason = "word counts of a few words, far below 2^52")]
pub fn share(captured: &str, spoken: &[String]) -> f64 {
    match matched(captured, spoken) {
        (_, 0) => 0.0,
        (hits, total) => hits as f64 / total as f64,
    }
}

/// Whether a capture opened at `opened_ms` is the agent's echo: at least 60% of its words in the last 2 s of spoken text,
/// and opened within 2 s of playback ending (`None` while it still plays). The share is compared in whole words, so 60% is
/// exactly 3 of 5.
#[must_use]
pub fn is_echo(captured: &str, tail: &SpokenTail, opened_ms: u64, playback_end_ms: Option<u64>) -> bool {
    if let Some(end) = playback_end_ms
        && opened_ms > end.saturating_add(OPEN_AFTER_END_MS)
    {
        return false;
    }
    let (hits, total) = matched(captured, &tail.window(opened_ms));
    total > 0 && hits * 5 >= total * 3
}

/// This many words in a row that were played too are no coincidence.
const RUN_MIN: usize = 3;
/// Two pieces of text are the same words, one of them misheard, from this similarity of their letters on.
const MISHEARD: f64 = 0.5;

/// What the user said of `heard` while the machine played `played` (the words of a podcast in the same time): the rest,
/// or an empty text when all of it was played. A piece between two played ones that sounds like what was played there is
/// the same, misheard; two or more words that do not are his.
#[must_use]
pub fn without_played(heard: &str, played: &str) -> String {
    let (heard_words, played) = (words(heard), words(played));
    let run_min = RUN_MIN.min(heard_words.len()).max(1);
    // The words that are his, as ranges.
    let mut his = Vec::new();
    let (mut from, mut played_from) = (0, 0);
    let mut skip = 0;
    for at in 0..heard_words.len() {
        if at < skip {
            continue;
        }
        let (length, start) = longest_run(&heard_words[at..], &played);
        if length < run_min {
            continue;
        }
        let between = played.get(played_from..start).unwrap_or(&[]);
        // As many words were played there: a word or two of it was misheard.
        let misheard =
            from > 0 && at - from <= RUN_MIN && !between.is_empty() && between.len().abs_diff(at - from) <= 1;
        his.extend(own(&heard_words, from..at, between).filter(|_| !misheard));
        skip = at + length;
        (from, played_from) = (skip, start + length);
    }
    if from == 0 {
        return heard.trim().to_owned();
    }
    let end = (played_from + heard_words.len() - from).min(played.len());
    his.extend(own(&heard_words, from..heard_words.len(), &played[played_from..end]));
    let mut word = 0;
    let kept = heard.split_whitespace().filter(|token| {
        let first = word;
        word += words(token).len();
        his.iter().any(|range: &Range<usize>| range.contains(&first))
    });
    kept.collect::<Vec<_>>().join(" ")
}

/// The longest run of words `heard` starts with that is somewhere in `played`: its length and where.
fn longest_run(heard: &[String], played: &[String]) -> (usize, usize) {
    let run = |start: usize| heard.iter().zip(&played[start..]).take_while(|(a, b)| a == b).count();
    (0..played.len())
        .map(|start| (run(start), start))
        .max_by_key(|(length, start)| (*length, std::cmp::Reverse(*start)))
        .unwrap_or_default()
}

/// The words of `range` when they are the user's, and not `played` misheard.
fn own(heard: &[String], range: Range<usize>, played: &[String]) -> Option<Range<usize>> {
    let (said, played) = (heard[range.clone()].concat(), played.concat());
    let longest = said.chars().count().max(played.chars().count());
    let same = 1.0 - ratio(crate::answer::edit_distance(&said, &played), longest);
    (range.len() > 1 && same < MISHEARD).then_some(range)
}

fn ratio(part: usize, whole: usize) -> f64 {
    let count = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
    if whole == 0 { 0.0 } else { count(part) / count(whole) }
}
