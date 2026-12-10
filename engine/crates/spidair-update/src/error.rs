//! What can go wrong during an update, and how it reads to a person.

use std::path::PathBuf;

/// A failed check, download, verification or install.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// A file or process operation failed.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A JSON answer did not parse.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// The server answered, but not with success.
    #[error("http {status} from {url}")]
    Http {
        /// The status code.
        status: u16,
        /// The URL that was asked (never with a token in it).
        url: String,
    },
    /// The server could not be reached, or the transfer failed.
    #[error("network: {0}")]
    Network(String),
    /// A release artifact failed its check: the signature, the digest, or the archive's shape.
    #[error("verification: {0}")]
    Verify(String),
    /// The request is refused before anything is downloaded or changed.
    #[error("{0}")]
    Refused(String),
    /// The new binary did not pass its preflight.
    #[error("preflight of {path}: {message}")]
    Preflight {
        /// The candidate binary.
        path: PathBuf,
        /// Why it failed.
        message: String,
    },
}

/// The crate's result type.
pub type Result<T, E = UpdateError> = std::result::Result<T, E>;
