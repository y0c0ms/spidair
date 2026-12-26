//! Speech-to-text: the client trait and its errors. The endpoint is the configured local one only (VM-20), the
//! vocabulary check (VM-21), and an endpoint that refuses or does not answer stops capture (VM-22, F13).

/// A speech-to-text failure. Carries no transcript text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SttError {
    /// The endpoint refused the connection or did not answer.
    #[error("Transcription is down")]
    Unavailable,
    /// The endpoint answered with an error status.
    #[error("the transcription endpoint refused the request (status {0})")]
    Refused(u16),
}

/// Sends a 16 kHz mono WAV and returns the transcript (VM-20).
pub trait SttClient {
    /// Transcribes one WAV file's bytes.
    ///
    /// # Errors
    /// Returns [`SttError`] when the endpoint is down or refuses the request.
    fn transcribe(&self, wav: &[u8]) -> Result<String, SttError>;
}
