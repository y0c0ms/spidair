//! Here-documents, taken out of the text before it is read.
//!
//! The parser reads `cat <<EOF` alone, but gives up at `cat <<EOF; ls`, at two of them on one line and at `<<EOF 2>&1 | tail`.
//! So the leftmost one that the parser sees becomes a plain redirection from a marked name, its lines go, and the text is
//! parsed again, until none is left. What is in front of a here-document is the same before and after, so bash and the parser
//! are in the same state where it starts. The walk checks that each marked name is where a redirection names its file, and that
//! the line end behind it is one between commands (see `walk`).

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use tree_sitter::{Node, ParseOptions, Parser, Tree};

use crate::lexical::{Read, ends_escaping, refuse};

/// Encloses the number of a here-document in the marked name. The last private-use character: a text that has it is refused.
pub(crate) const MARK: char = '\u{10FFFD}';
/// The word `==` between marks: only a word of its own may be this text.
pub(crate) const EQUALS: &str = "\u{10FFFD}==\u{10FFFD}";
/// Parses of one text at most: one for each here-document.
const MAX_ROUNDS: usize = 65;
/// How long the parser may take for one text. A usual command takes less than a millisecond.
const PARSE_TIME: Duration = Duration::from_secs(2);

/// A here-document that was taken out.
#[derive(Debug, Clone)]
pub(crate) struct Heredoc {
    /// The lines, as written.
    pub(crate) body: String,
    /// The delimiter is quoted.
    pub(crate) quoted: bool,
    /// `<<-`.
    pub(crate) dash: bool,
}

/// A text without here-documents, its tree, and what was taken out.
pub(crate) struct Prepared {
    pub(crate) text: String,
    pub(crate) tree: Tree,
    pub(crate) docs: Vec<Heredoc>,
}

/// Parses `source` without its here-documents.
pub(crate) fn prepare(source: &str) -> Read<Prepared> {
    if source.contains(MARK) {
        return refuse("a private-use character");
    }
    let mut text = source.to_owned();
    let mut docs = Vec::new();
    for _ in 0..MAX_ROUNDS {
        let tree = tree_of(&text)?;
        match next_step(tree.root_node(), &text) {
            Step::Done => return Ok(Prepared { text, tree, docs }),
            Step::TakeOut(at) => {
                let (new, doc) = take_out(&text, at, docs.len())?;
                text = new;
                docs.push(doc);
            }
            // `((a); b)` is a subshell in a subshell to bash, when it is no arithmetic.
            Step::Part(at) => text.insert(at, ' '),
            Step::Mark(at) => text.replace_range(at..at + 2, EQUALS),
        }
    }
    refuse("too many here-documents")
}

pub(crate) fn tree_of(text: &str) -> Read<Tree> {
    let mut parser = Parser::new();
    if parser.set_language(&tree_sitter_bash::LANGUAGE.into()).is_err() {
        return refuse("a build without its bash grammar");
    }
    let until = Instant::now() + PARSE_TIME;
    let mut in_time = |_: &tree_sitter::ParseState| match until.checked_duration_since(Instant::now()) {
        Some(_) => ControlFlow::Continue(()),
        None => ControlFlow::Break(()),
    };
    let options = ParseOptions::new().progress_callback(&mut in_time);
    // A character outside ASCII is a part of a word to bash, whatever it is. The scanner of the parser asks `isdigit` about it, which
    // on Linux looks far behind the end of a table: `{` in front of an icon (U+F05A9) ended the program. So the parser gets a control
    // character for each byte of it, a part of a word too, and the walk takes every text from `text` itself.
    let plain: Vec<u8> = text
        .bytes()
        .map(|byte| if byte.is_ascii() { byte } else { 1 })
        .collect();
    let mut input = |at: usize, _| plain.get(at..).unwrap_or_default();
    let tree = parser.parse_with_options(&mut input, None, Some(options));
    tree.map_or_else(|| refuse("a text that takes too long to read"), Ok)
}

/// What to change in a text before it is parsed again.
enum Step {
    Done,
    /// The here-document whose `<<` is here goes out.
    TakeOut(usize),
    /// Two parentheses that the parser took for the start of arithmetic are parted here, in front of the second.
    Part(usize),
    /// The word `==` here (`echo ==; ls`), which the parser takes for a comparison without its right side, gets its marks.
    Mark(usize),
}

/// Whether blanks or the ends of a command are around the token.
fn is_word(text: &str, token: std::ops::Range<usize>) -> bool {
    let before = text[..token.start].ends_with([' ', '\t']);
    let after = text[token.end..].chars().next();
    before && after.is_none_or(|c| " \t\n;&|)".contains(c))
}

/// Looks for the leftmost `<<` of a here-document (in arithmetic it is a shift, `<<<` is another operator, and the inside of
/// backticks is read later, as a text of its own), and for a `((` or a `==` that made the parser give up.
fn next_step(root: Node<'_>, text: &str) -> Step {
    let (mut marker, mut double, mut equals) = (None::<usize>, None::<usize>, None::<usize>);
    let mut open = vec![(root, "", false)];
    while let Some((node, parent, broken)) = open.pop() {
        let (start, end) = (node.start_byte(), node.end_byte());
        match node.kind() {
            "<<" | "<<-" if parent != "binary_expression" && !text[end..].starts_with('<') => {
                marker = Some(marker.map_or(start, |at| at.min(start)));
            }
            "((" | "$((" if broken => {
                let second = text[..end].rfind('(').unwrap_or(start);
                double = Some(double.map_or(second, |at| at.min(second)));
            }
            "==" if broken && is_word(text, start..end) => equals = Some(equals.map_or(start, |at| at.min(start))),
            "command_substitution" if text[start..end].trim_start().starts_with('`') => {}
            kind => {
                let mut cursor = node.walk();
                let broken = node.has_error();
                open.extend(node.children(&mut cursor).map(|child| (child, kind, broken)));
            }
        }
    }
    let broken = root.has_error();
    match (marker, equals.filter(|_| broken), double.filter(|_| broken)) {
        (Some(at), _, _) => Step::TakeOut(at),
        (None, Some(at), _) => Step::Mark(at),
        (None, None, Some(at)) => Step::Part(at),
        (None, None, None) => Step::Done,
    }
}

/// `text` without the here-document whose `<<` is at `at`, which becomes number `number`.
fn take_out(text: &str, at: usize, number: usize) -> Read<(String, Heredoc)> {
    let rest = &text[at + 2..];
    let dash = rest.starts_with('-');
    let word = &rest[usize::from(dash)..];
    let word = word.trim_start_matches([' ', '\t']);
    let (delimiter, quoted, after) = delimiter(word)?;
    let after_marker = text.len() - after.len();
    let Some(line_end) = after.find('\n') else {
        return refuse("a here-document without its lines");
    };
    let from = after_marker + line_end + 1;
    let Some((body, end)) = body(&text[from..], &delimiter, dash, quoted) else {
        return refuse("a here-document that never ends");
    };
    let new = format!(
        "{}<{MARK}{number}{MARK}{}{}",
        &text[..at],
        &text[after_marker..from],
        &text[from + end..]
    );
    let body = body.to_owned();
    Ok((new, Heredoc { body, quoted, dash }))
}

/// The delimiter at the start of `word` without its quotes, whether it has some, and what follows it.
fn delimiter(word: &str) -> Read<(String, bool, &str)> {
    let (mut out, mut quoted) = (String::new(), false);
    let mut rest = word;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        match c {
            ' ' | '\t' | '\n' | ';' | '|' | '&' | '(' | ')' | '<' | '>' => break,
            '$' | '`' => return refuse("a here-document whose delimiter is an expansion"),
            '\'' | '"' => {
                let Some(len) = after.find(c) else {
                    return refuse("a here-document whose delimiter has an open quote");
                };
                let inner = &after[..len];
                if inner.contains(['\\', '$', '`', '\n']) {
                    return refuse("a here-document with an unusual delimiter");
                }
                out.push_str(inner);
                quoted = true;
                rest = &after[len + 1..];
            }
            '\\' => {
                let Some(next) = after.chars().next().filter(|&next| next != '\n') else {
                    return refuse("a here-document with an unusual delimiter");
                };
                out.push(next);
                quoted = true;
                rest = &after[next.len_utf8()..];
            }
            c => {
                out.push(c);
                rest = after;
            }
        }
    }
    if out.is_empty() && !quoted {
        return refuse("a here-document without a delimiter");
    }
    Ok((out, quoted, rest))
}

/// The body at the start of `text`, and the length of it with the line of the delimiter.
fn body<'a>(text: &'a str, delimiter: &str, dash: bool, quoted: bool) -> Option<(&'a str, usize)> {
    let mut at = 0;
    // An unquoted body joins the lines at a `\` first: a line behind one is no delimiter.
    let mut joined = false;
    for line in text.split_inclusive('\n') {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        let shown = if dash { bare.trim_start_matches('\t') } else { bare };
        if !joined && shown == delimiter {
            return Some((&text[..at], at + line.len()));
        }
        joined = !quoted && ends_escaping(bare);
        at += line.len();
    }
    None
}
