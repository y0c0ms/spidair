//! The errors of the checkpoint store.

use std::io;

/// What a checkpoint operation can fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file could not be read, written or removed.
    #[error("checkpoint store: {0}")]
    Io(#[from] io::Error),
    /// A manifest is not valid JSON, or could not be written.
    #[error("checkpoint manifest: {0}")]
    Json(#[from] serde_json::Error),
    /// No turn has this id (it was pruned, or never existed).
    #[error("no checkpoint turn {0}")]
    NoTurn(u64),
    /// The turn did not touch this file.
    #[error("turn {1} did not touch {0}")]
    NotInTurn(String, u64),
    /// A turn is still running; it must finish before files are restored.
    #[error("a turn is still running; rewind after it finishes")]
    TurnOpen,
}

/// Result of a checkpoint operation.
pub type Result<T> = std::result::Result<T, Error>;
