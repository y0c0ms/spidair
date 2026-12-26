//! The painter against a small terminal that keeps the sheets and their placements and builds the screen from them.

use std::collections::BTreeMap;
use std::io::Read as _;

use proptest::prelude::*;

use super::*;

const CELL: (u16, u16) = (4, 5);
const AREA: Rect = Rect {
    x: 3,
    y: 2,
    width: 21,
    height: 12,
};

/// A placement: the cell, the size in cells and the source rectangle.
type Placed = ((u32, u32), (u32, u32), [u32; 4]);

#[derive(Default)]
struct Terminal {
    images: BTreeMap<u32, (u32, u32, Vec<u8>)>,
    placed: BTreeMap<(u32, u32), Placed>,
    cursor: (u32, u32),
}

fn number(keys: &BTreeMap<String, String>, key: &str) -> u32 {
    keys.get(key).and_then(|value| value.parse().ok()).unwrap_or(0)
}

fn unbase64(text: &str) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).unwrap()
}

/// The pixels a transmission carries: in a named file or memory, or packed.
fn pixels(medium: Option<&str>, raw: Vec<u8>) -> Vec<u8> {
    let Some(medium) = medium else {
        let mut pixels = Vec::new();
        flate2::read::ZlibDecoder::new(raw.as_slice())
            .read_to_end(&mut pixels)
            .unwrap();
        return pixels;
    };
    let name = String::from_utf8(raw).unwrap();
    let path = if medium == "s" {
        format!("/dev/shm/{name}")
    } else {
        name
    };
    let pixels = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    pixels
}

impl Terminal {
    fn read(&mut self, bytes: &[u8]) {
        let text = std::str::from_utf8(bytes).unwrap();
        let mut open: Option<(BTreeMap<String, String>, String)> = None;
        for part in text.split('\x1b') {
            if let Some(at) = part.strip_prefix('[').and_then(|rest| rest.strip_suffix('H')) {
                let (row, column) = at.split_once(';').unwrap();
                self.cursor = (column.parse::<u32>().unwrap() - 1, row.parse::<u32>().unwrap() - 1);
            }
            let Some(body) = part.strip_prefix("_G") else { continue };
            let (keys, data) = body.split_once(';').unwrap_or((body, ""));
            let keys: BTreeMap<String, String> = keys
                .split(',')
                .filter_map(|pair| pair.split_once('='))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect();
            let more = number(&keys, "m") == 1;
            let (first, mut all) = open.take().unwrap_or((keys, String::new()));
            all.push_str(data);
            if more {
                open = Some((first, all));
                continue;
            }
            self.apply(&first, &all);
        }
    }

    fn apply(&mut self, keys: &BTreeMap<String, String>, data: &str) {
        let id = number(keys, "i");
        match keys.get("a").map(String::as_str) {
            Some("t") => {
                let pixels = pixels(keys.get("t").map(String::as_str), unbase64(data));
                let (width, height) = (number(keys, "s"), number(keys, "v"));
                assert_eq!(pixels.len(), (width * height * 3) as usize);
                self.images.insert(id, (width, height, pixels));
            }
            Some("p") => {
                assert_eq!(keys["z"], "-1", "below the text");
                let [left, top, w, h] = ["x", "y", "w", "h"].map(|key| number(keys, key));
                let [columns, rows, placement] = ["c", "r", "p"].map(|key| number(keys, key));
                assert_eq!(
                    (w, h),
                    (columns * u32::from(CELL.0), rows * u32::from(CELL.1)),
                    "pixels are not scaled"
                );
                let (width, height, _) = self.images.get(&id).expect("a placement of a picture that is there");
                assert!(left + w <= *width && top + h <= *height, "a part inside the picture");
                self.placed
                    .insert((id, placement), (self.cursor, (columns, rows), [left, top, w, h]));
            }
            Some("d") if keys["d"] == "I" => {
                self.images.remove(&id);
                self.placed.retain(|(image, _), _| *image != id);
            }
            Some("d") => {
                self.placed.remove(&(id, number(keys, "p")));
            }
            other => panic!("an escape the painter does not send: {other:?}"),
        }
    }

    /// The pixels over [`AREA`]; every pixel must be covered once.
    fn screen(&self) -> Vec<[u8; 3]> {
        let width = u32::from(AREA.width * CELL.0);
        let height = u32::from(AREA.height * CELL.1);
        let mut out = vec![None; (width * height) as usize];
        for ((id, _), ((column, row), _, [x, y, w, h])) in &self.placed {
            let (stride, _, pixels) = &self.images[id];
            let left = (column - u32::from(AREA.x)) * u32::from(CELL.0);
            let top = (row - u32::from(AREA.y)) * u32::from(CELL.1);
            for (dy, dx) in (0..*h).flat_map(|dy| (0..*w).map(move |dx| (dy, dx))) {
                let from = (((y + dy) * stride + x + dx) * 3) as usize;
                let to = &mut out[((top + dy) * width + left + dx) as usize];
                assert!(to.is_none(), "two parts over one pixel");
                *to = Some([pixels[from], pixels[from + 1], pixels[from + 2]]);
            }
        }
        out.into_iter()
            .map(|pixel| pixel.expect("a pixel with no part over it"))
            .collect()
    }
}

fn byte(value: u32) -> u8 {
    u8::try_from(value).unwrap_or(u8::MAX)
}

/// A page of coloured lines, `offset` pixels scrolled, under a bar that stays, with a scroll bar at the right.
fn page(offset: u32, bar: u32) -> Frame {
    let (width, height) = (u32::from(AREA.width * CELL.0), u32::from(AREA.height * CELL.1));
    let mut frame = Frame::new(width, height);
    for y in 0..height {
        let line = if y < bar { 9000 + y } else { y + offset };
        let row: Vec<u8> = (0..width)
            .flat_map(|x| {
                let ink = if line % 7 < 2 {
                    0
                } else {
                    (line * 31 + x / 3 * 17) % 251
                };
                let ink = if x > width - 5 {
                    (y + offset / 4) / 9 % 2 * 200
                } else {
                    ink
                };
                [byte(ink), byte(ink / 2), byte(line % 253), 0]
            })
            .collect();
        frame.put(
            Span {
                x: 0,
                y,
                width,
                height: 1,
            },
            &row,
        );
    }
    frame
}

fn expected(frame: &Frame) -> Vec<[u8; 3]> {
    (0..frame.height())
        .flat_map(|y| {
            frame
                .row(y, 0, frame.width())
                .chunks(4)
                .map(|p| [p[2], p[1], p[0]])
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Paints `frame` and checks that the terminal shows exactly it. Returns how many pixels were sent.
fn check(live: &mut Live, terminal: &mut Terminal, frame: &Frame, changed: Span) -> u64 {
    live.paint(frame, changed, AREA, CELL, Instant::now());
    if let Some(bytes) = live.take_pending_write() {
        terminal.read(&bytes);
    }
    assert!(
        terminal.screen() == expected(frame),
        "the terminal shows the browser's pixels"
    );
    live.take_sent()
}

#[test]
fn a_scroll_sends_only_what_comes_into_view() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let first = page(0, 8);
    let all = check(&mut live, &mut terminal, &first, whole(&first));
    for offset in [3, 7, 12, 13] {
        let frame = page(offset, 8);
        let sent = check(&mut live, &mut terminal, &frame, whole(&frame));
        // The screen is 12 rows high: a strip with a row to spare above and below is a good part of it.
        assert!(sent < all * 2 / 3, "{offset}: {sent} of {all}");
    }
    // Back over what was seen: nothing but the scroll bar's strip can be new.
    let frame = page(3, 8);
    check(&mut live, &mut terminal, &frame, whole(&frame));
    assert_eq!(live.take_sent(), 0);
}

#[test]
fn a_picture_smaller_than_the_tab_is_filled_until_the_browser_follows() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let mut small = Frame::new(40, 30);
    small.put(whole(&small), &[90; 40 * 30 * 4]);
    live.paint(&small, whole(&small), AREA, CELL, Instant::now());
    terminal.read(&live.take_pending_write().unwrap());
    assert!(terminal.screen().iter().all(|pixel| *pixel == [90; 3]), "no black edge");
    let frame = page(0, 0);
    check(&mut live, &mut terminal, &frame, whole(&frame));
}

#[test]
fn no_text_stays_in_the_cells_under_the_picture() {
    let mut live = Live::default();
    let frame = page(0, 0);
    live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
    let screen = Rect::new(0, 0, 40, 20);
    let mut buf = Buffer::empty(screen);
    for y in 0..screen.height {
        buf.set_string(0, y, "x".repeat(40), ratatui::style::Style::new());
    }
    live.cover(&mut buf);
    for position in screen.positions() {
        let want = if AREA.contains(position) { " " } else { "x" };
        assert_eq!(buf[position].symbol(), want, "{position}");
    }
}

#[test]
fn a_picture_that_did_not_change_sends_nothing() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let frame = page(4, 0);
    check(&mut live, &mut terminal, &frame, whole(&frame));
    live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
    assert_eq!(live.take_pending_write(), None);
}

#[test]
fn a_typed_letter_sends_its_block() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let mut frame = page(0, 0);
    let all = check(&mut live, &mut terminal, &frame, whole(&frame));
    let letter = Span {
        x: 10,
        y: 11,
        width: 3,
        height: 3,
    };
    frame.put(letter, &[200; 36]);
    let sent = check(&mut live, &mut terminal, &frame, letter);
    assert!(sent > 0 && sent < all / 5, "{sent} of {all}");
}

#[test]
fn hidden_takes_everything_off_and_a_new_frame_comes_whole() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let frame = page(0, 0);
    check(&mut live, &mut terminal, &frame, whole(&frame));
    live.hide();
    terminal.read(&live.take_pending_write().unwrap());
    assert!(terminal.images.is_empty() && terminal.placed.is_empty() && live.is_empty());
    check(&mut live, &mut terminal, &frame, whole(&frame));
}

#[cfg(target_os = "linux")]
#[test]
fn pixels_go_through_memory_and_files_too() {
    for carrier in [Carrier::Memory, Carrier::File] {
        let (mut live, mut terminal) = (Live::default(), Terminal::default());
        live.set_carrier(carrier);
        let frame = page(2, 0);
        live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
        let bytes = live.take_pending_write().unwrap();
        assert!(bytes.len() < 600, "only names go through the terminal: {}", bytes.len());
        terminal.read(&bytes);
        assert_eq!(terminal.screen(), expected(&frame));
    }
}

#[test]
fn pictures_of_a_killed_spidair_are_removed_and_no_other_file() {
    let dir = tempfile::tempdir().unwrap();
    let old = std::time::SystemTime::now() - Duration::from_mins(5);
    let file = |name: String, at: std::time::SystemTime| {
        let path = dir.path().join(name);
        fs::File::create(&path).unwrap().set_modified(at).unwrap();
        path
    };
    let dead = file(format!("{FILE_NAME}7-1"), old);
    let kept = [
        file(format!("{FILE_NAME}8-1"), old),
        file(format!("{FILE_NAME}7-2"), std::time::SystemTime::now()),
        file("tty-graphics-protocol-other-7-1".to_owned(), old),
    ];
    remove_left_behind(&[dir.path().to_owned()], |pid| pid == 8);
    assert!(!dead.exists());
    assert!(kept.iter().all(|path| path.exists()));
}

#[test]
fn the_terminal_keeps_a_bounded_number_of_sheets() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    for step in 0..400 {
        let frame = page(step * 61, 0);
        check(&mut live, &mut terminal, &frame, whole(&frame));
    }
    assert!(terminal.images.len() <= SHEETS, "{}", terminal.images.len());
}

/// A page whose lines all differ, `offset` pixels scrolled, with nothing that stays.
fn plain(offset: u32) -> Frame {
    let mut frame = Frame::new(u32::from(AREA.width * CELL.0), u32::from(AREA.height * CELL.1));
    for y in 0..frame.height() {
        let ink = byte((y + offset) % 256);
        let row = vec![ink; frame.width() as usize * 4];
        let line = Span {
            x: 0,
            y,
            width: frame.width(),
            height: 1,
        };
        frame.put(line, &row);
    }
    frame
}

/// The pixels of `rows` cell rows of the whole width.
fn rows(rows: u64) -> u64 {
    u64::from(AREA.width * CELL.0) * u64::from(CELL.1) * rows
}

#[test]
fn a_page_that_moves_by_a_row_sends_that_row_with_one_to_spare() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let mut show = |offset| {
        let frame = plain(offset);
        let sent = check(&mut live, &mut terminal, &frame, whole(&frame));
        (sent, live.pieces.len())
    };
    // The width is in two parts: the last one is where a scroll bar would be.
    assert_eq!(show(100), (rows(12), 2));
    assert_eq!(show(105), (rows(2), 4), "down");
    assert_eq!(show(100), (0, 2), "back over what the terminal has");
    assert_eq!(show(95), (rows(2), 4), "up");
}

#[test]
fn a_change_in_place_sends_no_more_than_its_row() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let mut frame = plain(0);
    check(&mut live, &mut terminal, &frame, whole(&frame));
    let letter = Span {
        x: 0,
        y: 11,
        width: 3,
        height: 3,
    };
    frame.put(letter, &[200; 36]);
    let sent = check(&mut live, &mut terminal, &frame, letter);
    assert_eq!(sent, u64::from(BLOCK * CELL.0 * CELL.1), "one block of one row");
}

#[test]
fn a_part_goes_on_downwards_through_lines_that_look_alike() {
    let (mut live, mut terminal) = (Live::default(), Terminal::default());
    let page = |line: u32| {
        let mut frame = Frame::new(u32::from(AREA.width * CELL.0), u32::from(AREA.height * CELL.1));
        let span = Span {
            x: 0,
            y: line,
            width: frame.width(),
            height: 1,
        };
        frame.put(span, &vec![99; frame.width() as usize * 4]);
        frame
    };
    let first = page(32);
    check(&mut live, &mut terminal, &first, whole(&first));
    let second = page(27);
    assert_eq!(check(&mut live, &mut terminal, &second, whole(&second)), 0);
    // The sheet ends before the last row does, which shows the row it had.
    assert_eq!(
        live.pieces.len(),
        6,
        "above the line, from it on and the last row, in both columns"
    );
}

#[test]
fn a_row_less_or_more_keeps_what_the_terminal_has() {
    let mut live = Live::default();
    let frame = plain(0);
    let mut show = |area: Rect| {
        live.paint(&frame, whole(&frame), area, CELL, Instant::now());
        live.take_pending_write();
        (live.take_sent(), live.area == area)
    };
    assert_eq!(show(AREA), (rows(12), true));
    let lower = Rect { height: 11, ..AREA };
    assert_eq!(show(lower), (0, true));
    assert_eq!(show(AREA), (0, true));
    let beside = Rect { x: 4, ..AREA };
    assert_eq!(show(beside), (rows(12), true), "another place is another picture");
}

#[test]
fn only_another_place_or_cell_needs_the_whole_picture_again() {
    let mut live = Live::default();
    assert!(live.needs_whole(AREA, CELL), "nothing was painted");
    let frame = plain(0);
    live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
    assert!(!live.needs_whole(AREA, CELL));
    assert!(live.needs_whole(Rect { x: 4, ..AREA }, CELL));
    assert!(live.needs_whole(AREA, (CELL.0 + 1, CELL.1)));
}

#[test]
fn nothing_is_painted_without_room_or_cells() {
    let mut live = Live::default();
    let frame = plain(0);
    for (area, cell) in [(Rect::ZERO, CELL), (AREA, (0, 5)), (AREA, (4, 0))] {
        live.paint(&frame, whole(&frame), area, cell, Instant::now());
        assert_eq!(live.take_pending_write(), None, "{area} {cell:?}");
        assert!(live.is_empty());
    }
}

#[test]
fn a_placements_number_starts_over_at_the_protocols_limit() {
    let mut live = Live::default();
    live.placement = 0x00ff_fffe;
    let frame = plain(0);
    live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
    let numbers: Vec<u32> = live.pieces.iter().map(|(number, _)| *number).collect();
    assert_eq!(numbers, [0x00ff_ffff, 1]);
}

/// Sources by block, one string a row: `.` has one, `#` has none.
fn gaps(rows: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let line = |row: &&str| row.chars().map(|c| (c == '.').then_some((1, 0))).collect();
    missing(&rows.iter().map(line).collect::<Vec<_>>())
}

#[test]
fn missing_blocks_are_sent_together_while_that_costs_little() {
    assert_eq!(
        gaps(&["#####"; 3]),
        [(0..3, 0..4), (0..3, 4..5)],
        "the scroll bar has its own"
    );
    assert_eq!(gaps(&["....."; 3]), []);
    assert_eq!(
        gaps(&["#....", ".....", "#...."]),
        [(0..1, 0..1), (2..3, 0..1)],
        "rows between"
    );
    // Together they may take twice what they need.
    assert_eq!(gaps(&["##...", "..#.."]), [(0..2, 0..3)]);
    assert_eq!(gaps(&["#....", "..#.."]), [(0..1, 0..1), (1..2, 2..3)]);
    assert_eq!(gaps(&["#....", "...#."]), [(0..1, 0..1), (1..2, 3..4)]);
    assert_eq!(gaps(&["##...", "##...", "...#."]), [(0..2, 0..2), (2..3, 3..4)]);
    assert_eq!(gaps(&["##...", "##...", "##...", "##...", "..#.."]), [(0..5, 0..3)]);
    assert_eq!(gaps(&[".....#.", ".###..."]), [(0..1, 5..6), (1..2, 1..4)]);
    assert_eq!(gaps(&["...#...", ".....#."]), [(0..1, 3..4), (1..2, 5..6)]);
    assert_eq!(gaps(&["..#....", "..#...."]), [(0..2, 2..3)]);
}

#[test]
fn neighbours_from_one_place_are_one_part() {
    let piece = |sheet, row, blocks: Range<usize>, top, rows| Piece {
        sheet,
        row,
        first: blocks.start,
        last: blocks.end - 1,
        top,
        rows,
    };
    let (a, b) = (|row| Some((1, row)), |row| Some((2, row)));
    let found = [
        vec![a(0), a(0), b(7), a(0), None, a(0)],
        vec![a(5), a(5), b(7), b(5), None, a(5)],
        vec![a(10), a(11), b(12), b(10), None, a(10)],
    ];
    assert_eq!(
        pieces(&found, 5),
        [
            piece(1, 0, 0..2, 0, 2),
            piece(2, 7, 2..3, 0, 1),
            piece(1, 0, 3..4, 0, 1),
            piece(1, 0, 5..6, 0, 3),
            piece(2, 7, 2..3, 1, 2),
            piece(2, 5, 3..4, 1, 2),
            piece(1, 10, 0..1, 2, 1),
            piece(1, 11, 1..2, 2, 1),
        ]
    );
}

#[test]
fn a_picture_moved_when_more_than_two_blocks_show_another_place() {
    let before = vec![Some((1, 0)); 4];
    let mut live = Live::default();
    live.shown = vec![before.clone()];
    let with = |changed: usize| {
        let mut now = before.clone();
        now.iter_mut().take(changed).for_each(|block| *block = Some((1, 3)));
        live.moved(&[now])
    };
    assert!(!with(0) && !with(2) && with(3) && with(4));
    assert!(!live.moved(&[vec![None; 4]]), "new pixels are no move");
}

#[test]
fn rows_are_told_apart_by_every_pixel_and_no_unused_byte() {
    let row = |at: usize, value: u8| {
        let mut row = [0; 24];
        row[at] = value;
        sum(&row)
    };
    let sums: std::collections::BTreeSet<u64> = (0..24)
        .filter(|at| at % 4 != 3)
        .flat_map(|at| (1..=u8::MAX).map(move |value| (at, value)))
        .map(|(at, value)| row(at, value))
        .collect();
    assert_eq!(sums.len(), 18 * 255);
    assert_eq!(row(3, 9), row(7, 200));
    assert_ne!(window(&[1, 2]), window(&[2, 1]));
    let lines: Vec<u64> = (0..9_u8).map(|at| row(usize::from(at / 4 * 4), 7 + at)).collect();
    let each: Vec<u64> = lines.windows(4).map(window).collect();
    assert_eq!(windows(&lines, 4), each);
    assert_eq!(windows(&lines, 10), Vec::<u64>::new());
}

/// A sheet that was last shown at `used`.
fn sheet(id: u32, (width, height): (u32, u32), used: u64) -> Sheet {
    Sheet {
        id,
        blocks: 0..1,
        left: 0,
        width,
        height,
        sums: Vec::new(),
        used,
    }
}

#[test]
fn the_sheet_not_shown_for_the_longest_time_is_freed_first() {
    let small = (1, 1);
    let left = |sheets: Vec<Sheet>, clock: u64| {
        let known = sheets
            .iter()
            .map(|sheet| ((0, u64::from(sheet.id)), (sheet.id, 0)))
            .collect();
        let mut live = Live::default();
        (live.sheets, live.known, live.clock) = (sheets, known, clock);
        live.evict();
        let ids: Vec<u32> = live.sheets.iter().map(|sheet| sheet.id).collect();
        assert_eq!(live.known.len(), ids.len(), "nothing points to a freed one");
        assert!(ids.iter().all(|id| live.known.contains_key(&(0, u64::from(*id)))));
        ids
    };
    let count = u32::try_from(SHEETS).unwrap();
    let many = |count: u32| {
        (0..count)
            .map(|id| sheet(id, small, 1000 - u64::from(id)))
            .collect::<Vec<_>>()
    };
    assert_eq!(left(many(count), 2000).len(), SHEETS);
    let kept = left(many(count + 2), 2000);
    assert_eq!((kept.len(), kept.last()), (SHEETS, Some(&(count - 1))));
    let shown = (0..=count).map(|id| sheet(id, small, 5)).collect();
    assert_eq!(left(shown, 5).len(), SHEETS + 1, "what is on the screen stays");

    // A third of the room each.
    let third = (4096, 2048);
    assert_eq!(left((1..=3).map(|id| sheet(id, third, 1)).collect(), 9), [1, 2, 3]);
    let five = (1..=5).map(|id| sheet(id, third, u64::from(id))).collect();
    assert_eq!(left(five, 9), [3, 4, 5]);
    assert_eq!(
        left((1..=4).map(|id| sheet(id, third, u64::from(id))).collect(), 9),
        [2, 3, 4]
    );
}

#[test]
fn a_shown_sheet_counts_as_used() {
    let mut live = Live::default();
    let (first, second) = (plain(0), plain(200));
    for frame in [&first, &second, &second] {
        live.paint(frame, whole(frame), AREA, CELL, Instant::now());
    }
    let used: Vec<u64> = live.sheets.iter().map(|sheet| sheet.used).collect();
    assert_eq!((live.clock, used), (3, vec![1, 1, 3, 3]));
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_the_terminal_did_not_read_is_removed_after_a_while_and_at_the_end() {
    let mut live = Live::default();
    live.set_carrier(Carrier::File);
    let frame = plain(0);
    live.paint(&frame, whole(&frame), AREA, CELL, Instant::now());
    let files = live.files.clone();
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|(_, path)| path.exists()));
    let (written, first) = &files[0];
    live.sweep(*written + FILE_LIFE / 2);
    assert!(first.exists());
    live.sweep(*written + FILE_LIFE);
    assert!(!first.exists() && files[1].1.exists() && live.files.len() == 1);
    drop(live);
    assert!(!files[1].1.exists());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn any_scrolling_and_drawing_shows_the_browsers_pixels(
        steps in proptest::collection::vec((0_u32..90, 0_u32..12, 0_u32..80, 0_u32..58, any::<u8>()), 1..14)
    ) {
        let (mut live, mut terminal) = (Live::default(), Terminal::default());
        for (offset, bar, x, y, ink) in steps {
            let mut frame = page(offset, bar);
            frame.put(Span { x, y, width: 3, height: 2 }, &[ink; 24]);
            check(&mut live, &mut terminal, &frame, whole(&frame));
        }
    }
}
