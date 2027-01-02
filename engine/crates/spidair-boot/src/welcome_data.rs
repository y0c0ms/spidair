//! The data of the welcome screen: the recent sessions of this folder, the connected providers with their quota from the
//! `/usage` cache, the use of each day, and the startup facts.
//!
//! The TUI does not read files itself. The caller (the `spidair` crate, which owns the session store, the extension
//! registry, the usage cache and the context files) reads them and passes the values in a [`Recent`]. Reading goes
//! on a background thread: a session file can be hundreds of MB, and the first frame must not wait for it. Until the
//! reads finish, show [`placeholder`], or [`load`] with `None` for a section, which leaves that section undrawn
//! (Node's `undefined`, "still loading").
//!
//! Sources, field by field (all from the caller):
//! - `info.version`, `info.model`: the startup values; the version defaults to this crate's version in [`placeholder`].
//! - `info.extensions`, `info.context_files`, `usage`: the background read ([`Recent`]); the placeholder shows 0 and no
//!   providers.
//! - `sessions`: the session folder listed, the head and a bounded tail of each file read.
//! - `activity`: the days as they were last counted, then counted anew ([`WelcomeData::set_activity`]).

/// Sessions shown in the Resume list (`RESUME_SLOTS` of welcome.ts).
pub const RESUME_SLOTS: usize = 3;

/// The startup facts shown in the header (`WelcomeInfo` of welcome.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeInfo {
    /// Version shown as `v<version>`.
    pub version: String,
    /// Model id; `None` when no model is set.
    pub model: Option<String>,
    /// Number of extensions loaded at startup.
    pub extensions: usize,
    /// Number of context files (`AGENTS.md`, `CLAUDE.md`) in the prompt.
    pub context_files: usize,
}

/// One earlier session of this folder (`WelcomeSession` of welcome.ts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WelcomeSession {
    /// The session id, as `/resume` takes it (the welcome's `alt+N` key resumes it).
    pub id: String,
    /// The session name when it has one, else the first user message.
    pub title: String,
    /// True when `title` is a session name (shown brighter than a first message).
    pub named: bool,
    /// Model id of the session's last model change.
    pub model: Option<String>,
    /// Last modification, Unix milliseconds.
    pub mtime_ms: u64,
}

/// One usage window of a provider (`UsageSlot` of welcome.ts).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSlot {
    /// Used share of the window, 0 to 100.
    pub pct: f64,
    /// When the window resets, Unix milliseconds; `None` when unknown.
    pub resets_at_ms: Option<u64>,
    /// True when the provider rate-limited the account in this window.
    pub limited: bool,
}

/// How a provider is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Access {
    /// A sign-in with an account.
    #[default]
    SignedIn,
    /// A stored key, or one from the environment.
    Key,
    /// A provider that needs neither (a local server, a program).
    Open,
    /// A sign-in that is over and cannot renew itself.
    Expired,
}

/// One connected provider (`WelcomeProvider` of welcome.ts).
#[derive(Debug, Clone, PartialEq)]
pub struct WelcomeProvider {
    /// Provider label.
    pub label: String,
    /// How it is connected.
    pub access: Access,
    /// The 5h, week and month windows; `None` when the provider has no such window.
    pub slots: [Option<UsageSlot>; 3],
    /// Shown instead of the rows when no window is known (a balance, or "run /usage").
    pub note: Option<String>,
}

/// The connected providers and when their quota was last read.
#[derive(Debug, Clone, PartialEq)]
pub struct WelcomeUsage {
    /// Newest fetch time, Unix milliseconds; `None` when nothing was ever fetched.
    pub fetched_at_ms: Option<u64>,
    /// The connected providers.
    pub providers: Vec<WelcomeProvider>,
}

impl WelcomeUsage {
    /// No provider: the screen says so and how to connect one.
    pub fn empty() -> Self {
        Self {
            fetched_at_ms: None,
            providers: Vec::new(),
        }
    }
}

/// What was done on one day.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DayUse {
    /// Answers of the models, subagents included.
    pub answers: u64,
    /// Sessions whose first answer was on this day.
    pub sessions: u64,
    /// Subagent runs whose first answer was on this day.
    pub runs: u64,
    /// What the answers cost at the prices of the API, in dollars.
    pub cost_usd: f64,
}

/// The use of every day since the first record. Days are counted from 1970-01-01, in local time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Activity {
    /// The day of `days[0]`.
    pub first_day: i32,
    /// Today.
    pub today: i32,
    /// One entry a day, from the first record to today; empty without any record.
    pub days: Vec<DayUse>,
    /// The sessions are being counted for the first time.
    pub counting: bool,
}

/// What the caller read in the background: the newest earlier sessions of this folder (the current one left out,
/// newest first, at most [`RESUME_SLOTS`] are shown), the use of the days so far, and the
/// startup counts and usage cache, which the header and the Usage section show once they arrive.
#[derive(Debug, Clone, PartialEq)]
pub struct Recent {
    /// Newest first.
    pub sessions: Vec<WelcomeSession>,
    /// The use of the days so far as it was last counted; `None` when it has never been.
    pub activity: Option<Activity>,
    /// Extensions enabled and valid (the header's "N extensions").
    pub extensions: usize,
    /// Context files in the prompt (the header's "N context files").
    pub context_files: usize,
    /// The usage cache of the connected providers.
    pub usage: WelcomeUsage,
}

/// Everything the welcome screen shows. A `None` section is still loading and is not drawn (`undefined` in
/// welcome.ts); `Some(empty)` is the loaded, empty state.
#[derive(Debug, Clone, PartialEq)]
pub struct WelcomeData {
    /// The startup facts.
    pub info: WelcomeInfo,
    /// The time the ages and reset times are computed for, Unix milliseconds.
    pub now_ms: u64,
    /// The Resume list; `None` while loading.
    pub sessions: Option<Vec<WelcomeSession>>,
    /// The use of each day; `None` while loading.
    pub activity: Option<Activity>,
    /// The Usage section; `None` while loading.
    pub usage: Option<WelcomeUsage>,
}

/// The screen from the caller's values. Pure: no file or clock access. The caller reads `recent` on a background
/// thread and passes `None` until it is ready. Only the first [`RESUME_SLOTS`] sessions are kept. `usage` is shown
/// until `recent` arrives; then the usage and the counts of `recent` replace it.
pub fn load(now_ms: u64, info: WelcomeInfo, recent: Option<Recent>, usage: WelcomeUsage) -> WelcomeData {
    let mut data = WelcomeData {
        info,
        now_ms,
        sessions: None,
        activity: None,
        usage: Some(usage),
    };
    if let Some(recent) = recent {
        data.apply_recent(recent);
    }
    data
}

impl WelcomeData {
    /// The background reads have finished: the Resume list, the counts, the providers and the days are shown
    /// from now on. The ages and reset times are computed for the time of arrival (the placeholder's `now_ms` is 0,
    /// not a time).
    pub fn set_recent(&mut self, recent: Recent) {
        self.now_ms = unix_ms_now();
        self.apply_recent(recent);
    }

    /// The days were counted anew.
    pub fn set_activity(&mut self, activity: Activity) {
        self.now_ms = unix_ms_now();
        self.activity = Some(activity);
    }

    fn apply_recent(&mut self, recent: Recent) {
        self.info.extensions = recent.extensions;
        self.info.context_files = recent.context_files;
        self.usage = Some(recent.usage);
        self.sessions = Some(recent.sessions.into_iter().take(RESUME_SLOTS).collect());
        self.activity = recent.activity.or_else(|| self.activity.take());
    }
}

/// The current time, Unix milliseconds (0 before the epoch).
#[must_use]
pub fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// The first frame's data, before any read has finished: the header alone. What is not known yet is not said ("no earlier
/// sessions" was wrong for the moment until they were read). Its version is this crate's.
pub fn placeholder() -> WelcomeData {
    WelcomeData {
        info: WelcomeInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            model: None,
            extensions: 0,
            context_files: 0,
        },
        now_ms: 0,
        sessions: None,
        activity: None,
        usage: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> WelcomeInfo {
        WelcomeInfo {
            version: "1.2.3".into(),
            model: None,
            extensions: 2,
            context_files: 1,
        }
    }

    fn session(i: u64) -> WelcomeSession {
        WelcomeSession {
            id: format!("s{i}"),
            title: format!("s{i}"),
            named: false,
            model: None,
            mtime_ms: i,
        }
    }

    #[test]
    fn load_keeps_three_sessions() {
        let recent = Recent {
            sessions: (0..5).map(session).collect(),
            activity: None,
            extensions: 0,
            context_files: 0,
            usage: WelcomeUsage::empty(),
        };
        let d = load(100, info(), Some(recent), WelcomeUsage::empty());
        assert_eq!(d.now_ms, 100);
        assert_eq!(d.sessions.as_ref().map(Vec::len), Some(RESUME_SLOTS));
        assert_eq!(d.activity, None);
        assert_eq!(d.usage, Some(WelcomeUsage::empty()));
    }

    #[test]
    fn set_recent_takes_the_counts_and_the_usage() {
        let mut d = placeholder();
        let usage = WelcomeUsage {
            fetched_at_ms: Some(5),
            providers: Vec::new(),
        };
        d.set_recent(Recent {
            sessions: Vec::new(),
            activity: None,
            extensions: 4,
            context_files: 2,
            usage: usage.clone(),
        });
        assert_eq!((d.info.extensions, d.info.context_files), (4, 2));
        assert_eq!(d.usage, Some(usage));
        assert_eq!(d.sessions, Some(Vec::new()));
    }

    #[test]
    fn load_without_reads_leaves_sections_loading() {
        let d = load(0, info(), None, WelcomeUsage::empty());
        assert_eq!(d.sessions, None);
        assert_eq!(d.activity, None);
        assert!(d.usage.is_some());
    }

    #[test]
    fn placeholder_says_nothing_of_what_is_not_read_yet() {
        let d = placeholder();
        assert_eq!((d.sessions, d.activity, d.usage), (None, None, None));
        assert_eq!(placeholder().info.version, env!("CARGO_PKG_VERSION"));
    }
    #[test]
    fn set_activity_stores_the_days() {
        let mut d = placeholder();
        let a = Activity {
            first_day: 20_000,
            today: 20_001,
            days: vec![
                DayUse {
                    answers: 1,
                    sessions: 1,
                    runs: 0,
                    cost_usd: 0.0,
                };
                2
            ],
            counting: false,
        };
        d.set_activity(a.clone());
        assert_eq!(d.activity, Some(a));
    }
}
