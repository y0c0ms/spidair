//! The nodes that hold commands: lists, groups, conditions, loops, functions and tests.

use std::ops::Range;

use tree_sitter::Node;

use crate::heredoc::MARK;
use crate::lexical::{Read, push_text, refuse, starts_word};
use crate::script::{Kind, Word};
use crate::walk::Walker;

impl Walker<'_> {
    /// Walks the children of a node that holds commands; `range`: the text it covers.
    pub(crate) fn children(&mut self, node: Node<'_>, range: Range<usize>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        self.each(&children, range)
    }

    pub(crate) fn each(&mut self, children: &[Node<'_>], range: Range<usize>) -> Read<()> {
        let mut at = range.start;
        for child in children {
            self.between(at..child.start_byte())?;
            self.statement(*child)?;
            at = child.end_byte();
        }
        self.between(at..range.end)
    }

    /// The text between two nodes: blanks, and line ends that part commands.
    pub(crate) fn between(&mut self, range: Range<usize>) -> Read<()> {
        let start = range.start;
        let text = &self.reader.text[range];
        // The parser loses a word `-` in front of a redirection.
        if text.trim_matches([' ', '\t']) == "-" && text.starts_with([' ', '\t']) && self.level().open.is_some() {
            let mut word = Word::default();
            push_text(&mut word.pieces, "-", false);
            return self.add_word(word, start + 1..start + 2);
        }
        let mut chars = text.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            match c {
                ' ' | '\t' => {}
                '\n' => self.line_end(start + at)?,
                '\\' if chars.peek().is_some_and(|&(_, next)| next == '\n') => drop(chars.next()),
                _ => return refuse("a character that is not understood"),
            }
        }
        Ok(())
    }

    pub(crate) fn statement(&mut self, node: Node<'_>) -> Read<()> {
        match node.kind() {
            "list"
            | "pipeline"
            | "redirected_statement"
            | "negated_command"
            | "do_group"
            | "elif_clause"
            | "else_clause" => self.children(node, node.byte_range()),
            "variable_assignment" => {
                self.begin(Kind::Command)?;
                self.argument(node)
            }
            "command" | "variable_assignments" | "declaration_command" | "unset_command" => {
                self.begin(Kind::Command)?;
                self.words(node)
            }
            "test_command" => self.test(node),
            "compound_statement" => self.group(node),
            "subshell" => {
                self.begin(Kind::Compound("("))?;
                self.inside(true, |walker| walker.children(node, node.byte_range()))
            }
            "if_statement" => {
                self.begin(Kind::Compound("if"))?;
                self.inside(false, |walker| walker.children(node, node.byte_range()))
            }
            "while_statement" => {
                let until = self.reader.of(node).starts_with("until");
                self.begin(Kind::Compound(if until { "until" } else { "while" }))?;
                self.inside(false, |walker| walker.children(node, node.byte_range()))
            }
            "for_statement" => self.for_in(node),
            "c_style_for_statement" => self.for_count(node),
            "case_statement" => self.case(node),
            "function_definition" => self.function(node),
            "comment" => self.comment(node),
            "file_redirect" => self.file_redirect(node),
            "herestring_redirect" => self.here_string(node),
            // Words after a redirection (`cat <in -n`) are the command's.
            _ if node.is_named() => self.argument(node),
            token => self.token(token),
        }
    }

    /// A token between commands.
    pub(crate) fn token(&mut self, token: &str) -> Read<()> {
        match token {
            ";" | "&" | "\n" => self.end(),
            "|" | "|&" => self.pipe(),
            "&&" | "||" => {
                self.end()?;
                let place = &mut self.level().place;
                place.after_success = token == "&&";
                place.after_failure = token == "||";
                Ok(())
            }
            "!" if self.level().open.is_none() => Ok(()),
            "(" | "{" | "if" | "while" | "until" => Ok(()),
            ")" | "}" | "then" | "elif" | "else" | "fi" | "do" | "done" => {
                self.end()?;
                let place = &mut self.level().place;
                (place.after_success, place.after_failure) = (false, false);
                Ok(())
            }
            _ => refuse("a word of the shell that is not understood"),
        }
    }

    pub(crate) fn comment(&mut self, node: Node<'_>) -> Read<()> {
        let starts = starts_word(&self.reader.text[..node.start_byte()]);
        let after = self.reader.after(node);
        let text = self.reader.of(node);
        let whole = !text.contains(['\n', MARK]) && (after.is_empty() || after.starts_with('\n'));
        if starts && whole && text.starts_with('#') {
            Ok(())
        } else {
            refuse("a `#` that is not understood")
        }
    }

    /// `{ ...; }`, or `(( ... ))`, which the parser gives the same name.
    pub(crate) fn group(&mut self, node: Node<'_>) -> Read<()> {
        if node.child(0).is_some_and(|first| first.kind() == "((") {
            self.begin(Kind::Arithmetic)?;
            let inner = self.arithmetic(node)?;
            self.open()?.stage.loose.extend(inner);
            return Ok(());
        }
        self.begin(Kind::Compound("{"))?;
        self.inside(false, |walker| walker.children(node, node.byte_range()))
    }

    /// `[ ... ]` as the command it is, `[[ ... ]]` as its substitutions.
    pub(crate) fn test(&mut self, node: Node<'_>) -> Read<()> {
        match node.child(0).map(|first| first.kind()) {
            Some("[[") => {
                self.begin(Kind::Test)?;
                self.loose(node)
            }
            Some("[") => {
                self.begin(Kind::Command)?;
                self.test_words(node, node.byte_range(), self.left)
            }
            // `(( ... ))` where a command is expected.
            Some("((") => {
                self.begin(Kind::Arithmetic)?;
                let inner = self.arithmetic(node)?;
                self.open()?.stage.loose.extend(inner);
                Ok(())
            }
            _ => refuse("a test that is not understood"),
        }
    }

    /// The words of `[ ... ]`, out of the expression that the parser sees in it.
    pub(crate) fn test_words(&mut self, node: Node<'_>, range: Range<usize>, left: usize) -> Read<()> {
        let Some(left) = left.checked_sub(1) else {
            return refuse("a test nested too deeply");
        };
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let mut at = range.start;
        for child in children {
            self.blanks(at..child.start_byte())?;
            match child.kind() {
                "binary_expression" | "unary_expression" | "ternary_expression" => {
                    self.test_words(child, child.byte_range(), left)?;
                }
                // `[ ( -f x ) ]` starts a subshell, whatever the parser makes of it.
                "parenthesized_expression" => return refuse("a parenthesis in `[ ]`"),
                _ if child.is_named() => self.argument(child)?,
                // What is an operator to the parser is a word to `[`, unless it is one to the shell.
                _ => self.token_word(child)?,
            }
            at = child.end_byte();
        }
        self.blanks(at..range.end)
    }

    /// A text inside one command: blanks only.
    pub(crate) fn blanks(&self, range: Range<usize>) -> Read<()> {
        let text = &self.reader.text[range];
        if text.replace("\\\n", "").chars().all(|c| c == ' ' || c == '\t') {
            Ok(())
        } else {
            refuse("a character that is not understood")
        }
    }

    pub(crate) fn for_in(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let is_body = |child: &Node<'_>| matches!(child.kind(), "do_group" | "compound_statement");
        let Some(at) = children.iter().position(is_body) else {
            return refuse("a loop without its commands");
        };
        let select = children.first().is_some_and(|first| first.kind() == "select");
        self.begin(Kind::Compound(if select { "select" } else { "for" }))?;
        let mut end = node.start_byte();
        for child in &children[..at] {
            self.gap(end..child.start_byte())?;
            match child.kind() {
                "for" | "select" | "in" | ";" => self.open()?.word_end = None,
                "comment" => self.comment(*child)?,
                _ if child.is_named() => self.argument(*child)?,
                _ => return refuse("a loop that is not understood"),
            }
            end = child.end_byte();
        }
        self.gap(end..children[at].start_byte())?;
        self.inside(false, |walker| {
            walker.each(&children[at..], children[at].start_byte()..node.end_byte())
        })
    }

    /// A text inside one command, in which a line may end.
    pub(crate) fn gap(&mut self, range: Range<usize>) -> Read<()> {
        let start = range.start;
        let text = &self.reader.text[range];
        for (at, _) in text.match_indices('\n') {
            if !text[..at].ends_with('\\') {
                self.lines.ends.insert(start + at);
            }
        }
        if text.replace("\\\n", "").chars().all(|c| matches!(c, ' ' | '\t' | '\n')) {
            Ok(())
        } else {
            refuse("a character that is not understood")
        }
    }

    pub(crate) fn for_count(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let is_body = |child: &Node<'_>| matches!(child.kind(), "do_group" | "compound_statement");
        let Some(at) = children.iter().position(is_body) else {
            return refuse("a loop without its commands");
        };
        self.begin(Kind::Compound("for"))?;
        self.arithmetic = true;
        let inner = self.opaque_among(&children[..at], node.start_byte()..children[at].start_byte())?;
        self.arithmetic = false;
        self.open()?.stage.loose.extend(inner);
        self.inside(false, |walker| {
            walker.each(&children[at..], children[at].start_byte()..node.end_byte())
        })
    }

    pub(crate) fn case(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let Some(at) = children.iter().position(|child| child.kind() == "in") else {
            return refuse("a `case` without `in`");
        };
        self.begin(Kind::Compound("case"))?;
        let mut end = node.start_byte();
        for child in &children[..=at] {
            self.gap(end..child.start_byte())?;
            match child.kind() {
                "case" | "in" => self.open()?.word_end = None,
                _ if child.is_named() => self.argument(*child)?,
                _ => return refuse("a `case` that is not understood"),
            }
            end = child.end_byte();
        }
        self.inside(false, |walker| {
            let mut end = end;
            for child in &children[at + 1..] {
                walker.between(end..child.start_byte())?;
                walker.case_part(*child)?;
                end = child.end_byte();
            }
            walker.between(end..node.end_byte())
        })
    }

    pub(crate) fn case_part(&mut self, node: Node<'_>) -> Read<()> {
        match node.kind() {
            "case_item" => self.case_item(node),
            "comment" => self.comment(node),
            "esac" | ";" | "\n" => Ok(()),
            _ => refuse("a `case` that is not understood"),
        }
    }

    pub(crate) fn case_item(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let Some(close) = children.iter().position(|child| child.kind() == ")") else {
            return refuse("a `case` that is not understood");
        };
        // The substitutions of the patterns belong to the `case` itself.
        let patterns = &children[..close];
        let inner = self.opaque_among(patterns, node.start_byte()..children[close].start_byte())?;
        let outer = self
            .levels
            .len()
            .checked_sub(2)
            .and_then(|at| self.levels[at].open.as_mut());
        match outer {
            Some(open) => open.stage.loose.extend(inner),
            None => return refuse("a `case` that is not understood"),
        }
        let mut end = children[close].end_byte();
        for child in &children[close + 1..] {
            self.between(end..child.start_byte())?;
            match child.kind() {
                ";;" | ";&" | ";;&" => self.token(";")?,
                _ => self.statement(*child)?,
            }
            end = child.end_byte();
        }
        self.between(end..node.end_byte())?;
        self.token(";")
    }

    pub(crate) fn function(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        self.begin(Kind::Compound("function"))?;
        let is_body = |child: &Node<'_>| {
            matches!(
                child.kind(),
                "compound_statement" | "subshell" | "test_command" | "if_statement"
            )
        };
        let Some(at) = children.iter().position(is_body) else {
            return refuse("a function that is not understood");
        };
        let mut end = node.start_byte();
        for child in &children[..at] {
            self.gap(end..child.start_byte())?;
            match child.kind() {
                "function" | "(" | ")" => self.open()?.word_end = None,
                "word" => self.argument(*child)?,
                _ => return refuse("a function that is not understood"),
            }
            end = child.end_byte();
        }
        self.gap(end..children[at].start_byte())?;
        self.inside(false, |walker| {
            walker.each(&children[at..], children[at].start_byte()..node.end_byte())
        })
    }
}
