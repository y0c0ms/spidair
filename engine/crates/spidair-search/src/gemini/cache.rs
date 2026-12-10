//! Answer cache: normalized question -> answer, with a time to live and a size cap.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::Answer;

/// How long a cached answer stays valid.
pub(crate) const TTL: Duration = Duration::from_secs(30 * 60);
/// Most answers kept; the oldest goes first.
pub(crate) const CAP: usize = 200;

/// The cache key for `question`: lower case, whitespace collapsed, trailing `?`/`.`/`!` dropped.
pub(crate) fn normalize(question: &str) -> String {
    let joined = question.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.trim_end_matches(['?', '.', '!', ' ']).to_lowercase()
}

/// Recent answers by normalized question.
#[derive(Debug)]
pub(crate) struct Cache {
    ttl: Duration,
    cap: usize,
    map: HashMap<String, (Instant, Answer)>,
}

impl Cache {
    pub(crate) fn new(ttl: Duration, cap: usize) -> Self {
        Self {
            ttl,
            cap,
            map: HashMap::new(),
        }
    }

    /// The answer for `key` if it is younger than the TTL at `now`, marked `cached`.
    pub(crate) fn get(&mut self, key: &str, now: Instant) -> Option<Answer> {
        let (at, answer) = self.map.get(key)?;
        if now.saturating_duration_since(*at) >= self.ttl {
            self.map.remove(key);
            return None;
        }
        Some(Answer {
            cached: true,
            ..answer.clone()
        })
    }

    /// Stores `answer` under `key` at `now`, dropping expired entries and then the oldest when full.
    pub(crate) fn put(&mut self, key: String, answer: Answer, now: Instant) {
        if self.map.len() >= self.cap && !self.map.contains_key(&key) {
            let ttl = self.ttl;
            self.map.retain(|_, (at, _)| now.saturating_duration_since(*at) < ttl);
            if self.map.len() >= self.cap {
                let oldest = self.map.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone());
                self.map.remove(&oldest.unwrap_or_default());
            }
        }
        self.map.insert(key, (now, answer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> Answer {
        Answer {
            text: text.into(),
            sources: Vec::new(),
            secs: 5.0,
            cached: false,
        }
    }

    #[test]
    fn normalize_collapses_case_space_and_end_punctuation() {
        assert_eq!(normalize("  What is   Rust?? "), "what is rust");
        assert_eq!(normalize("Tokio\tvs\nasync-std."), "tokio vs async-std");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn hit_is_marked_cached_and_expires_after_ttl() {
        let t0 = Instant::now();
        let mut c = Cache::new(Duration::from_secs(10), 5);
        c.put("q".into(), answer("a"), t0);
        let hit = c.get("q", t0 + Duration::from_secs(9)).unwrap();
        assert!(hit.cached);
        assert_eq!(hit.text, "a");
        assert_eq!(c.get("q", t0 + Duration::from_secs(10)), None);
        assert_eq!(c.get("q", t0), None, "expired entry was removed");
        assert_eq!(c.get("other", t0), None);
    }

    #[test]
    fn full_cache_drops_expired_then_oldest() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut c = Cache::new(s(100), 3);
        c.put("a".into(), answer("a"), t0);
        c.put("b".into(), answer("b"), t0 + s(1));
        c.put("c".into(), answer("c"), t0 + s(2));
        c.put("d".into(), answer("d"), t0 + s(3));
        assert_eq!(c.get("a", t0 + s(4)), None, "oldest evicted");
        assert!(c.get("b", t0 + s(4)).is_some());
        // Replacing an existing key evicts nothing.
        c.put("d".into(), answer("d2"), t0 + s(5));
        assert!(c.get("b", t0 + s(5)).is_some());
        assert_eq!(c.get("d", t0 + s(5)).unwrap().text, "d2");
        // Expired entries go first: b and c expire, d stays.
        c.put("e".into(), answer("e"), t0 + s(102));
        assert!(c.get("d", t0 + s(102)).is_some());
        assert!(c.get("e", t0 + s(102)).is_some());
        assert_eq!(c.map.len(), 2);
    }
}
