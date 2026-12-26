//! Branching into a new session file: Pi's `createBranchedSession`, which `/fork` and `/clone` use.

use std::collections::HashMap;
use std::path::Path;

use spidair_types::{Error, Result};

use crate::entry::Entry;
use crate::session::Session;

impl Session {
    /// Writes the path from the root to `leaf` (`None`: an empty path) into a new session file in `dir`. The new
    /// header links to this file as `parentSession`; the entries keep their ids; label entries are dropped, as Pi
    /// does, and the entries around one are joined. The file is written now, even when it has no entries. This session is not changed.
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
        for entry in without_labels(entries)? {
            // The entries keep their ids and parents: the closure returns each one as it is.
            branch.append(move |_, _, _| entry)?;
        }
        branch.save_new()?;
        Ok(branch)
    }
}

/// The entries of a path without its labels. A label is an entry of the chain: the one after it names it as its parent, and
/// the path would begin there without it. That entry gets the one before the label as its parent, and a compaction that
/// keeps from a label on keeps from the entry after it.
fn without_labels(entries: Vec<Entry>) -> Result<Vec<Entry>> {
    let mut kept: Vec<Entry> = Vec::with_capacity(entries.len());
    // The labels since the last kept entry, and each label with the entry that follows it.
    let (mut open, mut next): (Vec<String>, HashMap<String, String>) = (Vec::new(), HashMap::new());
    for mut entry in entries {
        if entry.kind() == "label" {
            open.push(entry.id().to_owned());
            continue;
        }
        next.extend(open.drain(..).map(|label| (label, entry.id().to_owned())));
        if entry.parent_id().is_some_and(|parent| next.contains_key(parent)) {
            entry = entry.with_parent(kept.last().map(Entry::id))?;
        }
        if let Entry::Compaction(compaction) = &mut entry
            && let Some(after) = next.get(&compaction.first_kept_entry_id)
        {
            compaction.first_kept_entry_id.clone_from(after);
        }
        kept.push(entry);
    }
    Ok(kept)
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

    /// Pi's labels are entries of the chain. The copy kept only what followed the last one.
    #[test]
    fn a_branch_of_a_labelled_session_keeps_the_history_before_the_label() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pi.jsonl");
        let cwd = serde_json::json!(dir.path());
        let entry = |id: &str, parent: &str, rest: &str| {
            let parent = if parent.is_empty() {
                "null".into()
            } else {
                format!("\"{parent}\"")
            };
            format!("{{\"id\":\"{id}\",\"parentId\":{parent},\"timestamp\":\"2026-12-20T10:00:00.000Z\",{rest}}}\n")
        };
        let user = |text: &str| {
            format!("\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\",\"timestamp\":1}}")
        };
        let label = "\"type\":\"label\",\"targetId\":\"a1\",\"label\":\"here\"";
        let text = [
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"s\",\"timestamp\":\"2026-12-20T10:00:00.000Z\",\"cwd\":{cwd}}}\n"
            ),
            entry("a1", "", &user("one")),
            entry("a2", "a1", &user("two")),
            entry("l1", "a2", label),
            entry("l2", "l1", label),
            entry("a3", "l2", &user("three")),
        ];
        std::fs::write(&path, text.concat()).unwrap();
        let session = Session::open(&path).unwrap();
        let branch = session.branch_to_new_file(dir.path(), Some("a3")).unwrap();
        let reopened = Session::open(branch.path()).unwrap();
        assert!(reopened.leaf_reaches_root());
        assert_eq!(reopened.build_context().unwrap().messages.len(), 3);

        // A compaction that keeps from the label on.
        let kept = "\"type\":\"compaction\",\"summary\":\"s\",\"firstKeptEntryId\":\"l1\",\"tokensBefore\":1";
        std::fs::write(&path, [text.concat(), entry("c1", "a3", kept)].concat()).unwrap();
        let session = Session::open(&path).unwrap();
        let messages = session.build_context().unwrap().messages;
        let branch = session.branch_to_new_file(dir.path(), Some("c1")).unwrap();
        assert_eq!(
            Session::open(branch.path()).unwrap().build_context().unwrap().messages,
            messages
        );
        assert_eq!(messages.len(), 2, "the summary and three");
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
