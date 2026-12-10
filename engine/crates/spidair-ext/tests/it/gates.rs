//! Tests for the once-per-turn gates (B8).

use serde_json::json;
use spidair_ext::event::EventName;
use spidair_ext::gates::{SettleGate, ThinkingGate};

// spec: agent_settled fires once per logical turn, with aborted set when the turn was aborted.
// The payload keeps the `type` key the fork's agent_settled_payload sets; extensions match on it.
#[test]
fn settle_fires_once_per_turn_with_aborted_true() {
    let mut gate = SettleGate::default();
    let event = gate.settle(1, true).expect("first settle fires");
    assert_eq!(event.name, EventName::AgentSettled);
    assert_eq!(event.payload, json!({ "type": "agent_settled", "aborted": true }));
    assert_eq!(event.payload["type"], "agent_settled", "type key mirrors the fork");
}

// spec: agent_settled fires once per logical turn, with aborted false for a normal turn.
#[test]
fn settle_fires_once_per_turn_with_aborted_false() {
    let mut gate = SettleGate::default();
    let event = gate.settle(1, false).expect("first settle fires");
    assert_eq!(event.name, EventName::AgentSettled);
    assert_eq!(event.payload["aborted"], false);
}

// spec: agent_settled fires after retries, so a retry of the same turn must not fire again.
#[test]
fn settle_retry_of_same_turn_does_not_fire() {
    let mut gate = SettleGate::default();
    assert!(gate.settle(7, false).is_some());
    assert!(gate.settle(7, false).is_none());
    assert!(gate.settle(7, true).is_none());
}

// spec: a later turn fires again.
#[test]
fn settle_later_turn_fires() {
    let mut gate = SettleGate::default();
    assert!(gate.settle(1, false).is_some());
    let event = gate.settle(2, true).expect("a later turn fires");
    assert_eq!(event.payload["aborted"], true);
}

// spec: an older turn does not fire after a newer one has settled.
#[test]
fn settle_older_turn_after_newer_does_not_fire() {
    let mut gate = SettleGate::default();
    assert!(gate.settle(5, false).is_some());
    assert!(gate.settle(4, false).is_none());
    assert!(gate.settle(5, false).is_none());
    assert!(gate.settle(6, false).is_some());
}

// spec: thinking_level_select fires only on a real change, carrying previous and new level.
#[test]
fn thinking_change_carries_previous_and_new() {
    let mut gate = ThinkingGate::default();
    assert!(gate.set(Some("off")).is_some());
    let event = gate.set(Some("high")).expect("a real change fires");
    assert_eq!(event.name, EventName::ThinkingLevelSelect);
    assert_eq!(
        event.payload,
        json!({ "type": "thinking_level_select", "level": "high", "previousLevel": "off" })
    );
}

// spec: thinking_level_select fires only on a real change; the same level yields nothing.
#[test]
fn thinking_same_level_is_none() {
    let mut gate = ThinkingGate::default();
    assert!(gate.set(Some("high")).is_some());
    assert!(gate.set(Some("high")).is_none());
    assert!(gate.set(None).is_some());
    assert!(gate.set(None).is_none());
}

// spec: thinking_level_select previousLevel is null when the level was unset.
#[test]
fn thinking_first_set_from_unset_has_null_previous() {
    let mut gate = ThinkingGate::default();
    let event = gate
        .set(Some("medium"))
        .expect("setting a level from unset is a change");
    assert_eq!(event.payload["level"], "medium");
    assert!(event.payload["previousLevel"].is_null());
}

// spec: going back to unset is a real change and fires with level null.
#[test]
fn thinking_back_to_unset_fires_with_null_level() {
    let mut gate = ThinkingGate::default();
    assert!(gate.set(Some("low")).is_some());
    let event = gate.set(None).expect("back to unset is a change");
    assert_eq!(
        event.payload,
        json!({ "type": "thinking_level_select", "level": null, "previousLevel": "low" })
    );
}
