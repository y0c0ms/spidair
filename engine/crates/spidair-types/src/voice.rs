//! What marks a spoken message in a conversation. Voice mode sends the user's words as `[voice] <words>`, and the first
//! such message of a context carries [`VOICE_NOTE`] in front; the screen and the session lists show the words without
//! the note (operator, 2026-12-22: every message showed the whole instruction).

/// The tag of every spoken message.
pub const VOICE_TAG: &str = "[voice]";

/// What the agent is told about spoken messages, once per context. It goes in a user message, never the system prompt, so
/// the cached prefix stays the same. It asks for no format: the engine turns the reply into speech (operator,
/// 2026-12-22).
pub const VOICE_NOTE: &str = "[Voice mode. Messages tagged [voice] are speech, transcribed by a speech recognizer, so a \
word may be wrong. Answer them briefly and plainly.]";

/// The start of a voice note, this build's or an earlier one's (a resumed session holds what was sent then).
const NOTE_START: &str = "[Voice mode.";

/// The user text without a voice note in front of it: the note ends at the first blank line. A text without a note is
/// returned unchanged.
#[must_use]
pub fn without_voice_note(text: &str) -> &str {
    if !text.starts_with(NOTE_START) {
        return text;
    }
    match text.split_once("\n\n") {
        // The first builds' note came with no tag on the words: it is told by its own words.
        Some((note, rest))
            if note.ends_with(']') && (rest.starts_with(VOICE_TAG) || note.contains("speech the user said")) =>
        {
            rest
        }
        _ => text,
    }
}

/// Whether a user message is one the user spoke.
#[must_use]
pub fn is_spoken(text: &str) -> bool {
    without_voice_note(text).starts_with(VOICE_TAG)
}

#[cfg(test)]
mod tests {
    use super::{VOICE_NOTE, is_spoken, without_voice_note};

    #[test]
    fn the_note_is_cut_from_what_the_screen_shows() {
        let first = format!("{VOICE_NOTE}\n\n[voice] check the pods");
        assert_eq!(without_voice_note(&first), "[voice] check the pods");
        // A note of an earlier build, which a resumed session holds.
        let old = "[Voice mode. Reply with a line starting `SPOKEN:`.]\n\n[voice] hi";
        assert_eq!(without_voice_note(old), "[voice] hi");
        let untagged = "[Voice mode. This message is speech the user said.]\n\nhi";
        assert_eq!(without_voice_note(untagged), "hi");
        assert_eq!(without_voice_note("[voice] again"), "[voice] again");
        let typed = "[Voice mode. is broken]\n\nplease fix it";
        assert_eq!(
            without_voice_note(typed),
            typed,
            "a typed message about voice mode is kept whole"
        );
    }

    #[test]
    fn spoken_messages_are_told_from_typed_ones() {
        assert!(is_spoken(&format!("{VOICE_NOTE}\n\n[voice] hello")));
        assert!(is_spoken("[voice] hello"));
        assert!(!is_spoken("hello"));
        assert!(!is_spoken("[job job-1] done"));
    }
}
