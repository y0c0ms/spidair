//! When the operator was last at this terminal, for the host: a question about money is put to them while they are there,
//! and is not left waiting for them when they are not (see `money_question` in the `spidair` crate). A key, a paste, a click
//! and the wheel count. A line another program typed into the pane does not: programs have a way in that is not typing
//! (`spidair send`), but the older ones type, and their line starts with a known mark ([`is_program_notice`]).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The start of the lines programs type into the pane: the GitHub and agent bridges and the alarms.
const PROGRAM_NOTICE_PREFIXES: [&str; 3] = ["[gh-bridge]", "[agent-bridge]", "[wake]"];

/// Whether `text` is a line a program typed into the pane, not the operator's.
pub fn is_program_notice(text: &str) -> bool {
    let text = text.trim_start();
    PROGRAM_NOTICE_PREFIXES.iter().any(|prefix| text.starts_with(prefix))
}

/// The time of the operator's last input, shared by the app (which sees the input) and the host (which asks). Cheap to clone.
#[derive(Debug, Clone)]
pub struct Presence(Arc<Mutex<Seen>>);

#[derive(Debug, Clone, Copy)]
struct Seen {
    last: Instant,
    /// `last` as it was before the line being typed began: what counts again when the line turns out to be a program's.
    before_line: Instant,
    /// The last line was a program's: the Enter that may still follow its paste is that program's too.
    program_line: bool,
}

impl Default for Presence {
    /// Whoever starts the app is there.
    fn default() -> Self {
        let now = Instant::now();
        Self(Arc::new(Mutex::new(Seen {
            last: now,
            before_line: now,
            program_line: false,
        })))
    }
}

impl Presence {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How long nothing came from the operator, at `now`.
    pub fn idle(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.seen().last)
    }

    /// The operator did something at `now` that is no input of this terminal (they spoke).
    pub fn touch(&self, now: Instant) {
        self.seen().last = now;
    }

    /// Input came at `now`. `starts_line`: nothing was typed before it. `enter`: it is the Enter key.
    pub(super) fn input(&self, now: Instant, starts_line: bool, enter: bool) {
        let mut seen = self.seen();
        if std::mem::take(&mut seen.program_line) && enter {
            return;
        }
        if starts_line {
            seen.before_line = seen.last;
        }
        seen.last = now;
    }

    /// The line just typed or pasted was a program's: the operator was not seen since before it.
    pub(super) fn line_was_a_programs(&self) {
        let mut seen = self.seen();
        seen.last = seen.before_line;
        seen.program_line = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_mins(1);

    #[test]
    fn a_line_a_program_typed_leaves_the_operator_as_long_away_as_before_it() {
        let start = Instant::now();
        let presence = Presence::default();
        presence.input(start, true, false);
        let alarm = start + 10 * MIN;
        presence.input(alarm, true, false);
        presence.input(alarm, false, false);
        presence.input(alarm, false, true);
        assert_eq!(presence.idle(alarm), Duration::ZERO, "keys, until the line is known");
        presence.line_was_a_programs();
        assert_eq!(presence.idle(alarm), 10 * MIN);
        // The Enter behind a pasted line comes after the line was known; the next one is the operator's again.
        presence.input(alarm, true, true);
        assert_eq!(presence.idle(alarm), 10 * MIN);
        presence.input(alarm, true, true);
        assert_eq!(presence.idle(alarm), Duration::ZERO);
    }

    #[test]
    fn only_the_known_marks_make_a_program_notice() {
        for text in ["[wake] check: hello", " [gh-bridge] 2 new", "[agent-bridge] 1 new"] {
            assert!(is_program_notice(text), "{text}");
        }
        for text in ["wake me at nine", "[x] done", "what does [wake] do?", ""] {
            assert!(!is_program_notice(text), "{text}");
        }
    }

    #[test]
    fn spoken_words_are_the_operator_too() {
        let start = Instant::now();
        let presence = Presence::default();
        presence.input(start, true, false);
        presence.touch(start + MIN);
        assert_eq!(presence.idle(start + 3 * MIN), 2 * MIN);
    }
}
