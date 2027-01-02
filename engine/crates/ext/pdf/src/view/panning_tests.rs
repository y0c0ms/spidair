//! Moving about a zoomed page: the drag, Shift+wheel, and what a zoom holds still.

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use spidair_pdf::wire::PageSize;
use spidair_tui::panel::cell::cell_px;
use spidair_tui::panel::side::{SideView, ViewRequest};
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::panel::zoom::ZoomChange;
use spidair_tui::prompt_frame::icons::IconMode;
use tempfile::TempDir;

use super::PdfView;
use super::marking_tests::{H, W, click, drag, keys, mouse, paint, view_in};
use crate::toolbar::Mode;

/// A one-page document zoomed to 200 %, drawn, at its top left.
fn zoomed(dir: &TempDir) -> PdfView {
    let mut view = view_in(dir);
    keys(&mut view, "+++");
    assert_eq!(view.zoom(), 200);
    view.top = 0;
    view.pan = 0;
    paint(&mut view, IconMode::Unicode);
    view
}

fn wheel(view: &mut PdfView, kind: MouseEventKind, (column, row): (u16, u16), modifiers: KeyModifiers) {
    mouse(view, kind, (column, row), modifiers);
    paint(view, IconMode::Unicode);
}

fn cell_w() -> u32 {
    u32::from(cell_px().0)
}

#[test]
fn a_drag_in_scroll_mode_moves_the_page_with_the_pointer() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = zoomed(&dir);
    drag(&mut view, (30, 12), (20, 7));
    assert_eq!(
        (view.pan, view.top),
        (10 * cell_w(), 5),
        "left and up shows what is right and below"
    );
    paint(&mut view, IconMode::Unicode);
    drag(&mut view, (10, 5), (50, 25));
    assert_eq!((view.pan, view.top), (0, 0), "and back, never past the corner");
}

#[test]
fn a_drag_stops_at_the_right_edge_of_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = zoomed(&dir);
    for _ in 0..4 {
        drag(&mut view, (55, 5), (2, 5));
    }
    assert_eq!(view.pan, view.max_pan(200));
    assert!(view.pan > 0);
}

#[test]
fn a_press_takes_the_mouse_in_scroll_mode_so_the_drag_comes_to_the_view() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let view = zoomed(&dir);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 30,
        row: 12,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.grabs_press(press, ratatui::layout::Rect::new(0, 0, W, H)));
}

#[test]
fn a_drag_in_highlight_or_pen_mode_does_not_move_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = zoomed(&dir);
    for mode in ["h", "p"] {
        keys(&mut view, mode);
        paint(&mut view, IconMode::Unicode);
        drag(&mut view, (30, 12), (20, 7));
        assert_eq!((view.pan, view.top), (0, 0), "{mode}");
    }
    assert_eq!(view.mode(), Mode::Pen);
}

#[test]
fn shift_with_the_wheel_goes_sideways_and_stops_at_the_edges() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = zoomed(&dir);
    let step = super::PAN_CELLS * cell_w();
    wheel(&mut view, MouseEventKind::ScrollDown, (5, 5), KeyModifiers::SHIFT);
    assert_eq!((view.pan, view.top), (step, 0));
    wheel(&mut view, MouseEventKind::ScrollUp, (5, 5), KeyModifiers::SHIFT);
    assert_eq!((view.pan, view.top), (0, 0));
    for _ in 0..100 {
        wheel(&mut view, MouseEventKind::ScrollDown, (5, 5), KeyModifiers::SHIFT);
    }
    let max = view.max_pan(200);
    assert_eq!(view.pan, max);
    wheel(&mut view, MouseEventKind::ScrollUp, (5, 5), KeyModifiers::SHIFT);
    assert_eq!(view.pan, max - step, "one step back moves at once");
}

/// The page point under the middle of the cell.
fn point(view: &PdfView, cell: (u16, u16)) -> [f32; 2] {
    view.peek_point(cell.0, cell.1).expect("a page there").1
}

/// Whether two page points are within a cell of each other on the screen at `view`'s zoom.
fn close(view: &PdfView, a: [f32; 2], b: [f32; 2]) -> bool {
    let scale = view.page_scale(0).expect("drawn");
    let (cell_w, cell_h) = cell_px();
    (a[0] - b[0]).abs() * scale <= f32::from(cell_w) && (a[1] - b[1]).abs() * scale <= f32::from(cell_h)
}

#[test]
fn a_zoom_with_the_keys_holds_the_middle_of_the_view() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    // The middle of the page area, a column and a row in from the body's edges: a corner of four cells, not the middle of one.
    let cell = (1 + (W - 2) / 2, 1 + (H - 2) / 2);
    let middle = (1.0 + f32::from(W - 2) / 2.0, 1.0 + f32::from(H - 2) / 2.0);
    let at_middle = |view: &PdfView| view.doc_point_at(cell, middle).expect("a page there").1;
    let before = at_middle(&view);
    for typed in ["+", "+", "+", "+", "+", "-"] {
        keys(&mut view, typed);
        paint(&mut view, IconMode::Unicode);
        let now = at_middle(&view);
        assert!(close(&view, before, now), "{}%: {before:?} is now {now:?}", view.zoom());
    }
    assert!(view.pan > 0, "not the left edge");
}

#[test]
fn a_zoom_with_the_wheel_holds_the_point_under_the_pointer() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let pointer = (48, 20);
    let before = point(&view, pointer);
    for expected in [125, 150, 200, 300] {
        wheel(&mut view, MouseEventKind::ScrollUp, pointer, KeyModifiers::CONTROL);
        assert_eq!(view.zoom(), expected);
        let now = point(&view, pointer);
        assert!(close(&view, before, now), "{expected}%: {before:?} is now {now:?}");
    }
}

#[test]
fn a_zoom_with_the_pointer_off_the_pages_holds_the_middle() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let mut other = view_in(&dir);
    let ev = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::CONTROL,
    };
    view.on_mouse(ev, ratatui::layout::Rect::new(0, 0, W, H), Wheel::default());
    keys(&mut other, "+");
    assert_eq!((view.zoom(), view.pan, view.top), (other.zoom(), other.pan, other.top));
}

/// A pointer on a margin or a bar is on no page: the zoom holds the middle, as with the keys.
#[test]
fn a_zoom_with_the_pointer_beside_the_pages_holds_the_middle() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut expected = view_in(&dir);
    expected.top = 7;
    keys(&mut expected, "+");
    let area = view_in(&dir).page_area(ratatui::layout::Rect::new(0, 0, W, H));
    let (left, right) = (f32::from(area.x), f32::from(area.right()));
    let (top, bottom) = (f32::from(area.y), f32::from(area.bottom()));
    for at in [(left - 0.5, 5.0), (10.0, top - 0.5), (right, 5.0), (10.0, bottom)] {
        let mut view = view_in(&dir);
        view.top = 7;
        view.zoom_about(ZoomChange::In, Some(at));
        assert_eq!((view.pan, view.top), (expected.pan, expected.top), "{at:?}");
    }
}

#[test]
fn a_zoom_on_a_later_page_holds_the_place_there() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 3];
    paint(&mut view, IconMode::Unicode);
    view.top = view.layout.as_ref().expect("drawn").slots[1].top + 3;
    paint(&mut view, IconMode::Unicode);
    let pointer = (30, 10);
    let before = view.peek_point(pointer.0, pointer.1).expect("a page there");
    wheel(&mut view, MouseEventKind::ScrollUp, pointer, KeyModifiers::CONTROL);
    let now = view.peek_point(pointer.0, pointer.1).expect("a page there");
    assert_eq!((before.0, now.0), (1, 1));
    let scale = view.page_scale(1).expect("drawn");
    assert!(
        (before.1[1] - now.1[1]).abs() * scale <= f32::from(cell_px().1),
        "{before:?} {now:?}"
    );
}

/// A `SyncTeX` file beside `paper.pdf` that places a line of a source all down page 1.
fn with_source(dir: &TempDir) {
    let tex = dir.path().join("paper.tex");
    std::fs::write(&tex, "one\n".repeat(50)).expect("write");
    let mut synctex = format!("SyncTeX Version:1\nInput:1:{}\nContent:\n{{1\n", tex.display());
    synctex.extend((0..80_u32).map(|y| format!("x1,40:657817,{}\n", y * 657_817)));
    synctex += "}1\n";
    let file = std::fs::File::create(dir.path().join("paper.synctex.gz")).expect("create");
    let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    std::io::Write::write_all(&mut gz, synctex.as_bytes()).expect("write");
    gz.finish().expect("finish");
}

#[test]
fn a_click_on_text_asks_for_its_source_and_a_drag_of_the_page_does_not() {
    let dir = tempfile::tempdir().expect("a temp dir");
    with_source(&dir);
    let mut view = view_in(&dir);
    let (w, h) = (view.pages[0].w, view.pages[0].h);
    view.set_test_lines(0, &[("a line", [0.0, 0.0, w, h / 4.0])]);
    click(&mut view, (30, 3));
    assert!(matches!(
        view.take_request(),
        Some(ViewRequest::ShowSource { line: 40, .. })
    ));
    drag(&mut view, (30, 25), (30, 15));
    assert!(view.top > 0);
    assert!(view.take_request().is_none(), "a drag is no click");
}
