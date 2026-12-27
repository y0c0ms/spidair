//! Spoken prompts are session entries with a voice marker (VM-112, design section 14, V18). A spoken prompt is an ordinary
//! user message in the session file; the marker is a field of that message, so the file holds the only transcript and
//! deleting the session deletes the spoken prompts with it.

use serde_json::json;
use spidair_types::UserMessage;

/// The field of a user message that marks it as spoken (VM-112).
pub const VOICE_MARKER: &str = "voice";

/// A spoken prompt: a user message with the voice marker (VM-112).
#[must_use]
pub fn spoken_prompt(text: &str) -> UserMessage {
    let mut message = UserMessage::new(text);
    message.extra.insert(VOICE_MARKER.to_owned(), json!("spoken"));
    message
}

/// Whether a user message was spoken (VM-112).
#[must_use]
pub fn is_spoken(message: &UserMessage) -> bool {
    message.extra.get(VOICE_MARKER) == Some(&json!("spoken"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Entry, Session};
    use spidair_types::Message;

    /// VM-112: a spoken prompt is stored in the session file as a user entry carrying the marker, a typed prompt is not,
    /// and both come back from the file as they were written.
    #[test]
    fn vm112_spoken_prompt_is_a_session_entry_with_a_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut session = Session::create(dir, dir).unwrap();
        session
            .append_message(Message::User(spoken_prompt("check the pods")))
            .unwrap();
        session
            .append_message(Message::User(UserMessage::new("typed")))
            .unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"voice\""), "the marker is in the session file: {text}");
        let reopened = Session::open(&path).unwrap();
        let read: Vec<(String, bool)> = reopened
            .entries()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Message(m) => match m.message {
                    Message::User(u) => Some((u.content.text(), is_spoken(&u))),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(read, [("check the pods".to_owned(), true), ("typed".to_owned(), false)]);
    }

    /// VM-112: a spoken prompt is read back as spoken, a typed one as not.
    #[test]
    fn vm112_marker_round_trips_and_only_spoken_prompts_carry_it() {
        let spoken = spoken_prompt("hello");
        let line = serde_json::to_string(&Message::User(spoken)).unwrap();
        let back: Message = serde_json::from_str(&line).unwrap();
        let Message::User(back) = back else {
            panic!("a user message")
        };
        assert!(is_spoken(&back));
        assert!(!is_spoken(&UserMessage::new("typed")));
    }

    /// VM-112: deleting the session removes its spoken prompts with it: no other file keeps them.
    #[test]
    fn vm112_deleting_the_session_deletes_its_spoken_prompts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut session = Session::create(dir, dir).unwrap();
        session
            .append_message(Message::User(spoken_prompt("a secret plan")))
            .unwrap();
        let path = session.path().to_path_buf();
        drop(session);
        std::fs::remove_file(&path).unwrap();
        // The session's own sidecar files (its lock) may remain; none may hold the spoken text.
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            let bytes = std::fs::read(entry.path()).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains("a secret plan"),
                "{:?} keeps the spoken prompt",
                entry.path()
            );
        }
    }
}
