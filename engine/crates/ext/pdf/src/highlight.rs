//! Highlights of the PDF tab: text lines of one page, picked with the keyboard (`V` anchors, `j`/`k` extend) or with the mouse
//! (a drag over the lines' boxes), with the references the agent gets (`p2.t14–t16`), the text they quote, and an optional
//! note. The quoted text is the anchor: when
//! the file changes, a highlight is found again by its quote ([`reanchor`]).
//!
//! Pages and lines are numbered from 1 in the references, as `TermPDF`'s layout pack numbers them: `p2` is the second page,
//! `t14` its fourteenth text line (the non-empty lines of the page's extracted text).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spidair_pdf::annot::{Annot, Shape};
use spidair_types::settings_file::{self, FileKind};

/// The most of a quote the agent gets, in characters; a longer one is cut with an ellipsis.
pub const QUOTE_CHARS: usize = 300;
/// The longest run of lines an old notes file is read with: more than a page has, and little enough for memory.
const MAX_RUN_LINES: usize = 10_000;

/// One highlight: the lines of page `page` (0-based) that `lines` names (0-based, ascending), the text they quote and an
/// optional note. The lines are a run when the keyboard picked them, or any set the mouse's drag covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "HighlightFile")]
pub struct Highlight {
    /// The page, from 0.
    pub page: usize,
    /// The lines on the page, from 0, ascending.
    pub lines: Vec<usize>,
    /// The quoted text, lines joined by spaces.
    pub quote: String,
    /// The note, when one was made (empty until the note text is typed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Who made it: [`AGENT`] for the agent's `document` tool, `None` for the operator. The agent lists and removes only its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Its colour, `[r, g, b]`; `None` is the colour of its author (yellow for the operator, [`AGENT_COLOUR`] for the agent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
}

/// The author name of the agent's highlights.
pub const AGENT: &str = "agent";
/// The colour of the agent's highlights when it names none: a blue, apart from the operator's yellow.
pub const AGENT_COLOUR: [u8; 3] = [64, 156, 255];
/// The operator's highlight colour.
pub const OPERATOR_COLOUR: [u8; 3] = [255, 214, 0];

impl Highlight {
    /// Whether the agent made it.
    #[must_use]
    pub fn by_agent(&self) -> bool {
        self.by.as_deref() == Some(AGENT)
    }

    /// The colour it is drawn in.
    #[must_use]
    pub fn colour(&self) -> [u8; 3] {
        self.color
            .unwrap_or(if self.by_agent() { AGENT_COLOUR } else { OPERATOR_COLOUR })
    }
}

/// A highlight as the sidecar wrote it: the keyboard's run as `first` and `last` (before mouse selections), or the `lines`.
#[derive(Deserialize)]
struct HighlightFile {
    page: usize,
    #[serde(default)]
    first: Option<usize>,
    #[serde(default)]
    last: Option<usize>,
    #[serde(default)]
    lines: Option<Vec<usize>>,
    quote: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    color: Option<[u8; 3]>,
}

impl From<HighlightFile> for Highlight {
    fn from(file: HighlightFile) -> Self {
        let lines = match (file.lines, file.first, file.last) {
            (Some(lines), _, _) => lines,
            (None, Some(first), Some(last)) => {
                (first..=last.clamp(first, first.saturating_add(MAX_RUN_LINES - 1))).collect()
            }
            (None, _, _) => Vec::new(),
        };
        Self {
            page: file.page,
            lines,
            quote: file.quote,
            note: file.note,
            by: file.by,
            color: file.color,
        }
    }
}

/// The reference of a set of lines: `p2.t14` for one line, `p2.t14–t16` for a run, `p2.t2–t3, t5` for runs with gaps
/// (page first, then the lines). Empty for no lines.
#[must_use]
pub fn lines_ref(page: usize, lines: &[usize]) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &line in lines {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == line => *last = line,
            _ => runs.push((line, line)),
        }
    }
    if runs.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = runs
        .iter()
        .map(|&(first, last)| {
            if first == last {
                format!("t{}", first + 1)
            } else {
                format!("t{}–t{}", first + 1, last + 1)
            }
        })
        .collect();
    format!("p{}.{}", page + 1, parts.join(", "))
}

/// The normalized form a quote and a line are compared in: words separated by one space, lower case.
#[must_use]
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The quote of the lines `picked` of `lines`, joined by spaces. Lines out of range are left out.
#[must_use]
pub fn quote(lines: &[String], picked: &[usize]) -> String {
    picked
        .iter()
        .filter_map(|&line| lines.get(line))
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Finds `quote` in the page's `lines` again, as the (first, last) line indexes that hold it, `None` when it is not on the
/// page. The comparison ignores case and the spacing between words; a quote that spans lines matches across them. A quote
/// that is on the page more than once is the one nearest to the line `was`, where it started before.
#[must_use]
pub fn reanchor(lines: &[String], quote: &str, was: usize) -> Option<(usize, usize)> {
    let needle = normalize(quote);
    if needle.is_empty() {
        return None;
    }
    let mut joined = String::new();
    let mut starts = Vec::with_capacity(lines.len());
    for line in lines {
        starts.push(joined.len());
        joined.push_str(&normalize(line));
        joined.push(' ');
    }
    let line_of = |byte: usize| starts.partition_point(|&s| s <= byte).saturating_sub(1);
    let (first, at) = joined
        .match_indices(&needle)
        .map(|(at, _)| (line_of(at), at))
        .min_by_key(|(line, _)| line.abs_diff(was))?;
    // The byte after the quote is still on its last line: each line ends with a space.
    Some((first, line_of(at + needle.len())))
}

/// Finds `text` in a page's `lines` from line `from` on, as the (first, last) lines that hold it: see [`find_span`].
#[must_use]
pub fn find(lines: &[String], text: &str, from: usize) -> Option<(usize, usize)> {
    find_span(lines, text, from).map(|span| (span.first, span.last))
}

/// The words of a text on a page: from the character `start` of line `first` up to, not with, the character `end` of line
/// `last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The first line, from 0.
    pub first: usize,
    /// The first character of the text on it, counted in characters.
    pub start: usize,
    /// The last line, from 0.
    pub last: usize,
    /// The character after the text on it.
    pub end: usize,
}

impl Span {
    /// The text of the span in `lines`, its lines joined by spaces: what is marked when the span is.
    #[must_use]
    pub fn quote(&self, lines: &[String]) -> String {
        (self.first..=self.last)
            .filter_map(|at| {
                let line = lines.get(at)?;
                let start = if at == self.first { self.start } else { 0 };
                let end = if at == self.last { self.end } else { usize::MAX };
                Some(line.chars().take(end).skip(start).collect::<String>())
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Finds `text` in a page's `lines` from line `from` on. Only letters and digits are compared, in lower case: spacing,
/// punctuation, line breaks and the hyphen of a word broken at a line's end do not count, and the ligatures ff, fi, fl, ffi
/// and ffl read as their letters. It is whole words that match: `3` is not in `30`. The punctuation that `text` starts or
/// ends with is part of the span where the page has some there. `None` when the page does not have it, or the text has no
/// letter or digit.
#[must_use]
pub fn find_span(lines: &[String], text: &str, from: usize) -> Option<Span> {
    let needle = letters(text, &mut Vec::new(), &mut Vec::new());
    if needle.is_empty() {
        return None;
    }
    let mut hay = String::new();
    let mut starts = Vec::with_capacity(lines.len());
    // The character of its line that each byte of `hay` is from.
    let mut chars = Vec::new();
    // Where a word may start or end: at each line, between words, and between a word and a number set close to it (a
    // footnote's mark).
    let mut edges = Vec::new();
    for line in lines {
        starts.push(hay.len());
        let mut within = Vec::new();
        let line = letters(line, &mut within, &mut chars);
        edges.push(hay.len());
        edges.extend(within.into_iter().map(|at| hay.len() + at));
        hay.push_str(&line);
    }
    edges.push(hay.len());
    let line_of = |byte: usize| starts.partition_point(|&s| s <= byte).saturating_sub(1);
    let edge = |at: usize| edges.binary_search(&at).is_ok();
    let (at, end) = hay
        .match_indices(&needle)
        .map(|(at, _)| (at, at + needle.len()))
        .find(|&(at, end)| edge(at) && edge(end) && line_of(at) >= from)?;
    let (first, last) = (line_of(at), line_of(end - 1));
    let punctuation = |c: &char| !c.is_alphanumeric() && !c.is_whitespace();
    let trimmed = text.trim();
    let before = trimmed.chars().take_while(punctuation).count();
    let after = trimmed.chars().rev().take_while(punctuation).count();
    let start = chars[at];
    let lead: Vec<char> = lines[first].chars().take(start).collect();
    let start = start - lead.iter().rev().take(before).take_while(|c| punctuation(c)).count();
    let end = chars[end - 1] + 1;
    let end = end
        + lines[last]
            .chars()
            .skip(end)
            .take(after)
            .take_while(punctuation)
            .count();
    Some(Span {
        first,
        start,
        last,
        end,
    })
}

/// The most lines a text said in other words is looked for in.
const NEAR_LINES: usize = 3;

/// For a text said in other words: the shortest run of at most three lines of `lines` that holds most of its words, as
/// (first, last, words found). A word is compared by its stem (lower case, a plain ending such as `-ing`, `-es` or `-s`
/// taken off, its first five letters). `None` when no run holds at least two of its words and three in five of them.
#[must_use]
pub fn find_near(lines: &[String], text: &str) -> Option<(usize, usize, usize)> {
    let wanted: Vec<String> = stems(text);
    let line_stems: Vec<Vec<String>> = lines.iter().map(|line| stems(line)).collect();
    let mut best: Option<(usize, usize, usize)> = None;
    for first in 0..lines.len() {
        for last in first..lines.len().min(first + NEAR_LINES) {
            let here: Vec<&String> = line_stems[first..=last].iter().flatten().collect();
            let hits = wanted.iter().filter(|w| here.contains(w)).count();
            // More words win; as many in fewer lines win too: the lines around the sentence are not part of it.
            let better = best.is_none_or(|(f, l, most)| hits > most || (hits == most && last - first < l - f));
            if better {
                best = Some((first, last, hits));
            }
        }
    }
    best.filter(|&(_, _, hits)| hits >= 2 && hits * 5 >= wanted.len() * 3)
}

/// Words that say nothing about which sentence is meant.
const COMMON: [&str; 34] = [
    "the", "and", "for", "are", "was", "were", "with", "that", "this", "these", "those", "from", "into", "than",
    "then", "has", "have", "had", "its", "not", "but", "our", "their", "they", "which", "when", "where", "while",
    "been", "will", "can", "may", "one", "also",
];

/// The stems of the words of `text` that have three letters or more and are not [`COMMON`].
fn stems(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| word.chars().count() >= 3 && !COMMON.contains(&word.as_str()))
        .map(|word| {
            let cut = ["ing", "ed", "es", "s"]
                .iter()
                .find_map(|end| word.strip_suffix(end).filter(|rest| rest.chars().count() >= 3))
                .unwrap_or(&word);
            cut.chars().take(5).collect()
        })
        .collect()
}

/// Whether `quote` holds `text`, compared as [`find`] compares.
#[must_use]
pub fn holds(quote: &str, text: &str) -> bool {
    find(&[quote.to_owned()], text, 0).is_some()
}

/// The letters and digits of `text` in lower case, ligatures spelt out. `edges` gets the places between two words of it, and
/// between letters and digits.
fn letters(text: &str, edges: &mut Vec<usize>, chars: &mut Vec<usize>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    for (index, c) in text.chars().enumerate() {
        let had = out.len();
        let kind = c.is_alphanumeric().then_some(c.is_numeric());
        if kind != before {
            edges.push(out.len());
            before = kind;
        }
        match c {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            c if kind.is_some() => out.extend(c.to_lowercase()),
            _ => {}
        }
        chars.extend(std::iter::repeat_n(index, out.len() - had));
    }
    out
}

/// The text the agent gets for a highlight: `[thesis.pdf p2 p2.t14–t16 → main.tex:212–218] "quote"`. `source` is the
/// `SyncTeX` source reference (`main.tex:212–218`) when the PDF has one; without it the bracket names only the PDF.
#[must_use]
pub fn ask_text(file: &str, highlight: &Highlight, source: Option<&str>) -> String {
    let range = lines_ref(highlight.page, &highlight.lines);
    let page = highlight.page + 1;
    let head = match source {
        Some(src) => format!("[{file} p{page} {range} → {src}]"),
        None => format!("[{file} p{page} {range}]"),
    };
    format!("{head} \"{}\"", clip(&highlight.quote))
}

/// The quote cut to [`QUOTE_CHARS`] characters, with an ellipsis when it was cut.
fn clip(quote: &str) -> String {
    if quote.chars().count() <= QUOTE_CHARS {
        quote.to_owned()
    } else {
        let head: String = quote.chars().take(QUOTE_CHARS).collect();
        format!("{head}…")
    }
}

/// What the sidecar file keeps.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notes {
    /// Every highlight of the document, in the order they were made.
    #[serde(default)]
    pub highlights: Vec<Highlight>,
    /// What is drawn on the pages, in the PDF or not yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<Annot>,
    /// The marks as they were in the PDF when it was last read or saved: a mark that differs was changed here since.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved: Vec<Annot>,
    /// The pen strokes of a sidecar from before the marks: read, never written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ink: Vec<OldStroke>,
}

/// A pen stroke as an older sidecar has it: the points in page points from the top-left corner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OldStroke {
    page: u32,
    points: Vec<[f32; 2]>,
    color: [u8; 3],
    width: f32,
}

impl OldStroke {
    /// The stroke as a mark named `id`.
    #[must_use]
    pub fn into_mark(self, id: String) -> Annot {
        Annot {
            id,
            page: self.page,
            color: self.color,
            width: self.width,
            filled: false,
            shape: Shape::Ink {
                strokes: vec![self.points],
            },
        }
    }
}

/// The sidecar file of `pdf`: `thesis.pdf` → `thesis.pdf.notes.json`, in the same folder.
#[must_use]
pub fn sidecar_path(pdf: &Path) -> PathBuf {
    let mut name = pdf.as_os_str().to_owned();
    name.push(".notes.json");
    PathBuf::from(name)
}

/// The notes saved for `pdf`. A missing sidecar is no notes; one that is not valid JSON is an error that names the file.
pub fn load(pdf: &Path) -> Result<Notes, String> {
    let path = sidecar_path(pdf);
    match fs::read_to_string(&path) {
        Ok(text) => parse(&path, &text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Notes::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn parse(sidecar: &Path, text: &str) -> Result<Notes, String> {
    serde_json::from_str(text).map_err(|e| format!("{} is not valid notes: {e}", sidecar.display()))
}

/// [`load`], with `None` for a PDF that has no sidecar.
pub fn load_if_there(pdf: &Path) -> Result<Option<Notes>, String> {
    if sidecar_path(pdf).exists() {
        load(pdf).map(Some)
    } else {
        Ok(None)
    }
}

/// Lets `change` make the new notes of `pdf` from the ones its sidecar has now (`None`: there is no sidecar), and writes them.
/// `None` from `change` leaves the file. No other session writes in between. A sidecar that is not valid notes is an error
/// that names the file, and is not written over.
pub fn change(pdf: &Path, change: impl FnOnce(Option<Notes>) -> Option<Notes>) -> Result<(), String> {
    let path = sidecar_path(pdf);
    settings_file::change_text(&path, FileKind::Document, |text| {
        let there = text.map(|text| parse(&path, text)).transpose()?;
        // Without spaces: the file is written at every change, and indented it is four times as large.
        let new = change(there).map(|notes| serde_json::to_string(&notes)).transpose();
        Ok((new.map_err(|e| e.to_string())?, ()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_punctuation_asked_for_is_part_of_the_words_marked() {
        let page = lines(&["He said (yes, it is). Then"]);
        let at = |words| find_span(&page, words, 0).map(|span| (span.start, span.end));
        assert_eq!(at("(yes, it is)."), Some((8, 21)));
        assert_eq!(at("yes, it is"), Some((9, 19)), "none where none was asked for");
        assert_eq!(at("...said"), Some((3, 7)), "none where the page has none");
    }

    #[test]
    fn a_reference_names_its_page_and_its_lines_from_one() {
        assert_eq!(lines_ref(1, &[13]), "p2.t14");
        assert_eq!(lines_ref(1, &[13, 14, 15]), "p2.t14–t16");
        assert_eq!(lines_ref(1, &[1, 2, 4]), "p2.t2–t3, t5", "runs with a gap are listed");
        assert_eq!(lines_ref(1, &[]), "");
    }

    #[test]
    fn a_quote_joins_its_picked_lines_and_ignores_lines_past_the_page() {
        let page = lines(&["one", "two", "three"]);
        assert_eq!(quote(&page, &[1, 2]), "two three");
        assert_eq!(quote(&page, &[0, 2]), "one three", "a set need not be a run");
        assert_eq!(quote(&page, &[1, 9]), "two");
    }

    #[test]
    fn a_sidecar_from_before_mouse_selections_reads_its_first_and_last_line_as_lines() {
        let old = r#"{"highlights":[{"page":1,"first":13,"last":15,"quote":"q"}]}"#;
        let notes: Notes = serde_json::from_str(old).expect("the old sidecar reads");
        assert_eq!(notes.highlights[0].lines, vec![13, 14, 15]);
        assert_eq!(notes.highlights[0].quote, "q");
        let new = r#"{"highlights":[{"page":0,"lines":[2,4],"quote":"q"}]}"#;
        let notes: Notes = serde_json::from_str(new).expect("the new sidecar reads");
        assert_eq!(notes.highlights[0].lines, vec![2, 4]);
    }

    #[test]
    fn a_quote_is_found_again_across_a_changed_line_break() {
        let before = lines(&["Energy per request falls", "with batching on every node."]);
        assert_eq!(reanchor(&before, "falls with batching", 0), Some((0, 1)));
        let moved = lines(&["Intro", "Energy per request", "falls with batching on every node."]);
        assert_eq!(
            reanchor(&moved, "Energy per request falls with batching on every node.", 0),
            Some((1, 2))
        );
        assert_eq!(reanchor(&moved, "a sentence that was removed", 0), None);
    }

    #[test]
    fn a_quote_that_is_twice_on_the_page_is_found_where_it_was() {
        let page = lines(&["Results", "of the run", "Results", "of the run", "Results"]);
        assert_eq!(reanchor(&page, "Results", 2), Some((2, 2)));
        assert_eq!(reanchor(&page, "Results", 4), Some((4, 4)));
        assert_eq!(reanchor(&page, "Results of", 3), Some((2, 3)));
        assert_eq!(reanchor(&page, "Results of", 0), Some((0, 1)));
        assert_eq!(reanchor(&page, "Results", 9), Some((4, 4)), "the nearest");
    }

    #[test]
    fn a_run_of_lines_in_a_notes_file_is_not_read_without_end() {
        let hostile = r#"{"highlights":[{"page":0,"first":5,"last":18446744073709551615,"quote":"q"}]}"#;
        let notes: Notes = serde_json::from_str(hostile).expect("reads");
        assert_eq!(notes.highlights[0].lines.len(), MAX_RUN_LINES);
        assert_eq!(notes.highlights[0].lines.first(), Some(&5));
    }

    #[test]
    fn the_text_the_agent_gets_names_the_pdf_page_range_and_source() {
        let h = Highlight {
            page: 1,
            lines: vec![13, 14, 15],
            quote: "Energy per request falls".into(),
            note: None,
            by: None,
            color: None,
        };
        assert_eq!(
            ask_text("thesis.pdf", &h, Some("main.tex:212–218")),
            "[thesis.pdf p2 p2.t14–t16 → main.tex:212–218] \"Energy per request falls\""
        );
        assert_eq!(
            ask_text("thesis.pdf", &h, None),
            "[thesis.pdf p2 p2.t14–t16] \"Energy per request falls\""
        );
    }

    #[test]
    fn a_long_quote_is_cut_with_an_ellipsis() {
        let h = Highlight {
            page: 0,
            lines: vec![0],
            quote: "x".repeat(QUOTE_CHARS + 5),
            note: None,
            by: None,
            color: None,
        };
        let text = ask_text("a.pdf", &h, None);
        assert_eq!(text, format!("[a.pdf p1 p1.t1] \"{}…\"", "x".repeat(QUOTE_CHARS)));
    }

    #[test]
    fn the_sidecar_is_next_to_the_pdf_and_round_trips() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("thesis.pdf");
        assert_eq!(sidecar_path(&pdf), dir.path().join("thesis.pdf.notes.json"));
        assert_eq!(load(&pdf), Ok(Notes::default()), "no sidecar is no notes");
        let notes = Notes {
            highlights: vec![Highlight {
                page: 0,
                lines: vec![2],
                quote: "q".into(),
                note: Some(String::new()),
                by: None,
                color: None,
            }],
            marks: vec![Annot {
                id: "spidair-1".into(),
                page: 0,
                color: [221, 51, 51],
                width: 2.0,
                filled: false,
                shape: Shape::Ink {
                    strokes: vec![vec![[1.0, 2.0], [3.0, 4.0]]],
                },
            }],
            ..Notes::default()
        };
        change(&pdf, |_| Some(notes.clone())).expect("the sidecar is written");
        assert_eq!(load(&pdf), Ok(notes));
    }

    #[test]
    fn a_sidecar_that_is_not_json_is_an_error_that_names_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("thesis.pdf");
        fs::write(sidecar_path(&pdf), "{ not json").expect("written");
        let err = load(&pdf).expect_err("a broken sidecar is refused");
        assert!(err.contains("thesis.pdf.notes.json"), "{err}");
    }

    /// Four sessions add their highlights to the notes of one PDF at once: every one is in the file.
    #[test]
    fn highlights_added_at_the_same_time_all_stay() {
        const SESSIONS: usize = 4;
        const ROUNDS: usize = 50;
        let dir = tempfile::tempdir().unwrap();
        let pdf = &dir.path().join("thesis.pdf");
        let add = |page: usize, line: usize| {
            let added = Highlight {
                page,
                lines: vec![line],
                quote: format!("page {page} line {line}"),
                note: None,
                by: None,
                color: None,
            };
            let written = change(pdf, |there| {
                let mut notes = there.unwrap_or_default();
                notes.highlights.push(added);
                Some(notes)
            });
            written.unwrap();
        };
        std::thread::scope(|scope| {
            for session in 0..SESSIONS {
                scope.spawn(move || (0..ROUNDS).for_each(|round| add(session, round)));
            }
        });
        assert_eq!(load(pdf).unwrap().highlights.len(), SESSIONS * ROUNDS);
        let names = fs::read_dir(dir.path()).unwrap().count();
        if cfg!(unix) {
            assert_eq!(names, 1, "only the notes are beside the PDF");
        }
    }

    #[test]
    fn whole_words_match_also_beside_a_footnotes_number() {
        let lines = ["sentence number 30".to_owned(), "the energy1 falls".to_owned()];
        assert_eq!(find(&lines, "number 3", 0), None);
        assert_eq!(find(&lines, "ergy", 0), None);
        assert_eq!(find(&lines, "number 30", 0), Some((0, 0)));
        assert_eq!(find(&lines, "energy", 0), Some((1, 1)));
    }
}
