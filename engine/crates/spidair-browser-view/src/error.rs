//! Errors of the view client.

/// Result alias for the view client.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything the view client can fail with. Messages never include the view token.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading the daemon file or the platform permission check failed.
    #[error("daemon file: {0}")]
    Io(#[from] std::io::Error),
    /// The daemon file or a server message is not valid JSON of the expected shape.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The daemon file is readable by group or others. Fix it with `chmod 600`.
    #[error("daemon file {0} is readable by other users; expected mode 0600")]
    InsecureFile(String),
    /// The daemon file has no usable port or token.
    #[error("daemon file has no usable port or token")]
    BadDaemonFile,
    /// The URL is not a localhost `ws://` URL, or the token has characters outside the URL-safe set.
    #[error("refusing view URL: {0}")]
    BadUrl(String),
    /// A server message carries an envelope version other than 1, or a hello with a protocol below 1.
    #[error("unsupported view protocol version {0}")]
    UnsupportedVersion(String),
    /// A server message is missing its `type` or has a field of the wrong type.
    #[error("malformed view message: {0}")]
    Malformed(String),
    /// The WebSocket failed: connect, handshake (bad token), or transport.
    #[error("websocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    /// A frame's `jpeg` field is not valid base64.
    #[error("frame jpeg is not valid base64: {0}")]
    Base64(#[from] base64::DecodeError),
    /// `stop`, `resume` or `send_input` was called after the connection ended.
    #[error("view connection is closed")]
    Closed,
    /// `send_input` got input the wire cannot carry (a non-finite coordinate or delta). Nothing was sent.
    #[error("invalid view input: {0}")]
    InvalidInput(String),
}
