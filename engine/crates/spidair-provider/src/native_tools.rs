//! Native mid-conversation tool changes (`inline-tools`, Pi's `tool_addition` / `tool_removal`).
//!
//! The request's `tools` array is part of the cached prompt prefix: a tool that appears in it mid-session
//! reprocesses the whole conversation. Pi keeps the array fixed instead — the first request declares what it had plus
//! Pi's deferred placeholder, and every later tool is defined by value in a `tool_addition` block of a
//! mid-conversation system message, withdrawn by a `tool_removal` block. The cached prefix survives every tool
//! change.
//!
//! What a session declared is not on the wire side (`StreamRequest.tools` grows with what the agent may call); this
//! keeps the difference per session. Each change records the turn it goes after (its [`ToolAnchor`]: the tool result
//! that loaded it, or the user turn of the prompt that named a bundle), not a message count: the change stays after that
//! turn as the conversation grows, compacts or is edited around it.

use std::sync::{Mutex, MutexGuard, PoisonError};

use spidair_types::{ToolAnchor, ToolDef, ToolLoads};

/// A tool change as the request sends it.
pub(crate) struct Change {
    /// The turn the change goes after (see [`spidair_types::ToolLoad::anchor`]). `None` only while no turn exists to record
    /// it on: a load no request of the file followed takes the first request's turn when that request is made.
    pub(crate) anchor: Option<ToolAnchor>,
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
    /// The conversation the record is of ([`ToolLoads::generation`]).
    generation: u64,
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
    /// one, only what differs from that list becomes a change. `turns` are the anchors of the request's turns, in order
    /// (see [`ToolAnchor::turns`]). `loads` are the changes an earlier process of the session declared (see
    /// [`Session::start`]).
    pub(crate) fn resolve(
        &self,
        session: Option<&str>,
        defs: &[ToolDef],
        turns: &[ToolAnchor],
        loads: Option<&ToolLoads>,
    ) -> Resolved {
        let mut guard = self.lock();
        let mut current = match guard.take() {
            Some(current) if current.id.as_deref() == session && !current.replaced_by(loads) => current,
            Some(earlier) if earlier.holds_part(session, loads) => earlier.cut_to(session, defs, turns, loads),
            _ => Session::start(session, defs, loads),
        };
        let last = turns.last().cloned();
        // A change whose turn is gone (a compaction left the conversation without it) goes after the first user turn of
        // this conversation, and stays there: that is the one prefix a compaction moves anyway. A change without a turn
        // (a load no request followed) takes this request's last turn.
        let first_user = turns
            .iter()
            .find(|turn| matches!(turn, ToolAnchor::User { .. }))
            .cloned();
        for change in &mut current.changes {
            let repinned = match &change.anchor {
                None => last.clone(),
                Some(anchor) if !turns.contains(anchor) => first_user.clone(),
                Some(_) => continue,
            };
            change.anchor = repinned;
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
            current.changes.push(Change {
                anchor: last,
                added,
                removed,
            });
        }
        let resolved = Resolved {
            declared: current.declared.clone(),
            changes: current
                .changes
                .iter()
                .map(|c| Change {
                    anchor: c.anchor.clone(),
                    added: c.added.clone(),
                    removed: c.removed.clone(),
                })
                .collect(),
        };
        *guard = Some(current);
        resolved
    }
}

impl Session {
    /// Whether the host replaced the conversation since this record was made: `loads` are this session's, of a later
    /// generation.
    fn replaced_by(&self, loads: Option<&ToolLoads>) -> bool {
        loads.is_some_and(|loads| {
            Some(loads.session.as_str()) == self.id.as_deref() && loads.generation > self.generation
        })
    }

    /// Whether the conversation of `loads` (this request's session) is a part of the one this record is of.
    fn holds_part(&self, session: Option<&str>, loads: Option<&ToolLoads>) -> bool {
        loads.is_some_and(|loads| {
            Some(loads.session.as_str()) == session && self.id.as_ref().is_some_and(|id| loads.part_of.contains(id))
        })
    }

    /// The record of a conversation that is a part of this record's (`/tree`, `/clone`, `/fork`; see
    /// [`ToolLoads::part_of`]). The fixed list stays the one that was sent. A load the file holds goes on the turn the file
    /// gives it; any other change (a tool a mode declares, `propose_plan`, which no entry of the file records) stays where it
    /// is while its turn is in `turns`, and is dropped with its turn.
    fn cut_to(
        mut self,
        session: Option<&str>,
        defs: &[ToolDef],
        turns: &[ToolAnchor],
        loads: Option<&ToolLoads>,
    ) -> Self {
        let place = |anchor: &Option<ToolAnchor>| {
            anchor
                .as_ref()
                .and_then(|anchor| turns.iter().position(|turn| turn == anchor))
        };
        let file = loads.map_or(&[][..], |loads| loads.loads.as_slice());
        let mut changes = std::mem::take(&mut self.changes);
        changes.retain_mut(|change| {
            let elsewhere = |name: &String| {
                file.iter()
                    .any(|load| load.anchor != change.anchor && load.names.contains(name))
            };
            change.added.retain(|def| !elsewhere(&def.name));
            place(&change.anchor).is_some() && !(change.added.is_empty() && change.removed.is_empty())
        });
        for load in file {
            let on_wire = |name: &String| {
                self.declared
                    .iter()
                    .chain(changes.iter().flat_map(|change| &change.added))
                    .any(|def| def.name == *name)
            };
            let added: Vec<ToolDef> = load
                .names
                .iter()
                .filter(|name| !on_wire(name))
                .filter_map(|name| defs.iter().find(|def| def.name == *name))
                .cloned()
                .collect();
            if !added.is_empty() {
                changes.push(Change {
                    anchor: load.anchor.clone(),
                    added,
                    removed: Vec::new(),
                });
            }
        }
        // In the order of the conversation; a load no request followed yet goes last.
        changes.sort_by_key(|change| place(&change.anchor).unwrap_or(usize::MAX));
        self.sent.clone_from(&self.declared);
        for change in &changes {
            self.sent.retain(|def| !change.removed.contains(&def.name));
            self.sent.extend(change.added.iter().cloned());
        }
        Self {
            id: session.map(str::to_owned),
            generation: loads.map_or(0, |loads| loads.generation),
            changes,
            ..self
        }
    }

    /// The record of a session whose first request this process makes. Without `loads` (a new conversation, or a
    /// session this process has not seen but whose file holds no loads) the first request's list is fixed as it is.
    ///
    /// With `loads` for this session (a resumed session, from its file), the fixed list is the file's first list
    /// (`ToolLoads::first`): the tools its first request declared. A tool this process has at its first request that is not
    /// in that list (a bundle its first prompt names) is not declared with the list: `resolve` records it as a change of that
    /// request, as the live session did. Each load of the file is recorded after the turn the earlier process recorded it
    /// on, so the first request is byte-identical to the request the earlier process sent. A process that already holds a
    /// record of the session never gets here: its record wins.
    fn start(session: Option<&str>, defs: &[ToolDef], loads: Option<&ToolLoads>) -> Self {
        let mut state = Self {
            id: session.map(str::to_owned),
            generation: 0,
            declared: defs.to_vec(),
            sent: defs.to_vec(),
            changes: Vec::new(),
        };
        let Some(loads) = loads.filter(|loads| Some(loads.session.as_str()) == session) else {
            return state;
        };
        state.generation = loads.generation;
        if loads.first.is_empty() {
            let loaded: Vec<&str> = loads
                .loads
                .iter()
                .flat_map(|load| load.names.iter().map(String::as_str))
                .collect();
            state.declared.retain(|def| !loaded.contains(&def.name.as_str()));
        } else {
            state.declared.retain(|def| loads.first.contains(&def.name));
        }
        state.sent.clone_from(&state.declared);
        for load in &loads.loads {
            let added: Vec<ToolDef> = load
                .names
                .iter()
                .filter_map(|name| defs.iter().find(|def| def.name == *name))
                .cloned()
                .collect();
            if added.is_empty() {
                continue;
            }
            state.sent.extend(added.iter().cloned());
            state.changes.push(Change {
                anchor: load.anchor.clone(),
                added,
                removed: Vec::new(),
            });
        }
        state
    }
}

#[cfg(test)]
impl ToolChanges {
    /// The record of `session` as a resumed process reads it from the file: each change's anchor and the tools it added.
    /// `None` when a change withdrew a tool: the file cannot say that (the engine never withdraws a loaded tool), so such a
    /// session has no record to resume.
    pub(crate) fn record(&self, session: &str) -> Option<ToolLoads> {
        let guard = self.lock();
        let current = guard.as_ref().filter(|s| s.id.as_deref() == Some(session))?;
        let mut loads = Vec::with_capacity(current.changes.len());
        for change in &current.changes {
            if !change.removed.is_empty() {
                return None;
            }
            let names: Vec<String> = change.added.iter().map(|def| def.name.clone()).collect();
            if !names.is_empty() {
                loads.push(spidair_types::ToolLoad {
                    anchor: change.anchor.clone(),
                    names,
                });
            }
        }
        Some(ToolLoads {
            session: session.to_owned(),
            first: current.declared.iter().map(|def| def.name.clone()).collect(),
            loads,
            generation: 0,
            part_of: Vec::new(),
        })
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
    use spidair_types::ToolLoad;

    fn def(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: format!("does {name}"),
            parameters: json!({"type": "object"}),
            ..ToolDef::default()
        }
    }

    /// The anchor of a tool result that answered call `id`.
    fn result(id: &str) -> ToolAnchor {
        ToolAnchor::Result(id.into())
    }

    /// The anchor of a user turn stamped `timestamp`.
    fn turn(timestamp: u64) -> ToolAnchor {
        ToolAnchor::User { timestamp, digest: 0 }
    }

    #[test]
    fn the_first_request_declares_its_tools_and_later_ones_are_changes() {
        let state = ToolChanges::default();
        let first = state.resolve(Some("s"), &[def("read"), def("bash")], &[turn(1)], None);
        assert_eq!(first.declared, [def("read"), def("bash")]);
        assert!(first.changes.is_empty());

        let later = state.resolve(
            Some("s"),
            &[def("read"), def("bash"), def("web_search")],
            &[turn(1), result("t2")],
            None,
        );
        assert_eq!(later.declared, [def("read"), def("bash")], "the list stays fixed");
        assert_eq!(later.changes.len(), 1);
        assert_eq!(later.changes[0].anchor, Some(result("t2")));
        assert_eq!(later.changes[0].added, [def("web_search")]);
        assert_eq!(later.changes[0].removed, Vec::<String>::new());
        assert_eq!(tool_names(&later), ["read", "bash", "web_search"]);

        // A tool already on the wire keeps its first definition: a redefinition records no change, and a withdrawal does.
        let mut redefined = def("read");
        redefined.description = "reads a file".into();
        let third = state.resolve(
            Some("s"),
            &[redefined, def("web_search")],
            &[turn(1), result("t2"), result("t3")],
            None,
        );
        assert_eq!(third.declared, [def("read"), def("bash")]);
        assert_eq!(third.changes.len(), 2, "the redefinition is not a change");
        assert_eq!(third.changes[1].added, Vec::<ToolDef>::new());
        assert_eq!(third.changes[1].removed, ["bash"]);
        assert_eq!(third.changes[1].anchor, Some(result("t3")));
        assert_eq!(tool_names(&third), ["read", "web_search"]);
    }

    #[test]
    fn a_reordered_or_redefined_list_records_no_change_and_a_later_addition_keeps_its_turn() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read"), def("bash")], &[turn(1)], None);
        let reordered = state.resolve(Some("s"), &[def("bash"), def("read")], &[turn(1), result("t2")], None);
        assert!(reordered.changes.is_empty(), "the order is not a change");
        let mut redefined = def("read");
        redefined.description = "reads a file".into();
        let redefined = state.resolve(Some("s"), &[redefined, def("bash")], &[turn(1), result("t2")], None);
        assert!(redefined.changes.is_empty(), "a re-read definition is not a change");
        let added = state.resolve(
            Some("s"),
            &[def("read"), def("bash"), def("web_search")],
            &[turn(1), result("t2"), result("t3")],
            None,
        );
        assert_eq!(added.changes.len(), 1);
        assert_eq!(
            added.changes[0].anchor,
            Some(result("t3")),
            "the addition is recorded on the turn it was first seen after"
        );
    }

    #[test]
    fn an_unchanged_list_records_no_change_and_a_new_session_starts_over() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let same = state.resolve(Some("s"), &[def("read")], &[turn(1), result("t2")], None);
        assert!(same.changes.is_empty());
        let other = state.resolve(Some("other"), &[def("read"), def("bash")], &[turn(1)], None);
        assert_eq!(other.declared, [def("read"), def("bash")]);
        assert!(other.changes.is_empty(), "another session declares its own list");
        let back = state.resolve(Some("s"), &[def("read"), def("bash")], &[turn(1), result("t3")], None);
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
        state.resolve(Some("s"), &[def("read"), def("bash")], &[turn(1)], None);
        state.resolve(
            Some("s"),
            &[def("read"), def("bash"), def("web_search")],
            &[turn(1), result("t2")],
            None,
        );
        assert_eq!(format!("{state:?}"), "ToolChanges { declared: 2, changes: 1 }");
    }

    fn loads(session: &str, loads: Vec<ToolLoad>) -> ToolLoads {
        ToolLoads {
            session: session.into(),
            first: Vec::new(),
            loads,
            generation: 0,
            part_of: Vec::new(),
        }
    }

    fn load(anchor: Option<ToolAnchor>, names: &[&str]) -> ToolLoad {
        ToolLoad {
            anchor,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn a_seed_declares_the_resumed_list_without_its_loads_and_records_them_where_they_were() {
        let state = ToolChanges::default();
        let seed = loads("s", vec![load(Some(result("t2")), &["web_search"])]);
        let defs = [def("read"), def("bash"), def("web_search")];
        let first = state.resolve(Some("s"), &defs, &[turn(1), result("t2")], Some(&seed));
        assert_eq!(
            first.declared,
            [def("read"), def("bash")],
            "the load is not in the first list"
        );
        assert_eq!(first.changes.len(), 1);
        assert_eq!(
            first.changes[0].anchor,
            Some(result("t2")),
            "recorded on the turn the earlier process recorded it on"
        );
        assert_eq!(first.changes[0].added, [def("web_search")]);
        assert_eq!(tool_names(&first), ["read", "bash", "web_search"]);
        let second = state.resolve(Some("s"), &defs, &[turn(1), result("t2"), result("t3")], Some(&seed));
        assert_eq!(second.changes.len(), 1, "a later request adds no change");
        assert_eq!(second.changes[0].anchor, Some(result("t2")));
    }

    #[test]
    fn a_tool_the_first_prompt_named_is_a_change_of_the_first_request_not_part_of_the_fixed_list() {
        // The file's first request declared read and bash. This process, resumed, has a bundle its first prompt named
        // (web_search) before its first request: it is recorded as a change of that request, the list stays the file's.
        let state = ToolChanges::default();
        let seed = ToolLoads {
            session: "s".into(),
            first: vec!["read".into(), "bash".into()],
            loads: Vec::new(),
            generation: 0,
            part_of: Vec::new(),
        };
        let defs = [def("read"), def("bash"), def("web_search")];
        let first = state.resolve(Some("s"), &defs, &[turn(1), result("t2")], Some(&seed));
        assert_eq!(first.declared, [def("read"), def("bash")], "the file's first list");
        assert_eq!(first.changes.len(), 1);
        assert_eq!(first.changes[0].added, [def("web_search")]);
        assert_eq!(
            first.changes[0].anchor,
            Some(result("t2")),
            "on the first request's last turn"
        );
    }

    #[test]
    fn a_seeded_change_whose_turn_is_gone_goes_after_the_first_user_turn_once() {
        // A compaction left the conversation without the tool result that loaded the tool: the change moves to the first
        // user turn (the compaction's summary) and stays there, whatever the conversation grows into.
        let state = ToolChanges::default();
        let seed = loads("s", vec![load(Some(result("gone")), &["web_search"])]);
        let defs = [def("read"), def("web_search")];
        let first = state.resolve(Some("s"), &defs, &[turn(5), result("t9")], Some(&seed));
        assert_eq!(first.changes[0].anchor, Some(turn(5)));
        let later = state.resolve(Some("s"), &defs, &[turn(5), result("t9"), turn(7)], Some(&seed));
        assert_eq!(later.changes[0].anchor, Some(turn(5)), "it moved once");
    }

    #[test]
    fn a_change_whose_request_is_not_sent_yet_is_recorded_on_the_first_request_turn() {
        let state = ToolChanges::default();
        let seed = loads("s", vec![load(None, &["recall"])]);
        let resolved = state.resolve(Some("s"), &[def("read"), def("recall")], &[turn(7)], Some(&seed));
        assert_eq!(
            resolved.changes[0].anchor,
            Some(turn(7)),
            "on the first request's last turn"
        );
    }

    #[test]
    fn a_record_of_the_session_wins_over_a_seed() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let seed = loads("s", vec![load(Some(result("t0")), &["web_search"])]);
        let later = state.resolve(
            Some("s"),
            &[def("read"), def("web_search")],
            &[turn(1), result("t2")],
            Some(&seed),
        );
        assert_eq!(later.declared, [def("read")]);
        assert_eq!(later.changes.len(), 1, "the record's own change, not the seed's");
        assert_eq!(later.changes[0].anchor, Some(result("t2")));
    }

    #[test]
    fn a_replaced_conversation_of_the_session_drops_the_record_and_starts_from_its_loads() {
        // `/tree` back to before the load: the same session, a conversation without the turn that loaded web_search.
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let defs = [def("read"), def("web_search")];
        let loaded = state.resolve(Some("s"), &defs, &[turn(1), result("t2")], None);
        assert_eq!(loaded.changes.len(), 1);
        let seed = ToolLoads {
            session: "s".into(),
            first: vec!["read".into()],
            loads: Vec::new(),
            generation: 1,
            part_of: Vec::new(),
        };
        let back = state.resolve(Some("s"), &[def("read")], &[turn(1), turn(3)], Some(&seed));
        assert_eq!(back.declared, [def("read")]);
        assert!(
            back.changes.is_empty(),
            "nothing is added to or withdrawn from the first turn"
        );
        // The new record holds from then on: the same loads with the next request do not start it over.
        let later = state.resolve(Some("s"), &defs, &[turn(1), turn(3), result("t4")], Some(&seed));
        assert_eq!(later.changes.len(), 1);
        let again = state.resolve(
            Some("s"),
            &defs,
            &[turn(1), turn(3), result("t4"), turn(5)],
            Some(&seed),
        );
        assert_eq!(again.changes[0].anchor, Some(result("t4")));
    }

    /// The loads of a conversation cut out of one of `part_of`, as the host reads them from the file of `session`.
    fn part(session: &str, part_of: &[&str], loads: Vec<ToolLoad>) -> ToolLoads {
        ToolLoads {
            session: session.into(),
            first: vec!["read".into()],
            loads,
            generation: 1,
            part_of: part_of.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn a_part_of_the_conversation_keeps_the_list_that_was_sent_and_the_changes_whose_turns_are_there() {
        // Plan mode on from the start: its tool is in the fixed list, and the file does not say so. Then plan is off.
        let state = ToolChanges::default();
        let sent = [def("read"), def("propose_plan")];
        state.resolve(Some("s"), &sent, &[turn(1)], None);
        let defs = [def("read"), def("propose_plan"), def("web_search")];
        state.resolve(Some("s"), &defs, &[turn(1), result("t2")], None);
        let seed = part("copy", &["s"], vec![load(Some(result("t2")), &["web_search"])]);
        let copy = state.resolve(Some("copy"), &defs, &[turn(1), result("t2"), turn(3)], Some(&seed));
        assert_eq!(copy.declared, sent, "the list that was sent");
        assert_eq!(copy.changes.len(), 1);
        assert_eq!(copy.changes[0].anchor, Some(result("t2")));
        // Back to before the load, and a clone of a conversation no request was sent for in between.
        let seed = part("later", &["unsent", "copy"], Vec::new());
        let back = state.resolve(Some("later"), &sent, &[turn(1), turn(4)], Some(&seed));
        assert_eq!(back.declared, sent);
        assert!(back.changes.is_empty(), "the load went with its turn");
    }

    #[test]
    fn a_tool_a_mode_declared_stays_at_its_turn_or_goes_with_it() {
        // Plan mode turned on at the third turn: a change the file does not record.
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let defs = [def("read"), def("propose_plan")];
        state.resolve(Some("s"), &defs, &[turn(1), turn(2), turn(3)], None);
        let seed = part("copy", &["s"], Vec::new());
        let copy = state.resolve(Some("copy"), &defs, &[turn(1), turn(2), turn(3), turn(4)], Some(&seed));
        assert_eq!(copy.declared, [def("read")]);
        assert_eq!(copy.changes.len(), 1);
        assert_eq!(copy.changes[0].anchor, Some(turn(3)), "it stays at its turn");
        let turns = [turn(1), turn(2), turn(3), turn(4), turn(6)];
        let next = state.resolve(Some("copy"), &defs, &turns, Some(&seed));
        assert_eq!(next.changes.len(), 1);
        assert_eq!(
            next.changes[0].anchor,
            Some(turn(3)),
            "and with the copy's next request, whose cached prefix holds it there"
        );
        let seed = part("copy", &["copy"], Vec::new());
        let seed = ToolLoads { generation: 2, ..seed };
        let back = state.resolve(Some("copy"), &defs, &[turn(1), turn(5)], Some(&seed));
        assert_eq!(back.declared, [def("read")], "never in the fixed list");
        assert_eq!(
            back.changes[0].anchor,
            Some(turn(5)),
            "declared again with this request"
        );
    }

    #[test]
    fn a_copy_keeps_a_mode_tool_at_its_turn_beside_a_load_the_file_holds() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let planning = [def("read"), def("propose_plan")];
        state.resolve(Some("s"), &planning, &[turn(1), turn(2)], None);
        let defs = [def("read"), def("propose_plan"), def("web_search")];
        state.resolve(Some("s"), &defs, &[turn(1), turn(2), result("t3")], None);
        let seed = part("copy", &["s"], vec![load(Some(result("t3")), &["web_search"])]);
        let turns = [turn(1), turn(2), result("t3"), turn(4)];
        let copy = state.resolve(Some("copy"), &defs, &turns, Some(&seed));
        assert_eq!(copy.changes.len(), 2);
        assert_eq!(copy.changes[0].anchor, Some(turn(2)));
        assert_eq!(copy.changes[0].added, [def("propose_plan")]);
        assert_eq!(copy.changes[1].anchor, Some(result("t3")));
        assert_eq!(copy.changes[1].added, [def("web_search")]);
    }

    #[test]
    fn a_session_that_is_no_part_of_the_last_one_declares_the_list_of_its_own_file() {
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read"), def("bash")], &[turn(1)], None);
        let seed = part("unrelated", &[], Vec::new());
        let opened = state.resolve(Some("unrelated"), &[def("read")], &[turn(8)], Some(&seed));
        assert_eq!(opened.declared, [def("read")]);
        assert!(opened.changes.is_empty(), "nothing of the last session is withdrawn");
    }

    #[test]
    fn a_load_a_compaction_moved_is_back_on_the_turn_the_file_gives_it() {
        // The compaction moved the load to its first user turn (4), which the conversation before it holds too.
        let state = ToolChanges::default();
        state.resolve(Some("s"), &[def("read")], &[turn(1)], None);
        let defs = [def("read"), def("web_search")];
        state.resolve(Some("s"), &defs, &[turn(1), result("t2")], None);
        let compacted = state.resolve(Some("s"), &defs, &[turn(4)], None);
        assert_eq!(compacted.changes[0].anchor, Some(turn(4)));
        let seed = part("s", &["s"], vec![load(Some(result("t2")), &["web_search"])]);
        let back = state.resolve(Some("s"), &defs, &[turn(1), result("t2"), turn(4)], Some(&seed));
        assert_eq!(back.changes.len(), 1);
        assert_eq!(back.changes[0].anchor, Some(result("t2")));
    }

    #[test]
    fn a_seed_of_another_session_is_not_applied() {
        let state = ToolChanges::default();
        let seed = loads("other", vec![load(Some(result("t1")), &["web_search"])]);
        let resolved = state.resolve(
            Some("s"),
            &[def("read"), def("web_search")],
            &[turn(1), result("t1")],
            Some(&seed),
        );
        assert_eq!(resolved.declared, [def("read"), def("web_search")]);
        assert!(resolved.changes.is_empty());
    }
}
