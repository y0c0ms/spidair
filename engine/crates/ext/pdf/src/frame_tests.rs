//! The page never leaves the screen: the frames of the app are written to a model of a kitty terminal, and after every
//! escape (a multiplexer may draw between two) the page's cells must have a page picture over them.

use std::collections::BTreeMap;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use spidair_tui::app::App;
use spidair_tui::panel::side::SideView as _;

use crate::app_tests::{app_with_pdf, click, draw, mouse, segment, toolbar_row};
use crate::view::PdfView;

/// A placement on the model's screen: its first cell and its size.
#[derive(Debug, Clone, Copy)]
struct Placed {
    at: (u16, u16),
    cells: (u16, u16),
}

/// What a kitty terminal keeps of the graphics escapes: the images with whether they are opaque, and the placements.
#[derive(Default)]
struct Kitty {
    images: BTreeMap<u32, bool>,
    placed: BTreeMap<(u32, u32), Placed>,
    /// The cells that must stay covered by an opaque picture.
    page: Vec<(u16, u16)>,
    /// The bytes of the opaque pictures sent, and how many there were.
    page_sends: usize,
    tile_sends: usize,
    blanks: Vec<String>,
}

impl Kitty {
    fn covered(&self, (x, y): (u16, u16)) -> bool {
        self.placed.iter().any(|((id, _), p)| {
            self.images.get(id) == Some(&true)
                && (p.at.0..p.at.0 + p.cells.0).contains(&x)
                && (p.at.1..p.at.1 + p.cells.1).contains(&y)
        })
    }

    /// Reads one frame's writes, and notes each escape after which a page cell is bare.
    fn feed(&mut self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let mut at = (0, 0);
        let mut rest = text.as_ref();
        while let Some(start) = rest.find('\x1b') {
            rest = &rest[start + 1..];
            if let Some(shift) = rest.strip_prefix("[>") {
                // The request for Shift with the mouse (XTSHIFTESCAPE).
                rest = &shift[shift.find('s').expect("its end") + 1..];
            } else if let Some(cup) = rest.strip_prefix('[') {
                let end = cup.find('H').expect("only cursor moves between the graphics");
                let (row, col) = cup[..end].split_once(';').expect("a row and a column");
                at = (
                    col.parse::<u16>().expect("a column") - 1,
                    row.parse::<u16>().expect("a row") - 1,
                );
                rest = &cup[end + 1..];
            } else if let Some(command) = rest.strip_prefix("_G") {
                let end = command.find("\x1b\\").expect("a whole command");
                self.command(command[..end].split(';').next().expect("its keys"), at);
                rest = &command[end + 2..];
            }
        }
    }

    fn command(&mut self, keys: &str, at: (u16, u16)) {
        let key = |name: &str| {
            keys.split(',')
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
        };
        let number = |name: &str| key(name).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let id = number("i");
        match key("a") {
            Some("t") => {
                // The pages are opaque (RGB in these tests), the tiles over them are RGBA.
                let opaque = key("f") == Some("24");
                self.images.insert(id, opaque);
                self.page_sends += usize::from(opaque);
                self.tile_sends += usize::from(!opaque);
            }
            Some("p") => {
                let cells = (key("c"), key("r"));
                let cells = (
                    cells.0.and_then(|v| v.parse().ok()).expect("columns"),
                    cells.1.and_then(|v| v.parse().ok()).expect("rows"),
                );
                assert!(
                    self.images.contains_key(&id),
                    "a placement of an image that was not sent: {keys}"
                );
                self.placed.insert((id, number("p")), Placed { at, cells });
            }
            Some("d") if key("d") == Some("I") => {
                self.images.remove(&id);
                self.placed.retain(|(image, _), _| *image != id);
            }
            Some("d") => {
                self.placed.remove(&(id, number("p")));
            }
            _ => {}
        }
        if let Some(bare) = self.page.iter().find(|cell| !self.covered(**cell)) {
            self.blanks.push(format!("cell {bare:?} has no page after {keys}"));
        }
    }
}

/// One frame of the UI loop: the draw, then the frame's graphics.
fn frame(app: &mut App, kitty: &mut Kitty) {
    draw(app);
    kitty.feed(&app.take_kitty_write().unwrap_or_default());
}

/// Draws frames for a moment, so that pictures being decoded arrive.
fn frames(app: &mut App, kitty: &mut Kitty) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(250) {
        frame(app, kitty);
        thread::sleep(Duration::from_millis(5));
    }
}

/// An app with a page on the model's screen, whose cells must stay covered from here on, and the cell of the page the tests
/// draw from.
fn page_on_screen(dir: &tempfile::TempDir) -> (App, Kitty, (u16, u16)) {
    let mut app = app_with_pdf(dir);
    let mut kitty = Kitty::default();
    let rows = draw(&mut app);
    click(&mut app, segment(&rows, "Pen"));
    let start = Instant::now();
    while kitty.placed.is_empty() {
        frame(&mut app, &mut kitty);
        assert!(start.elapsed() < Duration::from_secs(10), "the page is placed");
        thread::sleep(Duration::from_millis(5));
    }
    let (x, _) = segment(&rows, "Scroll");
    let y = toolbar_row(&rows) + 1;
    // Cells down the left part of the page, which every zoom shows.
    kitty.page = (0..12).flat_map(|dy| [(x, y + dy), (x + 20, y + dy)]).collect();
    assert!(
        kitty.page.iter().all(|cell| kitty.covered(*cell)),
        "the page covers its cells"
    );
    kitty.page_sends = 0;
    (app, kitty, (x, y))
}

#[test]
fn a_stroke_never_takes_the_page_off_the_screen_or_sends_it_again() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let (mut app, mut kitty, (x, y)) = page_on_screen(&dir);
    for stroke in 0..3 {
        let row = y + 2 + stroke;
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), (x + 2, row));
        for step in 1..20 {
            mouse(
                &mut app,
                MouseEventKind::Drag(MouseButton::Left),
                (x + 2 + step, row + step % 3),
            );
            let tiles = kitty.tile_sends;
            frame(&mut app, &mut kitty);
            assert!(
                kitty.tile_sends > tiles,
                "the stroke is on the screen in the frame of its drag"
            );
        }
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), (x + 21, row));
        frames(&mut app, &mut kitty);
    }
    assert_eq!(kitty.blanks, Vec::<String>::new(), "a moment without the page");
    assert_eq!(kitty.page_sends, 0, "the page itself is not sent for a stroke");
}

#[test]
fn a_page_at_rest_asks_for_no_frame() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let (mut app, mut kitty, _) = page_on_screen(&dir);
    frames(&mut app, &mut kitty);
    let view = app.side().view::<PdfView>().expect("the PDF view");
    assert_eq!(view.deadline_shown(Instant::now(), true), None, "nothing to wait for");
}

#[test]
fn a_zoom_shows_the_page_it_has_until_the_new_one_is_up() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let (mut app, mut kitty, (x, y)) = page_on_screen(&dir);
    // Cells about the middle, which a zoom holds: a strip at a side can be outside the picture of the level before, as it is
    // after a pan, until the new one is there.
    kitty.page = (0..12).flat_map(|dy| [(x + 20, y + dy), (x + 34, y + dy)]).collect();
    assert!(
        kitty.page.iter().all(|cell| kitty.covered(*cell)),
        "the page covers its cells"
    );
    for key in ['s', '+', '+', '-'] {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        app.handle_terminal(Event::Key(key), Instant::now());
        frames(&mut app, &mut kitty);
    }
    assert!(
        kitty.page_sends >= 3,
        "each zoom has its own picture: {}",
        kitty.page_sends
    );
    assert_eq!(kitty.blanks, Vec::<String>::new(), "a moment without the page");
    assert_eq!(
        kitty.images.values().filter(|opaque| **opaque).count(),
        1,
        "the old pictures are freed"
    );
}
