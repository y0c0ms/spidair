//! The newest closed ```` ```mermaid ```` fence of a finished message's text, as the transcript's markdown sees it.
use crate::text::slice_or_empty;

/// Source of the last closed `mermaid` fence in `text`: the lines between its fences, each ending in a newline (the
/// text the markdown layout keys the diagram cache by). A fence still open at the end of `text` does not count.
#[must_use]
pub fn newest_mermaid(text: &str) -> Option<String> {
    let mut found = None;
    let mut open: Option<(char, usize, bool, String)> = None;
    for line in text.lines() {
        match open.take() {
            None => {
                if let Some((marker, len, info)) = opening(line) {
                    open = Some((marker, len, info == "mermaid", String::new()));
                }
            }
            Some((marker, len, mermaid, mut body)) if !closes(line, marker, len) => {
                body.push_str(line);
                body.push('\n');
                open = Some((marker, len, mermaid, body));
            }
            // The closing fence: the block ends here (`open` was taken above).
            Some((_, _, mermaid, body)) => {
                if mermaid {
                    found = Some(body);
                }
            }
        }
    }
    found
}

/// A fence line that opens a block: up to three spaces, then three or more backticks or tildes, then the info string
/// (its first word, as `lang_of` in the markdown layout reads it). Returns the marker, its run length and the language.
fn opening(line: &str) -> Option<(char, usize, String)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    if len < 3 {
        return None;
    }
    let info = slice_or_empty(trimmed, len..)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    // A backtick fence's info string cannot contain a backtick.
    (marker != '`' || !slice_or_empty(trimmed, len..).contains('`')).then_some((marker, len, info))
}

/// A line that closes a fence opened with `marker` repeated `len` times: the same marker, at least `len` times, and
/// nothing else but spaces.
fn closes(line: &str, marker: char, len: usize) -> bool {
    let text = line.trim();
    text.chars().count() >= len && text.chars().all(|c| c == marker)
}
