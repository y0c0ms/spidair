//! The part of a session's active path a resume does not load: it stays in the file and is read a piece at a time,
//! newest first, when the screen needs it (the view scrolls up to it, or a search reads all of it).

use crate::session::PathReader;

/// A piece grows to about this many entries, or [`PIECE_BYTES`] of lines, and then back to where one may start.
const PIECE_ENTRIES: usize = 256;
/// The bytes of lines a piece grows to when its entries are large (tool output, images).
const PIECE_BYTES: u64 = 2 << 20;

/// The entries of a session's active path before a position (see `Session::older_entries`). It holds where each line is,
/// not the entries.
#[derive(Debug)]
pub struct OlderEntries {
    reader: PathReader,
    /// Whether a piece may start at each position: an assistant message or a compaction, so no tool result is read
    /// apart from its call.
    starts: Vec<bool>,
}

impl OlderEntries {
    pub(crate) fn new(reader: PathReader, starts: Vec<bool>) -> Self {
        Self { reader, starts }
    }

    /// The number of entries, which is also the path position they end at.
    pub fn len(&self) -> usize {
        self.starts.len()
    }

    /// True when there is nothing older.
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    /// The piece that ends before path position `end`: where it starts (less than `end`, unless `end` is 0) and its
    /// entries, oldest first, read from the file as they are taken.
    pub fn read_before(&self, end: usize) -> (usize, PathReader) {
        let end = end.min(self.len());
        let mut start = end;
        let mut bytes = 0;
        while start > 0 {
            start -= 1;
            bytes += self.reader.span_len(start);
            let full = end - start >= PIECE_ENTRIES || bytes >= PIECE_BYTES;
            if full && self.starts.get(start).copied().unwrap_or(false) {
                break;
            }
        }
        (start, self.reader.slice(start..end))
    }
}

#[cfg(test)]
mod tests {
    use spidair_types::{AssistantMessage, ContentBlock, Message, ToolCall, ToolResultMessage, UserMessage};

    use crate::{Entry, NewCompaction, Session};

    /// A turn: a prompt, `calls` tool rounds, an answer. Returns the prompt's entry id.
    fn turn(session: &mut Session, n: usize, calls: usize) -> String {
        let prompt = session
            .append_message(Message::User(UserMessage::new(format!("prompt {n}"))))
            .unwrap();
        for c in 0..calls {
            let id = format!("call-{n}-{c}");
            let call = ToolCall::new(id.clone(), "bash", serde_json::json!({}));
            session
                .append_message(Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::ToolCall(call)],
                    ..Default::default()
                }))
                .unwrap();
            session
                .append_message(Message::ToolResult(ToolResultMessage {
                    tool_call_id: id,
                    tool_name: "bash".into(),
                    ..Default::default()
                }))
                .unwrap();
        }
        session
            .append_message(Message::Assistant(AssistantMessage::default()))
            .unwrap();
        prompt
    }

    fn role(entry: &Entry) -> &str {
        match entry {
            Entry::Message(m) => m.message.role(),
            _ => "other",
        }
    }

    #[test]
    fn the_pieces_cover_every_older_entry_once_and_never_start_at_a_tool_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        let mut prompts = Vec::new();
        for n in 0..200 {
            prompts.push(turn(&mut session, n, n % 7));
        }
        session
            .append_compaction(NewCompaction {
                summary: "s".into(),
                first_kept_entry_id: Some(prompts[190].clone()),
                ..Default::default()
            })
            .unwrap();
        let reopened = Session::open(session.path()).unwrap();
        let shown = reopened.shown_from(0);
        assert!(shown <= reopened.context_start(), "nothing of the context is left out");
        assert!(
            reopened.context_start() - shown <= 2,
            "{shown} against {}",
            reopened.context_start()
        );
        let older = reopened.older_entries(shown);
        assert_eq!(older.len(), shown);
        let mut read = Vec::new();
        let mut end = older.len();
        let mut pieces = 0;
        while end > 0 {
            let (start, entries) = older.read_before(end);
            assert!(start < end, "each piece makes progress");
            let entries: Vec<Entry> = entries.collect();
            assert_eq!(entries.len(), end - start);
            if start > 0 {
                assert_eq!(
                    role(&entries[0]),
                    "assistant",
                    "a piece starts at an answer, not at a result"
                );
            }
            read.splice(0..0, entries);
            end = start;
            pieces += 1;
        }
        assert!(pieces > 1, "{pieces} pieces of {shown} entries");
        let path = reopened.path_entries().unwrap();
        assert_eq!(read, path[..shown]);
        let rest: Vec<Entry> = reopened.path_reader_from(shown).collect();
        assert_eq!(rest, path[shown..]);
    }

    #[test]
    fn a_resume_shows_at_least_the_minimum_and_all_of_a_short_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        for n in 0..3 {
            turn(&mut session, n, 1);
        }
        assert_eq!(session.shown_from(0), 0, "no compaction: everything is shown");
        for n in 3..40 {
            turn(&mut session, n, 1);
        }
        session
            .append_compaction(NewCompaction {
                summary: "nothing kept".into(),
                first_kept_entry_id: None,
                ..Default::default()
            })
            .unwrap();
        let len = session.path_entries().unwrap().len();
        let shown = session.shown_from(20);
        assert!(len - shown >= 20, "{shown} of {len}");
        assert!(len - shown < 30, "{shown} of {len}");
        assert_eq!(session.shown_from(len + 5), 0);
    }

    /// A session of `turns` prompts of `bytes` bytes, each with a short answer: the prompts have the even positions.
    fn chat(dir: &std::path::Path, turns: usize, bytes: usize) -> Session {
        let mut session = Session::create(dir, dir).unwrap();
        for _ in 0..turns {
            session
                .append_message(Message::User(UserMessage::new("x".repeat(bytes))))
                .unwrap();
            session
                .append_message(Message::Assistant(AssistantMessage::default()))
                .unwrap();
        }
        session
    }

    /// Scrolling up reads a screenful of pieces at most: a piece per answer would read the file hundreds of times.
    #[test]
    fn a_piece_of_short_entries_is_the_256_before_the_end_back_to_an_answer() {
        let dir = tempfile::tempdir().unwrap();
        let older = chat(dir.path(), 300, 10).older_entries(600);
        assert!(!older.is_empty());
        let (start, entries) = older.read_before(600);
        assert_eq!((start, entries.count()), (343, 257), "344 is a prompt, so one more");
        assert_eq!(older.read_before(343).0, 87);
        assert_eq!(older.read_before(87).0, 0, "the rest");
    }

    /// Large entries (tool output, images) end a piece at 2 MiB: one of 256 entries could take hundreds of megabytes.
    #[test]
    fn a_piece_of_large_entries_ends_at_two_mebibytes() {
        let dir = tempfile::tempdir().unwrap();
        let older = chat(dir.path(), 20, 300_000).older_entries(40);
        let (start, entries) = older.read_before(40);
        // Seven prompts (positions 38 down to 26) are 2.1 MB; the answer before the last of them is at 25.
        assert_eq!((start, entries.count()), (25, 15));
    }

    #[test]
    fn a_session_shown_from_its_start_has_nothing_older() {
        let dir = tempfile::tempdir().unwrap();
        let older = chat(dir.path(), 2, 10).older_entries(0);
        assert!(older.is_empty());
        assert_eq!(older.read_before(5).0, 0);
    }
}
