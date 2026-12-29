//! Dates in ISO-8601 without a date crate: enough to compare a release or merge time and to print `generatedAt`.

use std::time::{SystemTime, UNIX_EPOCH};

const DAY_MS: i64 = 86_400_000;

/// Epoch milliseconds now (0 if the clock is before 1970).
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn digits(s: &str) -> Option<i64> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Epoch milliseconds of an ISO-8601 date or timestamp (`YYYY-MM-DD`, optionally `THH:MM:SS[.fff][Z|±HH:MM]`).
/// `None` when it is not one. A date without a time is midnight UTC.
#[expect(
    clippy::cognitive_complexity,
    reason = "one ISO-8601 parser with the date, time, fraction and zone branches"
)]
pub(crate) fn parse_iso_date_ms(text: &str) -> Option<i64> {
    let s = text.trim();
    if s.len() < 10 {
        return None;
    }
    let year = digits(s.get(0..4)?)?;
    if s.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let month = digits(s.get(5..7)?)?;
    if s.as_bytes().get(7) != Some(&b'-') {
        return None;
    }
    let day = digits(s.get(8..10)?)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms = days_from_civil(year, month, day) * DAY_MS;
    let rest = &s[10..];
    if rest.is_empty() {
        return Some(ms);
    }
    let rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    let hh = digits(rest.get(0..2)?)?;
    let mm = digits(rest.get(3..5)?)?;
    let ss = digits(rest.get(6..8)?).unwrap_or(0);
    if rest.as_bytes().get(2) != Some(&b':') || rest.as_bytes().get(5) != Some(&b':') {
        return None;
    }
    ms += hh * 3_600_000 + mm * 60_000 + ss * 1000;
    let mut tail = &rest[8..];
    if let Some(fraction) = tail.strip_prefix('.') {
        let end = fraction.find(|c: char| !c.is_ascii_digit()).unwrap_or(fraction.len());
        let frac = &fraction[..end];
        if !frac.is_empty() {
            let mut padded = frac.chars().take(3).collect::<String>();
            while padded.len() < 3 {
                padded.push('0');
            }
            if let Ok(n) = padded.parse::<i64>() {
                ms += n;
            }
        }
        tail = &fraction[end..];
    }
    if tail.is_empty() {
        return Some(ms);
    }
    if tail.len() >= 5 && (tail.starts_with('+') || tail.starts_with('-')) {
        let sign = if tail.starts_with('+') { 1 } else { -1 };
        let oh = digits(tail.get(1..3)?)?;
        let om = digits(tail.get(4..6)?)?;
        return Some(ms - sign * (oh * 3_600_000 + om * 60_000));
    }
    // Time zone names are not parsed; a timestamp with an unknown tail is not a date.
    if tail.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Some(ms);
    }
    None
}

/// ISO-8601 UTC of epoch milliseconds (`YYYY-MM-DDTHH:MM:SS.mmmZ`), as Node's `toISOString` writes it.
pub(crate) fn iso_string(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rem = ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600_000;
    let minute = rem % 3_600_000 / 60_000;
    let second = rem % 60_000 / 1000;
    let millis = rem % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// The first ten characters (the day) of an ISO date, if it has one.
pub(crate) fn day_of(iso: &str) -> Option<&str> {
    (iso.len() >= 10).then(|| &iso[..10])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_compare() {
        assert_eq!(parse_iso_date_ms("1970-01-01"), Some(0));
        assert_eq!(parse_iso_date_ms("2026-11-28T00:00:00.000Z"), Some(1_795_824_000_000));
        assert_eq!(
            parse_iso_date_ms("2026-11-28T00:00:00.000Z"),
            parse_iso_date_ms("2026-11-28T02:00:00+02:00")
        );
        assert_eq!(parse_iso_date_ms("2026-11-28T00:00:00.123Z"), Some(1_795_824_000_123));
        assert_eq!(iso_string(1_795_824_000_000), "2026-11-28T00:00:00.000Z");
        assert_eq!(day_of("2026-11-04T02:14:10Z"), Some("2026-11-04"));
        assert_eq!(parse_iso_date_ms("not a date"), None);
    }

    #[test]
    fn dates_round_trip_and_compare_more_cases() {
        for (iso, ms) in [
            ("1969-12-31T23:59:59.999Z", -1),
            ("1900-03-01T00:00:00.000Z", -2_203_891_200_000),
            ("2000-02-29T12:34:56.789Z", 951_827_696_789),
            ("2024-02-29T00:00:00.000Z", 1_709_164_800_000),
            ("2024-03-01T00:00:00.000Z", 1_709_251_200_000),
            ("2026-01-01T12:34:56.789Z", 1_767_270_896_789),
            ("2026-03-05T00:00:00.000Z", 1_772_668_800_000),
            ("2026-12-29T10:00:00.000Z", 1_798_538_400_000),
            ("0000-01-01T00:00:00.000Z", -62_167_219_200_000),
        ] {
            assert_eq!(parse_iso_date_ms(iso), Some(ms), "parse {iso}");
            assert_eq!(iso_string(ms), iso, "format {ms}");
        }
    }

    #[test]
    fn date_parser_rejects_and_accepts_edge_shapes_exactly() {
        for bad in [
            "2026-13-01",
            "2026-01-32",
            "2026-01-01T12-00:00Z",
            "2026-01-01T12:00-00Z",
            "2026-01-01T12:00:00 12345",
            "2026-01-01T12:00:00 nope",
            "2026-01-01T",
            "short",
        ] {
            assert_eq!(parse_iso_date_ms(bad), None, "{bad}");
        }
        assert_eq!(parse_iso_date_ms("0000-01-01"), Some(-62_167_219_200_000));
        assert_eq!(parse_iso_date_ms("2026-01-01T12:34:56Z"), Some(1_767_270_896_000));
        assert_eq!(parse_iso_date_ms("2026-01-01T00:00:00.1Z"), Some(1_767_225_600_100));
        assert_eq!(parse_iso_date_ms("2026-01-01T00:00:00.12Z"), Some(1_767_225_600_120));
        assert_eq!(parse_iso_date_ms("2026-01-01T00:00:00.123Z"), Some(1_767_225_600_123));
        assert_eq!(parse_iso_date_ms("2026-01-01T00:00:00.1239Z"), Some(1_767_225_600_123));
        assert_eq!(parse_iso_date_ms("2026-01-01T00:00:00z"), Some(1_767_225_600_000));
        assert_eq!(parse_iso_date_ms("2026-01-01T12:00:00+02:30"), Some(1_767_259_800_000));
        assert_eq!(parse_iso_date_ms("2024-02-29T23:59:58-05:30"), Some(1_709_270_998_000));
        assert_eq!(parse_iso_date_ms("2026-01-01T12:00:00"), Some(1_767_268_800_000));
    }

    #[test]
    fn now_ms_is_a_real_epoch_time() {
        let n = now_ms();
        assert!(n > 1_700_000_000_000 && n < 2_000_000_000_000, "{n}");
    }
}
