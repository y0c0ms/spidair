//! Output truncation shared by the tools (Pi's `truncate.js`).
//!
//! Two independent limits, whichever is hit first wins: lines ([`DEFAULT_MAX_LINES`]) and bytes
//! ([`DEFAULT_MAX_BYTES`]). Head truncation never returns partial lines; tail truncation returns a partial line only
//! when the last line alone is over the byte limit.

use serde::Serialize;

/// Default line limit.
pub const DEFAULT_MAX_LINES: usize = 2000;
/// Default byte limit (50KB).
pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
/// Maximum characters per grep match line.
pub const GREP_MAX_LINE_LENGTH: usize = 500;

/// The two limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum lines kept.
    pub max_lines: usize,
    /// Maximum bytes kept.
    pub max_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_lines: DEFAULT_MAX_LINES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// Which limit cut the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TruncatedBy {
    /// The line limit.
    Lines,
    /// The byte limit.
    Bytes,
}

/// A truncated text and how it was cut (Pi's `TruncationResult`; serialised the same, for tool `details`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Truncation {
    /// The kept text.
    pub content: String,
    /// True when anything was cut.
    pub truncated: bool,
    /// The limit that cut it.
    pub truncated_by: Option<TruncatedBy>,
    /// Lines of the input (a trailing newline does not start a line).
    pub total_lines: usize,
    /// Bytes of the input.
    pub total_bytes: usize,
    /// Lines kept.
    pub output_lines: usize,
    /// Bytes kept.
    pub output_bytes: usize,
    /// True when the first kept line is the end of a longer line (tail only).
    pub last_line_partial: bool,
    /// True when the first line alone is over the byte limit (head only; nothing is kept).
    pub first_line_exceeds_limit: bool,
    /// The line limit used.
    pub max_lines: usize,
    /// The byte limit used.
    pub max_bytes: usize,
}

impl Truncation {
    fn whole(content: &str, lines: usize, limits: Limits) -> Self {
        Self::cut(content.to_owned(), None, lines, content.len(), lines, limits)
    }

    fn cut(
        content: String,
        by: Option<TruncatedBy>,
        total_lines: usize,
        total_bytes: usize,
        output_lines: usize,
        limits: Limits,
    ) -> Self {
        Self {
            output_bytes: content.len(),
            content,
            truncated: by.is_some(),
            truncated_by: by,
            total_lines,
            total_bytes,
            output_lines,
            last_line_partial: false,
            first_line_exceeds_limit: false,
            max_lines: limits.max_lines,
            max_bytes: limits.max_bytes,
        }
    }
}

fn split_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// Formats a byte count as `12B`, `1.5KB`, `2.0MB` (Pi's `formatSize`).
pub fn format_size(bytes: usize) -> String {
    #[expect(clippy::cast_precision_loss, reason = "display only")]
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", b / 1024.0)
    } else {
        format!("{:.1}MB", b / (1024.0 * 1024.0))
    }
}

/// Keeps the first lines that fit (for file reads). Never returns a partial line; when the first line alone is over
/// the byte limit, returns nothing with `first_line_exceeds_limit` set.
pub fn truncate_head(content: &str, limits: Limits) -> Truncation {
    let lines = split_lines(content);
    let total = lines.len();
    if total <= limits.max_lines && content.len() <= limits.max_bytes {
        return Truncation::whole(content, total, limits);
    }
    if lines.first().is_some_and(|l| l.len() > limits.max_bytes) {
        let mut t = Truncation::cut(String::new(), Some(TruncatedBy::Bytes), total, content.len(), 0, limits);
        t.first_line_exceeds_limit = true;
        return t;
    }
    let mut bytes = 0;
    let mut kept = 0;
    let mut by = TruncatedBy::Lines;
    for (i, line) in lines.iter().take(limits.max_lines).enumerate() {
        let n = line.len() + usize::from(i > 0);
        if bytes + n > limits.max_bytes {
            by = TruncatedBy::Bytes;
            break;
        }
        bytes += n;
        kept += 1;
    }
    if kept >= limits.max_lines {
        by = TruncatedBy::Lines;
    }
    Truncation::cut(lines[..kept].join("\n"), Some(by), total, content.len(), kept, limits)
}

/// Keeps the last lines that fit (for command output). When the last line alone is over the byte limit (or only
/// blank lines follow it), keeps its end and sets `last_line_partial`.
pub fn truncate_tail(content: &str, limits: Limits) -> Truncation {
    let lines = split_lines(content);
    let total = lines.len();
    if total <= limits.max_lines && content.len() <= limits.max_bytes {
        return Truncation::whole(content, total, limits);
    }
    let blank = |l: &str| l.trim().is_empty();
    let mut out: Vec<&str> = Vec::new();
    let mut bytes = 0;
    let mut by = TruncatedBy::Lines;
    let mut partial = false;
    for line in lines.iter().rev() {
        if out.len() >= limits.max_lines {
            break;
        }
        let sep = usize::from(!out.is_empty());
        if bytes + line.len() + sep > limits.max_bytes {
            by = TruncatedBy::Bytes;
            let remaining = limits.max_bytes.saturating_sub(bytes + sep);
            if out.is_empty() || (!blank(line) && out.iter().all(|l| blank(l)) && remaining > 0) {
                let end = tail_bytes(line, remaining);
                out.push(end);
                bytes += sep + end.len();
                partial = true;
            }
            break;
        }
        out.push(line);
        bytes += line.len() + sep;
    }
    if out.len() >= limits.max_lines && bytes <= limits.max_bytes {
        by = TruncatedBy::Lines;
    }
    out.reverse();
    let kept = out.len();
    let mut t = Truncation::cut(out.join("\n"), Some(by), total, content.len(), kept, limits);
    t.last_line_partial = partial;
    t
}

/// The last at most `max` bytes of `s`, starting on a character boundary.
fn tail_bytes(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// Cuts a line to `max_chars` characters with a `... [truncated]` suffix; returns the text and whether it was cut
/// (Pi's `truncateLine`, for grep match lines).
pub fn truncate_line(line: &str, max_chars: usize) -> (String, bool) {
    match line.char_indices().nth(max_chars) {
        Some((i, _)) => (format!("{}... [truncated]", &line[..i]), true),
        None => (line.to_owned(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lim(max_lines: usize, max_bytes: usize) -> Limits {
        Limits { max_lines, max_bytes }
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0B");
        assert_eq!(format_size(1023), "1023B");
        assert_eq!(format_size(1024), "1.0KB");
        assert_eq!(format_size(1536), "1.5KB");
        assert_eq!(format_size(DEFAULT_MAX_BYTES), "50.0KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0MB");
    }

    #[test]
    fn head_untouched_and_counts() {
        let t = truncate_head("a\nb\n", Limits::default());
        assert!(!t.truncated);
        assert_eq!(
            (t.content.as_str(), t.total_lines, t.total_bytes, t.output_lines),
            ("a\nb\n", 2, 4, 2)
        );
        assert_eq!(truncate_head("", Limits::default()).total_lines, 0);
        let exact = truncate_head("ab\ncd", lim(2, 5));
        assert!(!exact.truncated);
    }

    #[test]
    fn head_by_lines_and_bytes() {
        let t = truncate_head("1\n2\n3\n4", lim(2, 100));
        assert_eq!(
            (t.content.as_str(), t.truncated_by, t.output_lines),
            ("1\n2", Some(TruncatedBy::Lines), 2)
        );
        let t = truncate_head("aaa\nbbb\nccc", lim(10, 8));
        assert_eq!(
            (t.content.as_str(), t.truncated_by, t.output_bytes),
            ("aaa\nbbb", Some(TruncatedBy::Bytes), 7)
        );
        // Both limits hit at once: lines wins when the kept lines fit the bytes.
        let t = truncate_head("aa\nbb\ncc", lim(2, 5));
        assert_eq!(
            (t.content.as_str(), t.truncated_by),
            ("aa\nbb", Some(TruncatedBy::Lines))
        );
        let t = truncate_head("toolongline\nx", lim(10, 5));
        assert!(t.first_line_exceeds_limit);
        assert_eq!(
            (t.content.as_str(), t.output_lines, t.truncated_by),
            ("", 0, Some(TruncatedBy::Bytes))
        );
    }

    #[test]
    fn head_serialises_like_pi() {
        let v = serde_json::to_value(truncate_head("1\n2\n3", lim(1, 10))).unwrap();
        assert_eq!(v["truncatedBy"], "lines");
        assert_eq!(v["firstLineExceedsLimit"], false);
        assert_eq!(v["maxLines"], 1);
        let v = serde_json::to_value(truncate_head("1", lim(1, 10))).unwrap();
        assert!(v["truncatedBy"].is_null());
    }

    #[test]
    fn tail_by_lines_and_bytes() {
        let t = truncate_tail("1\n2\n3\n4\n", lim(2, 100));
        assert_eq!(
            (t.content.as_str(), t.truncated_by, t.total_lines),
            ("3\n4", Some(TruncatedBy::Lines), 4)
        );
        let t = truncate_tail("aaa\nbbb\nccc", lim(10, 8));
        assert_eq!(
            (t.content.as_str(), t.truncated_by),
            ("bbb\nccc", Some(TruncatedBy::Bytes))
        );
        assert!(!t.last_line_partial);
    }

    #[test]
    fn tail_partial_line() {
        let t = truncate_tail("x\nabcdefgh", lim(10, 4));
        assert_eq!(
            (t.content.as_str(), t.last_line_partial, t.output_lines),
            ("efgh", true, 1)
        );
        // Multi-byte boundary: never split a character.
        let t = truncate_tail("x\n\u{e9}\u{e9}\u{e9}", lim(10, 3));
        assert_eq!(t.content, "\u{e9}");
        // A long line followed only by blank lines keeps its end, not just the blanks.
        let t = truncate_tail("abcdefghij\n \n", lim(10, 6));
        assert_eq!((t.content.as_str(), t.last_line_partial), ("ghij\n ", true));
        // Non-blank lines after it: no partial line.
        let t = truncate_tail("abcdefghij\nxy", lim(10, 6));
        assert_eq!((t.content.as_str(), t.last_line_partial), ("xy", false));
    }

    #[test]
    fn lines_cut_by_chars() {
        assert_eq!(truncate_line("abc", 3), ("abc".to_owned(), false));
        assert_eq!(
            truncate_line("\u{e9}bcd", 2),
            ("\u{e9}b... [truncated]".to_owned(), true)
        );
    }
}
