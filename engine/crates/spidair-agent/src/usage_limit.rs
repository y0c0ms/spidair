//! Usage-limit decisions (port of `extensions/usage-wait/logic.ts`): is a failed run a usage limit, when does the
//! work resume, and what the status line says. Pure: the caller passes the clock and the usage windows.

use std::time::Duration;

use spidair_provider::is_context_overflow;
use spidair_types::{AssistantMessage, StopReason};
use time::format_description::{parse_borrowed, well_known::Rfc3339};
use time::{Duration as TimeDuration, OffsetDateTime, PrimitiveDateTime, UtcOffset};

/// Resumes in a row before the wait gives up (the limit was hit again after each of them).
pub(crate) const MAX_CYCLES: u32 = 5;
/// The longest total wait of a run's limit episode: a reset later than this (counted from the episode's first limit)
/// is reported, not waited for. Node's `maxWaitHours` default.
pub(crate) const MAX_WAIT_MS: i64 = 8 * 3_600_000;
/// The work resumes this long after the reset, so the limit is surely gone.
pub(crate) const RESET_MARGIN_MS: i64 = 60_000;
/// Without any reset time: probe after 15 minutes, doubling each time, up to 60.
pub(crate) const PROBE_MIN_MS: i64 = 15 * 60_000;
pub(crate) const PROBE_MAX_MS: i64 = 60 * 60_000;
/// A usage window at or above this percentage counts as exhausted.
pub(crate) const EXHAUSTED_PCT: f64 = 99.0;

/// Error phrases of a rate or usage limit (lowercase). `429` is matched as a whole word.
const LIMIT_PHRASES: [&str; 9] = [
    "rate limit",
    "rate_limit",
    "rate-limit",
    "ratelimit",
    "usage limit",
    "too many requests",
    "exceed your account",
    "hit your limit",
    "quota",
];

/// One usage window of a provider (the Claude subscription's 5-hour window is the example).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    /// Name shown to the user, e.g. "5h window".
    pub label: String,
    /// Used share, 0..=100.
    pub utilization_pct: f64,
    /// Reset time, ISO 8601 / RFC 3339.
    pub resets_at: Option<String>,
    /// Extra state; `rate-limited` marks a window the provider reports as limited.
    pub detail: Option<String>,
}

/// Where the resume time came from (for the report).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeSource {
    /// The latest exhausted usage window's reset.
    UsageWindow,
    /// A reset time in the error text.
    ErrorText,
    /// No reset time anywhere: a probe.
    Probe,
}

/// When the work resumes, in epoch ms, and where that time came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResumePlan {
    /// When the work resumes.
    pub(crate) at: i64,
    /// Where the time came from.
    pub(crate) source: ResumeSource,
}

/// A failed run whose error is a usage or rate limit. Context overflow is never a limit (Pi compacts for that).
pub(crate) fn is_usage_limit(message: &AssistantMessage, context_window: u64) -> bool {
    if message.stop_reason != StopReason::Error {
        return false;
    }
    let Some(text) = message.error_message.as_deref().filter(|t| !t.is_empty()) else {
        return false;
    };
    !is_context_overflow(message, context_window) && is_limit_text(text)
}

/// True when an error text names a rate or usage limit (`429`, "rate limit", "usage limit", "quota", ...).
pub(crate) fn is_limit_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let has_429 = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word == "429");
    has_429 || LIMIT_PHRASES.iter().any(|p| lower.contains(p))
}

/// The latest reset among the exhausted windows that report one, in epoch ms; `None` when none does.
pub(crate) fn exhausted_reset_at(windows: &[UsageWindow]) -> Option<i64> {
    windows
        .iter()
        .filter(|w| w.utilization_pct >= EXHAUSTED_PCT || w.detail.as_deref() == Some("rate-limited"))
        .filter_map(|w| w.resets_at.as_deref().and_then(parse_iso_ms))
        .max()
}

/// A reset time in the error text: "try again in 2 hours", or an ISO timestamp after "reset". Epoch ms, or `None`.
pub(crate) fn reset_from_text(text: &str, now: i64) -> Option<i64> {
    relative_reset(text, now).or_else(|| absolute_reset(text))
}

/// "try again in 2 hours" (seconds, minutes and hours, decimals allowed), relative to `now`.
fn relative_reset(text: &str, now: i64) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    for (at, _) in lower.match_indices("try again in ") {
        let rest = &lower[at + "try again in ".len()..];
        let number: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let Ok(value) = number.parse::<f64>() else { continue };
        let after = rest[number.len()..].trim_start();
        let word: String = after.chars().take_while(char::is_ascii_alphabetic).collect();
        let unit_secs = match word.as_str() {
            "second" | "seconds" | "sec" | "secs" => 1.0,
            "minute" | "minutes" | "min" | "mins" => 60.0,
            "hour" | "hours" | "hr" | "hrs" => 3600.0,
            _ => continue,
        };
        let wait = Duration::try_from_secs_f64(value * unit_secs).ok()?;
        return i64::try_from(wait.as_millis()).ok().map(|ms| now.saturating_add(ms));
    }
    None
}

/// An ISO timestamp after "reset" / "resets", at most 20 non-digits later (Pi's usage-limit text).
fn absolute_reset(text: &str) -> Option<i64> {
    let lower = text.to_ascii_lowercase();
    for (at, _) in lower.match_indices("reset") {
        let mut start = at + "reset".len();
        if lower[start..].starts_with('s') {
            start += 1;
        }
        let rest = &lower[start..];
        let Some(digit) = rest.find(|c: char| c.is_ascii_digit()) else {
            continue;
        };
        if digit > 20 {
            continue;
        }
        let from = start + digit;
        let candidate: String = text[from..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.' | '+'))
            .collect();
        let candidate = candidate.trim_end_matches('.');
        let looks_iso = candidate.len() >= 16 && candidate.as_bytes().get(10).is_some_and(|b| *b == b'T' || *b == b't');
        if looks_iso && let Some(ms) = parse_iso_ms(candidate) {
            return Some(ms);
        }
    }
    None
}

/// An ISO 8601 timestamp (RFC 3339 with an offset, or a local date-time without one) as epoch ms.
pub(crate) fn parse_iso_ms(text: &str) -> Option<i64> {
    if let Ok(at) = OffsetDateTime::parse(&colon_offset(text), &Rfc3339) {
        return Some(millis_of(at));
    }
    local_instant(parse_naive(text)?)
}

/// `2026-11-25T18:30[:00[.5]]`: a date-time without an offset (seconds and fraction optional).
fn parse_naive(text: &str) -> Option<PrimitiveDateTime> {
    let with_fraction = parse_borrowed::<2>("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond]").ok()?;
    let with_seconds = parse_borrowed::<2>("[year]-[month]-[day]T[hour]:[minute]:[second]").ok()?;
    PrimitiveDateTime::parse(text, &with_fraction)
        .or_else(|_| PrimitiveDateTime::parse(text, &with_seconds))
        .or_else(|_| PrimitiveDateTime::parse(&format!("{text}:00"), &with_seconds))
        .ok()
}

/// The earliest instant at which the local clock shows `naive` (none when a DST gap skips it). The offset is looked
/// up a day either side, so a transition near the time is found too.
fn local_instant(naive: PrimitiveDateTime) -> Option<i64> {
    local_instant_in(naive, local_offset)
}

/// [`local_instant`] for a clock whose UTC offset at an instant is `offset_at` (the system's, or a test zone's).
fn local_instant_in(naive: PrimitiveDateTime, offset_at: impl Fn(OffsetDateTime) -> Option<UtcOffset>) -> Option<i64> {
    let as_utc = naive.assume_utc();
    [-DAY_SECS, DAY_SECS]
        .into_iter()
        .filter_map(|shift| {
            let near = as_utc.checked_add(TimeDuration::seconds(shift))?;
            let offset = offset_at(near)?;
            let instant = as_utc.checked_sub(TimeDuration::seconds(i64::from(offset.whole_seconds())))?;
            (offset_at(instant)? == offset).then(|| millis_of(instant))
        })
        .min()
}

const DAY_SECS: i64 = 86_400;

/// The system's UTC offset at `at` (`None` when the platform cannot tell).
fn local_offset(at: OffsetDateTime) -> Option<UtcOffset> {
    UtcOffset::local_offset_at(at).ok()
}

/// Epoch milliseconds of an instant (the sub-second part is the positive remainder, so it is exact before 1970 too).
fn millis_of(at: OffsetDateTime) -> i64 {
    at.unix_timestamp() * 1_000 + i64::from(at.millisecond())
}

/// "+0200" to "+02:00", the form RFC 3339 requires.
fn colon_offset(text: &str) -> String {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let sign_at = n.checked_sub(5);
    match sign_at.and_then(|i| bytes.get(i)) {
        Some(b'+' | b'-') if bytes[n - 4..].iter().all(u8::is_ascii_digit) => {
            format!("{}:{}", &text[..n - 2], &text[n - 2..])
        }
        _ => text.to_owned(),
    }
}

/// The probe delay after `resumes` resumes already sent in a row: 15 min, 30 min, then 60 min.
pub(crate) fn probe_delay_ms(resumes: u32) -> i64 {
    (PROBE_MIN_MS * (1i64 << resumes.min(20))).min(PROBE_MAX_MS)
}

/// The first of: the latest exhausted window's reset, a reset in the error text, a probe. The first two add the
/// margin.
pub(crate) fn plan_resume(windows: &[UsageWindow], error_text: &str, now: i64, resumes: u32) -> ResumePlan {
    if let Some(at) = exhausted_reset_at(windows) {
        return ResumePlan {
            at: at.max(now) + RESET_MARGIN_MS,
            source: ResumeSource::UsageWindow,
        };
    }
    if let Some(at) = reset_from_text(error_text, now) {
        return ResumePlan {
            at: at.max(now) + RESET_MARGIN_MS,
            source: ResumeSource::ErrorText,
        };
    }
    ResumePlan {
        at: now + probe_delay_ms(resumes),
        source: ResumeSource::Probe,
    }
}

/// The local clock time, "14:05" ("--:--" when the instant is out of range).
pub(crate) fn clock_time(at: i64) -> String {
    let local = OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000)
        .ok()
        .and_then(|utc| Some(utc.to_offset(local_offset(utc)?)));
    match local {
        Some(when) => format!("{:02}:{:02}", when.hour(), when.minute()),
        None => "--:--".to_owned(),
    }
}

/// "usage limit · resuming 14:05 (in 2h13m)": the clock time and the minutes left, rounded up.
pub(crate) fn resume_status(at: i64, now: i64) -> String {
    let minutes = (at.saturating_sub(now).max(0) + 59_999) / 60_000;
    let hours = minutes / 60;
    let left = if hours > 0 {
        format!("{hours}h{}m", minutes % 60)
    } else {
        format!("{minutes}m")
    };
    format!("usage limit · resuming {} (in {left})", clock_time(at))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_521_600_000; // 2026-11-25T12:00:00Z
    const MIN: i64 = 60_000;
    const HOUR: i64 = 3_600_000;

    fn failed(text: &str) -> AssistantMessage {
        AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some(text.to_owned()),
            ..AssistantMessage::default()
        }
    }

    #[test]
    fn a_rate_or_usage_limit_is_a_limit_context_overflow_and_other_errors_are_not() {
        for text in [
            r#"429 {"type":"error","error":{"type":"rate_limit_error","message":"..."}}"#,
            "You've hit your limit · resets 3pm",
            "This request would exceed your account's rate limit. Please try again later.",
            "Usage limit reached for this subscription",
            "insufficient quota: monthly quota exceeded",
        ] {
            assert!(is_usage_limit(&failed(text), 200_000), "{text}");
        }
        for text in [
            "prompt is too long: 213462 tokens > 200000 maximum",
            // A limit's status does not make an overflow a limit: waiting would not shorten the prompt.
            "429 prompt is too long: 213462 tokens > 200000 maximum",
            "Your input exceeds the context window of this model",
            "529 overloaded_error: Overloaded",
            "connection reset",
        ] {
            assert!(!is_usage_limit(&failed(text), 200_000), "{text}");
        }
        let stopped = AssistantMessage {
            stop_reason: StopReason::Stop,
            error_message: Some("429 rate_limit_error".into()),
            ..AssistantMessage::default()
        };
        assert!(!is_usage_limit(&stopped, 200_000), "only an error run");
        assert!(
            !is_usage_limit(&failed("1429 items"), 200_000),
            "429 must be a whole word"
        );
    }

    #[test]
    fn the_latest_exhausted_window_with_a_reset_is_the_plan() {
        let windows = vec![
            UsageWindow {
                label: "5h window".into(),
                utilization_pct: 100.0,
                resets_at: Some("2026-11-25T14:00:00Z".into()),
                detail: None,
            },
            UsageWindow {
                label: "7d window".into(),
                utilization_pct: 100.0,
                resets_at: Some("2026-11-27T09:00:00Z".into()),
                detail: None,
            },
            UsageWindow {
                label: "Quota".into(),
                utilization_pct: 10.0,
                resets_at: Some("2026-11-28T20:00:00Z".into()),
                detail: Some("rate-limited".into()),
            },
            UsageWindow {
                label: "Monthly".into(),
                utilization_pct: 60.0,
                resets_at: Some("2026-11-30T00:00:00Z".into()),
                detail: None,
            },
        ];
        let at = parse_iso_ms("2026-11-28T20:00:00Z").unwrap();
        assert_eq!(exhausted_reset_at(&windows), Some(at));
        assert_eq!(
            plan_resume(&windows, "", NOW, 0),
            ResumePlan {
                at: at + RESET_MARGIN_MS,
                source: ResumeSource::UsageWindow,
            }
        );
        let below = [UsageWindow {
            label: "5h window".into(),
            utilization_pct: 98.0,
            resets_at: Some("2026-11-25T14:00:00Z".into()),
            detail: None,
        }];
        assert_eq!(exhausted_reset_at(&below), None, "98% is not exhausted");
    }

    #[test]
    fn a_reset_time_in_the_error_text_relative_or_absolute() {
        assert_eq!(
            reset_from_text("Please try again in 2 hours.", NOW),
            Some(NOW + 2 * HOUR)
        );
        assert_eq!(
            reset_from_text("retry: try again in 30 minutes", NOW),
            Some(NOW + 30 * MIN)
        );
        assert_eq!(reset_from_text("try again in 45 seconds", NOW), Some(NOW + 45_000));
        assert_eq!(reset_from_text("try again in 1.5 hrs", NOW), Some(NOW + 90 * MIN));
        assert_eq!(reset_from_text("try again in soon", NOW), None);
        assert_eq!(
            reset_from_text("usage resets 2026-11-25T18:30:00Z", NOW),
            Some(parse_iso_ms("2026-11-25T18:30:00Z").unwrap())
        );
        assert_eq!(
            reset_from_text("resets at 2026-11-25T18:30:00.5+01:00.", NOW),
            Some(parse_iso_ms("2026-11-25T17:30:00.5Z").unwrap())
        );
        assert_eq!(reset_from_text("rate_limit_error", NOW), None);
        assert_eq!(
            plan_resume(&[], "try again in 2 hours", NOW, 0),
            ResumePlan {
                at: NOW + 2 * HOUR + RESET_MARGIN_MS,
                source: ResumeSource::ErrorText,
            }
        );
    }

    #[test]
    fn iso_timestamps_with_or_without_an_offset() {
        assert_eq!(
            parse_iso_ms("2026-11-25T18:30:00+0200"),
            parse_iso_ms("2026-11-25T16:30:00Z")
        );
        assert!(
            parse_iso_ms("2026-11-25T18:30").is_some(),
            "local time without an offset"
        );
        assert_eq!(parse_iso_ms("not a time"), None);
    }

    /// A provider's window may report a reset that is not a time. Text after the sign that is not plain digits is no offset,
    /// also when a character of several bytes stands there.
    #[test]
    fn a_reset_that_is_not_a_time_is_no_reset() {
        for resets_at in ["2026-11-25T18:30:00+€1", "2026-11-25T18:30:00-soon", "+12€"] {
            let window = UsageWindow {
                label: "5h window".into(),
                utilization_pct: 100.0,
                resets_at: Some(resets_at.into()),
                detail: None,
            };
            assert_eq!(exhausted_reset_at(&[window]), None, "{resets_at}");
        }
    }

    #[test]
    fn with_no_reset_time_the_probe_waits_15_then_30_then_60_minutes() {
        let probe = |resumes| plan_resume(&[], "rate_limit_error", NOW, resumes);
        assert_eq!(
            probe(0),
            ResumePlan {
                at: NOW + 15 * MIN,
                source: ResumeSource::Probe
            }
        );
        assert_eq!(probe(1).at, NOW + 30 * MIN);
        assert_eq!(probe(2).at, NOW + PROBE_MAX_MS);
        assert_eq!(probe(5).at, NOW + PROBE_MAX_MS, "capped at 60 minutes");
        assert_eq!(probe(u32::MAX).at, NOW + PROBE_MAX_MS, "no overflow");
    }

    #[test]
    fn the_status_line_names_the_resume_time_and_the_minutes_left_rounded_up() {
        let at = NOW + 2 * HOUR + 13 * MIN;
        assert_eq!(
            resume_status(at, NOW),
            format!("usage limit · resuming {} (in 2h13m)", clock_time(at))
        );
        assert!(resume_status(NOW + 5 * MIN, NOW).ends_with(" (in 5m)"));
        assert!(
            resume_status(NOW + MIN + 1_000, NOW).ends_with(" (in 2m)"),
            "a second left still counts as a minute"
        );
        assert!(resume_status(NOW + 1, NOW).ends_with(" (in 1m)"));
        assert!(resume_status(NOW - MIN, NOW).ends_with(" (in 0m)"), "never negative");
    }

    #[test]
    fn a_429_counts_only_as_a_whole_word() {
        assert!(is_limit_text("HTTP 429"), "a 429 without a phrase");
        assert!(is_limit_text("status=429; retry later"));
        assert!(!is_limit_text("status 4290"));
        assert!(!is_limit_text("code 429x"));
    }

    #[test]
    fn an_iso_reset_time_is_found_up_to_twenty_characters_after_resets() {
        let iso = "2026-11-25T18:30:00Z";
        assert_eq!(
            reset_from_text(&format!("resets{}{iso}", " ".repeat(20)), NOW),
            parse_iso_ms(iso),
            "the digits 20 characters after the word"
        );
        assert_eq!(
            reset_from_text(&format!("resets{}{iso}", " ".repeat(21)), NOW),
            None,
            "21 characters after the word is too far"
        );
    }

    #[test]
    fn a_local_time_without_an_offset_is_the_instant_its_local_clock_shows() {
        let utc = parse_naive("2026-11-25T18:30:00").unwrap().assume_utc();
        let offset = local_offset(utc).unwrap();
        let instant = utc - TimeDuration::seconds(i64::from(offset.whole_seconds()));
        assert_eq!(parse_iso_ms("2026-11-25T18:30:00"), Some(millis_of(instant)));
    }

    #[test]
    fn a_fraction_of_a_second_adds_its_milliseconds_to_the_instant() {
        let whole = parse_iso_ms("2026-11-25T18:30:00Z").unwrap();
        assert_eq!(parse_iso_ms("2026-11-25T18:30:00.250Z"), Some(whole + 250));
    }

    #[cfg(unix)]
    #[test]
    fn clock_time_is_the_local_hour_and_minute() {
        // POSIX: a zone five and a half hours east of UTC.
        const ZONE: &str = "XYZ-05:30";
        if std::env::var("TZ").is_ok_and(|tz| tz == ZONE) {
            assert_eq!(clock_time(parse_iso_ms("2026-11-25T18:35:00Z").unwrap()), "00:05");
            return;
        }
        // The zone is the process's, so this test runs again in a process of its own.
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "usage_limit::tests::clock_time_is_the_local_hour_and_minute"])
            .env("TZ", ZONE)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && report.contains("1 passed"), "{report}");
    }

    /// A zone whose UTC offset is `before` until the instant `at` (epoch seconds) and `after` from it on.
    fn zone_changing_at(at: i64, before: i32, after: i32) -> impl Fn(OffsetDateTime) -> Option<UtcOffset> {
        move |instant| UtcOffset::from_whole_seconds(if instant.unix_timestamp() < at { before } else { after }).ok()
    }

    #[test]
    fn a_local_clock_time_in_a_spring_forward_gap_is_no_instant() {
        // 2026-03-29 01:00 UTC: the clock jumps from 02:00 (UTC+1) to 03:00 (UTC+2), so 02:30 never shows.
        let jump = parse_naive("2026-03-29T01:00:00")
            .unwrap()
            .assume_utc()
            .unix_timestamp();
        let zone = zone_changing_at(jump, 3_600, 7_200);
        assert_eq!(
            local_instant_in(parse_naive("2026-03-29T02:30:00").unwrap(), zone),
            None
        );
    }

    #[test]
    fn a_local_clock_time_repeated_after_a_fall_back_is_its_earliest_instant() {
        // 2026-10-25 01:00 UTC: 02:30 shows twice, at 00:30 UTC (UTC+2) and 01:30 UTC (UTC+1); the earlier is meant.
        let fall = parse_naive("2026-10-25T01:00:00")
            .unwrap()
            .assume_utc()
            .unix_timestamp();
        let zone = zone_changing_at(fall, 7_200, 3_600);
        let naive = parse_naive("2026-10-25T02:30:00").unwrap();
        assert_eq!(
            local_instant_in(naive, zone),
            Some(millis_of(naive.assume_utc() - TimeDuration::hours(2)))
        );
    }

    #[test]
    fn a_local_clock_time_just_before_a_spring_forward_is_read_at_the_earlier_offset() {
        let jump = parse_naive("2026-03-29T01:00:00")
            .unwrap()
            .assume_utc()
            .unix_timestamp();
        let zone = zone_changing_at(jump, 3_600, 7_200);
        let naive = parse_naive("2026-03-29T00:30:00").unwrap();
        assert_eq!(
            local_instant_in(naive, zone),
            Some(millis_of(naive.assume_utc() - TimeDuration::hours(1)))
        );
    }

    #[test]
    fn a_zone_without_an_offset_change_reads_the_clock_as_utc() {
        let naive = parse_naive("2026-11-25T18:30:00").unwrap();
        let utc = |_: OffsetDateTime| UtcOffset::from_whole_seconds(0).ok();
        assert_eq!(local_instant_in(naive, utc), Some(millis_of(naive.assume_utc())));
    }
}
