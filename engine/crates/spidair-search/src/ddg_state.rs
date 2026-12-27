//! `DuckDuckGo` cooldown and request pacing, shared by every process of the agent through
//! `<agent_dir>/search/duckduckgo-cooldown.json` (as Node's `DuckDuckGoRateLimit`).
//!
//! The rules are a pure state machine that takes `now` (wall-clock epoch milliseconds, since `Instant` does not
//! survive a process) so tests inject the clock. The file is best effort: a missing or corrupt file is an empty
//! state, and a failed write is reported on stderr and otherwise ignored. A search never fails because of it.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use spidair_types::log_line;

/// First cooldown after a block; doubles with each further block (as Node's `cooldowns.mjs`).
const COOLDOWN_BASE_MS: u64 = 30 * 60 * 1000;
const COOLDOWN_MAX_MS: u64 = 2 * 60 * 60 * 1000;
/// Least time between two `DuckDuckGo` search starts.
const MIN_INTERVAL_MS: u64 = 10_000;
/// At most `MAX_STARTS` search starts in any `WINDOW_MS`.
const WINDOW_MS: u64 = 10 * 60 * 1000;
const MAX_STARTS: usize = 10;
/// A start that would have to wait longer than this fails fast instead.
const MAX_WAIT_MS: u64 = 15_000;
const FILE: &str = "duckduckgo-cooldown.json";

/// The persisted state. Missing fields are their defaults, so an older or partial file still reads.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    /// Blocks in a row; the next cooldown is `COOLDOWN_BASE_MS` doubled per extra block, capped.
    strikes: u32,
    /// `DuckDuckGo` is skipped until this instant (epoch ms), while it is in the future.
    blocked_until_ms: Option<u64>,
    /// Why the last block happened (`captcha`, `rate limited`).
    reason: String,
    /// Starts of recent searches (epoch ms), oldest first; at most `MAX_STARTS`.
    starts_ms: Vec<u64>,
}

/// What a `DuckDuckGo` search does before it starts, decided from the persisted state.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// Still cooling down after a block.
    Cooling { left: Duration, reason: String },
    /// Start after this wait (the slot is already booked).
    Wait(Duration),
    /// Too many searches recently, or the next slot is too far off; not sent.
    RateLimited,
}

impl State {
    /// Time left in the cooldown at `now`, and its reason. A block time further away than the maximum cooldown
    /// (a clock that went back) is cut to the maximum.
    pub(crate) fn cooling(&self, now: u64) -> Option<(Duration, &str)> {
        let until = self.blocked_until_ms?.min(now.saturating_add(COOLDOWN_MAX_MS));
        (until > now).then(|| (Duration::from_millis(until - now), self.reason.as_str()))
    }

    /// Records a block at `now`; returns how long `DuckDuckGo` is skipped.
    pub(crate) fn block(&mut self, now: u64, reason: &str) -> Duration {
        self.strikes = self.strikes.saturating_add(1);
        let delay = COOLDOWN_BASE_MS
            .saturating_mul(1 << (self.strikes - 1).min(16))
            .min(COOLDOWN_MAX_MS);
        self.blocked_until_ms = Some(now.saturating_add(delay));
        reason.clone_into(&mut self.reason);
        Duration::from_millis(delay)
    }

    /// How many search starts are booked in the pacing history (tests).
    #[cfg(test)]
    pub(crate) fn starts_count(&self) -> usize {
        self.starts_ms.len()
    }

    /// A search succeeded: the cooldown step starts over. The pacing history stays.
    pub(crate) fn succeed(&mut self) {
        self.strikes = 0;
        self.blocked_until_ms = None;
        self.reason.clear();
    }

    /// Books a search start at the earliest slot after `now` and remembers it, and returns the wait until it. The
    /// slot is at least `MIN_INTERVAL_MS` after the previous start, and the `MAX_STARTS`th start before it is at least
    /// `WINDOW_MS` old. `None` when the slot is more than `MAX_WAIT_MS` away.
    pub(crate) fn admit(&mut self, now: u64) -> Option<Duration> {
        // Starts that left the window, and starts booked further ahead than a wait could reach (clock went back).
        self.starts_ms
            .retain(|s| *s > now.saturating_sub(WINDOW_MS) && *s <= now.saturating_add(MAX_WAIT_MS));
        let after_last = self
            .starts_ms
            .last()
            .map_or(now, |last| now.max(last.saturating_add(MIN_INTERVAL_MS)));
        let window_free = self
            .starts_ms
            .len()
            .checked_sub(MAX_STARTS)
            .map_or(now, |i| self.starts_ms[i].saturating_add(WINDOW_MS));
        let at = after_last.max(window_free);
        if at - now > MAX_WAIT_MS {
            return None;
        }
        self.starts_ms.push(at);
        let excess = self.starts_ms.len().saturating_sub(MAX_STARTS);
        self.starts_ms.drain(..excess);
        Some(Duration::from_millis(at - now))
    }
}

/// The state file for `agent_dir`.
pub(crate) fn path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("search").join(FILE)
}

/// Wall-clock epoch milliseconds.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads the state; a missing, unreadable or corrupt file is an empty state (corrupt is logged).
pub(crate) fn load(path: &Path) -> State {
    let Ok(text) = spidair_types::open_shared(path).and_then(std::io::read_to_string) else {
        return State::default();
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        log_line(&format!("ignoring corrupt {}: {e}", path.display()));
        State::default()
    })
}

/// Takes the write lock of `path`, making its directory first when needed.
fn write_lock(path: &Path) -> Option<spidair_types::WriteLock> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let _ = std::fs::create_dir_all(dir);
    // Without the lock the state is still read and written whole, but two processes may take the same slot.
    spidair_types::lock_for_write(path)
        .inspect_err(|e| log_line(&format!("no lock on the DuckDuckGo state {}: {e}", path.display())))
        .ok()
}

fn note_save_error(path: &Path, result: std::io::Result<()>) {
    if let Err(e) = result {
        log_line(&format!("cannot save DuckDuckGo state to {}: {e}", path.display()));
    }
}

/// Writes the state atomically (a temp file in the same directory, then rename). Failure is logged only.
#[cfg(test)]
pub(crate) fn save(path: &Path, state: &State) {
    let _lock = write_lock(path);
    note_save_error(path, write_atomic(path, state));
}

/// Atomic write; the caller holds the write lock.
fn write_atomic(path: &Path, state: &State) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec(state).map_err(std::io::Error::other)?;
    let tmp = spidair_types::temp_beside(path);
    let result = std::fs::write(&tmp, bytes).and_then(|()| spidair_types::replace_file(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Loads the state, applies `op` to it and saves it, the lock held from the read to the rename. Returns what `op`
/// returns.
fn update<T>(path: &Path, op: impl FnOnce(&mut State) -> T) -> T {
    let _lock = write_lock(path);
    let mut state = load(path);
    let out = op(&mut state);
    note_save_error(path, write_atomic(path, &state));
    out
}

/// Before a `DuckDuckGo` search starts at `now`: refuses while cooling down, else books the start and saves it.
pub(crate) fn gate(path: &Path, now: u64) -> Gate {
    let _lock = write_lock(path);
    let mut state = load(path);
    if let Some((left, reason)) = state.cooling(now) {
        return Gate::Cooling {
            left,
            reason: reason.to_owned(),
        };
    }
    let Some(wait) = state.admit(now) else {
        return Gate::RateLimited;
    };
    note_save_error(path, write_atomic(path, &state));
    Gate::Wait(wait)
}

/// The cooldown left at `now`, without booking anything.
pub(crate) fn cooling(path: &Path, now: u64) -> Option<(Duration, String)> {
    load(path).cooling(now).map(|(left, reason)| (left, reason.to_owned()))
}

/// `DuckDuckGo` blocked us at `now`: starts the next cooldown and saves it. Returns the cooldown.
pub(crate) fn record_block(path: &Path, now: u64, reason: &str) -> Duration {
    update(path, |state| state.block(now, reason))
}

/// A `DuckDuckGo` search succeeded: the cooldown step resets.
pub(crate) fn record_success(path: &Path) {
    update(path, State::succeed);
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000_000;
    const SEC: u64 = 1000;
    const MIN: u64 = 60 * SEC;

    fn minutes(d: Duration) -> u64 {
        d.as_secs() / 60
    }

    #[test]
    fn cooldown_doubles_up_to_two_hours_and_success_resets_it() {
        let mut st = State::default();
        assert!(st.cooling(T0).is_none());
        let mins: Vec<u64> = (0..6).map(|_| minutes(st.block(T0, "captcha"))).collect();
        assert_eq!(mins, [30, 60, 120, 120, 120, 120]);
        assert_eq!(st.cooling(T0).map(|(_, r)| r), Some("captcha"));
        st.succeed();
        assert!(st.cooling(T0).is_none());
        assert_eq!(minutes(st.block(T0, "again")), 30);
    }

    #[test]
    fn cooldown_expires_with_the_injected_clock() {
        let mut st = State::default();
        st.block(T0, "captcha");
        let (left, reason) = st.cooling(T0 + 4 * MIN).unwrap();
        assert_eq!((left, reason), (Duration::from_mins(26), "captcha"));
        assert!(st.cooling(T0 + 30 * MIN).is_none());
    }

    #[test]
    fn a_block_time_beyond_the_maximum_is_cut_to_it() {
        let st = State {
            blocked_until_ms: Some(T0 + 10 * COOLDOWN_MAX_MS),
            reason: "captcha".into(),
            ..State::default()
        };
        assert_eq!(
            st.cooling(T0).map(|(d, _)| d),
            Some(Duration::from_millis(COOLDOWN_MAX_MS))
        );
    }

    #[test]
    fn second_start_within_the_interval_waits_for_it() {
        let mut st = State::default();
        assert_eq!(st.admit(T0), Some(Duration::ZERO));
        assert_eq!(st.admit(T0 + 3 * SEC), Some(Duration::from_secs(7)));
        // The next slot is 20 s after T0; 17 s from now is more than the 15 s we wait for.
        assert_eq!(st.admit(T0 + 3 * SEC), None);
    }

    #[test]
    fn eleventh_start_in_the_window_fails_until_the_window_moves() {
        let mut st = State::default();
        for i in 0..10 {
            assert_eq!(st.admit(T0 + i * 10 * SEC), Some(Duration::ZERO));
        }
        assert_eq!(st.admit(T0 + 100 * SEC), None);
        // The first start leaves the window 10 min after it was made.
        assert_eq!(st.admit(T0 + 10 * MIN), Some(Duration::ZERO));
    }

    #[test]
    fn pacing_history_is_bounded() {
        let mut st = State::default();
        for i in 0..10 {
            st.admit(T0 + i * 10 * SEC);
        }
        // 5 s before the first start leaves the window: all ten are still remembered and an eleventh is booked.
        assert_eq!(st.admit(T0 + 10 * MIN - 5 * SEC), Some(Duration::from_secs(5)));
        assert_eq!(st.starts_ms.len(), MAX_STARTS);
        assert_eq!(st.starts_ms[0], T0 + 10 * SEC, "the oldest start is dropped");
    }

    #[test]
    fn starts_booked_far_in_the_future_are_forgotten() {
        let mut st = State {
            starts_ms: vec![T0 + 3 * MIN],
            ..State::default()
        };
        assert_eq!(st.admit(T0), Some(Duration::ZERO));
        assert_eq!(st.starts_ms, [T0]);
    }

    #[test]
    fn gate_books_the_slot_and_refuses_while_cooling() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        assert_eq!(gate(&file, T0), Gate::Wait(Duration::ZERO));
        assert_eq!(gate(&file, T0 + SEC), Gate::Wait(Duration::from_secs(9)));
        assert_eq!(record_block(&file, T0 + 20 * SEC, "captcha"), Duration::from_mins(30));
        let Gate::Cooling { left, reason } = gate(&file, T0 + 21 * SEC) else {
            panic!("expected a cooldown");
        };
        assert_eq!((left.as_secs(), reason.as_str()), (30 * 60 - 1, "captcha"));
        record_success(&file);
        assert!(!matches!(gate(&file, T0 + 2 * MIN), Gate::Cooling { .. }));
    }

    #[test]
    fn state_round_trips_and_a_missing_or_corrupt_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        assert_eq!(load(&file), State::default());
        let mut st = State::default();
        st.block(T0, "captcha");
        st.admit(T0);
        save(&file, &st);
        assert_eq!(load(&file), st);
        std::fs::write(&file, "{not json").unwrap();
        assert_eq!(load(&file), State::default());
    }

    #[test]
    fn save_is_atomic_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        save(&file, &State::default());
        // A second name for the first state file: replacing the file leaves it as it was, rewriting it would not.
        let before = dir.path().join("before");
        std::fs::hard_link(&file, &before).unwrap();
        let mut changed = State::default();
        changed.block(T0, "captcha");
        save(&file, &changed);
        assert_eq!(load(&before), State::default(), "the old file was rewritten in place");
        assert_eq!(load(&file), changed);
        let mut names: Vec<String> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        // The write lock's file stays beside the state file (it is never renamed, so it can be held across the rename).
        assert_eq!(names, [FILE.to_owned(), format!("{FILE}.wlock")]);
    }

    #[test]
    fn a_failed_save_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        save(&blocker.join("duckduckgo-cooldown.json"), &State::default());
        assert_eq!(
            record_block(&blocker.join("x.json"), T0, "captcha"),
            Duration::from_mins(30)
        );
    }

    #[test]
    fn a_state_that_cannot_be_saved_is_logged() {
        static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        spidair_types::set_log_hook(|line| LINES.lock().unwrap().push(line.to_owned()));
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        record_block(&blocker.join("x.json"), T0, "captcha");
        let lines = LINES.lock().unwrap();
        assert!(
            lines.iter().any(|l| l.starts_with("cannot save DuckDuckGo state to ")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("no lock on the DuckDuckGo state ")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_wait_of_exactly_the_maximum_is_still_admitted() {
        let mut st = State::default();
        assert_eq!(st.admit(T0), Some(Duration::ZERO));
        assert_eq!(st.admit(T0), Some(Duration::from_secs(10)));
        // The next slot is 20 s after T0: 15 s from 5 s after T0, which is exactly the longest wait.
        assert_eq!(st.admit(T0 + 5 * SEC), Some(Duration::from_secs(15)));
    }

    fn gate_at(path: &Path, barrier: &std::sync::Barrier) -> Gate {
        barrier.wait();
        gate(path, T0)
    }

    #[test]
    fn eight_threads_gating_at_once_book_at_most_one_immediate_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = path(dir.path());
        let barrier = std::sync::Barrier::new(8);
        let got: Vec<Gate> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|_| s.spawn(|| gate_at(&path, &barrier))).collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let immediate = got.iter().filter(|g| **g == Gate::Wait(Duration::ZERO)).count();
        assert_eq!(immediate, 1, "{got:?}");
        assert!(
            got.iter().all(|g| match g {
                Gate::Wait(d) => *d <= Duration::from_secs(15),
                Gate::RateLimited => true,
                Gate::Cooling { .. } => false,
            }),
            "{got:?}"
        );
    }

    #[test]
    fn concurrent_saves_of_one_state_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duckduckgo-cooldown.json");
        let write = |_: usize, _: usize| {
            write_atomic(&path, &State::default()).expect("a concurrent save");
        };
        let read = || {
            let text = spidair_types::open_shared(&path)
                .and_then(std::io::read_to_string)
                .unwrap_or_default();
            if !text.is_empty() {
                assert_eq!(
                    serde_json::from_str::<State>(&text).expect("a whole state file"),
                    State::default()
                );
            }
        };
        std::thread::scope(|s| {
            let write = &write;
            let read = &read;
            s.spawn(move || (0..400).for_each(|_| read()));
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
        let text = std::fs::read_to_string(&path).expect("the saves landed");
        assert_eq!(
            serde_json::from_str::<State>(&text).expect("a whole state file"),
            State::default()
        );
    }
}
