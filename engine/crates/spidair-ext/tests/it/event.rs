//! Tests for the host event names and payloads.

use std::collections::HashSet;

use serde_json::json;
use spidair_ext::event::{EventName, HostEvent};

#[test]
fn all_has_28_unique_wire_names() {
    assert_eq!(EventName::ALL.len(), 28);
    let names: HashSet<&str> = EventName::ALL.iter().map(|event| event.as_str()).collect();
    assert_eq!(names.len(), 28);
}

#[test]
fn parse_round_trips_every_event() {
    for event in EventName::ALL {
        assert_eq!(EventName::parse(event.as_str()), Some(event));
    }
    assert_eq!(EventName::parse("nope"), None);
}

#[test]
fn wire_names_match_pi() {
    assert_eq!(EventName::AgentSettled.as_str(), "agent_settled");
    assert_eq!(EventName::ThinkingLevelSelect.as_str(), "thinking_level_select");
}

#[test]
fn host_event_keeps_name_and_payload() {
    let payload = json!({ "text": "hello" });
    let event = HostEvent::new(EventName::Input, payload.clone());
    assert_eq!(event.name, EventName::Input);
    assert_eq!(event.payload, payload);
}

#[test]
fn event_names_serialize_as_their_wire_names_and_round_trip() {
    for event in EventName::ALL {
        let value = serde_json::to_value(event).expect("serialize");
        assert_eq!(value, json!(event.as_str()));
        let back: EventName = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, event);
    }
}

#[test]
fn host_event_round_trips_through_json() {
    let event = HostEvent::new(
        EventName::ToolCall,
        json!({ "toolName": "bash", "input": { "cmd": "ls" } }),
    );
    let text = serde_json::to_string(&event).expect("serialize");
    let back: HostEvent = serde_json::from_str(&text).expect("deserialize");
    assert_eq!(back, event);
}
