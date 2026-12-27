//! What the model sees of a session: Pi's `buildSessionProjection` over the entries of the active path.

use std::collections::HashMap;

use serde::{Deserialize as _, Serialize};
use serde_json::{Map, Value};
use spidair_types::ids::parse_iso_timestamp;
use spidair_types::{
    BranchSummaryMessage, CompactionSummaryMessage, CustomMessage, Extra, Message, StopReason, SystemMessage, Usage,
    UserContent, replace_block,
};

use crate::entry::{Entry, RepairEntry};

/// The model of the active path: the last model change or assistant message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    /// Provider name.
    pub provider: String,
    /// Model id.
    pub model_id: String,
}

/// The resumable state of a session (Pi's `SessionContext`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    /// Messages for the agent, compaction and context edits applied.
    pub messages: Vec<Message>,
    /// Thinking level of the active path, as Pi stores it: `off` when the path has no thinking change, `null` when
    /// the last change set `null`.
    pub thinking_level: Option<String>,
    /// Model of the active path, when one was used.
    pub model: Option<ModelRef>,
}

/// What the active path of a session did after its last assistant message: whether the request effort that message was sent
/// with still holds for the next request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AfterReply {
    /// A compaction rewrote the conversation: nothing of it is cached.
    pub compacted: bool,
    /// The thinking level was changed: the next request sends the new one.
    pub level_changed: bool,
}

/// Unix ms of an ISO entry timestamp (0 when it does not parse).
pub(crate) fn iso_ms(ts: &str) -> u64 {
    parse_iso_timestamp(ts).unwrap_or(0)
}

/// A message entry as stored, with `null` content repaired like Pi does for hand-edited files.
/// A field that is missing is filled in too: Pi sends such messages as they are, and one that does not parse here would
/// never reach the model (a session of 176 messages of `role` and `content` alone resumed with no history at all).
/// `at` is the entry's own time.
pub(crate) fn stored_message(message: &Message, at: u64) -> Message {
    let Message::Other(v) = message else {
        return message.clone();
    };
    let role = v.get("role").and_then(Value::as_str);
    let empty = match role {
        Some("system") => Value::String(String::new()),
        Some("user" | "assistant" | "toolResult") => Value::Array(Vec::new()),
        _ => return message.clone(),
    };
    let Value::Object(mut fixed) = v.clone() else {
        return message.clone();
    };
    if fixed.get("content").is_none_or(Value::is_null) {
        fixed.insert("content".into(), empty);
    }
    if !fixed.get("timestamp").is_some_and(Value::is_u64) {
        fixed.insert("timestamp".into(), at.into());
    }
    let named: &[&str] = match role {
        Some("assistant") => &["api", "provider", "model"],
        // Not `toolCallId`: without it the result answers no call.
        Some("toolResult") => &["toolName"],
        _ => &[],
    };
    for key in named {
        if !fixed.get(*key).is_some_and(Value::is_string) {
            fixed.insert((*key).into(), "".into());
        }
    }
    if role == Some("assistant") {
        // A reason a newer Pi wrote, or none: the answer is still the answer.
        let known = fixed
            .get("stopReason")
            .is_some_and(|r| StopReason::deserialize(r).is_ok());
        if !known {
            fixed.insert("stopReason".into(), "stop".into());
        }
        if fixed.get("usage").is_some_and(|u| Usage::deserialize(u).is_err()) {
            fixed.remove("usage");
        }
    }
    serde_json::from_value(Value::Object(fixed)).unwrap_or_else(|_| message.clone())
}

/// The messages one entry contributes (Pi's `sessionEntryToContextMessages`).
pub(crate) fn entry_messages(entry: &Entry) -> Vec<Message> {
    match entry {
        Entry::Message(e) => vec![stored_message(&e.message, iso_ms(&e.timestamp))],
        Entry::CustomMessage(e) => vec![Message::Custom(CustomMessage {
            custom_type: e.custom_type.clone(),
            content: e.content.clone().unwrap_or(UserContent::Blocks(Vec::new())),
            display: e.display.unwrap_or(false),
            details: e.details.clone(),
            timestamp: iso_ms(&e.timestamp),
            extra: Extra::new(),
        })],
        Entry::BranchSummary(e) if !e.summary.is_empty() => vec![Message::BranchSummary(BranchSummaryMessage {
            summary: e.summary.clone(),
            from_id: e.from_id.clone(),
            timestamp: iso_ms(&e.timestamp),
            extra: Extra::new(),
        })],
        Entry::Compaction(e) => {
            let summary = Message::CompactionSummary(CompactionSummaryMessage {
                summary: e.summary.clone(),
                tokens_before: e.tokens_before,
                timestamp: iso_ms(&e.timestamp),
                extra: Extra::new(),
            });
            e.system_message.iter().cloned().chain([summary]).collect()
        }
        _ => Vec::new(),
    }
}

/// Applies a context edit's replacement to the messages of its target (Pi's `projectContextEntry`).
fn apply_edit(messages: Vec<Message>, replacement: Option<&Value>) -> Vec<Message> {
    let Some(content) = replacement.map(|r| r.get("content")) else {
        return Vec::new();
    };
    let Some(user) = content.and_then(|c| serde_json::from_value::<UserContent>(c.clone()).ok()) else {
        return messages;
    };
    messages
        .into_iter()
        .map(|message| match message {
            Message::User(mut m) => {
                m.content = user.clone();
                Message::User(m)
            }
            Message::Custom(mut m) => {
                m.content = user.clone();
                Message::Custom(m)
            }
            Message::Assistant(mut m) => {
                m.content = user.to_blocks();
                Message::Assistant(m)
            }
            Message::ToolResult(mut m) => {
                m.content = user.to_blocks();
                Message::ToolResult(m)
            }
            other => other,
        })
        .collect()
}

/// The messages the model sees after the entries `path` (the active path up to some point, from the root): what
/// [`crate::Session::build_context`] builds for the whole path, computed for a prefix of it. A resume uses it for the
/// conversation as it stood at each earlier point (the message count of a tool change, see `spidair-types`' `ToolLoads`).
pub fn messages_of_path(path: &[Entry]) -> Vec<Message> {
    // The last compaction starts the context: its summary, then the kept entries before it (from its first kept entry),
    // then every entry after it. Without a compaction, every entry.
    let (positions, kept_before): (Vec<usize>, usize) =
        match path.iter().rposition(|entry| matches!(entry, Entry::Compaction(_))) {
            None => ((0..path.len()).collect(), 0),
            Some(c) => {
                let Entry::Compaction(compaction) = &path[c] else {
                    unreachable!("rposition found a compaction");
                };
                let start = path[..c]
                    .iter()
                    .position(|entry| entry.id() == compaction.first_kept_entry_id);
                let kept: Vec<usize> = start.map_or_else(Vec::new, |s| (s..c).collect());
                let positions = std::iter::once(c)
                    .chain(kept.iter().copied())
                    .chain(c + 1..path.len())
                    .collect();
                (positions, kept.len())
            }
        };
    let mut entries: Vec<&Entry> = positions.iter().map(|&p| &path[p]).collect();
    let mut i = 0;
    entries.retain(|e| {
        i += 1;
        let in_kept = (2..=kept_before + 1).contains(&i);
        !(in_kept && matches!(e, Entry::Message(m) if matches!(m.message, Message::System(_))))
    });
    project(&entries)
}

pub(crate) fn project(entries: &[&Entry]) -> Vec<Message> {
    project_sourced(entries)
        .into_iter()
        .map(|(_, _, message)| message)
        .collect()
}

/// The context of `entries`, each message with the id of its entry and its index among that entry's messages. A
/// `context_edit` replaces the messages of its target, then a `repair` replaces the block it names in the target's
/// message (the one a repaired request was built from: see `spidair_types::repair`).
pub(crate) fn project_sourced<'a>(entries: &[&'a Entry]) -> Vec<(&'a str, usize, Message)> {
    let edits: HashMap<&str, Option<&Value>> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::ContextEdit(c) => Some((c.target_id.as_str(), c.replacement.as_ref())),
            _ => None,
        })
        .collect();
    let mut repairs: HashMap<&str, Vec<&RepairEntry>> = HashMap::new();
    for entry in entries {
        if let Entry::Repair(r) = entry {
            repairs.entry(r.target_id.as_str()).or_default().push(r);
        }
    }
    let mut out = Vec::new();
    for (i, &entry) in entries.iter().enumerate() {
        if i > 0 && matches!(entry, Entry::Compaction(_)) {
            continue;
        }
        let mut messages = entry_messages(entry);
        if let Some(replacement) = edits.get(entry.id()) {
            messages = apply_edit(messages, *replacement);
        }
        if let (Some(list), Some(first)) = (repairs.get(entry.id()), messages.first_mut()) {
            for repair in list {
                replace_block(first, repair.block, repair.replacement.clone());
            }
        }
        let id = entry.id();
        out.extend(messages.into_iter().enumerate().map(|(at, message)| (id, at, message)));
    }
    out
}

/// Applies a `sections` patch: `null` removes a section, anything else sets it.
fn patch_sections(sections: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (name, value) in patch {
        sections.remove(name);
        if !value.is_null() {
            sections.insert(name.clone(), value.clone());
        }
    }
}

/// Replays every system message into one (Pi's `getCurrentSystemMessage`): content appended, `sections` patched
/// by name, tools resolved by name.
pub(crate) fn current_system_message(messages: &[Message]) -> Option<SystemMessage> {
    let mut content = Vec::new();
    let mut sections = Map::new();
    let mut tools: Vec<(String, Value)> = Vec::new();
    let mut timestamp = None;
    for m in messages {
        let Message::System(s) = m else { continue };
        timestamp.get_or_insert(s.timestamp);
        let text = s.content.text();
        if !text.is_empty() {
            content.push(text);
        }
        if let Some(Value::Object(patch)) = s.extra.get("sections") {
            patch_sections(&mut sections, patch);
        }
        let named = |key: &str| s.extra.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let name_of = |t: &Value| t.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
        for t in named("toolsRemoved") {
            tools.retain(|(n, _)| *n != name_of(&t));
        }
        for t in named("toolsAdded") {
            let name = name_of(&t);
            tools.retain(|(n, _)| *n != name);
            tools.push((name, t));
        }
    }
    if timestamp.is_none() && tools.is_empty() {
        return None;
    }
    let mut extra = Extra::new();
    if !sections.is_empty() {
        extra.insert("sections".into(), Value::Object(sections));
    }
    if !tools.is_empty() {
        extra.insert("toolsAdded".into(), tools.into_iter().map(|(_, t)| t).collect());
    }
    Some(SystemMessage {
        content: UserContent::Text(content.join("\n\n")),
        timestamp: timestamp.unwrap_or(0),
        extra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(v: Value) -> Entry {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn null_content_is_repaired() {
        let e = entry(json!({"type": "message", "id": "a", "parentId": null, "timestamp": "",
            "message": {"role": "user", "content": null, "timestamp": 1}}));
        let m = entry_messages(&e);
        assert_eq!(
            serde_json::to_value(&m[0]).unwrap(),
            json!({"role": "user", "content": [], "timestamp": 1})
        );
        let e = entry(json!({"type": "message", "id": "a", "message": {"role": "system", "timestamp": 1}}));
        assert_eq!(entry_messages(&e)[0].role(), "system");
        let e = entry(json!({"type": "message", "id": "a", "message": {"role": "weird", "timestamp": 1}}));
        assert!(matches!(entry_messages(&e)[0], Message::Other(_)));
    }

    #[test]
    fn a_stored_system_message_without_content_gets_an_empty_one() {
        let e = entry(
            json!({"type": "message", "id": "a", "message": {"role": "system", "content": null, "timestamp": 1}}),
        );
        let m = entry_messages(&e);
        assert!(matches!(m[0], Message::System(_)), "repaired into a system message");
        assert_eq!(serde_json::to_value(&m[0]).unwrap()["content"], json!(""));
    }

    #[test]
    fn an_empty_branch_summary_is_not_context() {
        let summary = |text: &str| {
            entry(
                json!({"type": "branch_summary", "id": "b", "parentId": null, "timestamp": "",
                "fromId": "x", "summary": text}),
            )
        };
        assert_eq!(entry_messages(&summary("")).len(), 0);
        assert_eq!(entry_messages(&summary("left a branch")).len(), 1);
    }

    #[test]
    fn an_older_compaction_among_the_kept_entries_is_not_projected() {
        let compaction = |id: &str, text: &str| {
            entry(
                json!({"type": "compaction", "id": id, "parentId": null, "timestamp": "", "summary": text,
                "firstKeptEntryId": "k", "tokensBefore": 1}),
            )
        };
        let user = entry(
            json!({"type": "message", "id": "u", "message": {"role": "user", "content": "kept", "timestamp": 1}}),
        );
        let entries = [compaction("c2", "newest"), compaction("c1", "older"), user];
        let refs: Vec<&Entry> = entries.iter().collect();
        let out = project(&refs);
        assert_eq!(out.len(), 2, "the newest summary and the kept message");
        assert_eq!(serde_json::to_value(&out[0]).unwrap()["summary"], json!("newest"));
    }

    #[test]
    fn edits_replace_or_drop() {
        let user = json!({"type": "message", "id": "u", "message": {"role": "user", "content": "old", "timestamp": 1}});
        let asst = json!({"type": "message", "id": "a", "message": {"role": "assistant", "content": [],
            "api": "x", "provider": "p", "model": "m", "stopReason": "stop", "timestamp": 2}});
        let entries = [
            entry(user),
            entry(asst),
            entry(json!({"type": "context_edit", "id": "e1", "targetId": "u", "replacement": {"content": "new"}})),
            entry(json!({"type": "context_edit", "id": "e2", "targetId": "a", "replacement": {"content": "txt"}})),
        ];
        let refs: Vec<&Entry> = entries.iter().collect();
        let out = project(&refs);
        assert_eq!(out.len(), 2);
        let Message::User(u) = &out[0] else { panic!() };
        assert_eq!(u.content.text(), "new");
        let Message::Assistant(a) = &out[1] else { panic!() };
        assert_eq!(spidair_types::blocks_text(&a.content), "txt");
        let drop = [
            entries[0].clone(),
            entry(json!({"type": "context_edit", "id": "e", "targetId": "u", "replacement": null})),
        ];
        let refs: Vec<&Entry> = drop.iter().collect();
        assert_eq!(project(&refs).len(), 0);
    }

    #[test]
    fn system_messages_replay() {
        let sys = |v: Value| serde_json::from_value::<Message>(v).unwrap();
        let msgs = vec![
            sys(json!({"role": "system", "content": "base", "timestamp": 5,
                "sections": {"a": "1", "b": "2"}, "toolsAdded": [{"name": "read"}, {"name": "bash"}]})),
            sys(json!({"role": "user", "content": "x", "timestamp": 6})),
            sys(json!({"role": "system", "content": "", "timestamp": 7,
                "sections": {"a": null}, "toolsRemoved": [{"name": "read"}], "toolsAdded": [{"name": "edit"}]})),
        ];
        let s = current_system_message(&msgs).unwrap();
        assert_eq!(
            serde_json::to_value(Message::System(s)).unwrap(),
            json!({"role": "system", "content": "base", "timestamp": 5, "sections": {"b": "2"},
                "toolsAdded": [{"name": "bash"}, {"name": "edit"}]})
        );
        assert!(current_system_message(&msgs[1..2]).is_none());
    }

    fn message_entry(id: &str, role: &str, text: &str) -> Entry {
        entry(json!({"type": "message", "id": id, "parentId": null, "timestamp": "",
            "message": {"role": role, "content": text, "timestamp": 1}}))
    }

    #[test]
    fn a_compaction_starts_the_context_with_its_summary_then_the_kept_entries_then_the_rest() {
        // The system turn before the compaction is kept too, but a kept system turn is not part of the context.
        let path = [
            message_entry("sys", "system", "instructions"),
            message_entry("u1", "user", "kept"),
            entry(
                json!({"type": "compaction", "id": "c", "parentId": null, "timestamp": "", "summary": "earlier",
                "firstKeptEntryId": "sys", "tokensBefore": 1}),
            ),
            message_entry("u2", "user", "after"),
        ];
        let out = messages_of_path(&path);
        let texts: Vec<Value> = out.iter().map(|m| serde_json::to_value(m).unwrap()).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert_eq!(texts[0]["summary"], json!("earlier"));
        assert_eq!(texts[1]["content"], json!("kept"));
        assert_eq!(texts[2]["content"], json!("after"));
    }

    #[test]
    fn the_kept_range_starts_at_its_first_kept_entry_and_drops_the_system_turns_in_it() {
        let path = [
            message_entry("u0", "user", "first"),
            message_entry("sys", "system", "instructions"),
            entry(
                json!({"type": "compaction", "id": "c", "parentId": null, "timestamp": "", "summary": "earlier",
                "firstKeptEntryId": "u0", "tokensBefore": 1}),
            ),
            message_entry("u2", "user", "after"),
        ];
        let out = messages_of_path(&path);
        let texts: Vec<Value> = out.iter().map(|m| serde_json::to_value(m).unwrap()).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert_eq!(texts[0]["summary"], json!("earlier"));
        assert_eq!(texts[1]["content"], json!("first"));
        assert_eq!(texts[2]["content"], json!("after"));
    }

    #[test]
    fn without_a_compaction_every_entry_of_the_path_is_context_in_order() {
        let path = [
            message_entry("sys", "system", "instructions"),
            message_entry("u1", "user", "first"),
            message_entry("u2", "user", "second"),
        ];
        let out = messages_of_path(&path);
        assert_eq!(out.len(), 3);
        assert_eq!(serde_json::to_value(&out[2]).unwrap()["content"], json!("second"));
    }
}
