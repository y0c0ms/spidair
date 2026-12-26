//! Control characters as text (issue #11, Node `extensions/control-chars/escape.ts`). `read` shows a C0 control
//! character (except tab and newline) and DEL as `\xNN`, so the text a model copies from the output is the text in
//! the file. `edit` reads that form back in `oldText`, but only when `oldText` does not match the file as written:
//! text the file really contains (a literal `\x1b` in source) still matches exactly.

use std::fmt::Write as _;

use crate::edit_diff::normalize_to_lf;

/// The characters `read` escapes, and so the only ones `edit` decodes: C0 except tab and newline, and DEL.
fn is_escapable(c: char) -> bool {
    matches!(c, '\x00'..='\x08' | '\x0b'..='\x1f' | '\x7f')
}

/// `text` with each escapable character shown as `\xNN` (lowercase hex).
pub(crate) fn escape_control_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_escapable(c) {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// The escapable character written as `\xNN` at byte `i` of `bytes`, if there is one.
fn escape_at(bytes: &[u8], i: usize) -> Option<char> {
    if bytes.get(i) != Some(&b'\\') || bytes.get(i + 1) != Some(&b'x') {
        return None;
    }
    let hex = bytes.get(i + 2..i + 4)?;
    if !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let code = u32::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
    char::from_u32(code).filter(|&c| is_escapable(c))
}

/// `text` with each `\xNN` for an escapable code read back as that character. Other sequences (tab, newline,
/// printable hex) stay as written.
pub(crate) fn decode_control_escapes(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    // Start of the text not yet copied; sequences are ASCII, so every slice boundary is a char boundary.
    let mut kept = 0;
    let mut i = 0;
    while i < bytes.len() {
        match escape_at(bytes, i) {
            Some(c) => {
                out.push_str(&text[kept..i]);
                out.push(c);
                i += 4;
                kept = i;
            }
            None => i += 1,
        }
    }
    out.push_str(&text[kept..]);
    out
}

fn occurrences(content: &str, needle: &str) -> usize {
    content.matches(needle).count()
}

/// The `oldText` edit matches against `content` (the file's text, BOM-free). It is kept when it matches as it is.
/// Otherwise it is read with its `\xNN` sequences as control characters, and that text is used when it matches
/// exactly once. Text that matches more than once is refused, and so is text with no match left as it was, which
/// is left for edit to report. `label` names the field in the refusal, for example `oldText` or `edits[1].oldText`.
pub(crate) fn resolve_old_text(content: &str, old: &str, label: &str) -> Result<String, String> {
    if occurrences(content, &normalize_to_lf(old)) > 0 {
        return Ok(old.to_owned());
    }
    let decoded = decode_control_escapes(old);
    if decoded == old {
        return Ok(old.to_owned());
    }
    match occurrences(content, &normalize_to_lf(&decoded)) {
        1 => Ok(decoded),
        n if n > 1 => Err(format!(
            "{label} has no exact match in the file. Read with its \\xNN sequences as control characters, it occurs \
             {n} times, and it must be unique. Please provide more context to make it unique."
        )),
        _ => Ok(old.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ports control-chars/escape.test.ts: 'read's form: C0 controls except tab and newline, and DEL, become \xNN; other text is unchanged'
    #[test]
    fn read_form_escapes_c0_and_del_only() {
        assert_eq!(
            escape_control_chars("\x1b[31mred\x1b[0m\ttab\r\nnext\x7f\x00\x1f"),
            "\\x1b[31mred\\x1b[0m\ttab\\x0d\nnext\\x7f\\x00\\x1f"
        );
        assert_eq!(
            escape_control_chars("plain ünïcode, \\x1b literal, 日本\n"),
            "plain ünïcode, \\x1b literal, 日本\n"
        );
    }

    // ports control-chars/escape.test.ts: 'decoding reverses the escapes for control characters only'
    #[test]
    fn decoding_reverses_control_escapes_only() {
        assert_eq!(decode_control_escapes("\\x1b[31m\\x0d\\x7f"), "\x1b[31m\r\x7f");
        assert_eq!(
            decode_control_escapes("\\x09\\x0a\\x41"),
            "\\x09\\x0a\\x41",
            "tab, newline and printable hex stay as written"
        );
        assert_eq!(
            decode_control_escapes(&escape_control_chars("a\x1b\x07b\x0c")),
            "a\x1b\x07b\x0c"
        );
    }

    // ports control-chars/escape.test.ts: 'oldText that matches the file as written is used as it is'
    #[test]
    fn old_text_matching_as_written_is_kept() {
        let content = "print('\\x1b[31m')\n";
        assert_eq!(
            resolve_old_text(content, "'\\x1b[31m'", "oldText").unwrap(),
            "'\\x1b[31m'"
        );
    }

    // ports control-chars/escape.test.ts: 'oldText with \xNN that matches nothing as written is decoded when that matches exactly once'
    #[test]
    fn escaped_old_text_is_decoded_when_unique() {
        let content = "const red = '\x1b[31m';\nconst reset = '\x1b[0m';\n";
        assert_eq!(
            resolve_old_text(content, "'\\x1b[31m'", "oldText").unwrap(),
            "'\x1b[31m'"
        );
    }

    // ports control-chars/escape.test.ts: 'line endings are compared as edit compares them: a decoded \x0d\n matches an LF file'
    #[test]
    fn line_endings_compare_as_edit_compares_them() {
        assert_eq!(
            resolve_old_text("one\ntwo\n", "one\\x0d\ntwo", "oldText").unwrap(),
            "one\r\ntwo"
        );
    }

    // ports control-chars/escape.test.ts: 'an escaped oldText matching more than once is refused, naming the field'
    #[test]
    fn escaped_old_text_matching_twice_is_refused() {
        let content = "a\x1b[31m\nb\x1b[31m\n";
        let err = resolve_old_text(content, "\\x1b[31m", "edits[1].oldText").unwrap_err();
        assert!(
            err.starts_with("edits[1].oldText has no exact match in the file. ")
                && err.contains("occurs 2 times, and it must be unique"),
            "{err}"
        );
    }

    // ports control-chars/escape.test.ts: 'an oldText with no match, escaped or not, is left for Pi to report'
    #[test]
    fn unmatched_old_text_is_left_for_edit() {
        assert_eq!(resolve_old_text("abc\n", "\\x1b[31m", "oldText").unwrap(), "\\x1b[31m");
        assert_eq!(resolve_old_text("abc\n", "xyz", "oldText").unwrap(), "xyz");
    }

    #[test]
    fn hex_that_is_not_after_a_backslash_and_an_x_stays_as_written() {
        for text in ["0x1b", "\\u07", "\\d07", "x07"] {
            assert_eq!(decode_control_escapes(text), text);
        }
    }

    /// A file that documents an escape and also holds the character: the text as written is the one that is meant.
    #[test]
    fn old_text_as_written_wins_over_its_decoded_form() {
        let content = "echo '\\x1b[0m'\necho '\x1b[0m'\n";
        assert_eq!(
            resolve_old_text(content, "'\\x1b[0m'", "oldText").unwrap(),
            "'\\x1b[0m'"
        );
    }
}
