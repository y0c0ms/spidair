//! The session's display name: the last `session_info` entry of the file (Pi's `appendSessionInfo` and
//! `getSessionName`, the entry `/name` writes).

use spidair_types::Result;

use crate::entry::Entry;
use crate::session::Session;

impl Session {
    /// The name: the last `session_info` entry of the file, trimmed. `None` when there is none or its name is empty
    /// (an empty name clears it, as in Pi).
    pub fn session_name(&self) -> Result<Option<String>> {
        let name = self.entries()?.into_iter().rev().find_map(|entry| match entry {
            Entry::SessionInfo(s) => Some(s.name.unwrap_or_default()),
            _ => None,
        });
        Ok(name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()))
    }

    /// Appends a `session_info` entry naming the session (see [`Session::append_session_info`]). Returns the entry id.
    pub fn set_session_name(&mut self, name: &str) -> Result<String> {
        self.append_session_info(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_name_wins_and_an_empty_one_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        assert_eq!(session.session_name().unwrap(), None);
        session.set_session_name("  first  ").unwrap();
        assert_eq!(session.session_name().unwrap().as_deref(), Some("first"));
        session.set_session_name("second").unwrap();
        assert_eq!(session.session_name().unwrap().as_deref(), Some("second"));
        session.set_session_name("   ").unwrap();
        assert_eq!(session.session_name().unwrap(), None);
    }
}
