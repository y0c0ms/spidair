//! Navigating the session tree (Pi's `/tree` on a user message): the user messages of the active branch, and moving
//! the leaf back to just before one of them, so the next message forks the conversation from there.
//!
//! Moving the leaf writes nothing: the entries after it stay in the file, as Pi keeps them.

use spidair_types::{Error, Message, Result, without_voice_note};

use crate::entry::{Entry, MessageEntry};
use crate::session::Session;

/// A user message on the active branch: what `/tree` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    /// Entry id.
    pub id: String,
    /// The text of the message.
    pub text: String,
}

impl Session {
    /// The user messages of the active branch, most recent first. The answers and the tool output between them are not read.
    pub fn user_messages(&self) -> Result<Vec<UserEntry>> {
        let mut out: Vec<UserEntry> = self
            .path_outline(&[])?
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Message(MessageEntry {
                    id,
                    message: Message::User(user),
                    ..
                }) => Some(UserEntry {
                    id,
                    text: without_voice_note(&user.content.text()).to_owned(),
                }),
                _ => None,
            })
            .collect();
        out.reverse();
        Ok(out)
    }

    /// Moves the leaf to the parent of user message `id` (Pi's tree navigation onto a user message: the next entry
    /// starts a new branch there). Returns the message's text, which Pi puts back in the editor to be sent again.
    pub fn rewind_to_user(&mut self, id: &str) -> Result<String> {
        let Entry::Message(MessageEntry {
            parent_id,
            message: Message::User(user),
            ..
        }) = self.entry(id)?
        else {
            return Err(Error::Session(format!("entry {id} is not a user message")));
        };
        if let Some(parent) = parent_id {
            self.branch(&parent)?;
        } else {
            self.save_unsaved()?;
            self.leaf = None;
        }
        Ok(without_voice_note(&user.content.text()).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use spidair_types::{AssistantMessage, ContentBlock, UserMessage};

    use super::*;

    fn text_of(session: &Session) -> Vec<String> {
        session.user_messages().unwrap().into_iter().map(|u| u.text).collect()
    }

    #[test]
    fn the_list_reads_the_user_messages_only() {
        let dir = tempfile::tempdir().unwrap();
        let (session, _) = chat(dir.path());
        let before = crate::entries_loaded_on_this_thread();
        assert_eq!(text_of(&session), ["two", "one"]);
        assert_eq!(crate::entries_loaded_on_this_thread() - before, 2, "not the answers");
    }

    /// user "one", assistant "reply", user "two", assistant "reply two": the branch of the leaf.
    fn chat(dir: &std::path::Path) -> (Session, Vec<String>) {
        let mut session = Session::create(dir, dir).unwrap();
        let mut ids = Vec::new();
        ids.push(session.append_message(Message::User(UserMessage::new("one"))).unwrap());
        let reply = AssistantMessage {
            content: vec![ContentBlock::text("reply")],
            ..AssistantMessage::default()
        };
        session.append_message(Message::Assistant(reply.clone())).unwrap();
        ids.push(session.append_message(Message::User(UserMessage::new("two"))).unwrap());
        session.append_message(Message::Assistant(reply)).unwrap();
        (session, ids)
    }

    #[test]
    fn lists_the_user_messages_of_the_branch_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let (session, _) = chat(dir.path());
        assert_eq!(text_of(&session), ["two", "one"]);
    }

    #[test]
    fn rewinding_moves_the_leaf_before_the_message_and_returns_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, ids) = chat(dir.path());
        let before = session.len();
        assert_eq!(session.rewind_to_user(&ids[1]).unwrap(), "two");
        assert_eq!(text_of(&session), ["one"], "the branch now ends before 'two'");
        assert_eq!(session.len(), before, "moving the leaf writes nothing");
        session.append_message(Message::User(UserMessage::new("fork"))).unwrap();
        assert_eq!(text_of(&session), ["fork", "one"], "the next message forks from there");
    }

    #[test]
    fn rewinding_to_the_first_message_empties_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, ids) = chat(dir.path());
        assert_eq!(session.rewind_to_user(&ids[0]).unwrap(), "one");
        assert_eq!(session.build_context().unwrap().messages.len(), 0);
        assert_eq!(session.user_messages().unwrap().len(), 0);
    }

    #[test]
    fn only_user_messages_can_be_rewound_to() {
        let dir = tempfile::tempdir().unwrap();
        let (mut session, _) = chat(dir.path());
        let reply = session.leaf_id().unwrap().to_owned();
        assert!(matches!(session.rewind_to_user(&reply), Err(Error::Session(m)) if m.contains("not a user message")));
        assert!(session.rewind_to_user("missing").is_err());
    }

    #[test]
    fn a_voice_note_is_not_shown_in_the_tree_or_the_rewound_text() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let note = format!("{}\n\n[voice] check the pods", spidair_types::VOICE_NOTE);
        let id = session.append_message(Message::User(UserMessage::new(note))).unwrap();
        assert_eq!(text_of(&session), ["[voice] check the pods"]);
        assert_eq!(session.rewind_to_user(&id).unwrap(), "[voice] check the pods");
    }
}
