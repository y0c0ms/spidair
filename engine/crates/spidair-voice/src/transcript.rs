//! What a final transcript is worth, before it reaches the agent (VM-25; operator, 2026-12-22: stray phrases and half
//! sentences were sent as messages): words the recogniser invented for noise are dropped, and a sentence that is plainly
//! not finished is held, to go with the next one.

/// The shortest utterance with voice that is a sentence (operator, 2026-12-21): less is noise, and a final of it is dropped.
const MIN_VOICED_MS: u64 = 400;
/// The shortest "yes", "no" or "stop": as Agent Hub takes them.
const MIN_ANSWER_MS: u64 = 200;
/// More words than this, plus one per [`MS_PER_WORD`] of voiced audio, were not said: speech is about three words a
/// second, and a recogniser fills noise with a whole sentence.
const WORDS_FREE: u64 = 6;
/// See [`WORDS_FREE`]: eight words a second is far past fast speech.
const MS_PER_WORD: u64 = 120;

/// Stock phrases a speech recogniser writes for silence or noise (whole transcripts, or one repeated, after the
/// normalisation of [`words`]).
const STOCK: [&str; 8] = [
    "thank you",
    "thanks",
    "thanks for watching",
    "you",
    "bye",
    "not a thing",
    "blank audio",
    "subtitles by the amara org",
];

/// Words that are no message on their own: hesitations and joining words.
const FILLERS: [&str; 13] = [
    "um", "uh", "uhm", "er", "erm", "hmm", "mm", "ah", "so", "and", "but", "then", "well",
];

/// A sentence that stops on one of these is not finished, even with a full stop after it (a recogniser often writes one
/// at a pause). Holding a whole sentence by mistake costs a few seconds; sending half of one costs a wrong answer.
const DANGLING: [&str; 15] = [
    "and", "but", "or", "um", "uh", "the", "a", "an", "because", "of", "my", "your", "our", "their", "to",
];

/// A sentence with no end mark that stops on one of these (or on a [`DANGLING`] word) is not finished.
const DANGLING_UNMARKED: [&str; 23] = [
    "so", "for", "with", "from", "in", "on", "at", "by", "that", "which", "if", "when", "then", "as", "i", "we", "is",
    "are", "was", "were", "like", "also", "than",
];

/// The words of a short answer or an order to the voice: said alone they are whole, and shorter than any sentence.
const ANSWERS: [&str; 16] = [
    "yes", "yeah", "yep", "no", "nope", "ok", "okay", "sure", "stop", "wait", "cancel", "please", "correct", "right",
    "continue", "repeat",
];

/// Whole phrases that are an answer or an order like the words of [`ANSWERS`].
const ORDERS: [&str; 12] = [
    "go ahead",
    "go on",
    "do it",
    "stop it",
    "cancel that",
    "no thanks",
    "send it",
    "faster",
    "slower",
    "speed up",
    "slow down",
    "say that again",
];

/// How a sentence sounds in the pause behind it, from the words recognised so far: how long to wait for more of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Over {
    /// A short answer or an order: nothing more comes.
    Command,
    /// It ends like a sentence.
    Done,
    /// It stops on a word that wants another one.
    Open,
    /// Nothing is known.
    #[default]
    Unsure,
}

/// How finished a transcript is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// A sentence: it is sent.
    Complete,
    /// Plainly cut in the middle: it is held for the rest.
    Unfinished,
    /// Only hesitations: held for the rest, and dropped when none comes.
    Filler,
}

/// The words of a text, lower case, without punctuation.
#[must_use]
pub fn words(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    cleaned.split_whitespace().map(str::to_owned).collect()
}

/// The text without bracketed or parenthesised tags (`"[Music]"`, `"(upbeat music)"`): a recogniser writes them for
/// sounds, not words. Unclosed tags run to the end.
fn without_tags(text: &str) -> String {
    let mut out = String::new();
    let mut close: Option<char> = None;
    for c in text.chars() {
        match close {
            Some(end) if c == end => close = None,
            Some(_) => {}
            None => match c {
                '[' => close = Some(']'),
                '(' => close = Some(')'),
                _ => out.push(c),
            },
        }
    }
    out
}

/// Whether `said` is one stock phrase, once or repeated.
fn is_stock(said: &str) -> bool {
    STOCK.iter().any(|phrase| {
        let mut rest = said;
        while let Some(next) = rest.strip_prefix(phrase) {
            if next.is_empty() {
                return true;
            }
            let Some(next) = next.strip_prefix(' ') else {
                return false;
            };
            rest = next;
        }
        false
    })
}

/// Why a final transcript is not speech: too little voiced audio, no words, a stock phrase, or more words than the voiced
/// audio can hold. The reason goes to the log; the text does not. `None` when the transcript is kept.
#[must_use]
pub fn drop_reason(text: &str, voiced_ms: u64) -> Option<String> {
    if voiced_ms < MIN_VOICED_MS && !(voiced_ms >= MIN_ANSWER_MS && is_short_answer(text)) {
        return Some(format!("{voiced_ms} ms voiced (under {MIN_VOICED_MS} ms)"));
    }
    let spoken = without_tags(text);
    if !spoken.chars().any(char::is_alphabetic) {
        return Some("only a sound tag or no words".to_owned());
    }
    let said = words(&spoken);
    if said.is_empty() {
        return Some("no words (empty or punctuation only)".to_owned());
    }
    if is_stock(&said.join(" ")) {
        return Some("stock phrase of a recogniser".to_owned());
    }
    let count = u64::try_from(said.len()).unwrap_or(u64::MAX);
    if count > WORDS_FREE + voiced_ms / MS_PER_WORD {
        return Some(format!("{count} words from {voiced_ms} ms of voice"));
    }
    None
}

/// How finished `text` is. A question or an exclamation is; a trailing comma or ellipsis, or a joining word at the end,
/// is not.
#[must_use]
pub fn finish_of(text: &str) -> Finish {
    let text = without_tags(text);
    let said = words(&text);
    if said.iter().all(|w| FILLERS.contains(&w.as_str())) {
        return Finish::Filler;
    }
    let text = text.trim_end();
    if text.ends_with(['?', '!']) {
        return Finish::Complete;
    }
    if text.ends_with("..") || text.ends_with(['…', ',', ':', ';', '-', '—']) {
        return Finish::Unfinished;
    }
    let last = said.last().map_or("", String::as_str);
    let marked = text.ends_with('.');
    if DANGLING.contains(&last) || (!marked && DANGLING_UNMARKED.contains(&last)) {
        return Finish::Unfinished;
    }
    Finish::Complete
}

/// Whether `text` is nothing but a short answer ("Yes.", "No, stop.").
#[must_use]
pub fn is_short_answer(text: &str) -> bool {
    let said = words(text);
    !said.is_empty() && said.iter().all(|w| ANSWERS.contains(&w.as_str()))
}

/// How `text` sounds in the pause behind it (Agent Hub's rule, tried on 20 recorded sentences there).
#[must_use]
pub fn over(text: &str) -> Over {
    let said = words(&without_tags(text));
    if said.is_empty() {
        return Over::Unsure;
    }
    if is_short_answer(text) || ORDERS.contains(&said.join(" ").as_str()) {
        return Over::Command;
    }
    if finish_of(text) != Finish::Complete {
        return Over::Open;
    }
    if text.trim_end().ends_with(['.', '?', '!']) {
        Over::Done
    } else {
        Over::Unsure
    }
}

/// A held beginning and what came after it, as one message: the beginning loses its trailing ellipsis.
#[must_use]
pub fn join(held: &str, next: &str) -> String {
    let held = held.trim().trim_end_matches(['.', '…']).trim_end();
    format!("{held} {}", next.trim())
}

#[cfg(test)]
mod tests {
    use super::{Finish, Over, drop_reason, finish_of, join, over};

    /// The fragments that reached the agent on their own (the operator's session, 2026-12-22).
    #[test]
    fn half_sentences_from_the_operator_are_held() {
        for text in [
            "last sentence for the",
            "Also, in every message I send,",
            "Also, we need to...",
            "we also need to increase the time for the",
            "What was the original title for the thesis in the work plan? And",
            "I kept speaking because",
            "Check the logs and.",
            "Also, we need to.",
        ] {
            assert_eq!(finish_of(text), Finish::Unfinished, "{text:?}");
        }
        for text in ["So,", "Um...", "And", "and then", "Uh, so"] {
            assert_eq!(finish_of(text), Finish::Filler, "{text:?}");
        }
    }

    #[test]
    fn whole_sentences_are_sent() {
        for text in [
            "What is the next topic?",
            "Yes.",
            "I think so.",
            "Okay, let's move on.",
            "Stop",
            "Where does it come from?",
            "That is what we were waiting for.",
            "Open the settings",
        ] {
            assert_eq!(finish_of(text), Finish::Complete, "{text:?}");
        }
    }

    #[test]
    fn a_held_beginning_joins_what_follows() {
        assert_eq!(
            join("Also, we need to...", "raise the limit."),
            "Also, we need to raise the limit."
        );
        assert_eq!(
            join("Also, in every message I send,", "there is text."),
            "Also, in every message I send, there is text."
        );
    }

    /// The noise the operator heard: a 160 ms fragment became "Not a thing." (2026-12-21).
    #[test]
    fn a_fragment_under_400_ms_is_dropped_whatever_its_words() {
        assert!(drop_reason("Not a thing.", 160).is_some());
        assert!(drop_reason("Check the failing pods.", 399).is_some());
        assert_eq!(drop_reason("Check the failing pods.", 400), None);
    }

    /// "Yes" lasts 300 ms: it was dropped as a fragment. Other words that short are still noise.
    #[test]
    fn a_short_answer_may_be_as_short_as_it_is_said() {
        for answer in ["Yes.", "No.", "Stop!", "No, wait."] {
            assert_eq!(drop_reason(answer, 200), None, "{answer}");
            assert!(drop_reason(answer, 199).is_some(), "{answer}");
        }
        assert!(drop_reason("You.", 300).is_some());
        assert!(drop_reason("The version.", 399).is_some());
    }

    #[test]
    fn the_words_so_far_tell_whether_more_is_to_come() {
        for (text, sounds) in [
            ("Yes.", Over::Command),
            ("stop", Over::Command),
            ("Go ahead.", Over::Command),
            ("Check the pods.", Over::Done),
            ("Is it running?", Over::Done),
            ("Check the pods", Over::Unsure),
            ("Check the pods and", Over::Open),
            ("Check the pods and.", Over::Open),
            ("Also, we need to...", Over::Open),
            ("Um,", Over::Open),
            ("", Over::Unsure),
            ("[Music]", Over::Unsure),
        ] {
            assert_eq!(over(text), sounds, "{text:?}");
        }
    }

    /// The noise the operator heard: whisper writes a tag for music or silence (2026-12-21).
    #[test]
    fn a_sound_tag_alone_is_dropped_and_words_beside_one_are_kept() {
        assert!(drop_reason("(upbeat music)", 1000).is_some());
        assert!(drop_reason("[Music]", 1000).is_some());
        assert!(drop_reason("[BLANK_AUDIO]", 1000).is_some());
        assert!(drop_reason("(silence)", 1000).is_some());
        assert_eq!(drop_reason("Check the pods [music]", 1000), None);
    }

    #[test]
    fn empty_punctuation_and_stock_transcripts_are_dropped() {
        assert!(drop_reason("", 1000).is_some(), "empty");
        assert!(
            drop_reason(" . ", 1000).is_some(),
            "punctuation only, whisper's answer to noise"
        );
        assert!(drop_reason("Thank you.", 1000).is_some(), "stock phrase");
        assert!(
            drop_reason("- Thank you, thank you.", 1000).is_some(),
            "a stock phrase repeated"
        );
        assert!(drop_reason("you", 1000).is_some(), "a single 'you'");
        assert!(
            drop_reason("Thank you, I need the pods.", 1000).is_none(),
            "words beyond a stock phrase are kept"
        );
    }

    #[test]
    fn more_words_than_the_voice_can_hold_are_invented() {
        let invented = "The more that devil's afraid of us, we're gonna take care of him. We're gonna go.";
        assert!(drop_reason(invented, 500).is_some());
        assert_eq!(
            drop_reason(invented, 5000),
            None,
            "the same words in five seconds were said"
        );
    }
}
