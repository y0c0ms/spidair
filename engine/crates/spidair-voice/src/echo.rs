//! The echo matcher: the agent's own speech is not the user's (VM-56, F6, F20). A capture is the agent's echo when at least 60% of
//! its words appear in the last 2 s of spoken text and it opened within 2 s of playback ending. The matcher uses the spoken
//! text, not the audio (design 5.4). Used on a capture's words by the turn, and on a question's text (F20).

use std::collections::{HashMap, VecDeque};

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
