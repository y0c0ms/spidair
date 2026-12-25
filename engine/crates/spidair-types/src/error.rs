//! The one error type of the engine crates.

/// Errors shared by the engine crates.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// File or process I/O failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// JSON could not be read or written.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// The model API failed.
    #[error("provider{}: {message}", status.map(|s| format!(" (HTTP {s})")).unwrap_or_default())]
    Provider {
        /// HTTP status, when there was a response.
        status: Option<u16>,
        /// What went wrong.
        message: String,
        /// True when the same request may succeed later (rate limit, overload, network).
        retryable: bool,
    },
    /// The operation was cancelled.
    #[error("aborted")]
    Aborted,
    /// A tool failed.
    #[error("tool: {0}")]
    Tool(String),
    /// Configuration is missing or invalid.
    #[error("config: {0}")]
    Config(String),
    /// A session file is invalid or could not be updated.
    #[error("session: {0}")]
    Session(String),
}

impl Error {
    /// A provider error.
    pub fn provider(status: Option<u16>, message: impl Into<String>, retryable: bool) -> Self {
        Self::Provider {
            status,
            message: message.into(),
            retryable,
        }
    }

    /// True when retrying the same operation may succeed.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Provider { retryable: true, .. })
    }
}

/// Result with [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_retry() {
        let e = Error::provider(Some(429), "rate limited", true);
        assert_eq!(e.to_string(), "provider (HTTP 429): rate limited");
        assert!(e.is_retryable());
        let e = Error::provider(None, "connection reset", false);
        assert_eq!(e.to_string(), "provider: connection reset");
        assert!(!e.is_retryable());
        assert_eq!(Error::Aborted.to_string(), "aborted");
        assert_eq!(Error::Tool("x".into()).to_string(), "tool: x");
        assert_eq!(Error::Config("x".into()).to_string(), "config: x");
        assert_eq!(Error::Session("x".into()).to_string(), "session: x");
        let io: Error = std::io::Error::other("disk").into();
        assert_eq!(io.to_string(), "io: disk");
        let json: Error = serde_json::from_str::<u8>("x").unwrap_err().into();
        assert!(json.to_string().starts_with("json: "));
        assert!(!json.is_retryable());
    }
}
