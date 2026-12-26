//! Exact JSON shape of every effect variant, and a round trip for each.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use spidair_ext::effect::Effect;

fn all() -> Vec<(Effect, Value)> {
    let mut cases = messages_and_entries();
    cases.extend(ui_and_host_calls());
    cases.push(file_issue_call());
    cases.extend(run_process_calls());
    cases.extend(notice_and_withdrawal());
    cases
}

fn notice_and_withdrawal() -> Vec<(Effect, Value)> {
    vec![
        (
            Effect::SystemNotice {
                text: "note".to_string(),
            },
            json!({ "kind": "system_notice", "text": "note" }),
        ),
        (
            Effect::WithdrawQueued {
                texts: vec!["one".to_string()],
            },
            json!({ "kind": "withdraw_queued", "texts": ["one"] }),
        ),
    ]
}

/// The place of a variant in the table. A new variant does not compile until it is named here.
fn ordinal(effect: &Effect) -> usize {
    match effect {
        Effect::Notify { .. } => 0,
        Effect::Log { .. } => 1,
        Effect::SendMessage { .. } => 2,
        Effect::SystemNotice { .. } => 3,
        Effect::WithdrawQueued { .. } => 4,
        Effect::Block { .. } => 5,
        Effect::AppendEntry { .. } => 6,
        Effect::SendUserMessage { .. } => 7,
        Effect::SetStatus { .. } => 8,
        Effect::SetWidget { .. } => 9,
        Effect::Abort {} => 10,
        Effect::EventsEmit { .. } => 11,
        Effect::RegisterTool { .. } => 12,
        Effect::RegisterCommand { .. } => 13,
        Effect::RunProcess { .. } => 14,
        Effect::FileIssue { .. } => 15,
        Effect::Unsupported { .. } => 16,
    }
}

fn run_process_calls() -> Vec<(Effect, Value)> {
    vec![
        (
            Effect::RunProcess {
                program: "herdr".to_string(),
                args: vec!["pane".to_string()],
                env: BTreeMap::new(),
                timeout_ms: 2000,
            },
            json!({ "kind": "run_process", "program": "herdr", "args": ["pane"], "timeout_ms": 2000 }),
        ),
        (
            Effect::RunProcess {
                program: "herdr".to_string(),
                args: vec!["pane".to_string()],
                env: [("HERDR_SOCKET_PATH".to_string(), "/run/herdr.sock".to_string())].into(),
                timeout_ms: 2000,
            },
            json!({
                "kind": "run_process",
                "program": "herdr",
                "args": ["pane"],
                "env": { "HERDR_SOCKET_PATH": "/run/herdr.sock" },
                "timeout_ms": 2000
            }),
        ),
    ]
}

fn messages_and_entries() -> Vec<(Effect, Value)> {
    vec![
        (
            Effect::Notify {
                level: "info".to_string(),
                message: "hi".to_string(),
            },
            json!({ "kind": "notify", "level": "info", "message": "hi" }),
        ),
        (
            Effect::Log {
                message: "pane file kept".to_string(),
            },
            json!({ "kind": "log", "message": "pane file kept" }),
        ),
        (
            Effect::SendMessage {
                text: "go on".to_string(),
                trigger_turn: true,
            },
            json!({ "kind": "send_message", "text": "go on", "trigger_turn": true }),
        ),
        (
            Effect::Block {
                reason: "no".to_string(),
            },
            json!({ "kind": "block", "reason": "no" }),
        ),
        (
            Effect::AppendEntry {
                entry_type: "note".to_string(),
                data: json!({ "n": 1 }),
            },
            json!({ "kind": "append_entry", "entry_type": "note", "data": { "n": 1 } }),
        ),
    ]
}

fn file_issue_call() -> (Effect, Value) {
    (
        Effect::FileIssue {
            base_url: "http://forge.test:3000".to_string(),
            repo: "y0c0ms/spidair".to_string(),
            token_file: "~/.config/spidair/forgejo-issues.token".to_string(),
            label: "feedback".to_string(),
            label_color: "#ca8a04".to_string(),
            title: "feedback: read".to_string(),
            body: "**Cost:** tokens".to_string(),
            comment: "**Cost:** both".to_string(),
        },
        json!({
            "kind": "file_issue",
            "base_url": "http://forge.test:3000",
            "repo": "y0c0ms/spidair",
            "token_file": "~/.config/spidair/forgejo-issues.token",
            "label": "feedback",
            "label_color": "#ca8a04",
            "title": "feedback: read",
            "body": "**Cost:** tokens",
            "comment": "**Cost:** both"
        }),
    )
}

fn ui_and_host_calls() -> Vec<(Effect, Value)> {
    vec![
        (
            Effect::SendUserMessage {
                text: "hello".to_string(),
                deliver_as: Some("followUp".to_string()),
            },
            json!({ "kind": "send_user_message", "text": "hello", "deliver_as": "followUp" }),
        ),
        (
            Effect::SendUserMessage {
                text: "hello".to_string(),
                deliver_as: None,
            },
            json!({ "kind": "send_user_message", "text": "hello", "deliver_as": null }),
        ),
        (
            Effect::SetStatus {
                key: "build".to_string(),
                text: Some("ok".to_string()),
            },
            json!({ "kind": "set_status", "key": "build", "text": "ok" }),
        ),
        (
            Effect::SetStatus {
                key: "build".to_string(),
                text: None,
            },
            json!({ "kind": "set_status", "key": "build", "text": null }),
        ),
        (
            Effect::SetWidget {
                key: "tasks".to_string(),
                lines: json!(["a", "b"]),
            },
            json!({ "kind": "set_widget", "key": "tasks", "lines": ["a", "b"] }),
        ),
        (
            Effect::SetWidget {
                key: "tasks".to_string(),
                lines: Value::Null,
            },
            json!({ "kind": "set_widget", "key": "tasks", "lines": null }),
        ),
        (Effect::Abort {}, json!({ "kind": "abort" })),
        (
            Effect::EventsEmit {
                channel: "job.done".to_string(),
                data: json!({ "id": 7 }),
            },
            json!({ "kind": "events_emit", "channel": "job.done", "data": { "id": 7 } }),
        ),
        (
            Effect::RegisterTool {
                name: "grep".to_string(),
            },
            json!({ "kind": "register_tool", "name": "grep" }),
        ),
        (
            Effect::RegisterCommand {
                name: "plan".to_string(),
            },
            json!({ "kind": "register_command", "name": "plan" }),
        ),
        (
            Effect::Unsupported {
                detail: "pi.someThing()".to_string(),
            },
            json!({ "kind": "unsupported", "detail": "pi.someThing()" }),
        ),
    ]
}

#[test]
fn every_variant_serializes_to_its_exact_shape() {
    // spec: EXT.md section 7 (effects: one kind tag per variant, same names as the Node replay side)
    for (effect, expected) in all() {
        assert_eq!(serde_json::to_value(&effect).unwrap(), expected, "{effect:?}");
    }
    let covered: std::collections::BTreeSet<usize> = all().iter().map(|(effect, _)| ordinal(effect)).collect();
    assert_eq!(covered, (0..17).collect(), "every variant is in the table");
}

#[test]
fn every_variant_round_trips_through_json() {
    // spec: EXT.md section 7 (effects cross the boundary as JSON)
    for (effect, expected) in all() {
        let text = serde_json::to_string(&effect).unwrap();
        let back: Effect = serde_json::from_str(&text).unwrap();
        assert_eq!(back, effect, "round trip of {text}");
        assert_eq!(serde_json::to_value(&back).unwrap(), expected);
    }
}

#[test]
fn absent_optional_fields_deserialize_to_none() {
    // spec: EXT.md section 7 (effects: None is null on the wire)
    let status: Effect = serde_json::from_value(json!({ "kind": "set_status", "key": "k" })).unwrap();
    assert_eq!(
        status,
        Effect::SetStatus {
            key: "k".to_string(),
            text: None
        }
    );
}
