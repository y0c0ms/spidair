//! Session ids and session file names in Pi's format (`pi-coding-agent` `session-manager`).
//!
//! The id is a UUID v7 from a process-wide monotonic generator, like Pi's `uuidv7` (`pi-ai` `utils/uuid.js`): 48 bits
//! of unix milliseconds (never behind the previous id), a 41-bit sequence that goes up by one per id (so ids made in
//! the same millisecond still sort in creation order), then random bits. The file name is `<timestamp>_<id>.jsonl`
//! where the timestamp is the header's ISO time with `:` and `.` replaced by `-` (`session-manager.js` `newSession`).

use std::collections::hash_map::RandomState;
use std::fmt::Write;
use std::hash::{BuildHasher, Hasher};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Largest timestamp a UUID v7 holds (48 bits).
const MAX_MS: u64 = 0xffff_ffff_ffff;
/// Largest sequence value (41 bits).
const MAX_SEQ: u64 = (1 << 41) - 1;

/// The last id's (milliseconds, sequence); `None` until the first id seeds the sequence.
static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);

fn random_u64() -> u64 {
    let mut h = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    h.write_u128(nanos);
    h.finish()
}

/// The next (milliseconds, sequence) pair: the clock, but never behind the previous id, and the sequence goes up.
fn next_slot(now_ms: u64) -> (u64, u64) {
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let slot = match *last {
        None => (now_ms, random_u64() & (MAX_SEQ >> 1)),
        // Sequence exhausted (2^41 ids in one run): move the clock one millisecond on and restart the sequence.
        Some((ms, seq)) if seq == MAX_SEQ => (ms.max(now_ms) + 1, 0),
        Some((ms, seq)) => (ms.max(now_ms), seq + 1),
    };
    let slot = (slot.0.min(MAX_MS), slot.1);
    *last = Some(slot);
    slot
}

/// A UUID v7 `xxxxxxxx-xxxx-7xxx-yxxx-xxxxxxxxxxxx` from the clock now (Pi's `uuidv7()`).
pub fn new_session_id() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let now_ms = u64::try_from(now.as_millis()).unwrap_or(u64::MAX);
    let (ms, seq) = next_slot(now_ms);
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    // The 41-bit sequence is split over bytes 6 to 11, as Pi lays it out. Its top bits sit under the version and
    // variant bits; the lowest bit of byte 11 is random.
    b[6] = 0x70 | u8::try_from((seq >> 37) & 0x0f).unwrap_or(0);
    b[7] = u8::try_from((seq >> 29) & 0xff).unwrap_or(0);
    b[8] = 0x80 | u8::try_from((seq >> 23) & 0x3f).unwrap_or(0);
    b[9] = u8::try_from((seq >> 15) & 0xff).unwrap_or(0);
    b[10] = u8::try_from((seq >> 7) & 0xff).unwrap_or(0);
    b[11] = u8::try_from((seq & 0x7f) << 1).unwrap_or(0) | u8::try_from(random_u64() & 1).unwrap_or(0);
    b[12..].copy_from_slice(&random_u64().to_be_bytes()[..4]);
    format_uuid(&b)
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

/// A session file name for `timestamp` (the header's ISO time) and `id`: `<timestamp>_<id>.jsonl` with `:` and `.`
/// in the timestamp replaced by `-` (Pi's `newSession`). The stem is 24 bytes of time, then `_`, then the uuid.
pub(crate) fn session_file_name(timestamp: &str, id: &str) -> String {
    format!("{}_{id}.jsonl", timestamp.replace([':', '.'], "-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn ms_of(id: &str) -> u64 {
        u64::from_str_radix(&id.replace('-', "")[..12], 16).unwrap()
    }

    #[test]
    fn ids_are_v7_with_rfc_variant() {
        for _ in 0..200 {
            let id = new_session_id();
            assert_eq!(id.len(), 36);
            assert_eq!(&id[14..15], "7", "{id}");
            assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
            assert!(
                id.bytes()
                    .all(|c| c == b'-' || c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
                "{id}"
            );
        }
    }

    #[test]
    fn ids_made_in_one_millisecond_still_increase() {
        // A tight loop puts many ids in the same millisecond: their sequence must keep them in order and unique.
        let ids: Vec<String> = (0..5000).map(|_| new_session_id()).collect();
        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "ids not in creation order");
    }

    #[test]
    fn ids_never_go_back_in_time() {
        let before = ms_of(&new_session_id());
        let later = next_slot(before.saturating_sub(10_000));
        assert!(later.0 >= before, "clock going back must not move the id back");
    }

    #[test]
    fn file_name_matches_pi_shape() {
        let name = session_file_name("2026-11-28T18:20:30.270Z", "01a22363-0000-7000-8000-000000000000");
        assert_eq!(
            name,
            "2026-11-28T18-20-30-270Z_01a22363-0000-7000-8000-000000000000.jsonl"
        );
        assert_eq!(name[..24].len(), 24);
    }
}
