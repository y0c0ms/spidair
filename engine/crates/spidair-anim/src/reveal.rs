//! Smooth streaming text. Model output arrives in bursty deltas; the transcript shows a prefix that grows at a
//! steady rate. Each delta sets the rate so the backlog drains within [`CATCH_UP`] (fast when far behind, never
//! slower than [`MIN_RATE`]); [`StreamReveal::flush`] shows everything at once. Text is revealed by grapheme.
//! Pure time model: the caller passes `Instant`s and renders the prefix itself.

use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

use crate::count;

/// The backlog present when a delta arrives is fully shown this long after it.
pub const CATCH_UP: Duration = Duration::from_millis(200);
/// Slowest reveal rate, graphemes per second (a short backlog still shows promptly).
pub const MIN_RATE: f64 = 120.0;

/// Reveal state for one streaming text.
#[derive(Clone, Debug, Default)]
pub struct StreamReveal {
    text: String,
    /// Graphemes received.
    total: usize,
    /// Byte offset where the last grapheme starts (a later delta may extend it) and the graphemes before it.
    tail: (usize, usize),
    /// Graphemes shown (fractional between frames).
    shown: f64,
    /// Graphemes per second.
    rate: f64,
    last: Option<Instant>,
    /// A grapheme boundary at or before `tail`: (graphemes, byte offset), so `visible` walks only new text.
    cursor: (usize, usize),
}

impl StreamReveal {
    /// Nothing received yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a delta that arrived at `now`.
    pub fn push(&mut self, delta: &str, now: Instant) {
        self.advance(now);
        self.text.push_str(delta);
        let (start, before) = self.tail;
        let mut count = 0;
        for (i, _) in self.text[start..].grapheme_indices(true) {
            self.tail = (start + i, before + count);
            count += 1;
        }
        self.total = before + count;
        self.rate = MIN_RATE.max(self.backlog_f() / CATCH_UP.as_secs_f64());
    }

    /// Show everything received so far (end of stream, or the user scrolled to it).
    pub fn flush(&mut self) {
        self.shown = count(self.total);
    }

    /// Graphemes visible at `now`.
    pub fn visible_len(&mut self, now: Instant) -> usize {
        self.advance(now);
        self.shown_whole()
    }

    /// The visible prefix of the text at `now`.
    pub fn visible(&mut self, now: Instant) -> &str {
        let want = self.visible_len(now);
        let (mut g, mut b) = self.cursor;
        if want < g {
            (g, b) = (0, 0);
        }
        for (i, _) in self.text[b..].grapheme_indices(true).skip(want - g).take(1) {
            b += i;
            g = want;
        }
        if g < want {
            (g, b) = (want, self.text.len());
        }
        if b <= self.tail.0 {
            self.cursor = (g, b);
        }
        &self.text[..b]
    }

    /// Everything received.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Graphemes received but not yet shown (as of the last query).
    pub fn backlog(&self) -> usize {
        self.total - self.shown_whole()
    }

    /// `true` when everything received is shown (as of the last query): no more frames needed.
    pub fn is_caught_up(&self) -> bool {
        self.backlog() == 0
    }

    fn advance(&mut self, now: Instant) {
        if let Some(last) = self.last {
            let dt = now.saturating_duration_since(last).as_secs_f64();
            self.shown = (self.shown + self.rate * dt).min(count(self.total));
        }
        self.last = Some(now);
    }

    fn backlog_f(&self) -> f64 {
        count(self.total) - self.shown
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 <= shown <= total, a usize"
    )]
    fn shown_whole(&self) -> usize {
        self.shown.floor() as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn reveals_steadily_and_catches_up_within_the_window() {
        let t0 = Instant::now();
        let mut r = StreamReveal::new();
        assert_eq!(r.visible_len(t0), 0);
        let burst = "x".repeat(2000);
        r.push(&burst, t0);
        assert_eq!(r.visible_len(t0), 0);
        let half = r.visible_len(t0 + ms(100));
        assert!((900..=1100).contains(&half), "a big burst drains fast: {half}");
        assert_eq!(r.visible_len(t0 + CATCH_UP), 2000);
        assert!(r.is_caught_up());
        r.push("abc", t0 + ms(300));
        assert_eq!(r.backlog(), 3);
        let small = r.visible_len(t0 + ms(310));
        assert_eq!(small, 2001, "small backlogs use the minimum rate (120/s)");
        assert_eq!(r.visible_len(t0 + ms(330)), 2003);
    }

    #[test]
    fn steady_stream_stays_close_behind() {
        let t0 = Instant::now();
        let mut r = StreamReveal::new();
        let mut max_backlog = 0;
        for i in 0..100 {
            let now = t0 + ms(50 * i);
            r.push(&"y".repeat(40), now);
            max_backlog = max_backlog.max(40 * usize::try_from(i + 1).unwrap() - r.visible_len(now + ms(49)));
        }
        assert!(
            max_backlog <= 200,
            "lag stays within ~CATCH_UP of the input rate: {max_backlog}"
        );
    }

    #[test]
    fn flush_shows_everything() {
        let t0 = Instant::now();
        let mut r = StreamReveal::new();
        r.push("hello world", t0);
        r.flush();
        assert_eq!(r.visible(t0), "hello world");
        assert_eq!(r.text(), "hello world");
    }

    #[test]
    fn reveals_by_grapheme_across_split_deltas() {
        let t0 = Instant::now();
        let mut r = StreamReveal::new();
        r.push("ae", t0);
        r.push("\u{301}中👩", t0);
        r.push("\u{200D}👧!", t0);
        r.flush();
        assert_eq!(r.visible_len(t0), 5, "a, é, 中, family, !");
        let mut prefixes = vec![];
        let mut fresh = StreamReveal::new();
        fresh.push(r.text(), t0);
        for i in 0..6 {
            prefixes.push(fresh.visible(t0 + ms(9 * i)).to_string());
        }
        assert_eq!(
            prefixes,
            ["", "a", "ae\u{301}", "ae\u{301}中", "ae\u{301}中👩\u{200D}👧", r.text()]
        );
        assert_eq!(fresh.visible(t0), r.text(), "time never goes backwards");
    }
}
