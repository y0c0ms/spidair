//! Highlights of the PDF tab: a run of text lines of one page, picked with the keyboard (`V` anchors, `j`/`k` extend), with the
//! references the agent gets (`p2.t14–t16`), the text they quote, and an optional note. The quoted text is the anchor: when
//! the file changes, a highlight is found again by its quote ([`reanchor`]).
//!
//! Pages and lines are numbered from 1 in the references, as `TermPDF`'s layout pack numbers them: `p2` is the second page,
//! `t14` its fourteenth text line (the non-empty lines of the page's extracted text).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use spidair_pdf::wire::InkStroke;

/// The most of a quote the agent gets, in characters; a longer one is cut with an ellipsis.
pub const QUOTE_CHARS: usize = 300;

/// One highlight: the lines `first..=last` (0-based) of page `page` (0-based), the text they quote and an optional note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight {
    /// The page, from 0.
    pub page: usize,
    /// The first line on the page, from 0.
    pub first: usize,
    /// The last line on the page, from 0 (equal to `first` for one line).
    pub last: usize,
    /// The quoted text, lines joined by spaces.
    pub quote: String,
    /// The note, when one was made (empty until the note text is typed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The reference of a line range: `p2.t14` for one line, `p2.t14–t16` for more (page first, then the lines).
#[must_use]
pub fn range_ref(page: usize, first: usize, last: usize) -> String {
    if first == last {
        format!("p{}.t{}", page + 1, first + 1)
    } else {
        format!("p{}.t{}–t{}", page + 1, first + 1, last + 1)
    }
}

/// The normalized form a quote and a line are compared in: words separated by one space, lower case.
#[must_use]
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The quote of lines `first..=last` of `lines`, joined by spaces. Lines out of range are left out.
#[must_use]
pub fn quote(lines: &[String], first: usize, last: usize) -> String {
    let end = last.saturating_add(1).min(lines.len());
    lines.get(first..end).map_or_else(String::new, |part| part.join(" "))
}

/// Finds `quote` in the page's `lines` again, as the (first, last) line indexes that hold it, `None` when it is not on the
/// page. The comparison ignores case and the spacing between words; a quote that spans lines matches across them.
#[must_use]
pub fn reanchor(lines: &[String], quote: &str) -> Option<(usize, usize)> {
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
    let at = joined.find(&needle)?;
    let last_byte = at + needle.len() - 1;
    let first = starts.partition_point(|&s| s <= at).saturating_sub(1);
    let last = starts.partition_point(|&s| s <= last_byte).saturating_sub(1).max(first);
    Some((first, last))
}

/// The text the agent gets for a highlight: `[thesis.pdf p2 p2.t14–t16 → main.tex:212–218] "quote"`. `source` is the
/// `SyncTeX` source reference (`main.tex:212–218`) when the PDF has one; without it the bracket names only the PDF.
#[must_use]
pub fn ask_text(file: &str, highlight: &Highlight, source: Option<&str>) -> String {
    let range = range_ref(highlight.page, highlight.first, highlight.last);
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

/// What the sidecar file keeps. Phase 3 adds the ink to it.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notes {
    /// Every highlight of the document, in the order they were made.
    #[serde(default)]
    pub highlights: Vec<Highlight>,
    /// The pen strokes of the document (page points from the top-left corner), drawn over its pages.
    #[serde(default)]
    pub ink: Vec<InkStroke>,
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
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{} is not valid notes: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Notes::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Writes `notes` to the sidecar of `pdf` through a temporary file, so a reader never sees half of it.
pub fn save(pdf: &Path, notes: &Notes) -> Result<(), String> {
    let path = sidecar_path(pdf);
    let text = serde_json::to_string_pretty(notes).map_err(|e| e.to_string())?;
    let tmp = spidair_types::temp_beside(&path);
    fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_range_names_its_page_and_its_lines_from_one() {
        assert_eq!(range_ref(1, 13, 13), "p2.t14");
        assert_eq!(range_ref(1, 13, 15), "p2.t14–t16");
    }

    #[test]
    fn a_quote_joins_its_lines_and_ignores_lines_past_the_page() {
        let page = lines(&["one", "two", "three"]);
        assert_eq!(quote(&page, 1, 2), "two three");
        assert_eq!(quote(&page, 1, 9), "two three");
    }

    #[test]
    fn a_quote_is_found_again_across_a_changed_line_break() {
        let before = lines(&["Energy per request falls", "with batching on every node."]);
        assert_eq!(reanchor(&before, "falls with batching"), Some((0, 1)));
        let moved = lines(&["Intro", "Energy per request", "falls with batching on every node."]);
        assert_eq!(
            reanchor(&moved, "Energy per request falls with batching on every node."),
            Some((1, 2))
        );
        assert_eq!(reanchor(&moved, "a sentence that was removed"), None);
    }

    #[test]
    fn the_text_the_agent_gets_names_the_pdf_page_range_and_source() {
        let h = Highlight {
            page: 1,
            first: 13,
            last: 15,
            quote: "Energy per request falls".into(),
            note: None,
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
            first: 0,
            last: 0,
            quote: "x".repeat(QUOTE_CHARS + 5),
            note: None,
        };
        let text = ask_text("a.pdf", &h, None);
        assert!(text.ends_with(&format!("{}…\"", "x".repeat(QUOTE_CHARS))), "{text}");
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
                first: 2,
                last: 2,
                quote: "q".into(),
                note: Some(String::new()),
            }],
            ink: vec![InkStroke {
                page: 0,
                points: vec![[1.0, 2.0], [3.0, 4.0]],
                color: [221, 51, 51],
                width: 2.0,
            }],
        };
        save(&pdf, &notes).expect("the sidecar is written");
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

    /// One saver of `concurrent_saves`: 50 saves of one highlight each, from writer `i`.
    fn save_rounds(
        save_notes: fn(&Path, &Notes) -> Result<(), String>,
        pdf: &Path,
        i: usize,
        barrier: &std::sync::Barrier,
    ) -> Result<(), String> {
        let mut first = Ok(());
        for round in 0..50 {
            barrier.wait();
            let notes = Notes {
                highlights: vec![Highlight {
                    page: i,
                    first: round,
                    last: round,
                    quote: format!("writer {i} round {round}"),
                    note: None,
                }],
                ..Notes::default()
            };
            let saved = save_notes(pdf, &notes);
            if first.is_ok() {
                first = saved;
            }
        }
        first
    }

    /// Four threads save their notes to one PDF at once, 50 rounds each (all four in step), with `save_notes` as the saver. Returns the first
    /// save that failed, or the error of the sidecar left behind.
    fn concurrent_saves(save_notes: fn(&Path, &Notes) -> Result<(), String>) -> Result<(), String> {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("thesis.pdf");
        fs::write(&pdf, b"%PDF").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut writers = Vec::new();
        for i in 0..4 {
            let (pdf, barrier) = (pdf.clone(), barrier.clone());
            writers.push(std::thread::spawn(move || save_rounds(save_notes, &pdf, i, &barrier)));
        }
        for writer in writers {
            writer.join().unwrap()?;
        }
        let loaded = load(&pdf)?;
        assert_eq!(loaded.highlights.len(), 1, "one set of notes, not a mix");
        Ok(())
    }

    /// Four savers of one PDF's notes at once: every save succeeds, and the sidecar reads back whole.
    #[test]
    fn concurrent_saves_of_one_pdf_all_succeed_and_leave_one_whole_file() {
        assert_eq!(concurrent_saves(save), Ok(()));
    }

    /// The fixed temp name `json.tmp` (every saver renames the file another one wrote) is found by the same race.
    #[test]
    #[should_panic(expected = "the race found the fixed temp name")]
    fn the_fixed_temp_name_of_the_notes_is_found_by_the_race() {
        fn fixed_name_save(pdf: &Path, notes: &Notes) -> Result<(), String> {
            let path = sidecar_path(pdf);
            let text = serde_json::to_string_pretty(notes).map_err(|e| e.to_string())?;
            let tmp = path.with_extension("json.tmp");
            fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            fs::rename(&tmp, &path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
        }
        let found = concurrent_saves(fixed_name_save);
        assert_eq!(found, Ok(()), "the race found the fixed temp name");
    }
}
