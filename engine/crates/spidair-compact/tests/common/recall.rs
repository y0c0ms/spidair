//! Recall test: can the index find an old user message again (VCC-COMPACTION.md, section 3, recall table)?
//!
//! Three queries per target message: its 3 rarest content words (session document frequency), the 2 most common
//! words of the session vocabulary it contains, and its 2 most frequent words. A hit is the target in the top 5.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::io;
use std::time::Instant;

use spidair_compact::RecallIndex;

use super::measure::words;
use super::session::{Kind, Session};

/// Target messages per session.
pub(crate) const TARGETS: usize = 128;
/// Hits counted.
pub(crate) const TOP: usize = 5;

/// Recall results of one session.
#[derive(Debug, Clone, Default)]
pub(crate) struct Recall {
    /// Targets queried.
    pub(crate) targets: usize,
    /// Hits by query kind: rare words, common session words, frequent message words.
    pub(crate) hits: [usize; 3],
    /// Search latency per query, ms.
    pub(crate) ms: Vec<f64>,
    /// Opening (building) the index, ms.
    pub(crate) open_ms: f64,
}

/// Up to [`TARGETS`] user messages before the last compaction, evenly spread, with at least 5 distinct words.
pub(crate) fn sample(session: &Session) -> Vec<usize> {
    let last = session
        .entries
        .iter()
        .rposition(|e| matches!(e.kind, Kind::Compaction { .. }))
        .unwrap_or(0);
    let old: Vec<usize> = (0..last)
        .filter(|&i| user(session, i).is_some_and(|t| query_words(t).len() >= 5))
        .collect();
    let take = old.len().min(TARGETS);
    (0..take).map(|k| old[k * old.len() / take]).collect()
}

fn user(session: &Session, i: usize) -> Option<&str> {
    match &session.entries[i].kind {
        Kind::Message { user, .. } => user.as_deref(),
        _ => None,
    }
}

/// Distinct plain words of a message with their count in it, first occurrence first.
fn query_words(text: &str) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for w in words(text).filter(|w| w.chars().all(char::is_alphanumeric)) {
        match out.iter_mut().find(|(x, _)| *x == w) {
            Some(e) => e.1 += 1,
            None => out.push((w, 1)),
        }
    }
    out
}

/// The three queries for a message.
pub(crate) fn queries(text: &str, df: &HashMap<String, u32>) -> [String; 3] {
    let ws = query_words(text);
    let freq = |w: &str| df.get(w).copied().unwrap_or(0);
    let pick = |mut v: Vec<&(String, usize)>, n: usize| {
        v.drain(..n.min(v.len()))
            .map(|(w, _)| w.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut rare: Vec<_> = ws.iter().collect();
    rare.sort_by_key(|(w, _)| freq(w));
    let mut common: Vec<_> = ws.iter().collect();
    common.sort_by_key(|(w, _)| Reverse(freq(w)));
    let mut frequent: Vec<_> = ws.iter().collect();
    frequent.sort_by_key(|(_, n)| Reverse(*n));
    [pick(rare, 3), pick(common, 2), pick(frequent, 2)]
}

/// Runs the queries for `targets` against the index of `session` (built next to the session file: use copies).
#[expect(clippy::cast_precision_loss, reason = "durations")]
pub(crate) fn run(session: &Session, targets: &[usize]) -> io::Result<Recall> {
    let start = Instant::now();
    let index = RecallIndex::open(&session.path)?;
    let mut r = Recall {
        open_ms: start.elapsed().as_micros() as f64 / 1000.0,
        ..Recall::default()
    };
    for &t in targets {
        let Some(text) = user(session, t) else { continue };
        r.targets += 1;
        for (k, q) in queries(text, &session.df).iter().enumerate() {
            let start = Instant::now();
            let hits = index.search(q, TOP);
            r.ms.push(start.elapsed().as_micros() as f64 / 1000.0);
            r.hits[k] += usize::from(hits.iter().any(|h| h.n == session.entries[t].refn));
        }
    }
    Ok(r)
}

impl Recall {
    pub(crate) fn merge(&mut self, o: &Recall) {
        self.targets += o.targets;
        (0..3).for_each(|i| self.hits[i] += o.hits[i]);
        self.ms.extend(&o.ms);
        self.open_ms += o.open_ms;
    }
}
