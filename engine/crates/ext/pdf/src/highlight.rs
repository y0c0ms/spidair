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
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{} is not valid notes: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Notes::default()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// [`load`], with `None` for a PDF that has no sidecar.
pub fn load_if_there(pdf: &Path) -> Result<Option<Notes>, String> {
    if sidecar_path(pdf).exists() {
        load(pdf).map(Some)
    } else {
        Ok(None)
    }
}

/// Writes `notes` to the sidecar of `pdf` through a temporary file, so a reader never sees half of it.
pub fn save(pdf: &Path, notes: &Notes) -> Result<(), String> {
    let path = sidecar_path(pdf);
    // Without spaces: the file is written at every change, and indented it is four times as large.
    let text = serde_json::to_string(notes).map_err(|e| e.to_string())?;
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
        save_notes: fn(&Path, &Notes, &std::sync::Barrier) -> Result<(), String>,
        pdf: &Path,
        i: usize,
        barrier: &std::sync::Barrier,
        seam: &std::sync::Barrier,
    ) -> Result<(), String> {
        let mut first = Ok(());
        for round in 0..50 {
            barrier.wait();
            let notes = Notes {
                highlights: vec![Highlight {
                    page: i,
                    lines: vec![round],
                    quote: format!("writer {i} round {round}"),
                    note: None,
                }],
                ..Notes::default()
            };
            let saved = save_notes(pdf, &notes, seam);
            if first.is_ok() {
                first = saved;
            }
        }
        first
    }

    /// Four threads save their notes to one PDF at once, 50 rounds each (all four in step), with `save_notes` as the saver. The
    /// saver's `seam` is a barrier of the four threads, for a saver that pauses between its write and its rename. Returns the
    /// first save that failed, or the error of the sidecar left behind.
    fn concurrent_saves(
        save_notes: fn(&Path, &Notes, &std::sync::Barrier) -> Result<(), String>,
    ) -> Result<(), String> {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("thesis.pdf");
        fs::write(&pdf, b"%PDF").unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let seam = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut writers = Vec::new();
        for i in 0..4 {
            let (pdf, barrier, seam) = (pdf.clone(), barrier.clone(), seam.clone());
            writers.push(std::thread::spawn(move || {
                save_rounds(save_notes, &pdf, i, &barrier, &seam)
            }));
        }
        for writer in writers {
            writer.join().unwrap()?;
        }
        let loaded = load(&pdf)?;
        assert_eq!(loaded.highlights.len(), 1, "one set of notes, not a mix");
        Ok(())
    }

    /// `save` for `concurrent_saves`: the real code has no pause, so the seam is not waited on.
    fn save_without_seam(pdf: &Path, notes: &Notes, _seam: &std::sync::Barrier) -> Result<(), String> {
        save(pdf, notes)
    }

    /// Four savers of one PDF's notes at once: every save succeeds, and the sidecar reads back whole.
    #[test]
    fn concurrent_saves_of_one_pdf_all_succeed_and_leave_one_whole_file() {
        assert_eq!(concurrent_saves(save_without_seam), Ok(()));
    }

    /// The fixed temp name `json.tmp` (every saver renames the file another one wrote) is found by the same race. The saver
    /// pauses between its write and its rename (the seam), so all four write before any renames.
    // The naive shape fails by ENOENT on the second rename, a Unix behaviour; Windows renames differently, so the proof runs on Unix only (the real-code race test runs everywhere).
    #[cfg(unix)]
    #[test]
    #[should_panic(expected = "the race found the fixed temp name")]
    fn the_fixed_temp_name_of_the_notes_is_found_by_the_race() {
        fn fixed_name_save(pdf: &Path, notes: &Notes, seam: &std::sync::Barrier) -> Result<(), String> {
            let path = sidecar_path(pdf);
            let text = serde_json::to_string_pretty(notes).map_err(|e| e.to_string())?;
            let tmp = path.with_extension("json.tmp");
            let written = fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()));
            seam.wait();
            written?;
            fs::rename(&tmp, &path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
        }
        let found = concurrent_saves(fixed_name_save);
        assert_eq!(found, Ok(()), "the race found the fixed temp name");
    }
}
