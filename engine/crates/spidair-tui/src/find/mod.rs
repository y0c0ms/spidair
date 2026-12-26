//! The find bar: Chrome's find, over the agent transcript or the open file of the edit view.
//!
//! [`Query`] is the matching: plain text, no regex. It is case-insensitive until the query itself has an uppercase
//! letter, which makes it case-sensitive (smart case), so `error` finds `Error` and `HTTP` finds only `HTTP`.
//!
//! [`Bar`] is the row: the search icon, the query field, the counter (`1/25`, `0/0`, or `no matches`), the `^` and `v`
//! steps and `Done`. It holds the query and the caret; the counting and the jump to a match belong to the view being
//! searched ([`crate::transcript::Transcript::find`], [`crate::panel::edit::EditView::find`]), and the app
//! ([`crate::app::App::open_find`]) routes the keys and the clicks to whichever of the two has the focus.

mod bar;

use crate::text::slice_or_empty;
use std::ops::Range;

pub use self::bar::{Bar, Button};

/// What to look for. See the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    text: String,
    /// The text, one `char` per element, so a match walks it without re-decoding.
    needle: Vec<char>,
    /// Case matters: the query has an uppercase letter.
    case: bool,
}

impl Query {
    /// The query `text`; `None` when there is nothing to look for (an empty query matches nothing, and empties would
    /// match everywhere).
    pub fn new(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        Some(Self {
            text: text.to_owned(),
            needle: text.chars().collect(),
            case: text.chars().any(char::is_uppercase),
        })
    }

    /// The query as it was typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether case matters (the query has an uppercase letter).
    pub fn case_sensitive(&self) -> bool {
        self.case
    }

    /// Every non-overlapping occurrence of the query in `hay`, left to right, as byte ranges of `hay`.
    pub fn hits<'a>(&'a self, hay: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        let case = self.case;
        let mut from = 0;
        std::iter::from_fn(move || {
            let hit = self.find_from(hay, from, case)?;
            from = hit.end.max(hit.start + 1);
            Some(hit)
        })
    }

    /// How many occurrences `hay` has.
    pub fn count(&self, hay: &str) -> usize {
        self.hits(hay).count()
    }

    /// The first occurrence that starts at or after byte `from`.
    fn find_from(&self, hay: &str, from: usize, case: bool) -> Option<Range<usize>> {
        let first = *self.needle.first()?;
        let rest = hay.get(from..)?;
        for (off, c) in rest.char_indices() {
            if !same(c, first, case) {
                continue;
            }
            let at = from + off;
            if let Some(end) = self.match_at(slice_or_empty(hay, at..), case) {
                return Some(at..at + end);
            }
        }
        None
    }

    /// The byte length of the query at the very start of `hay`, when it is there.
    fn match_at(&self, hay: &str, case: bool) -> Option<usize> {
        let mut chars = hay.char_indices();
        let mut end = 0;
        for &want in &self.needle {
            let (off, c) = chars.next()?;
            if !same(c, want, case) {
                return None;
            }
            end = off + c.len_utf8();
        }
        Some(end)
    }
}

/// Whether `a` reads as `b`: the same character, or the same one folded when case does not matter.
fn same(a: char, b: char, case: bool) -> bool {
    a == b || (!case && lower(a) == lower(b))
}

/// `c` in lowercase when it has a one-character lowercase; a character whose lowercase is longer (`İ`) stays as it is,
/// which keeps the byte offsets of a match the offsets of the text.
fn lower(c: char) -> char {
    let mut lower = c.to_lowercase();
    let first = lower.next().unwrap_or(c);
    if lower.next().is_some() { c } else { first }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> Query {
        Query::new(text).expect("a query")
    }

    fn hits(text: &str, hay: &str) -> Vec<(usize, String)> {
        query(text)
            .hits(hay)
            .map(|r| (r.start, slice_or_empty(hay, r).to_owned()))
            .collect()
    }

    #[test]
    fn an_empty_query_finds_nothing_and_is_no_query() {
        assert_eq!(Query::new(""), None);
        assert_eq!(query("a").count(""), 0);
    }

    /// Smart case: a lowercase query finds every case, a query with an uppercase letter finds only that case.
    #[test]
    fn smart_case() {
        let hay = "Error: error ERROR error";
        assert_eq!(hits("error", hay).len(), 4);
        assert_eq!(hits("Error", hay), [(0, "Error".to_owned())]);
        assert_eq!(hits("ERROR", hay), [(13, "ERROR".to_owned())]);
        assert!(!query("error").case_sensitive());
        assert!(query("Error").case_sensitive());
        assert!(query("eRRor").case_sensitive());
    }

    /// Matches do not overlap and are found left to right, in byte offsets of the haystack.
    #[test]
    fn hits_do_not_overlap_and_carry_byte_offsets() {
        assert_eq!(hits("aa", "aaaaa"), [(0, "aa".to_owned()), (2, "aa".to_owned())]);
        assert_eq!(hits("héllo", "héllo"), [(0, "héllo".to_owned())]);
        assert_eq!(
            hits("é", "un café, un thé"),
            [(6, "é".to_owned()), (15, "é".to_owned())]
        );
    }

    /// Case folding keeps the offsets of the text, even where the lowercase is a different character.
    #[test]
    fn folding_is_per_character() {
        assert_eq!(hits("ÄPFEL", "äpfel ÄPFEL"), [(7, "ÄPFEL".to_owned())]);
        assert_eq!(query("äpfel").count("Äpfel"), 1);
        assert_eq!(query("i").count("İi"), 1);
    }

    #[test]
    fn the_query_reads_back_as_typed() {
        assert_eq!(query("Ünïcode").text(), "Ünïcode");
    }
}
