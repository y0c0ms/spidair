//! The words and redirections of one command.

use std::ops::Range;

use tree_sitter::Node;

use crate::heredoc::MARK;
use crate::lexical::{self, Read, push_pieces, push_text, refuse};
use crate::pieces::is_name;
use crate::script::{Kind, Piece, Redirect, Stage, Target, Word};
use crate::walk::{Walker, body_substitutions};

impl Walker<'_> {
    /// The words and redirections of a command, from the children of `node`.
    pub(crate) fn words(&mut self, node: Node<'_>) -> Read<()> {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let mut at = node.start_byte();
        for child in children {
            self.word_gap(at..child.start_byte())?;
            match child.kind() {
                "command_name" => self.name(child)?,
                "file_redirect" => self.file_redirect(child)?,
                "herestring_redirect" => self.here_string(child)?,
                "declare" | "typeset" | "export" | "readonly" | "local" | "unset" | "unsetenv" => {
                    let mut word = Word::default();
                    push_text(&mut word.pieces, self.reader.of(child), false);
                    self.add_word(word, child.byte_range())?;
                }
                // `$"..."` is the string.
                "$" if self.reader.after(child).starts_with('"') => self.translated(child)?,
                "subshell" => self.timed(child)?,
                _ if child.is_named() => self.argument(child)?,
                // `==` in `echo == $f`.
                _ => self.token_word(child)?,
            }
            at = child.end_byte();
        }
        self.word_gap(at..node.end_byte())
    }

    /// The `$` of `$"..."`, with what the parser put in front of it (`-x$"..."`). The string joins the word.
    fn translated(&mut self, node: Node<'_>) -> Read<()> {
        let before = node.start_byte()..node.end_byte() - 1;
        let pieces = self.before_dollar(node)?;
        if !before.is_empty() {
            self.add_word(Word { pieces }, before.clone())?;
        }
        let open = self.open()?;
        let joins = open.word_end == Some(before.end);
        open.word_end = joins.then_some(node.end_byte());
        Ok(())
    }

    /// The text in front of the `$` in a token of the parser.
    pub(crate) fn before_dollar(&self, node: Node<'_>) -> Read<Vec<Piece>> {
        let source = &self.reader.text[node.start_byte()..];
        lexical::unquoted(source, node.end_byte() - node.start_byte() - 1, self.reader.options)
            .map(|(pieces, _)| pieces)
    }

    /// The name of a command: one word.
    pub(crate) fn name(&mut self, node: Node<'_>) -> Read<()> {
        match node.child(0) {
            Some(word) if word.byte_range() == node.byte_range() => self.argument(word),
            _ => refuse("a command name that is not understood"),
        }
    }

    /// A token that is a word where it stands.
    pub(crate) fn token_word(&mut self, node: Node<'_>) -> Read<()> {
        let word = Word {
            pieces: self.unquoted(node)?,
        };
        self.add_word(word, node.byte_range())
    }

    /// `time ( ... )`, which the parser takes for a command `time` with an argument.
    pub(crate) fn timed(&mut self, node: Node<'_>) -> Read<()> {
        let open = self.open()?;
        let is_time = |word: &Word| word.literal().is_some_and(|text| text == "time" || text == "-p");
        if !open.stage.words.iter().all(is_time) || open.stage.words.is_empty() || !open.stage.redirects.is_empty() {
            return refuse("a `(` after a command");
        }
        open.stage = Stage {
            kind: Kind::Compound("("),
            ..Stage::default()
        };
        open.word_end = None;
        self.inside(true, |walker| walker.children(node, node.byte_range()))
    }

    /// The text between two words of a command. When a line ends there, a new command starts: the parser now and then takes the
    /// words of the next line for more words of this one.
    pub(crate) fn word_gap(&mut self, range: Range<usize>) -> Read<()> {
        self.between(range)?;
        if self.level().open.is_none() {
            self.begin(Kind::Command)?;
        }
        Ok(())
    }

    pub(crate) fn argument(&mut self, node: Node<'_>) -> Read<()> {
        let word = Word {
            pieces: self.pieces(node, false)?,
        };
        self.add_word(word, node.byte_range())
    }

    /// Adds a word to the command, or to its last word when nothing is between them (`"a"$b`, or a `\` at the line's end).
    pub(crate) fn add_word(&mut self, word: Word, range: Range<usize>) -> Read<()> {
        let text = self.reader.text;
        let open = self.open()?;
        if matches!(open.stage.kind, Kind::Test | Kind::Arithmetic) {
            return refuse("a word after a test");
        }
        let joins = |end: usize| {
            text.get(end..range.start)
                .is_some_and(|gap| gap.replace("\\\n", "").is_empty())
        };
        // The parser cuts the name in two in `>$a-$b`.
        if open.name_end.is_some_and(joins) {
            open.name_end = Some(range.end);
            return match open.stage.redirects.last_mut().map(|redirect| &mut redirect.target) {
                Some(Target::Word(name) | Target::Text(name)) => {
                    push_pieces(&mut name.pieces, word.pieces);
                    Ok(())
                }
                _ => refuse("a word that touches a here-document"),
            };
        }
        let joined = open.word_end.is_some_and(joins);
        open.word_end = Some(range.end);
        open.name_end = None;
        match open.stage.words.last_mut().filter(|_| joined) {
            Some(last) => push_pieces(&mut last.pieces, word.pieces),
            None => open.stage.words.push(word),
        }
        Ok(())
    }

    pub(crate) fn file_redirect(&mut self, node: Node<'_>) -> Read<()> {
        if self.level().open.is_none() {
            self.begin(Kind::Command)?;
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let (mut descriptor, mut rest) = (None, &children[..]);
        if let [first, after @ ..] = rest
            && first.kind() == "file_descriptor"
        {
            let text = self.reader.of(*first);
            let name = text.strip_prefix('{').and_then(|text| text.strip_suffix('}'));
            if text.chars().all(|c| c.is_ascii_digit()) || name.is_some_and(is_name) {
                descriptor = Some(text.to_owned());
            } else {
                // `-x2` in `-x2>f` is a word.
                self.argument(*first)?;
            }
            rest = after;
        }
        let Some((operator, names)) = rest.split_first() else {
            return refuse("a redirection that is not understood");
        };
        if rest.len() < children.len() && operator.start_byte() != children[0].end_byte() {
            return refuse("a redirection that is not understood");
        }
        let start = if descriptor.is_some() {
            node.start_byte()
        } else {
            operator.start_byte()
        };
        self.end_word(start, &mut descriptor)?;
        let kind = self.reader.of(*operator).to_owned();
        let end = operator.end_byte();
        if matches!(kind.as_str(), ">&-" | "<&-") {
            // What follows is a word of the command, also without a blank.
            self.redirect(descriptor, kind, Target::Closed)?;
            return self.more_words(end, names, node.end_byte());
        }
        let Some((name, more)) = names.split_first() else {
            return refuse("a redirection without a name");
        };
        self.blanks(end..name.start_byte())?;
        let text = self.reader.of(*name);
        if let Some(number) = text.strip_prefix(MARK).and_then(|text| text.strip_suffix(MARK)) {
            self.heredoc(descriptor, &kind, number, name.end_byte())?;
        } else {
            let word = Word {
                pieces: self.pieces(*name, false)?,
            };
            self.redirect(descriptor, kind, Target::Word(word))?;
        }
        self.open()?.name_end = Some(name.end_byte());
        self.more_words(name.end_byte(), more, node.end_byte())
    }

    /// A redirection starts at `start`: `echo 2>f` has a descriptor, `echo a2>f` a word `a2`.
    fn end_word(&mut self, start: usize, descriptor: &mut Option<String>) -> Read<()> {
        let open = self.open()?;
        let touches = open.word_end.take() == Some(start);
        open.name_end = None;
        let Some(last) = open.stage.words.last_mut().filter(|_| touches) else {
            return Ok(());
        };
        if let Some(text) = descriptor.take() {
            push_text(&mut last.pieces, &text, false);
            return Ok(());
        }
        // The parser would have said so for `2>` and `{name}>`: when unsure, neither.
        let is_descriptor = |text: &String| text.chars().all(|c| c.is_ascii_digit()) || text.ends_with('}');
        if matches!(&last.pieces[..], [Piece::Text { text, .. }] if is_descriptor(text)) {
            return refuse("a number in front of a redirection");
        }
        Ok(())
    }

    /// The nodes that the parser takes for more names of a redirection: the rest of the name, and words of the command.
    fn more_words(&mut self, from: usize, words: &[Node<'_>], to: usize) -> Read<()> {
        let mut end = from;
        for word in words {
            self.word_gap(end..word.start_byte())?;
            self.argument(*word)?;
            end = word.end_byte();
        }
        self.blanks(end..to)
    }

    pub(crate) fn redirect(&mut self, descriptor: Option<String>, operator: String, target: Target) -> Read<()> {
        self.open()?.stage.redirects.push(Redirect {
            descriptor,
            operator,
            target,
        });
        Ok(())
    }

    /// A here-document that was taken out (see [`crate::heredoc`]); `end`: where its marked name ends.
    pub(crate) fn heredoc(&mut self, descriptor: Option<String>, operator: &str, number: &str, end: usize) -> Read<()> {
        let doc = number
            .parse()
            .ok()
            .and_then(|number: usize| self.reader.docs.get(number));
        let line_end = self.reader.text[end..].find('\n');
        let (Some(doc), Some(line_end), "<") = (doc, line_end, operator) else {
            return refuse("a here-document that is not understood");
        };
        self.lines.bodies.insert(end + line_end);
        let inner = if doc.quoted {
            Vec::new()
        } else {
            let Some(left) = self.left.checked_sub(1) else {
                return refuse("commands nested too deeply");
            };
            body_substitutions(&doc.body, self.reader.options, left)?
        };
        let target = Target::Heredoc {
            body: doc.body.clone(),
            quoted: doc.quoted,
            inner,
        };
        let operator = if doc.dash { "<<-" } else { "<<" };
        self.redirect(descriptor, operator.to_owned(), target)
    }

    pub(crate) fn here_string(&mut self, node: Node<'_>) -> Read<()> {
        if self.level().open.is_none() {
            self.begin(Kind::Command)?;
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
        let (descriptor, rest) = match &children[..] {
            [first, rest @ ..] if first.kind() == "file_descriptor" => (Some(self.reader.of(*first).to_owned()), rest),
            rest => (None, rest),
        };
        let [operator, text] = rest else {
            return refuse("a `<<<` that is not understood");
        };
        self.blanks(operator.end_byte()..text.start_byte())?;
        let word = Word {
            pieces: self.pieces(*text, false)?,
        };
        let mut descriptor = descriptor;
        self.end_word(node.start_byte(), &mut descriptor)?;
        self.redirect(descriptor, "<<<".to_owned(), Target::Text(word))?;
        self.open()?.name_end = Some(text.end_byte());
        Ok(())
    }
}
