//! Branching into a new session file: Pi's `createBranchedSession`, which `/fork` and `/clone` use.

use std::path::Path;

use spidair_types::{Error, Result};

use crate::session::Session;

impl Session {
    /// Writes the path from the root to `leaf` (`None`: an empty path) into a new session file in `dir`. The new
    /// header links to this file as `parentSession`; the entries keep their ids; label entries are dropped, as Pi
    /// does. The file is written now, even when it has no entries. This session is not changed.
    pub fn branch_to_new_file(&self, dir: &Path, leaf: Option<&str>) -> Result<Session> {
        let leaf = match leaf {
            None => None,
            Some(id) => Some(
                self.index_of(id)
                    .ok_or_else(|| Error::Session(format!("entry {id} not found")))?,
            ),
        };
        let entries = self.load(&self.path_to(leaf))?;
        let mut branch = Session::create_with(dir, Path::new(self.cwd()), Some(self.path().display().to_string()))?;
        for entry in entries.into_iter().filter(|e| e.kind() != "label") {
            // The entries keep their ids and parents: the closure returns each one as it is.
            branch.append(move |_, _, _| entry)?;
        }
        branch.save_new()?;
        Ok(branch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{Message, UserMessage};

    /// A branch of two or more entries keeps their ids in order: the second copied entry is written to a file that
    /// already holds the first, and must be found there.
    #[test]
    fn a_branch_of_two_entries_keeps_their_ids_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let second = session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        let branch = session.branch_to_new_file(dir.path(), Some(&second)).unwrap();
        let original: Vec<String> = session
            .path_entries()
            .unwrap()
            .iter()
            .map(|e| e.id().to_owned())
            .collect();
        let copied: Vec<String> = branch
            .path_entries()
            .unwrap()
            .iter()
            .map(|e| e.id().to_owned())
            .collect();
        assert_eq!(copied, original);
    }

    #[test]
    fn a_branch_holds_the_path_to_its_leaf_and_links_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let first = session.append_message(Message::User(UserMessage::new("one"))).unwrap();
        let second = session.append_message(Message::User(UserMessage::new("two"))).unwrap();
        session
            .append_message(Message::User(UserMessage::new("three")))
            .unwrap();

        let branch = session.branch_to_new_file(dir.path(), Some(&first)).unwrap();
        assert_ne!(branch.id(), session.id());
        assert_eq!(
            branch.header().parent_session.as_deref(),
            Some(session.path().to_str().unwrap())
        );
        assert_eq!(branch.leaf_id(), Some(first.as_str()));
        assert_eq!(branch.len(), 1);
        assert!(branch.path().exists());
        assert_eq!(session.len(), 3, "the source is unchanged");

        let reopened = Session::open(branch.path()).unwrap();
        assert_eq!(reopened.leaf_id(), Some(first.as_str()));
        assert_ne!(second, first);
    }

    #[test]
    fn no_leaf_gives_an_empty_file_and_an_unknown_leaf_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("hi"))).unwrap();
        let empty = session.branch_to_new_file(dir.path(), None).unwrap();
        assert!(empty.is_empty());
        assert!(empty.path().exists());
        assert!(Session::open(empty.path()).unwrap().is_empty());
        assert!(session.branch_to_new_file(dir.path(), Some("nope")).is_err());
    }
}
