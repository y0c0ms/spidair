//! Finds the texts on the screen that may name a file or a folder. Nothing here reads the disk: whether something is
//! there is [`super::resolve`]'s to say, so this only has to miss nothing and to ask about little that is no path.
//!
//! A [`Flow`] is text that reads as one piece (a paragraph, a cell of a table) with the place of every character on the
//! screen. The layout breaks it into rows in two ways: between two words, or inside a word that is longer than a row. Of a
//! row that is full nobody can tell for sure which one it was, so both readings are asked about.

use std::ops::Range;

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use unicode_width::UnicodeWidthChar;

/// The longest text that is taken for a path.
const LONGEST: usize = 1024;
/// How many words a path with spaces may go on for behind its first one.
const MORE_WORDS: usize = 6;
/// The longest quoted text that is taken for a path with spaces, in characters.
const QUOTED: usize = 300;
/// What ends a word besides whitespace: no path holds these.
const ENDS: &[char] = &['"', '`', '<', '>', '|', '“', '”', '«', '»', '│'];

/// How a character is drawn, as far as it says what the text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Text.
    Plain,
    /// Inline code: its two ends are the ends of a name.
    Code,
    /// The words of a markdown link.
    Label,
    /// The address behind them.
    Address,
}

/// What a [`Glyph`] stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    Char(char),
    /// A row ended between two words.
    Space,
    /// A full row ended: likely inside a word (`true`: the row was one long word), else likely between two.
    Full(bool),
}

/// How the end of a full row is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gap {
    /// As it likely is, or the other way.
    Likely,
    Unlikely,
    /// The word goes on.
    Joined,
}

/// One character of a flow and where it is drawn.
#[derive(Debug, Clone, Copy)]
struct Glyph {
    sign: Sign,
    mark: Mark,
    /// The row of the block's layout, and the row of the screen when it is on it.
    line: usize,
    y: Option<u16>,
    x: u16,
    width: u16,
}

/// Text that reads as one piece. See the [module docs](self).
#[derive(Debug, Default)]
pub(crate) struct Flow {
    glyphs: Vec<Glyph>,
}

/// One row to add to a [`Flow`].
#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    pub(crate) text: &'a Line<'a>,
    /// The columns of the row that belong to the flow.
    pub(crate) cols: (u16, u16),
    pub(crate) line: usize,
    /// Where the row is on the screen: its first column, and its row unless it is scrolled out.
    pub(crate) x: u16,
    pub(crate) y: Option<u16>,
}

impl Row<'_> {
    fn glyphs(&self, mark_of: impl Fn(&Style) -> Mark) -> Vec<Glyph> {
        let spans = self.text.spans.iter();
        let chars = spans.flat_map(|span| {
            let mark = mark_of(&span.style);
            span.content.chars().map(move |c| (c, mark))
        });
        let mut col = 0_u16;
        let mut out = Vec::new();
        for (c, mark) in chars {
            let width = u16::try_from(c.width().unwrap_or(0)).unwrap_or(0);
            let glyph = Glyph {
                sign: Sign::Char(if c.is_control() { ' ' } else { c }),
                mark,
                line: self.line,
                y: self.y,
                x: self.x.saturating_add(col),
                width,
            };
            out.extend((self.cols.0..self.cols.1).contains(&col).then_some(glyph));
            col = col.saturating_add(width);
        }
        out
    }
}

impl Flow {
    /// Adds a row, without the spaces around its text. `full`: the row before it had no room for another character.
    pub(crate) fn push(&mut self, row: Row<'_>, full: bool, mark_of: impl Fn(&Style) -> Mark) {
        let glyphs = row.glyphs(mark_of);
        let text = |glyph: &Glyph| !glyph.blank();
        let (Some(first), Some(last)) = (glyphs.iter().position(text), glyphs.iter().rposition(text)) else {
            return;
        };
        let glyphs = &glyphs[first..=last];
        if let Some(&before) = self.glyphs.last() {
            // A break inside a code span is part of it.
            let mark = if before.mark == glyphs[0].mark {
                before.mark
            } else {
                Mark::Plain
            };
            let mut row = self
                .glyphs
                .iter()
                .rev()
                .take_while(|glyph| matches!(glyph.sign, Sign::Char(_)));
            let one_word = !row.any(Glyph::blank);
            self.glyphs.push(Glyph {
                sign: if full { Sign::Full(one_word) } else { Sign::Space },
                mark,
                width: 0,
                ..before
            });
        }
        self.glyphs.extend_from_slice(glyphs);
    }

    /// The text of `range`, the ends of its full rows read as `gap` says.
    fn text(&self, range: Range<usize>, gap: Gap) -> String {
        self.glyphs[range]
            .iter()
            .filter_map(|glyph| match glyph.sign {
                Sign::Char(c) => Some(c),
                Sign::Space => Some(' '),
                Sign::Full(inside) => match gap {
                    Gap::Likely => (!inside).then_some(' '),
                    Gap::Unlikely => inside.then_some(' '),
                    Gap::Joined => None,
                },
            })
            .collect()
    }

    /// How many characters it has.
    pub(crate) fn len(&self) -> usize {
        self.glyphs.len()
    }

    /// Whether its last row had no room for another character in front of the screen's column `x` (a wide one takes two).
    pub(crate) fn ends_at(&self, x: u16) -> bool {
        self.glyphs.last().is_some_and(|glyph| glyph.x + glyph.width + 1 >= x)
    }

    fn char_at(&self, at: usize) -> Option<char> {
        match self.glyphs.get(at)?.sign {
            Sign::Char(c) => Some(c),
            Sign::Space | Sign::Full(_) => None,
        }
    }

    /// The row of the layout and the column on the screen where `range` begins: what a link is known by from one frame to
    /// the next.
    pub(crate) fn start(&self, range: &Range<usize>) -> Option<(usize, u16)> {
        self.glyphs.get(range.start).map(|glyph| (glyph.line, glyph.x))
    }

    /// The cells of `range` that are on the screen, one piece per row.
    pub(crate) fn cells(&self, range: &Range<usize>) -> Vec<Rect> {
        let mut out: Vec<Rect> = Vec::new();
        for glyph in self.glyphs.get(range.clone()).unwrap_or_default() {
            let Some(y) = glyph.y.filter(|_| glyph.width > 0) else {
                continue;
            };
            match out.last_mut() {
                Some(piece) if piece.y == y && piece.right() == glyph.x => piece.width += glyph.width,
                _ => out.push(Rect::new(glyph.x, y, glyph.width, 1)),
            }
        }
        out
    }

    /// The runs of characters drawn as `mark`.
    fn runs(&self, mark: Mark) -> Vec<Range<usize>> {
        self.pieces(|glyph| glyph.mark != mark)
    }

    /// The pieces between the glyphs `ends` says yes to.
    fn pieces(&self, ends: impl Fn(&Glyph) -> bool) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        let mut from = None;
        for (at, glyph) in self.glyphs.iter().enumerate() {
            if ends(glyph) {
                out.extend(from.take().map(|from| from..at));
            } else {
                from.get_or_insert(at);
            }
        }
        out.extend(from.map(|from| from..self.glyphs.len()));
        out
    }
}

impl Glyph {
    /// Whether nothing is drawn: whitespace, or the end of a row.
    fn blank(&self) -> bool {
        match self.sign {
            Sign::Char(c) => c.is_whitespace(),
            Sign::Space | Sign::Full(_) => true,
        }
    }

    fn ends_word(&self) -> bool {
        self.blank() || matches!(self.sign, Sign::Char(c) if ENDS.contains(&c))
    }
}

/// How a text may be looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Look {
    /// A word of a sentence: a path from the folder, or the end of one below it.
    Word,
    /// Inline code: the same, and a name alone (`src`) when it is right in the folder.
    Code,
    /// The path a tool was given: that one and no other.
    Exact,
}

/// The question whether something is there: the readings of one place on the screen, the likeliest first.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Ask {
    pub(crate) texts: Vec<String>,
    /// The first text with the words behind it, the longest first: a path with spaces that nothing marks as one.
    pub(crate) more: Vec<String>,
    pub(crate) look: Look,
}

/// A place on the screen that may name a path.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    pub(crate) ask: Ask,
    /// What each of the texts, then of `more`, covers of the flow.
    pub(crate) spans: Vec<Range<usize>>,
}

/// The place `path` names and the line behind it: `a.rs:42`, `a.rs:42:7`, `a.rs:42-60`, `a.rs#L42`, `a.rs#L42-L60`.
pub(crate) fn location(text: &str) -> (&str, Option<u32>) {
    let digits = |tail: &str| -> Option<u32> {
        let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        tail.get(..end)?.parse().ok()
    };
    if let Some((path, tail)) = text.rsplit_once("#L")
        && let Some(line) = digits(tail)
        && !path.is_empty()
        && tail.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | 'L' | 'C'))
    {
        return (path, Some(line.max(1)));
    }
    let head = text.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, ':' | '-'));
    let tail = text.get(head.len()..).unwrap_or_default();
    let Some((name, lines)) = tail.split_once(':') else {
        return (text, None);
    };
    match (digits(lines), text.get(..head.len() + name.len())) {
        (Some(line), Some(path)) if !path.is_empty() => (path, Some(line.max(1))),
        _ => (text, None),
    }
}

/// Whether `text` goes through a folder.
pub(crate) fn has_separator(text: &str) -> bool {
    text.contains(['/', '\\'])
}

/// Whether `text` begins a path of its own: at a root, a drive or the home folder.
fn rooted(text: &str) -> bool {
    text.starts_with(['/', '~', '\\']) || text.chars().nth(1) == Some(':')
}

/// Whether `text` ends like a file name: `main.rs`, `.gitignore`. Not `0.2.13`, not `etc.`.
fn has_extension(text: &str) -> bool {
    text.rsplit_once('.').is_some_and(|(stem, ending)| {
        (1..=10).contains(&ending.len())
            && ending.chars().all(|c| c.is_ascii_alphanumeric())
            && ending.chars().any(|c| c.is_ascii_alphabetic())
            && !stem.ends_with('.')
            && (!stem.is_empty() || ending.len() > 1)
    })
}

/// Whether `text` is written like a path. An address of the web is not one.
pub(crate) fn like_a_path(text: &str) -> bool {
    let path = location(text).0;
    path.len() <= LONGEST
        && !path.contains("://")
        && path.chars().any(char::is_alphanumeric)
        && (has_separator(path) || has_extension(path))
}

/// `range` without the punctuation around it: the brackets of the sentence, not those of the name (`app/(home)`).
fn trim(flow: &Flow, mut range: Range<usize>) -> Range<usize> {
    const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
    let count = |range: &Range<usize>, c: char| range.clone().filter(|&at| flow.char_at(at) == Some(c)).count();
    while !range.is_empty() {
        let first = flow.char_at(range.start).unwrap_or(' ');
        let last = flow.char_at(range.end - 1).unwrap_or(' ');
        // How many more of its brackets open than close.
        let open = |pair: &(char, char)| count(&range, pair.0) > count(&range, pair.1);
        let shut = |pair: &(char, char)| count(&range, pair.1) > count(&range, pair.0);
        let ends = last.is_whitespace()
            || matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '…' | '\'' | '’' | '*')
            || PAIRS.iter().any(|pair| pair.1 == last && shut(pair));
        let begins = first.is_whitespace()
            || matches!(first, ',' | ';' | ':' | '\'' | '‘' | '‚' | '„' | '@' | '*')
            || PAIRS
                .iter()
                .any(|pair| pair.0 == first && (last == pair.1 || open(pair)));
        if ends {
            range.end -= 1;
        } else if begins {
            range.start += 1;
        } else {
            break;
        }
    }
    range
}

/// The places of `flow` that may name a path, in reading order; of two that begin together the longer is first.
pub(crate) fn scan(flow: &Flow) -> Vec<Named> {
    let mut out = Vec::new();
    let mut taken = Vec::new();
    for run in flow.runs(Mark::Label) {
        label(flow, run, &mut out, &mut taken);
    }
    for run in flow.runs(Mark::Code) {
        code(flow, run, &mut out, &mut taken);
    }
    quoted(flow, &mut out);
    words(flow, &taken, &mut out);
    out.sort_by_key(|named| {
        let first = named.spans.first().cloned().unwrap_or_default();
        (first.start, std::cmp::Reverse(first.end))
    });
    out
}

/// The words of a markdown link to a file lead to that file. Those of a link to the web are no path, whatever they say.
fn label(flow: &Flow, run: Range<usize>, out: &mut Vec<Named>, taken: &mut Vec<Range<usize>>) {
    let address = flow
        .runs(Mark::Address)
        .into_iter()
        .find(|address| (run.end..run.end + 2).contains(&address.start));
    // Without an address of its own the text is the address: a word like any other.
    let Some(address) = address else {
        return;
    };
    let text = flow.text(address.clone(), Gap::Likely);
    let text = text.trim();
    let text = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')).unwrap_or(text);
    taken.push(run.clone());
    if like_a_path(text) {
        let ask = Ask {
            texts: vec![text.replace("%20", " ")],
            more: Vec::new(),
            look: Look::Word,
        };
        out.push(Named { ask, spans: vec![run] });
    } else {
        taken.push(address);
    }
}

/// A code span is a name as a whole, spaces included.
fn code(flow: &Flow, run: Range<usize>, out: &mut Vec<Named>, taken: &mut Vec<Range<usize>>) {
    let one_word = !flow.glyphs[run.clone()].iter().any(Glyph::blank);
    let text = flow.text(run.clone(), Gap::Likely);
    if text.len() > LONGEST || !text.chars().any(char::is_alphanumeric) || text.contains("://") {
        return;
    }
    if one_word {
        taken.push(run.clone());
    } else if !like_a_path(&text) {
        return;
    }
    out.push(whole(flow, run, Look::Code));
}

/// A text whose two ends are known: with the ends of its full rows read both ways.
fn whole(flow: &Flow, range: Range<usize>, look: Look) -> Named {
    let mut texts = vec![
        flow.text(range.clone(), Gap::Likely),
        flow.text(range.clone(), Gap::Unlikely),
    ];
    texts.dedup();
    Named {
        spans: vec![range; texts.len()],
        ask: Ask {
            texts,
            more: Vec::new(),
            look,
        },
    }
}

/// Text in quotes with a space in it.
fn quoted(flow: &Flow, out: &mut Vec<Named>) {
    let mut at = 0;
    while at < flow.glyphs.len() {
        let close = match flow.char_at(at) {
            Some('"') => '"',
            Some('“') => '”',
            Some('«') => '»',
            _ => {
                at += 1;
                continue;
            }
        };
        let from = at + 1;
        at = from;
        let mut within = from..flow.glyphs.len().min(from + QUOTED);
        let Some(end) = within.find(|&at| flow.char_at(at) == Some(close)) else {
            continue;
        };
        let range = from..end;
        let text = flow.text(range.clone(), Gap::Likely);
        if text.contains(' ') && like_a_path(&text) {
            out.push(whole(flow, range, Look::Word));
            at = end + 1;
        }
    }
}

/// The words outside the ranges `taken`, each with the readings a break in it or a space behind it allows.
fn words(flow: &Flow, taken: &[Range<usize>], out: &mut Vec<Named>) {
    let words = flow.pieces(Glyph::ends_word);
    let next = |at: usize| words.get(at + 1).cloned();
    // The word goes on in the next one: only a full row's end is between them.
    let goes_on = |at: usize| {
        next(at).is_some_and(|next| {
            next.start == words[at].end + 1 && matches!(flow.glyphs[words[at].end].sign, Sign::Full(_))
        })
    };
    for (at, word) in words.iter().enumerate() {
        if taken.iter().any(|range| range.contains(&word.start)) {
            continue;
        }
        let mut end = at;
        while goes_on(end) {
            end += 1;
        }
        let mut spans = vec![trim(flow, word.start..words[end].end), trim(flow, word.clone())];
        spans.dedup();
        spans.retain(|span| like_a_path(&flow.text(span.clone(), Gap::Joined)));
        let texts: Vec<String> = spans.iter().map(|span| flow.text(span.clone(), Gap::Joined)).collect();
        if texts.is_empty() {
            continue;
        }
        let longer = if has_separator(&texts[0]) {
            with_spaces(flow, &words[at..])
        } else {
            Vec::new()
        };
        let more = longer.iter().map(|span| flow.text(span.clone(), Gap::Likely)).collect();
        spans.extend(longer);
        out.push(Named {
            ask: Ask {
                texts,
                more,
                look: Look::Word,
            },
            spans,
        });
    }
}

/// The first of `words` with one, two, … of the words behind it, the longest first: as far as the sentence may be a name.
fn with_spaces(flow: &Flow, words: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for pair in words.windows(2).take(MORE_WORDS) {
        let (word, next) = (&pair[0], &pair[1]);
        let ended = flow
            .char_at(word.end - 1)
            .is_some_and(|c| matches!(c, ',' | ';' | ':' | '!' | '?' | ')'));
        let only_blanks = flow.glyphs[word.end..next.start].iter().all(Glyph::blank);
        let another = rooted(&flow.text(next.clone(), Gap::Joined));
        if ended || !only_blanks || another {
            break;
        }
        out.push(trim(flow, words[0].start..next.end));
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests;
