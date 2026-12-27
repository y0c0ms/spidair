//! Ids and timestamps in Pi's formats.
//!
//! Randomness comes from std's per-process random hasher keys (`RandomState`), mixed with the clock and a counter:
//! unique and unpredictable enough for ids, not for secrets.

use std::collections::hash_map::RandomState;
use std::fmt::Write;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unix time in milliseconds (what Pi's `Date.now()` gives).
pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    h.write_u128(nanos);
    h.finish()
}

fn random_bytes() -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&random_u64().to_le_bytes());
    b[8..].copy_from_slice(&random_u64().to_le_bytes());
    b
}

fn format_uuid(b: &[u8; 16]) -> String {
    let mut hex = String::with_capacity(32);
    for x in b {
        let _ = write!(hex, "{x:02x}");
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A random UUID v4 (`xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx`).
pub fn new_uuid_v4() -> String {
    let mut b = random_bytes();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

/// A time-ordered UUID v7 for `ms`: Pi's session id format (`createSessionId`).
pub fn uuid_v7_at(ms: u64) -> String {
    let mut b = random_bytes();
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

/// A new session id (UUID v7 for now).
pub fn new_session_id() -> String {
    uuid_v7_at(now_ms())
}

/// A new session entry id: 8 hex chars, like Pi's `randomUUID().slice(0, 8)`.
pub fn new_entry_id() -> String {
    let mut id = new_uuid_v4();
    id.truncate(8);
    id
}

/// A new entry id that `taken` rejects not; after 100 collisions a full UUID (Pi's `generateId`).
pub fn new_entry_id_unique(taken: impl Fn(&str) -> bool) -> String {
    for _ in 0..100 {
        let id = new_entry_id();
        if !taken(&id) {
            return id;
        }
    }
    new_uuid_v4()
}

/// A tool call id for providers that send none: `<name>_<ms>_<n>` (Pi's Gemini format).
pub fn new_tool_call_id(name: &str) -> String {
    format!("{name}_{}_{}", now_ms(), COUNTER.fetch_add(1, Ordering::Relaxed) + 1)
}

/// A new background job id: `job-` and 8 hex chars.
pub fn new_job_id() -> String {
    format!("job-{}", new_entry_id())
}

/// Days since 1970-01-01 to (year, month, day); H. Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// (year, month, day) to days since 1970-01-01; H. Hinnant's `days_from_civil`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `ms` as an ISO 8601 UTC string with milliseconds, like JS `toISOString()` (`2026-11-27T19:01:55.559Z`).
pub fn iso_timestamp(ms: u64) -> String {
    let ms = i64::try_from(ms).unwrap_or(i64::MAX);
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s, frac) = (rem / 3_600_000, rem / 60_000 % 60, rem / 1000 % 60, rem % 1000);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{frac:03}Z")
}

/// The current time as [`iso_timestamp`].
pub fn now_iso() -> String {
    iso_timestamp(now_ms())
}

/// Parses an ISO 8601 UTC timestamp as written by [`iso_timestamp`] (fraction optional, any precision; `Z` or
/// `+00:00`) back to Unix ms.
pub fn parse_iso_timestamp(s: &str) -> Option<u64> {
    let s = s.strip_suffix('Z').or_else(|| s.strip_suffix("+00:00"))?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.splitn(3, '-').map(str::parse::<i64>);
    let (y, mo, d) = (dp.next()?.ok()?, dp.next()?.ok()?, dp.next()?.ok()?);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut tp = hms.splitn(3, ':').map(str::parse::<i64>);
    let (h, mi, sec) = (tp.next()?.ok()?, tp.next()?.ok()?, tp.next()?.ok()?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let frac_ms = if frac.is_empty() {
        0
    } else {
        let digits: String = frac.chars().chain("000".chars()).take(3).collect();
        digits.parse::<i64>().ok()?
    };
    let ms = (days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec) * 1000 + frac_ms;
    u64::try_from(ms).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn is_hex(s: &str) -> bool {
        s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    #[test]
    fn entry_ids_are_8_hex_and_distinct() {
        let ids: HashSet<String> = (0..1000).map(|_| new_entry_id()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(ids.iter().all(|id| id.len() == 8 && is_hex(id)));
    }

    #[test]
    fn unique_entry_id_avoids_taken_and_falls_back() {
        let asked = std::cell::RefCell::new(Vec::new());
        let id = new_entry_id_unique(|id| {
            asked.borrow_mut().push(id.to_owned());
            asked.borrow().len() <= 2
        });
        assert_eq!(id.len(), 8);
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 3, "two taken ids, then a free one: {asked:?}");
        assert_eq!(id, asked[2], "the id given is the one found free");
        assert!(!asked[..2].contains(&id), "a taken id is not given: {asked:?}");
        let full = new_entry_id_unique(|_| true);
        assert_eq!(full.len(), 36);
    }

    #[test]
    fn uuid_formats() {
        let v4 = new_uuid_v4();
        let parts: Vec<&str> = v4.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts.iter().all(|p| is_hex(p)));
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
        // 0x01a2043a14e6 ms -> the session file name prefix seen in real sessions
        let v7 = uuid_v7_at(0x01a2_043a_14e6);
        assert!(v7.starts_with("01a2043a-14e6-7"), "{v7}");
        assert!(matches!(v7.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        let now = new_session_id();
        assert_eq!(now.len(), 36);
        assert_ne!(now, new_session_id());
    }

    #[test]
    fn tool_call_and_job_ids() {
        let a = new_tool_call_id("read");
        let b = new_tool_call_id("read");
        assert_ne!(a, b);
        let parts: Vec<&str> = a.split('_').collect();
        assert_eq!(parts[0], "read");
        assert!(parts[1].parse::<u64>().unwrap() > 1_700_000_000_000);
        assert!(parts[2].parse::<u64>().is_ok());
        let job = new_job_id();
        assert!(job.starts_with("job-") && job.len() == 12);
    }

    #[test]
    fn iso_round_trip() {
        assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_timestamp(1_795_806_115_559), "2026-11-27T19:01:55.559Z");
        assert_eq!(iso_timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
        for ms in [0, 951_782_400_000, 1_795_806_115_559, 4_102_444_800_123] {
            assert_eq!(parse_iso_timestamp(&iso_timestamp(ms)), Some(ms));
        }
        assert_eq!(
            parse_iso_timestamp("2026-11-24T00:19:49.632169197Z"),
            Some(1_795_479_589_632)
        );
        assert_eq!(
            parse_iso_timestamp("2026-11-24T00:19:49+00:00"),
            Some(1_795_479_589_000)
        );
        assert_eq!(parse_iso_timestamp("2026-11-24T00:19:49.5Z"), Some(1_795_479_589_500));
        for bad in [
            "",
            "2026-11-24",
            "2026-13-01T00:00:00Z",
            "2026-11-24T24:00:00Z",
            "x-1-1T0:0:0Z",
        ] {
            assert_eq!(parse_iso_timestamp(bad), None, "{bad}");
        }
        let now = now_ms();
        let parsed = parse_iso_timestamp(&now_iso()).unwrap();
        assert!(parsed >= now && parsed - now < 5000);
    }
}
