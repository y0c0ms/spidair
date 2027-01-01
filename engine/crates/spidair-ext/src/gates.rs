//! Once-per-turn gates: `agent_settled` and `thinking_level_select`.
//!
//! Both gates decide whether a host event fires at all. The payloads mirror the fork
//! (`src/agent.rs` `agent_settled_payload` and `thinking_level_select_payload`), so extensions see the same JSON.
//! That includes the `type` key (`"agent_settled"` / `"thinking_level_select"`), which the fork sets too. It is kept
//! on purpose: extensions match on it the same way they do against the fork.

use serde_json::{Value, json};

use crate::event::{EventName, HostEvent};

/// Fires `agent_settled` once per logical turn.
///
/// Remembers the last settled turn. A retry of that turn, or any older turn, returns `None`.
#[derive(Debug, Default)]
pub struct SettleGate {
    last_settled: Option<u64>,
}

impl SettleGate {
    /// Records that `turn` settled. Returns the `agent_settled` event only when `turn` is newer than the last settled
    /// turn. `aborted` is true when the settled turn ended by abort. The payload is
    /// `{ "type": "agent_settled", "aborted": <bool> }`, the fork's `agent_settled_payload` shape, `type` included.
    pub fn settle(&mut self, turn: u64, aborted: bool) -> Option<HostEvent> {
        if self.last_settled.is_some_and(|last| turn <= last) {
            return None;
        }
        self.last_settled = Some(turn);
        Some(HostEvent::new(
            EventName::AgentSettled,
            json!({ "type": "agent_settled", "aborted": aborted }),
        ))
    }
}

/// Fires `thinking_level_select` only on a real change of the effective level.
///
/// Remembers the current level. `None` means no level is set.
#[derive(Debug, Default)]
pub struct ThinkingGate {
    current: Option<String>,
}

impl ThinkingGate {
    /// Sets the effective level to `level` (`None` = unset). Returns the `thinking_level_select` event only when the
    /// level changes. `previousLevel` is `null` when the level was unset.
    pub fn set(&mut self, level: Option<&str>) -> Option<HostEvent> {
        if self.current.as_deref() == level {
            return None;
        }
        let previous = self.current.take();
        self.current = level.map(str::to_owned);
        Some(HostEvent::new(
            EventName::ThinkingLevelSelect,
            thinking_payload(previous.as_deref(), level),
        ))
    }
}

/// Builds the `thinking_level_select` payload with the fork's key names.
fn thinking_payload(previous: Option<&str>, level: Option<&str>) -> Value {
    json!({
        "type": "thinking_level_select",
        "level": level,
        "previousLevel": previous,
    })
}
