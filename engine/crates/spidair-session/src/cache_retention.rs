//! The session's prompt-cache lifetime: `long` (1 h) or `short` (5 min) for this session only, set by the Settings tab's
//! Session section (see `docs/engine/design/settings-tab.md`). The choice is a custom entry `cache-control.retention`
//! with `{"retention": "long" | "short"}`; the last one on the current branch is the value. Nothing here changes a
//! provider: the host reads the value at start and on a switch, and rebuilds the main provider when it changes.

use serde_json::json;
use spidair_types::Result;

use crate::entry::Entry;
use crate::session::Session;

/// The custom entry type that carries the session's cache lifetime.
const RETENTION_ENTRY: &str = "cache-control.retention";

impl Session {
    /// The cache lifetime stored last on the current branch: `Some(true)` for long (1 h), `Some(false)` for short
    /// (5 min), `None` when the session has no choice of its own (the harness value applies).
    pub fn cache_retention(&self) -> Option<bool> {
        let entries = self.path_named(&[], &[RETENTION_ENTRY], false).ok()?;
        entries.iter().rev().find_map(|entry| match entry {
            Entry::Custom(c) if c.custom_type == RETENTION_ENTRY => {
                match c.data.as_ref()?.get("retention")?.as_str()? {
                    "long" => Some(true),
                    "short" => Some(false),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    /// Stores the session's cache lifetime (`long` for 1 h, `short` for 5 min); returns the entry id.
    pub fn set_cache_retention(&mut self, long: bool) -> Result<String> {
        let retention = if long { "long" } else { "short" };
        self.append_custom(RETENTION_ENTRY, Some(json!({ "retention": retention })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{Message, UserMessage};

    #[test]
    fn no_choice_until_one_is_stored_and_the_last_one_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        assert_eq!(session.cache_retention(), None);
        session.set_cache_retention(false).unwrap();
        assert_eq!(session.cache_retention(), Some(false));
        session.set_cache_retention(true).unwrap();
        assert_eq!(session.cache_retention(), Some(true));
    }

    /// The host asks this after every setting change, a thinking level's too: on a long session it must not read the
    /// conversation again (issue #87: 0.8 s per key press on a 287 MB file).
    #[test]
    fn the_choice_is_read_without_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.set_cache_retention(false).unwrap();
        for n in 0..50 {
            session
                .append_message(Message::User(UserMessage::new(format!("message {n}"))))
                .unwrap();
        }
        let before = crate::entries_loaded_on_this_thread();
        assert_eq!(session.cache_retention(), Some(false));
        assert_eq!(
            crate::entries_loaded_on_this_thread() - before,
            1,
            "only the choice is read"
        );
    }

    #[test]
    fn the_choice_is_read_back_from_a_session_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        // The file is written at the first message, as Pi does: the choice is read back from a session on disk.
        session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        session.set_cache_retention(false).unwrap();
        let reopened = Session::open(session.path()).unwrap();
        assert_eq!(reopened.cache_retention(), Some(false), "read back at the next start");
    }

    #[test]
    fn another_custom_entry_or_a_bad_value_is_not_a_choice() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session
            .append_custom("other", Some(json!({"retention": "short"})))
            .unwrap();
        session
            .append_custom(RETENTION_ENTRY, Some(json!({"retention": "forever"})))
            .unwrap();
        assert_eq!(session.cache_retention(), None);
    }
}
