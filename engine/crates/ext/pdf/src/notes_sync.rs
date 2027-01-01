//! Another session may write the notes file of the PDF that is open here. So a view does not write its own list over the
//! file: it writes what it changed since it last had the file, on top of what the file holds now.

use crate::highlight::Notes;

/// `disk`, the notes file as it is now, with the changes from `base`, what this view last had of it, to `ours`, what it
/// has now. What this view did not change stays as the file has it, also when another session deleted or moved it.
#[must_use]
pub fn apply(base: &Notes, ours: &Notes, mut disk: Notes) -> Notes {
    // Nobody else wrote: the file is what this view has, in this view's order.
    if disk == *base {
        return ours.clone();
    }
    disk.marks.retain(|mark| {
        let had = base.marks.iter().any(|b| b.id == mark.id);
        !had || ours.marks.iter().any(|o| o.id == mark.id)
    });
    for mark in ours.marks.iter().filter(|mark| !base.marks.contains(mark)) {
        match disk.marks.iter_mut().find(|d| d.id == mark.id) {
            Some(theirs) => theirs.clone_from(mark),
            None => disk.marks.push(mark.clone()),
        }
    }
    // Highlights have no name: what was added and removed is counted.
    let mut removed = base.highlights.clone();
    let mut added = Vec::new();
    for highlight in &ours.highlights {
        match removed.iter().position(|b| b == highlight) {
            Some(at) => {
                removed.swap_remove(at);
            }
            None => added.push(highlight.clone()),
        }
    }
    for gone in removed {
        if let Some(at) = disk.highlights.iter().position(|d| *d == gone) {
            disk.highlights.remove(at);
        }
    }
    disk.highlights.extend(added);
    // What the PDF holds is known best by who read or saved it last.
    if ours.saved != base.saved {
        disk.saved.clone_from(&ours.saved);
    }
    // The strokes of an older notes file that this view has made marks of.
    disk.ink.retain(|stroke| !base.ink.contains(stroke));
    disk
}

#[cfg(test)]
mod tests {
    use spidair_pdf::annot::{Annot, Shape};

    use super::*;
    use crate::highlight::Highlight;

    fn mark(id: &str, x: f32) -> Annot {
        Annot {
            id: id.into(),
            page: 0,
            color: [0, 0, 0],
            width: 2.0,
            filled: false,
            shape: Shape::Rect {
                rect: [x, 0.0, x + 10.0, 10.0],
            },
        }
    }

    fn note(quote: &str) -> Highlight {
        Highlight {
            page: 0,
            lines: vec![0],
            quote: quote.into(),
            note: None,
            by: None,
            color: None,
        }
    }

    fn notes(marks: &[Annot], quotes: &[&str]) -> Notes {
        Notes {
            highlights: quotes.iter().map(|q| note(q)).collect(),
            marks: marks.to_vec(),
            ..Notes::default()
        }
    }

    #[test]
    fn a_file_nobody_else_wrote_becomes_what_the_view_has() {
        let base = notes(&[mark("a", 0.0), mark("b", 0.0)], &["q"]);
        let ours = notes(&[mark("b", 1.0), mark("a", 0.0)], &[]);
        assert_eq!(apply(&base, &ours, base.clone()), ours);
    }

    #[test]
    fn only_what_this_view_changed_goes_over_what_another_session_wrote() {
        let base = notes(
            &[
                mark("kept", 0.0),
                mark("moved", 0.0),
                mark("deleted", 0.0),
                mark("gone", 0.0),
            ],
            &["old", "dropped"],
        );
        let ours = notes(
            &[
                mark("kept", 0.0),
                mark("moved", 5.0),
                mark("gone", 0.0),
                mark("mine", 0.0),
            ],
            &["old", "new"],
        );
        // The other session moved `kept`, deleted `gone` and added `theirs`.
        let disk = notes(
            &[
                mark("kept", 9.0),
                mark("moved", 0.0),
                mark("deleted", 0.0),
                mark("theirs", 0.0),
            ],
            &["old", "dropped", "other"],
        );
        let out = apply(&base, &ours, disk);
        assert_eq!(
            out.marks,
            [
                mark("kept", 9.0),
                mark("moved", 5.0),
                mark("theirs", 0.0),
                mark("mine", 0.0)
            ]
        );
        let quotes: Vec<&str> = out.highlights.iter().map(|h| h.quote.as_str()).collect();
        assert_eq!(quotes, ["old", "other", "new"]);
    }

    #[test]
    fn a_second_highlight_of_one_passage_is_added() {
        let base = notes(&[], &["q"]);
        let ours = notes(&[], &["q", "q"]);
        let disk = notes(&[], &["q", "other"]);
        let out = apply(&base, &ours, disk);
        assert_eq!(out.highlights.len(), 3);
    }

    #[test]
    fn what_the_pdf_holds_is_taken_from_the_view_only_when_it_learnt_of_it() {
        let with_saved = |x: f32| Notes {
            saved: vec![mark("a", x)],
            ..Notes::default()
        };
        assert_eq!(
            apply(&with_saved(0.0), &with_saved(0.0), with_saved(7.0)),
            with_saved(7.0)
        );
        assert_eq!(
            apply(&with_saved(0.0), &with_saved(1.0), with_saved(7.0)),
            with_saved(1.0)
        );
    }

    #[test]
    fn an_old_stroke_leaves_the_file_only_once_the_view_has_it() {
        let old = r#"{"ink":[{"page":0,"points":[[1.0,2.0]],"color":[0,0,0],"width":2.0}]}"#;
        let disk: Notes = serde_json::from_str(old).expect("reads");
        // Not loaded yet: it stays.
        assert_eq!(
            apply(&Notes::default(), &notes(&[], &["q"]), disk.clone()).ink,
            disk.ink
        );
        // Loaded, and another session wrote a note since.
        let mut now = disk.clone();
        now.highlights = vec![note("theirs")];
        assert_eq!(apply(&disk, &notes(&[mark("a", 0.0)], &[]), now).ink, Vec::new());
    }
}
