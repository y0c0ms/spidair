//! Finds text in a stored result for `get_search_content`: exact or case-insensitive substrings, or a fuzzy word match.
//! Positions are char indexes, so a match never splits a character.
//!
//! One excerpt per match, [`CONTEXT`] chars on each side of it, one numbered section each: nearby matches used to share
//! one merged excerpt, which read as a single blob in which several hits were buried.
//!
//! Fuzzy follows Node's `findContent`, without diacritic folding. The text is split into paragraphs (runs of lines
//! with no blank line between them). A query word occurs in a paragraph when one of its words is within 0 edits (under
//! 5 chars), 1 edit (5 to 8 chars) or 2 edits (9 or more chars). A paragraph matches when at least 60% of the query
//! words occur (all of them for a one-word query). The match is the paragraph's first word that matches a query word.
//! Case is folded in both case-insensitive and fuzzy mode.

use serde::Deserialize;
use strsim::generic_levenshtein;

/// Chars of context shown on each side of a match.
const CONTEXT: usize = 150;
/// The excerpts of one find stop before the output passes this many bytes (plus a short notice).
const MAX_OUTPUT_BYTES: usize = 20_000;
/// Room kept for the "Showing N of M matches" notice.
const NOTICE_BYTES: usize = 64;
/// One excerpt shows at most this many chars: a hit of a very long find text is cut there, and the rest of its
/// matches are counted as not shown.
const MAX_EXCERPT_CHARS: usize = 1_000;

/// How the query text is compared with the stored text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mode {
    /// The exact characters.
    Exact,
    /// The same characters, ignoring case (default).
    #[default]
    CaseInsensitive,
    /// Words that are close to the query words, per paragraph.
    Fuzzy,
}

impl Mode {
    /// The name used in the output and in details.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::CaseInsensitive => "case-insensitive",
            Self::Fuzzy => "fuzzy",
        }
    }
}

/// The find result: the text for the model, and the number of matches for each query, in query order.
#[derive(Debug)]
pub(crate) struct Found {
    /// The excerpts and notices.
    pub text: String,
    /// Matches per query.
    pub counts: Vec<usize>,
}

/// One match as (start, end, query index), a char range. Sorting puts the matches in text order.
type Match = (usize, usize, usize);

/// Finds `queries` in `text`. Queries are non-empty; the caller has checked them.
pub(crate) fn find(text: &str, queries: &[String], mode: Mode) -> Found {
    let chars: Vec<char> = text.chars().collect();
    let folded: Vec<char> = chars.iter().map(|&c| fold(c)).collect();
    let mut matches: Vec<Match> = Vec::new();
    let mut counts = Vec::with_capacity(queries.len());
    for (query, text) in queries.iter().enumerate() {
        let found = match mode {
            Mode::Exact => substring_matches(&chars, &text.chars().collect::<Vec<_>>()),
            Mode::CaseInsensitive => substring_matches(&folded, &text.chars().map(fold).collect::<Vec<_>>()),
            Mode::Fuzzy => fuzzy_matches(&folded, text),
        };
        counts.push(found.len());
        matches.extend(found.into_iter().map(|(start, end)| (start, end, query)));
    }
    matches.sort_unstable();
    let text = render(&chars, &matches, queries, mode, &counts);
    Found { text, counts }
}

/// Lowercase of `c` when that is one char, else `c` itself.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    lower.next().filter(|_| lower.next().is_none()).unwrap_or(c)
}

/// Non-overlapping occurrences of `needle` in `hay`, as char ranges.
fn substring_matches(hay: &[char], needle: &[char]) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(i) = hay[at..].windows(needle.len()).position(|w| w == needle) {
        found.push((at + i, at + i + needle.len()));
        at += i + needle.len();
    }
    found
}

/// The first matching word of each paragraph that has enough matching query words. `folded` is the folded text.
fn fuzzy_matches(folded: &[char], query: &str) -> Vec<(usize, usize)> {
    let query: Vec<char> = query.chars().map(fold).collect();
    let words: Vec<&[char]> = word_spans(&query, 0).into_iter().map(|(a, b)| &query[a..b]).collect();
    let required = (words.len() * 3).div_ceil(5);
    paragraphs(folded)
        .into_iter()
        .filter_map(|(start, end)| {
            let spans = word_spans(&folded[start..end], start);
            let matched = words
                .iter()
                .filter(|w| spans.iter().any(|&s| near(w, &folded[s.0..s.1])))
                .count();
            (matched >= required).then_some(())?;
            spans
                .into_iter()
                .find(|&s| words.iter().any(|w| near(w, &folded[s.0..s.1])))
        })
        .collect()
}

/// Char ranges of the paragraphs: a paragraph ends at a blank line.
fn paragraphs(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\n' && chars.get(i + 1) == Some(&'\n') {
            out.push((start, i));
            while chars.get(i) == Some(&'\n') {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    out.push((start, chars.len()));
    out
}

/// Char ranges of the words (letters and digits runs), shifted by `base`.
fn word_spans(chars: &[char], base: usize) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut at = base;
    for run in chars.chunk_by(|a, b| a.is_alphanumeric() == b.is_alphanumeric()) {
        spans.extend(run[0].is_alphanumeric().then_some((at, at + run.len())));
        at += run.len();
    }
    spans
}

/// Whether `word` and `other` are within the edit distance allowed for a word of `word`'s length.
fn near(word: &[char], other: &[char]) -> bool {
    // 0 edits under 5 chars, 1 for 5 to 8 chars, 2 for 9 or more.
    let max = usize::from(word.len() >= 5) + usize::from(word.len() >= 9);
    generic_levenshtein(&word.to_vec(), &other.to_vec()) <= max
}

/// One excerpt per match (the matches are sorted by start): its char range, and the match it belongs to.
fn excerpts(len: usize, matches: &[Match]) -> Vec<(usize, usize, usize)> {
    matches
        .iter()
        .enumerate()
        .map(|(index, &(start, end, _))| (start.saturating_sub(CONTEXT), (end + CONTEXT).min(len), index))
        .collect()
}

/// The heading, the numbered excerpts that fit, and notices for queries without matches and for cut matches.
fn render(chars: &[char], matches: &[Match], queries: &[String], mode: Mode, counts: &[usize]) -> String {
    let found = match matches.len() {
        0 => "no matches".to_owned(),
        n => format!("{n} matches"),
    };
    let heading = format!("Text matches ({}): {found}.", mode.name());
    let missing: Vec<String> = queries
        .iter()
        .zip(counts)
        .filter(|(_, n)| **n == 0)
        .map(|(q, _)| format!("\"{q}\""))
        .collect();
    let missing = (!missing.is_empty()).then(|| format!("No matches for: {}.", missing.join(", ")));
    let budget =
        MAX_OUTPUT_BYTES.saturating_sub(heading.len() + missing.as_ref().map_or(0, String::len) + NOTICE_BYTES);
    let mut parts = vec![heading];
    let (mut used, mut shown) = (0, 0);
    for (number, (a, b, index)) in excerpts(chars.len(), matches).into_iter().enumerate() {
        let end = b.min(a + MAX_EXCERPT_CHARS);
        let section = format!(
            "{}. {}\n{}",
            number + 1,
            label(&matches[index], queries),
            snippet(chars, a, end)
        );
        if used + section.len() > budget {
            break;
        }
        used += section.len();
        shown += 1;
        parts.push(section);
    }
    parts.extend(missing);
    if shown < matches.len() {
        parts.push(format!("Showing {shown} of {} matches.", matches.len()));
    }
    parts.join("\n\n")
}

/// The heading of an excerpt: the query that its one match answers.
fn label(found: &Match, queries: &[String]) -> String {
    format!("\"{}\"", queries[found.2])
}

/// The chars `a..b` with whitespace runs collapsed, and an ellipsis where the text goes on.
fn snippet(chars: &[char], a: usize, b: usize) -> String {
    let body = chars[a..b].iter().collect::<String>();
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let before = if a > 0 { "…" } else { "" };
    let after = if b < chars.len() { "…" } else { "" };
    format!("{before}{body}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    const TEXT: &str = "Alpha beta.\n\nThe Parser reads tokens.\nIt is fast.\n\nGamma delta, parsers too.";

    #[test]
    fn exact_is_case_sensitive() {
        assert_eq!(find(TEXT, &q(&["Parser"]), Mode::Exact).counts, [1]);
        // "parsers" in the last paragraph is lowercase, so only it matches "parser" exactly.
        assert_eq!(find(TEXT, &q(&["parser"]), Mode::Exact).counts, [1]);
        let found = find(TEXT, &q(&["PARSER"]), Mode::Exact);
        assert_eq!(found.counts, [0]);
        assert!(found.text.ends_with("No matches for: \"PARSER\"."), "{}", found.text);
    }

    #[test]
    fn case_insensitive_finds_every_occurrence_in_order() {
        let found = find(TEXT, &q(&["parser"]), Mode::CaseInsensitive);
        assert_eq!(found.counts, [2]);
        assert!(
            found.text.starts_with("Text matches (case-insensitive): 2 matches."),
            "{}",
            found.text
        );
        // One excerpt per match, each with its own heading and about ±150 chars around the hit.
        assert_eq!(found.text.matches("\"parser\"\n").count(), 2, "{}", found.text);
        assert!(
            found
                .text
                .contains("1. \"parser\"\nAlpha beta. The Parser reads tokens."),
            "{}",
            found.text
        );
        assert!(
            found.text.contains("2. \"parser\"\n"),
            "the second hit starts its own excerpt: {}",
            found.text
        );
    }

    #[test]
    fn fuzzy_matches_close_words_per_paragraph() {
        // "tokenz" is one edit from "tokens"; "parse" is within 1 edit of "parser" (5 chars -> 1 edit allowed).
        let found = find(TEXT, &q(&["tokenz"]), Mode::Fuzzy);
        assert_eq!(found.counts, [1]);
        let found = find(TEXT, &q(&["prsr"]), Mode::Fuzzy);
        assert_eq!(found.counts, [0], "4-char word allows no edit");
        // "parsers" is 2 edits from "parse", so only the first paragraph matches.
        assert_eq!(find(TEXT, &q(&["parse"]), Mode::Fuzzy).counts, [1]);
    }

    #[test]
    fn fuzzy_needs_most_words_of_a_multi_word_query() {
        let found = find(TEXT, &q(&["reads tokens zebra"]), Mode::Fuzzy);
        assert_eq!(found.counts, [1], "2 of 3 words is at least 60%");
        let found = find(TEXT, &q(&["reads gamma nothing zebra"]), Mode::Fuzzy);
        assert_eq!(found.counts, [0], "2 of 4 words is under 60%");
        assert_eq!(find(TEXT, &q(&["!!!"]), Mode::Fuzzy).counts, [0]);
    }

    #[test]
    fn several_queries_are_grouped_and_missing_ones_reported() {
        let found = find(TEXT, &q(&["Gamma", "nothing", "Alpha"]), Mode::Exact);
        assert_eq!(found.counts, [1, 0, 1]);
        assert!(found.text.contains("1. \"Alpha\"\n"), "{}", found.text);
        assert!(found.text.contains("No matches for: \"nothing\"."), "{}", found.text);
    }

    #[test]
    fn each_match_gets_its_own_excerpt_of_about_150_chars_a_side() {
        // Two hits 400 chars apart used to merge into one 700-char blob; each now has its own section.
        let text = format!(
            "{}needle{}needle{}",
            "a ".repeat(300),
            " b".repeat(100),
            "c".repeat(900)
        );
        let found = find(&text, &q(&["needle"]), Mode::Exact);
        assert_eq!(found.counts, [2]);
        assert_eq!(found.text.matches("\"needle\"\n").count(), 2, "{}", found.text);
        assert!(found.text.contains("\n1. \"needle\"\n"), "{}", found.text);
        assert!(found.text.contains("\n2. \"needle\"\n"), "{}", found.text);
        // Each section is about the hit plus 150 chars of context on each side, not the two hits together.
        for section in found
            .text
            .split("\n\n")
            .filter(|s| s.starts_with("1. ") || s.starts_with("2. "))
        {
            let body = section.split_once('\n').map_or("", |(_, rest)| rest);
            let chars = body.chars().count();
            assert!((300..=310).contains(&chars), "{chars} chars in one excerpt: {section}");
        }
        assert!(found.text.contains("…"), "{}", found.text);
    }

    #[test]
    fn output_is_bounded_and_says_what_it_left_out() {
        let text = "hit ".repeat(20_000);
        let found = find(&text, &q(&["hit"]), Mode::Exact);
        assert_eq!(found.counts, [20_000]);
        assert!(
            found.text.len() <= MAX_OUTPUT_BYTES + NOTICE_BYTES,
            "{}",
            found.text.len()
        );
        // One section per hit until the budget runs out; the rest is counted as not shown.
        assert!(found.text.contains("\n1. \"hit\"\n"), "{}", found.text);
        assert!(
            found.text.ends_with(" matches.") && found.text.contains("Showing "),
            "{}",
            found.text
        );
    }

    #[test]
    fn empty_needle_and_empty_text_match_nothing() {
        assert_eq!(substring_matches(&['a'], &[]), Vec::<(usize, usize)>::new());
        assert_eq!(find("", &q(&["x"]), Mode::Exact).counts, [0]);
        assert_eq!(find("", &q(&["x"]), Mode::Fuzzy).counts, [0]);
    }

    #[test]
    fn near_allows_edits_by_length() {
        let chars = |s: &str| s.chars().collect::<Vec<char>>();
        assert!(near(&chars("abcdefghi"), &chars("abcdefgxy")));
        assert!(!near(&chars("abcdefghi"), &chars("abcdexyzw")));
        assert!(near(&chars("hello"), &chars("hallo")));
        assert!(!near(&chars("hell"), &chars("hall")));
        assert!(!near(&chars("hello"), &chars("he")));
        assert!(!near(&chars("hello"), &chars("halla")), "5 chars allow one edit");
        assert!(!near(&chars("abcdefgh"), &chars("abcdefxy")), "8 chars allow one edit");
        assert!(
            !near(&chars("abcdefghi"), &chars("abcdefxyz")),
            "9 chars allow two edits"
        );
    }

    #[test]
    fn fold_lowercases_single_chars_only() {
        assert_eq!(fold('Ä'), 'ä');
        assert_eq!(fold('İ'), 'İ');
    }
}
