//! Speech synthesis: the client trait, its errors, the speed passed on (VM-37), the voice choice (VM-38), the sentence
//! duration check (VM-43) and a failed speech service stops speech only (VM-152).

use crate::types::{Pcm, Speed};

/// A synthesis failure. Carries no text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TtsError {
    /// The service refused or did not answer.
    #[error("the speech service did not answer")]
    Unavailable,
    /// The service answered with an error status.
    #[error("the speech service refused the sentence (status {0})")]
    Refused(u16),
}

/// Synthesises one sentence (`POST /v1/audio/speech`, design 6.2).
pub trait TtsClient {
    /// Synthesises `text` in `voice` at `speed`.
    ///
    /// # Errors
    /// Returns [`TtsError`] when the service fails.
    fn synth(&self, text: &str, voice: &str, speed: Speed) -> Result<Pcm, TtsError>;
}
