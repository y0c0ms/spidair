//! The text the edit tool's fuzzy match compares (Pi's `normalizeForFuzzyMatch`: NFKC, line ends trimmed, smart quotes,
//! dashes and unicode spaces made plain), with the way back: what matched in it is replaced in the original, and nothing
//! beside it changes.

use std::ops::Range;

use unicode_normalization::UnicodeNormalization;

/// The normalised form of a text, and where each part of it comes from.
#[derive(Debug, Default)]
pub(crate) struct Fuzzy {
    pub(crate) text: String,
    pieces: Vec<Piece>,
    /// The length of the original.
    original: usize,
}

/// A part of the normalised text and the part of the original it was made from.
#[derive(Debug)]
struct Piece {
    text: Range<usize>,
    original: Range<usize>,
    /// Both are the same bytes, so a position inside one is a position inside the other. Any other piece is taken whole.
    same: bool,
}

impl Fuzzy {
    pub(crate) fn of(original: &str) -> Self {
        let mut out = Self::default();
        for line in original.split_inclusive('\n') {
            let kept = line.trim_end();
            for part in parts(kept) {
                out.push(part, &normalized(part));
            }
            let end = line.strip_suffix('\n').unwrap_or(line);
            out.push(&end[kept.len()..], "");
            out.push(&line[end.len()..], &line[end.len()..]);
        }
        out
    }

    /// Adds the next part of the original as `text`.
    fn push(&mut self, part: &str, text: &str) {
        let (from, at) = (self.original, self.text.len());
        self.original += part.len();
        self.text.push_str(text);
        let same = part == text;
        match self.pieces.last_mut() {
            Some(last) if same && last.same => {
                last.original.end = self.original;
                last.text.end = self.text.len();
            }
            _ => self.pieces.push(Piece {
                text: at..self.text.len(),
                original: from..self.original,
                same,
            }),
        }
    }

    /// Where `old`, normalised too, is in the original: every place, in order. A place that begins or ends inside a character
    /// (the `2` of `½`) is none.
    pub(crate) fn find_all(&self, old: &str) -> Vec<Range<usize>> {
        let wanted = Self::of(old).text;
        if wanted.is_empty() {
            return Vec::new();
        }
        // The spaces `old` ends with were trimmed like those at the end of a line, so that is where they have to be: `"foo "`
        // is no part of `foobar`.
        let to_line_end = !wanted.ends_with('\n') && old.ends_with(char::is_whitespace);
        self.text
            .match_indices(&wanted)
            .filter_map(|(at, _)| {
                let end = at + wanted.len();
                if to_line_end {
                    let line_ends = self.text[end..].is_empty() || self.text[end..].starts_with('\n');
                    return line_ends.then_some(self.begin(at)?..self.begin(end)?);
                }
                Some(self.begin(at)?..self.end(end)?)
            })
            .collect()
    }

    /// The place in the original where what stands at `at` begins: behind anything that was left out there.
    fn begin(&self, at: usize) -> Option<usize> {
        let next = self.pieces.partition_point(|piece| piece.text.start <= at);
        let piece = self.pieces.get(next.checked_sub(1)?)?;
        if at == piece.text.end {
            return Some(piece.original.end);
        }
        piece.inside(at)
    }

    /// The place in the original where what stands before `at` ends: before anything that was left out there.
    fn end(&self, at: usize) -> Option<usize> {
        let piece = self
            .pieces
            .get(self.pieces.partition_point(|piece| piece.text.end < at))?;
        if at == piece.text.end {
            return Some(piece.original.end);
        }
        piece.inside(at)
    }
}

impl Piece {
    fn inside(&self, at: usize) -> Option<usize> {
        let offset = at - self.text.start;
        (self.same || offset == 0).then_some(self.original.start + offset)
    }
}

/// `line` in the smallest parts that normalise on their own: a letter with the accents behind it is one part.
fn parts(line: &str) -> impl Iterator<Item = &str> {
    let mut rest = line;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let mut end = first.len_utf8();
        for c in rest[end..].chars() {
            let next = end + c.len_utf8();
            let joins = !c.is_ascii() && {
                let apart: String = rest[..end].nfkc().chain(rest[end..next].nfkc()).collect();
                !rest[..next].nfkc().eq(apart.chars())
            };
            if !joins {
                break;
            }
            end = next;
        }
        let (part, after) = rest.split_at(end);
        rest = after;
        Some(part)
    })
}

fn normalized(part: &str) -> String {
    part.nfkc()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'t>(text: &'t str, old: &str) -> Vec<&'t str> {
        Fuzzy::of(text).find_all(old).into_iter().map(|at| &text[at]).collect()
    }

    #[test]
    fn the_text_is_normalised_as_pi_does() {
        let text = "\u{201C}a\u{201D}\u{00A0}\u{2014} \u{FB01}x  \n\t\nr\u{b2} e\u{301} \u{2019}\u{3000}";
        assert_eq!(Fuzzy::of(text).text, "\"a\" - fix\n\nr2 \u{e9} '");
        assert_eq!(Fuzzy::of("").text, "");
    }

    /// One entry for each character would be many times the size of a large file.
    #[test]
    fn plain_text_is_one_piece() {
        assert_eq!(Fuzzy::of("fn a() {}\n\nfn b() {}\n").pieces.len(), 1);
        assert_eq!(Fuzzy::of("say \u{2018}hi\u{2019} to b").pieces.len(), 5);
    }

    #[test]
    fn what_matched_is_found_in_the_original() {
        let text = "area = r\u{b2} \u{2014} total  \nnext \u{2018}q\u{2019}";
        assert_eq!(found(text, "- total"), ["\u{2014} total"]);
        assert_eq!(found(text, "r2 -"), ["r\u{b2} \u{2014}"]);
        assert_eq!(found(text, "total\nnext 'q'"), ["total  \nnext \u{2018}q\u{2019}"]);
        assert_eq!(
            found(text, "\nnext"),
            ["\nnext"],
            "the spaces before the line break stay"
        );
        assert_eq!(found(text, "total\n"), ["total  \n"]);
        assert_eq!(found(text, "a"), ["a", "a", "a"], "every place");
        assert_eq!(found(text, "nowhere"), [""; 0]);
    }

    #[test]
    fn a_match_that_cuts_a_character_is_none() {
        // `½` is `1⁄2` in the normalised text, `ﬁ` is `fi`.
        assert_eq!(found("x\u{bd}y", "2y"), [""; 0]);
        assert_eq!(found("x\u{bd}y", "x1"), [""; 0]);
        assert_eq!(found("x\u{bd}y", "x1\u{2044}2"), ["x\u{bd}"]);
        assert_eq!(found("x\u{bd}y", "1\u{2044}2y"), ["\u{bd}y"]);
        assert_eq!(found("\u{FB01}", "i"), [""; 0]);
        // An accent of its own belongs to its letter, whichever way the text writes it.
        assert_eq!(found("the\u{301} x", "th\u{e9}"), ["the\u{301}"]);
        assert_eq!(found("the\u{301} x", "the"), [""; 0]);
        assert_eq!(found("e\u{301}\u{302}\u{4e2d}\u{6587}", "\u{4e2d}"), ["\u{4e2d}"]);
    }

    #[test]
    fn spaces_at_the_end_of_the_wanted_text_stand_for_the_end_of_a_line() {
        assert_eq!(found("foobar = 1", "foo "), [""; 0]);
        assert_eq!(found("foo\nfoo bar", "foo "), ["foo"]);
        assert_eq!(
            found("a foo\u{a0}\u{a0}\nb", "foo "),
            ["foo\u{a0}\u{a0}"],
            "with the spaces that are there"
        );
        assert_eq!(
            found("a \u{2013} foo", "- foo  "),
            ["\u{2013} foo"],
            "the end of the text"
        );
        assert_eq!(found("a  \nb", "a\n"), ["a  \n"], "a line break is no space");
        assert_eq!(found("a b", "  "), [""; 0], "nothing is left of it");
    }
}
