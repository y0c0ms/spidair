//! The parts of a word: strings, variables, substitutions, and the texts that are not read further (arithmetic, `[[ ]]`,
//! `${...}`), in which only the substitutions count.

use std::ops::Range;

use tree_sitter::Node;

use crate::heredoc::MARK;
use crate::lexical::{self, Read, ends_escaping, push_pieces, push_text, refuse};
use crate::script::{Piece, Substitution, SubstitutionKind, Word};
use crate::walk::{Walker, read};

impl Walker<'_> {
    pub(crate) fn pieces(&mut self, node: Node<'_>, quoted: bool) -> Read<Vec<Piece>> {
        let mut out = Vec::new();
        self.add_pieces(node, quoted, &mut out)?;
        Ok(out)
    }

    pub(crate) fn add_pieces(&mut self, node: Node<'_>, quoted: bool, out: &mut Vec<Piece>) -> Read<()> {
        let text = self.reader.of(node);
        match node.kind() {
            "raw_string" | "ansi_c_string" => push_pieces(out, vec![self.raw_string(node)?]),
            "string" => {
                let (from, to) = (node.start_byte() + 1, node.end_byte().saturating_sub(1));
                if text.strip_prefix('"').and_then(|text| text.strip_suffix('"')).is_none() {
                    return refuse("a string that is not understood");
                }
                if from == to {
                    push_text(out, "", true);
                }
                self.quoted_parts(node, from..to, out)?;
            }
            "translated_string" => match node.child(1).filter(|string| string.kind() == "string") {
                Some(string) if text.starts_with("$\"") => self.add_pieces(string, quoted, out)?,
                _ => return refuse("a string that is not understood"),
            },
            "simple_expansion" => self.variable(node, quoted, out)?,
            "expansion" => out.push(self.expansion(node, quoted)?),
            "arithmetic_expansion" => {
                let inner = self.arithmetic(node)?;
                out.push(Piece::Arithmetic { inner });
            }
            "command_substitution" | "process_substitution" => {
                out.push(Piece::Substitution(self.substitution(node, quoted)?));
            }
            "concatenation" => self.parts(node, quoted, out)?,
            "variable_assignment" => self.assignment(node, out)?,
            "word"
            | "number"
            | "variable_name"
            | "test_operator"
            | "extglob_pattern"
            | "regex"
            | "brace_expression"
            | "file_descriptor"
            | "special_variable_name" => {
                push_pieces(out, self.unquoted(node)?);
            }
            _ => return refuse("a word that is not understood"),
        }
        Ok(())
    }

    /// `'...'` or `$'...'`.
    pub(crate) fn raw_string(&self, node: Node<'_>) -> Read<Piece> {
        let source = self.reader.of(node);
        let quoted = |text: String| Piece::Text { text, quoted: true };
        if source.contains(MARK) {
            return refuse("a here-document in the middle of a string");
        }
        if let Some(inner) = source.strip_prefix("$'") {
            let Some(inner) = inner.strip_suffix('\'').filter(|inner| ends_only_at_the_end(inner)) else {
                return refuse("a `$'...'` that is not understood");
            };
            let unknown = || Piece::Expansion {
                source: source.to_owned(),
                quoted: true,
                inner: Vec::new(),
            };
            return Ok(lexical::ansi_string(inner).map_or_else(unknown, quoted));
        }
        let inner = source.strip_prefix('\'').and_then(|text| text.strip_suffix('\''));
        match inner.filter(|inner| !inner.contains('\'')) {
            Some(inner) => Ok(quoted(inner.to_owned())),
            None => refuse("a string that is not understood"),
        }
    }

    /// A word of several parts: each starts where the one before ends.
    pub(crate) fn parts(&mut self, node: Node<'_>, quoted: bool, out: &mut Vec<Piece>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let mut at = node.start_byte();
        for child in children {
            if child.start_byte() != at {
                return refuse("a word with a gap");
            }
            at = child.end_byte();
            // The `$` of `a$"..."` is no text.
            let translates = child.kind() == "$" && self.reader.after(child).starts_with('"');
            if child.is_named() {
                self.add_pieces(child, quoted, out)?;
            } else if translates {
                push_pieces(out, self.before_dollar(child)?);
            } else {
                push_pieces(out, self.unquoted(child)?);
            }
        }
        if at == node.end_byte() {
            Ok(())
        } else {
            refuse("a word with a gap")
        }
    }

    /// The parts of a string in double quotes: the children that expand, and text between them.
    pub(crate) fn quoted_parts(&mut self, node: Node<'_>, range: Range<usize>, out: &mut Vec<Piece>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let mut at = range.start;
        for child in children {
            let expands = matches!(
                child.kind(),
                "simple_expansion" | "expansion" | "arithmetic_expansion" | "command_substitution"
            );
            if !expands {
                // Its text, checked below as text of the string.
                continue;
            }
            self.quoted_text(at..self.reader.start(child), out)?;
            self.add_pieces(child, true, out)?;
            at = child.end_byte();
        }
        self.quoted_text(at..range.end, out)
    }

    pub(crate) fn quoted_text(&self, range: Range<usize>, out: &mut Vec<Piece>) -> Read<()> {
        let after = &self.reader.text[range.end..];
        let text = &self.reader.text[range];
        if text.contains(MARK) {
            return refuse("a here-document in the middle of a string");
        }
        let text = lexical::double_quoted(text, after)?;
        if !text.is_empty() {
            push_text(out, &text, true);
        }
        Ok(())
    }

    /// `$NAME`. The parser takes the `p` of `$2p` for a part of the name.
    pub(crate) fn variable(&mut self, node: Node<'_>, quoted: bool, out: &mut Vec<Piece>) -> Read<()> {
        let from = self.reader.start(node);
        let rest = &self.reader.text[from..];
        let name = rest.strip_prefix('$').map_or(0, lexical::name_length);
        let end = from + 1 + name;
        if name == 0 || end > node.end_byte() {
            return refuse("a variable that is not understood");
        }
        out.push(Piece::Variable {
            name: rest[1..=name].to_owned(),
            source: rest[..=name].to_owned(),
            quoted,
        });
        if quoted {
            return self.quoted_text(end..node.end_byte(), out);
        }
        let (pieces, more) = lexical::unquoted(&self.reader.text[end..], node.end_byte() - end, self.reader.options)?;
        self.reaches(node, more);
        push_pieces(out, pieces);
        Ok(())
    }

    pub(crate) fn expansion(&mut self, node: Node<'_>, quoted: bool) -> Read<Piece> {
        let source = self.reader.of(node).to_owned();
        let inner = source.strip_prefix("${").and_then(|inner| inner.strip_suffix('}'));
        let Some(name) = inner else {
            return refuse("an expansion that is not understood");
        };
        if is_name(name) || (name.len() == 1 && name.contains(|c: char| c.is_ascii_digit() || "*@#?-$!".contains(c))) {
            return Ok(Piece::Variable {
                name: name.to_owned(),
                source,
                quoted,
            });
        }
        if quoted {
            self.quotes_are_sure(node)?;
        }
        let inner = self.opaque(node)?;
        Ok(Piece::Expansion { source, quoted, inner })
    }

    /// `NAME=value`, `NAME+=value`, `NAME[index]=value` or `NAME=(...)`.
    pub(crate) fn assignment(&mut self, node: Node<'_>, out: &mut Vec<Piece>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let (name, operator, value) = match &children[..] {
            [name, operator] => (name, operator, None),
            [name, operator, value] => (name, operator, Some(value)),
            _ => return refuse("an assignment that is not understood"),
        };
        let touches = name.end_byte() == operator.start_byte()
            && value.is_none_or(|value| operator.end_byte() == value.start_byte())
            && matches!(operator.kind(), "=" | "+=");
        if !touches {
            return refuse("an assignment that is not understood");
        }
        if name.kind() == "variable_name" {
            push_text(out, self.reader.of(*name), false);
        } else {
            let inner = self.opaque(*name)?;
            out.push(Piece::Expansion {
                source: self.reader.of(*name).to_owned(),
                quoted: false,
                inner,
            });
        }
        push_text(out, operator.kind(), false);
        match value {
            None => Ok(()),
            Some(value) if value.kind() == "array" => {
                let words = self.array(*value)?;
                out.push(Piece::Array(words));
                Ok(())
            }
            Some(value) => self.add_pieces(*value, false, out),
        }
    }

    pub(crate) fn array(&mut self, node: Node<'_>) -> Read<Vec<Word>> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let mut words: Vec<Word> = Vec::new();
        let mut at = node.start_byte();
        for child in children {
            self.gap(at..child.start_byte())?;
            let touches = child.start_byte() == at;
            at = child.end_byte();
            if matches!(child.kind(), "(" | ")") {
                continue;
            }
            if child.kind() == "comment" {
                self.comment(child)?;
                continue;
            }
            let pieces = self.pieces(child, false)?;
            // `[key]=value` comes in parts that touch.
            match words.last_mut().filter(|_| touches) {
                Some(last) => push_pieces(&mut last.pieces, pieces),
                None => words.push(Word { pieces }),
            }
        }
        Ok(words)
    }

    pub(crate) fn substitution(&mut self, node: Node<'_>, quoted: bool) -> Read<Substitution> {
        let Some(left) = self.left.checked_sub(1) else {
            return refuse("commands nested too deeply");
        };
        let text = self.reader.of(node);
        if let Some(inner) = text.strip_prefix('`') {
            let Some(inner) = inner.strip_suffix('`').filter(|inner| !inner.contains(MARK)) else {
                return refuse("backticks that are not understood");
            };
            let script = read(&lexical::backtick_script(inner, quoted)?, self.reader.options, left)?;
            return Ok(Substitution {
                kind: SubstitutionKind::Command,
                script,
            });
        }
        let (open, kind) = match text.get(..2) {
            Some("$(") => ("$(", SubstitutionKind::Command),
            Some("<(") => ("<(", SubstitutionKind::Input),
            Some(">(") => (">(", SubstitutionKind::Output),
            _ => return refuse("a substitution that is not understood"),
        };
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let [first, inner @ .., last] = &children[..] else {
            return refuse("a substitution that is not understood");
        };
        if (first.kind(), last.kind(), last.end_byte()) != (open, ")", node.end_byte()) {
            return refuse("a substitution that is not understood");
        }
        let mut walker = Walker::new(self.reader, left);
        walker.each(inner, first.end_byte()..last.start_byte())?;
        let script = walker.finish()?;
        Ok(Substitution { kind, script })
    }

    /// Adds the substitutions in `node` to the command.
    pub(crate) fn loose(&mut self, node: Node<'_>) -> Read<()> {
        let inner = self.opaque(node)?;
        self.open()?.stage.loose.extend(inner);
        Ok(())
    }

    /// The substitutions in a node whose text is not read further. Every token of it is checked to hold none that the parser
    /// did not see.
    pub(crate) fn opaque(&mut self, node: Node<'_>) -> Read<Vec<Substitution>> {
        if node.kind() == "expansion" {
            self.is_one_expansion(node)?;
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        self.opaque_among(&children, node.byte_range())
    }

    pub(crate) fn opaque_among(&mut self, children: &[Node<'_>], range: Range<usize>) -> Read<Vec<Substitution>> {
        let Some(left) = self.left.checked_sub(1) else {
            return refuse("an expression nested too deeply");
        };
        let before = std::mem::replace(&mut self.left, left);
        let mut out = Vec::new();
        let mut at = range.start;
        for child in children {
            self.opaque_text(at..child.start_byte(), true)?;
            match child.kind() {
                "command_substitution" | "process_substitution" => out.push(self.substitution(*child, false)?),
                "string" => {
                    let pieces = self.pieces(*child, false)?;
                    out.extend(Word { pieces }.substitutions().into_iter().cloned());
                }
                _ if child.child_count() > 0 => out.extend(self.opaque(*child)?),
                // A raw string is text like any other here: in `"${x:-'$(ls)'}"` it is none.
                _ => self.opaque_text(child.byte_range(), false)?,
            }
            at = child.end_byte();
        }
        self.opaque_text(at..range.end, true)?;
        self.left = before;
        Ok(out)
    }

    /// [`Self::opaque`] for arithmetic.
    pub(crate) fn arithmetic(&mut self, node: Node<'_>) -> Read<Vec<Substitution>> {
        self.quotes_are_sure(node)?;
        let before = std::mem::replace(&mut self.arithmetic, true);
        let inner = self.opaque(node);
        self.arithmetic = before;
        inner
    }

    /// Refuses a `${...}` that is none to bash, or ends earlier: the commands behind it would be hidden. In `$${x;a;}` the `$$` is a
    /// variable, and a `{` in `${x%{*}` pairs with no `}`, though the parser looks for one.
    fn is_one_expansion(&self, node: Node<'_>) -> Read<()> {
        let start = self.reader.start(node);
        let before = &self.reader.text[..start];
        let text = before.trim_end_matches('$');
        // The first one is text behind a `\`.
        let odd = before[text.len()..].len() % 2 == 1;
        if odd != ends_escaping(text) {
            return refuse("a `$$` in front of a `{`");
        }
        if ends_at_the_end(&without_substitutions(node, self.reader.of(node))) {
            Ok(())
        } else {
            refuse("a `{` in an expansion that is not understood")
        }
    }

    /// Refuses a `${...}` in double quotes, or an arithmetic, whose end depends on what a `'` in it means. Bash takes the one in
    /// `"${x:-'}"` for text and the one in `"${x#'}'}"` for a quote; the parser takes both for quotes, and a command behind the
    /// first one would be hidden. A pair of quotes with nothing between them that ends something is the same either way.
    fn quotes_are_sure(&self, node: Node<'_>) -> Read<()> {
        let text = without_substitutions(node, self.reader.of(node));
        let mut rest = text.as_str();
        while let Some(at) = rest.find(['\\', '\'']) {
            let after = &rest[at + 1..];
            if rest[at..].starts_with('\\') {
                let mut chars = after.chars();
                chars.next();
                rest = chars.as_str();
                continue;
            }
            match after.split_once('\'') {
                Some((inner, next)) if !inner.contains(['}', '"', '$', '`', ')']) && !inner.ends_with('\\') => {
                    rest = next;
                }
                _ => return refuse("a `'` in an expansion that is not understood"),
            }
        }
        Ok(())
    }

    /// A text without a substitution. `gap`: it is between two tokens.
    pub(crate) fn opaque_text(&mut self, range: Range<usize>, gap: bool) -> Read<()> {
        // The parser counts the blanks in front to `$((` in a string.
        let text = self.reader.text[range.clone()].trim_start_matches([' ', '\t', '\n']);
        let next = self.reader.text[range.end..].chars().next();
        let opens = |c: char| text.contains(&format!("{c}(")) || (text.ends_with(c) && next == Some('('));
        let process = !self.arithmetic && (opens('<') || opens('>'));
        // `$((` is a token of its own, and no substitution.
        if text.contains(['`', MARK]) || process || (opens('$') && text != "$((") {
            return refuse("an expression that is not understood");
        }
        if gap { self.gap(range) } else { Ok(()) }
    }
}

/// Takes the command substitutions out of `text`, the text of `node`: they have quotes of their own.
fn without_substitutions(node: Node<'_>, text: &str) -> String {
    // Without a call for each level: arithmetic can be nested deeper than the stack goes.
    let (mut inside, mut open) = (Vec::new(), vec![node]);
    while let Some(node) = open.pop() {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "command_substitution" {
                inside.push(child.byte_range());
            } else {
                open.push(child);
            }
        }
    }
    inside.sort_by_key(|range| range.start);
    let (mut out, mut at) = (String::new(), 0);
    for range in inside {
        let (from, to) = (range.start - node.start_byte(), range.end - node.start_byte());
        out.push_str(text.get(at..from).unwrap_or_default());
        at = to;
    }
    out.push_str(text.get(at..).unwrap_or_default());
    out
}

/// Whether the `}` that ends the `${...}` at the start of `text` is its last character: the first one that is not escaped, quoted
/// or the end of an expansion inside.
fn ends_at_the_end(text: &str) -> bool {
    let mut depth = 0_usize;
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match (c, quote) {
            ('\'', Some('\'')) | ('"', Some('"')) => quote = None,
            (_, Some('\'')) => {}
            ('\\', _) => drop(chars.next()),
            ('\'' | '"', None) => quote = Some(c),
            ('$', None) if chars.next_if(|&(_, next)| next == '{').is_some() => depth += 1,
            ('}', None) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at + 1 == text.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether the quote after `inner` is the first one that is not escaped.
fn ends_only_at_the_end(inner: &str) -> bool {
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => return false,
            '\\' if chars.next().is_none() => return false,
            _ => {}
        }
    }
    true
}

pub(crate) fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::{ends_at_the_end, ends_only_at_the_end};

    #[test]
    fn an_expansion_ends_at_its_first_brace_that_is_not_taken() {
        for whole in [
            "${x}",
            "${x%\\}}",
            "${x%'}'}",
            r"${x%'\'}",
            "${x%$y}",
            "${x:-$y$}",
            "${x:-\"}\"}",
            "${x:-${y}}",
            "${x:-${y:-${z}}a}",
            "${x%{*}",
            "${x:-\"${y}\"}",
            "${x:-\"\\\"}\"}",
            "${x#{}",
        ] {
            assert!(ends_at_the_end(whole), "{whole}");
        }
        for more in [
            "${x%{*}; a; }",
            "${x:-{a}}",
            "${x}}",
            "${x:-${y}",
            "${x%'}",
            "${x%{1..2} | a }",
        ] {
            assert!(!ends_at_the_end(more), "{more}");
        }
    }

    #[test]
    fn a_quote_that_is_not_escaped_ends_the_string() {
        assert!(ends_only_at_the_end(r"a\'b\\"));
        assert!(!ends_only_at_the_end("a'b"));
        assert!(!ends_only_at_the_end(r"a\\'b"));
        assert!(!ends_only_at_the_end(r"a\"));
    }
}
