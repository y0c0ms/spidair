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

/// Body lines of the mermaid fence that `text` ends inside (lines after its opening fence, a partial last line
/// included), `None` when `text` does not end inside a mermaid fence. The side panel shows this count while the answer
/// streams the fence.
#[must_use]
pub fn drawing_lines(text: &str) -> Option<usize> {
    let mut open: Option<(char, usize, bool)> = None;
    let mut lines = 0;
    for line in text.lines() {
        match open {
            None => {
                if let Some((marker, len, info)) = opening(line) {
                    open = Some((marker, len, info == "mermaid"));
                    lines = 0;
                }
            }
            Some((marker, len, _)) if closes(line, marker, len) => open = None,
            Some(_) => lines += 1,
        }
    }
    open.filter(|(_, _, mermaid)| *mermaid).map(|_| lines)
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

/// A line that closes a fence opened with `marker` repeated `len` times: up to three leading spaces, the same marker
/// at least `len` times, and nothing else but spaces (no tabs).
fn closes(line: &str, marker: char, len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= len && slice_or_empty(trimmed, run..).chars().all(|c| c == ' ')
}

#[cfg(test)]
mod tests {
    use super::{drawing_lines, newest_mermaid};

    #[test]
    fn the_count_of_a_streamed_fence_ends_with_its_closing_line() {
        assert_eq!(drawing_lines("Here:\n```mermaid\nflowchart TD\nA --> B"), Some(2));
        assert_eq!(drawing_lines("Here:\n```mermaid\nflowchart TD\nA --> B\n```\n"), None);
        assert_eq!(
            drawing_lines("```mermaid\nflowchart TD\n```\nand\n```mermaid\npie"),
            Some(1),
            "the next fence counts from its own start"
        );
    }

    #[test]
    fn an_opening_fence_takes_up_to_three_spaces() {
        assert_eq!(newest_mermaid("   ```mermaid\npie\n```\n").as_deref(), Some("pie\n"));
        assert_eq!(
            newest_mermaid("    ```mermaid\npie\n```\n"),
            None,
            "four are a code block"
        );
    }

    #[test]
    fn tildes_and_longer_runs_open_a_fence() {
        assert_eq!(newest_mermaid("~~~mermaid\npie\n~~~\n").as_deref(), Some("pie\n"));
        assert_eq!(
            newest_mermaid("````mermaid\npie\n```\n````\n").as_deref(),
            Some("pie\n```\n"),
            "a shorter run inside does not close it"
        );
        assert_eq!(newest_mermaid("``mermaid\npie\n``\n"), None, "two are inline code");
    }

    #[test]
    fn only_a_tilde_fence_takes_a_backtick_in_its_info() {
        assert_eq!(newest_mermaid("```mermaid `x`\npie\n```\n"), None);
        assert_eq!(newest_mermaid("~~~mermaid `x`\npie\n~~~\n").as_deref(), Some("pie\n"));
    }
}
