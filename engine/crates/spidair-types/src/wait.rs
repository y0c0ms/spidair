//! A model request that waits before it is sent again: a usage window that is used up, a request the provider refused, or
//! a provider that asked for time. The provider says what it waits for ([`RequestWait`]); every surface (the prompt
//! frame, the transcript, print mode, a parent agent) takes its words from here, so they all say the same.

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};

/// The longest time one request waits by default, and the most the setting can ask for: 6 days 23 hours, so a weekly
/// window that was just used up is waited for.
pub const LONGEST_WAIT_HOURS: u32 = 6 * 24 + 23;

/// Set (`true`) in the `extra` of a response that failed because its reset is past the longest wait: nothing plans to go on
/// after it.
pub const WAIT_TOO_LONG_KEY: &str = "waitTooLong";

/// Longest text of a provider's message in a notice, in characters.
const MESSAGE_CHARS: usize = 300;

/// Why a request waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WaitReason {
    /// A usage window (5-hour, weekly) is used up: the wait ends with its reset.
    UsageLimit,
    /// The provider refused the request (403). It may pass later, or never (a revoked key, a model that is not allowed).
    Refused,
    /// The provider or the network is not available, or the provider asked for a longer pause.
    Unavailable,
}

/// A request that waits, and when it is sent again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestWait {
    /// Why it waits.
    pub reason: WaitReason,
    /// The waits of this request so far, this one included.
    pub attempt: u32,
    /// When the wait began (the first refusal), epoch ms.
    pub since: u64,
    /// When the request is sent again, epoch ms. It can be before `until`: a reset that comes early is found that way.
    pub next_try: u64,
    /// When the provider says the wait is over (the window's reset), epoch ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// The usage window that is used up (`5-hour`, `weekly`), when the provider names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// The HTTP status of the refusal, when there was a response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The provider's own message.
    pub message: String,
}

impl RequestWait {
    /// When the wait is expected to end: the reset, else the next try. Epoch ms.
    pub fn ends_at(&self) -> u64 {
        self.until.unwrap_or(self.next_try)
    }

    /// Whether `other` is the same wait seen again (a check before the reset that was refused too): the reason, the window
    /// and the status are the same, and the end moved by less than a minute. Its tries do not count.
    pub fn is_same_wait(&self, other: &Self) -> bool {
        let moved = match (self.until, other.until) {
            (Some(a), Some(b)) => a.abs_diff(b) >= 60_000,
            (None, None) => false,
            _ => true,
        };
        !moved && (self.reason, &self.window, self.status) == (other.reason, &other.window, other.status)
    }

    /// What it waits for, e.g. `5-hour usage limit`.
    pub fn subject(&self) -> String {
        match (self.reason, &self.window) {
            (WaitReason::UsageLimit, Some(window)) => format!("{window} usage limit"),
            (WaitReason::UsageLimit, None) => "usage limit".to_owned(),
            (WaitReason::Refused, _) => format!("refused{}", self.status_note()),
            (WaitReason::Unavailable, _) => format!("provider unavailable{}", self.status_note()),
        }
    }

    fn status_note(&self) -> String {
        self.status.map(|s| format!(" ({s})")).unwrap_or_default()
    }

    /// The short status line at `now` (epoch ms), e.g. `5-hour usage limit · resumes 14:05 (in 2h 13m)`.
    pub fn status_line(&self, now: u64) -> String {
        self.status_line_in(now, local_offset)
    }

    fn status_line_in(&self, now: u64, offset: impl Fn(u64) -> Option<UtcOffset>) -> String {
        let end = self.ends_at();
        if end <= now {
            return format!("{} · trying again now", self.subject());
        }
        let verb = match self.reason {
            WaitReason::UsageLimit => "resumes",
            WaitReason::Refused | WaitReason::Unavailable => "next try",
        };
        format!(
            "{} · {verb} {} (in {})",
            self.subject(),
            when(end, now, offset),
            duration_text(end - now)
        )
    }

    /// The notice of the wait, for a person who has not seen one before: what happened, until when it waits, and what
    /// goes on after it. The first line is the headline; the next ones explain it. `stop` is how to end the wait here
    /// (`Esc`, `Ctrl+C`).
    pub fn notice(&self, now: u64, stop: &str) -> Vec<String> {
        self.notice_in(now, stop, local_offset)
    }

    fn notice_in(&self, now: u64, stop: &str, offset: impl Fn(u64) -> Option<UtcOffset>) -> Vec<String> {
        let at = when(self.ends_at(), now, offset);
        let message = self.shown_message();
        match self.reason {
            WaitReason::UsageLimit => {
                let what = self.window.as_ref().map_or_else(
                    || "Usage limit".to_owned(),
                    |w| format!("{} usage limit", capitalised(w)),
                );
                vec![
                    format!("{what} reached. Waiting until {at}, then this turn continues by itself."),
                    format!("{stop} stops waiting; a new model is used only after that. The provider said: {message}"),
                ]
            }
            WaitReason::Refused => vec![
                format!("The provider refused the request{}: {message}", self.status_note()),
                format!(
                    "Trying again at {at}, then at longer intervals. {stop} stops. If the key was revoked or the model is not \
                     allowed, waiting does not help: stop, then sign in again (/login) or pick another model (/model)."
                ),
            ],
            WaitReason::Unavailable => vec![
                format!("The provider is not available{}: {message}", self.status_note()),
                format!("Trying again at {at}, then this turn continues by itself. {stop} stops waiting."),
            ],
        }
    }

    /// What the notice says once the wait is over after `waited` ms: the turn goes on (`resumed`), or the wait was
    /// stopped or given up.
    pub fn outcome(&self, resumed: bool, waited: u64) -> String {
        let what = match self.reason {
            WaitReason::UsageLimit => format!("for the {}", self.subject()),
            WaitReason::Refused => format!("after a refusal{}", self.status_note()),
            WaitReason::Unavailable => "for the provider".to_owned(),
        };
        let after = elapsed_text(waited);
        if resumed {
            format!("Waited {after} {what}. The turn continued.")
        } else {
            format!("Stopped after {after} of waiting {what}.")
        }
    }

    /// The provider's message as a person reads it: the `message` of a JSON error body, on one line, cut to a length.
    fn shown_message(&self) -> String {
        let text = self.message.trim();
        let body = text.find('{').and_then(|at| {
            let v: serde_json::Value = serde_json::from_str(&text[at..]).ok()?;
            [&v["error"]["message"], &v["message"], &v["error"]]
                .into_iter()
                .find_map(serde_json::Value::as_str)
                .map(str::to_owned)
        });
        // Control characters (an escape sequence in an error body) do not reach the terminal.
        let text: String = body
            .unwrap_or_else(|| text.to_owned())
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        match line.char_indices().nth(MESSAGE_CHARS) {
            Some((i, _)) => format!("{}…", &line[..i]),
            None => line,
        }
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// `45s`, `13m`, `2h 13m`, `4d 3h`: a duration in ms, rounded up to its smallest shown unit.
fn duration_text(ms: u64) -> String {
    let secs = ms.div_ceil(1000);
    if secs < 60 {
        return format!("{secs}s");
    }
    let minutes = secs.div_ceil(60);
    let (days, hours) = (minutes / 1440, minutes % 1440 / 60);
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, h) => format!("{h}h {}m", minutes % 60),
        (d, h) => format!("{d}d {h}h"),
    }
}

/// `45s`, `1m 4s`, `13m`, `2h 13m`, `4d 3h`: a time that has passed, as it was (to the second under an hour), where
/// [`duration_text`] rounds a time still to come up.
fn elapsed_text(ms: u64) -> String {
    let secs = (ms + 500) / 1000;
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s}s"),
        (m, 0) if m < 60 => format!("{m}m"),
        (m, s) if m < 60 => format!("{m}m {s}s"),
        _ => duration_text(secs / 60 * 60_000),
    }
}

/// The system's UTC offset at `at` (epoch ms); `None` when the platform cannot tell.
fn local_offset(at: u64) -> Option<UtcOffset> {
    UtcOffset::local_offset_at(utc(at)?).ok()
}

fn utc(at: u64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000).ok()
}

/// The clock time of `at` as the user's clock shows it: `14:05` (with seconds when it is under two minutes away), with
/// the day when it is not today: `Wed 30 Dec 14:05`. In UTC, and said so, when the zone is unknown.
fn when(at: u64, now: u64, offset: impl Fn(u64) -> Option<UtcOffset>) -> String {
    let (zone, note) = offset(at).map_or((UtcOffset::UTC, " UTC"), |zone| (zone, ""));
    let (Some(then), Some(today)) = (utc(at), utc(now)) else {
        return "later".to_owned();
    };
    let (then, today) = (then.to_offset(zone), today.to_offset(zone));
    let mut clock = format!("{:02}:{:02}", then.hour(), then.minute());
    if at.saturating_sub(now) < 120_000 {
        clock = format!("{clock}:{:02}", then.second());
    }
    if then.date() == today.date() {
        return format!("{clock}{note}");
    }
    let (day, month) = (then.weekday().to_string(), then.month().to_string());
    format!("{} {} {} {clock}{note}", &day[..3], then.day(), &month[..3])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-23T12:00:00Z, a Wednesday.
    const NOW: u64 = 1_798_027_200_000;
    const MIN: u64 = 60_000;
    const HOUR: u64 = 60 * MIN;

    fn wait(reason: WaitReason, until: Option<u64>, next_try: u64) -> RequestWait {
        RequestWait {
            reason,
            attempt: 1,
            since: NOW,
            next_try,
            until,
            window: None,
            status: Some(429),
            message: r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit."}}"#.to_owned(),
        }
    }

    fn lisbon(_: u64) -> Option<UtcOffset> {
        UtcOffset::from_hms(0, 0, 0).ok()
    }

    fn madrid(_: u64) -> Option<UtcOffset> {
        UtcOffset::from_hms(1, 0, 0).ok()
    }

    #[test]
    fn the_status_line_shows_the_reset_not_the_earlier_check() {
        let mut w = wait(WaitReason::UsageLimit, Some(NOW + 2 * HOUR + 13 * MIN), NOW + 15 * MIN);
        assert_eq!(w.status_line_in(NOW, lisbon), "usage limit · resumes 14:13 (in 2h 13m)");
        w.window = Some("5-hour".to_owned());
        assert_eq!(
            w.status_line_in(NOW, madrid),
            "5-hour usage limit · resumes 15:13 (in 2h 13m)"
        );
        assert_eq!(
            w.status_line_in(NOW + 3 * HOUR, lisbon),
            "5-hour usage limit · trying again now"
        );
    }

    #[test]
    fn a_reset_on_another_day_names_the_day_and_an_unknown_zone_says_utc() {
        let w = wait(WaitReason::UsageLimit, Some(NOW + 99 * HOUR), NOW + 15 * MIN);
        assert_eq!(
            w.status_line_in(NOW, lisbon),
            "usage limit · resumes Sun 27 Dec 15:00 (in 4d 3h)"
        );
        assert_eq!(when(NOW + HOUR, NOW, |_| None), "13:00 UTC");
    }

    #[test]
    fn a_limit_notice_says_until_when_and_that_the_turn_goes_on() {
        let mut w = wait(WaitReason::UsageLimit, Some(NOW + 2 * HOUR), NOW + 15 * MIN);
        w.window = Some("weekly".to_owned());
        assert_eq!(
            w.notice_in(NOW, "Esc", lisbon),
            [
                "Weekly usage limit reached. Waiting until 14:00, then this turn continues by itself.",
                "Esc stops waiting; a new model is used only after that. The provider said: This request would exceed your account's rate limit.",
            ]
        );
    }

    #[test]
    fn a_refusal_notice_shows_the_providers_message_first() {
        let mut w = wait(WaitReason::Refused, None, NOW + 5_000);
        w.status = Some(403);
        w.attempt = 2;
        w.message = "403 {\"error\":{\"message\":\"API key\\n was \\u001b[31mrevoked\"}}".to_owned();
        let notice = w.notice_in(NOW, "Esc", lisbon);
        assert_eq!(
            notice[0],
            "The provider refused the request (403): API key was [31mrevoked"
        );
        assert!(notice[1].starts_with("Trying again at 12:00:05,"), "{}", notice[1]);
        assert!(notice[1].contains("/login"), "{}", notice[1]);
        assert_eq!(
            w.status_line_in(NOW, lisbon),
            "refused (403) · next try 12:00:05 (in 5s)"
        );
    }

    #[test]
    fn a_message_that_is_not_json_is_shown_as_it_is_and_a_long_one_is_cut() {
        let mut w = wait(WaitReason::Unavailable, None, NOW);
        w.message = "Connection error: {broken".to_owned();
        assert_eq!(w.shown_message(), "Connection error: {broken");
        w.message = "x".repeat(MESSAGE_CHARS + 5);
        assert_eq!(w.shown_message().chars().count(), MESSAGE_CHARS + 1);
    }

    #[test]
    fn durations_round_up_to_the_unit_shown() {
        for (ms, want) in [
            (0, "0s"),
            (4_100, "5s"),
            (59_000, "59s"),
            (60_000, "1m"),
            (61_000, "2m"),
            (HOUR, "1h 0m"),
            (25 * HOUR, "1d 1h"),
        ] {
            assert_eq!(duration_text(ms), want);
        }
    }

    #[test]
    fn a_time_that_passed_is_said_as_it_was() {
        for (ms, want) in [
            (0, "0s"),
            (4_400, "4s"),
            (4_500, "5s"),
            (59_000, "59s"),
            (60_000, "1m"),
            (64_000, "1m 4s"),
            (59 * 60_000 + 59_000, "59m 59s"),
            (HOUR, "1h 0m"),
            (HOUR + 59_000, "1h 0m"),
            (25 * HOUR, "1d 1h"),
        ] {
            assert_eq!(elapsed_text(ms), want, "{ms}");
        }
        let w = wait(WaitReason::UsageLimit, None, NOW);
        assert_eq!(
            w.outcome(true, 64_000),
            "Waited 1m 4s for the usage limit. The turn continued."
        );
        assert_eq!(
            w.outcome(false, 64_000),
            "Stopped after 1m 4s of waiting for the usage limit."
        );
    }

    #[test]
    fn the_outcome_says_whether_the_turn_went_on() {
        let w = wait(WaitReason::UsageLimit, None, NOW);
        assert_eq!(
            w.outcome(true, 2 * HOUR),
            "Waited 2h 0m for the usage limit. The turn continued."
        );
        assert_eq!(
            w.outcome(false, 9_000),
            "Stopped after 9s of waiting for the usage limit."
        );
    }

    #[test]
    fn a_check_that_is_refused_again_is_the_same_wait_and_a_moved_reset_is_not() {
        let first = wait(WaitReason::UsageLimit, Some(NOW + HOUR), NOW + 15 * MIN);
        let mut again = wait(WaitReason::UsageLimit, Some(NOW + HOUR + 400), NOW + 30 * MIN);
        again.attempt = 2;
        assert!(first.is_same_wait(&again));
        again.until = Some(NOW + 5 * HOUR);
        assert!(!first.is_same_wait(&again));
        assert!(!first.is_same_wait(&wait(WaitReason::Refused, None, NOW)));
        // The same reset, one other thing changed: another wait.
        for other in [
            RequestWait {
                reason: WaitReason::Unavailable,
                ..first.clone()
            },
            RequestWait {
                window: Some("weekly".to_owned()),
                ..first.clone()
            },
            RequestWait {
                status: Some(403),
                ..first.clone()
            },
        ] {
            assert!(!first.is_same_wait(&other), "{other:?}");
        }
        // A refusal names no end: its next, slower try is the same wait too.
        let refused = wait(WaitReason::Refused, None, NOW + 5_000);
        assert!(refused.is_same_wait(&wait(WaitReason::Refused, None, NOW + 60_000)));
    }

    #[test]
    fn a_wait_reads_back_from_its_wire_shape() {
        let w = wait(WaitReason::UsageLimit, Some(NOW), NOW);
        let v = serde_json::to_value(&w).unwrap();
        assert_eq!(
            (v["reason"].as_str(), v["nextTry"].as_u64()),
            (Some("usageLimit"), Some(NOW))
        );
        assert_eq!(serde_json::from_value::<RequestWait>(v).unwrap(), w);
    }

    #[test]
    fn a_weekly_window_that_was_just_used_up_is_waited_for() {
        let longest = u64::from(LONGEST_WAIT_HOURS) * HOUR;
        assert_eq!(
            duration_text(longest),
            "6d 23h",
            "a week, less the hour it was used up in"
        );
    }

    #[test]
    fn a_time_two_minutes_away_is_shown_without_seconds_and_a_nearer_one_with_them() {
        let line = |ms: u64| wait(WaitReason::Refused, None, NOW + ms).status_line_in(NOW, lisbon);
        assert_eq!(line(2 * MIN), "refused (429) · next try 12:02 (in 2m)");
        assert_eq!(line(2 * MIN - 1), "refused (429) · next try 12:01:59 (in 2m)");
    }

    /// The zone is read from `TZ`, which Windows does not use.
    #[cfg(unix)]
    #[test]
    fn the_times_shown_are_those_of_the_users_clock() {
        let three_hours_east = std::ffi::OsStr::new("TST-3");
        if !crate::own_process::is_own_process(
            "wait::tests::the_times_shown_are_those_of_the_users_clock",
            &[("TZ", three_hours_east)],
        ) {
            return;
        }
        let w = wait(WaitReason::UsageLimit, Some(NOW + 2 * HOUR), NOW + 15 * MIN);
        assert_eq!(w.status_line(NOW), "usage limit · resumes 17:00 (in 2h 0m)");
        assert_eq!(
            w.notice(NOW, "Ctrl+C"),
            [
                "Usage limit reached. Waiting until 17:00, then this turn continues by itself.",
                "Ctrl+C stops waiting; a new model is used only after that. The provider said: This request would exceed your account's rate limit.",
            ]
        );
    }
}
