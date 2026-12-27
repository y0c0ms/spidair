//! What bash makes of the text of one token. Each function refuses a text that bash would not read as one such token: the
//! parser cut it wrongly then.

use crate::Options;
use crate::script::{Piece, Unreadable};

pub(crate) type Read<T> = Result<T, Unreadable>;

pub(crate) fn refuse<T>(what: &'static str) -> Read<T> {
    Err(Unreadable { what })
}

/// Whether the `$` before `next` starts an expansion. In double quotes `$'` and `$"` do not.
fn expands(next: Option<char>, quoted: bool) -> bool {
    next.is_some_and(|c| c.is_ascii_alphanumeric() || "_{([*@#?$!-".contains(c) || (!quoted && matches!(c, '\'' | '"')))
}

/// Appends text to `pieces`, to the last piece when that is text of the same quoting.
pub(crate) fn push_text(pieces: &mut Vec<Piece>, new: &str, quoted: bool) {
    if let Some(Piece::Text { text, quoted: last }) = pieces.last_mut()
        && *last == quoted
    {
        text.push_str(new);
        return;
    }
    pieces.push(Piece::Text {
        text: new.to_owned(),
        quoted,
    });
}

/// The length of the variable's name at the start of `text`: letters, digits and `_`, or one special character.
pub(crate) fn name_length(text: &str) -> usize {
    match text.chars().next() {
        Some(c) if c.is_ascii_digit() || "*@#?-$!".contains(c) => 1,
        _ => {
            let end = text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            end.unwrap_or(text.len())
        }
    }
}

/// Appends the pieces of one part of a word.
pub(crate) fn push_pieces(pieces: &mut Vec<Piece>, new: Vec<Piece>) {
    for piece in new {
        match piece {
            Piece::Text { text, quoted } => push_text(pieces, &text, quoted),
            other => pieces.push(other),
        }
    }
}

/// Whether the last character of `text` is a `\` that escapes what comes next: not one that is escaped itself.
pub(crate) fn ends_escaping(text: &str) -> bool {
    text.bytes().rev().take_while(|&byte| byte == b'\\').count() % 2 == 1
}

/// Whether a new word can start behind `before`: a blank, an operator, or nothing is in front, and it is not escaped. A line end
/// behind a `\` counts for nothing: `a\`, line end, `#b` is the word `a#b`.
pub(crate) fn starts_word(before: &str) -> bool {
    let mut before = before;
    while let Some(line) = before.strip_suffix('\n').filter(|line| ends_escaping(line)) {
        before = line.strip_suffix('\\').unwrap_or(line);
    }
    let mut chars = before.chars();
    match chars.next_back() {
        None => true,
        Some(last) => " \t\n;|&()`".contains(last) && !ends_escaping(chars.as_str()),
    }
}

/// The pieces of the unquoted token at the start of `source`, `len` bytes long, and how many bytes after it belong to a
/// variable that starts in it: the parser cuts `$P` in two in `$C:$P`.
pub(crate) fn unquoted(source: &str, len: usize, options: Options) -> Read<(Vec<Piece>, usize)> {
    let text = &source[..len];
    let mut pieces = Vec::new();
    let mut chars = text.char_indices().peekable();
    // Where the variable ends that was read last.
    let mut skip = 0;
    while let Some((at, c)) = chars.next() {
        if c == '$' && at >= skip {
            let end = at + 1 + name_length(&source[at + 1..]);
            let is_variable = end > at + 1;
            if is_variable {
                let variable = &source[at..end];
                pieces.push(Piece::Variable {
                    name: variable[1..].to_owned(),
                    source: variable.to_owned(),
                    quoted: false,
                });
            }
            if end > len {
                return Ok((pieces, end - len));
            }
            if is_variable {
                skip = end;
            }
        }
        if at < skip {
            continue;
        }
        let next = chars.peek().map(|&(_, next)| next);
        match c {
            '\\' => match chars.next().map(|(_, next)| next) {
                None => return refuse("a backslash that ends a word"),
                Some('\n') => {}
                Some(next) if options.windows && !escaped_on_windows(next) => {
                    push_text(&mut pieces, "\\", true);
                    push_text(&mut pieces, next.encode_utf8(&mut [0; 4]), false);
                }
                Some(next) => push_text(&mut pieces, next.encode_utf8(&mut [0; 4]), true),
            },
            '$' if expands(next.or_else(|| source[len..].chars().next()), false) => {
                return refuse("a `$` in a word that is not understood");
            }
            '\'' | '"' | '`' => return refuse("a quote in a word that is not understood"),
            ';' | '&' | '|' | '(' | ')' | '<' | '>' => return refuse("an operator in a word that is not understood"),
            c if c.is_ascii_whitespace() || c.is_ascii_control() => return refuse("a control character in a word"),
            c => push_text(&mut pieces, c.encode_utf8(&mut [0; 4]), false),
        }
    }
    Ok((pieces, 0))
}

/// The character after a `\` outside quotes that the `\` still escapes on Windows (see [`Options::windows`]).
fn escaped_on_windows(next: char) -> bool {
    next.is_whitespace() || ";|&<>()'\"$`".contains(next)
}

/// The text between two expansions in double quotes.
pub(crate) fn double_quoted(text: &str, after: &str) -> Read<String> {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied().or_else(|| after.chars().next());
        match c {
            '\\' => match next {
                Some('\n') => drop(chars.next()),
                Some(next) if matches!(next, '$' | '`' | '\\' | '"') => {
                    if chars.next().is_none() {
                        return refuse("a backslash that is not understood");
                    }
                    out.push(next);
                }
                _ => out.push('\\'),
            },
            '`' => return refuse("a backtick in quotes that is not understood"),
            '"' => return refuse("a quote in quotes that is not understood"),
            '$' if expands(next, true) => return refuse("a `$` in quotes that is not understood"),
            c => out.push(c),
        }
    }
    Ok(out)
}

/// The text of an ANSI-C string (`$'...'`), given what is between its quotes. `None`: an escape whose result this does not
/// know.
#[must_use]
pub fn ansi_string(inner: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let escape = chars.next()?;
        // The digits of a numeric escape: how many at most, and their base. An octal one starts with its first digit.
        let (most, base) = match escape {
            'x' => (2, 16),
            'u' => (4, 16),
            'U' => (8, 16),
            '0'..='7' => (3, 8),
            _ => (0, 0),
        };
        if most > 0 {
            let mut digits = if base == 8 { String::from(escape) } else { String::new() };
            while digits.len() < most
                && let Some(digit) = chars.next_if(|c| c.is_digit(base))
            {
                digits.push(digit);
            }
            // `\0` ends the text for the command, and a byte above 127 is no character of its own.
            let code = u32::from_str_radix(&digits, base).ok().filter(|&code| code > 0)?;
            out.push(char::from_u32(code).filter(|_| code < 128 || matches!(escape, 'u' | 'U'))?);
            continue;
        }
        match escape {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'a' => out.push('\u{7}'),
            'b' => out.push('\u{8}'),
            'e' | 'E' => out.push('\u{1b}'),
            'f' => out.push('\u{c}'),
            'v' => out.push('\u{b}'),
            '\\' | '\'' | '"' | '?' => out.push(escape),
            // `\cX` is a control character.
            'c' => return None,
            // Not an escape: bash keeps both characters.
            other => out.extend(['\\', other]),
        }
    }
    Some(out)
}

/// The inside of backticks as the shell reads it once more. `quoted`: they are in double quotes.
pub(crate) fn backtick_script(inner: &str, quoted: bool) -> Read<String> {
    let mut out = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '`' => return refuse("a backtick that is not understood"),
            '\\' => match chars.peek() {
                Some(&next) if matches!(next, '`' | '\\' | '$') || (next == '"' && quoted) => {
                    out.push(next);
                    chars.next();
                }
                _ => out.push('\\'),
            },
            c => out.push(c),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::double_quoted;

    /// The parser gives expansions nodes of their own. One that it left in a text is not taken for text.
    #[test]
    fn an_expansion_in_the_text_of_a_string_is_refused() {
        for text in ["a$b", "a$(b)", "$1", "`a`", "a\"b"] {
            assert!(double_quoted(text, "").is_err(), "{text}");
        }
        assert!(
            double_quoted("a$", "(b)").is_err(),
            "the `$` belongs to what comes next"
        );
        assert_eq!(double_quoted("a$ '$' $", "").unwrap(), "a$ '$' $");
    }
}
