//! The syntax colours of a whole file, for the edit pane: one parse tree, edited and reparsed from the old one on
//! every change (so a keystroke costs the edit, not the file), and the colours of one window of lines when the pane
//! draws them — the rows on screen are the rows that are coloured, never the whole file per frame.
//!
//! A file whose name has no grammar is plain and the pane says nothing about it. A file over [`PLAIN_OVER`] is plain
//! and the pane says `plain: large file`: parsing a huge file on the UI thread is exactly what the threshold keeps off
//! it. The grammars, their queries and their colours are the ones the transcript's code blocks use ([`super`]).

use std::fmt;
use std::path::Path;

use ratatui::text::Span;

use super::Engine;
use super::grammars;

/// The most a file may hold and still be coloured: past it the pane draws it plain and its foot says
/// `plain: large file`. The threshold bounds the two costs of opening and editing a file that are not the page: the
/// first parse (256 KiB of Rust parses in ~35 ms here) and one incremental reparse per edit, which tree-sitter prices
/// by the file and not by the edit (64 KiB ~1.5 ms, 256 KiB ~7 ms, 1 MiB ~45 ms, measured in release).
pub(crate) const PLAIN_OVER: usize = 256 * 1024;

/// What the pane says about a plain file.
pub(crate) const LARGE_NOTE: &str = "plain: large file";

/// Why a file is drawn plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plain {
    /// Its name has no grammar, or the grammar's query did not compile. Nothing to say: an unknown extension is
    /// simply plain.
    NoGrammar,
    /// It is over [`PLAIN_OVER`]; the pane's foot says [`LARGE_NOTE`].
    Large,
}

impl Plain {
    /// What the pane's foot says about it; `None` when nothing is to be said.
    pub(crate) fn note(self) -> Option<&'static str> {
        match self {
            Self::NoGrammar => None,
            Self::Large => Some(LARGE_NOTE),
        }
    }
}

/// The syntax of one file. See the [module docs](self).
pub(crate) struct Syntax {
    /// The grammar, the parser and the tree; `None` while the file is plain.
    engine: Option<Engine>,
    /// The text the tree is of: what an edit is measured against.
    text: String,
    /// Why the text is plain, when it is.
    plain: Option<Plain>,
    /// How many times the text was parsed, so a test can see one reparse per change and none per frame.
    #[cfg(test)]
    pub(crate) parses: usize,
}

impl Syntax {
    /// The syntax of `text` in `lang` — a grammar name or a file extension (`rs`, `py`, `ts`, `md`, `sh`, `diff`,
    /// `json`) — parsed once here. Plain when `lang` is `None` or names no grammar, or when the text is over
    /// [`PLAIN_OVER`].
    pub(crate) fn new(lang: Option<&str>, text: &str) -> Self {
        let config = lang.and_then(grammars::find);
        let (engine, plain) = match config {
            None => (None, Some(Plain::NoGrammar)),
            Some(_) if text.len() > PLAIN_OVER => (None, Some(Plain::Large)),
            Some(config) => (Engine::new(config), None),
        };
        let mut syntax = Self {
            engine,
            text: String::new(),
            plain,
            #[cfg(test)]
            parses: 0,
        };
        syntax.set_text(text);
        syntax
    }

    /// Takes the text as it is now (it changed since the last call): the tree is edited and reparsed from the old
    /// one, so what a keystroke costs is the edit, not the file. Text that grows past [`PLAIN_OVER`] goes plain.
    pub(crate) fn set_text(&mut self, text: &str) {
        if self.engine.is_some() && text.len() > PLAIN_OVER {
            self.engine = None;
            self.plain = Some(Plain::Large);
        }
        if let Some(engine) = &mut self.engine {
            engine.follow(&self.text, text);
            #[cfg(test)]
            {
                self.parses += 1;
            }
        }
        text.clone_into(&mut self.text);
    }

    /// The rows of the `lines` lines that start at byte `start` and end at byte `end` of the text: one row of spans
    /// per line, a span without a colour keeping the caller's style. `None` when the text is plain. Only that slice of
    /// the text is queried, so the cost is the window, not the file.
    pub(crate) fn rows(&self, start: usize, end: usize, lines: usize) -> Option<Vec<Vec<Span<'static>>>> {
        let engine = self.engine.as_ref()?;
        let mut rows = engine.paint(&self.text, start, end).unwrap_or_default();
        // The byte range ends at a line start, so a final newline leaves an empty element: it is not a row.
        rows.truncate(lines);
        Some(rows)
    }

    /// Why the text is plain, when it is.
    pub(crate) fn plain(&self) -> Option<Plain> {
        self.plain
    }
}

impl fmt::Debug for Syntax {
    /// The tree and the parser have no `Debug` of their own (a raw pointer each), and the text is the buffer's: what
    /// matters in a dump is whether the file is coloured and why not.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Syntax")
            .field("coloured", &self.engine.is_some())
            .field("plain", &self.plain)
            .field("bytes", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// The language of the file at `path`, for the syntax colours: its extension, which the grammars take as a fence name
/// (`rs`, `py`, `ts`, `md`, `sh`, `diff`, `json`). `None` for a file with no extension — and then for one whose
/// extension the grammars do not know, which is plain.
pub(crate) fn language_of(path: &Path) -> Option<&str> {
    path.extension()?.to_str()
}
