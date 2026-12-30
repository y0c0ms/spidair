//! Signs that are plain text to bash wherever they stand, and that the parser stumbles over: the `$` of `grep rs$)`, the word `==`,
//! the `]` in `${x%]}`.
//!
//! A text that is not read is read once more with a stand-in for each of them: a private character, which is plain text to the
//! parser too. What is read then has the signs again ([`restore`]). Every check of the reader holds for the second reading as for
//! the first, so a sign that is marked here must be text in any place, in quotes and out of them. When in doubt it is not marked.

use crate::lexical::ends_escaping;
use crate::script::{Piece, Script, Substitution, Target, Word};

/// The stand-in of an ASCII sign is this far above it.
const FIRST: u32 = 0x10_FE00;
/// Stands for the command of `$( )`, which has none.
const NOTHING: char = '\u{10FE00}';

fn stand_in(sign: char) -> char {
    char::from_u32(FIRST + u32::from(sign)).unwrap_or(sign)
}

fn sign_of(c: char) -> Option<char> {
    let code = u32::from(c).checked_sub(FIRST).filter(|&code| code < 128)?;
    char::from_u32(code)
}

/// `source` with a stand-in for each sign that is text; `None` when it has none, or has a stand-in itself.
pub(crate) fn mark(source: &str) -> Option<String> {
    if source.contains(|c| sign_of(c).is_some()) {
        return None;
    }
    let mut out = String::with_capacity(source.len());
    // Up to where the text is in `out`, and whether it is in a `[[ ]]` or an arithmetic, where `==` compares.
    let (mut done, mut compares) = (0, false);
    for (at, c) in source.char_indices() {
        let (before, rest) = source.split_at(at);
        compares = (compares || rest.starts_with("[[") || rest.starts_with("(("))
            && !before.ends_with("]]")
            && !before.ends_with("))");
        if at < done {
            continue;
        }
        let text = |len: usize| Some((rest[..len].chars().map(stand_in).collect(), len));
        let marked: Option<(String, usize)> = match c {
            '$' if before.ends_with('$') || ends_escaping(before) => None,
            '$' if is_dollar(rest) => text(1),
            '$' => expansion(rest),
            '=' if !compares && rest.starts_with("==") && is_word(before, &rest[2..]) => text(2),
            '[' if !compares && is_word(before, &rest[1..]) => text(1),
            '#' if ends_with_number(before) => text(1),
            _ => None,
        };
        let (text, len) = marked.unwrap_or_else(|| (c.to_string(), c.len_utf8()));
        out.push_str(&text);
        done = at + len;
    }
    (out != source).then_some(out)
}

/// A `$` with nothing behind it that it could expand. A `\` may join it to the next line.
fn is_dollar(rest: &str) -> bool {
    let expands = |c: char| c.is_ascii_alphanumeric() || "_{([*@#?$!-'\"\\".contains(c);
    !rest[1..].starts_with(expands)
}

/// Whether blanks or the ends of a command are around.
fn is_word(before: &str, after: &str) -> bool {
    let starts = before.is_empty() || before.ends_with([' ', '\t', '\n', ';', '|', '&', '(']);
    let ends = after.is_empty() || after.starts_with([' ', '\t', '\n', ';', '|', '&', ')', '<', '>']);
    starts && ends && !ends_escaping(before.trim_end_matches([' ', '\t', '\n']))
}

/// `5` in `5#b` and `-20` in `-20#`: the word goes on behind them, so the `#` starts no comment. Not in `${1#a}`, where it is an
/// operator.
fn ends_with_number(before: &str) -> bool {
    let word = before.trim_end_matches(|c: char| c.is_ascii_digit());
    word.len() < before.len() && word.chars().next_back().is_none_or(|c| " \t\n-=(+*/".contains(c))
}

/// `${NAME...}` at the start of `text` with stand-ins for the signs in what follows its operator, or `$( )`; and the length of it.
/// `None`: there is no such sign, or there is something in it that has a reading of its own (quotes, expansions). A `{` has none: bash
/// ends `${x%{*}` at the first `}`.
fn expansion(text: &str) -> Option<(String, usize)> {
    if let Some(inner) = text.strip_prefix("$(") {
        let blanks = inner.len() - inner.trim_start_matches([' ', '\t', '\n']).len();
        let end = 2 + blanks;
        return text[end..]
            .starts_with(')')
            .then(|| (format!("{}{NOTHING})", &text[..end]), end + 1));
    }
    let inner = text.strip_prefix("${")?;
    let name = inner
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|&len| len > 0)?;
    let from = 2 + name;
    if !text[from..].starts_with(['#', '%', '/', ':', '-', '=', '?', '+', '^', ',']) {
        return None;
    }
    let mut out = text[..from].to_owned();
    let (mut escaped, mut last) = (false, ' ');
    let mut found = false;
    for (at, c) in text[from..].char_indices() {
        if c == '}' && !escaped {
            return found.then(|| (format!("{out}}}"), from + at + 1));
        }
        let own_reading = "'\"`$\n}".contains(c) || (c == '(' && matches!(last, '<' | '>'));
        if own_reading {
            return None;
        }
        let sign = "[](){;|&<>".contains(c);
        found |= sign;
        out.push(if sign { stand_in(c) } else { c });
        escaped = c == '\\' && !escaped;
        last = c;
    }
    None
}

/// Puts the signs back.
pub(crate) fn restore(script: &mut Script) {
    let is_nothing = |word: &Word| matches!(&word.pieces[..], [Piece::Text { text, .. }] if text.chars().eq([NOTHING]));
    for pipeline in &mut script.pipelines {
        pipeline
            .stages
            .retain(|stage| !matches!(&stage.words[..], [only] if is_nothing(only)));
        for stage in &mut pipeline.stages {
            stage.words.iter_mut().for_each(word);
            stage.loose.iter_mut().for_each(substitution);
            stage
                .redirects
                .iter_mut()
                .for_each(|redirect| target(&mut redirect.target));
        }
    }
    script.pipelines.retain(|pipeline| !pipeline.stages.is_empty());
}

fn target(target: &mut Target) {
    match target {
        Target::Word(name) | Target::Text(name) => word(name),
        Target::Heredoc { body, inner, .. } => {
            text(body);
            inner.iter_mut().for_each(substitution);
        }
        Target::Closed => {}
    }
}

fn substitution(substitution: &mut Substitution) {
    restore(&mut substitution.script);
}

fn word(word: &mut Word) {
    for piece in &mut word.pieces {
        match piece {
            Piece::Text { text: own, .. } => text(own),
            Piece::Variable { .. } => {}
            Piece::Expansion { source, inner, .. } => {
                text(source);
                inner.iter_mut().for_each(substitution);
            }
            Piece::Arithmetic { inner } => inner.iter_mut().for_each(substitution),
            Piece::Substitution(one) => substitution(one),
            Piece::Array(words) => words.iter_mut().for_each(self::word),
        }
    }
}

fn text(text: &mut String) {
    if text.contains(|c| sign_of(c).is_some()) {
        let restored = text.chars().filter(|&c| c != NOTHING).map(|c| sign_of(c).unwrap_or(c));
        *text = restored.collect();
    }
}

#[cfg(test)]
mod tests {
    use super::{mark, sign_of};

    /// The signs that are marked, in brackets.
    fn marked(source: &str) -> String {
        let shown = |c: char| {
            sign_of(c).map_or_else(
                || c.to_string(),
                |sign| format!("«{}»", sign.to_string().replace('\0', "")),
            )
        };
        mark(source).map_or_else(String::new, |text| text.chars().map(shown).collect())
    }

    #[test]
    fn a_sign_that_is_text_everywhere_is_marked() {
        for (source, want) in [
            ("grep rs$)", "grep rs«$»)"),
            ("a$ $", "a«$» «$»"),
            ("echo == a ==; [[", "echo «=»«=» a «=»«=»; [["),
            ("==>f", "«=»«=»>f"),
            ("[ a \\< b ]", "«[» a \\< b ]"),
            ("if [ a", "if «[» a"),
            ("-20# 5#b", "-20«#» 5«#»b"),
            ("${x%]}", "${x%«]»}"),
            ("${x:-a;b|c}${y", "${x:-a«;»b«|»c}${y"),
            ("${p/\\(/\\\\(}", "${p/\\«(»/\\\\«(»}"),
            ("${x%%{*}; }", "${x%%«{»*}; }"),
            ("a$ \u{10FE80}", "a«$» \u{10FE80}"),
            ("${x:-{a;b}}", "${x:-«{»a«;»b}}"),
            ("a $() $( )", "a $(«») $( «»)"),
        ] {
            assert_eq!(marked(source), want, "{source}");
        }
    }

    #[test]
    fn a_sign_that_may_be_more_is_left_alone() {
        for source in [
            "$a ${a} $(a) $[1] $'a' $\"a\" $* $@ $# $? $$ $! $- $1",
            "kill $$; ls",
            "$\\\n(a)",
            "[[ a == b ]]",
            "(( a == b ))",
            "$((a == b))",
            "a==b =",
            "a[ 1 ] [a ] [[ a ]]",
            "${1#a} ${12#a} $1#a a5#b 5 #b #5",
            "${x%'}'} ${x%\"]\"} ${x%$y]} ${x:-`a;b`}",
            "${x:-<(a)} ${x:->(a)}",
            "\\${x%;rm;} $${x%;rm;}",
            "${x%;a\n}",
            "${x[1]} ${x}; ${#x}; ${!x}",
            "\\ == a",
            "${#x;a} ${;a}",
            "${x%;\\}",
            "a\u{10FE24} b$ ",
        ] {
            assert_eq!(marked(source), "", "{source}");
        }
    }
}
