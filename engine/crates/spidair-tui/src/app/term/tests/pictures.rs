//! Pictures beside a chat that grows: what of them each cell shows, frame by frame. A terminal (herdr) that scrolls rows moves
//! the pictures on them too, and a picture that is sent once stayed moved (operator, 2026-12-27).

use std::io::Cursor;

use base64::Engine as _;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use image::{ImageFormat, RgbImage};
use ratatui::widgets::{Paragraph, Widget as _};
use spidair_desk::{Frame as Pixels, Span};
use spidair_types::ImageContent;

use super::*;
use crate::panel::cell::cell_px;
use crate::panel::image::{Caps, Live};
use crate::panel::side::{RenderCtx, SideView, ViewIcon};

/// A part of a picture on one cell: the image and placement, and the pixel of the image in the cell's corner.
pub(super) type Part = ((usize, usize), (usize, usize));

/// What is seen on a cell: the image, and its pixel in the cell's corner.
type Pixel = (usize, (usize, usize));

/// The image number of a sixel picture, which has none.
const SIXEL: usize = 0;
const SIZE: (u16, u16) = (171, 48);

impl Screen {
    /// A kitty (`_G`) or sixel (`P`) sequence at the cursor.
    pub(super) fn picture(&mut self, kind: char, body: &str) {
        if kind == 'P' {
            let size = body.split('"').nth(1).and_then(|rest| rest.split('#').next()).unwrap();
            let size: Vec<usize> = size.split(';').map(|n| n.parse().unwrap()).collect();
            let (width, height) = cell_px();
            let (width, height) = (usize::from(width), usize::from(height));
            let cells = (size[2].div_ceil(width), size[3].div_ceil(height));
            self.put((SIXEL, 0), cells, [0, 0, size[2], size[3]]);
            return;
        }
        let keys = body.trim_start_matches('G').split(';').next().unwrap();
        let text = |name: &str| {
            keys.split(',')
                .find_map(|key| key.strip_prefix(name)?.strip_prefix('='))
        };
        let number = |name: &str| text(name).map(|n| n.parse::<usize>().unwrap());
        let image = (number("i").unwrap_or(0), number("p").unwrap_or(0));
        match text("a") {
            Some("p") => {
                self.take_off(|part| part == image);
                let cells = (number("c").unwrap(), number("r").unwrap());
                let [x, y] = ["x", "y"].map(|name| number(name).unwrap_or(0));
                let source = [x, y, number("w").unwrap_or(cells.0), number("h").unwrap_or(cells.1)];
                self.put(image, cells, source);
            }
            Some("d") if text("p").is_some() => self.take_off(|part| part == image),
            Some("d") => self.take_off(|part| part.0 == image.0),
            _ => {}
        }
    }

    fn put(&mut self, image: (usize, usize), (cols, rows): (usize, usize), [x, y, width, height]: [usize; 4]) {
        for (row, line) in self.under.iter_mut().skip(self.row).take(rows).enumerate() {
            for (col, cell) in line.iter_mut().skip(self.col).take(cols).enumerate() {
                cell.push((image, (x + col * width / cols, y + row * height / rows)));
            }
        }
    }

    fn take_off(&mut self, gone: impl Fn((usize, usize)) -> bool) {
        for cell in self.under.iter_mut().flatten() {
            cell.retain(|(image, _)| !gone(*image));
        }
    }

    /// Text that is written takes a sixel picture's pixels off its cell; a kitty picture stays.
    pub(super) fn write_over(&mut self) {
        self.under[self.row][self.col].retain(|(image, _)| image.0 != SIXEL);
    }

    fn text(&self) -> String {
        let lines = self.rows.iter().map(|row| row.iter().collect::<String>());
        lines.collect::<Vec<_>>().join("\n")
    }

    /// The pixels of the pictures on the screen: for each cell the image and the pixel in its corner.
    fn pixels(&self) -> Vec<Vec<Option<Pixel>>> {
        let top = |cell: &Vec<Part>| cell.last().map(|((image, _), pixel)| (*image, *pixel));
        self.under.iter().map(|line| line.iter().map(top).collect()).collect()
    }
}

/// A page as the Browser tab shows it: painted once, and then it stands still.
#[derive(Default)]
struct Page {
    live: Live,
    /// It does not say that it has a picture up.
    silent: bool,
}

impl SideView for Page {
    fn id(&self) -> &'static str {
        "page"
    }

    fn title(&self) -> &'static str {
        "Page"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Browser
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        Paragraph::new("").render(area, buf);
        let cell = cell_px();
        if self.live.needs_whole(area, cell) {
            let (width, height) = (area.width * cell.0, area.height * cell.1);
            let span = Span {
                x: 0,
                y: 0,
                width: width.into(),
                height: height.into(),
            };
            let mut pixels = Pixels::new(span.width, span.height);
            let rows = (0..height).flat_map(|y| std::iter::repeat_n([y.to_le_bytes(), [7, 0]].concat(), width.into()));
            pixels.put(span, &rows.flatten().collect::<Vec<_>>());
            self.live.paint(&pixels, span, area, cell, cx.now);
        }
        self.live.cover(buf);
    }

    fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        self.live.take_pending_write()
    }

    fn shows_picture(&self) -> bool {
        !self.silent && !self.live.is_empty()
    }

    fn hide_images(&mut self) {
        self.live.hide();
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

fn caps(kitty: bool) -> Caps {
    Caps {
        kitty,
        sixel: !kitty,
        color: true,
        truecolor: true,
    }
}

/// A chat with the picture `add` puts in the side column, drawn until the picture is on the screen.
fn beside_a_picture(add: impl FnOnce(&mut App)) -> (Stream, Screen) {
    let mut stream = Stream::new(SIZE.0, SIZE.1, 260);
    let mut screen = Screen::new(SIZE.0.into(), SIZE.1.into());
    add(&mut stream.app);
    stream.app.side.set_collapsed(false);
    // A column with nothing to show stays closed until somebody asks for it.
    stream.app.side.ask();
    let end = Instant::now() + Duration::from_secs(20);
    // A few frames more: the panel slides in, and the picture is made on its own thread.
    let mut settled = 0;
    let mut before = screen.pixels();
    while settled < 5 {
        assert!(Instant::now() < end, "no picture came:\n{}", screen.text());
        std::thread::sleep(Duration::from_millis(5));
        stream.now += Duration::from_millis(200);
        stream.draw(&mut screen);
        let now = screen.pixels();
        let shown = now.iter().flatten().any(Option::is_some);
        settled = if shown && now == before { settled + 1 } else { 0 };
        before = now;
    }
    (stream, screen)
}

/// Draws a long answer; after every frame the screen must have the same pixels of the picture at the same place.
fn stays_while_an_answer_grows(what: &str, add: impl FnOnce(&mut App)) {
    let (mut stream, mut screen) = beside_a_picture(add);
    let still = screen.pixels();
    let text = screen.rows.clone();
    for frame in 0..200 {
        stream.step(&mut screen);
        assert!(
            screen.pixels() == still,
            "{what}: the picture moved or was cut in frame {frame}"
        );
    }
    assert_ne!(screen.rows, text, "the answer grew");
}

#[test]
fn a_page_stands_still_while_an_answer_grows_beside_it() {
    stays_while_an_answer_grows("page", |app| {
        app.side.register(Box::<Page>::default());
        app.select_view("page");
    });
}

fn show_png(app: &mut App) {
    let mut png = Cursor::new(Vec::new());
    let picture = RgbImage::from_fn(300, 700, |x, y| {
        image::Rgb([y / 3, x / 2, y / 20].map(|v| v.to_le_bytes()[0]))
    });
    picture.write_to(&mut png, ImageFormat::Png).unwrap();
    app.show_images(&[ContentBlock::Image(ImageContent {
        data: base64::engine::general_purpose::STANDARD.encode(png.into_inner()),
        mime_type: "image/png".to_owned(),
    })]);
}

#[test]
fn a_picture_in_the_diagrams_tab_stands_still_while_an_answer_grows() {
    for (what, kitty) in [("kitty", true), ("sixel", false)] {
        stays_while_an_answer_grows(what, |app| {
            app.browser_caps = Some(caps(kitty));
            show_png(app);
        });
    }
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "does not say so")]
fn a_view_that_hides_its_picture_from_the_app_is_found() {
    beside_a_picture(|app| {
        app.side.register(Box::new(Page {
            silent: true,
            ..Page::default()
        }));
        app.select_view("page");
    });
}

#[test]
fn the_rows_are_scrolled_again_once_the_picture_is_gone() {
    let (mut stream, mut screen) = beside_a_picture(|app| {
        app.browser_caps = Some(caps(true));
        show_png(app);
    });
    let mut scrolled = |stream: &mut Stream| (0..90).map(|_| stream.step(&mut screen).scroll).sum::<usize>();
    assert_eq!(scrolled(&mut stream), 0, "a scroll would move the picture");
    stream.app.select_view("agents");
    assert!(scrolled(&mut stream) > 0);
}

#[test]
fn the_frame_that_takes_a_picture_off_does_not_scroll_it() {
    let area = Rect::new(0, 0, 6, 12);
    let sink = Sink::default();
    let mut backend = ScrollBackend::new(CrosstermBackend::new(sink.clone()), area);
    let pictures = backend.pictures();
    let mut shown = Buffer::empty(area);
    let mut frame = |first: u16, picture: bool| {
        let mut next = Buffer::empty(area);
        for y in 0..area.height {
            next.set_string(0, y, format!("row {}", first + y), ratatui::style::Style::default());
        }
        pictures.set(picture);
        sink.take();
        backend.draw(shown.diff(&next).into_iter()).unwrap();
        shown = next;
        split(&sink.take()).scroll > 0
    };
    assert!(!frame(10, false), "the first frame moves nothing");
    assert!(frame(11, false));
    assert!(!frame(12, true));
    assert!(!frame(13, false), "its picture leaves after this frame is written");
    assert!(frame(14, false));
}

/// A picture placed while voice is on (and the moves already reported) leaves the mouse modes as they are: its frame
/// asks for no report again.
#[test]
fn a_picture_placed_while_voice_is_on_does_not_ask_for_the_mouse_moves_again() {
    let (mut stream, mut screen) = beside_a_picture(|app| {
        app.browser_caps = Some(caps(true));
        app.handle_terminal(
            Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT)),
            Instant::now(),
        );
        show_png(app);
    });
    assert!(stream.app.voice().is_on(), "voice is on");
    show_png(&mut stream.app);
    let mut placed = false;
    for frame in 0..3 {
        stream.now += Duration::from_millis(200);
        let bytes = stream.draw(&mut screen);
        assert!(
            !bytes.windows(8).any(|part| part == b"\x1b[?1003h"),
            "frame {frame} reports the moves again: {:?}",
            String::from_utf8_lossy(&bytes)
        );
        placed |= bytes.windows(3).any(|part| part == b"\x1b_G");
    }
    assert!(placed, "the new picture is placed in one of the frames");
}
