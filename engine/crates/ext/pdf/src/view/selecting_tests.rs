use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use spidair_pdf::wire::{Reply, TextLine};
use spidair_tui::panel::side::{SideView, ViewRequest};
use spidair_tui::prompt_frame::icons::IconMode;

use super::super::PdfView;
use super::super::marking_tests::{H, W, click, drag, key, keys, paint, view_in};
use super::copy_text;
use crate::fake_helper;
use crate::highlight::Span;
use crate::worker::Worker;

/// A view whose first page has two lines of text over its upper half.
fn with_text(dir: &tempfile::TempDir) -> PdfView {
    let mut view = view_in(dir);
    view.top = 0;
    paint(&mut view, IconMode::Unicode);
    let (w, h) = (view.pages[0].w, view.pages[0].h);
    view.set_test_lines(
        0,
        &[
            ("first line", [0.0, 0.0, w, h / 4.0]),
            ("second one", [0.0, h / 4.0, w, h / 2.0]),
        ],
    );
    view
}

fn lines(text: &[&str]) -> Vec<String> {
    text.iter().map(|&l| l.to_owned()).collect()
}

#[test]
fn a_copy_across_lines_joins_them_and_mends_a_broken_word() {
    let page = lines(&[
        "The exam-",
        "ple of a well\u{2}",
        "known ef-",
        "Fect, pages 3-",
        "7 here",
    ]);
    let all = Span {
        first: 0,
        start: 4,
        last: 4,
        end: 6,
    };
    assert_eq!(
        copy_text(&page, all),
        "example of a wellknown ef- Fect, pages 3- 7 here"
    );
    let part = Span {
        first: 1,
        start: 4,
        last: 1,
        end: 8,
    };
    assert_eq!(copy_text(&page, part), "of a");
}

#[test]
fn a_drag_from_text_copies_it_and_leaves_the_page_where_it_was() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_text(&dir);
    let area = view.page_area(view.body);
    let middle = area.x + area.width / 2;
    let below = (area.y..area.bottom())
        .find(|&row| {
            view.peek_point(middle, row)
                .is_some_and(|(_, [_, y])| y > view.pages[0].h * 0.3)
        })
        .expect("a row of the second line");
    drag(&mut view, (middle - 8, area.y + 1), (middle + 8, below));
    assert_eq!(view.top, 0);
    assert!(matches!(view.take_request(), Some(ViewRequest::CopyText(t)) if t == "first line second one"));
    assert_eq!(view.page_marks(0).len(), 2, "what was copied stays marked");
}

#[test]
fn a_drag_from_blank_paper_moves_the_page_and_copies_nothing() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_text(&dir);
    let area = view.page_area(view.body);
    let middle = area.x + area.width / 2;
    drag(&mut view, (middle, area.bottom() - 2), (middle, area.y + 2));
    assert!(view.top > 0);
    assert!(view.take_request().is_none());
    assert_eq!(view.page_marks(0).len(), 0);
}

/// A view with one character to a cell: each line is (text, column and row in the page area), and its box is its row.
fn in_cells(dir: &tempfile::TempDir, lines: &[(&str, u16, u16)]) -> PdfView {
    let mut view = view_in(dir);
    view.top = 0;
    paint(&mut view, IconMode::Unicode);
    let scale = view.page_scale(0).expect("drawn");
    let cell = view.layout.as_ref().expect("drawn").cell;
    let (w, h) = (f32::from(cell.0) / scale, f32::from(cell.1) / scale);
    let mut placed = Vec::new();
    let mut chars = Vec::new();
    for &(text, column, row) in lines {
        let left = |at: usize| f32::from(column + u16::try_from(at).expect("short")) * w;
        let count = text.chars().count();
        let bbox = [left(0), f32::from(row) * h, left(count), f32::from(row + 1) * h];
        placed.push((text, bbox));
        chars.push((0..count).map(|at| [left(at), left(at + 1)]).collect());
    }
    view.set_test_lines(0, &placed);
    view.chars.insert(0, chars);
    view
}

/// Drags between two cells of the page area and gives what was copied.
fn copied(view: &mut PdfView, from: (u16, u16), to: (u16, u16)) -> String {
    let area = view.page_area(view.body);
    let at = |(column, row): (u16, u16)| (area.x + column, area.y + row);
    drag(view, at(from), at(to));
    match view.take_request() {
        Some(ViewRequest::CopyText(text)) => text,
        other => panic!("nothing was copied: {other:?}"),
    }
}

#[test]
fn a_drag_copies_the_characters_from_the_cell_pressed_to_the_cell_released_on() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 2), ("klmnopqrst", 5, 3)]);
    assert_eq!(copied(&mut view, (7, 2), (10, 2)), "cdef");
    assert_eq!(copied(&mut view, (10, 2), (7, 2)), "cdef", "backwards too");
    assert_eq!(copied(&mut view, (7, 3), (10, 3)), "mnop", "the line under the pointer");
    assert_eq!(copied(&mut view, (12, 2), (6, 3)), "hij kl");
}

#[test]
fn a_drag_past_the_edges_of_the_pages_selects_to_the_edge() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 2)]);
    let area = view.page_area(view.body);
    let (x, y) = (area.x, area.y);
    drag(&mut view, (x + 7, y + 2), (area.right(), area.bottom()));
    assert!(matches!(view.take_request(), Some(ViewRequest::CopyText(t)) if t == "cdefghij"));
}

/// The pointer between lines takes the nearer one, so a selection does not jump to a column beside the one it is in.
#[test]
fn a_pointer_just_off_a_line_selects_on_that_line_and_not_on_one_far_away() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 2), ("klmnopqrst", 30, 10)]);
    assert_eq!(copied(&mut view, (7, 2), (9, 3)), "cdefghij", "just under it");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 10), ("klmnopqrst", 30, 2)]);
    assert_eq!(copied(&mut view, (9, 10), (8, 9)), "abcde", "just over it");
}

#[test]
fn a_release_in_the_gap_takes_the_line_it_is_nearer_to() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 2), ("klmnopqrst", 5, 20)]);
    assert_eq!(
        copied(&mut view, (7, 2), (9, 6)),
        "cdefghij",
        "four rows under the first, fourteen over the second"
    );
}

#[test]
fn a_selection_that_ends_over_the_next_line_marks_nothing_on_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = in_cells(&dir, &[("abcdefghij", 5, 2), ("klmnopqrst", 5, 6)]);
    assert_eq!(copied(&mut view, (7, 2), (9, 5)), "cdefghij");
    assert_eq!(view.page_marks(0).len(), 1);
}

#[test]
fn the_characters_before_a_point_are_those_whose_middle_is_left_of_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.set_test_lines(0, &[("abcd", [10.0, 20.0, 50.0, 30.0])]);
    let edges = |at: u8| {
        let left = 10.0 + 10.0 * f32::from(at);
        [left, left + 10.0]
    };
    view.chars.insert(0, vec![(0..4).map(edges).collect()]);
    let before = |view: &PdfView, x, y| view.caret(0, 0, [x, y]);
    assert_eq!(
        before(&view, 25.0, 25.0),
        1,
        "the middle under the point is not before it"
    );
    assert_eq!(before(&view, 26.0, 25.0), 2);
    assert_eq!(before(&view, 99.0, 19.0), 0, "over the line");
    assert_eq!(before(&view, 0.0, 31.0), 4, "under it");
    assert_eq!(before(&view, 26.0, 20.0), 2, "its top edge is on it");
    assert_eq!(before(&view, 26.0, 30.0), 2, "and its bottom edge");
    // A helper that sent no character edges: all of the line right of its middle, none left of it.
    view.chars.insert(0, vec![Vec::new()]);
    assert_eq!(before(&view, 31.0, 25.0), 4);
    assert_eq!(before(&view, 30.0, 25.0), 0);
}

#[test]
fn the_text_of_a_page_on_show_is_asked_for_before_a_press() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    // The helper never answers a request about this file.
    view.path = Some(dir.path().join("hang.pdf"));
    view.worker = Some(Worker::spawn(fake_helper::link_in(dir.path())));
    assert!(!view.asked_lines.contains(&0));
    paint(&mut view, IconMode::Unicode);
    assert!(view.asked_lines.contains(&0));
}

#[test]
fn a_helper_that_sends_no_line_boxes_still_gives_the_pages_lines() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let reply = |lines| {
        Ok(Reply {
            ok: true,
            text: Some("one\n\n two ".into()),
            lines,
            ..Reply::default()
        })
    };
    for none in [None, Some(Vec::new())] {
        let mut view = view_in(&dir);
        view.lines_done(0, reply(none));
        assert_eq!(view.page_lines(0), ["one", "two"]);
    }
    let mut view = view_in(&dir);
    let line = TextLine {
        text: "boxed".into(),
        bbox: [1.0, 2.0, 3.0, 4.0],
        chars: Vec::new(),
    };
    view.lines_done(0, reply(Some(vec![line])));
    assert_eq!(view.page_lines(0), ["boxed"]);
    assert_eq!(view.boxes[&0], [[1.0, 2.0, 3.0, 4.0]]);
}

#[test]
fn highlight_mode_takes_no_press_on_a_page_without_text() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "h");
    paint(&mut view, IconMode::Unicode);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 30,
        row: 12,
        modifiers: KeyModifiers::NONE,
    };
    let area = Rect::new(0, 0, W, H);
    assert!(!view.grabs_press(press, area), "the drag is the panel's");
    view.set_test_lines(0, &[("a line", [0.0, 0.0, 100.0, 20.0])]);
    assert!(view.grabs_press(press, area));
}

/// The drag of [`a_drag_from_text_copies_it_and_leaves_the_page_where_it_was`], its copy taken.
fn with_selection(dir: &tempfile::TempDir) -> PdfView {
    let mut view = with_text(dir);
    let area = view.page_area(view.body);
    let middle = area.x + area.width / 2;
    let below = (area.y..area.bottom())
        .find(|&row| {
            view.peek_point(middle, row)
                .is_some_and(|(_, [_, y])| y > view.pages[0].h * 0.3)
        })
        .expect("a row of the second line");
    drag(&mut view, (middle - 8, area.y + 1), (middle + 8, below));
    view.take_request();
    view
}

const QUOTE: &str = "[paper.pdf p1 p1.t1–t2] \"first line second one\"";

#[test]
fn c_sends_the_selected_text_to_the_prompt_as_a_quote() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_selection(&dir);
    keys(&mut view, "c");
    assert_eq!(view.take_request(), Some(ViewRequest::CommentQuote(QUOTE.into())));
    assert_eq!(view.page_marks(0).len(), 0, "the selection is gone with its quote");
}

#[test]
fn y_approves_the_selected_text() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_selection(&dir);
    keys(&mut view, "y");
    let sent = format!("{QUOTE} — OK, approved.");
    assert_eq!(view.take_request(), Some(ViewRequest::ApproveQuote(sent)));
}

#[test]
fn the_buttons_beside_a_selection_show_their_keys_and_take_a_click() {
    for (label, approves) in [(" Comment c ", false), (" OK y ", true)] {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = with_selection(&dir);
        let screen = paint(&mut view, IconMode::Unicode);
        let (row, byte) = screen
            .iter()
            .enumerate()
            .find_map(|(row, line)| Some((row, line.find(label)?)))
            .unwrap_or_else(|| panic!("no {label:?} in {screen:#?}"));
        let column = screen[row][..byte].chars().count() + 1;
        let at = (
            u16::try_from(column).expect("a column"),
            u16::try_from(row).expect("a row"),
        );
        click(&mut view, at);
        let request = view.take_request();
        match request {
            Some(ViewRequest::ApproveQuote(_)) if approves => {}
            Some(ViewRequest::CommentQuote(_)) if !approves => {}
            other => panic!("{label:?} gave {other:?}"),
        }
        assert!(!paint(&mut view, IconMode::Unicode).concat().contains(" Comment c "));
    }
}

#[test]
fn without_a_selection_there_are_no_buttons_and_esc_drops_one() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_text(&dir);
    assert!(!paint(&mut view, IconMode::Unicode).concat().contains(" Comment c "));
    keys(&mut view, "cy");
    assert_eq!(view.take_request(), None);
    let mut view = with_selection(&dir);
    assert!(view.takes_esc());
    key(&mut view, KeyCode::Esc);
    assert_eq!(view.page_marks(0).len(), 0);
    assert!(!view.takes_esc());
}

#[test]
fn a_quote_names_the_source_line_synctex_places_there_when_its_words_are_not_in_the_source() {
    use std::io::Write;
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_selection(&dir);
    let tex = dir.path().join("paper.tex");
    std::fs::write(&tex, "\\section{x}\n").expect("written");
    let (w, h) = (view.pages[0].w, view.pages[0].h);
    // One position in the first line, in scaled points.
    let sp = |points: f32| (f64::from(points) * 65_781.76).round();
    let records = format!(
        "SyncTeX Version:1\nInput:1:{}\nUnit:1\nMagnification:1000\n{{1\nx1,7:{},{}\n}}1\n",
        tex.display(),
        sp(w / 2.0),
        sp(h / 8.0),
    );
    let file = std::fs::File::create(dir.path().join("paper.synctex.gz")).expect("created");
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    gz.write_all(records.as_bytes()).expect("written");
    gz.finish().expect("finished");
    // The whole page's height is more than `SyncTeX`'s reach: a line box about the position.
    view.set_test_lines(0, &[("first line", [0.0, h / 8.0 - 8.0, w, h / 8.0 + 2.0])]);
    view.text_selection = Some((
        0,
        Span {
            first: 0,
            start: 0,
            last: 0,
            end: 10,
        },
    ));
    keys(&mut view, "c");
    assert_eq!(
        view.take_request(),
        Some(ViewRequest::CommentQuote(
            "[paper.pdf p1 p1.t1 → paper.tex:7] \"first line\"".into()
        ))
    );
}
