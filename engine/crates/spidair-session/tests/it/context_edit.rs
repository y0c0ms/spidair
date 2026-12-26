//! Whether a context edit or compaction follows the last usable assistant usage (the flag the footer's context
//! estimate reads, Pi's `estimateProjectedContextTokens`). Read from raw lines and from appended entries: both paths
//! must give the same answer.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use crate::common;

use std::fs;
use std::path::PathBuf;

use common::temp_dir;
use serde_json::{Value, json};
use spidair_session::{AfterReply, NewCompaction, Session};
use spidair_types::{AssistantMessage, Message, StopReason, Usage, UserMessage};

const TS: &str = "2026-11-28T00:00:01.000Z";

fn header() -> Value {
    json!({"type": "session", "version": 3, "id": "s1", "timestamp": TS, "cwd": "/tmp"})
}

/// A file with the header and `entries` (each one a line).
fn write_session(entries: &[Value]) -> PathBuf {
    let path = temp_dir().join("context-edit.jsonl");
    let mut lines = vec![header().to_string()];
    lines.extend(entries.iter().map(Value::to_string));
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(&path, text).unwrap();
    path
}

/// An assistant message entry with `stop_reason` and `usage` (`total` tokens reported).
fn answer(id: &str, parent: Option<&str>, stop_reason: &str, total: u64) -> Value {
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": TS,
        "message": {"role": "assistant", "content": [], "api": "anthropic-messages", "provider": "anthropic",
            "model": "m", "stopReason": stop_reason, "timestamp": 1,
            "usage": {"input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": total,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}}})
}

fn user_entry(id: &str, parent: Option<&str>) -> Value {
    json!({"type": "message", "id": id, "parentId": parent, "timestamp": TS,
        "message": {"role": "user", "content": "hi", "timestamp": 1}})
}

fn edit(id: &str, parent: &str, target: &str) -> Value {
    json!({"type": "context_edit", "id": id, "parentId": parent, "timestamp": TS, "targetId": target,
        "replacement": null})
}

fn compaction(id: &str, parent: &str, first_kept: &str) -> Value {
    json!({"type": "compaction", "id": id, "parentId": parent, "timestamp": TS, "summary": "s",
        "firstKeptEntryId": first_kept, "tokensBefore": 1})
}

#[test]
fn nothing_follows_the_usage_without_edits() {
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        user_entry("v", Some("a")),
    ]);
    assert!(!Session::open(&path).unwrap().context_edit_follows_usage());
}

#[test]
fn an_edit_or_compaction_after_the_usage_counts() {
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        edit("e", "a", "u"),
    ]);
    assert!(Session::open(&path).unwrap().context_edit_follows_usage());

    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        compaction("c", "a", "u"),
    ]);
    assert!(Session::open(&path).unwrap().context_edit_follows_usage());
}

#[test]
fn a_usage_after_the_last_edit_clears_it() {
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        edit("e", "a", "u"),
        answer("b", Some("e"), "stop", 200),
    ]);
    assert!(!Session::open(&path).unwrap().context_edit_follows_usage());
}

#[test]
fn aborted_and_failed_answers_are_not_usage() {
    // The edit follows the last usable usage; the failed answers after it do not restart the count.
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        edit("e", "a", "u"),
        answer("x", Some("e"), "error", 0),
        answer("y", Some("x"), "aborted", 900),
    ]);
    assert!(Session::open(&path).unwrap().context_edit_follows_usage());
}

#[test]
fn an_answer_without_tokens_is_not_usage() {
    let mut empty = answer("a", None, "stop", 0);
    empty["message"]["usage"] = json!({"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0});
    empty["id"] = json!("b");
    empty["parentId"] = json!("e");
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        edit("e", "a", "u"),
        empty,
    ]);
    assert!(
        Session::open(&path).unwrap().context_edit_follows_usage(),
        "the answer without tokens does not restart the count after the edit"
    );
}

#[test]
fn a_usage_without_total_counts_its_parts() {
    let mut parts = answer("a", Some("e"), "stop", 0);
    parts["message"]["usage"] = json!({"input": 3, "output": 4, "cacheRead": 5, "cacheWrite": 6, "totalTokens": 0});
    let path = write_session(&[user_entry("u", None), edit("e", "u", "u"), parts]);
    assert!(
        !Session::open(&path).unwrap().context_edit_follows_usage(),
        "the parts are a usage, and it follows the edit"
    );
}

#[test]
fn only_the_active_path_counts() {
    // The edit is written after the usage, but on a branch that is not the leaf's path.
    let path = write_session(&[
        user_entry("u", None),
        answer("a", Some("u"), "stop", 100),
        edit("e", "a", "u"),
        user_entry("v", Some("a")),
    ]);
    assert!(!Session::open(&path).unwrap().context_edit_follows_usage());
}

#[test]
fn appended_entries_give_the_same_answer_as_read_ones() {
    let dir = temp_dir();
    let mut s = Session::create(&dir, &dir).unwrap();
    let usage = Usage {
        total_tokens: 100,
        ..Usage::default()
    };
    let answer = |stop_reason| {
        Message::Assistant(AssistantMessage {
            usage: usage.clone(),
            stop_reason,
            ..AssistantMessage::default()
        })
    };
    s.append_message(Message::User(UserMessage::new("q"))).unwrap();
    s.append_message(answer(StopReason::Stop)).unwrap();
    assert!(!s.context_edit_follows_usage());
    let compact = NewCompaction {
        summary: "s".into(),
        first_kept_entry_id: None,
        ..NewCompaction::default()
    };
    s.append_compaction(compact).unwrap();
    assert!(s.context_edit_follows_usage(), "a compaction after the usage");
    s.append_message(answer(StopReason::Error)).unwrap();
    assert!(s.context_edit_follows_usage(), "a failed answer is not a usage");
    s.append_message(answer(StopReason::Stop)).unwrap();
    assert!(!s.context_edit_follows_usage(), "a usage after the compaction");
    let reopened = Session::open(s.path()).unwrap();
    assert!(
        !reopened.context_edit_follows_usage(),
        "the same answer on the next open"
    );
}

fn level(id: &str, parent: &str) -> Value {
    json!({"type": "thinking_level_change", "id": id, "parentId": parent, "timestamp": TS, "thinkingLevel": "high"})
}

/// A resume sends the effort of the last answer again unless something after that answer ended it: a wrong word here makes the
/// provider read the whole cached prompt again.
#[test]
fn what_came_after_the_last_answer_decides_whether_its_effort_holds() {
    let after = |entries: &[Value]| Session::open(&write_session(entries)).unwrap().after_last_reply();
    let chat = [user_entry("u", None), answer("a", Some("u"), "stop", 100)];
    let with = |more: &[Value]| after(&[&chat, more].concat());
    let (compacted, level_changed) = (true, true);
    assert_eq!(with(&[user_entry("v", Some("a"))]), AfterReply::default());
    assert_eq!(
        with(&[level("l", "a")]),
        AfterReply {
            level_changed,
            ..AfterReply::default()
        }
    );
    assert_eq!(
        with(&[compaction("c", "a", "u")]),
        AfterReply {
            compacted,
            ..AfterReply::default()
        }
    );
    assert_eq!(
        with(&[level("l", "a"), compaction("c", "l", "u"), user_entry("v", Some("c"))]),
        AfterReply {
            compacted,
            level_changed
        }
    );
    assert_eq!(
        with(&[
            level("l", "a"),
            compaction("c", "l", "u"),
            answer("b", Some("c"), "stop", 100)
        ]),
        AfterReply::default(),
        "the next answer was sent with what came before it"
    );
}

/// The compaction pairs each message with its entry by this list: an entry out of place cuts the conversation at another one.
#[test]
fn each_message_of_the_context_comes_with_its_entry_and_a_dropped_one_not_at_all() {
    let path = write_session(&[
        user_entry("old", None),
        user_entry("u", Some("old")),
        answer("a", Some("u"), "stop", 100),
        compaction("c", "a", "u"),
        user_entry("refused", Some("c")),
        edit("e", "refused", "refused"),
        user_entry("v", Some("e")),
    ]);
    let session = Session::open(&path).unwrap();
    let sourced = session.sourced_messages(&session.path_entries().unwrap(), 0);
    let ids: Vec<(&str, &str)> = sourced.iter().map(|(id, m)| (id.as_str(), m.role())).collect();
    assert_eq!(
        ids,
        [
            ("c", "compactionSummary"),
            ("u", "user"),
            ("a", "assistant"),
            ("v", "user")
        ]
    );
}
