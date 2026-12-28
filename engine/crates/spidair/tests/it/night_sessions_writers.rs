//! Night 2026-12-13 (track C): two handles on one session file append at the same time. Not Unix-only: the two handles
//! are plain library handles, so this runs on every platform (its name is a proof test of the change record).

use std::collections::HashSet;

use spidair_session::Session;
use spidair_types::{Message, UserMessage};

/// Two handles on one session file append at the same time (two processes do the same through their own handles): every
/// append of both is in the file once, every line is a JSON object, and reopening the file reads all of them.
#[test]
fn two_writers_appending_at_once_lose_no_entry() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = Session::create(dir.path(), dir.path()).unwrap();
    first.append_message(Message::User(UserMessage::new("seed"))).unwrap();
    let path = first.path().to_path_buf();
    let second = Session::open(&path).unwrap();
    let per_writer = 300;
    let writers: Vec<_> = [("a", first), ("b", second)]
        .into_iter()
        .map(|(tag, mut session)| {
            std::thread::spawn(move || {
                for i in 0..per_writer {
                    session
                        .append_message(Message::User(UserMessage::new(format!("{tag}-{i}"))))
                        .unwrap_or_else(|e| panic!("writer {tag} append {i}: {e}"));
                }
            })
        })
        .collect();
    for writer in writers {
        writer.join().unwrap();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let mut seen = HashSet::new();
    let mut entries = 0;
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        if value["type"] == "session" {
            continue;
        }
        let id = value["id"].as_str().unwrap().to_owned();
        assert!(seen.insert(id), "an entry is in the file twice");
        entries += 1;
    }
    assert_eq!(entries, 1 + 2 * per_writer, "every append is in the file");
    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.len(), 1 + 2 * per_writer, "reopening reads every append");
    assert!(reopened.build_context().is_ok());
}
