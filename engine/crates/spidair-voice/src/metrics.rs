//! Turn metrics (VM-160, design section 17): the times of one voice turn, written as one JSON line with no words. The
//! fields are the speech end, the acknowledgement start and the first audio, all in milliseconds from the turn start.

use serde_json::json;
use std::io::{self, Write};

/// The times of one voice turn (VM-160). `ack_ms` and `first_audio_ms` are `None` when the turn had none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnMetrics {
    /// The turn's end, in milliseconds from its start.
    pub end_ms: u64,
    /// The acknowledgement's start, when the turn had one (VM-30).
    pub ack_ms: Option<u64>,
    /// The first audio of the answer, when it was spoken.
    pub first_audio_ms: Option<u64>,
}

impl TurnMetrics {
    /// The metrics line: one JSON object, the three times, `null` for a time the turn did not have.
    #[must_use]
    pub fn line(&self) -> String {
        json!({
            "end_ms": self.end_ms,
            "ack_ms": self.ack_ms,
            "first_audio_ms": self.first_audio_ms,
        })
        .to_string()
    }

    /// Writes the line and its newline to `out` (the metrics file is opened by the caller).
    ///
    /// # Errors
    /// Returns the write error of `out`.
    pub fn write_to(&self, out: &mut impl Write) -> io::Result<()> {
        writeln!(out, "{}", self.line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm160_turn_writes_one_line_with_the_three_times() {
        let metrics = TurnMetrics {
            end_ms: 2400,
            ack_ms: Some(120),
            first_audio_ms: Some(980),
        };
        let mut out = Vec::new();
        metrics.write_to(&mut out).expect("write to a vec");
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(text.lines().count(), 1, "one line per turn");
        let value: serde_json::Value = serde_json::from_str(text.trim()).expect("json");
        assert_eq!(value["end_ms"], 2400);
        assert_eq!(value["ack_ms"], 120);
        assert_eq!(value["first_audio_ms"], 980);
    }

    #[test]
    fn vm160_missing_times_are_null_and_no_words_are_written() {
        let line = TurnMetrics {
            end_ms: 10,
            ack_ms: None,
            first_audio_ms: None,
        }
        .line();
        let value: serde_json::Value = serde_json::from_str(&line).expect("json");
        assert!(value["ack_ms"].is_null() && value["first_audio_ms"].is_null());
        assert!(
            line.chars().all(|c| c.is_ascii_digit()
                || "{}[]:,\"_".contains(c)
                || c.is_ascii_lowercase()
                || c == 'n'
                || c == 'u'
                || c == 'l'),
            "only keys, numbers and null: {line}"
        );
    }
}
