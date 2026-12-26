//! Paste attachment, pure logic: which pasted blocks of a prompt are big enough, the config, and the text that replaces
//! a block once it is saved as a file. Mirrors `extensions/paste-file/logic.ts`; the dialog and the App wiring are
//! separate.

use crate::text::slice_or_empty;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The dialog option that attaches the blocks as files.
pub const ATTACH_OPTION: &str = "Attach as file (Recommended)";
/// The dialog option that sends the prompt as it is.
pub const INLINE_OPTION: &str = "Send inline";

/// Default `minLines`: a paste of at least this many lines is a candidate.
pub const DEFAULT_MIN_LINES: usize = 25;

/// Longest first-line excerpt in a reference line, in chars.
const FIRST_LINE_CHARS: usize = 80;

/// The config namespace `paste-file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteFileConfig {
    /// `false` turns the feature off.
    pub enabled: bool,
    /// Smallest paste, in lines, that is attached.
    pub min_lines: usize,
    /// `false`: a big paste is attached without asking.
    pub ask: bool,
}

impl Default for PasteFileConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_lines: DEFAULT_MIN_LINES,
            ask: true,
        }
    }
}

impl PasteFileConfig {
    /// Reads the `paste-file` object. Only the JSON `false` turns `enabled` or `ask` off. `minLines` must be a whole
    /// number of at least 1; any other value, and a non-object `raw`, take the defaults.
    #[must_use]
    pub fn from_json(raw: &serde_json::Value) -> Self {
        let Some(obj) = raw.as_object() else {
            return Self::default();
        };
        let flag = |key: &str| obj.get(key) != Some(&serde_json::Value::Bool(false));
        Self {
            enabled: flag("enabled"),
            min_lines: obj
                .get("minLines")
                .and_then(whole_min_lines)
                .unwrap_or(DEFAULT_MIN_LINES),
            ask: flag("ask"),
        }
    }
}

/// A whole number of at least 1 (JSON `10` and `10.0` both count), or `None`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is whole and >= 1 here; a huge value saturates at usize::MAX, harmless for a line threshold"
)]
fn whole_min_lines(value: &serde_json::Value) -> Option<usize> {
    let n = value.as_f64()?;
    if n < 1.0 || n.fract() > 0.0 {
        return None;
    }
    Some(n as usize)
}

/// A block of the prompt that came from one paste: byte offsets `start..end` into the prompt, its text, its line count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Byte offset of the block's first byte in the prompt.
    pub start: usize,
    /// Byte offset just past the block's last byte.
    pub end: usize,
    /// The pasted text, as it sits in the prompt.
    pub text: String,
    /// `line_count(text)`.
    pub lines: usize,
}

/// The number of lines of `text`: `text.split('\n').count()`, so an empty text has one line.
#[must_use]
pub fn line_count(text: &str) -> usize {
    // A terminal sends a carriage return for each line end of a paste; a CRLF is one end.
    text.replace("\r\n", "\n").split(['\n', '\r']).count()
}

/// The blocks of the prompt that are recorded pastes of at least `min_lines` lines, in prompt order.
///
/// A block is found where it sits in the prompt. A paste that appears twice is found twice (no occurrence is
/// claimed twice), and a paste the user edited after pasting is not found.
#[must_use]
pub fn find_blocks(prompt: &str, pastes: &[String], min_lines: usize) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    for text in pastes {
        if text.is_empty() || line_count(text) < min_lines {
            continue;
        }
        let Some(start) = first_unclaimed(prompt, text, &blocks) else {
            continue;
        };
        blocks.push(Block {
            start,
            end: start + text.len(),
            text: text.clone(),
            lines: line_count(text),
        });
    }
    blocks.sort_by_key(|b| b.start);
    blocks
}

/// The first occurrence of `needle` in `haystack` that overlaps no block in `claimed`.
fn first_unclaimed(haystack: &str, needle: &str, claimed: &[Block]) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = haystack.get(from..)?.find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        if !claimed.iter().any(|b| start < b.end && b.start < end) {
            return Some(start);
        }
        // Advance one char, so overlapping occurrences are tried too.
        let step = slice_or_empty(haystack, start..)
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        from = start + step;
    }
    None
}

/// The dialog title: `Pasted {lines} lines ({chars} chars). Attach as a file?`. `chars` counts Unicode scalar values
/// (`chars()`), not UTF-16 units as the Node `.length` does; the two agree for ASCII.
#[must_use]
pub fn attach_title(blocks: &[Block]) -> String {
    let lines: usize = blocks.iter().map(|b| b.lines).sum();
    let chars: usize = blocks.iter().map(|b| b.text.chars().count()).sum();
    format!("Pasted {lines} lines ({chars} chars). Attach as a file?")
}

/// The text that stands in for a saved block. Its first line is cut to 80 chars.
#[must_use]
pub fn reference_line(block: &Block, path: &Path) -> String {
    let first: String = block
        .text
        .split('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .take(FIRST_LINE_CHARS)
        .collect();
    format!(
        "[Pasted text saved to {}: {} lines, {} chars. Read or grep it as needed; first line: \"{first}\"]",
        path.display(),
        block.lines,
        block.text.chars().count(),
    )
}

/// The prompt with each saved block replaced by its reference line. The text around the blocks is kept as it was.
#[must_use]
pub fn replace_blocks(prompt: &str, saved: &[(Block, PathBuf)]) -> String {
    let mut order: Vec<&(Block, PathBuf)> = saved.iter().collect();
    order.sort_by_key(|(block, _)| block.start);
    let mut out = String::with_capacity(prompt.len());
    let mut at = 0;
    for (block, path) in order {
        out.push_str(slice_or_empty(prompt, at..block.start));
        out.push_str(&reference_line(block, path));
        at = block.end;
    }
    out.push_str(slice_or_empty(prompt, at..));
    out
}

/// The file name of block `n` (1-based) of a save with `stamp`: `paste-{stamp}-{n}.txt`.
#[must_use]
pub fn file_name(stamp: &str, n: usize) -> String {
    format!("paste-{stamp}-{n}.txt")
}

/// The current UTC time as a file-name stamp: `2026-11-29T10-02-33-123Z` (ISO 8601 with `:` and `.` replaced by `-`).
#[must_use]
pub fn stamp_now() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    stamp_from_millis(millis)
}

/// The stamp of `ms` milliseconds since the Unix epoch (UTC).
fn stamp_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}-{millis:03}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Writes each block to `dir/file_name(stamp, i)` (1-based, `create_new`, like Node's `wx`) and returns the paths in
/// block order. Files written before a failure stay.
fn save_blocks_with_stamp(dir: &Path, blocks: &[Block], stamp: &str) -> io::Result<Vec<PathBuf>> {
    fs::create_dir_all(dir)?;
    let mut paths = Vec::with_capacity(blocks.len());
    for (i, block) in blocks.iter().enumerate() {
        let path = dir.join(file_name(stamp, i + 1));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        file.write_all(block.text.as_bytes())?;
        paths.push(path);
    }
    Ok(paths)
}

/// Saves the blocks into `dir` (created if missing) under one stamp of the current time; see
/// [`save_blocks_with_stamp`] for the naming and the failure behaviour.
///
/// # Errors
/// Returns the I/O error of the directory creation or of a file write (for example `dir` is a regular file, or a
/// file name already exists).
pub fn save_blocks(dir: &Path, blocks: &[Block]) -> io::Result<Vec<PathBuf>> {
    let stamp = stamp_now();
    // Two saves in the same millisecond (two pastes in a row) would pick the same names: the next one takes a suffix.
    let mut tries = 1;
    loop {
        let stamped = if tries == 1 {
            stamp.clone()
        } else {
            format!("{stamp}-{tries}")
        };
        match save_blocks_with_stamp(dir, blocks, &stamped) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 20 => tries += 1,
            other => return other,
        }
    }
}

/// Saves the blocks with [`save_blocks`] and returns the prompt with each block replaced by its reference line.
///
/// # Errors
/// Returns the error of [`save_blocks`].
pub fn attach(prompt: &str, blocks: &[Block], dir: &Path) -> io::Result<String> {
    let paths = save_blocks(dir, blocks)?;
    let saved: Vec<(Block, PathBuf)> = blocks.iter().cloned().zip(paths).collect();
    Ok(replace_blocks(prompt, &saved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_from_millis_is_iso_with_dashes() {
        // 2026-11-29T10:02:33.123Z
        assert_eq!(stamp_from_millis(1_795_946_553_123), "2026-11-29T10-02-33-123Z");
        assert_eq!(stamp_from_millis(0), "1970-01-01T00-00-00-000Z");
    }

    #[test]
    fn save_blocks_same_stamp_collides() {
        let dir = std::env::temp_dir().join(format!("spidair-paste-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let block = Block {
            start: 0,
            end: 1,
            text: "x".into(),
            lines: 1,
        };
        save_blocks_with_stamp(&dir, std::slice::from_ref(&block), "fixed").expect("first save");
        let err = save_blocks_with_stamp(&dir, &[block], "fixed").expect_err("same stamp must collide");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        let _ = fs::remove_dir_all(&dir);
    }
}
