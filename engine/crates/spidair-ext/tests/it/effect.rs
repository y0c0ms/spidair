//! Tests for the effect JSON shape: one `kind` tag per variant, and a round trip through JSON.

use serde_json::{Value, json};
use spidair_ext::effect::Effect;

fn notify() -> Effect {
    Effect::Notify {
        level: "info".to_string(),
        message: "hi".to_string(),
    }
}

fn send_message() -> Effect {
    Effect::SendMessage {
        text: "go on".to_string(),
        trigger_turn: true,
    }
}

fn block() -> Effect {
    Effect::Block {
        reason: "no".to_string(),
    }
}

fn append_entry() -> Effect {
    Effect::AppendEntry {
        entry_type: "note".to_string(),
        data: json!({ "n": 1 }),
    }
}

#[test]
fn notify_serializes_with_kind_and_fields() {
    // spec: EXT.md section 7 (effects: notify)
    assert_eq!(
        serde_json::to_value(notify()).unwrap(),
        json!({ "kind": "notify", "level": "info", "message": "hi" })
    );
}

#[test]
fn send_message_serializes_with_kind_and_fields() {
    // spec: EXT.md section 7 (effects: sendMessage with triggerTurn)
    assert_eq!(
        serde_json::to_value(send_message()).unwrap(),
        json!({ "kind": "send_message", "text": "go on", "trigger_turn": true })
    );
}

#[test]
fn block_serializes_with_kind_and_reason() {
    // spec: EXT.md section 7 (effects: block)
    assert_eq!(
        serde_json::to_value(block()).unwrap(),
        json!({ "kind": "block", "reason": "no" })
    );
}

#[test]
fn append_entry_serializes_with_kind_and_data() {
    // spec: EXT.md section 7 (effects: appendEntry)
    assert_eq!(
        serde_json::to_value(append_entry()).unwrap(),
        json!({ "kind": "append_entry", "entry_type": "note", "data": { "n": 1 } })
    );
}

#[test]
fn every_variant_round_trips_through_json() {
    // spec: EXT.md section 7 (effects cross the boundary as JSON)
    for effect in [notify(), send_message(), block(), append_entry()] {
        let text = serde_json::to_string(&effect).unwrap();
        let back: Effect = serde_json::from_str(&text).unwrap();
        assert_eq!(back, effect, "round trip of {text}");
    }
}

#[test]
fn unknown_kind_fails_to_deserialize() {
    // spec: EXT.md section 7 (effects: only the four known kinds)
    let value: Value = json!({ "kind": "teleport", "reason": "x" });
    assert!(serde_json::from_value::<Effect>(value).is_err());
}
