//! Strict-limit state (Pi's `strict-tool-limits.js`): sessions whose strict tools Claude rejected for exceeding its
//! limits, and the test for such a rejection. The request rebuild lives in `anthropic.rs`.

use std::collections::{HashSet, VecDeque};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde_json::Value;

/// Sessions whose strict tools Claude rejected for exceeding its limits (Pi's `strict-tool-limits.js`): their later
/// requests send preferred strict tools non-strict right away. Insertion order is kept so the oldest entry is the
/// one dropped at the cap.
#[derive(Default)]
struct SessionSet {
    ids: HashSet<String>,
    order: VecDeque<String>,
}

/// Pi's `MAX_SESSIONS_OVER_STRICT_TOOL_LIMITS`.
const MAX_SESSIONS_OVER_STRICT_TOOL_LIMITS: usize = 10_000;

impl SessionSet {
    /// Adds `id` (an existing one keeps its place); over the cap, the oldest entries are dropped.
    fn insert(&mut self, id: &str) {
        if self.ids.insert(id.to_owned()) {
            self.order.push_back(id.to_owned());
        }
        while self.ids.len() > MAX_SESSIONS_OVER_STRICT_TOOL_LIMITS {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.ids.remove(&oldest);
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "session cleanup hook, not wired yet"))]
    fn clear(&mut self) {
        self.ids.clear();
        self.order.clear();
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "used by tests only"))]
    fn len(&self) -> usize {
        self.ids.len()
    }
}

/// The process-wide [`SessionSet`] of strict-limit sessions (Pi's `sessionsOverStrictToolLimits`).
static STRICT_LIMITED: LazyLock<Mutex<SessionSet>> = LazyLock::new(|| Mutex::new(SessionSet::default()));

/// True when an earlier request of `session` had its strict tools rejected for exceeding Claude's limits.
pub(crate) fn strict_limited(session: &str) -> bool {
    STRICT_LIMITED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(session)
}

/// Records that `session`'s strict tools exceeded Claude's limits (Pi's `markStrictToolLimitsExceeded`).
pub(crate) fn mark_strict_limited(session: &str) {
    STRICT_LIMITED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(session);
}

/// Pi's `isStrictToolLimitErrorMessage` on the answer Claude gives a request whose strict tools exceed its limits:
/// status 400, `invalid_request_error`, and one of the limit messages.
pub(crate) fn is_strict_limit_rejection(status: u16, body: &str) -> bool {
    const LIMITS: [&str; 3] = [
        "The compiled grammar is too large",
        "Too many strict tools (",
        "Schemas contains too many parameters with union types (",
    ];
    if status != 400 {
        return false;
    }
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    v["error"]["type"] == "invalid_request_error"
        && v["error"]["message"]
            .as_str()
            .is_some_and(|m| LIMITS.iter().any(|limit| m.contains(limit)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_set_caps_and_clears() {
        let mut set = SessionSet::default();
        set.insert("a");
        set.insert("b");
        set.insert("a"); // re-adding keeps the place and the count
        assert_eq!(set.len(), 2);
        for i in 0..MAX_SESSIONS_OVER_STRICT_TOOL_LIMITS - 1 {
            set.insert(&format!("s{i}"));
        }
        // one over the cap: the oldest, "a", goes
        assert_eq!(set.len(), MAX_SESSIONS_OVER_STRICT_TOOL_LIMITS);
        assert!(!set.contains("a"));
        assert!(set.contains("b"));
        assert!(set.contains("s0"));
        set.clear();
        assert_eq!(set.len(), 0);
        assert!(!set.contains("b"));
    }
}
