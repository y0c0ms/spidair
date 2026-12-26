//! Maps agent events to Pi's RPC event lines.
//!
//! Each `AgentEvent` becomes the Pi event object that `pi --mode rpc` writes to stdout (Pi's `toJsonEvent` in
//! `modes/json-event.js`, and the `agent-loop.js` emitters). The engine serialises `AgentEvent` with Pi's names
//! already, so most events pass through. The mapping changes only what Pi's wire format changes: `message_update`
//! gets a top-level `usage` and loses its `partial`, `toolcall_start` gets `toolName`, the `error` event carries
//! `error`, and `tool_execution_end` carries `isError` next to `result`. `job_started` and `job_finished` are
//! spidair-only extensions (Pi has no background jobs).

use serde_json::{Map, Value, json};
use spidair_types::AgentEvent;

/// The Pi event lines (JSON objects, without the trailing newline) for one agent event.
///
/// Pass-through: `agent_start`, `agent_end`, `turn_start`, `turn_end`, `message_start`, `message_end`,
/// `tool_execution_start` and `tool_execution_update` keep the engine's wire shape (Pi's names and fields). In
/// `message_update`, `usage` is set from the event when it carries one (a `usage` event, or the message of a
/// `done` / `error` event); the streaming events carry no message, so Pi's per-event `usage` is omitted there.
/// `partial` is dropped (the engine never sends it), `toolcall_start` gets `toolName` in place of `name`, and
/// the `error` event's `message` becomes `error` (its `retryable` flag is dropped: Pi has none). In
/// `tool_execution_update` and `tool_execution_end`, `isError` leaves the result and becomes a top-level field
/// (Pi's `AgentToolResult` has none). `job_started`, `job_finished`, `request_wait` and `request_wait_end` (a model
/// request that waits for a usage window or a refusal) are spidair extensions and pass through.
/// The server adds `agent_settled` and command responses; compaction and retry events are not produced. `queue_update`
/// is the engine's `QueueUpdate` as it is (Pi's names and fields).
pub fn map_event(event: &AgentEvent) -> Vec<Value> {
    // Serialising these types cannot fail (string keys, no custom serialisers); nothing is emitted otherwise.
    let Ok(Value::Object(mut obj)) = serde_json::to_value(event) else {
        return Vec::new();
    };
    let line = match event {
        AgentEvent::MessageUpdate { .. } => message_update(&mut obj),
        AgentEvent::ToolExecutionUpdate { .. } => {
            if let Some(partial) = obj.get_mut("partialResult") {
                take_is_error(partial);
            }
            Value::Object(obj)
        }
        AgentEvent::ToolExecutionEnd { .. } => {
            let is_error = obj.get_mut("result").is_some_and(take_is_error);
            obj.insert("isError".into(), json!(is_error));
            Value::Object(obj)
        }
        _ => Value::Object(obj),
    };
    vec![line]
}

/// Pi's `message_update`: `usage` (when known) and the streaming event as Pi writes it.
fn message_update(obj: &mut Map<String, Value>) -> Value {
    let ev = obj.remove("assistantMessageEvent").unwrap_or(Value::Null);
    let usage = assistant_usage(&ev);
    let mut out = Map::new();
    out.insert("type".into(), json!("message_update"));
    if let Some(usage) = usage {
        out.insert("usage".into(), usage);
    }
    out.insert("assistantMessageEvent".into(), pi_assistant_event(ev));
    Value::Object(out)
}

/// The usage an assistant event carries: a `usage` event's own counts, or the final message's usage.
fn assistant_usage(ev: &Value) -> Option<Value> {
    match ev.get("type")?.as_str()? {
        "usage" => ev.get("usage").cloned(),
        "done" | "error" => ev.get("message")?.get("usage").cloned(),
        _ => None,
    }
}

/// Converts an engine `AssistantEvent` to Pi's `assistantMessageEvent` (Pi's `toJsonAssistantMessageEvent`).
fn pi_assistant_event(mut ev: Value) -> Value {
    let Value::Object(m) = &mut ev else {
        return ev;
    };
    m.remove("partial");
    match m.get("type").and_then(Value::as_str) {
        Some("toolcall_start") => {
            // Pi adds the call id and name from the partial message; the engine event already has both.
            if let Some(name) = m.remove("name") {
                m.insert("toolName".into(), name);
            }
        }
        Some("error") => {
            if let Some(message) = m.remove("message") {
                m.insert("error".into(), message);
            }
            m.remove("retryable");
        }
        _ => {}
    }
    ev
}

/// Removes `isError` from a tool output (Pi's `AgentToolResult` has no such field) and returns its value.
fn take_is_error(result: &mut Value) -> bool {
    result
        .as_object_mut()
        .and_then(|m| m.remove("isError"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::from_value;

    /// An engine event from its wire JSON.
    fn wire(v: Value) -> AgentEvent {
        from_value(v).expect("engine wire JSON")
    }

    fn one(v: Value) -> Value {
        let mut lines = map_event(&wire(v));
        assert_eq!(lines.len(), 1);
        lines.remove(0)
    }

    fn usage() -> Value {
        json!({
            "input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 15,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        })
    }

    fn assistant(stop: &str) -> Value {
        json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "hi"}],
            "api": "anthropic-messages",
            "provider": "anthropic",
            "model": "m",
            "usage": usage(),
            "stopReason": stop,
            "timestamp": 2
        })
    }

    #[test]
    fn agent_start_and_turn_start_pass_through() {
        assert_eq!(one(json!({"type": "agent_start"})), json!({"type": "agent_start"}));
        assert_eq!(one(json!({"type": "turn_start"})), json!({"type": "turn_start"}));
    }

    #[test]
    fn agent_end_carries_messages() {
        let user = json!({"role": "user", "content": "hi", "timestamp": 1});
        assert_eq!(
            one(json!({"type": "agent_end", "messages": [user]})),
            json!({"type": "agent_end", "messages": [user]})
        );
    }

    #[test]
    fn turn_end_carries_message_and_tool_results() {
        let tool_result = json!({
            "role": "toolResult", "toolCallId": "c1", "toolName": "bash",
            "content": [{"type": "text", "text": "ok"}], "isError": false, "timestamp": 3
        });
        let got = one(json!({
            "type": "turn_end", "message": assistant("toolUse"), "toolResults": [tool_result]
        }));
        assert_eq!(
            got,
            json!({"type": "turn_end", "message": assistant("toolUse"), "toolResults": [tool_result]})
        );
    }

    #[test]
    fn message_start_and_end_carry_message() {
        let user = json!({"role": "user", "content": "hi", "timestamp": 1});
        assert_eq!(
            one(json!({"type": "message_start", "message": user})),
            json!({"type": "message_start", "message": user})
        );
        assert_eq!(
            one(json!({"type": "message_end", "message": user})),
            json!({"type": "message_end", "message": user})
        );
    }

    #[test]
    fn message_update_text_delta_has_no_usage_and_drops_partial() {
        let got = one(json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "hi", "partial": {}}
        }));
        assert_eq!(
            got,
            json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "hi"}
            })
        );
    }

    #[test]
    fn message_update_toolcall_start_gets_id_and_tool_name() {
        let got = one(json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "toolcall_start", "contentIndex": 1, "id": "c1", "name": "bash", "partial": {}}
        }));
        assert_eq!(
            got,
            json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "toolcall_start", "contentIndex": 1, "id": "c1", "toolName": "bash"}
            })
        );
    }

    #[test]
    fn message_update_toolcall_delta_and_end_pass_through() {
        let call = json!({"id": "c1", "name": "bash", "arguments": {"command": "ls"}});
        assert_eq!(
            one(json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "toolcall_delta", "contentIndex": 1, "delta": "{\"a\""}
            })),
            json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "toolcall_delta", "contentIndex": 1, "delta": "{\"a\""}
            })
        );
        assert_eq!(
            one(json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "toolcall_end", "contentIndex": 1, "toolCall": call}
            })),
            json!({
                "type": "message_update",
                "assistantMessageEvent": {"type": "toolcall_end", "contentIndex": 1, "toolCall": call}
            })
        );
    }

    #[test]
    fn message_update_usage_event_sets_top_level_usage() {
        let got = one(json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "usage", "usage": usage()}
        }));
        assert_eq!(
            got,
            json!({
                "type": "message_update",
                "usage": usage(),
                "assistantMessageEvent": {"type": "usage", "usage": usage()}
            })
        );
    }

    #[test]
    fn message_update_done_takes_usage_from_message() {
        let got = one(json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "done", "reason": "stop", "message": assistant("stop")}
        }));
        assert_eq!(
            got,
            json!({
                "type": "message_update",
                "usage": usage(),
                "assistantMessageEvent": {"type": "done", "reason": "stop", "message": assistant("stop")}
            })
        );
    }

    #[test]
    fn message_update_error_renames_message_to_error_and_drops_retryable() {
        let got = one(json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "error", "reason": "error", "message": assistant("error"), "retryable": true
            }
        }));
        assert_eq!(
            got,
            json!({
                "type": "message_update",
                "usage": usage(),
                "assistantMessageEvent": {"type": "error", "reason": "error", "error": assistant("error")}
            })
        );
    }

    #[test]
    fn tool_execution_start_passes_through() {
        assert_eq!(
            one(
                json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {"command": "ls"}})
            ),
            json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {"command": "ls"}})
        );
    }

    #[test]
    fn tool_execution_update_strips_is_error_from_partial_result() {
        let got = one(json!({
            "type": "tool_execution_update", "toolCallId": "c", "toolName": "bash",
            "partialResult": {"content": [{"type": "text", "text": "half"}], "isError": false}
        }));
        assert_eq!(
            got,
            json!({
                "type": "tool_execution_update", "toolCallId": "c", "toolName": "bash",
                "partialResult": {"content": [{"type": "text", "text": "half"}]}
            })
        );
    }

    #[test]
    fn tool_execution_end_lifts_is_error_next_to_result() {
        let got = one(json!({
            "type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
            "result": {"content": [{"type": "text", "text": "boom"}], "isError": true}, "durationMs": 12
        }));
        assert_eq!(
            got,
            json!({
                "type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
                "result": {"content": [{"type": "text", "text": "boom"}]}, "isError": true, "durationMs": 12
            })
        );
    }

    #[test]
    fn tool_execution_end_success_has_is_error_false() {
        let got = one(json!({
            "type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
            "result": {"content": [{"type": "text", "text": "ok"}], "isError": false}
        }));
        assert_eq!(
            got,
            json!({
                "type": "tool_execution_end", "toolCallId": "c", "toolName": "bash",
                "result": {"content": [{"type": "text", "text": "ok"}]}, "isError": false
            })
        );
    }

    #[test]
    fn job_started_is_a_spidair_extension() {
        assert_eq!(
            one(json!({"type": "job_started", "jobId": "job-1", "toolCallId": "c", "summary": "sleep 60"})),
            json!({"type": "job_started", "jobId": "job-1", "toolCallId": "c", "summary": "sleep 60"})
        );
    }

    #[test]
    fn job_finished_is_a_spidair_extension() {
        assert_eq!(
            one(json!({
                "type": "job_finished", "jobId": "job-1",
                "result": {"content": [{"type": "text", "text": "done"}], "isError": false}
            })),
            json!({
                "type": "job_finished", "jobId": "job-1",
                "result": {"content": [{"type": "text", "text": "done"}], "isError": false}
            })
        );
    }
}
