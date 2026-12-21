//! The spoken acknowledgement: a fixed phrase chosen by code at the end of an utterance (VM-30, VM-31).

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
