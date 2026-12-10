//! The footer's context percent on a session with a context edit after the last usage: the whole estimate (Pi's
//! `estimateProjectedContextTokens` fallback), read through the same calls the app makes at startup and at a run's end.

#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::fs;

use serde_json::{Value, json};
use spidair_session::Session;
use spidair_tui::footer::FooterData;

const TS: &str = "2026-11-28T00:00:01.000Z";

/// A session file: the header, then `entries` one per line.
fn write_session(dir: &tempfile::TempDir, entries: &[Value]) -> std::path::PathBuf {
    let path = dir.path().join("footer-context.jsonl");
    let header = json!({"type": "session", "version": 3, "id": "s1", "timestamp": TS, "cwd": "/tmp"});
    let mut lines = vec![header.to_string()];
    lines.extend(entries.iter().map(Value::to_string));
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(&path, text).unwrap();
    path
}

fn message(id: &str, parent: Option<&str>, message: &Value) -> Value {
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": TS, "message": message})
}

/// The path: a system message (`sys` and a section of 5 characters: 8 characters), a user message of 400
/// characters, an answer of 200 characters with a usage of 1,000 tokens, a user message of 40 characters.
fn path_entries() -> Vec<Value> {
    let system = json!({"role": "system", "content": "sys", "timestamp": 1, "sections": {"env": "linux"}});
    let user = |text: &str| json!({"role": "user", "content": text, "timestamp": 1});
    let answer = json!({"role": "assistant", "content": [{"type": "text", "text": "b".repeat(200)}],
        "api": "anthropic-messages", "provider": "anthropic", "model": "m", "stopReason": "stop", "timestamp": 1,
        "usage": {"input": 900, "output": 50, "cacheRead": 50, "cacheWrite": 0, "totalTokens": 1000,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0.5}}});
    vec![
        message("s", None, &system),
        message("u1", Some("s"), &user(&"a".repeat(400))),
        message("a1", Some("u1"), &answer),
        message("u2", Some("a1"), &user(&"c".repeat(40))),
    ]
}

/// The footer's values as the app builds them at startup: the messages of the context, then the session's edit flag.
fn footer_of(path: &std::path::Path) -> FooterData {
    let session = Session::open(path).unwrap();
    let messages = session.build_context().unwrap().messages;
    let mut footer = FooterData::default();
    for m in &messages {
        footer.add_message(m);
    }
    footer.set_context(&messages);
    footer.set_context_edited(session.context_edit_follows_usage());
    footer
}

#[test]
fn the_usage_counts_when_nothing_follows_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_session(&dir, &path_entries());
    let footer = footer_of(&path);
    assert!(!footer.context_edited);
    assert_eq!(
        footer.context_used,
        Some(1010),
        "the usage 1,000 and the user message after it: 10 tokens"
    );
}

#[test]
fn a_context_edit_after_the_usage_estimates_the_whole_context() {
    let dir = tempfile::tempdir().unwrap();
    let mut entries = path_entries();
    // Replaces the content of u1 with 8 characters (2 tokens, was 100).
    entries.push(
        json!({"type": "context_edit", "id": "e", "parentId": "u2", "timestamp": TS, "targetId": "u1",
        "replacement": {"content": "d".repeat(8)}}),
    );
    let path = write_session(&dir, &entries);
    let footer = footer_of(&path);
    assert!(footer.context_edited);
    // system 8 characters (2 tokens), u1 2, answer 200 characters (50), u2 40 characters (10): 64 tokens.
    assert_eq!(footer.context_used, Some(64));
}
