//! The painter against a small sixel terminal that draws what it reads.

use proptest::prelude::*;

use super::*;

const CELL: (u16, u16) = (4, 5);
const AREA: Rect = Rect {
    x: 3,
    y: 2,
    width: 21,
    height: 9,
};

/// The bytes a terminal reads, from where it is.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take(&mut self, wanted: &str) -> bool {
        let rest = self.0.strip_prefix(wanted.as_bytes());
        self.0 = rest.unwrap_or(self.0);
        rest.is_some()
    }

    fn skip(&mut self, wanted: &str) {
        assert!(
            self.take(wanted),
            "{wanted:?} before {:?}",
            String::from_utf8_lossy(self.0)
        );
    }

    /// A channel of a colour, as a byte.
    fn percent(&mut self) -> u8 {
        self.skip(";");
        u8::try_from((self.number() * 255 + 50) / 100).unwrap()
    }

    fn number(&mut self) -> u32 {
        let digits = self.0.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let (number, rest) = self.0.split_at(digits);
        self.0 = rest;
        std::str::from_utf8(number).unwrap().parse().unwrap()
    }
}

/// The picture part of a terminal: the pixels over [`AREA`]'s cells, drawn by sixel strings.
struct Terminal {
    cell: (u16, u16),
    pixels: Frame,
}

/// A sixel picture being drawn: where it is, its size, and the pen.
struct Drawing {
    corner: (u32, u32),
    size: (u32, u32),
    palette: Vec<[u8; 4]>,
    colour: usize,
    at: (u32, u32),
    set: u32,
}

impl Terminal {
    fn new(area: Rect, cell: (u16, u16)) -> Self {
        let size = (pixels(area.width, cell.0), pixels(area.height, cell.1));
        Self {
            cell,
            pixels: Frame::new(size.0, size.1),
        }
    }

    fn read(&mut self, area: Rect, bytes: &[u8]) {
        let mut bytes = Bytes(bytes);
        while !bytes.0.is_empty() {
            bytes.skip("\x1b7\x1b[");
            let row = bytes.number() - 1 - u32::from(area.y);
            bytes.skip(";");
            let column = bytes.number() - 1 - u32::from(area.x);
            bytes.skip("H\x1bP0;1;0q\"1;1;");
            let width = bytes.number();
            bytes.skip(";");
            let mut drawing = Drawing {
                corner: (column * u32::from(self.cell.0), row * u32::from(self.cell.1)),
                size: (width, bytes.number()),
                palette: vec![[0; 4]; COLOURS],
                colour: 0,
                at: (0, 0),
                set: 0,
            };
            while !bytes.take("\x1b\\") {
                self.step(&mut drawing, &mut bytes);
            }
            bytes.skip("\x1b8");
            assert_eq!(drawing.set, drawing.size.0 * drawing.size.1, "every pixel once");
        }
    }

    fn step(&mut self, drawing: &mut Drawing, bytes: &mut Bytes<'_>) {
        if bytes.take("$") {
            drawing.at.0 = 0;
        } else if bytes.take("-") {
            drawing.at = (0, drawing.at.1 + 6);
        } else if bytes.take("#") {
            drawing.colour = bytes.number() as usize;
            if bytes.take(";2") {
                let [red, green, blue] = [bytes.percent(), bytes.percent(), bytes.percent()];
                drawing.palette[drawing.colour] = [blue, green, red, 0];
            }
        } else {
            let count = if bytes.take("!") { bytes.number() } else { 1 };
            let bits = bytes.0[0] - 63;
            bytes.0 = &bytes.0[1..];
            let rows = (0..6).filter(|row| bits >> row & 1 == 1);
            for (row, x) in rows.flat_map(|row| (0..count).map(move |x| (row, x))) {
                self.dot(drawing, (drawing.at.0 + x, drawing.at.1 + row));
            }
            drawing.at.0 += count;
        }
    }

    fn dot(&mut self, drawing: &mut Drawing, (x, y): (u32, u32)) {
        assert!(x < drawing.size.0 && y < drawing.size.1, "outside of its own size");
        drawing.set += 1;
        let dot = Span {
            x: drawing.corner.0 + x,
            y: drawing.corner.1 + y,
            width: 1,
            height: 1,
        };
        self.pixels.put(dot, &drawing.palette[drawing.colour]);
    }
}

fn frame(area: Rect, cell: (u16, u16), pixel: impl Fn(u32, u32) -> [u8; 3]) -> Frame {
    let (width, height) = (pixels(area.width, cell.0), pixels(area.height, cell.1));
    let mut frame = Frame::new(width, height);
    let all = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let bytes: Vec<u8> = all
        .flat_map(|(x, y)| {
            let [blue, green, red] = pixel(x, y);
            [blue, green, red, 0]
        })
        .collect();
    frame.put(frame.whole().unwrap(), &bytes);
    frame
}

/// The largest and the mean distance of a channel between two pictures.
fn distance(one: &Frame, other: &Frame) -> (u8, f64) {
    let (mut largest, mut sum, mut count) = (0, 0.0, 0.0);
    for y in 0..one.height() {
        let pairs = one.row(y, 0, one.width()).iter().zip(other.row(y, 0, one.width()));
        for (_, (one, other)) in pairs.enumerate().filter(|(at, _)| at % 4 != 3) {
            largest = largest.max(one.abs_diff(*other));
            sum += f64::from(one.abs_diff(*other));
            count += 1.0;
        }
    }
    (largest, sum / count)
}

/// Text on a page: few colours in short runs.
fn page(x: u32, y: u32) -> [u8; 3] {
    match (x * 7 + y * 13) % 11 {
        0..=6 => [255, 255, 255],
        7 => [255, 226, 211],
        8 => [40, 40, 40],
        _ => [120, 118, 131],
    }
}

fn paint(live: &mut LiveSixel, terminal: &mut Terminal, frame: &Frame, changed: Span) -> u64 {
    live.paint(frame, changed, AREA, CELL);
    if let Some(bytes) = live.take_pending_write() {
        terminal.read(AREA, &bytes);
    }
    live.take_sent()
}

#[test]
fn the_terminal_shows_the_page_and_gets_only_what_changes() {
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let mut now = frame(AREA, CELL, page);
    let whole = now.whole().unwrap();
    assert!(live.is_empty() && live.needs_whole(AREA, CELL));
    assert_eq!(paint(&mut live, &mut terminal, &now, whole), 84 * 45);
    assert!(
        distance(&now, &terminal.pixels).0 <= 2,
        "{:?}",
        distance(&now, &terminal.pixels)
    );
    assert!(!live.needs_whole(AREA, CELL));

    assert_eq!(paint(&mut live, &mut terminal, &now, whole), 0, "nothing changed");
    let cursor = Span {
        x: 41,
        y: 22,
        width: 1,
        height: 3,
    };
    now.put(cursor, &[1; 12]);
    // A block of eight cells.
    assert_eq!(paint(&mut live, &mut terminal, &now, cursor), 32 * 5);
    assert!(distance(&now, &terminal.pixels).0 <= 2);
}

#[test]
fn cells_that_are_no_multiple_of_six_high_are_drawn_whole() {
    for cell in [(9, 19), (10, 20), (10, 22), (1, 1)] {
        let mut live = LiveSixel::default();
        let mut terminal = Terminal::new(AREA, cell);
        let now = frame(AREA, cell, page);
        live.paint(&now, now.whole().unwrap(), AREA, cell);
        terminal.read(AREA, &live.take_pending_write().unwrap());
        assert!(distance(&now, &terminal.pixels).0 <= 2, "{cell:?}");
    }
}

#[test]
fn a_photo_with_thousands_of_colours_is_near() {
    let photo =
        |x: u32, y: u32| [x * 3 % 256, y * 5 % 256, (x + y) * 2 % 256].map(|value| u8::try_from(value).unwrap());
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let now = frame(AREA, CELL, photo);
    paint(&mut live, &mut terminal, &now, now.whole().unwrap());
    let (_, mean) = distance(&now, &terminal.pixels);
    assert!(mean < 9.0, "{mean}");
}

#[test]
fn a_rare_colour_stays_beside_a_photo() {
    let link = [230, 20, 20];
    let photo = |x: u32, y: u32| {
        if (x, y) == (7, 7) {
            return link;
        }
        [90 + x, 100 + y, 90 + u32::midpoint(x, y)].map(|value| u8::try_from(value).unwrap())
    };
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let now = frame(AREA, CELL, photo);
    paint(&mut live, &mut terminal, &now, now.whole().unwrap());
    let shown = terminal.pixels.row(7, 7, 1);
    assert!(
        shown.iter().zip(link).all(|(shown, link)| shown.abs_diff(link) < 12),
        "{shown:?}"
    );
}

#[test]
fn a_picture_that_is_behind_the_new_size_is_filled() {
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let small = Rect {
        width: 11,
        height: 4,
        ..AREA
    };
    let now = frame(small, CELL, |_, _| [9, 200, 100]);
    paint(&mut live, &mut terminal, &now, now.whole().unwrap());
    let filled = frame(AREA, CELL, |_, _| [9, 200, 100]);
    assert!(distance(&filled, &terminal.pixels).0 <= 2);
}

#[test]
fn a_hidden_picture_comes_whole_again() {
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let now = frame(AREA, CELL, page);
    let whole = now.whole().unwrap();
    paint(&mut live, &mut terminal, &now, whole);
    live.hide();
    assert!(live.is_empty() && live.needs_whole(AREA, CELL) && live.take_pending_write().is_none());
    assert_eq!(paint(&mut live, &mut terminal, &now, whole), 84 * 45);
    assert!(live.needs_whole(Rect { x: 4, ..AREA }, CELL) && live.needs_whole(AREA, (4, 6)));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever changes, the terminal shows the last frame.
    #[test]
    fn the_terminal_always_shows_the_last_frame(changes in prop::collection::vec((0_u32..84, 0_u32..45, 1_u32..40, 1_u32..30, any::<[u8; 3]>()), 1..8)) {
        let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
        let mut now = frame(AREA, CELL, page);
        paint(&mut live, &mut terminal, &now, now.whole().unwrap());
        for (x, y, width, height, [blue, green, red]) in changes {
            let part = Span { x, y, width, height }.within(84, 45).unwrap();
            now.put(part, &[blue, green, red, 0].repeat((part.width * part.height) as usize));
            paint(&mut live, &mut terminal, &now, part);
            prop_assert!(distance(&now, &terminal.pixels).0 <= 2);
        }
    }
}

#[test]
fn nothing_is_painted_into_no_cells() {
    for (area, cell) in [(Rect::ZERO, CELL), (AREA, (0, CELL.1)), (AREA, (CELL.0, 0))] {
        let mut live = LiveSixel::default();
        let now = frame(AREA, CELL, page);
        live.paint(&now, now.whole().unwrap(), area, cell);
        assert!(
            live.take_pending_write().is_none() && live.is_empty(),
            "{area:?} {cell:?}"
        );
    }
}

#[test]
fn the_cells_under_the_picture_are_emptied() {
    use ratatui::buffer::Buffer;
    use ratatui::style::Style;
    let mut live = LiveSixel::default();
    let now = frame(AREA, CELL, page);
    live.paint(&now, now.whole().unwrap(), AREA, CELL);
    let mut buf = Buffer::empty(AREA);
    buf.set_string(AREA.x, AREA.y, "word", Style::default());
    buf.set_string(AREA.right() - 1, AREA.bottom() - 1, "x", Style::default());
    live.cover(&mut buf);
    for y in AREA.y..AREA.bottom() {
        for x in AREA.x..AREA.right() {
            assert_eq!(buf[(x, y)].symbol(), " ", "{x},{y}");
        }
    }
}

#[test]
fn a_page_with_few_colours_keeps_them_exact() {
    // Colours a palette reduced to eight levels a channel would move by up to four.
    // 0 and 7 fall into one box of a palette reduced to five bits a channel, and come out as their mean 3.
    let colours = [
        [4, 4, 4],
        [7, 7, 7],
        [0, 0, 0],
        [250, 240, 231],
        [200, 33, 19],
        [255, 255, 255],
    ];
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let now = frame(AREA, CELL, |x, y| colours[((x / 3 + y / 5) as usize) % colours.len()]);
    live.paint(&now, now.whole().unwrap(), AREA, CELL);
    terminal.read(AREA, &live.take_pending_write().unwrap());
    let (largest, _) = distance(&now, &terminal.pixels);
    assert!(largest <= 1, "a colour moved by {largest}");
}

#[test]
fn two_colours_that_start_in_the_same_slot_both_keep_their_colour() {
    let start = |[red, green, blue]: [u8; 3]| {
        let mixed = (u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue)).wrapping_mul(0x9e37_79b1);
        mixed >> (u32::BITS - 10)
    };
    let first = [10_u8, 20, 30];
    let second = (1..=u8::MAX)
        .flat_map(|blue| (1..=u8::MAX).map(move |green| [10, green, blue]))
        .find(|colour| start(*colour) == start(first))
        .unwrap();
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let now = frame(AREA, CELL, |x, y| if (x + y) % 2 == 0 { first } else { second });
    live.paint(&now, now.whole().unwrap(), AREA, CELL);
    terminal.read(AREA, &live.take_pending_write().unwrap());
    let (largest, _) = distance(&now, &terminal.pixels);
    assert!(largest <= 1, "a colour moved by {largest}");
}
