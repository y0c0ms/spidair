//! The active path as an outline: every entry has its place and its id, and only the entries a reader names are read
//! from the file. The index says what each entry is, so an answer or a tool's output is never parsed to be thrown away.

use std::collections::HashSet;

use spidair_types::{AssistantMessage, Extra, Message, Result, ToolResultMessage};

use crate::entry::{CustomEntry, Entry, MessageEntry};
use crate::index::{Kind, Record};
use crate::session::Session;

/// What the call id of a stand-in tool result starts with; the entry's id follows (see [`Session::outlined_call`]).
const STAND_IN: &str = "outline-entry:";

impl Session {
    /// The entries from the root to the leaf, for a reader of the prompts, the compactions and the results of `tools`.
    ///
    /// These are read whole, and so is every entry a context edit or a repair names. In place of an answer stands an empty
    /// answer, so a reader sees where a request ended; in place of an extension's entry or a setting, an empty entry. In
    /// place of another tool result stands a result without its output; its call id is not in the index, so it carries a
    /// name for it that [`Session::outlined_call`] turns into the call id.
    pub fn path_outline(&self, tools: &[&str]) -> Result<Vec<Entry>> {
        let path = self.path_indices();
        let edits: Vec<usize> = path
            .iter()
            .copied()
            .filter(|&i| matches!(self.record(i).kind, Kind::ContextEdit))
            .collect();
        let edited: HashSet<String> = self
            .load(&edits)?
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::ContextEdit(edit) => Some(edit.target_id),
                Entry::Repair(repair) => Some(repair.target_id),
                _ => None,
            })
            .collect();
        let whole = |record: &Record| match &record.kind {
            Kind::Other | Kind::Compaction { .. } | Kind::ContextEdit => true,
            Kind::ToolResult { tool } if tools.contains(&tool.as_str()) => true,
            _ => edited.contains(&record.id),
        };
        let read: Vec<usize> = path.iter().copied().filter(|&i| whole(self.record(i))).collect();
        let mut read = self.load(&read)?.into_iter();
        let outline = path.into_iter().filter_map(|i| {
            let record = self.record(i);
            if whole(record) {
                read.next()
            } else {
                Some(stand_in(record))
            }
        });
        Ok(outline.collect())
    }

    /// The call id of the tool result a [`Session::path_outline`] stands in for with the call id `call`, read from the
    /// file. `None` when `call` is not a stand-in's, so it is a call id already.
    pub fn outlined_call(&self, call: &str) -> Result<Option<String>> {
        let Some(id) = call.strip_prefix(STAND_IN) else {
            return Ok(None);
        };
        Ok(match self.entry(id)? {
            Entry::Message(MessageEntry {
                message: Message::ToolResult(result),
                ..
            }) => Some(result.tool_call_id),
            _ => None,
        })
    }
}

/// The entry that stands in for `record` in an outline.
fn stand_in(record: &Record) -> Entry {
    let message = match &record.kind {
        Kind::ToolResult { tool } => Some(Message::ToolResult(ToolResultMessage {
            tool_call_id: format!("{STAND_IN}{}", record.id),
            tool_name: tool.clone(),
            ..ToolResultMessage::default()
        })),
        Kind::Assistant { .. } => Some(Message::Assistant(AssistantMessage::default())),
        _ => None,
    };
    if let Some(message) = message {
        return Entry::Message(MessageEntry {
            id: record.id.clone(),
            parent_id: None,
            timestamp: String::new(),
            message,
            extra: Extra::new(),
        });
    }
    Entry::Custom(CustomEntry {
        custom_type: String::new(),
        data: None,
        id: record.id.clone(),
        parent_id: None,
        timestamp: String::new(),
        extra: Extra::new(),
    })
}

#[cfg(test)]
mod tests {
    use spidair_types::{ContentBlock, UserMessage};

    use super::*;

    #[test]
    fn an_outline_reads_the_prompts_and_the_named_results_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let result = |call: &str, tool: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: call.into(),
                tool_name: tool.into(),
                content: vec![ContentBlock::text("a long output")],
                ..ToolResultMessage::default()
            })
        };
        session.append_message(Message::User(UserMessage::new("go"))).unwrap();
        session
            .append_message(Message::Assistant(AssistantMessage::default()))
            .unwrap();
        let plain = session.append_message(result("call-1", "bash")).unwrap();
        session.append_message(result("call-2", "load")).unwrap();
        let edited = session.append_message(result("call-3", "bash")).unwrap();
        session.append_context_drop(&edited).unwrap();
        let before = crate::entries_loaded_on_this_thread();
        let outline = session.path_outline(&["load"]).unwrap();
        // The edit is read twice: once for its target, once as an entry.
        assert_eq!(crate::entries_loaded_on_this_thread() - before, 5);
        let path = session.path_entries().unwrap();
        let ids = |entries: &[Entry]| entries.iter().map(|e| e.id().to_owned()).collect::<Vec<_>>();
        assert_eq!(ids(&outline), ids(&path));
        for (at, whole) in [(0, true), (1, false), (2, false), (3, true), (4, true), (5, true)] {
            assert_eq!(outline[at] == path[at], whole, "entry {at}");
        }
        let Entry::Message(MessageEntry {
            message: Message::ToolResult(stand_in),
            ..
        }) = &outline[2]
        else {
            panic!("a result stands in for a result: {:?}", outline[2]);
        };
        assert_eq!(outline[2].id(), plain);
        assert!(
            matches!(&outline[1], Entry::Message(m) if matches!(&m.message, Message::Assistant(_))),
            "an answer stands in for an answer"
        );
        assert_eq!(stand_in.tool_name, "bash", "the reader still knows whose result it is");
        assert_eq!(
            session.outlined_call(&stand_in.tool_call_id).unwrap().as_deref(),
            Some("call-1")
        );
        assert_eq!(session.outlined_call("call-2").unwrap(), None, "a call id already");
    }

    /// A repaired result is one the reader may show or skip by its text: it is read whole, as an edited one is.
    #[test]
    fn a_result_that_a_repair_names_is_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("go"))).unwrap();
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "call-1".into(),
            tool_name: "bash".into(),
            content: vec![ContentBlock::text("a refused image")],
            ..ToolResultMessage::default()
        });
        let refused = session.append_message(result).unwrap();
        session
            .append_repair(&refused, Some(0), ContentBlock::text("a note"), "400")
            .unwrap();
        assert_eq!(session.path_outline(&[]).unwrap(), session.path_entries().unwrap());
    }
}
