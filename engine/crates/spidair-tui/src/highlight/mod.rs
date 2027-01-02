//! Syntax colours for fenced code blocks: tree-sitter grammars with their own highlight queries (the fixed set in
//! [`grammars`]). Only foreground colours are taken: the code block style and the terminal background stay as they
//! are. A language that names no grammar gets no colours (the caller renders plain).
//!
//! One engine serves every block. A closed block is highlighted in one go ([`highlight`]); an open block keeps its
//! parse tree and follows its text as it grows ([`Live`]): each change is reparsed from the old tree and only the
//! lines it touched are coloured again. The edit pane takes the same grammars for a whole file ([`Syntax`]): its tree
//! is edited and reparsed per change too, but it colours one window of lines at a time — the rows it draws.

mod file;
mod grammars;

use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::Span;
use tree_sitter::{InputEdit, Node, Parser, Point, QueryCursor, QueryMatch, StreamingIterator, Tree};

pub(crate) use self::file::{Plain, Syntax, language_of};
pub(crate) use self::grammars::Shades;
use crate::text::slice_or_empty;
use grammars::Config;

/// What one streamed frame may spend highlighting its open block (measured by [`Live::set`]). A frame that goes over
/// it shows the block plain from then on.
pub(crate) const FRAME_BUDGET: Duration = Duration::from_millis(2);

/// Compiles the grammars now, so the first code block does not make the UI thread wait for it.
pub(crate) fn warm() {
    grammars::warm();
}

/// Highlights `lines` (one code block, without line breaks) as `lang`: one row of spans per line, whose text is the
/// line. `None` when `lang` names no grammar.
pub(crate) fn highlight(lang: &str, lines: &[&str]) -> Option<Vec<Vec<Span<'static>>>> {
    let mut live = Live::new(lang, None)?;
    live.set(&lines.join("\n"));
    let mut rows = live.rows;
    rows.truncate(lines.len());
    Some(rows)
}

/// The highlighting of one code block whose text grows. [`Live::set`] takes the whole text so far and reports the
/// first line whose row changed; the rows from there on are the new ones.
pub(crate) struct Live {
    /// `None`: plain rows (no grammar, or a fallback).
    engine: Option<Engine>,
    /// A [`Live::set`] that takes this long or longer switches the block to plain rows for good.
    budget: Option<Duration>,
    /// The text of the last call.
    text: String,
    /// One row per line of `text`; a span without a colour keeps the caller's style.
    rows: Vec<Vec<Span<'static>>>,
}

/// The parser, its tree of the text so far and the grammar's config.
struct Engine {
    config: &'static Config,
    parser: Parser,
    tree: Option<Tree>,
}

impl Live {
    /// A block in `lang`; `None` when `lang` names no grammar. With a `budget`, a [`Live::set`] that reaches it falls
    /// back to plain rows.
    pub(crate) fn new(lang: &str, budget: Option<Duration>) -> Option<Self> {
        let config = grammars::find(lang)?;
        Some(Self {
            engine: Some(Engine::new(config)?),
            budget,
            text: String::new(),
            rows: Vec::new(),
        })
    }

    /// Plain rows only: a block with no grammar.
    pub(crate) fn plain() -> Self {
        Self {
            engine: None,
            budget: None,
            text: String::new(),
            rows: Vec::new(),
        }
    }

    /// One row per line of the text: its spans, and the colour of each (none: the caller's style).
    pub(crate) fn rows(&self) -> &[Vec<Span<'static>>] {
        &self.rows
    }

    /// Takes `text`, the whole block so far (it grew or changed since the last call). Returns the index of the first
    /// line whose row is new; the rows from it on are laid out again. Returns 0 when this call fell back to plain
    /// rows (the rows of every line are new then).
    pub(crate) fn set(&mut self, text: &str) -> usize {
        let started = Instant::now();
        let mut from = common_prefix(&self.text, text);
        if let Some(engine) = &mut self.engine {
            if let Some(first) = engine.reparse(&self.text, text) {
                from = from.min(first);
            } else {
                self.engine = None;
                from = 0;
            }
        }
        let start = line_start(text, from);
        let painted = self.engine.as_ref().and_then(|e| e.paint(text, start, text.len()));
        let over_budget = self.budget.is_some_and(|b| started.elapsed() >= b);
        let first = match painted {
            Some(_) if over_budget => {
                // Over budget: this frame and the rest of the block are plain.
                self.engine = None;
                self.lay_plain(text, 0);
                0
            }
            Some(rows) => {
                let line = line_of(text, start);
                self.rows.truncate(line);
                self.rows.extend(rows);
                line
            }
            None => {
                self.lay_plain(text, from);
                line_of(text, start)
            }
        };
        text.clone_into(&mut self.text);
        first
    }

    /// Plain rows from byte `from` (moved back to its line start) on.
    fn lay_plain(&mut self, text: &str, from: usize) {
        let start = line_start(text, from);
        self.rows.truncate(line_of(text, start));
        self.rows.extend(rows_of(text, start, text.len(), |_| None));
    }
}

impl Engine {
    /// The parser of `config`'s grammar, with no tree yet.
    fn new(config: &'static Config) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&config.language).ok()?;
        Some(Self {
            config,
            parser,
            tree: None,
        })
    }

    /// Rows of `text` from byte `start` (a line start) to byte `end`, coloured by the captures of the grammar's query
    /// on the tree. A capture that starts before `start` (a multi-line comment) still colours from there. `None` when
    /// there is no tree.
    fn paint(&self, text: &str, start: usize, end: usize) -> Option<Vec<Vec<Span<'static>>>> {
        let root = self.tree.as_ref()?.root_node();
        let end = end.min(text.len());
        if start >= end {
            return Some(Vec::new());
        }
        let mut colour = vec![None; end - start];
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(start..end);
        let mut captures = cursor.captures(&self.config.query, root, text.as_bytes());
        while let Some((m, _)) = captures.next() {
            paint_match(self.config, m, &mut colour, start);
        }
        Some(rows_of(text, start, end, |at| colour[at - start]))
    }

    /// Parses `text` with the bytes that the grammar can take. Where they are not its own, they are as many.
    fn parse(&mut self, text: &str, old: Option<&Tree>) -> Option<Tree> {
        if !self.config.ascii_only || text.is_ascii() {
            return self.parser.parse(text, old);
        }
        let plain: Vec<u8> = text
            .bytes()
            .map(|byte| if byte.is_ascii() { byte } else { 1 })
            .collect();
        self.parser.parse(plain, old)
    }

    /// Parses `new`, which differs from `old` (the text of the last parse) in one edit: the tree is edited and parsed
    /// again from the old one. Returns the first byte whose syntax may have changed. `None`: the parser gave up.
    fn reparse(&mut self, old: &str, new: &str) -> Option<usize> {
        let Some(mut tree) = self.tree.take() else {
            self.tree = Some(self.parse(new, None)?);
            return Some(0);
        };
        let (start, edit) = edit_between(old, new);
        tree.edit(&edit);
        let next = self.parse(new, Some(&tree))?;
        let first = tree
            .changed_ranges(&next)
            .map(|r| r.start_byte)
            .min()
            .map_or(start, |b| b.min(start));
        self.tree = Some(next);
        Some(first)
    }

    /// Parses `new`, which differs from `old` (the text of the last parse) in one edit, from the old tree: the same
    /// reparse as [`Engine::reparse`] without walking both trees for the changed ranges, which a caller that colours
    /// the rows it draws does not need and which costs it a pass over the file. `false`: the parser gave up.
    fn follow(&mut self, old: &str, new: &str) -> bool {
        let parsed = match self.tree.take() {
            Some(mut tree) => {
                tree.edit(&edit_between(old, new).1);
                self.parse(new, Some(&tree))
            }
            None => self.parse(new, None),
        };
        let Some(tree) = parsed else {
            return false;
        };
        self.tree = Some(tree);
        true
    }
}

/// Colours the bytes of the captures of `m` that have a colour (a later capture paints over an earlier one).
fn paint_match(config: &Config, m: &QueryMatch<'_, '_>, colour: &mut [Option<Color>], start: usize) {
    for capture in m.captures() {
        if let Some(c) = config.colours[capture.index as usize] {
            paint_node(colour, start, capture.node, c);
        }
    }
}

/// Colours the bytes of `node` that lie in the painted window: from `start` for as long as `colour` is.
fn paint_node(colour: &mut [Option<Color>], start: usize, node: Node<'_>, c: Color) {
    let from = node.start_byte().max(start) - start;
    // A comment or a code block can run past the window's last row, too.
    let to = (node.end_byte().max(start) - start).min(colour.len());
    if let Some(bytes) = colour.get_mut(from..to) {
        bytes.fill(Some(c));
    }
}

/// The rows of `text` from byte `start` (a line start) to byte `end`; `colour_at` gives the colour of a byte.
fn rows_of(
    text: &str,
    start: usize,
    end: usize,
    colour_at: impl Fn(usize) -> Option<Color>,
) -> Vec<Vec<Span<'static>>> {
    let mut rows = Vec::new();
    let mut at = start;
    for line in slice_or_empty(text, start..end).split('\n') {
        let mut spans = Vec::new();
        let mut run = String::new();
        let mut run_colour = None;
        for (i, ch) in line.char_indices() {
            let c = colour_at(at + i);
            if c != run_colour && !run.is_empty() {
                spans.push(span(std::mem::take(&mut run), run_colour));
            }
            run_colour = c;
            run.push(ch);
        }
        if !run.is_empty() {
            spans.push(span(run, run_colour));
        }
        rows.push(spans);
        at += line.len() + 1;
    }
    rows
}

fn span(text: String, colour: Option<Color>) -> Span<'static> {
    Span::styled(text, colour.map_or_else(Style::new, |c| Style::new().fg(c)))
}

/// The one edit that turns `old` into `new`: the bytes between their common prefix and common suffix. Returns the
/// start byte of the edit with the [`InputEdit`] for it.
fn edit_between(old: &str, new: &str) -> (usize, InputEdit) {
    let start = common_prefix(old, new);
    let limit = old.len().min(new.len()) - start;
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(limit)
        .take_while(|(a, b)| a == b)
        .count();
    // The suffix bytes are equal, so a char boundary in one text is one in the other.
    let suffix = (0..=suffix)
        .rev()
        .find(|&s| new.is_char_boundary(new.len() - s))
        .unwrap_or(0);
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let edit = InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point_at(old, start),
        old_end_position: point_at(old, old_end),
        new_end_position: point_at(new, new_end),
    };
    (start, edit)
}

/// The length of the common prefix of `a` and `b`, at a char boundary.
fn common_prefix(a: &str, b: &str) -> usize {
    let n = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    (0..=n).rev().find(|&i| b.is_char_boundary(i)).unwrap_or(0)
}

/// The byte where the line of `at` starts.
fn line_start(text: &str, at: usize) -> usize {
    slice_or_empty(text, ..at).rfind('\n').map_or(0, |i| i + 1)
}

/// The index of the line that holds byte `at`.
fn line_of(text: &str, at: usize) -> usize {
    slice_or_empty(text, ..at).matches('\n').count()
}

/// The row and column (in bytes) of byte `at`.
fn point_at(text: &str, at: usize) -> Point {
    let line = line_start(text, at);
    Point {
        row: line_of(text, at),
        column: at - line,
    }
}

#[cfg(test)]
mod tests;
