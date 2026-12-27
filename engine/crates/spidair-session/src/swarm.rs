//! The session's swarm mode: Leads (four layers) or Simple (three), as the Node harness's `subagents-tree` extension
//! keeps it. The extension appends a custom entry `subagents-tree.mode` with `{"leadsMode": bool}`; the last one on
//! the current branch is the mode. Nothing here changes a running agent's subagent tools: those are read at start.

use serde_json::json;
use spidair_types::Result;

use crate::entry::Entry;
use crate::session::Session;

/// The custom entry type that carries the swarm mode (Node's `subagents-tree.mode`).
const SWARM_ENTRY: &str = "subagents-tree.mode";

impl Session {
    /// The swarm mode stored last on the current branch: `true` for Leads. Simple (`false`) when none is stored.
    pub fn leads_mode(&self) -> bool {
        // By name through the index: a resume asks this, and parsing the whole path for it held the file in memory.
        let Ok(entries) = self.path_named(&[], &[SWARM_ENTRY], false) else {
            return false;
        };
        entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Custom(c) if c.custom_type == SWARM_ENTRY => c.data.as_ref()?.get("leadsMode")?.as_bool(),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Stores the swarm mode as Node's `subagents-tree.mode` entry; returns the entry id.
    pub fn set_leads_mode(&mut self, leads: bool) -> Result<String> {
        self.append_custom(SWARM_ENTRY, Some(json!({ "leadsMode": leads })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spidair_types::{Message, UserMessage};

    #[test]
    fn simple_until_a_mode_is_stored_and_the_last_one_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        assert!(!session.leads_mode());
        session.set_leads_mode(true).unwrap();
        assert!(session.leads_mode());
        session.set_leads_mode(false).unwrap();
        assert!(!session.leads_mode());
    }

    #[test]
    fn the_entry_is_the_node_one_and_survives_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        // The file is written at the first message, as Pi does: the mode is read back from a session on disk.
        session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        session.set_leads_mode(true).unwrap();
        let entry = session.path_entries().unwrap().into_iter().find_map(|e| match e {
            Entry::Custom(c) if c.custom_type == SWARM_ENTRY => c.data,
            _ => None,
        });
        assert_eq!(entry, Some(json!({"leadsMode": true})));
        let reopened = Session::open(session.path()).unwrap();
        assert!(reopened.leads_mode(), "read back at the next start");
    }

    #[test]
    fn only_the_swarm_entry_sets_the_mode_not_another_custom_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_custom("other", Some(json!({"leadsMode": true})))
            .unwrap();
        assert!(!session.leads_mode());
    }
}
