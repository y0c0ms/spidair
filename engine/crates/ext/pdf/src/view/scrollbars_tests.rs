//! The two scroll bars: where they are, what they show, and the mouse on them.

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use spidair_pdf::wire::PageSize;
use spidair_tui::panel::side::SideView;
use spidair_tui::prompt_frame::icons::IconMode;
use tempfile::TempDir;

use super::PdfView;
use super::marking_tests::{H, W, drag, keys, mouse, paint, view_in};
use super::scrollbars::Axis;

/// Where the vertical bar's column is, and the rows the pages have while there is no bar under them.
const RIGHT: u16 = W - 1;
/// The buttons under the page take these rows.
const BUTTON_ROWS: u16 = 2;
const ROWS: u16 = H - 2 - BUTTON_ROWS;

/// A view on three pages, drawn.
fn three_pages(dir: &TempDir) -> PdfView {
    let mut view = view_in(dir);
    view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 3];
    paint(&mut view, IconMode::Unicode);
    view
}

fn column(screen: &[String], x: u16, rows: std::ops::Range<u16>) -> String {
    rows.map(|y| screen[usize::from(y)].chars().nth(usize::from(x)).expect("a cell"))
        .collect()
}

fn click(view: &mut PdfView, cell: (u16, u16)) {
    mouse(view, MouseEventKind::Down(MouseButton::Left), cell, KeyModifiers::NONE);
    mouse(view, MouseEventKind::Up(MouseButton::Left), cell, KeyModifiers::NONE);
}

#[test]
fn a_document_taller_than_the_view_has_a_bar_in_the_right_margin() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    let screen = paint(&mut view, IconMode::Unicode);
    let bar = column(&screen, RIGHT, 1..ROWS + 1);
    let total = view.layout.as_ref().expect("drawn").total;
    let size = usize::try_from(u32::from(ROWS) * u32::from(ROWS) / total).expect("small");
    assert_eq!(
        bar,
        format!("{}{}", "█".repeat(size), "░".repeat(usize::from(ROWS) - size)),
        "the share on show"
    );
    assert_eq!(view.page_area(view.body).right(), RIGHT, "the pages end before it");
    assert_eq!(view.bars.len(), 1, "nothing is wider than the view");
    let ascii = paint(&mut view, IconMode::Ascii);
    assert_eq!(
        column(&ascii, RIGHT, 1..ROWS + 1),
        format!("{}{}", "#".repeat(size), "|".repeat(usize::from(ROWS) - size))
    );
}

#[test]
fn a_document_that_fits_has_no_bar() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "--");
    let screen = paint(&mut view, IconMode::Unicode);
    assert!(view.bars.is_empty());
    assert_eq!(column(&screen, RIGHT, 1..ROWS + 1), " ".repeat(usize::from(ROWS)));
}

#[test]
fn a_zoomed_page_has_a_bar_under_it_which_takes_no_row_of_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    keys(&mut view, "+++");
    let screen = paint(&mut view, IconMode::Ascii);
    let area = view.page_area(view.body);
    assert_eq!(area.bottom(), ROWS, "the pages end above the bar");
    let row = &screen[usize::from(area.bottom())];
    let cells = usize::from(area.width);
    let bar: String = row.chars().skip(1).take(cells).collect();
    assert_eq!(
        bar.matches('#').count(),
        cells / 2,
        "half of a page at 200 % shows: {bar}"
    );
    assert_eq!(bar.matches('-').count(), cells - cells / 2, "{bar}");
    keys(&mut view, "---");
    paint(&mut view, IconMode::Ascii);
    assert_eq!(view.page_area(view.body).bottom(), ROWS + 1, "and gives the row back");
}

#[test]
fn a_press_on_a_track_jumps_there_and_the_thumb_drags() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    keys(&mut view, "+++");
    view.top = 0;
    view.pan = 0;
    paint(&mut view, IconMode::Unicode);
    let area = view.page_area(view.body);
    let end = view.layout.as_ref().expect("drawn").total - u32::from(area.height);

    click(&mut view, (RIGHT, area.bottom() - 1));
    assert_eq!(view.top, end, "the foot of the track is the end");
    paint(&mut view, IconMode::Unicode);
    drag(&mut view, (RIGHT, area.bottom() - 1), (RIGHT, 0));
    assert_eq!(view.top, 0, "the thumb dragged past the top of the track");

    let bottom = area.bottom();
    paint(&mut view, IconMode::Unicode);
    click(&mut view, (area.right() - 1, bottom));
    assert_eq!(view.pan, view.max_pan(view.zoom()), "the right end of the page");
    paint(&mut view, IconMode::Unicode);
    let thumb = view
        .bars
        .iter()
        .find(|bar| bar.axis == Axis::Across)
        .expect("the bar")
        .thumb;
    drag(&mut view, (1 + thumb.0, bottom), (1, bottom));
    assert_eq!((view.pan, view.top), (0, 0));
}

#[test]
fn a_press_on_the_thumb_moves_nothing_until_it_is_dragged() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    view.top = 1;
    paint(&mut view, IconMode::Unicode);
    click(&mut view, (RIGHT, 1));
    assert_eq!(view.top, 1);
}

#[test]
fn the_bars_take_the_press_in_every_mode_and_draw_nothing_there() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    keys(&mut view, "p");
    paint(&mut view, IconMode::Unicode);
    let press = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: RIGHT,
        row: 20,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.grabs_press(press, Rect::new(0, 0, W, H)));
    click(&mut view, (RIGHT, 20));
    assert!(view.top > 0);
    assert_eq!(view.marks.rev(), 0, "no stroke");
}

fn across(view: &PdfView) -> Option<super::scrollbars::Bar> {
    view.bars.iter().copied().find(|bar| bar.axis == Axis::Across)
}

#[test]
fn a_pane_too_small_for_a_page_shows_none_and_a_small_one_keeps_its_row_for_the_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let rows = |view: &PdfView, w, h| view.page_area(Rect::new(0, 0, w, h)).height;
    for (w, h) in [(1, 10), (2, 10), (10, 1), (10, 2)] {
        assert_eq!(rows(&view, w, h), 0, "{w}x{h}");
    }
    // A body of eight rows or more gives a third of them at most to the buttons.
    assert_eq!(rows(&view, 3, 10), 5);
    assert_eq!(rows(&view, 10, 3), 1);
    keys(&mut view, "+++");
    assert_eq!(rows(&view, 10, 3), 1, "no bar takes the only row");
    assert_eq!(rows(&view, 10, 4), 1);
}

#[test]
fn a_zoomed_page_in_a_pane_of_one_page_row_has_no_bar_under_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    keys(&mut view, "+++");
    let area = Rect::new(0, 0, W, 3);
    let cx = spidair_tui::panel::side::RenderCtx {
        theme: &spidair_tui::theme::Theme::default(),
        low_motion: true,
        now: std::time::Instant::now(),
        icons: IconMode::Unicode,
    };
    view.bars.clear();
    view.render(area, &mut ratatui::buffer::Buffer::empty(area), &cx);
    assert!(across(&view).is_none());
}

#[test]
fn a_document_of_exactly_the_view_has_no_bar() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = view_in(&dir);
    let layout = view.layout.as_ref().expect("drawn");
    let (cols, cell) = (f32::from(layout.cols), layout.cell);
    // Half a row short of the view's rows, which rounds up to them.
    let h = 612.0 * (f32::from(ROWS) - 0.5) * f32::from(cell.1) / (cols * f32::from(cell.0));
    view.pages = vec![PageSize { w: 612.0, h }];
    paint(&mut view, IconMode::Unicode);
    assert_eq!(view.layout.as_ref().expect("drawn").total, u32::from(ROWS));
    assert!(view.bars.is_empty());
}

#[test]
fn the_bar_under_a_page_shows_where_it_is_panned_and_is_taken_where_it_is_pressed() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut view = three_pages(&dir);
    keys(&mut view, "+++");
    let max = view.max_pan(view.zoom());
    view.pan = max / 2;
    paint(&mut view, IconMode::Unicode);
    let bar = across(&view).expect("the bar");
    let (first, size) = bar.thumb;
    let room = bar.track.width - size;
    assert!(first.abs_diff(room / 2) <= 1, "halfway: {first} of {room}");

    // A drag of one cell from inside the thumb moves the page by one cell of the track.
    let (x, y) = (bar.track.x, bar.track.y);
    let held = x + first + 3;
    drag(&mut view, (held, y), (held + 1, y));
    let step = max / u32::from(room);
    assert!(view.pan.abs_diff(u32::from(first + 1) * step) <= step, "{}", view.pan);

    // A press beside the thumb brings its middle there.
    view.pan = 0;
    paint(&mut view, IconMode::Unicode);
    let at = bar.track.width - size / 2 - 3;
    click(&mut view, (x + at, y));
    paint(&mut view, IconMode::Unicode);
    let (first, size) = across(&view).expect("the bar").thumb;
    assert!((first + size / 2).abs_diff(at) <= 1, "{first}+{size}/2 at {at}");
}
