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
        // The branch records the folder of its source, so it also says where that folder came from.
        if let Some(tool) = self.import_mark()? {
            branch.mark_imported(&tool)?;
        }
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

    /// An imported session is one by its header, or by an answer anywhere in it (what older builds wrote). Its branches are too,
    /// also one that is cut before the first answer; text that only quotes the mark is not a mark.
    #[test]
    fn a_session_says_which_tool_it_came_from_and_so_do_its_branches() {
        let dir = tempfile::tempdir().unwrap();
        let mut own = Session::create(dir.path(), dir.path()).unwrap();
        let quoted = r#"{"importedFrom":"claude"}"#;
        let first = own.append_message(Message::User(UserMessage::new(quoted))).unwrap();
        own.append_message(Message::User(UserMessage::new("two"))).unwrap();
        assert_eq!(Session::imported_from(own.path()).unwrap(), None);
        let branch = own.branch_to_new_file(dir.path(), Some(&first)).unwrap();
        assert_eq!(Session::imported_from(branch.path()).unwrap(), None);

        let text = std::fs::read_to_string(own.path()).unwrap();
        let (header, entries) = text.split_once('\n').unwrap();
        let mut marked: serde_json::Value = serde_json::from_str(header).unwrap();
        marked["importedFrom"] = "omp".into();
        let by_header = dir.path().join("by-header.jsonl");
        std::fs::write(&by_header, format!("{marked}\n{entries}")).unwrap();
        let answer = serde_json::json!({"type": "message", "id": "zz", "parentId": first, "timestamp": "2026-12-20T10:00:00.000Z",
            "message": {"role": "assistant", "content": [], "api": "a", "provider": "p", "model": "m", "stopReason": "stop",
                "timestamp": 1, "importedFrom": "claude"}});
        let by_answer = dir.path().join("by-answer.jsonl");
        std::fs::write(&by_answer, format!("{text}{answer}\n")).unwrap();
        for (file, tool) in [(by_header, "omp"), (by_answer, "claude")] {
            assert_eq!(Session::imported_from(&file).unwrap().as_deref(), Some(tool));
            let session = Session::open(&file).unwrap();
            for leaf in [Some(first.as_str()), None] {
                let branch = session.branch_to_new_file(dir.path(), leaf).unwrap();
                assert_eq!(
                    Session::imported_from(branch.path()).unwrap().as_deref(),
                    Some(tool),
                    "{leaf:?}"
                );
            }
        }
        assert!(Session::imported_from(&dir.path().join("none.jsonl")).is_err());
    }

    /// A new session has entries (its model and its level) before it has a file: the file comes with the first message.
    #[test]
    fn a_session_with_no_file_yet_can_be_branched() {
        let dir = tempfile::tempdir().unwrap();
        let mut fresh = Session::create(dir.path(), dir.path()).unwrap();
        let model = fresh.append_model_change("anthropic", "a-model").unwrap();
        assert!(!fresh.path().exists(), "nothing was said yet");
        let branch = fresh.branch_to_new_file(dir.path(), Some(&model)).unwrap();
        assert_eq!(branch.path_entries().unwrap().len(), 1);
        assert_eq!(Session::imported_from(branch.path()).unwrap(), None);
    }

    /// The branch of a session whose name another session took says where its own came from, not where the other one did.
    #[test]
    fn the_file_of_another_session_does_not_say_where_this_one_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let mut mine = Session::create(dir.path(), dir.path()).unwrap();
        let model = mine.append_model_change("anthropic", "a-model").unwrap();
        let other = serde_json::json!({"type": "session", "version": 3, "id": "other", "timestamp": "2026-12-20T10:00:00.000Z",
            "cwd": dir.path(), "importedFrom": "omp"});
        std::fs::write(mine.path(), format!("{other}\n")).unwrap();
        for detached in [false, true] {
            if detached {
                assert!(mine.append_message(Message::User(UserMessage::new("one"))).is_err());
            }
            assert_eq!(mine.is_detached(), detached);
            let branch = mine.branch_to_new_file(dir.path(), Some(&model)).unwrap();
            assert_eq!(Session::imported_from(branch.path()).unwrap(), None, "{detached}");
        }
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
