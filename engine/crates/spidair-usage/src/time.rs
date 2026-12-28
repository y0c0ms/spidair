//! Reset times: RFC 3339 parsing and the latest exhausted window (usage-wait's rule).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::types::UsageWindow;

/// A window at or above this percentage counts as exhausted (usage-wait `EXHAUSTED_PCT`).
const EXHAUSTED_PCT: u8 = 99;

/// Epoch milliseconds of `t` (negative before the epoch).
pub(crate) fn epoch_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

/// An RFC 3339 date-time with a `Z` or `±HH:MM` offset, as epoch ms (Node's `Date.parse` for these). A string without
/// an offset, or one that is not a date-time, gives `None`.
pub(crate) fn parse_ms(s: &str) -> Option<i64> {
    let at = OffsetDateTime::parse(s.trim(), &Rfc3339).ok()?;
    // Floor division: a time before the epoch with a fraction still rounds down, as `Date.parse` does.
    i64::try_from(at.unix_timestamp_nanos().div_euclid(1_000_000)).ok()
}

/// The latest reset among the exhausted windows that report one, as a time.
///
/// A window counts as exhausted when it is at 99 % or more, or its detail is `rate-limited`. Windows without a
/// parseable reset are skipped. `None` when no exhausted window has one. (Node: `exhaustedResetAt`.)
pub fn latest_exhausted_reset(windows: &[UsageWindow]) -> Option<SystemTime> {
    let latest = windows
        .iter()
        .filter(|w| w.utilization_pct >= EXHAUSTED_PCT || w.detail.as_deref() == Some("rate-limited"))
        .filter_map(|w| parse_ms(w.resets_at.as_deref()?))
        .max()?;
    UNIX_EPOCH.checked_add(Duration::from_millis(u64::try_from(latest).ok()?))
}
