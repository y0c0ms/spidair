//! Server-sent events decoder (port of Pi's `utils/sse.js` `SseDecoder`).
//!
//! Lines end with LF, CRLF or CR; a blank line ends an event. Bytes are split on the ASCII line ends before they
//! are decoded, so a UTF-8 character split across chunks is never broken.

/// One decoded event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, if any.
    pub event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub data: String,
}

/// Incremental decoder: feed chunks with [`SseDecoder::push`], then call [`SseDecoder::finish`].
#[derive(Debug, Default)]
pub struct SseDecoder {
    line: Vec<u8>,
    skip_lf: bool,
    event: Option<String>,
    data: Vec<String>,
}

impl SseDecoder {
    /// Takes the next bytes and returns the events they complete.
    pub fn push(&mut self, mut bytes: &[u8]) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if self.skip_lf && !bytes.is_empty() {
            self.skip_lf = false;
            bytes = bytes.strip_prefix(b"\n").unwrap_or(bytes);
        }
        while let Some(i) = bytes.iter().position(|c| *c == b'\r' || *c == b'\n') {
            self.line.extend_from_slice(&bytes[..i]);
            let line = std::mem::take(&mut self.line);
            out.extend(self.decode_line(&line));
            let cr = bytes[i] == b'\r';
            self.skip_lf = cr && i + 1 == bytes.len();
            let skip = if cr && bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 };
            bytes = &bytes[i + skip..];
        }
        self.line.extend_from_slice(bytes);
        out
    }

    /// Ends the stream: returns the last event when the stream ended without a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() {
            let _ = self.decode_line(&line);
        }
        self.flush()
    }

    fn decode_line(&mut self, line: &[u8]) -> Option<SseEvent> {
        if line.is_empty() {
            return self.flush();
        }
        if line[0] == b':' {
            return None;
        }
        let line = String::from_utf8_lossy(line);
        let (field, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {}
        }
        None
    }

    fn flush(&mut self) -> Option<SseEvent> {
        let event = self.event.take();
        if event.is_none() && self.data.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.data).join("\n");
        Some(SseEvent { event, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(event: Option<&str>, data: &str) -> SseEvent {
        SseEvent {
            event: event.map(str::to_owned),
            data: data.to_owned(),
        }
    }

    #[test]
    fn decodes_events_across_chunks_and_line_ends() {
        let mut d = SseDecoder::default();
        assert_eq!(d.push(b"event: a\r"), []);
        assert_eq!(d.push(b"\ndata: 1\r\n"), []);
        assert_eq!(d.push(b"data: 2\n\n: comment\n"), [ev(Some("a"), "1\n2")]);
        assert_eq!(d.push(b"data:x\r\rdata"), [ev(None, "x")]);
        assert_eq!(d.push(b"\n\n"), [ev(None, "")]);
        assert_eq!(d.push(b"\n\nretry: 5\n\n"), []);
        // a UTF-8 character split across chunks
        let text = "data: h\u{e9}\n\n".as_bytes();
        assert_eq!(d.push(&text[..8]), []);
        assert_eq!(d.push(&text[8..]), [ev(None, "h\u{e9}")]);
        assert_eq!(d.push(b""), []);
        assert_eq!(d.push(b"data: tail"), []);
        assert_eq!(d.finish(), Some(ev(None, "tail")));
        assert_eq!(d.finish(), None);
    }
}
