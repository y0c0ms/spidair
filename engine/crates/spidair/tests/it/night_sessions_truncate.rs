//! Night 2026-12-13 (track C): a session file cut at every byte, as a kill can leave it.
//!
//! A realistic file (a model change, prompts and answers, a custom message, a compaction, a branch and an answer on it)
//! is cut at each byte offset. Every cut must open, keep every entry line that is complete (a line that ends with its
//! newline, or whose JSON is whole), build its context, and take an append that the next open reads back. A cut inside
//! the header line has no session in it yet and may fail to open.
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use spidair_session::{NewCompaction, Session};
use spidair_types::{AssistantMessage, ContentBlock, Message, StopReason, TextContent, UserMessage};

/// Writes the realistic session in `dir`; returns its file.
fn realistic_session(dir: &std::path::Path) -> std::path::PathBuf {
    let mut session = Session::create(dir, dir).unwrap();
    session.append_model_change("anthropic", "claude-sonnet-4-5").unwrap();
    for i in 0..6 {
        session
            .append_message(Message::User(UserMessage::new(format!(
                "prompt {i} with \u{e9}\u{4e2d} text"
            ))))
            .unwrap();
        session
            .append_message(Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text(TextContent {
                    text: format!("answer {i}: a line of text that is long enough to make the cut land everywhere"),
                    ..TextContent::default()
                })],
                stop_reason: StopReason::Stop,
                ..AssistantMessage::default()
            }))
            .unwrap();
    }
    session
        .append_custom_message_at(
            "note",
            spidair_types::UserContent::Text("a custom note".into()),
            true,
            None,
            1,
        )
        .unwrap();
    let first_kept = session.leaf_id().map(str::to_owned);
    session
        .append_compaction(NewCompaction {
            summary: "the summary of the first turns".into(),
            first_kept_entry_id: first_kept,
            tokens_before: 4000,
            ..NewCompaction::default()
        })
        .unwrap();
    let leaf = session.leaf_id().map(str::to_owned).unwrap();
    session.branch(&leaf).unwrap();
    session
        .append_message(Message::User(UserMessage::new("prompt after the compaction")))
        .unwrap();
    session.path().to_path_buf()
}

#[test]
fn every_byte_cut_of_a_session_file_opens_and_keeps_its_complete_entries() {
    let root = tempfile::tempdir().unwrap();
    let original = realistic_session(&root.path().join("full"));
    let bytes = std::fs::read(&original).unwrap();
    let header_end = bytes.iter().position(|b| *b == b'\n').unwrap() + 1;
    let cut_dir = root.path().join("cut");
    std::fs::create_dir_all(&cut_dir).unwrap();
    let mut checked = 0;
    for cut in header_end..=bytes.len() {
        let path = cut_dir.join("cut.jsonl");
        std::fs::write(&path, &bytes[..cut]).unwrap();
        let complete_newlines = bytes[..cut].split(|b| *b == b'\n').count() - 1;
        // Entries whose line is complete: the newline-terminated lines after the header, plus a last line with no
        // newline that is whole JSON (a cut right before the newline).
        let tail = &bytes[bytes[..cut].iter().rposition(|b| *b == b'\n').map_or(0, |p| p + 1)..cut];
        let whole_tail = usize::from(!tail.is_empty() && serde_json::from_slice::<serde_json::Value>(tail).is_ok());
        let complete = complete_newlines - 1 + whole_tail;

        let mut session = Session::open(&path).unwrap_or_else(|e| panic!("a cut at byte {cut} does not open: {e}"));
        assert!(
            session.len() == complete || session.len() == complete + 1,
            "a cut at byte {cut}: {} entries, {complete} complete lines",
            session.len()
        );
        if let Err(e) = session.build_context() {
            panic!(
                "a cut at byte {cut} has no context: {e}\nfile:\n{}",
                String::from_utf8_lossy(&bytes[..cut])
            );
        }
        // The other readers of the file: the resume list, the first prompt's label, the whole path and every entry.
        Session::list(&cut_dir).unwrap_or_else(|e| panic!("a cut at byte {cut}: the list fails: {e}"));
        Session::first_user_text(&path).unwrap_or_else(|e| panic!("a cut at byte {cut}: the first prompt fails: {e}"));
        session
            .path_entries()
            .unwrap_or_else(|e| panic!("a cut at byte {cut}: the path does not read: {e}"));
        session
            .entries()
            .unwrap_or_else(|e| panic!("a cut at byte {cut}: the entries do not read: {e}"));
        let kept = session.len();
        session
            .append_message(Message::User(UserMessage::new("after the cut")))
            .unwrap_or_else(|e| panic!("a cut at byte {cut} takes no append: {e}"));
        let reopened = Session::open(&path).unwrap_or_else(|e| panic!("a cut at byte {cut} does not reopen: {e}"));
        assert_eq!(
            reopened.len(),
            kept + 1,
            "a cut at byte {cut}: the append is not read back"
        );
        checked += 1;
        let _ = std::fs::remove_file(&path);
    }
    assert!(checked > 500, "only {checked} cuts were checked");
}
