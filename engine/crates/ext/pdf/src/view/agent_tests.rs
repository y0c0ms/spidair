//! The agent's `document` tool in the PDF tab (pdf-agent): a call goes to a page or a text, zooms, marks the text as the
//! agent's and is answered in one line; the agent lists and removes only its own marks.

use std::path::Path;

use ratatui::layout::Rect;
use spidair_pdf::wire::PageSize;
#[cfg(unix)]
use spidair_pdf::wire::{Reply, TextLine};
use spidair_tui::panel::side::document::{DocCall, DocRequest, Read, Target, Zoom};
use tokio::sync::oneshot;

use super::PdfView;
#[cfg(unix)]
use super::Tag;
use crate::highlight::{self, Highlight};
use crate::layout::Layout;
#[cfg(unix)]
use crate::worker::Done;

/// A view on `paper.pdf` in `dir` with three pages whose lines are known; page 2 has a sentence broken over two lines with
/// a hyphen and a ligature.
fn paper(dir: &Path) -> PdfView {
    let mut view = PdfView::new();
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 3];
    view.path = Some(dir.join("paper.pdf"));
    view.set_test_lines(0, &[("Introduction", [72.0, 72.0, 200.0, 84.0])]);
    view.set_test_lines(
        1,
        &[
            ("Results", [72.0, 72.0, 140.0, 84.0]),
            ("The energy per re-", [72.0, 300.0, 300.0, 312.0]),
            (
                ligature("quest falls with batching, as the efficient").as_str(),
                [72.0, 314.0, 340.0, 326.0],
            ),
            ("nodes show.", [72.0, 328.0, 150.0, 340.0]),
        ],
    );
    view.set_test_lines(2, &[("Conclusion", [72.0, 72.0, 160.0, 84.0])]);
    view
}

/// `text` with its "ffi" set as one ligature character, as a PDF's text often has it.
fn ligature(text: &str) -> String {
    text.replace("ffi", "\u{FB03}")
}

/// Calls the view with `request` and returns its answer, which must have come at once.
fn call(view: &mut PdfView, request: DocRequest) -> String {
    let (reply, mut answer) = oneshot::channel();
    view.take_call(DocCall::new(request, reply));
    answer.try_recv().expect("answered at once")
}

fn text(text: &str) -> Target {
    Target::Text(text.into())
}

#[test]
fn a_call_goes_to_the_text_marks_it_as_the_agents_and_answers_in_one_line() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let answer = call(
        &mut view,
        DocRequest {
            at: Some(text("energy per request falls with batching, as the efficient")),
            mark: Some("say which nodes".into()),
            ..DocRequest::default()
        },
    );
    assert_eq!(
        answer,
        "paper.pdf p2/3 100% · found p2.t2–t3 \"The energy per re- quest falls with batching,…\" · marked"
    );
    assert_eq!(view.goto, Some(1), "the view goes to the page");
    assert!((view.goto_y - 300.0).abs() < f32::EPSILON, "at the first line found");
    let saved = highlight::load(&dir.path().join("paper.pdf")).expect("the notes read");
    let mark = &saved.highlights[0];
    assert_eq!((mark.page, mark.lines.clone()), (1, vec![1, 2]));
    assert!(mark.by_agent());
    assert_eq!(mark.note.as_deref(), Some("say which nodes"));
    assert_eq!(
        view.notice.as_deref(),
        Some("agent: say which nodes"),
        "the operator reads the note"
    );
    assert!(
        !dir.path().join("paper.pdf").exists(),
        "nothing is written into the PDF"
    );
}

#[test]
fn the_agent_finds_a_sentence_across_a_line_break_a_hyphen_and_a_ligature() {
    let lines = vec![
        "The energy per re-".to_owned(),
        ligature("quest falls, as the efficient"),
        "nodes show.".to_owned(),
    ];
    assert_eq!(highlight::find(&lines, "request falls", 0), Some((0, 1)));
    assert_eq!(highlight::find(&lines, "the EFFICIENT nodes", 0), Some((1, 2)));
    assert_eq!(highlight::find(&lines, "show.", 0), Some((2, 2)));
    assert_eq!(highlight::find(&lines, "slow nodes", 0), None);
    assert_eq!(highlight::find(&lines, " -- ", 0), None, "no letters is no match");
    assert!(highlight::holds(&ligature("as the efficient nodes"), "efficient"));
}

/// [`paper`] with each character of page 2 six points wide from its line's left edge, as a helper would place them.
fn paper_with_characters(dir: &Path) -> PdfView {
    let mut view = paper(dir);
    let places = |line: &String| {
        (0..line.chars().count())
            .map(|at| {
                let left = 72.0 + 6.0 * f32::from(u16::try_from(at).expect("a short line"));
                [left, left + 6.0]
            })
            .collect()
    };
    view.chars.insert(1, view.lines[&1].iter().map(places).collect());
    view
}

/// Marks `words` and gives the left and right edge of each box drawn for the mark, and the words it kept.
fn marked_edges(view: &mut PdfView, words: &str) -> (Vec<[f32; 2]>, String) {
    let answer = call(
        view,
        DocRequest {
            at: Some(text(words)),
            mark: Some(String::new()),
            ..DocRequest::default()
        },
    );
    assert!(answer.ends_with("marked"), "{answer}");
    let edges = view.page_marks(1).iter().map(|(b, _, _)| [b[0], b[2]]).collect();
    (edges, view.highlights.last().expect("the mark").quote.clone())
}

#[test]
fn the_agents_mark_starts_and_ends_mid_line_where_the_sentence_does() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper_with_characters(dir.path());
    // From the "e" of "energy" (character 4 of its line) over two lines to the "s" of "nodes" on the third.
    let (edges, quote) = marked_edges(
        &mut view,
        "energy per request falls with batching, as the efficient nodes",
    );
    assert_eq!(
        edges,
        [[96.0, 300.0], [72.0, 340.0], [72.0, 102.0]],
        "the first to its end, the middle line whole"
    );
    assert_eq!(
        quote,
        ligature("energy per re- quest falls with batching, as the efficient nodes")
    );
    // The same words still, after the file is read again.
    let lines = view.lines[&1].clone();
    view.reanchor_page(1, &lines);
    assert_eq!(view.highlights[0].lines, [1, 2, 3]);
}

#[test]
fn the_agents_mark_of_a_word_broken_by_a_hyphen_covers_its_two_halves_only() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper_with_characters(dir.path());
    let (edges, quote) = marked_edges(&mut view, "request falls");
    // "re-" is characters 15 to 17 of its line, "quest falls" the first eleven of the next.
    assert_eq!(edges, [[162.0, 300.0], [72.0, 138.0]]);
    assert_eq!(quote, "re- quest falls");
}

#[test]
fn a_second_sentence_of_one_line_is_marked_beside_the_first() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper_with_characters(dir.path());
    marked_edges(&mut view, "the energy");
    let (edges, _) = marked_edges(&mut view, "per");
    assert_eq!(edges, [[72.0, 132.0], [138.0, 156.0]]);
    let (edges, _) = marked_edges(&mut view, "per");
    assert_eq!(edges.len(), 2, "the same words again replace their mark");
}

#[test]
fn the_operators_mark_is_on_whole_lines() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper_with_characters(dir.path());
    view.highlights.push(Highlight {
        page: 1,
        lines: vec![1],
        quote: "energy".into(),
        note: None,
        by: None,
        color: None,
    });
    let edges: Vec<[f32; 2]> = view.page_marks(1).iter().map(|(b, _, _)| [b[0], b[2]]).collect();
    assert_eq!(edges, [[72.0, 300.0]]);
}

#[test]
fn a_search_starts_at_the_page_shown_and_goes_round() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.set_test_lines(1, &[("Introduction", [72.0, 72.0, 200.0, 84.0])]);
    view.current_page = 1;
    let request = DocRequest {
        at: Some(text("Introduction")),
        ..DocRequest::default()
    };
    let here = call(&mut view, request);
    assert!(here.contains("found p2.t1 "), "the page shown first: {here}");
    view.current_page = 2;
    view.goto = None;
    let answer = call(
        &mut view,
        DocRequest {
            at: Some(text("Introduction")),
            ..DocRequest::default()
        },
    );
    assert!(answer.starts_with("paper.pdf p1/3 100% · found p1.t1 "), "{answer}");
    let missing = call(
        &mut view,
        DocRequest {
            at: Some(text("no such words")),
            ..DocRequest::default()
        },
    );
    assert_eq!(missing, "paper.pdf p1/3 100% · text not found");
    let page = call(
        &mut view,
        DocRequest {
            at: Some(Target::Page(5)),
            ..DocRequest::default()
        },
    );
    assert_eq!(page, "paper.pdf p1/3 100% · no page 6: 3 pages");
}

#[test]
fn the_agent_lists_and_removes_only_its_own_marks() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.highlights.push(Highlight {
        page: 0,
        lines: vec![0],
        quote: "Introduction".into(),
        note: None,
        by: None,
        color: None,
    });
    call(
        &mut view,
        DocRequest {
            at: Some(text("Conclusion")),
            mark: Some(String::new()),
            ..DocRequest::default()
        },
    );
    call(
        &mut view,
        DocRequest {
            at: Some(text("Results")),
            mark: Some("a heading".into()),
            ..DocRequest::default()
        },
    );
    let list = call(
        &mut view,
        DocRequest {
            read: Some(Read::Marks),
            ..DocRequest::default()
        },
    );
    assert!(
        list.ends_with("your marks: p2.t1 \"Results\" (a heading); p3.t1 \"Conclusion\""),
        "{list}"
    );
    let none = call(
        &mut view,
        DocRequest {
            unmark: Some("Introduction".into()),
            ..DocRequest::default()
        },
    );
    assert!(none.ends_with("no mark of yours holds that"), "{none}");
    let one = call(
        &mut view,
        DocRequest {
            unmark: Some("results".into()),
            ..DocRequest::default()
        },
    );
    assert!(one.ends_with("unmarked 1"), "{one}");
    assert_eq!(
        view.notice, None,
        "the note of the mark that went is not left on the hint row"
    );
    let all = call(
        &mut view,
        DocRequest {
            unmark: Some(String::new()),
            ..DocRequest::default()
        },
    );
    assert!(all.ends_with("unmarked 1"), "{all}");
    assert_eq!(view.highlights.len(), 1, "the operator's highlight stays");
    assert!(!view.highlights[0].by_agent());
}

#[test]
fn the_agents_marks_are_drawn_in_their_own_colour_and_underlined() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    call(
        &mut view,
        DocRequest {
            at: Some(text("Results")),
            mark: Some(String::new()),
            ..DocRequest::default()
        },
    );
    call(
        &mut view,
        DocRequest {
            at: Some(text("nodes show")),
            mark: Some(String::new()),
            colour: Some([1, 2, 3]),
            ..DocRequest::default()
        },
    );
    view.highlights.push(Highlight {
        page: 1,
        lines: vec![1],
        quote: "The energy per re-".into(),
        note: None,
        by: None,
        color: None,
    });
    let marks = view.page_marks(1);
    assert!(
        marks.contains(&([72.0, 72.0, 140.0, 84.0], highlight::AGENT_COLOUR, true)),
        "{marks:?}"
    );
    assert!(
        marks.contains(&([72.0, 328.0, 150.0, 340.0], [1, 2, 3], true)),
        "{marks:?}"
    );
    assert!(
        marks.contains(&([72.0, 300.0, 300.0, 312.0], highlight::OPERATOR_COLOUR, false)),
        "{marks:?}"
    );
    assert_eq!(view.page_marks(0).len(), 0);
}

#[test]
fn fit_zooms_so_the_lines_fill_the_column_and_pans_to_them() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.body = Rect::new(0, 0, 82, 60);
    let answer = call(
        &mut view,
        DocRequest {
            at: Some(text("nodes show")),
            zoom: Some(Zoom::Fit),
            ..DocRequest::default()
        },
    );
    // The line is 78 points wide on a 612-point page: the widest level, 300 %, still holds it with its margins.
    assert_eq!(view.zoom, 300, "{answer}");
    assert!(answer.starts_with("paper.pdf p2/3 300% · found p2.t4"), "{answer}");
    assert!(view.pan > 0, "panned to the line");
    call(
        &mut view,
        DocRequest {
            zoom: Some(Zoom::Out),
            ..DocRequest::default()
        },
    );
    assert_eq!(view.zoom, 200);
    call(
        &mut view,
        DocRequest {
            zoom: Some(Zoom::Width),
            ..DocRequest::default()
        },
    );
    assert_eq!((view.zoom, view.pan), (100, 0));
    // A wider text gets a lower level.
    call(
        &mut view,
        DocRequest {
            at: Some(text("quest falls")),
            zoom: Some(Zoom::Fit),
            ..DocRequest::default()
        },
    );
    assert_eq!(view.zoom, 200);
}

/// The tallest and the widest text a level holds, at 80 columns of 10 x 20 pixels: a page 612 points wide is 800 pixels
/// at 100 %.
#[test]
fn fit_takes_the_level_at_which_the_text_its_margins_and_its_rows_still_fit() {
    let dir = tempfile::tempdir().expect("a temp dir");
    // (the box of the line, the body's height, the level, the pan in pixels)
    for (bbox, height, percent, pan) in [
        // 190 points and the margins are 839 pixels at 300 %, more than the column; 190 alone would fit.
        ([100.0, 300.0, 290.0, 312.0], 60, 200, 230),
        // 24 rows of page, 4 left free: 110 points are 21.6 rows at 300 %, 14.4 at 200 %.
        ([100.0, 300.0, 200.0, 410.0], 26, 200, 230),
        ([100.0, 300.0, 200.0, 440.0], 26, 200, 230),
        ([100.0, 300.0, 200.0, 400.0], 26, 300, 345),
    ] {
        let mut view = paper(dir.path());
        view.set_test_lines(0, &[("Introduction", bbox)]);
        // The buttons take their rows beside the ones the case counts.
        let buttons = view.button_rows(Rect::new(0, 0, 82, height + 4));
        view.body = Rect::new(0, 0, 82, height + buttons);
        view.layout = Some(Layout::new(&view.pages, 80, (10, 20), 100));
        let request = DocRequest {
            at: Some(text("Introduction")),
            zoom: Some(Zoom::Fit),
            ..DocRequest::default()
        };
        call(&mut view, request);
        assert_eq!((view.zoom, view.pan), (percent, pan), "{bbox:?} in {height} rows");
    }
}

#[test]
fn the_view_goes_to_the_row_of_the_text_with_two_rows_above_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let layout = Layout::new(&view.pages, 80, (10, 20), 100);
    (view.goto, view.goto_y) = (Some(1), 300.0);
    // 300 points are 392 pixels at this width: 19 rows.
    assert_eq!(view.goto_rows(1, &layout), 17);
    let shown = view.lay_out(Rect::new(0, 0, 82, 30));
    assert_eq!(view.top, shown.slots[1].top + view.goto_rows(1, &shown));
    assert!(view.top > shown.slots[1].top);
}

#[test]
fn a_page_is_gone_to_by_its_number() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    for (page, answer) in [
        (2, "paper.pdf p3/3 100%"),
        (0, "paper.pdf p1/3 100%"),
        (3, "paper.pdf p1/3 100% · no page 4: 3 pages"),
    ] {
        let request = DocRequest {
            at: Some(Target::Page(page)),
            ..DocRequest::default()
        };
        assert_eq!(call(&mut view, request), answer);
    }
}

#[test]
fn a_search_from_a_page_that_went_with_a_shorter_file_starts_at_the_last_one() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.set_test_lines(0, &[("Summary", [72.0, 72.0, 160.0, 84.0])]);
    view.set_test_lines(2, &[("Summary", [72.0, 72.0, 160.0, 84.0])]);
    view.current_page = 9;
    let found = |view: &mut PdfView, what: &str| {
        let request = DocRequest {
            at: Some(text(what)),
            ..DocRequest::default()
        };
        call(view, request)
    };
    assert!(found(&mut view, "nothing like it").ends_with("text not found"));
    assert!(found(&mut view, "Summary").contains("found p3.t1"));
}

#[test]
fn a_reworded_text_is_taken_from_the_page_with_most_of_its_words_the_nearest_of_equal_ones() {
    let dir = tempfile::tempdir().expect("a temp dir");
    for (pages, want) in [
        // All four words are on the last page, three of them on the first.
        (["power draw falls", "Results", "power draw falls slowly"], "p3.t1"),
        (["power draw falls slowly", "Results", "power draw falls"], "p1.t1"),
        // As many on both: the first from the page shown.
        (["Results", "power draw falls", "power draw falls"], "p2.t1"),
    ] {
        let mut view = paper(dir.path());
        for (page, line) in pages.iter().enumerate() {
            view.set_test_lines(page, &[(line, [72.0, 72.0, 160.0, 84.0])]);
        }
        let request = DocRequest {
            at: Some(text("power is slowly falling as it draws")),
            ..DocRequest::default()
        };
        let answer = call(&mut view, request);
        assert!(answer.contains(&format!("found≈ {want}")), "{pages:?}: {answer}");
    }
}

#[test]
fn a_text_is_near_with_two_words_and_three_in_five_of_them_and_the_first_run_wins() {
    let lines = |all: &[&str]| all.iter().map(|&l| l.to_owned()).collect::<Vec<_>>();
    let two = lines(&["Intro", "the cost rises", "other", "rising costs"]);
    assert_eq!(
        highlight::find_near(&two, "rising costs"),
        Some((1, 1, 2)),
        "the first of two"
    );
    assert_eq!(highlight::find_near(&two, "costs"), None, "one word says too little");
    let ten = "alpha beta gamma delta epsilon zeta theta iota kappa lambda";
    assert_eq!(
        highlight::find_near(&lines(&["alpha beta gamma delta epsilon"]), ten),
        None
    );
    assert!(highlight::find_near(&lines(&["alpha beta gamma delta epsilon zeta"]), ten).is_some());
}

/// Review of 30 Dec, M2: "the cat and the dog with the hat" was marked, for its "the", "and" and "with".
#[test]
fn words_every_sentence_has_are_no_match_and_a_loose_match_is_shown_but_not_marked() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.set_test_lines(
        0,
        &[("The nodes and the racks with the most load", [72.0, 72.0, 300.0, 84.0])],
    );
    let mut mark = |what: &str| {
        let request = DocRequest {
            at: Some(text(what)),
            mark: Some(String::new()),
            ..DocRequest::default()
        };
        call(&mut view, request)
    };
    assert!(mark("the cat and the dog with the hat").contains("text not found"));
    let loose = mark("the most loaded racks and nodes");
    assert!(
        loose.contains("found≈ p1.t1") && loose.contains("not marked"),
        "{loose}"
    );
    assert_eq!(view.highlights, []);
}

/// Review of 30 Dec, L2: a second place on the page could not be reached, and "number 3" was found in "number 30".
#[test]
fn the_same_text_again_goes_to_its_next_place_and_a_number_is_not_found_in_a_longer_one() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let bbox = [72.0, 72.0, 160.0, 84.0];
    view.set_test_lines(
        0,
        &[
            ("sentence number 30", bbox),
            ("sentence number 3.", bbox),
            ("number 3 again", bbox),
        ],
    );
    let request = |mark: Option<&str>| DocRequest {
        at: Some(text("number 3")),
        mark: mark.map(str::to_owned),
        ..DocRequest::default()
    };
    for (mark, want) in [
        (None, "found p1.t2 "),
        (Some(""), "found p1.t2 "),
        (None, "found p1.t3 "),
        (Some(""), "found p1.t3 "),
        (None, "found p1.t2 "),
    ] {
        let answer = call(&mut view, request(mark));
        assert!(answer.contains(want), "{mark:?}: {answer}, not {want}");
    }
}

/// A page beside a text is where the search starts (L1), also when the page shown has the text too.
#[test]
fn a_search_starts_at_the_page_a_call_names() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    for page in 0..3 {
        view.set_test_lines(page, &[("Energy", [72.0, 72.0, 160.0, 84.0])]);
    }
    let mut from = |page| {
        let request = DocRequest {
            at: Some(text("energy")),
            from: Some(page),
            ..DocRequest::default()
        };
        call(&mut view, request)
    };
    assert!(from(1).contains("found p2.t1"));
    assert!(from(1).contains("found p2.t1"), "the page named, not the next place");
    assert!(from(3).ends_with("no page 4: 3 pages"));
}

/// The operator opened another file since the agent's last answer: what the agent meant to change was in the one before. It
/// is told once; the same call again works in the file he opened. Going and reading are not held up.
#[test]
fn a_change_meant_for_the_file_before_is_not_made_in_the_one_the_operator_opened() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let mark = || DocRequest {
        at: Some(text("Results")),
        mark: Some(String::new()),
        ..DocRequest::default()
    };
    assert!(call(&mut view, mark()).ends_with("marked"));
    view.path = Some(dir.path().join("his.pdf"));
    view.highlights.clear();
    let answer = call(&mut view, mark());
    assert_eq!(
        answer,
        "the operator opened his.pdf: nothing done; say it again to work in it"
    );
    assert_eq!(view.highlights, []);
    assert!(call(&mut view, mark()).ends_with("marked"));
    for (name, change) in [
        (
            "a.pdf",
            DocRequest {
                unmark: Some(String::new()),
                ..DocRequest::default()
            },
        ),
        (
            "b.pdf",
            DocRequest {
                copy: true,
                ..DocRequest::default()
            },
        ),
    ] {
        view.path = Some(dir.path().join(name));
        let answer = call(&mut view, change);
        assert!(
            answer.starts_with(&format!("the operator opened {name}: nothing done")),
            "{answer}"
        );
    }
    view.path = Some(dir.path().join("third.pdf"));
    let request = DocRequest {
        at: Some(Target::Page(0)),
        ..DocRequest::default()
    };
    assert_eq!(call(&mut view, request), "third.pdf p1/3 100%");
}

/// Review of 30 Dec, L4: a hundred marks were two thousand tokens.
#[test]
fn a_long_list_of_marks_starts_at_the_page_shown_and_is_cut() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    for n in 0..100 {
        view.highlights.push(Highlight {
            page: 2 - n % 3,
            lines: vec![n],
            quote: format!("mark {n}"),
            note: None,
            by: Some(highlight::AGENT.into()),
            color: None,
        });
    }
    view.current_page = 1;
    let request = DocRequest {
        read: Some(Read::Marks),
        ..DocRequest::default()
    };
    let list = call(&mut view, request);
    assert!(list.contains("your 100 marks: p2.t2 "), "{list}");
    assert!(list.ends_with("; 88 more, the next on p2"), "{list}");
    assert_eq!(list.matches(".t").count(), 12, "{list}");
}

#[test]
fn every_ligature_reads_as_its_letters() {
    for (word, letters, set) in [
        ("offer", "ff", '\u{FB00}'),
        ("find", "fi", '\u{FB01}'),
        ("flow", "fl", '\u{FB02}'),
        ("efficient", "ffi", '\u{FB03}'),
        ("waffle", "ffl", '\u{FB04}'),
    ] {
        let line = [word.replace(letters, &set.to_string())];
        assert_eq!(highlight::find(&line, word, 0), Some((0, 0)), "{word}");
    }
}

#[test]
fn a_mark_that_is_not_saved_says_so_and_another_error_does_not_stand_in_for_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let mark = || DocRequest {
        at: Some(text("Results")),
        mark: Some(String::new()),
        ..DocRequest::default()
    };
    let before = view.live_rev;
    view.error = Some("page 2 does not draw".into());
    assert!(call(&mut view, mark()).ends_with("· marked"));
    assert_ne!(view.live_rev, before, "the sheets are drawn again");
    view.notes_error = Some("the notes file does not read".into());
    let answer = call(&mut view, mark());
    assert!(
        answer.ends_with("· marked, not saved: the notes file does not read"),
        "{answer}"
    );
}

#[test]
fn the_selection_is_drawn_on_its_own_page_and_a_changed_mark_is_another_sheet() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.picked = Some((1, vec![0]));
    assert_eq!(view.page_marks(0), []);
    let marks = view.page_marks(1);
    assert_eq!(marks, [([72.0, 72.0, 140.0, 84.0], highlight::OPERATOR_COLOUR, false)]);
    let mut other = marks.clone();
    other[0].1 = [1, 2, 3];
    assert_ne!(super::marks_revision(&marks), super::marks_revision(&other));
}

#[test]
fn the_screen_says_the_page_and_the_selection_on_request() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    view.current_page = 1;
    view.picked = Some((1, vec![0]));
    let answer = call(
        &mut view,
        DocRequest {
            read: Some(Read::Screen),
            ..DocRequest::default()
        },
    );
    assert_eq!(answer, "paper.pdf p2/3 100% · selected p2.t1 \"Results\"");
}

#[test]
fn without_a_document_a_call_says_to_give_its_path() {
    let mut view = PdfView::new();
    let answer = call(
        &mut view,
        DocRequest {
            at: Some(text("x")),
            ..DocRequest::default()
        },
    );
    assert_eq!(answer, "no PDF is open: give its path");
}

#[cfg(unix)]
mod with_a_helper {
    use std::time::Instant;

    use spidair_tui::panel::side::SideView;

    use super::*;
    use crate::fake_helper;
    use crate::worker::Worker;

    /// The text of a page that is not there yet is asked for; the call is answered when it comes.
    #[test]
    fn a_search_waits_for_the_text_of_a_page_and_answers_when_it_comes() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = paper(dir.path());
        // The helper never answers a request about this file: the reply is handed to the view below.
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
        view.lines.remove(&2);
        view.boxes.remove(&2);
        let (reply, mut answer) = oneshot::channel();
        view.take_call(DocCall::new(
            DocRequest {
                at: Some(text("Appendix")),
                ..DocRequest::default()
            },
            reply,
        ));
        assert!(answer.try_recv().is_err(), "the call waits");
        assert!(view.asked_lines.contains(&2), "page 3's text is asked for");
        // A zoom sent beside the search waits for it, so it acts on the page the search went to.
        let (reply, mut zoomed) = oneshot::channel();
        view.take_call(DocCall::new(
            DocRequest {
                zoom: Some(Zoom::Out),
                ..DocRequest::default()
            },
            reply,
        ));
        assert!(zoomed.try_recv().is_err(), "the zoom waits behind the search");
        view.finish(Done {
            tag: Tag::Lines(view.generation, 2),
            reply: Ok(Reply {
                ok: true,
                text: Some("Appendix".into()),
                lines: Some(vec![TextLine {
                    text: "Appendix".into(),
                    bbox: [72.0, 90.0, 150.0, 102.0],
                    chars: Vec::new(),
                }]),
                ..Reply::default()
            }),
        });
        view.serve_calls();
        let answer = answer.try_recv().expect("answered");
        assert_eq!(answer, "hang.pdf p3/3 100% · found p3.t1 \"Appendix\"");
        assert_eq!(zoomed.try_recv().expect("answered after it"), "hang.pdf p3/3 75%");
    }

    /// While the file is read again its notes are put together with the marks in it: a mark made before that would go.
    #[test]
    fn a_call_waits_while_the_file_is_read_again_and_the_screen_polls_for_it_with_the_tab_hidden() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = paper(dir.path());
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
        view.lines.remove(&2);
        view.request_lines(2);
        view.noted = Some(highlight::Notes::default());
        let now = Instant::now();
        assert_eq!(
            view.deadline_shown(now, false),
            None,
            "a hidden tab with no call waits for nothing"
        );
        let (reply, mut answer) = oneshot::channel();
        let request = DocRequest {
            at: Some(Target::Page(0)),
            ..DocRequest::default()
        };
        view.take_call(DocCall::new(request, reply));
        assert!(answer.try_recv().is_err(), "the call waits");
        assert!(view.deadline_shown(now, false).is_some());
    }

    /// A highlight kept in the notes file is drawn once the text of its page is there, which is asked for with the page.
    #[test]
    fn the_text_of_a_page_with_a_kept_highlight_is_asked_for() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = paper(dir.path());
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
        view.lines.clear();
        view.highlights.push(Highlight {
            page: 1,
            lines: vec![0],
            quote: "Results".into(),
            note: None,
            by: None,
            color: None,
        });
        let layout = Layout::new(&view.pages, 80, (10, 20), 100);
        view.set_sheets(0, &layout);
        assert!(view.asked_lines.is_empty(), "no highlight on it");
        view.set_sheets(1, &layout);
        assert!(view.asked_lines.contains(&1));
    }

    /// A view on `hang.pdf`, whose page 3 has still to be read, with a call that marks a text there: it waits.
    fn a_waiting_mark(dir: &Path) -> (PdfView, oneshot::Receiver<String>) {
        let mut view = paper(dir);
        view.path = Some(dir.join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir)));
        view.lines.remove(&2);
        let (reply, mut answer) = oneshot::channel();
        let request = DocRequest {
            at: Some(text("Appendix")),
            mark: Some(String::new()),
            zoom: Some(Zoom::In),
            ..DocRequest::default()
        };
        view.take_call(DocCall::new(request, reply));
        assert!(answer.try_recv().is_err(), "the call waits");
        (view, answer)
    }

    /// Page 3's text comes, with the text looked for.
    fn page_three_comes(view: &mut PdfView) {
        view.finish(Done {
            tag: Tag::Lines(view.generation, 2),
            reply: Ok(Reply {
                ok: true,
                text: Some("Appendix".into()),
                ..Reply::default()
            }),
        });
        view.serve_calls();
    }

    /// Review of 30 Dec, B3: `Esc` ended the tool, and the tab went to the text and marked it all the same.
    #[test]
    fn a_call_that_was_stopped_while_it_waited_does_nothing() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, answer) = a_waiting_mark(dir.path());
        drop(answer);
        page_three_comes(&mut view);
        assert!(view.highlights.is_empty(), "nothing is marked");
        assert_eq!((view.goto, view.zoom), (None, 100), "the view stays where it was");
        assert!(view.calls.is_empty());
    }

    /// Review of 30 Dec, B4: the operator opened another PDF during a search, and the mark went into that one.
    #[test]
    fn a_search_ends_when_the_operator_opens_another_file() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, mut answer) = a_waiting_mark(dir.path());
        let his = dir.path().join("his.pdf");
        view.open_path(&his);
        view.noted = None;
        view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 3];
        for page in 0..3 {
            view.set_test_lines(page, &[("Appendix", [72.0, 72.0, 160.0, 84.0])]);
        }
        view.serve_calls();
        assert!(view.highlights.is_empty(), "nothing is marked in his file");
        assert_eq!(view.path.as_deref(), Some(his.as_path()));
        let answer = answer.try_recv().expect("answered");
        assert!(
            answer.contains("his.pdf") && answer.contains("nothing done"),
            "{answer}"
        );
    }

    /// The operator turns pages while a search waits: it goes on from where it began.
    #[test]
    fn a_waiting_search_goes_on_from_where_it_began() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = paper(dir.path());
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
        view.set_test_lines(0, &[("Appendix", [72.0, 72.0, 160.0, 84.0])]);
        view.lines.remove(&2);
        view.current_page = 1;
        let (reply, mut answer) = oneshot::channel();
        let request = DocRequest {
            at: Some(text("Appendix")),
            ..DocRequest::default()
        };
        view.take_call(DocCall::new(request, reply));
        assert!(answer.try_recv().is_err(), "the call waits");
        view.current_page = 0;
        page_three_comes(&mut view);
        let answer = answer.try_recv().expect("answered");
        assert!(answer.contains("found p3."), "{answer}");
    }

    /// The file is read again while its copy is written: nothing more comes of the copy, and the call ends.
    #[test]
    fn a_copy_of_a_file_that_was_read_again_ends_the_call() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = paper(dir.path());
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
        let (reply, mut answer) = oneshot::channel();
        let request = DocRequest {
            copy: true,
            ..DocRequest::default()
        };
        view.take_call(DocCall::new(request, reply));
        assert!(answer.try_recv().is_err(), "the answer waits for the file");
        view.copying = None;
        view.serve_calls();
        let answer = answer.try_recv().expect("answered");
        assert!(
            answer.ends_with("no word of the copy: the PDF was read again"),
            "{answer}"
        );
    }

    /// Review of 30 Dec, M1: the copy replaced a file that was there, and "writing…" was said before it was known.
    #[test]
    fn a_copy_takes_a_free_name_and_the_answer_is_what_came_of_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let helper = fake_helper::link_in(dir.path());
        let mut view = paper(dir.path());
        view.path = Some(dir.path().join("hang.pdf"));
        view.worker = Some(Worker::spawn(helper.clone()));
        for taken in ["hang.annotated.pdf", "hang.annotated-2.pdf"] {
            std::fs::write(dir.path().join(taken), "his").expect("written");
        }
        for (reply, said) in [
            (
                Ok(Reply {
                    ok: true,
                    text: Some("0".into()),
                    ..Reply::default()
                }),
                "0 marks and notes in hang.annotated-3.pdf",
            ),
            (Err("the disk is full".to_owned()), "no copy: the disk is full"),
        ] {
            let (answer, mut answered) = oneshot::channel();
            let request = DocRequest {
                copy: true,
                ..DocRequest::default()
            };
            view.take_call(DocCall::new(request, answer));
            assert!(answered.try_recv().is_err(), "the answer waits for the file");
            let asked = fake_helper::requests_with(&helper, "annotated");
            assert!(
                asked.iter().any(|line| line.contains("hang.annotated-3.pdf")),
                "{asked:?}"
            );
            view.finish(Done {
                tag: Tag::Export(view.generation),
                reply,
            });
            view.serve_calls();
            let answer = answered.try_recv().expect("answered");
            assert!(answer.ends_with(said), "{answer}");
        }
    }
}

/// A file read again may be shorter than the place shown: the search starts at its last page.
#[test]
fn a_search_from_far_past_the_end_starts_at_the_last_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    for page in 0..3 {
        view.set_test_lines(page, &[("Energy", [72.0, 72.0, 160.0, 84.0])]);
    }
    view.current_page = 9;
    let request = DocRequest {
        at: Some(text("energy")),
        ..DocRequest::default()
    };
    let answer = call(&mut view, request);
    assert!(answer.contains("found p3.t1"), "{answer}");
}

/// A sentence said in other words (by voice) is found where most of its words are, and the answer says so with `≈`.
#[test]
fn a_sentence_in_other_words_is_found_where_most_of_its_words_are() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let answer = call(
        &mut view,
        DocRequest {
            at: Some(text("the energy per request falling with batches")),
            mark: Some(String::new()),
            ..DocRequest::default()
        },
    );
    assert!(answer.contains(" · found≈ p2.t2–t3 "), "{answer}");
    assert!(answer.contains(" · not marked"), "{answer}");
    let lines: Vec<String> = ["Results", "of the run", "Energy use"].map(str::to_owned).to_vec();
    assert_eq!(
        highlight::find_near(&lines, "results of the whole run"),
        Some((0, 1, 2))
    );
    assert_eq!(highlight::find_near(&lines, "a different sentence altogether"), None);
    assert_eq!(
        highlight::find_near(&lines, "energy"),
        None,
        "one word is not enough to guess"
    );
}

/// A proposal is looked for on the page by what its source prints, and the view goes to the newest one.
#[test]
fn the_view_goes_to_the_newest_proposal_of_a_source_beside_the_pdf() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let source = dir.path().join("paper.tex");
    let change = |old: &str| (source.clone(), old.to_owned());
    let stranger = (Path::new("/elsewhere/x.tex").to_path_buf(), "Results".to_owned());
    view.show_proposed(&[stranger, change("\\par")]);
    assert!(view.proposed.is_empty() && view.notice.is_none() && view.goto.is_none());

    let seen = view.live_rev;
    view.show_proposed(&[change("\\section{Results}")]);
    assert_eq!(view.proposed, ["Results"]);
    assert_eq!(view.goto, Some(1));
    assert_ne!(view.live_rev, seen, "drawn again");
    assert!(view.notice.as_deref().is_some_and(|said| said.starts_with("proposed:")));

    // The same ones again move nothing.
    let (seen, _) = (view.live_rev, view.goto.take());
    view.show_proposed(&[change("\\section{Results}")]);
    assert_eq!((view.live_rev, view.goto), (seen, None));

    view.show_proposed(&[change("\\section{Results}"), change("Conclusion")]);
    assert_eq!(view.goto, Some(2));
    assert_ne!(view.live_rev, seen);

    view.show_proposed(&[]);
    assert!(view.proposed.is_empty() && view.notice.is_none());
}

#[test]
fn a_proposed_text_is_where_it_stands_else_on_the_first_page_with_most_of_its_words() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let pages = |view: &mut PdfView, lines: [&str; 3]| {
        for (page, line) in lines.iter().enumerate() {
            view.set_test_lines(page, &[(line, [72.0, 72.0, 160.0, 84.0])]);
        }
        view.proposed_spot("power is slowly falling as it draws")
            .map(|(page, ..)| page)
    };
    assert_eq!(
        pages(&mut view, ["power draw falls", "x", "power draw falls slowly"]),
        Some(2)
    );
    assert_eq!(
        pages(&mut view, ["power draw falls slowly", "x", "power draw falls"]),
        Some(0)
    );
    assert_eq!(pages(&mut view, ["x", "power draw falls", "power draw falls"]), Some(1));
    assert_eq!(pages(&mut view, ["x", "y", "z"]), None);
}

#[test]
fn latex_source_is_read_as_the_page_prints_it() {
    let source = "\\section{Results} of \\emph{one} run % not this\n50\\% more~nodes\\,here\\\\ $x_2$ `q` #*\nlast\\";
    assert_eq!(
        super::agent::page_words(source),
        "Results of one run 50% more nodeshere x2 q last"
    );
    assert_eq!(super::agent::page_words("\\textbf {a}\n\n\\noindent"), "a");
}

/// A click of `p` in the source goes to the page and place `SyncTeX` recorded; the proposals box their lines.
#[test]
fn a_source_line_is_gone_to_and_a_proposal_boxes_its_lines_on_its_page_only() {
    use std::io::Write as _;

    use spidair_tui::panel::side::SideView as _;
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = paper(dir.path());
    let pdf = dir.path().join("paper.pdf");
    assert_eq!(view.open_document(), Some(pdf.as_path()));
    let source = dir.path().join("paper.tex");
    assert!(!view.show_source_line(&source, 1), "no SyncTeX file");
    let file = std::fs::File::create(dir.path().join("paper.synctex.gz")).expect("create");
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let records = format!("Input:1:{}\nUnit:65781.76\n{{3\nx1,7:72,200\n}}3\n", source.display());
    gz.write_all(records.as_bytes()).expect("write");
    gz.finish().expect("finish");
    assert!(view.show_source_line(&source, 7));
    assert_eq!(view.goto, Some(2));
    assert!((view.goto_y - 190.0).abs() < 0.1, "{}", view.goto_y);

    view.show_proposals(&[(source, "Conclusion".to_owned())]);
    let boxed = |view: &PdfView, page| view.page_marks(page).len();
    assert_eq!((boxed(&view, 0), boxed(&view, 1), boxed(&view, 2)), (0, 0, 1));
}
