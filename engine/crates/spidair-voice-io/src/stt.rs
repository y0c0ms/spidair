//! The speech-to-text answer parser (design 6.1, VM-20): the transcript text of a whisper-compatible answer.

use crate::clients::ClientError;
use serde_json::Value;

/// The transcript text of an answer body: the trimmed `text` string of a JSON object. Any bytes are accepted: a body that
/// is not UTF-8 JSON with a text string is an error, and no input panics.
///
/// # Errors
/// When the body is not UTF-8 JSON with a `text` string.
pub fn parse_text(body: &[u8]) -> Result<String, ClientError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| ClientError::Malformed("not JSON"))?;
    value
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .ok_or(ClientError::Malformed("no text field"))
}
