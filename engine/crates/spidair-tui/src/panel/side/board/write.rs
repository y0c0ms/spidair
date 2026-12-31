//! The Board's writes: a move to another row and a reorder in a row change card files, each one atomically (a temporary
//! file in the same folder, then a rename), and a move appends its History line in the same write (spec-mode §7.4, O4,
//! F31, F32). A write names the digest of the text the Board read: a file that changed on disk since is not written, and
//! the Board says so and reads it again. The card's file is the only copy of its state; nothing else is written here.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use spidair_types::{replace_file, temp_beside};

use super::card::Row;

/// The gap between two `rank:` values written by a reorder: room to place a card between two by hand.
const RANK_STEP: u32 = 10;

/// A failed write: the file changed since the Board read it, or the file could not be written.
#[derive(Debug)]
pub(super) enum WriteError {
    /// The file's text is not the text the Board read.
    Changed,
    /// The file could not be read or written.
    Io(io::Error),
}

impl From<io::Error> for WriteError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// A content digest of a card's text (FNV-1a, 64 bits): equal texts give equal digests.
#[must_use]
pub(super) fn digest(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The line ending `text` uses, so a written line matches the file's.
fn line_end(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// `text` with its header's line `key` set to `value`, or removed when `value` is `None`. The header is the lines before
/// the first `## ` heading. A line that is not there yet goes after the `status:` line (first, when there is none).
fn set_header_line(text: &str, key: &str, value: Option<&str>) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let end = lines.iter().position(|l| l.starts_with("## ")).unwrap_or(lines.len());
    let is = |line: &str, key: &str| {
        line.trim_start_matches('\u{feff}')
            .strip_prefix(key)
            .is_some_and(|rest| rest.starts_with(':'))
    };
    let new_line = value.map(|v| format!("{key}: {v}{}", line_end(text)));
    let (header, body) = lines.split_at(end);
    let present = header.iter().any(|l| is(l, key));
    let mut out = String::new();
    let mut written = false;
    for line in header {
        if is(line, key) {
            out.push_str(new_line.as_deref().unwrap_or(""));
            written = true;
            continue;
        }
        out.push_str(line);
        if !present && !written && is(line, "status") {
            if !line.ends_with('\n') {
                out.push_str(line_end(text));
            }
            out.push_str(new_line.as_deref().unwrap_or(""));
            written = true;
        }
    }
    out.push_str(&body.concat());
    if !written && let Some(new_line) = new_line {
        out.insert_str(0, &new_line);
    }
    out
}

/// `text` with its `status:` line set to `row`'s value.
#[must_use]
pub(super) fn set_status(text: &str, row: Row) -> String {
    set_header_line(text, "status", Some(row.status()))
}

/// `text` with its `rank:` line set to `rank` (removed for `None`).
#[must_use]
pub(super) fn set_rank(text: &str, rank: Option<u32>) -> String {
    let value = rank.map(|r| r.to_string());
    set_header_line(text, "rank", value.as_deref())
}

/// `text` with `- line` after the last entry of its `## History` section (the section is added at the end when it is
/// missing).
#[must_use]
pub(super) fn append_history(text: &str, line: &str) -> String {
    let eol = line_end(text);
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    let lines: Vec<&str> = out.split_inclusive('\n').collect();
    let Some(start) = lines.iter().position(|l| l.trim_end() == "## History") else {
        return format!("{out}{eol}## History{eol}- {line}{eol}");
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("## "))
        .map_or(lines.len(), |p| start + 1 + p);
    // The blank lines before the next section stay after the new entry. The heading is not blank, so the search ends.
    let last = lines[..end]
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(end, |p| p + 1);
    format!("{}- {line}{eol}{}", lines[..last].concat(), lines[last..].concat())
}

/// Reads the card at `path`, and when its digest is `expected`, writes `edit(text)` back through a temporary file in the
/// same folder and a rename. The digest is the one the Board took when it read the card.
fn edit_card(path: &Path, expected: u64, edit: impl FnOnce(&str) -> String) -> Result<(), WriteError> {
    let text = fs::read_to_string(path)?;
    if digest(&text) != expected {
        return Err(WriteError::Changed);
    }
    // The name ends in `.tmp`, so a scan that runs meanwhile does not read it as a card.
    let tmp = temp_beside(path);
    spidair_types::create_like(&tmp, path)?.write_all(edit(&text).as_bytes())?;
    replace_file(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// The time now in UTC, as a History line writes it (`2026-12-20 14:05 UTC`).
fn stamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute()
    )
}

/// Moves the card at `path` from `from` to `to`, in one write: its `status:` line, a History line, and no `rank:` line (a
/// rank is a place in the row the card left).
pub(super) fn move_card(path: &Path, expected: u64, from: Row, to: Row) -> Result<(), WriteError> {
    let line = format!("{} operator (board): {} -> {}", stamp(), from.label(), to.label());
    edit_card(path, expected, |text| {
        append_history(&set_rank(&set_status(text, to), None), &line)
    })
}

/// The `rank:` values to write so that a row shows its cards in the order of `ranks` (each card's rank now, in the new
/// order), where the cards up to `moved_to` must be ranked: the index and the new rank of each card to write. A rank that
/// is already in order stays, and the unranked cards after `moved_to` stay unranked (they sort after the ranked ones, in
/// their order), so a reorder writes as few files as it can.
#[must_use]
pub(super) fn ranks_for(ranks: &[Option<u32>], moved_to: usize) -> Vec<(usize, u32)> {
    let mut writes = Vec::new();
    let mut previous = 0;
    for (i, rank) in ranks.iter().copied().enumerate() {
        match rank {
            None if i > moved_to => break,
            Some(rank) if rank > previous => previous = rank,
            _ => {
                previous = previous.saturating_add(RANK_STEP);
                writes.push((i, previous));
            }
        }
    }
    writes
}

/// Sets the card's `rank:` line, in one write.
pub(super) fn rank_card(path: &Path, expected: u64, rank: u32) -> Result<(), WriteError> {
    edit_card(path, expected, |text| set_rank(text, Some(rank)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_card_keeps_its_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.md");
        fs::write(&path, CARD).unwrap();
        set_mode(&path, 0o600);
        edit_card(&path, digest(CARD), |text| set_status(text, Row::Approved)).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("status: approved"));
        assert_eq!(mode(&path), 0o600);
    }

    const CARD: &str = "# Update shlex\n\nstatus: backlog\nsummary: failed at budget\nbranch: deps/shlex\n\n## Failure\n```\nx\n```\n\n## History\n- 2026-12-19 created\n\n## Answers\n";

    #[test]
    fn a_status_line_is_replaced_in_place_and_the_rest_is_kept() {
        assert_eq!(
            set_status(CARD, Row::Approved),
            CARD.replace("status: backlog", "status: approved"),
            "only the status line changes"
        );
    }

    #[test]
    fn a_history_line_goes_to_the_end_of_the_history_section() {
        assert_eq!(
            append_history(CARD, "moved"),
            CARD.replace("created\n", "created\n- moved\n")
        );
    }

    #[test]
    fn a_history_section_is_added_when_the_card_has_none() {
        assert_eq!(
            append_history("# T\nstatus: review\n", "moved"),
            "# T\nstatus: review\n\n## History\n- moved\n"
        );
    }

    #[test]
    fn a_crlf_card_keeps_crlf_lines() {
        let crlf = CARD.replace('\n', "\r\n");
        let text = append_history(&set_rank(&set_status(&crlf, Row::Review), Some(10)), "moved");
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count(), "{text:?}");
    }

    #[test]
    fn a_rank_line_is_added_after_the_status_and_removed_for_none() {
        let ranked = set_rank(CARD, Some(3));
        assert_eq!(ranked, CARD.replace("status: backlog\n", "status: backlog\nrank: 3\n"));
        let again = set_rank(&ranked, Some(7));
        assert_eq!(again, ranked.replace("rank: 3", "rank: 7"));
        assert_eq!(set_rank(&again, None), CARD);
    }

    #[test]
    fn a_history_line_follows_every_entry_whatever_the_section_looks_like() {
        // No blank line before the next section.
        assert_eq!(
            append_history("# T\n## History\n- a\n- b\n## Answers\n", "c"),
            "# T\n## History\n- a\n- b\n- c\n## Answers\n"
        );
        // No newline at the end of the file, and an empty section.
        assert_eq!(append_history("## History\n- a", "c"), "## History\n- a\n- c\n");
        assert_eq!(
            append_history("## History\n\n## Answers\n", "c"),
            "## History\n- c\n\n## Answers\n"
        );
    }

    #[test]
    fn the_digest_is_fnv_1a() {
        assert_eq!(digest("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(digest("foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn a_reorder_ranks_only_the_cards_it_has_to() {
        // Five unranked cards, the second moved down to third: the first three get ranks, the rest stay.
        assert_eq!(ranks_for(&[None; 5], 2), [(0, 10), (1, 20), (2, 30)]);
        // Ranks already in order stay; the two swapped ones are rewritten.
        assert_eq!(
            ranks_for(&[Some(10), Some(30), Some(20), Some(40)], 2),
            [(2, 40), (3, 50)]
        );
        // A later card ranked too low for the new ranks is rewritten as well.
        assert_eq!(ranks_for(&[None, None, Some(10)], 1), [(0, 10), (1, 20), (2, 30)]);
    }
}
