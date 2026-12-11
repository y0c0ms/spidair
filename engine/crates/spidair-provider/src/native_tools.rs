//! Native mid-conversation tool changes (`inline-tools`, Pi's `tool_addition` / `tool_removal`).
//!
//! The request's `tools` array is part of the cached prompt prefix: a tool that appears in it mid-session
//! reprocesses the whole conversation. Pi keeps the array fixed instead — the first request declares what it had plus
//! Pi's deferred placeholder, and every later tool is defined by value in a `tool_addition` block of a
//! mid-conversation system message, withdrawn by a `tool_removal` block. The cached prefix survives every tool
//! change.
//!
//! What a session declared is not on the wire side (`StreamRequest.tools` grows with what the agent may call); this
//! keeps the difference per session, which is also where the recorded position of each change lives: the change
//! belongs before the message that came after the request that recorded it, so it stays in place as the conversation
//! grows.

use std::sync::{Mutex, MutexGuard, PoisonError};

use spidair_types::ToolDef;

/// A tool change as the request sends it.
pub(crate) struct Change {
    /// The prepared-message index the system message goes before (the message count when it was recorded: the
    /// change lands after the tool result that loaded the tool, before the next assistant message, as Pi does).
    pub(crate) at: usize,
    /// Definitions added (or redefined) by value.
    pub(crate) added: Vec<ToolDef>,
    /// Names withdrawn.
    pub(crate) removed: Vec<String>,
}

/// What one request sends: the fixed tool list, and the changes recorded so far.
pub(crate) struct Resolved {
    /// The tool list of the session's first request.
    pub(crate) declared: Vec<ToolDef>,
    /// The tool changes, oldest first.
    pub(crate) changes: Vec<Change>,
}

#[derive(Default)]
struct Session {
    id: Option<String>,
    /// The tool list the session's first request sent; it never changes, so the cached prefix holds.
    declared: Vec<ToolDef>,
    /// The tools the wire has now: `declared`, then every addition, without the withdrawals.
    sent: Vec<ToolDef>,
    changes: Vec<Change>,
}

/// The tool state of the session (the last one, like the cache control's previous request). Shared through
/// [`crate::CacheStats`], so every provider of a run sees the same record.
#[derive(Default)]
pub(crate) struct ToolChanges {
    session: Mutex<Option<Session>>,
}

impl std::fmt::Debug for ToolChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.lock();
        f.debug_struct("ToolChanges")
            .field("declared", &guard.as_ref().map_or(0, |s| s.declared.len()))
            .field("changes", &guard.as_ref().map_or(0, |s| s.changes.len()))
            .finish()
    }
}

impl ToolChanges {
    fn lock(&self) -> MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the request for `session` declares: on its first request, `defs` become the fixed list; on every later
    /// one, only what differs from that list becomes a change. `at` is the number of messages the request sends.
    pub(crate) fn resolve(&self, session: Option<&str>, defs: &[ToolDef], at: usize) -> Resolved {
        let mut guard = self.lock();
        let current = match guard.as_mut() {
            Some(current) if current.id.as_deref() == session => current,
            _ => {
                *guard = Some(Session {
                    id: session.map(str::to_owned),
                    declared: defs.to_vec(),
                    sent: defs.to_vec(),
                    changes: Vec::new(),
                });
                return Resolved {
                    declared: defs.to_vec(),
                    changes: Vec::new(),
                };
            }
        };
        // A shorter conversation than a recorded change's position (compaction, a context edit): the change has no place
        // left and would ride the end of the conversation, moving every turn, so the prefix from it would never repeat (a
        // cache miss a turn). Pin it at the current end once; from then on it stays there. Changes that now share a
        // position become one system turn on the wire.
        for change in &mut current.changes {
            change.at = change.at.min(at);
        }
        // What the wire does not have yet, by name: a tool on the wire keeps the definition it was first sent with, so a
        // definition that comes back different (or a list in another order) is not a change. Recording one would put it
        // again at the tail of the conversation and move the cached prefix every request.
        let added: Vec<ToolDef> = defs
            .iter()
            .filter(|def| !current.sent.iter().any(|old| old.name == def.name))
            .cloned()
            .collect();
        let removed: Vec<String> = current
            .sent
            .iter()
            .map(|def| def.name.clone())
            .filter(|name| !defs.iter().any(|def| def.name == *name))
            .collect();
        if !added.is_empty() || !removed.is_empty() {
            current.sent.retain(|old| !removed.contains(&old.name));
            current.sent.extend(added.iter().cloned());
            current.changes.push(Change { at, added, removed });
        }
        Resolved {
            declared: current.declared.clone(),
            changes: current
                .changes
                .iter()
                .map(|c| Change {
                    at: c.at,
                    added: c.added.clone(),
                    removed: c.removed.clone(),
                })
                .collect(),
        }
    }
}

/// The names the model may call: what the wire has declared by now, without the withdrawn tools.
pub(crate) fn tool_names(resolved: &Resolved) -> Vec<String> {
    let mut declared: Vec<String> = resolved.declared.iter().map(|def| def.name.clone()).collect();
    for change in &resolved.changes {
        declared.retain(|name| !change.removed.contains(name));
        declared.extend(change.added.iter().map(|def| def.name.clone()));
    }
    let mut names: Vec<String> = Vec::with_capacity(declared.len());
    for name in declared {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: format!("does {name}"),
            parameters: json!({"type": "object"}),
            ..ToolDef::default()
        }
    }

    #[test]
    fn the_first_request_declares_its_tools_and_later_ones_are_changes() {
        let state = ToolChanges::default();
        let first = state.resolve(Some("s"), &[def("read"), def("bash")], 3);
        assert_eq!(first.declared, [def("read"), def("bash")]);
        assert!(first.changes.is_empty());

        let later = state.resolve(Some("s"), &[def("read"), def("bash"), def("web_search")], 7);
        assert_eq!(later.declared, [def("read"), def("bash")], "the list stays fixed");
        assert_eq!(later.changes.len(), 1);
        assert_eq!(later.changes[0].at, 7);
        assert_eq!(later.changes[0].added, [def("web_search")]);
        assert_eq!(later.changes[0].removed, Vec::<String>::new());
        assert_eq!(tool_names(&later), ["read", "bash", "web_search"]);

        // A tool already on the wire keeps its first definition: a redefinition records no change, and a withdrawal does.
        let mut redefined = def("read");
        redefined.description = "reads a file".into();
        let third = state.resolve(Some("s"), &[redefined, def("web_search")], 9);
        assert_eq!(third.declared, [def("read"), def("bash")]);
        assert_eq!(third.changes.len(), 2, "the redefinition is not a change");
        assert_eq!(third.changes[1].added, Vec::<ToolDef>::new());
        assert_eq!(third.changes[1].removed, ["bash"]);
        assert_eq!(tool_names(&third), ["read", "web_search"]);
    }

    #[test]
    fn a_reordered_or_redefined_list_records_no_change_and_a_later_addition_keeps_its_position() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read"), def("bash")], 3);
        let reordered = state.resolve(Some("s"), &[def("bash"), def("read")], 5);
        assert!(reordered.changes.is_empty(), "the order is not a change");
        let mut redefined = def("read");
        redefined.description = "reads a file".into();
        let redefined = state.resolve(Some("s"), &[redefined, def("bash")], 7);
        assert!(redefined.changes.is_empty(), "a re-read definition is not a change");
        let added = state.resolve(Some("s"), &[def("read"), def("bash"), def("web_search")], 9);
        assert_eq!(added.changes.len(), 1);
        assert_eq!(
            added.changes[0].at, 9,
            "the addition is recorded where it was first seen"
        );
    }

    #[test]
    fn an_unchanged_list_records_no_change_and_a_new_session_starts_over() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], 1);
        let same = state.resolve(Some("s"), &[def("read")], 2);
        assert!(same.changes.is_empty());
        let other = state.resolve(Some("other"), &[def("read"), def("bash")], 1);
        assert_eq!(other.declared, [def("read"), def("bash")]);
        assert!(other.changes.is_empty(), "another session declares its own list");
        let back = state.resolve(Some("s"), &[def("read"), def("bash")], 3);
        assert_eq!(
            back.declared,
            [def("read"), def("bash")],
            "the last session is the one remembered"
        );
    }

    #[test]
    fn the_debug_text_counts_the_declared_tools_and_the_changes() {
        let state = ToolChanges::default();
        assert_eq!(format!("{state:?}"), "ToolChanges { declared: 0, changes: 0 }");
        state.resolve(Some("s"), &[def("read"), def("bash")], 3);
        state.resolve(Some("s"), &[def("read"), def("bash"), def("web_search")], 7);
        assert_eq!(format!("{state:?}"), "ToolChanges { declared: 2, changes: 1 }");
    }
}
