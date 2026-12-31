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
fn a_palette_holds_256_colours_and_no_more() {
    let colours: Vec<[u8; 3]> = (0..=255).map(|blue| [1, 2, blue]).collect();
    let (palette, picture) = few_colours(&colours).unwrap();
    assert_eq!(palette, colours);
    assert_eq!(picture, (0..=255).collect::<Vec<u8>>());
    let one_more: Vec<[u8; 3]> = colours.into_iter().chain([[9, 9, 9]]).collect();
    assert!(few_colours(&one_more).is_none());
}

#[test]
fn colours_keep_the_five_high_bits_of_each_channel() {
    assert_eq!(reduced([255, 255, 255]), 32767);
    assert_eq!(reduced([8, 0, 0]), 1024);
    assert_eq!(reduced([0, 8, 0]), 32);
    assert_eq!(reduced([0, 0, 8]), 1);
    assert_eq!(reduced([255, 0, 7]), 31 * 1024);
}

fn heap(count: u32, sums: [u32; 3]) -> (usize, Heap) {
    (0, Heap { count, sums })
}

#[test]
fn a_boxs_colour_is_its_pixels_rounded_mean() {
    assert_eq!(mean(&[heap(4, [10, 11, 12])]), [3, 3, 3]);
    assert_eq!(mean(&[heap(1, [9, 0, 250]), heap(3, [21, 4, 750])]), [8, 1, 250]);
}

#[test]
fn a_boxs_spread_is_its_widest_channel_weighed_by_its_pixels() {
    // Means: 10 and 20 red, 30 and 34 green.
    let heaps = [heap(4, [40, 120, 0]), heap(5, [100, 170, 0])];
    assert_eq!(spread(&heaps), (0, 10 * 10 * 3));
}

#[test]
fn a_box_is_cut_where_half_of_its_pixels_are() {
    let counts = |counts: &[u32]| half_of_pixels(&counts.iter().map(|count| heap(*count, [0; 3])).collect::<Vec<_>>());
    assert_eq!(counts(&[1, 1, 2]), 2);
    assert_eq!(counts(&[1, 4, 1]), 1);
    assert_eq!(counts(&[1, 1, 1, 1, 1]), 2);
    assert_eq!(counts(&[9, 1]), 1, "the first part is never empty");
}

#[test]
fn boxes_are_cut_until_there_are_256_or_none_has_two_colours() {
    let first = cut((0..300).map(|level| heap(1, [level, 0, 0])).collect());
    assert_eq!(first.len(), 256);
    assert_eq!(first.iter().map(Vec::len).sum::<usize>(), 300);
    let (palette, picture) = best_colours(&[[0, 0, 0], [255, 255, 255], [0, 0, 0]]);
    assert_eq!(palette, [[0, 0, 0], [255, 255, 255]]);
    assert_eq!(picture, [0, 1, 0]);
}

/// Colours that differ in one channel only, beside more colours than a palette has, each keep their own.
#[test]
fn a_patch_of_each_channel_stays_its_own_colour_beside_many_others() {
    let patches = [
        [0, 0, 0],
        [32, 0, 0],
        [128, 0, 0],
        [0, 0, 128],
        [0, 128, 0],
        [255, 0, 0],
        [0, 255, 255],
    ];
    let area = AREA;
    let patch = |x: u32, y: u32| (y < 10).then(|| patches[(x / 12) as usize]);
    let now = frame(area, CELL, |x, y| {
        patch(x, y)
            .unwrap_or_else(|| [160 + x, 120 + y * 3, 180 + (x + y) % 60].map(|value| u8::try_from(value).unwrap()))
    });
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(area, CELL));
    paint(&mut live, &mut terminal, &now, now.whole().unwrap());
    for x in 0..84 {
        let shown = terminal.pixels.row(5, x, 1);
        let wanted = now.row(5, x, 1);
        let near = shown
            .iter()
            .zip(wanted)
            .take(3)
            .all(|(shown, wanted)| shown.abs_diff(*wanted) <= 2);
        assert!(near, "{x}: {shown:?} for {wanted:?}");
    }
}

#[test]
fn runs_of_four_and_more_are_written_with_their_count() {
    let written = |bits, count| {
        let mut out = String::new();
        run(&mut out, bits, count);
        out
    };
    assert_eq!(written(0, 3), "???");
    assert_eq!(written(1, 4), "!4@");
    assert_eq!(written(63, 120), "!120~");
}

#[test]
fn a_sixel_picture_of_two_colours_is_written_band_by_band() {
    let red = [0, 0, 255, 0];
    let mut now = Frame::new(2, 7);
    now.put(now.whole().unwrap(), &red.repeat(14));
    now.put(
        Span {
            x: 1,
            y: 6,
            width: 1,
            height: 1,
        },
        &[0; 4],
    );
    let written = encode(&now, now.whole().unwrap());
    assert_eq!(written, "\x1bP0;1;0q\"1;1;2;7#0;2;100;0;0#1;2;0;0;0#0~~-#0@$#1?@\x1b\\");
}

/// The browser is behind a new size in one direction only: the rest is filled all the same, over what was there.
#[test]
fn a_picture_that_is_narrower_or_lower_than_its_cells_is_filled() {
    for behind in [Rect { width: 11, ..AREA }, Rect { height: 4, ..AREA }] {
        let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
        let now = frame(AREA, CELL, page);
        paint(&mut live, &mut terminal, &now, now.whole().unwrap());
        let small = frame(behind, CELL, |_, _| [9, 200, 100]);
        // What the display says changed is inside its old picture only.
        let changed = Span {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        paint(&mut live, &mut terminal, &small, changed);
        let filled = frame(AREA, CELL, |_, _| [9, 200, 100]);
        assert!(distance(&filled, &terminal.pixels).0 <= 2, "{behind:?}");
    }
}

/// The display says which rows changed: only those are looked at, and only the block that differs is sent.
#[test]
fn only_the_changed_rows_are_looked_at_and_only_their_block_is_sent() {
    let (mut live, mut terminal) = (LiveSixel::default(), Terminal::new(AREA, CELL));
    let mut now = frame(AREA, CELL, page);
    paint(&mut live, &mut terminal, &now, now.whole().unwrap());
    let dot = |x, y| Span {
        x,
        y,
        width: 1,
        height: 1,
    };
    // Cell 17, in the block of cells 16 to 19 (the last two cells are a part of their own).
    now.put(dot(70, 22), &[1, 1, 1, 0]);
    assert_eq!(paint(&mut live, &mut terminal, &now, dot(70, 22)), 3 * 4 * 5);
    now.put(dot(70, 22), &[2, 2, 2, 0]);
    assert_eq!(
        paint(&mut live, &mut terminal, &now, dot(70, 40)),
        0,
        "not in those rows"
    );
}
