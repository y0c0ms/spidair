//! What marks a spoken message in a conversation. Voice mode sends the user's words as `[voice] <words>`, and the first
//! such message of a context carries [`VOICE_NOTE`] in front; the screen and the session lists show the words without
//! the note (operator, 2026-12-22: every message showed the whole instruction).

use crate::message::Message;

/// The tag of every spoken message.
pub const VOICE_TAG: &str = "[voice]";

/// What the agent is told about spoken messages, once per context. It goes in a user message, never the system prompt, so
/// the cached prefix stays the same. It asks for no format: the engine turns the reply into speech (operator,
/// 2026-12-22).
pub const VOICE_NOTE: &str = "[Voice mode. Messages tagged [voice] are speech, transcribed by a speech recognizer, so a \
word may be wrong. Answer them briefly and plainly.]";

/// [`VOICE_NOTE`] for a conversation that holds a note asking for a format: an earlier build's, a phone's, or one that a
/// summary kept. Nothing else takes that format back (operator, 2026-12-27: the agent went on writing `SPOKEN:` lines).
pub const VOICE_NOTE_ANEW: &str = "[Voice mode. Messages tagged [voice] are speech, transcribed by a speech recognizer, so a \
word may be wrong. Answer them briefly and plainly, as normal text. An earlier note asked for a line that starts with \
SPOKEN: and for a line of dashes: that no longer holds, write neither.]";

/// What the first typed message after spoken ones carries in front once voice is off. It speaks of typed messages only: a
/// phone that goes on by voice later does not send its own note again.
pub const VOICE_OFF_NOTE: &str = "[Voice mode is off. This message and every other one without the [voice] tag was typed, and \
the answer is read on screen: answer as normal text. A format that an earlier voice note asked for, such as a line that \
starts with SPOKEN:, does not hold for them.]";

/// The start of a voice note, this build's or an earlier one's (a resumed session holds what was sent then).
const NOTE_START: &str = "[Voice mode.";
/// The start of [`VOICE_OFF_NOTE`], in whatever words it goes on.
const OFF_START: &str = "[Voice mode is off.";
/// The line the notes before 2026-12-24 and the phone's ask for.
const OLD_FORMAT: &str = "SPOKEN:";

/// The user text without a voice note in front of it: the note ends at the first blank line. A text without a note is
/// returned unchanged.
#[must_use]
pub fn without_voice_note(text: &str) -> &str {
    let off = text.starts_with(OFF_START);
    if !off && !text.starts_with(NOTE_START) {
        return text;
    }
    match text.split_once("\n\n") {
        // The first builds' note came with no tag on the words: it is told by its own words.
        Some((note, rest))
            if note.ends_with(']') && (off || rest.starts_with(VOICE_TAG) || note.contains("speech the user said")) =>
        {
            rest
        }
        _ => text,
    }
}

/// The user text without any voice note, also one behind the words (the phone puts it there): for a summary, where a
/// note would stand as an instruction for good.
#[must_use]
pub fn without_voice_notes(text: &str) -> String {
    let text = without_voice_note(text);
    let spoken = text.starts_with(VOICE_TAG);
    let Some(at) = text.find(" [Voice mode.").filter(|_| spoken) else {
        return text.to_owned();
    };
    let mut depth = 0usize;
    let end = text[at..].char_indices().find_map(|(i, c)| {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ => return None,
        }
        (depth == 0).then_some(at + i + 1)
    });
    // A note that was cut has no end: the rest is the note.
    format!("{}{}", &text[..at], end.map_or("", |end| &text[end..]))
}

/// What the conversation was last told about voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    /// This build's note.
    Note,
    /// A note that asks for a format.
    Format,
    /// That voice is off.
    Off,
}

fn told_by(message: &Message) -> Option<Told> {
    match message {
        Message::User(user) => {
            let text = user.content.text();
            if text.starts_with(OFF_START) {
                Some(Told::Off)
            } else if text.starts_with(VOICE_NOTE) || text.starts_with(VOICE_NOTE_ANEW) {
                Some(Told::Note)
            } else {
                // The phone's stands behind the words.
                (is_spoken(&text) && text.contains(NOTE_START)
                    || text.starts_with(NOTE_START) && without_voice_note(&text) != text)
                    .then_some(Told::Format)
            }
        }
        Message::CompactionSummary(summary) => {
            (summary.summary.contains(OLD_FORMAT) || summary.summary.contains(NOTE_START)).then_some(Told::Format)
        }
        _ => None,
    }
}

/// The note a spoken message carries in `messages`, the conversation so far: none when this build's was the last word on
/// voice.
#[must_use]
pub fn voice_note_due(messages: &[Message]) -> Option<&'static str> {
    let mut told = messages.iter().rev().filter_map(told_by);
    match told.next() {
        Some(Told::Note) => None,
        Some(Told::Format) => Some(VOICE_NOTE_ANEW),
        Some(Told::Off) if told.any(|told| told == Told::Format) => Some(VOICE_NOTE_ANEW),
        Some(Told::Off) | None => Some(VOICE_NOTE),
    }
}

/// Whether a typed message in `messages`, the conversation so far, is the first since voice ended: it then carries
/// [`VOICE_OFF_NOTE`].
#[must_use]
pub fn voice_off_due(messages: &[Message]) -> bool {
    messages
        .iter()
        .rev()
        .find_map(|message| match told_by(message) {
            Some(told) => Some(told != Told::Off),
            None => matches!(message, Message::User(user) if is_spoken(&user.content.text())).then_some(true),
        })
        .unwrap_or(false)
}

/// Whether a user message is one the user spoke.
#[must_use]
pub fn is_spoken(text: &str) -> bool {
    without_voice_note(text).starts_with(VOICE_TAG)
}

#[cfg(test)]
mod tests {
    use super::{
        VOICE_NOTE, VOICE_NOTE_ANEW, VOICE_OFF_NOTE, is_spoken, voice_note_due, voice_off_due, without_voice_note,
        without_voice_notes,
    };
    use crate::message::{CompactionSummaryMessage, Message, UserMessage};

    /// The note of 22 to 24 December, and what the phone sends.
    const OLD: &str = "[Voice mode. Messages tagged [voice], this one included, are speech the user said. Reply with only a \
line starting `SPOKEN:`.]\n\n[voice] hi";
    const PHONE: &str = "[voice] and the logs? [Voice mode. Messages tagged [voice], this one included, are speech the user \
said to a phone. Begin your reply to each with one line starting `SPOKEN:`.]";

    fn user(text: &str) -> Message {
        Message::User(UserMessage::new(text))
    }

    fn summary(text: &str) -> Message {
        Message::CompactionSummary(CompactionSummaryMessage {
            summary: text.into(),
            ..CompactionSummaryMessage::default()
        })
    }

    fn noted(note: &str) -> Message {
        user(&format!("{note}\n\n[voice] hello"))
    }

    fn off() -> Message {
        user(&format!("{VOICE_OFF_NOTE}\n\ntyped"))
    }

    /// The operator, 27 December: the session held the old note, voice ended, and the agent wrote `SPOKEN:` lines on.
    #[test]
    fn the_first_typed_message_after_spoken_ones_says_that_voice_is_off_and_only_that_one() {
        for spoken in [user(OLD), user(PHONE), noted(VOICE_NOTE), noted(VOICE_NOTE_ANEW)] {
            let mut talk = vec![user("typed before"), spoken, user("[voice] again")];
            assert!(voice_off_due(&talk));
            talk.push(off());
            assert!(!voice_off_due(&talk), "it was told");
            talk.push(user("typed"));
            assert!(!voice_off_due(&talk));
            talk.push(user("[voice] on the phone again"));
            assert!(voice_off_due(&talk), "he spoke again since");
        }
        assert!(!voice_off_due(&[]));
        assert!(!voice_off_due(&[user("only typed"), summary("nothing of voice")]));
        assert!(voice_off_due(&[
            summary("- [Voice mode. Begin with SPOKEN:]"),
            user("typed")
        ]));
        assert!(!voice_off_due(&[summary("- SPOKEN: hi"), off(), user("typed")]));
    }

    #[test]
    fn voice_on_overrules_an_older_note_wherever_it_stands() {
        assert_eq!(voice_note_due(&[user("typed")]), Some(VOICE_NOTE));
        assert_eq!(voice_note_due(&[noted(VOICE_NOTE), user("typed")]), None, "once");
        assert_eq!(voice_note_due(&[noted(VOICE_NOTE), off()]), Some(VOICE_NOTE));
        // Not a note: spoken words, and what somebody typed about voice mode.
        for text in [
            "[voice] hi",
            "[Voice mode. is broken]\n\nplease fix it",
            "see [Voice mode. x]",
        ] {
            assert_eq!(voice_note_due(&[user(text)]), Some(VOICE_NOTE), "{text}");
        }
        for old in [user(OLD), user(PHONE), summary("the user wants a line `SPOKEN:` first")] {
            assert_eq!(voice_note_due(std::slice::from_ref(&old)), Some(VOICE_NOTE_ANEW));
            assert_eq!(voice_note_due(&[old.clone(), off()]), Some(VOICE_NOTE_ANEW));
            assert_eq!(voice_note_due(&[old, noted(VOICE_NOTE_ANEW)]), None);
        }
        assert_eq!(
            voice_note_due(&[noted(VOICE_NOTE), user(PHONE)]),
            Some(VOICE_NOTE_ANEW),
            "the phone's came later"
        );
    }

    #[test]
    fn a_summary_gets_the_words_without_the_notes() {
        assert_eq!(without_voice_notes(OLD), "[voice] hi");
        assert_eq!(without_voice_notes(PHONE), "[voice] and the logs?");
        assert_eq!(
            without_voice_notes(&format!("{PHONE}\n\nmore")),
            "[voice] and the logs?\n\nmore"
        );
        assert_eq!(without_voice_notes("[voice] a [Voice mode. cut"), "[voice] a");
        assert_eq!(without_voice_notes(&format!("{VOICE_OFF_NOTE}\n\ntyped")), "typed");
        let typed = "why does it say [Voice mode. x] here?";
        assert_eq!(without_voice_notes(typed), typed);
    }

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
        let off = format!("{VOICE_OFF_NOTE}\n\ntyped\n\nmore");
        assert_eq!(without_voice_note(&off), "typed\n\nmore");
        assert!(!is_spoken(&off));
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
