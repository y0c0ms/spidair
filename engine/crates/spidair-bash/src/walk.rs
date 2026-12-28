//! The walk over the tree that makes a [`Script`] of it and checks the tree on the way (see the crate's documentation).
//!
//! The walk follows the text, not the nesting that the parser gives to lists and pipelines: a `|` joins two commands, `;`, `&&`
//! and a line end part them. Compound commands are the only nesting.

use std::collections::BTreeSet;
use std::ops::Range;

use tree_sitter::Node;

use crate::heredoc::{self, EQUALS, Heredoc, MARK, Prepared};
use crate::lexical::{self, Read, refuse};
use crate::script::{Kind, Piece, Pipeline, Place, Script, Stage, Substitution, Word};
use crate::{MAX_LEN, Options, tokens};

/// Substitutions and compound commands in each other at most.
pub(crate) const MAX_NESTED: usize = 64;

/// Words that start or end a compound command. As the name of a simple command they show that the parser lost its way.
const RESERVED: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "select", "while", "until", "do", "done", "case", "esac", "function",
    "coproc", "{", "}", "[[", "]]", "!",
];

/// Reads a text of its own: the whole command line, or the inside of backticks.
pub(crate) fn read(source: &str, options: Options, left: usize) -> Read<Script> {
    if source.len() > MAX_LEN {
        return refuse("a very long text");
    }
    if source.contains('\0') {
        return refuse("a NUL character");
    }
    let Prepared { text, tree, docs } = heredoc::prepare(source)?;
    if tree.root_node().has_error() {
        return refuse("a text that is no complete bash command");
    }
    tokens::check(tree.root_node(), &text)?;
    let reader = Reader {
        text: &text,
        docs: &docs,
        options,
    };
    let mut walker = Walker::new(reader, left);
    walker.children(tree.root_node(), 0..text.len())?;
    walker.finish()
}

/// The substitutions of a here-document body. The parser is not sure-footed there, so each one is read as a string of its own:
/// from its start to the first end at which it is complete, which is where bash ends it.
pub(crate) fn body_substitutions(body: &str, options: Options, left: usize) -> Read<Vec<Substitution>> {
    let mut out = Vec::new();
    // Where the reading goes on behind what was taken.
    let mut next = 0;
    for (at, c) in body.char_indices() {
        if at < next {
            continue;
        }
        let rest = &body[at..];
        let end = match c {
            '\\' => {
                next = at + 2;
                continue;
            }
            '`' => '`',
            '$' if rest.starts_with("$(") => ')',
            '$' if rest.starts_with("${") => '}',
            _ => continue,
        };
        let (inner, len) = first_complete(rest, end, options, left)?;
        out.extend(inner);
        next = at + len;
    }
    Ok(out)
}

/// The substitutions of the expansion at the start of `text`, which an `end` closes, and its length.
fn first_complete(text: &str, end: char, options: Options, left: usize) -> Read<(Vec<Substitution>, usize)> {
    // `${x:-'y'}` is read as in quotes; in backticks `\"` stays as it is, which it does not in quotes.
    let quote = if end == '}' { "\"" } else { "" };
    for (at, _) in text.match_indices(end).take(MAX_NESTED) {
        let len = at + end.len_utf8();
        let Ok(script) = read(&format!(": {quote}{}{quote}", &text[..len]), options, left) else {
            continue;
        };
        let words = script
            .pipelines
            .iter()
            .flat_map(|pipeline| &pipeline.stages)
            .flat_map(|stage| &stage.words);
        // One word behind the `:`, and nothing in it but the expansion.
        if let [_, word] = &words.collect::<Vec<_>>()[..]
            && word.pieces.len() == 1
        {
            return Ok((word.substitutions().into_iter().cloned().collect(), len));
        }
    }
    refuse("a here-document whose expansions are not understood")
}

/// The line ends that matter for the here-documents.
#[derive(Default)]
pub(crate) struct Lines {
    /// The ones that part commands.
    pub(crate) ends: BTreeSet<usize>,
    /// The ones that the body of a here-document follows.
    pub(crate) bodies: BTreeSet<usize>,
}

#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    pub(crate) text: &'a str,
    pub(crate) docs: &'a [Heredoc],
    pub(crate) options: Options,
}

impl<'a> Reader<'a> {
    /// The text of a node. In a string the parser counts the blanks in front of an expansion to it.
    pub(crate) fn of(&self, node: Node<'_>) -> &'a str {
        self.text[node.byte_range()].trim_start_matches([' ', '\t', '\n'])
    }

    pub(crate) fn start(&self, node: Node<'_>) -> usize {
        node.end_byte() - self.of(node).len()
    }

    pub(crate) fn after(&self, node: Node<'_>) -> &'a str {
        &self.text[node.end_byte()..]
    }
}

/// A command that is being read.
pub(crate) struct Open {
    pub(crate) stage: Stage,
    /// Where the last word ended, while nothing else followed it.
    pub(crate) word_end: Option<usize>,
    /// Where the name of the last redirection ended, while nothing else followed it.
    pub(crate) name_end: Option<usize>,
    /// The pipelines inside it.
    pub(crate) inside: Range<usize>,
}

/// The commands of one level: the text itself, or a compound command.
#[derive(Default)]
pub(crate) struct Level {
    /// The stages of the pipeline so far, each with the pipelines inside it.
    pub(crate) stages: Vec<(Stage, Range<usize>)>,
    pub(crate) open: Option<Open>,
    pub(crate) place: Place,
}

pub(crate) struct Walker<'a> {
    pub(crate) reader: Reader<'a>,
    pub(crate) levels: Vec<Level>,
    pub(crate) out: Vec<Pipeline>,
    /// The number of the next group.
    pub(crate) group: usize,
    pub(crate) left: usize,
    /// Where the unread text starts, when a variable of the token before reaches into the next one.
    pub(crate) unread: usize,
    /// Inside arithmetic, where `<(` is a comparison.
    pub(crate) arithmetic: bool,
    pub(crate) lines: Lines,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(reader: Reader<'a>, left: usize) -> Self {
        Self {
            reader,
            levels: vec![Level::default()],
            out: Vec::new(),
            group: 0,
            left,
            unread: 0,
            arithmetic: false,
            lines: Lines::default(),
        }
    }

    /// The pieces of an unquoted token.
    pub(crate) fn unquoted(&mut self, node: Node<'_>) -> Read<Vec<Piece>> {
        let from = node.start_byte().max(self.unread).min(node.end_byte());
        let len = node.end_byte() - from;
        if &self.reader.text[from..from + len] == EQUALS {
            return Ok(vec![Piece::Text {
                text: "==".to_owned(),
                quoted: false,
            }]);
        }
        if self.reader.text[from..from + len].contains(MARK) {
            return refuse("a here-document in the middle of a word");
        }
        let (pieces, more) = lexical::unquoted(&self.reader.text[from..], len, self.reader.options)?;
        self.reaches(node, more);
        Ok(pieces)
    }

    /// Notes that a variable at the end of `node` reaches `more` bytes into the token behind it.
    pub(crate) fn reaches(&mut self, node: Node<'_>, more: usize) {
        self.unread = self.unread.max(node.end_byte() + more);
    }

    pub(crate) fn finish(mut self) -> Read<Script> {
        self.end()?;
        if self.levels.len() != 1 {
            return refuse("a compound command that does not end");
        }
        // The body of a here-document starts after a line end that parts commands of the same script, and nowhere else.
        if !self.lines.bodies.is_subset(&self.lines.ends) {
            return refuse("a here-document that starts in the middle of a word");
        }
        Ok(Script { pipelines: self.out })
    }

    pub(crate) fn level(&mut self) -> &mut Level {
        if self.levels.is_empty() {
            self.levels.push(Level::default());
        }
        let last = self.levels.len() - 1;
        &mut self.levels[last]
    }

    pub(crate) fn open(&mut self) -> Read<&mut Open> {
        match self.level().open.as_mut() {
            Some(open) => Ok(open),
            None => refuse("a word outside a command"),
        }
    }

    // ---- the line of commands ----

    /// Starts a command.
    pub(crate) fn begin(&mut self, kind: Kind) -> Read<()> {
        let at = self.out.len();
        let level = self.level();
        if level.open.is_some() {
            return refuse("two commands with nothing between them");
        }
        level.open = Some(Open {
            stage: Stage {
                kind,
                ..Stage::default()
            },
            word_end: None,
            name_end: None,
            inside: at..at,
        });
        Ok(())
    }

    /// Ends the command that is being read, if one is.
    pub(crate) fn end_stage(&mut self) -> Read<()> {
        let level = self.level();
        let Some(open) = level.open.take() else { return Ok(()) };
        if open.stage.kind == Kind::Command {
            check_name(&open.stage)?;
        }
        level.stages.push((open.stage, open.inside));
        Ok(())
    }

    /// Ends the pipeline that is being read, if one is.
    pub(crate) fn end(&mut self) -> Read<()> {
        self.end_stage()?;
        let level = self.level();
        if level.stages.is_empty() {
            return Ok(());
        }
        let stages = std::mem::take(&mut level.stages);
        let place = level.place.clone();
        (level.place.after_success, level.place.after_failure) = (false, false);
        let depth = place.groups.len();
        // Each command of a longer pipeline is a process of its own.
        let longer = stages.len() > 1;
        for (at, (_, inside)) in stages
            .iter()
            .enumerate()
            .filter(|(_, (_, inside))| longer && !inside.is_empty())
        {
            self.group += 1;
            let inside = &mut self.out[inside.clone()];
            for pipeline in inside {
                pipeline.place.groups.insert(depth, self.group);
                pipeline.place.fed |= at > 0;
            }
        }
        let stages = stages.into_iter().map(|(stage, _)| stage).collect();
        self.out.push(Pipeline { stages, place });
        Ok(())
    }

    pub(crate) fn pipe(&mut self) -> Read<()> {
        if self.level().open.is_none() {
            return refuse("a pipe without a command");
        }
        self.end_stage()
    }

    /// A line end between tokens. After a `|` or `&&` the command goes on.
    pub(crate) fn line_end(&mut self, at: usize) -> Read<()> {
        self.lines.ends.insert(at);
        if self.level().open.is_none() {
            return Ok(());
        }
        self.end()
    }

    /// Reads the commands of a compound command, from the children of `node`.
    pub(crate) fn inside(&mut self, own_process: bool, read: impl FnOnce(&mut Self) -> Read<()>) -> Read<()> {
        if self.levels.len() + 1 >= self.left {
            return refuse("commands nested too deeply");
        }
        let mut place = self.level().place.clone();
        if own_process {
            self.group += 1;
            place.groups.push(self.group);
        }
        if let Some(Open {
            stage: Stage {
                kind: Kind::Compound(name),
                ..
            },
            ..
        }) = &self.level().open
        {
            place.inside.push(name);
        }
        let from = self.out.len();
        self.levels.push(Level {
            place,
            ..Level::default()
        });
        read(self)?;
        self.end()?;
        self.levels.pop();
        let to = self.out.len();
        self.open()?.inside = from..to;
        Ok(())
    }
}

/// Refuses a simple command whose name is a word of the shell's syntax (see [`RESERVED`]).
fn check_name(stage: &Stage) -> Read<()> {
    let plain = |word: &Word| match &word.pieces[..] {
        [Piece::Text { text, quoted: false }] => Some(text.clone()),
        _ => None,
    };
    let mut names = stage.words.iter().map(plain);
    let mut name = names.next().flatten();
    // `time` is one of these words itself, and what follows it is read like a new command.
    while name.as_deref() == Some("time") {
        name = names
            .find(|word| !matches!(word.as_deref(), Some("-p" | "--")))
            .flatten();
    }
    if name.is_some_and(|name| RESERVED.contains(&name.as_str())) {
        return refuse("a word of the shell where a command should be");
    }
    Ok(())
}
