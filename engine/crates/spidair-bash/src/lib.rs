//! Reads a bash command line as bash does, for the code that decides whether it may run: the command guard, plan mode, the
//! role policy and the approval gate.
//!
//! The parser is `tree-sitter-bash`. It is made for editors, so it guesses where it does not understand, now and then without
//! an error. A guess must not decide what runs. So [`parse`] walks the tree and accounts for every byte of the text: a byte
//! belongs to a token whose text bash reads the same way in that place, or it is a blank between two tokens. Anything else is
//! [`Unreadable`], and the caller asks the user or refuses. A here-document is taken out before the parse, because the parser
//! stumbles over the common forms of it, and the walk checks that it was where the parser has a redirection.
//!
//! The result is flat: [`Script::pipelines`] are the pipelines in the order of the text, whatever `if`, loop, group or function
//! they are in, each with its [`Place`].

mod commands;
mod heredoc;
mod lexical;
mod pieces;
mod script;
mod signs;
mod tokens;
mod walk;
mod words;

pub use lexical::ansi_string;
pub use script::{
    Kind, Piece, Pipeline, Place, Redirect, Script, Stage, Substitution, SubstitutionKind, Target, Unreadable, Word,
};

/// Longest command line that is read. A longer one is [`Unreadable`]: some texts take a time that grows with the square of their
/// length. The longest command of the session files has 56 KB (December 2026).
pub const MAX_LEN: usize = 1 << 18;

/// How the text is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// A `\` outside quotes is a path separator that stays, except before a blank or a character of the shell's syntax: the
    /// bash of Git for Windows gets paths like `C:\Users\x`.
    pub windows: bool,
}

/// Reads `source`.
///
/// ```
/// let script = spidair_bash::parse("cd x && rm -rf \"$HOME/a b\"").unwrap();
/// let rm = &script.pipelines[1];
/// assert!(rm.place.after_success);
/// assert_eq!(rm.stages[0].words[0].literal().as_deref(), Some("rm"));
/// assert_eq!(rm.stages[0].words[2].literal(), None, "it holds a variable");
/// assert!(spidair_bash::parse("echo 'no end").is_err());
/// ```
pub fn parse(source: &str) -> Result<Script, Unreadable> {
    parse_with(source, Options { windows: cfg!(windows) })
}

/// [`parse`] for the given platform.
pub fn parse_with(source: &str, options: Options) -> Result<Script, Unreadable> {
    let read = |text: &str| walk::read(text, options, walk::MAX_NESTED);
    read(source).or_else(|unread| {
        // Once more, with the signs marked that are text and that the parser may have taken for more.
        let again = signs::mark(source).and_then(|marked| read(&marked).ok());
        let mut script = again.ok_or(unread)?;
        signs::restore(&mut script);
        Ok(script)
    })
}
