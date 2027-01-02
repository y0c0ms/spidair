//! Drawing on a page through the view, with the mouse and the keys: what is drawn, selected, changed, undone and saved.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_pdf::annot::{Annot, Shape};
use spidair_pdf::store::Signed;
use spidair_pdf::wire::{PageSize, Reply};
use spidair_tui::panel::cell::cell_px;
use spidair_tui::panel::side::{RenderCtx, SideView};
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::Theme;
use tempfile::TempDir;

use super::PdfView;
use crate::highlight::{self, Notes};
use crate::marks::Marks;
use crate::shapes::Tool;

pub(super) const W: u16 = 60;
pub(super) const H: u16 = 30;

/// A view on a one-page document in `dir`, drawn once. No helper runs.
pub(super) fn view_in(dir: &TempDir) -> PdfView {
    let mut view = PdfView::new();
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }];
    view.path = Some(dir.path().join("paper.pdf"));
    paint(&mut view, IconMode::Unicode);
    view
}

pub(super) fn paint(view: &mut PdfView, icons: IconMode) -> Vec<String> {
    let area = Rect::new(0, 0, W, H);
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &Theme::default(),
        low_motion: true,
        now: Instant::now(),
        icons,
    };
    view.render(area, &mut buf, &cx);
    (0..H)
        .map(|y| (0..W).map(|x| buf[(x, y)].symbol().to_owned()).collect())
        .collect()
}

pub(super) fn key(view: &mut PdfView, code: KeyCode) -> bool {
    view.on_key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(super) fn keys(view: &mut PdfView, typed: &str) {
    for c in typed.chars() {
        key(view, KeyCode::Char(c));
    }
}

pub(super) fn mouse(view: &mut PdfView, kind: MouseEventKind, (column, row): (u16, u16), modifiers: KeyModifiers) {
    let ev = MouseEvent {
        kind,
        column,
        row,
        modifiers,
    };
    let wheel = Wheel::default();
    view.on_mouse(ev, Rect::new(0, 0, W, H), wheel);
}

fn drag_with(view: &mut PdfView, from: (u16, u16), to: (u16, u16), modifiers: KeyModifiers) {
    mouse(view, MouseEventKind::Down(MouseButton::Left), from, modifiers);
    mouse(view, MouseEventKind::Drag(MouseButton::Left), to, modifiers);
    mouse(view, MouseEventKind::Up(MouseButton::Left), to, modifiers);
}

pub(super) fn drag(view: &mut PdfView, from: (u16, u16), to: (u16, u16)) {
    drag_with(view, from, to, KeyModifiers::NONE);
}

pub(super) fn click(view: &mut PdfView, at: (u16, u16)) {
    mouse(view, MouseEventKind::Down(MouseButton::Left), at, KeyModifiers::NONE);
    mouse(view, MouseEventKind::Up(MouseButton::Left), at, KeyModifiers::NONE);
}

/// Chooses `tool` with the keys: the menu, then its letter.
pub(super) fn choose(view: &mut PdfView, tool: Tool) {
    key(view, KeyCode::Char('s'));
    key(view, KeyCode::Char('a'));
    key(view, KeyCode::Char(tool.key()));
}

pub(super) fn only(view: &PdfView) -> &Annot {
    assert_eq!(view.marks.all().len(), 1, "one mark: {:?}", view.marks.all());
    &view.marks.all()[0]
}

fn size(mark: &Annot) -> (f32, f32) {
    let [left, top, right, bottom] = mark.bounds();
    (right - left, bottom - top)
}

/// The cell where `text` starts on the screen.
pub(super) fn find(rows: &[String], text: &str) -> (u16, u16) {
    let (y, row) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.contains(text))
        .unwrap_or_else(|| panic!("no {text:?} on the screen:\n{}", rows.join("\n")));
    let byte = row.find(text).expect("found above");
    let x = row[..byte].chars().count();
    (u16::try_from(x).expect("a column"), u16::try_from(y).expect("a row"))
}

#[test]
fn a_click_on_the_button_opens_the_menu_and_a_click_on_a_shape_draws_with_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let rows = paint(&mut view, IconMode::Unicode);
    click(&mut view, find(&rows, "Shapes"));
    let rows = paint(&mut view, IconMode::Unicode);
    for tool in Tool::ALL {
        assert!(
            rows.iter().any(|r| r.contains(tool.name())),
            "{} is in the menu",
            tool.name()
        );
    }
    click(&mut view, find(&rows, "Arrow"));
    let rows = paint(&mut view, IconMode::Unicode);
    assert!(!rows.iter().any(|r| r.contains("Text box")), "the menu is closed");
    assert!(rows[0].contains("→ Shapes"), "the button shows the arrow: {}", rows[0]);
    drag(&mut view, (10, 8), (30, 14));
    assert!(matches!(only(&view).shape, Shape::Line { arrow: true, .. }));
}

#[test]
fn the_menu_works_by_keys_and_closes_on_esc_and_on_a_press_beside_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    key(&mut view, KeyCode::Char('a'));
    assert!(view.shapes.is_open() && view.takes_esc());
    key(&mut view, KeyCode::Down);
    key(&mut view, KeyCode::Enter);
    assert_eq!((view.shapes.tool, view.shapes.is_open()), (Tool::Ellipse, false));
    key(&mut view, KeyCode::Char('a'));
    key(&mut view, KeyCode::Esc);
    assert!(!view.shapes.is_open());
    assert_eq!(view.shapes.tool, Tool::Ellipse, "esc changes nothing");
    key(&mut view, KeyCode::Char('a'));
    paint(&mut view, IconMode::Unicode);
    click(&mut view, (50, 25));
    assert!(!view.shapes.is_open(), "a press beside the menu closes it");
    assert!(view.marks.all().is_empty(), "and draws nothing");
    key(&mut view, KeyCode::Char('a'));
    view.lost_focus();
    assert!(!view.shapes.is_open(), "a press outside the panel closes it too");
}

#[test]
fn each_shape_is_drawn_by_a_drag_and_shift_makes_it_regular() {
    let dir = tempfile::tempdir().expect("a temp dir");
    for tool in [Tool::Rectangle, Tool::Ellipse] {
        let mut view = view_in(&dir);
        choose(&mut view, tool);
        drag(&mut view, (10, 5), (40, 9));
        let shape = &only(&view).shape;
        assert!(
            matches!(
                (tool, shape),
                (Tool::Rectangle, Shape::Rect { .. }) | (Tool::Ellipse, Shape::Ellipse { .. })
            ),
            "{tool:?} draws its own shape: {shape:?}"
        );
        let (w, h) = size(only(&view));
        assert!(w > h * 1.5, "{tool:?} is as wide as the drag: {w} x {h}");
        let mut view = view_in(&dir);
        choose(&mut view, tool);
        drag_with(&mut view, (10, 5), (40, 9), KeyModifiers::SHIFT);
        let (w, h) = size(only(&view));
        assert!((w - h).abs() < 0.01, "{tool:?} with shift is even: {w} x {h}");
    }
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Line);
    drag_with(&mut view, (10, 5), (40, 6), KeyModifiers::SHIFT);
    assert!(matches!(only(&view).shape, Shape::Line { arrow: false, .. }));
    assert!(size(only(&view)).1 < 0.01, "a line with shift is level");
}

#[test]
fn the_menu_switch_makes_shapes_regular_where_shift_does_not_arrive() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "asr");
    drag(&mut view, (10, 5), (40, 9));
    let (w, h) = size(only(&view));
    assert!((w - h).abs() < 0.01, "a square: {w} x {h}");
}

#[test]
fn a_tick_and_a_cross_are_placed_by_a_click() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Tick);
    click(&mut view, (20, 10));
    assert!(matches!(&only(&view).shape, Shape::Ink { strokes } if strokes.len() == 1));
    choose(&mut view, Tool::Cross);
    click(&mut view, (40, 20));
    assert!(matches!(&view.marks.all()[1].shape, Shape::Ink { strokes } if strokes.len() == 2));
}

#[test]
fn the_colour_the_width_and_the_fill_go_on_the_next_shape() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "a5f++r");
    drag(&mut view, (10, 5), (40, 9));
    let mark = only(&view);
    assert_eq!(mark.color, crate::ink::DEFAULT_COLOURS[4]);
    assert!(mark.filled);
    assert_eq!(view.pen.width_px, 5);
    // 5 pixels at the fitted width: the 612 pt page is 58 cells wide.
    let points = 5.0 * 612.0 / f32::from(58 * cell_px().0);
    assert!((mark.width - points).abs() < 0.01, "{} is not {points}", mark.width);
}

#[test]
fn a_shape_is_moved_resized_changed_and_deleted_and_each_is_undone() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Rectangle);
    drag(&mut view, (10, 5), (30, 12));
    let first = only(&view).clone();
    assert!(view.marks.selected().is_some(), "it is selected, to be adjusted");
    // Its left side moves it.
    key(&mut view, KeyCode::Char('s'));
    drag(&mut view, (10, 8), (15, 10));
    let moved = only(&view).clone();
    let ((w, h), (moved_w, moved_h)) = (size(&first), size(&moved));
    assert!(
        (w - moved_w).abs() < 0.01 && (h - moved_h).abs() < 0.01,
        "the same size"
    );
    assert!(moved.bounds()[0] > first.bounds()[0]);
    // Its bottom right corner resizes it.
    drag(&mut view, (35, 14), (45, 20));
    let resized = only(&view).clone();
    assert!(size(&resized).0 > size(&moved).0, "wider: {resized:?}");
    key(&mut view, KeyCode::Char('f'));
    assert!(only(&view).filled);
    key(&mut view, KeyCode::Char('3'));
    assert_eq!(only(&view).color, crate::ink::DEFAULT_COLOURS[2]);
    key(&mut view, KeyCode::Right);
    key(&mut view, KeyCode::Delete);
    assert_eq!(view.marks.to_vec(), Vec::new());
    for _ in 0..4 {
        key(&mut view, KeyCode::Char('u'));
    }
    assert_eq!(
        *only(&view),
        resized,
        "the delete, the nudge, the colour and the fill are taken back"
    );
    keys(&mut view, "uu");
    assert_eq!(*only(&view), first);
    key(&mut view, KeyCode::Char('U'));
    assert_eq!(*only(&view), moved, "and made again");
    let saved = highlight::load(&dir.path().join("paper.pdf")).expect("the notes read");
    assert_eq!(saved.marks, vec![moved], "every step is in the notes file");
}

#[test]
fn a_pen_stroke_is_selected_by_a_click_in_scroll_mode_and_let_go_beside_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    key(&mut view, KeyCode::Char('p'));
    drag(&mut view, (10, 5), (30, 5));
    key(&mut view, KeyCode::Char('s'));
    let press = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let body = Rect::new(0, 0, W, H);
    assert!(
        view.grabs_press(press(20, 5), body),
        "a press on the stroke is the view's"
    );
    assert!(
        view.grabs_press(press(20, 20), body),
        "one on the bare page is the view's too: a drag there moves the page"
    );
    assert!(
        !view.grabs_press(press(20, H - 1), body),
        "the key line selects text as before"
    );
    click(&mut view, (20, 5));
    assert!(view.marks.selected().is_some());
    assert_eq!(view.marks.rev(), 1, "a click does not move it");
    click(&mut view, (20, 20));
    assert!(view.marks.selected().is_none());
    assert!(key(&mut view, KeyCode::Tab), "tab selects it too");
    assert!(view.marks.selected().is_some());
}

#[test]
fn text_is_typed_on_the_page_kept_on_enter_and_edited_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Text);
    click(&mut view, (10, 10));
    assert!(view.modal(), "every key is the text's now");
    keys(&mut view, "see p. 3");
    let rows = paint(&mut view, IconMode::Unicode);
    assert!(
        rows.iter().any(|r| r.contains("see p. 3")),
        "it shows while it is typed"
    );
    key(&mut view, KeyCode::Enter);
    let text = |view: &PdfView| match &only(view).shape {
        Shape::Text { text, .. } => text.clone(),
        other => panic!("not text: {other:?}"),
    };
    assert_eq!(text(&view), "see p. 3");
    key(&mut view, KeyCode::Enter);
    keys(&mut view, "5");
    key(&mut view, KeyCode::Enter);
    assert_eq!(text(&view), "see p. 35", "enter on the selected box edits it");
    key(&mut view, KeyCode::Enter);
    for _ in 0..9 {
        key(&mut view, KeyCode::Backspace);
    }
    key(&mut view, KeyCode::Enter);
    assert!(view.marks.all().is_empty(), "an emptied box is gone");
}

#[test]
fn a_new_text_is_about_as_large_as_it_was_while_it_was_typed() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let size_at = |view: &mut PdfView, at| {
        choose(view, Tool::Text);
        click(view, at);
        keys(view, "x");
        key(view, KeyCode::Enter);
        match view.marks.all().last().map(|m| m.shape.clone()) {
            Some(Shape::Text { size, .. }) => size,
            other => panic!("not text: {other:?}"),
        }
    };
    let fitted = size_at(&mut view, (10, 10));
    view.zoom = 200;
    paint(&mut view, IconMode::Unicode);
    let zoomed = size_at(&mut view, (10, 20));
    assert!(
        (fitted / 2.0 - zoomed).abs() <= 1.0,
        "half the points at twice the zoom: {fitted}, {zoomed}"
    );
}

#[test]
fn a_long_text_is_broken_between_words_at_the_edge_of_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Text);
    click(&mut view, (30, 10));
    view.on_paste(&"many words ".repeat(20));
    key(&mut view, KeyCode::Enter);
    assert!(
        only(&view).bounds()[2] <= 612.0,
        "inside the page: {:?}",
        only(&view).bounds()
    );
}

#[test]
fn the_eraser_takes_a_highlight_and_u_brings_it_back() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.set_test_lines(
        0,
        &[
            ("energy per request", [40.0, 40.0, 560.0, 200.0]),
            ("falls with batching", [40.0, 400.0, 560.0, 500.0]),
        ],
    );
    let other = highlight::Highlight {
        page: 0,
        lines: vec![1],
        quote: "falls with batching".into(),
        note: None,
        by: None,
        color: None,
    };
    view.highlights.push(highlight::Highlight {
        page: 0,
        lines: vec![0],
        quote: "energy per request".into(),
        note: None,
        by: None,
        color: None,
    });
    view.highlights.push(other.clone());
    paint(&mut view, IconMode::Ascii);
    keys(&mut view, "e");
    let on_line = (0..20)
        .flat_map(|row| (0..60).map(move |column| (column, row)))
        .find(|&(column, row)| {
            let inside = |(page, [x, y]): (usize, [f32; 2])| {
                page == 0 && (60.0..540.0).contains(&x) && (60.0..180.0).contains(&y)
            };
            view.doc_point(column, row).is_some_and(inside)
        })
        .expect("a cell over the line");
    click(&mut view, on_line);
    assert_eq!(view.highlights, [other]);
    keys(&mut view, "u");
    assert_eq!(view.highlights.len(), 2);
}

#[test]
fn the_eraser_takes_shapes_too_and_one_drag_is_one_step() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Line);
    drag(&mut view, (10, 5), (30, 5));
    drag(&mut view, (10, 9), (30, 9));
    key(&mut view, KeyCode::Char('e'));
    drag(&mut view, (20, 5), (20, 9));
    assert_eq!(view.marks.to_vec(), Vec::new());
    key(&mut view, KeyCode::Char('u'));
    assert_eq!(view.marks.all().len(), 2);
}

/// A view with a mark that is not in the PDF, as if a helper answered: the replies are given by hand.
pub(super) fn with_unsaved(dir: &TempDir, signed: Option<Signed>) -> PdfView {
    let mut view = view_in(dir);
    std::fs::write(dir.path().join("paper.pdf"), b"%PDF").expect("written");
    view.signed = signed;
    choose(&mut view, Tool::Rectangle);
    drag(&mut view, (10, 5), (30, 12));
    key(&mut view, KeyCode::Esc);
    view
}

#[test]
fn save_shows_while_a_mark_is_not_in_the_pdf_and_goes_when_it_is() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    assert!(paint(&mut view, IconMode::Unicode)[0].contains("Save"));
    key(&mut view, KeyCode::Char('w'));
    assert_eq!(view.saving.as_ref().map(Vec::len), Some(1));
    // There is no helper in this test, and the view has said so.
    view.error = None;
    view.save_done(Ok(Reply {
        id: 1,
        ok: true,
        text: Some("1".into()),
        ..Reply::default()
    }));
    let rows = paint(&mut view, IconMode::Unicode);
    assert!(!rows[0].contains("Save"), "{}", rows[0]);
    assert!(
        rows[usize::from(H) - 1].contains("saved in paper.pdf"),
        "{:?}",
        rows.last()
    );
    let notes = highlight::load(&dir.path().join("paper.pdf")).expect("the notes read");
    assert_eq!(notes.saved.len(), 1, "the notes know it is in the PDF");
}

#[test]
fn a_save_that_fails_says_why_and_the_mark_stays_unsaved() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    key(&mut view, KeyCode::Char('w'));
    view.save_done(Ok(Reply::failed(1, "the PDF was changed by another program")));
    let rows = paint(&mut view, IconMode::Unicode);
    assert!(rows[0].contains("Save"));
    assert!(rows[usize::from(H) - 1].contains("changed by another program"));
}

#[test]
fn a_signed_pdf_is_changed_only_after_a_warning() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let signed = Signed {
        names: vec!["Ana Dias".into()],
        closed: false,
    };
    let mut view = with_unsaved(&dir, Some(signed));
    key(&mut view, KeyCode::Char('w'));
    assert!(view.saving.is_none(), "the first w only warns");
    let page = paint(&mut view, IconMode::Unicode).join("\n");
    for words in [
        "signed by Ana Dias",
        "changed after signing",
        "w save anyway · x save a copy · esc cancel",
    ] {
        assert!(page.contains(words), "{words:?} is on the screen:\n{page}");
    }
    key(&mut view, KeyCode::Esc);
    key(&mut view, KeyCode::Char('w'));
    assert!(view.saving.is_none(), "esc took the first one back");
    // The warning was read: a second press that comes at once saves nothing.
    view.confirm_signed = view.confirm_signed.and_then(|t| t.checked_sub(Duration::from_secs(2)));
    key(&mut view, KeyCode::Char('w'));
    assert!(view.saving.is_some());
}

#[test]
fn the_strokes_of_an_older_notes_file_become_marks() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let pdf = dir.path().join("paper.pdf");
    let old = r#"{"highlights":[],"ink":[{"page":0,"points":[[1.0,2.0],[3.0,4.0]],"color":[221,51,51],"width":2.0}]}"#;
    std::fs::write(highlight::sidecar_path(&pdf), old).expect("written");
    let mut view = PdfView::new();
    view.noted = Some(highlight::load(&pdf).expect("the old file reads"));
    view.merge_marks(Vec::new());
    assert_eq!(only(&view).color, [221, 51, 51]);
    view.path = Some(pdf.clone());
    view.save_notes();
    let notes: Notes = highlight::load(&pdf).expect("reads");
    assert_eq!((notes.marks.len(), notes.ink.len()), (1, 0));
}

#[test]
fn the_menu_is_whole_in_every_tier_and_plain_in_ascii() {
    let dir = tempfile::tempdir().expect("a temp dir");
    for tier in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
        let mut view = view_in(&dir);
        key(&mut view, KeyCode::Char('a'));
        let rows = paint(&mut view, tier);
        let (left, _) = find(&rows, "Rectangle");
        let menu_row = |row: &String| {
            row.chars()
                .skip(usize::from(left) - 5)
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        let menu: Vec<String> = rows[1..15].iter().map(menu_row).collect();
        insta::assert_snapshot!(format!("shapes_menu_{tier:?}").to_lowercase(), menu.join("\n"));
        if tier == IconMode::Ascii {
            assert!(menu.iter().all(|r| r.is_ascii()), "{menu:#?}");
        }
    }
}

#[test]
fn in_a_narrow_column_no_row_of_the_menu_runs_into_another() {
    let area = Rect::new(0, 0, 25, 20);
    let mut view = PdfView::new();
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }];
    view.path = Some("/t/paper.pdf".into());
    let mut rows = Vec::new();
    for _ in 0..2 {
        // The first draw places the button, the second the menu under it.
        let mut buf = Buffer::empty(area);
        let cx = RenderCtx {
            theme: &Theme::default(),
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Unicode,
        };
        view.render(area, &mut buf, &cx);
        rows = (1..15)
            .map(|y| {
                (0..25)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        if !view.shapes.is_open() {
            key(&mut view, KeyCode::Char('a'));
        }
    }
    insta::assert_snapshot!("shapes_menu_narrow", rows.join("\n"));
}

#[test]
fn marks_drawn_on_a_document_are_gone_when_another_is_opened() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    assert_eq!(view.marks.all().len(), 1);
    view.open_path(Path::new("/no/such/other.pdf"));
    assert_eq!(view.marks.all().len(), 0);
    assert_eq!(Marks::default().unsaved(), 0);
}

#[test]
fn a_notes_file_that_does_not_read_is_not_written_over() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let pdf = dir.path().join("paper.pdf");
    let notes = highlight::sidecar_path(&pdf);
    std::fs::write(&notes, "{ half a file").expect("written");
    let mut view = PdfView::new();
    view.open_path(&pdf);
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }];
    paint(&mut view, IconMode::Unicode);
    choose(&mut view, Tool::Rectangle);
    drag(&mut view, (10, 5), (30, 12));
    assert_eq!(std::fs::read_to_string(&notes).expect("reads"), "{ half a file");
    assert!(
        view.error().is_some_and(|e| e.contains("not saved")),
        "{:?}",
        view.error()
    );
}

#[test]
fn a_file_written_again_waits_until_the_text_being_typed_is_kept() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    std::fs::write(dir.path().join("paper.pdf"), b"%PDF").expect("written");
    view.stamp = Some((1, None));
    choose(&mut view, Tool::Text);
    click(&mut view, (10, 10));
    keys(&mut view, "half a");
    assert!(!view.check_file(Instant::now()), "not while it is typed");
    key(&mut view, KeyCode::Enter);
    view.next_check = None;
    assert!(view.check_file(Instant::now()), "then it is read");
    let kept = highlight::load(&dir.path().join("paper.pdf")).expect("the notes read");
    assert_eq!(kept.marks.len(), 1);
}

#[test]
fn d_and_delete_remove_nothing_outside_highlight_mode() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    for code in [KeyCode::Char('d'), KeyCode::Delete, KeyCode::Backspace] {
        assert!(!key(&mut view, code), "{code:?} is not taken");
        assert_eq!(view.error(), None, "{code:?} asks for no selection");
    }
}

#[test]
fn a_mark_a_drag_changes_or_the_eraser_touched_is_not_on_the_still_sheet() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Line);
    drag(&mut view, (10, 5), (30, 5));
    let one = view.still_figures(0).len();
    drag(&mut view, (10, 9), (30, 9));
    let both = view.still_figures(0).len();
    assert!(one > 0 && both == 2 * one);
    // The second line is selected: a press on it changes it.
    let none = KeyModifiers::NONE;
    mouse(&mut view, MouseEventKind::Down(MouseButton::Left), (20, 9), none);
    mouse(&mut view, MouseEventKind::Drag(MouseButton::Left), (20, 11), none);
    assert_eq!(view.still_figures(0).len(), one);
    mouse(&mut view, MouseEventKind::Up(MouseButton::Left), (20, 11), none);
    assert_eq!(view.still_figures(0).len(), both);
    keys(&mut view, "e");
    mouse(&mut view, MouseEventKind::Down(MouseButton::Left), (20, 5), none);
    assert_eq!(view.still_figures(0).len(), one);
}

#[test]
fn the_eraser_reaches_one_and_a_half_times_as_far_as_a_press() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let cell_w = view.layout.as_ref().expect("drawn").cell.0;
    // How far from a line a press still takes it, in page points.
    let press = 0.7 * f32::from(cell_w) / view.page_scale(0).expect("drawn");
    let (_, [x, y]) = view.doc_point(20, 8).expect("on the page");
    let below = y + 1.4 * press;
    view.marks.add(Annot {
        id: "line".into(),
        page: 0,
        color: [0, 0, 0],
        width: 0.0,
        filled: false,
        shape: Shape::Line {
            from: [x - 50.0, below],
            to: [x + 50.0, below],
            arrow: false,
        },
    });
    keys(&mut view, "e");
    click(&mut view, (20, 8));
    assert_eq!(view.marks.to_vec(), Vec::new());
}
