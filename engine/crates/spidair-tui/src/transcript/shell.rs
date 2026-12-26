//! A small shell highlighter for the bash call header (port of Node's `extensions/view-mode/shell.ts`). Not a parser: it
//! tokenizes one line into words, quoted strings, variables, operators and numbers, and marks the first word of each
//! command (after ; && || | and line start) as the command name. Tones are the theme's syntax tokens.

use crate::text::slice_or_empty;
use crate::theme::Token;

const OPERATORS: [&str; 11] = ["&&", "||", "2>&1", "2>", ">>", "<<", ";", "|", ">", "<", "&"];

fn operator_at(line: &str, i: usize) -> Option<&'static str> {
    OPERATORS
        .iter()
        .copied()
        .find(|o| slice_or_empty(line, i..).starts_with(o))
}

/// The tokens of one line, built left to right.
#[derive(Default)]
struct Shell {
    out: Vec<(String, Token)>,
    /// The next word is a command name (line start, or after ; && || |).
    command_next: bool,
}

impl Shell {
    /// Pushes `text` in `tone`, merged into the last token when the tone is the same (nothing for empty text).
    fn push(&mut self, text: &str, tone: Token) {
        if text.is_empty() {
            return;
        }
        match self.out.last_mut() {
            Some((last, t)) if *t == tone => last.push_str(text),
            _ => self.out.push((text.to_owned(), tone)),
        }
    }

    fn operator(&mut self, op: &str) {
        self.push(op, Token::SyntaxOperator);
        if !matches!(op, ">" | ">>" | "2>" | "<" | "2>&1") {
            self.command_next = true;
        }
    }

    /// A quoted string from `start` (its opening quote); returns the index after its closing quote.
    fn quoted(&mut self, line: &str, start: usize) -> usize {
        let quote = slice_or_empty(line, start..).chars().next().unwrap_or('"');
        let mut j = start + quote.len_utf8();
        while j < line.len() && !slice_or_empty(line, j..).starts_with(quote) {
            if quote == '"' && slice_or_empty(line, j..).starts_with('\\') {
                j += 1;
            }
            j += slice_or_empty(line, j..).chars().next().map_or(1, char::len_utf8);
        }
        let end = (j + 1).min(line.len());
        self.push(slice_or_empty(line, start..end), Token::SyntaxString);
        self.command_next = false;
        j + 1
    }

    /// One word: an assignment or a command name in command position, else a flag, variable, number or plain word.
    fn word(&mut self, word: &str) {
        if self.command_next {
            // An assignment before the command keeps the command position.
            if let Some(eq) = word.find('=').filter(|&eq| is_name(slice_or_empty(word, ..eq))) {
                self.push(slice_or_empty(word, ..eq), Token::SyntaxVariable);
                self.push("=", Token::SyntaxOperator);
                self.push(slice_or_empty(word, eq + 1..), Token::SyntaxString);
            } else {
                self.push(word, Token::SyntaxFunction);
                self.command_next = false;
            }
        } else if is_flag(word) {
            self.push(word, Token::SyntaxKeyword);
        } else if word.starts_with('$') {
            let head = variable_head(word);
            self.push(head, Token::SyntaxVariable);
            if let Some(rest) = word.get(head.len()..).filter(|r| !r.is_empty()) {
                self.push(rest, Token::ToolOutput);
            }
        } else if is_number(word) {
            self.push(word, Token::SyntaxNumber);
        } else {
            self.push(word, Token::ToolOutput);
        }
    }
}

/// The variable head of a `$word`: `${...}`, `$name` or a special parameter.
fn variable_head(word: &str) -> &str {
    let rest = slice_or_empty(word, 1..);
    if rest.starts_with('{') {
        return rest.find('}').map_or(word, |end| slice_or_empty(word, ..end + 2));
    }
    let name_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len > 0 && !rest.as_bytes()[0].is_ascii_digit() {
        return slice_or_empty(word, ..=name_len);
    }
    match rest.chars().next() {
        Some(c) if "0123456789@?#$!*-".contains(c) => slice_or_empty(word, ..=c.len_utf8()),
        _ => word,
    }
}

/// The end of the word from `i`: a space, a quote or an operator.
fn word_end(line: &str, i: usize) -> usize {
    let mut j = i;
    while let Some(c) = slice_or_empty(line, j..).chars().next() {
        if matches!(c, ' ' | '\t' | '\'' | '"') || operator_at(line, j).is_some() {
            break;
        }
        j += c.len_utf8();
    }
    j
}

/// `--flag` or `-f`.
fn is_flag(word: &str) -> bool {
    word.strip_prefix("--")
        .or_else(|| word.strip_prefix('-'))
        .is_some_and(|f| f.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// Tokens of one command line, as (text, tone) pairs; their texts join back to the line.
pub(super) fn highlight_shell(line: &str) -> Vec<(String, Token)> {
    let mut shell = Shell {
        command_next: true,
        ..Shell::default()
    };
    let mut i = 0;
    while i < line.len() {
        let ch = slice_or_empty(line, i..).chars().next().unwrap_or(' ');
        if ch == ' ' || ch == '\t' {
            shell.push(slice_or_empty(line, i..=i), Token::ToolOutput);
            i += 1;
        } else if let Some(op) = operator_at(line, i) {
            shell.operator(op);
            i += op.len();
        } else if ch == '\'' || ch == '"' {
            i = shell.quoted(line, i);
        } else {
            let j = word_end(line, i);
            shell.word(slice_or_empty(line, i..j));
            i = j;
        }
    }
    shell.out
}

/// `[A-Za-z_][A-Za-z0-9_]*`, a variable name.
fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `\d+(\.\d+)?`.
fn is_number(s: &str) -> bool {
    let mut parts = s.splitn(2, '.');
    let whole = parts.next().unwrap_or_default();
    let frac = parts.next();
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    digits(whole) && frac.is_none_or(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of rows.test.ts: "shell highlighting marks commands, flags, strings, variables, operators and numbers".
    #[test]
    fn shell_highlighting_marks_commands_flags_strings_variables_operators_and_numbers() {
        let line = r#"sleep 540; B=~/x; node $B/stats.mjs --json "a b" 2>/dev/null | cat"#;
        let toks = highlight_shell(line);
        let tone = |t: &str| toks.iter().find(|(text, _)| text.trim() == t).map(|(_, tone)| *tone);
        assert_eq!(tone("sleep"), Some(Token::SyntaxFunction));
        assert_eq!(tone("540"), Some(Token::SyntaxNumber));
        assert_eq!(tone("B"), Some(Token::SyntaxVariable));
        assert_eq!(tone("node"), Some(Token::SyntaxFunction));
        assert_eq!(tone("$B"), Some(Token::SyntaxVariable));
        assert_eq!(tone("--json"), Some(Token::SyntaxKeyword));
        assert_eq!(tone("\"a b\""), Some(Token::SyntaxString));
        assert_eq!(tone("cat"), Some(Token::SyntaxFunction));
        assert_eq!(tone(";"), Some(Token::SyntaxOperator));
        assert_eq!(tone("2>"), Some(Token::SyntaxOperator));
        assert_eq!(tone("|"), Some(Token::SyntaxOperator));
        assert_eq!(toks.iter().map(|(t, _)| t.as_str()).collect::<String>(), line);
    }
}
