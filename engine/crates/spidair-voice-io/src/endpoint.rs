//! Utterance filters before recognition (design 5.1, 6.1; VM-12, VM-25, F5).

/// The silence phrases the recogniser invents on near-silence (VM-25, F5).
pub const STOCK_PHRASES: [&str; 2] = ["Thank you.", "[BLANK_AUDIO]"];

/// The voiced audio an utterance needs before it is sent to recognition (VM-12).
const MIN_VOICED_MS: u64 = 500;
/// The same for an utterance that may answer a reply: "yes" is 300 ms (Agent Hub's least).
const MIN_ANSWER_MS: u64 = 200;
/// The voiced audio under which a stock phrase is dropped (F5, VM-25).
const STOCK_BELOW_MS: u64 = 800;

/// Whether an utterance with `voiced_ms` of voiced audio is sent to recognition at all (VM-12: at least 500 ms).
#[must_use]
pub fn sent_to_stt(voiced_ms: u64) -> bool {
    voiced_ms >= MIN_VOICED_MS
}

/// [`sent_to_stt`] for an utterance during a reply or soon after it.
#[must_use]
pub fn answer_sent_to_stt(voiced_ms: u64) -> bool {
    voiced_ms >= MIN_ANSWER_MS
}

/// Whether a final transcript of an utterance with `voiced_ms` of voiced audio is shown and sent as a prompt (VM-25:
/// a stock phrase is dropped only under 800 ms of voiced audio). The phrase must be the whole transcript.
#[must_use]
pub fn keep_transcript(text: &str, voiced_ms: u64) -> bool {
    let whole = text.trim();
    !(voiced_ms < STOCK_BELOW_MS && STOCK_PHRASES.contains(&whole))
}
