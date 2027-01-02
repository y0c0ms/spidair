//! Faults found by reading the code: marks and typed text that were lost or written in the wrong place, and views that
//! waited for nothing or not at all.

use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use spidair_pdf::annot::{Annot, Shape};
use spidair_pdf::store::Signed;
use spidair_pdf::wire::Reply;
use spidair_tui::panel::cell::remember_mouse_cells;
use spidair_tui::panel::image::{Caps, ImageMode};
use spidair_tui::panel::side::SideView;
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::prompt_frame::icons::IconMode;

use super::PdfView;
use super::marking::wrapped;
use super::marking_tests::{H, W, choose, click, drag, find, key, keys, mouse, only, paint, view_in, with_unsaved};
use crate::highlight::{self, Highlight, Notes};
use crate::shapes::Tool;

fn notes_of(dir: &tempfile::TempDir) -> Notes {
    highlight::load(&dir.path().join("paper.pdf")).expect("the notes read")
}

fn draw_rect(view: &mut PdfView, from: (u16, u16), to: (u16, u16)) {
    choose(view, Tool::Rectangle);
    drag(view, from, to);
}

fn text_of(mark: &Annot) -> &str {
    match &mark.shape {
        Shape::Text { text, .. } => text,
        other => panic!("not text: {other:?}"),
    }
}

fn type_on_page(view: &mut PdfView, typed: &str) {
    choose(view, Tool::Text);
    click(view, (10, 10));
    keys(view, typed);
}

#[test]
fn text_typed_on_a_page_is_kept_when_another_pdf_is_opened() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    type_on_page(&mut view, "keep me");
    view.notice = Some("saving…".into());
    view.open_path(&dir.path().join("other.pdf"));
    assert_eq!(
        notes_of(&dir).marks.iter().map(text_of).collect::<Vec<_>>(),
        ["keep me"]
    );
    assert_eq!(view.notice, None, "what was said about the other file is gone");
}

#[test]
fn text_typed_on_a_page_is_kept_when_another_tab_is_shown() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    type_on_page(&mut view, "keep me");
    view.tick_shown(Instant::now(), true);
    assert!(view.typing.is_some(), "still typing while the tab is shown");
    view.tick_shown(Instant::now(), false);
    assert_eq!(text_of(only(&view)), "keep me");
    assert!(view.typing.is_none());
}

#[test]
fn spaces_at_the_start_of_a_typed_line_stay() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    type_on_page(&mut view, "  - item");
    key(&mut view, KeyCode::Enter);
    assert_eq!(text_of(only(&view)), "  - item");
}

#[test]
fn a_mark_drawn_while_a_changed_file_is_read_again_stays() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    // The notes as they were when the file was read again.
    view.noted = Some(Notes::default());
    draw_rect(&mut view, (10, 5), (30, 12));
    let drawn = only(&view).clone();
    view.merge_marks(Vec::new());
    assert_eq!(*only(&view), drawn);
    assert_eq!(notes_of(&dir).marks, [drawn]);
}

#[test]
fn a_mark_drawn_during_a_reload_stays_when_the_notes_file_does_not_read() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    draw_rect(&mut view, (10, 5), (30, 12));
    let drawn = only(&view).clone();
    std::fs::write(highlight::sidecar_path(&dir.path().join("paper.pdf")), "{ half").expect("written");
    view.noted = Some(Notes::default());
    view.merge_marks(Vec::new());
    assert_eq!(*only(&view), drawn);
}

#[test]
fn a_notes_file_that_breaks_while_the_pdf_is_open_is_not_written_over() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let notes = highlight::sidecar_path(&dir.path().join("paper.pdf"));
    std::fs::write(&notes, "{ half a file").expect("written");
    draw_rect(&mut view, (10, 5), (30, 12));
    assert_eq!(std::fs::read_to_string(&notes).expect("reads"), "{ half a file");
    assert!(
        view.error().is_some_and(|e| e.contains("not saved")),
        "{:?}",
        view.error()
    );
}

#[test]
fn a_second_session_on_the_pdf_does_not_drop_the_marks_of_the_first() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut first = view_in(&dir);
    draw_rect(&mut first, (10, 5), (20, 8));
    // The second session opens the file with that mark in it.
    let mut second = view_in(&dir);
    second.noted = Some(notes_of(&dir));
    second.merge_marks(Vec::new());
    draw_rect(&mut second, (30, 5), (40, 8));
    draw_rect(&mut first, (10, 15), (20, 18));
    assert_eq!(notes_of(&dir).marks.len(), 3, "both sessions' marks");
    // The first session deletes its first mark: the second, which still shows it, does not bring it back.
    let gone = first.marks.all()[0].id.clone();
    first.marks.select(Some(gone.clone()));
    key(&mut first, KeyCode::Delete);
    key(&mut second, KeyCode::Esc);
    draw_rect(&mut second, (30, 15), (40, 18));
    let ids: Vec<String> = notes_of(&dir).marks.into_iter().map(|m| m.id).collect();
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains(&gone), "{ids:?}");
}

#[test]
fn a_click_that_only_selects_does_not_write_the_notes_file() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    draw_rect(&mut view, (10, 5), (30, 12));
    let notes = highlight::sidecar_path(&dir.path().join("paper.pdf"));
    let written = std::fs::read_to_string(&notes).expect("written");
    assert!(!written.contains('\n'), "without spaces: {written}");
    std::fs::remove_file(&notes).expect("removed");
    key(&mut view, KeyCode::Esc);
    key(&mut view, KeyCode::Char('s'));
    click(&mut view, (10, 8));
    assert!(view.marks.selected().is_some());
    assert!(!notes.exists());
}

#[test]
fn a_mark_on_a_page_the_pdf_does_not_have_is_not_counted_as_saved() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    let here = only(&view).clone();
    let far = Annot {
        id: "spidair-far".into(),
        page: 1,
        ..here.clone()
    };
    view.marks.add(far.clone());
    key(&mut view, KeyCode::Char('w'));
    view.save_done(Ok(Reply {
        id: 1,
        ok: true,
        ..Reply::default()
    }));
    assert_eq!(view.marks.unsaved(), 1);
    assert_eq!(
        view.notice.as_deref(),
        Some("saved 1 marks · 1 on pages the PDF does not have")
    );
    // The next reload finds the saved mark in the PDF and keeps the other.
    view.noted = Some(Notes::default());
    view.merge_marks(vec![here.clone()]);
    assert_eq!(view.marks.to_vec(), [here, far]);
}

#[test]
fn a_reload_draws_the_marks_where_they_are_now() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    draw_rect(&mut view, (10, 5), (30, 12));
    let mark = only(&view).clone();
    view.marks = crate::marks::Marks::default();
    view.synced = Notes::default();
    std::fs::remove_file(highlight::sidecar_path(&dir.path().join("paper.pdf"))).expect("removed");
    view.noted = Some(Notes::default());
    view.merge_marks(vec![mark.clone()]);
    let sheet = view.still_rev();
    // Another reader moved it.
    let moved = mark.moved([20.0, 0.0]);
    view.noted = Some(Notes::default());
    view.merge_marks(vec![moved.clone()]);
    assert_eq!(*only(&view), moved);
    assert_ne!(view.still_rev(), sheet, "the sheet of the kept marks is cut again");
}

#[test]
fn a_text_picture_on_its_way_at_a_reload_is_asked_for_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    type_on_page(&mut view, "note");
    key(&mut view, KeyCode::Enter);
    let mark = only(&view).clone();
    assert!(view.texts.wants(&mark, 1.0).is_some());
    view.read_document(&dir.path().join("paper.pdf"));
    assert!(!view.texts.waiting());
    assert!(view.texts.wants(&mark, 1.0).is_some());
}

#[test]
fn a_highlight_of_a_quote_that_is_twice_on_the_page_stays_on_its_line() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.highlights = vec![Highlight {
        page: 0,
        lines: vec![2],
        quote: "Results".into(),
        note: None,
        by: None,
        color: None,
    }];
    view.lines_done(
        0,
        Ok(Reply {
            id: 1,
            ok: true,
            text: Some("Results\nx\nResults".into()),
            ..Reply::default()
        }),
    );
    assert_eq!(view.highlights[0].lines, [2]);
}

#[test]
fn plus_and_minus_change_the_width_the_selected_mark_has() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "a+++++++");
    key(&mut view, KeyCode::Esc);
    choose(&mut view, Tool::Line);
    drag(&mut view, (10, 5), (30, 5));
    let thick = only(&view).width;
    assert_eq!(view.pen.width_px, 10);
    key(&mut view, KeyCode::Esc);
    keys(&mut view, "-------");
    assert_eq!(view.pen.width_px, 3, "the pen alone");
    key(&mut view, KeyCode::Tab);
    key(&mut view, KeyCode::Char('+'));
    assert!((only(&view).width - thick * 1.1).abs() < 0.01, "{}", only(&view).width);
    assert_eq!(view.pen.width_px, 11);
    // A line wider than the pen goes, from another reader: `+` leaves it and `-` takes a pixel off.
    let wide = Annot {
        width: thick * 4.0,
        ..only(&view).clone()
    };
    view.marks.replace(wide);
    key(&mut view, KeyCode::Char('+'));
    assert!((only(&view).width - thick * 4.0).abs() < 0.01, "{}", only(&view).width);
    key(&mut view, KeyCode::Char('-'));
    assert!((only(&view).width - thick * 3.9).abs() < 0.01, "{}", only(&view).width);
    assert_eq!(view.pen.width_px, 16);
}

#[test]
fn a_drag_whose_page_is_gone_at_its_release_does_not_end_the_program() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    choose(&mut view, Tool::Rectangle);
    mouse(
        &mut view,
        MouseEventKind::Down(MouseButton::Left),
        (10, 5),
        KeyModifiers::NONE,
    );
    mouse(
        &mut view,
        MouseEventKind::Drag(MouseButton::Left),
        (30, 12),
        KeyModifiers::NONE,
    );
    view.pages.clear();
    mouse(
        &mut view,
        MouseEventKind::Up(MouseButton::Left),
        (30, 12),
        KeyModifiers::NONE,
    );
    assert_eq!(view.marks.all().len(), 1);
}

#[test]
fn only_shift_straightens_the_pen() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.shapes.regular = true;
    key(&mut view, KeyCode::Char('p'));
    let bent = |view: &mut PdfView, modifiers| {
        mouse(view, MouseEventKind::Down(MouseButton::Left), (10, 5), modifiers);
        mouse(view, MouseEventKind::Drag(MouseButton::Left), (20, 15), modifiers);
        mouse(view, MouseEventKind::Drag(MouseButton::Left), (30, 5), modifiers);
        mouse(view, MouseEventKind::Up(MouseButton::Left), (30, 5), modifiers);
        match &view.marks.all().last().expect("a stroke").shape {
            Shape::Ink { strokes } => strokes[0].len(),
            other => panic!("not ink: {other:?}"),
        }
    };
    assert!(bent(&mut view, KeyModifiers::NONE) > 2);
    assert_eq!(bent(&mut view, KeyModifiers::SHIFT), 2);
}

#[test]
fn a_release_takes_its_pixel_position_with_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    // A cell no other test points at: the positions are one list for the whole process.
    let at = (W - 3, H - 3);
    let exact = |part: f32| (f32::from(at.0) + part, f32::from(at.1) + part);
    remember_mouse_cells(exact(0.9));
    let release = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: at.0,
        row: at.1,
        modifiers: KeyModifiers::NONE,
    };
    view.on_mouse(release, view.body, Wheel::default());
    remember_mouse_cells(exact(0.1));
    assert_eq!(view.doc_point(at.0, at.1), view.doc_point_at(at, exact(0.1)));
}

#[test]
fn only_a_later_w_saves_a_signed_pdf_and_a_click_on_save_never_does() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, Some(Signed::default()));
    let rows = paint(&mut view, IconMode::Unicode);
    let save = find(&rows, "Save");
    click(&mut view, save);
    click(&mut view, save);
    assert!(view.saving.is_none(), "a double click only warns");
    keys(&mut view, "ww");
    assert!(view.saving.is_none(), "a held key too");
    view.confirm_signed = view.confirm_signed.and_then(|t| t.checked_sub(Duration::from_secs(2)));
    click(&mut view, save);
    assert!(view.saving.is_none(), "the warning is answered by w");
    key(&mut view, KeyCode::Char('w'));
    assert!(view.saving.is_some());
}

#[test]
fn the_warning_of_a_signed_pdf_closes_the_pen_picker_so_that_x_saves_a_copy() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, Some(Signed::default()));
    keys(&mut view, "pc");
    assert!(view.picker_open);
    keys(&mut view, "wx");
    assert!(!view.picker_open);
    assert_eq!(view.hex_entry, None);
    assert!(view.confirm_signed.is_none(), "the copy was asked for");
}

#[test]
fn nothing_is_written_from_a_pdf_that_is_still_opening() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = PdfView::new();
    view.open_path(&dir.path().join("paper.pdf"));
    for c in ['x', 'w'] {
        key(&mut view, KeyCode::Char(c));
        assert_eq!(
            view.notice.as_deref(),
            Some("the PDF is not open yet: nothing was written"),
            "{c}"
        );
    }
}

#[test]
fn a_pdf_that_was_not_there_when_it_was_read_is_read_when_it_is() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("later.pdf");
    let mut view = PdfView::new();
    view.open_path(&path);
    assert!(!view.check_file(Instant::now()), "still not there");
    std::fs::write(&path, b"%PDF").expect("written");
    view.next_check = None;
    assert!(view.check_file(Instant::now()));
}

#[test]
fn why_a_save_was_refused_stays_when_the_changed_file_is_read_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    view.stamp = Some((1, None));
    key(&mut view, KeyCode::Char('w'));
    view.save_done(Ok(Reply::failed(1, "the PDF was changed by another program")));
    assert!(view.check_file(Instant::now()));
    assert!(
        view.error().is_some_and(|e| e.contains("changed by another program")),
        "{:?}",
        view.error()
    );
}

/// The check that runs once a second can meet a file that another program is writing: what the helper said of that half
/// written file does not stay over the whole one.
#[test]
fn the_error_of_a_half_written_file_goes_when_the_file_is_read_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, None);
    view.error = Some("not a readable PDF".into());
    view.stamp = Some((1, None));
    assert!(view.check_file(Instant::now()));
    assert!(
        !view.error().is_some_and(|e| e.contains("not a readable PDF")),
        "{:?}",
        view.error()
    );
}

#[test]
fn a_page_that_failed_says_so_in_its_place() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let layout = view.layout.clone().expect("drawn");
    assert!(paint(&mut view, IconMode::Unicode).join("\n").contains("rendering…"));
    let asked = view.key_for(0, layout.cols, layout.cell);
    view.failed.insert(0, asked);
    let rows = paint(&mut view, IconMode::Unicode).join("\n");
    assert!(
        rows.contains("this page cannot be drawn") && !rows.contains("rendering…"),
        "{rows}"
    );
}

const SIXEL: Caps = Caps {
    kitty: false,
    sixel: true,
    color: true,
    truecolor: true,
};

fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(64, 80, image::Rgb([250, 250, 248]))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("a PNG");
    out.into_inner()
}

/// A two-page document on a sixel terminal whose pages draw `picture`.
fn sixel_view(dir: &tempfile::TempDir, picture: Vec<u8>) -> PdfView {
    let mut view = PdfView::new();
    view.set_image_caps(ImageMode::On, SIXEL);
    view.open_test_document(&dir.path().join("paper.pdf"), 2, picture);
    view
}

/// Draws until nothing is waited for, and gives whether a sixel picture was sent.
fn settle(view: &mut PdfView) -> bool {
    let start = Instant::now();
    let mut sent = false;
    loop {
        paint(view, IconMode::Unicode);
        let written = view.take_kitty_write().unwrap_or_default();
        sent |= String::from_utf8_lossy(&written).contains("\x1bP");
        if view.deadline_shown(Instant::now(), true).is_none() {
            return sent;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "it settles");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_sixel_page_that_comes_back_is_sent_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = sixel_view(&dir, png());
    assert!(settle(&mut view), "the first page");
    keys(&mut view, "2g");
    assert!(settle(&mut view), "the second page");
    keys(&mut view, "1g");
    assert!(settle(&mut view), "the first page again, over the second");
}

#[test]
fn the_screen_is_drawn_until_the_sixel_picture_with_a_new_stroke_is_there() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = sixel_view(&dir, png());
    settle(&mut view);
    key(&mut view, KeyCode::Char('p'));
    drag(&mut view, (10, 5), (30, 5));
    paint(&mut view, IconMode::Unicode);
    view.take_kitty_write();
    assert!(
        view.deadline_shown(Instant::now(), true).is_some(),
        "the picture with the stroke is being encoded"
    );
    assert!(settle(&mut view), "and it is sent");
}

#[test]
fn a_page_picture_that_does_not_decode_is_not_waited_for() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = sixel_view(&dir, b"not a picture".to_vec());
    assert!(!settle(&mut view));
}

#[test]
fn a_line_as_wide_as_the_room_it_has_is_not_broken() {
    let width = spidair_pdf::metrics::line_width("ab cd", 12.0);
    assert_eq!(wrapped("ab cd", 12.0, width), "ab cd");
    assert_eq!(wrapped("ab cd", 12.0, width - 0.1), "ab\ncd");
}

#[test]
fn a_pen_stroke_stays_on_the_page_it_started_on() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.pages = vec![view.pages[0]; 2];
    // At half size the second page starts in the lower part of the view.
    view.zoom = 50;
    paint(&mut view, IconMode::Unicode);
    key(&mut view, KeyCode::Char('p'));
    drag(&mut view, (20, 5), (20, 26));
    let mark = only(&view);
    assert_eq!(mark.page, 0);
    let Shape::Ink { strokes } = &mark.shape else {
        panic!("not ink: {mark:?}");
    };
    assert_eq!(strokes[0].len(), 1, "a dot: {strokes:?}");
}

#[test]
fn esc_has_something_to_close_only_while_something_is_open() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = with_unsaved(&dir, Some(Signed::default()));
    assert!(!view.takes_esc(), "nothing");
    key(&mut view, KeyCode::Char('w'));
    assert!(view.takes_esc(), "the warning of a signed PDF");
    key(&mut view, KeyCode::Esc);
    keys(&mut view, "pc");
    assert!(view.takes_esc(), "the pen picker");
    key(&mut view, KeyCode::Esc);
    key(&mut view, KeyCode::Char('a'));
    assert!(view.takes_esc(), "the shapes menu");
    key(&mut view, KeyCode::Esc);
    key(&mut view, KeyCode::Tab);
    assert!(view.takes_esc(), "a selected mark");
    key(&mut view, KeyCode::Esc);
    assert!(!view.takes_esc());
    type_on_page(&mut view, "x");
    assert!(view.takes_esc(), "a text being typed");
}

#[test]
fn the_warning_of_a_signed_pdf_needs_twelve_columns() {
    let mut view = PdfView::new();
    view.confirm_signed = Some(Instant::now());
    let at_width = |width| view.warning_area(Rect::new(0, 0, width, 30));
    assert_eq!(at_width(5), None);
    assert_eq!(at_width(11), None);
    assert!(at_width(12).is_some());
}

#[test]
fn a_changed_file_is_not_read_while_a_save_or_a_drag_is_on() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    std::fs::write(dir.path().join("paper.pdf"), b"%PDF").expect("written");
    view.stamp = Some((1, None));
    let checked = |view: &mut PdfView| {
        view.next_check = None;
        view.check_file(Instant::now())
    };
    view.saving = Some(Vec::new());
    assert!(!checked(&mut view), "a save is on its way");
    view.saving = None;
    choose(&mut view, Tool::Rectangle);
    mouse(
        &mut view,
        MouseEventKind::Down(MouseButton::Left),
        (10, 5),
        KeyModifiers::NONE,
    );
    assert!(!checked(&mut view), "a shape is being drawn");
    mouse(
        &mut view,
        MouseEventKind::Up(MouseButton::Left),
        (10, 5),
        KeyModifiers::NONE,
    );
    assert!(checked(&mut view));
}

#[cfg(unix)]
mod with_a_helper {
    use spidair_pdf::wire::{MAX_PIXELS, MAX_SIDE, PageSize, Request, parse_request};
    use spidair_tui::panel::side::ViewRequest;

    use super::super::{REDRAW, Tag};
    use super::*;
    use crate::fake_helper;
    use crate::layout;
    use crate::worker::Worker;

    fn helped(dir: &tempfile::TempDir) -> (PdfView, std::path::PathBuf) {
        let helper = fake_helper::link_in(dir.path());
        let mut view = view_in(dir);
        view.worker = Some(Worker::spawn(helper.clone()));
        (view, helper)
    }

    #[test]
    fn no_page_is_asked_for_until_the_helper_has_said_the_new_page_sizes() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, _) = helped(&dir);
        view.read_document(&dir.path().join("paper.pdf"));
        paint(&mut view, IconMode::Unicode);
        assert!(view.asked.is_empty(), "the sizes are the old file's");
        let wider = PageSize { w: 792.0, h: 612.0 };
        view.finish(crate::worker::Done {
            tag: Tag::Info(view.generation),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                pages: Some(vec![wider]),
                ..Reply::default()
            }),
        });
        paint(&mut view, IconMode::Unicode);
        let layout = view.layout.clone().expect("drawn");
        let scale = layout::scale(wider.w, layout.cols, layout.cell.0, 100);
        assert_eq!(view.asked.get(&0).map(|asked| asked.1.to_bits()), Some(scale.to_bits()));
    }

    #[test]
    fn a_page_whose_text_cannot_be_read_is_asked_once() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, _) = helped(&dir);
        key(&mut view, KeyCode::Char('h'));
        paint(&mut view, IconMode::Unicode);
        assert!(view.asked_lines.contains(&0));
        view.lines_done(0, Ok(Reply::failed(1, "cannot read the text")));
        paint(&mut view, IconMode::Unicode);
        assert!(view.asked_lines.is_empty(), "not again");
        assert_eq!(view.error(), Some("cannot read the text"));
    }

    #[test]
    fn a_page_over_the_helpers_limits_is_asked_for_smaller() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, helper) = helped(&dir);
        // A web page saved as one long page.
        view.pages = vec![PageSize { w: 600.0, h: 10_000.0 }];
        paint(&mut view, IconMode::Unicode);
        let line = fake_helper::requests_with(&helper, "render").remove(0);
        let Request::Render { w, h, scale, .. } = parse_request(&line).expect("a request").request else {
            panic!("a render: {line}");
        };
        assert!(h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS, "{w} x {h}");
        assert!(h > MAX_SIDE - 100, "as large as it may be: {w} x {h}");
        assert!(
            (f64::from(scale) * 600.0 - f64::from(w)).abs() < 1.0,
            "the whole width: {scale} {w}"
        );
        assert!(
            (f64::from(scale) * 10_000.0 - f64::from(h)).abs() < 25.0,
            "the whole height: {scale} {h}"
        );
    }

    /// The tab takes the rows of a picture from its shape. A picture that was drawn smaller has to have the shape of the
    /// page, or its rows run past the page's and every mark near the end lands beside its text.
    #[test]
    fn a_very_long_page_drawn_smaller_still_takes_its_own_rows() {
        for zoom in [100, 200, 300] {
            let dir = tempfile::tempdir().expect("a temp dir");
            let (mut view, helper) = helped(&dir);
            view.pages = vec![PageSize { w: 612.0, h: 14_400.0 }];
            view.zoom = zoom;
            paint(&mut view, IconMode::Unicode);
            let line = fake_helper::requests_with(&helper, "render").remove(0);
            let Request::Render { w, h, .. } = parse_request(&line).expect("a request").request else {
                panic!("a render: {line}");
            };
            let layout = view.layout.clone().expect("drawn");
            let tall = f64::from(w) * f64::from(layout.cell.1);
            let rows = f64::from(h) * f64::from(layout.cols) * f64::from(layout.cell.0) / tall;
            let wanted = f64::from(layout.slots[0].rows);
            assert!(
                (rows - wanted).abs() <= 1.0,
                "zoom {zoom}: {w} x {h} is {rows} rows of {wanted}"
            );
        }
    }

    #[test]
    fn replies_wake_the_screen_and_each_request_reaches_the_app() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let (mut view, helper) = helped(&dir);
        assert_eq!(view.deadline_shown(Instant::now(), true), None);
        let path = dir.path().join("paper.pdf");
        view.ask(Tag::Text(view.generation), Request::Text { path, page: 0 });
        view.current_page = 0;
        view.send_page();
        let now = Instant::now();
        assert_eq!(
            view.deadline_shown(now, true),
            Some(now + REDRAW),
            "replies are on their way"
        );
        fake_helper::requests_with(&helper, "render");
        thread::sleep(Duration::from_millis(200));
        let mut taken = Vec::new();
        let start = Instant::now();
        while taken.len() < 2 && start.elapsed() < Duration::from_secs(5) {
            view.tick_shown(Instant::now(), true);
            taken.extend(view.take_request());
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(
                &taken[..],
                [ViewRequest::InsertPrompt(_), ViewRequest::AttachImage { .. }]
            ),
            "{taken:?}"
        );
        assert_eq!(view.deadline_shown(Instant::now(), true), None);
    }
}

/// What `y` may answer is what the last draw showed: each page's part on screen, as parts of its height.
#[test]
fn a_draw_records_how_much_of_each_page_it_showed() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = sixel_view(&dir, png());
    assert!(!view.pictures.shows(&view.key_for(0, 40, (8, 16))), "nothing drawn yet");
    let drawn = |view: &mut PdfView, rows: u16| {
        let area = Rect::new(0, 0, 40, rows);
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let mut buf = ratatui::buffer::Buffer::empty(area);
            view.draw(area, &mut buf, &spidair_tui::theme::Theme::default(), IconMode::Unicode);
            view.take_kitty_write();
            // The pictures are made on a thread: either page's may be there first.
            if let Some(first) = view.drawn_spans.iter().find(|span| span.0 == 0) {
                return *first;
            }
            assert!(Instant::now() < until, "no picture");
            thread::sleep(Duration::from_millis(5));
        }
    };
    let first = drawn(&mut view, 200);
    assert_eq!(first, (0, 0.0, 1.0), "the whole of the first page");
    let (page, top, bottom) = drawn(&mut view, 12);
    assert!(
        page == 0 && top < f32::EPSILON && bottom > 0.1 && bottom < 0.9,
        "{top} {bottom}"
    );
    // Scrolled down, the page's first rows are above the screen.
    key(&mut view, KeyCode::Char('j'));
    let (_, scrolled, below) = drawn(&mut view, 12);
    assert!(
        scrolled > 0.0 && scrolled < bottom && below > bottom && below <= 1.0,
        "{scrolled} {below}"
    );
}
