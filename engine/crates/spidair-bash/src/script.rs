//! What a command line consists of (see [`crate::parse`]).

use std::fmt;

/// A command line that is not read: bash would refuse it, or it has a form that the reader is not sure about. Nothing may be
/// concluded from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable {
    /// What is there, for a message: "a `coproc`".
    pub what: &'static str,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.what)
    }
}

impl std::error::Error for Unreadable {}

/// A command line, or the inside of a substitution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    /// Every pipeline, in the order of the text. The pipelines inside a compound command come before the one that holds it.
    pub pipelines: Vec<Pipeline>,
}

/// Commands joined by `|`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pipeline {
    /// The commands. Never empty.
    pub stages: Vec<Stage>,
    /// Where it stands.
    pub place: Place,
}

/// Where a pipeline stands: what a `cd` before it means for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The processes of its own that it is in, outermost first, each with a number of its own: a subshell, or a compound
    /// command that is a stage of a longer pipeline. A `cd` inside one ends with it.
    pub groups: Vec<usize>,
    /// It is in a compound command that a pipe brings its stdin (`a | { b; }`).
    pub fed: bool,
    /// It runs only when the pipeline before it succeeded (`&&`).
    pub after_success: bool,
    /// It runs only when the pipeline before it failed (`||`).
    pub after_failure: bool,
    /// The compound commands it is in, outermost first, each by its name in [`Kind::Compound`]: in an `if` it may not run, in a
    /// loop many times.
    pub inside: Vec<&'static str>,
}

/// One command of a pipeline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stage {
    /// What kind of command it is.
    pub kind: Kind,
    /// Its words, assignments in front included. See [`Kind`] for the ones of a compound command.
    pub words: Vec<Word>,
    /// Its redirections, in order.
    pub redirects: Vec<Redirect>,
    /// Substitutions that are in none of its words: in `[[ ]]`, `(( ))` or the head of a `for (( ))`.
    pub loose: Vec<Substitution>,
}

/// The kind of a [`Stage`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    /// A simple command, `[ ]` included. A redirection alone and assignments alone are one too.
    #[default]
    Command,
    /// `[[ ... ]]`: no words, only the substitutions.
    Test,
    /// `(( ... ))`: no words, only the substitutions.
    Arithmetic,
    /// A compound command, by the word that starts it: `if`, `while`, `until`, `for`, `select`, `case`, `{`, `(` or `function`.
    /// The words: the name and the list of a `for`, the subject of a `case`, the name of a function.
    Compound(&'static str),
}

/// A word before the shell expands it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Word {
    /// Its parts, in order. Two parts of the same kind may follow each other.
    pub pieces: Vec<Piece>,
}

/// A part of a [`Word`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Text, without its quotes and escapes. In unquoted text `*`, `?`, `[`, `{` and a leading `~` are the shell's.
    Text {
        /// The text.
        text: String,
        /// It is quoted or escaped: the shell expands nothing in it.
        quoted: bool,
    },
    /// `$NAME` or `${NAME}`.
    Variable {
        /// The name, or the character of a special one (`?`, `@`).
        name: String,
        /// As it is written.
        source: String,
        /// It is in double quotes: one word, whatever its value.
        quoted: bool,
    },
    /// `${...}` with an operator or an index.
    Expansion {
        /// As it is written.
        source: String,
        /// It is in double quotes.
        quoted: bool,
        /// The substitutions in it.
        inner: Vec<Substitution>,
    },
    /// `$((...))`: a number.
    Arithmetic {
        /// The substitutions in it.
        inner: Vec<Substitution>,
    },
    /// `$(...)`, backticks, `<(...)` or `>(...)`.
    Substitution(Substitution),
    /// The list of `NAME=(...)`.
    Array(Vec<Word>),
}

/// A script that runs to make a part of a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substitution {
    /// How its output is used.
    pub kind: SubstitutionKind,
    /// What runs.
    pub script: Script,
}

/// How a [`Substitution`] is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubstitutionKind {
    /// `$(...)` or backticks: its output is the text.
    Command,
    /// `<(...)`: a file that reads its output.
    Input,
    /// `>(...)`: a file that writes to its input.
    Output,
}

/// A redirection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    /// The descriptor in front of it (`2>`, `{fd}>`), when there is one.
    pub descriptor: Option<String>,
    /// The operator: `<`, `>`, `>>`, `>|`, `>&`, `<&`, `&>`, `&>>`, `<>`, `<<`, `<<-`, `<<<`, `>&-` or `<&-`.
    pub operator: String,
    /// What it names.
    pub target: Target,
}

/// What a [`Redirect`] names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A file, or a descriptor after `>&` and `<&`.
    Word(Word),
    /// The text of `<<<`.
    Text(Word),
    /// The body of a here-document.
    Heredoc {
        /// The lines between the marker and the delimiter, as they are written.
        body: String,
        /// The delimiter is quoted: the shell expands nothing in the body.
        quoted: bool,
        /// The substitutions that run to make the body. Empty when it is quoted.
        inner: Vec<Substitution>,
    },
    /// Nothing: `>&-` closes a descriptor.
    Closed,
}

impl Word {
    /// The word as the command gets it, when the text alone says it: no expansion, and no unquoted character that the shell
    /// may expand (`*`, `?`, `[`, a brace list, a leading `~`).
    #[must_use]
    pub fn literal(&self) -> Option<String> {
        let mut out = String::new();
        for (at, piece) in self.pieces.iter().enumerate() {
            let Piece::Text { text, quoted } = piece else {
                return None;
            };
            // Also in a word that looks like an assignment: `dd of=~/x`.
            let home = (at == 0 && text.starts_with('~')) || text.contains("=~") || text.contains(":~");
            let expands = text.contains(['*', '?', '[', '{']) || home;
            if !quoted && expands {
                return None;
            }
            out.push_str(text);
        }
        Some(out)
    }

    /// Whether the word has an unquoted brace that may be a list (`{a,b}`, `{1..3}`), which the shell turns into words. `{}` and
    /// `@{1}` are text.
    #[must_use]
    pub fn has_brace_list(&self) -> bool {
        self.pieces.iter().any(|piece| {
            let Piece::Text { text, quoted: false } = piece else {
                return false;
            };
            text.match_indices('{').any(|(at, _)| {
                let inner = &text[at + 1..];
                let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
                !inner.trim_start_matches(name).starts_with('}')
            })
        })
    }

    /// Every substitution that runs to make the word, the ones in an array included.
    #[must_use]
    pub fn substitutions(&self) -> Vec<&Substitution> {
        let mut out = Vec::new();
        for piece in &self.pieces {
            match piece {
                Piece::Substitution(one) => out.push(one),
                Piece::Expansion { inner, .. } | Piece::Arithmetic { inner } => out.extend(inner),
                Piece::Array(words) => out.extend(words.iter().flat_map(Word::substitutions)),
                Piece::Text { .. } | Piece::Variable { .. } => {}
            }
        }
        out
    }
}

impl Redirect {
    /// The substitutions that run to make its target.
    #[must_use]
    pub fn substitutions(&self) -> Vec<&Substitution> {
        match &self.target {
            Target::Word(word) | Target::Text(word) => word.substitutions(),
            Target::Heredoc { inner, .. } => inner.iter().collect(),
            Target::Closed => Vec::new(),
        }
    }
}

impl Stage {
    /// Every substitution that runs for this command, in words, redirections and conditions.
    #[must_use]
    pub fn substitutions(&self) -> Vec<&Substitution> {
        let words = self.words.iter().flat_map(Word::substitutions);
        let redirects = self.redirects.iter().flat_map(Redirect::substitutions);
        words.chain(redirects).chain(&self.loose).collect()
    }
}
