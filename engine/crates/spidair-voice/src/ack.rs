//! The spoken acknowledgement: a fixed phrase chosen by code at the end of an utterance (VM-30, VM-31).

/// Said when the agent starts a tool before it has said anything (operator, 2026-12-22: silence until the final answer).
pub const TOOL_PHRASES: [&str; 4] = ["Checking.", "On it.", "Let me check.", "Let me look."];
/// Said when the answer has not started after [`SLOW_ANSWER_MS`].
pub const SLOW_PHRASES: [&str; 3] = ["One moment.", "Let me think.", "Let me see."];
/// Said on long work, every `voice.spokenProgressSec` or so without speech.
pub const PROGRESS_PHRASES: [&str; 3] = ["Still working on it.", "Still on it.", "This is taking a while."];
/// Said when the agent's run ends on an error.
pub const FAILED_PHRASE: &str = "That failed. The details are on screen.";
/// Said when the agent waits for an answer on screen.
pub const WAITING_PHRASE: &str = "I need your answer on screen.";
/// Said once when the run stops to wait for a usage window or after a refusal, which can last hours.
pub const HELD_UP_PHRASE: &str = "I have to wait before I can go on. The screen says why.";
/// How long after his words are sent the user hears nothing before the engine says something: with the way to the
/// speaker it is under a second (operator, 2026-12-27: he heard no acknowledgement).
pub const SLOW_ANSWER_MS: u64 = 700;

/// The phrase of `set` for the `seq`-th time: the set in rotation.
#[must_use]
pub fn rotate(set: &[&'static str], seq: u64) -> &'static str {
    let len = u64::try_from(set.len().max(1)).unwrap_or(1);
    let index = usize::try_from(seq % len).unwrap_or(0);
    set.get(index).copied().unwrap_or("Okay.")
}

/// Every phrase the engine may say: the helper renders them when voice turns on, so they play at once.
#[must_use]
pub fn all_phrases() -> Vec<&'static str> {
    TOOL_PHRASES
        .iter()
        .chain(&SLOW_PHRASES)
        .chain(&PROGRESS_PHRASES)
        .copied()
        .chain([
            FAILED_PHRASE,
            WAITING_PHRASE,
            HELD_UP_PHRASE,
            crate::answer::REST_ON_SCREEN,
        ])
        .collect()
}

/// The phrase set. Pre-rendered; never sent to the agent and never stored as an assistant entry.
pub const PHRASES: [&str; 6] = ["Got it.", "On it.", "Okay.", "Right.", "Sure.", "Understood."];

/// The phrase for the utterance with sequence number `seq`: the set in rotation, so back-to-back utterances differ.
#[must_use]
pub fn choose(seq: u64) -> &'static str {
    let len = u64::try_from(PHRASES.len()).unwrap_or(1);
    let index = usize::try_from(seq % len).unwrap_or(0);
    PHRASES.get(index).copied().unwrap_or("Okay.")
}

/// One acknowledgement per utterance (the ledger of utterance ids).
#[derive(Debug, Default)]
pub struct AckLedger {
    acked: std::collections::BTreeSet<u64>,
}

impl AckLedger {
    /// Returns true the first time an utterance is acknowledged, false after.
    pub fn take(&mut self, utterance: u64) -> bool {
        self.acked.insert(utterance)
    }
}
