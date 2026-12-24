//! Wire types of the MCP broker: newline-delimited JSON, one object per line, at most [`MAX_LINE`] bytes per line.
//!
//! Requests carry an `op`: `list`, `call` (answered with the same `id`), or `cancel` (no answer). Replies carry the
//! `id` of the request they answer, or no id when the request could not be read. The shapes are documented in
//! [`crate::broker`].

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spidair_types::ContentBlock;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// The longest line either side accepts, newline excluded.
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// A request from a child session to the broker. Fields not used by the `op` are absent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Client-chosen id; answered by the reply with the same id. Absent for `cancel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// `list`, `call` or `cancel`.
    pub op: String,
    /// `call`: the server name in `mcp.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// `call`: the tool name on that server (without the `mcp__<server>__` prefix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// `call`: the arguments, a JSON object.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub args: Value,
    /// `cancel`: the id of the call to abort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u64>,
}

/// A tool as the broker lists it: `server` and `name` without the `mcp__<server>__` prefix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireTool {
    /// Server name in `mcp.json`.
    pub server: String,
    /// Tool name on the server.
    pub name: String,
    /// Description for the model (may be empty).
    #[serde(default)]
    pub description: String,
    /// JSON Schema of the arguments.
    #[serde(default)]
    pub input_schema: Value,
}

/// A reply from the broker. `ok` false carries `error`; `ok` true carries the fields of the answered op.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    /// The id of the request answered; absent when the request had no readable id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// True when the op succeeded.
    pub ok: bool,
    /// `list`: the tools of the allowed servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<WireTool>>,
    /// `call`: the content blocks of the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ContentBlock>>,
    /// `call`: true when the server reports a tool error.
    #[serde(default)]
    pub is_error: bool,
    /// `ok` false: what went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    /// The answer to `list`.
    pub fn tools(id: u64, tools: Vec<WireTool>) -> Self {
        Self {
            id: Some(id),
            ok: true,
            tools: Some(tools),
            ..Self::default()
        }
    }

    /// The answer to `call`.
    pub fn content(id: u64, content: Vec<ContentBlock>, is_error: bool) -> Self {
        Self {
            id: Some(id),
            ok: true,
            content: Some(content),
            is_error,
            ..Self::default()
        }
    }

    /// An error answer; `id` is absent when the request could not be read.
    pub fn error(id: Option<u64>, text: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(text.into()),
            ..Self::default()
        }
    }
}

/// Encodes a reply as one line (with its newline). A reply over [`MAX_LINE`] becomes an error reply with the same id.
pub fn reply_line(reply: &Reply) -> String {
    let text = serde_json::to_string(reply).unwrap_or_else(|_| r#"{"ok":false,"error":"cannot encode reply"}"#.into());
    let text = if text.len() > MAX_LINE {
        let refusal = Reply::error(reply.id, "result is larger than 16 MiB");
        serde_json::to_string(&refusal).unwrap_or_default()
    } else {
        text
    };
    format!("{text}\n")
}

/// What one read of [`read_line_capped`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineRead {
    /// A complete line (or the last bytes before the end of the stream); the buffer holds its content.
    Line,
    /// A line longer than the cap. Its bytes were discarded up to the newline; the buffer is empty.
    TooLong,
    /// The stream ended with nothing left to read.
    Eof,
}

/// Reads one newline-terminated line into `buf`, keeping at most `max` bytes. A longer line is consumed and dropped
/// without growing `buf`, so an oversize line costs no memory. The newline is not stored.
pub async fn read_line_capped<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<LineRead> {
    buf.clear();
    let mut too_long = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(match (too_long, buf.is_empty()) {
                (true, _) => LineRead::TooLong,
                (false, true) => LineRead::Eof,
                (false, false) => LineRead::Line,
            });
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let used = newline.map_or(available.len(), |i| i + 1);
        let content = &available[..newline.unwrap_or(available.len())];
        if !too_long {
            if buf.len() + content.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(content);
            }
        }
        reader.consume(used);
        if newline.is_some() {
            return Ok(if too_long { LineRead::TooLong } else { LineRead::Line });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn reads_lines_and_refuses_long_ones_without_storing_them() {
        let data = b"one\nxxxxxxxxxxxxxxxxxxxx\nthree".to_vec();
        let mut reader = BufReader::with_capacity(4, &data[..]);
        let mut buf = Vec::new();
        assert_eq!(
            read_line_capped(&mut reader, &mut buf, 8).await.unwrap(),
            LineRead::Line
        );
        assert_eq!(buf, b"one");
        assert_eq!(
            read_line_capped(&mut reader, &mut buf, 8).await.unwrap(),
            LineRead::TooLong
        );
        assert_eq!(buf, Vec::<u8>::new());
        assert_eq!(
            read_line_capped(&mut reader, &mut buf, 8).await.unwrap(),
            LineRead::Line
        );
        assert_eq!(buf, b"three");
        assert_eq!(read_line_capped(&mut reader, &mut buf, 8).await.unwrap(), LineRead::Eof);
    }

    // The cap counts the line without its newline: exactly `max` bytes is a line, one more is refused. The small
    // reader chunk makes the read span several buffers.
    #[tokio::test]
    async fn a_line_of_exactly_the_cap_is_a_line() {
        let data = b"12345678\n123456789\n".to_vec();
        let mut reader = BufReader::with_capacity(3, &data[..]);
        let mut buf = Vec::new();
        assert_eq!(
            read_line_capped(&mut reader, &mut buf, 8).await.unwrap(),
            LineRead::Line
        );
        assert_eq!(buf, b"12345678");
        assert_eq!(
            read_line_capped(&mut reader, &mut buf, 8).await.unwrap(),
            LineRead::TooLong
        );
        assert!(buf.is_empty(), "an over-long line is not stored");
    }

    #[test]
    fn request_fields_follow_the_op() {
        let call: Request = serde_json::from_value(json!({"id": 3, "op": "call", "server": "s", "tool": "t"})).unwrap();
        assert_eq!(call.id, Some(3));
        assert!(call.args.is_null());
        let text = serde_json::to_string(&Request {
            op: "cancel".into(),
            target: Some(3),
            ..Request::default()
        })
        .unwrap();
        assert_eq!(text, r#"{"op":"cancel","target":3}"#);
    }

    #[test]
    fn oversize_reply_becomes_an_error_with_the_same_id() {
        let big = "x".repeat(MAX_LINE);
        let line = reply_line(&Reply::content(7, vec![ContentBlock::text(big)], false));
        let back: Reply = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(back.id, Some(7));
        assert!(!back.ok);
        assert!(back.error.unwrap_or_default().contains("16 MiB"));
    }

    /// A reply of exactly 16 MiB is the longest line the client reads, so it is sent.
    #[test]
    fn a_reply_may_be_16_mib_long_and_no_longer() {
        let empty = reply_line(&Reply::content(7, vec![ContentBlock::text("")], false));
        let reply = |len: usize| {
            let text = "x".repeat(len + 1 - empty.len());
            let line = reply_line(&Reply::content(7, vec![ContentBlock::text(text)], false));
            let reply: Reply = serde_json::from_str(&line).unwrap();
            (line.trim_end().len(), reply.ok)
        };
        assert_eq!(reply(16_777_216), (16_777_216, true));
        assert!(!reply(16_777_217).1, "one byte more is refused");
    }
}
