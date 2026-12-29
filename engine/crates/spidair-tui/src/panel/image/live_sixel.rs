//! A live picture on a sixel terminal (the Browser tab's page in Windows Terminal), the sibling of [`Live`](super::Live).
//!
//! A sixel terminal keeps no pictures that could be placed again: what is drawn stays until something else is drawn there. So only
//! the cells whose pixels changed are drawn, each rectangle with a palette of its own: as few colours as text and bars have are
//! exact, a photo gets the 256 that fit it best.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Clear, Widget as _};
use spidair_desk::{Frame, Span};

use super::kitty;
use super::live::{blocks, missing};

/// How many colours a sixel picture can have.
const COLOURS: usize = 256;
/// The rows of pixels in a band.
const BAND: usize = 6;
/// Runs from this length on are written with their count.
const RUN: usize = 4;

/// The painter. See the [module docs](self).
#[derive(Default)]
pub struct LiveSixel {
    area: Rect,
    cell: (u16, u16),
    /// What is on the screen.
    shown: Option<Frame>,
    out: Vec<u8>,
    sent: u64,
}

impl LiveSixel {
    /// How many pixels were sent since the last call.
    pub fn take_sent(&mut self) -> u64 {
        std::mem::take(&mut self.sent)
    }

    /// Whether nothing is on the terminal, so the next frame must come whole.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shown.is_none()
    }

    /// Whether a picture over `area` with cells of `cell` pixels must come whole.
    #[must_use]
    pub fn needs_whole(&self, area: Rect, cell: (u16, u16)) -> bool {
        self.is_empty() || (self.area, self.cell) != (area, cell)
    }

    /// Paints `frame` over `area` with cells of `cell` pixels; `changed` is the part that differs from the last frame.
    /// Another area or cell size than before needs the whole frame.
    pub fn paint(&mut self, frame: &Frame, changed: Span, area: Rect, cell: (u16, u16)) {
        if area.is_empty() || cell.0 == 0 || cell.1 == 0 {
            return;
        }
        if self.needs_whole(area, cell) {
            self.shown = None;
            (self.area, self.cell) = (area, cell);
        }
        let size = (
            u32::from(area.width) * u32::from(cell.0),
            u32::from(area.height) * u32::from(cell.1),
        );
        // While the size changes the browser's picture is behind: the rest is filled until it comes.
        let padded = (frame.width() < size.0 || frame.height() < size.1).then(|| frame.padded(size.0, size.1));
        let (frame, whole) = padded.as_ref().map_or((frame, false), |padded| (padded, true));
        let changed = if whole || self.shown.is_none() {
            0..size.1
        } else {
            changed.y..changed.y + changed.height
        };
        let blocks = blocks(area.width);
        let is_same = |row: u32, block: &std::ops::Range<u16>| {
            let Some(shown) = &self.shown else { return false };
            let (left, width) = (pixels(block.start, cell.0), pixels(block.end - block.start, cell.0));
            let top = row * u32::from(cell.1);
            (top..top + u32::from(cell.1))
                .filter(|y| changed.contains(y))
                .all(|y| frame.row(y, left, width) == shown.row(y, left, width))
        };
        let same: Vec<Vec<Option<()>>> = (0..u32::from(area.height))
            .map(|row| blocks.iter().map(|block| is_same(row, block).then_some(())).collect())
            .collect();
        let edge = |block: usize| blocks.get(block).map_or(area.width, |block| block.start);
        for (rows, parts) in missing(&same) {
            let (left, right) = (edge(parts.start), edge(parts.end));
            let (top, tall) = (
                u16::try_from(rows.start).unwrap_or(0),
                u16::try_from(rows.len()).unwrap_or(0),
            );
            let part = Span {
                x: pixels(left, cell.0),
                y: pixels(top, cell.1),
                width: pixels(right - left, cell.0),
                height: pixels(tall, cell.1),
            };
            let picture = encode(frame, part);
            self.sent += u64::from(part.width) * u64::from(part.height);
            let escape = kitty::positioned(area.x + left, area.y + top, &picture);
            self.out.extend_from_slice(escape.as_bytes());
        }
        self.keep(frame, size);
    }

    /// Remembers what is on the screen now.
    fn keep(&mut self, frame: &Frame, (width, height): (u32, u32)) {
        let mut shown = Frame::new(width, height);
        for y in 0..height {
            let row = Span {
                x: 0,
                y,
                width,
                height: 1,
            };
            shown.put(row, frame.row(y, 0, width));
        }
        self.shown = Some(shown);
    }

    /// Empties the cells under the picture: text in them would take it off.
    pub fn cover(&self, buf: &mut Buffer) {
        Clear.render(self.area.intersection(buf.area), buf);
    }

    /// The picture is off the terminal, where text took its place; the next frame must come whole.
    pub fn hide(&mut self) {
        self.shown = None;
        self.out.clear();
        self.area = Rect::ZERO;
    }

    /// The escapes to write after the frame, once.
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        let out = std::mem::take(&mut self.out);
        (!out.is_empty()).then_some(out)
    }
}

fn pixels(cells: u16, cell: u16) -> u32 {
    u32::from(cells) * u32::from(cell)
}

/// A part of `frame` as a sixel picture, one pixel for one.
fn encode(frame: &Frame, part: Span) -> String {
    let (width, height) = (part.width as usize, part.height as usize);
    let mut colours = Vec::with_capacity(width * height);
    for y in part.y..part.y + part.height {
        let row = frame.row(y, part.x, part.width).as_chunks::<4>().0;
        colours.extend(row.iter().map(|[blue, green, red, _]| [*red, *green, *blue]));
    }
    let (palette, picture) = few_colours(&colours).unwrap_or_else(|| best_colours(&colours));
    let mut out = String::with_capacity(width * height / 6 + 4096);
    // The second number: a pixel that no colour sets stays as it is.
    out.push_str("\x1bP0;1;0q\"1;1;");
    number(&mut out, width);
    out.push(';');
    number(&mut out, height);
    for (index, colour) in palette.iter().enumerate() {
        out.push('#');
        number(&mut out, index);
        out.push_str(";2");
        for channel in colour {
            out.push(';');
            number(&mut out, (usize::from(*channel) * 100 + 127) / 255);
        }
    }
    let mut band = Band::new(palette.len(), width);
    for (at, rows) in picture.chunks(width * BAND).enumerate() {
        if at > 0 {
            out.push('-');
        }
        band.write(&mut out, rows);
    }
    out.push_str("\x1b\\");
    out
}

/// The palette of a picture with few colours, found again by a colour's sum.
struct Palette {
    colours: Vec<[u8; 3]>,
    /// The number of a colour, plus one; 0 is free. Four times as many as there are colours, so that few share a place.
    places: Vec<u16>,
}

impl Palette {
    const BITS: u32 = 10;

    fn new() -> Self {
        Self {
            colours: Vec::with_capacity(COLOURS),
            places: vec![0; 1 << Self::BITS],
        }
    }

    /// The number of a colour, which gets one when it is new; `None` when the palette is full.
    fn number(&mut self, colour: [u8; 3]) -> Option<u8> {
        let [red, green, blue] = colour.map(u32::from);
        let mixed = (red << 16 | green << 8 | blue).wrapping_mul(0x9e37_79b1);
        let start = (mixed >> (u32::BITS - Self::BITS)) as usize;
        let free = (start..self.places.len()).chain(0..start).find(|at| {
            let place = self.places.get(*at).copied().unwrap_or(0);
            place == 0 || self.colours.get(usize::from(place) - 1) == Some(&colour)
        })?;
        let place = self.places.get_mut(free)?;
        if *place == 0 {
            if self.colours.len() == COLOURS {
                return None;
            }
            self.colours.push(colour);
            *place = u16::try_from(self.colours.len()).ok()?;
        }
        u8::try_from(*place - 1).ok()
    }
}

/// The palette and the picture in its colours, when there are no more than a palette has.
fn few_colours(colours: &[[u8; 3]]) -> Option<(Vec<[u8; 3]>, Vec<u8>)> {
    let mut palette = Palette::new();
    let mut picture = Vec::with_capacity(colours.len());
    for same in colours.chunk_by(|one, other| one == other) {
        let number = palette.number(*same.first()?)?;
        picture.resize(picture.len() + same.len(), number);
    }
    Some((palette.colours, picture))
}

/// The bits of a channel that tell colours apart when there are too many.
const FINE: u32 = 5;

/// The number of a colour among the reduced ones.
fn reduced([red, green, blue]: [u8; 3]) -> usize {
    let part = |channel: u8| usize::from(channel >> (8 - FINE));
    part(red) << (2 * FINE) | part(green) << FINE | part(blue)
}

/// Pixels with the same reduced colour: how many, and the sum of each channel.
#[derive(Clone, Copy, Default)]
struct Heap {
    count: u32,
    sums: [u32; 3],
}

/// The palette that fits best (the largest box of colours is cut in two until there are enough), and the picture in it.
fn best_colours(colours: &[[u8; 3]]) -> (Vec<[u8; 3]>, Vec<u8>) {
    let mut heaps = vec![Heap::default(); 1 << (3 * FINE)];
    for colour in colours {
        if let Some(heap) = heaps.get_mut(reduced(*colour)) {
            heap.count += 1;
            for (sum, channel) in heap.sums.iter_mut().zip(colour) {
                *sum += u32::from(*channel);
            }
        }
    }
    let used: Vec<(usize, Heap)> = heaps
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, heap)| heap.count > 0)
        .collect();
    let boxes = cut(used);
    let mut index = vec![0_u8; heaps.len()];
    let mut palette = Vec::with_capacity(boxes.len());
    for (place, colours) in (0_u8..=u8::MAX).zip(&boxes) {
        for (number, _) in colours {
            if let Some(index) = index.get_mut(*number) {
                *index = place;
            }
        }
        palette.push(mean(colours));
    }
    let picture = colours
        .iter()
        .map(|colour| index.get(reduced(*colour)).copied().unwrap_or(0))
        .collect();
    (palette, picture)
}

/// The mean colour of some heaps.
fn mean(heaps: &[(usize, Heap)]) -> [u8; 3] {
    let count = heaps.iter().map(|(_, heap)| u64::from(heap.count)).sum::<u64>().max(1);
    std::array::from_fn(|channel| {
        let sum: u64 = heaps.iter().map(|(_, heap)| u64::from(heap.sums[channel])).sum();
        u8::try_from((sum + count / 2) / count).unwrap_or(u8::MAX)
    })
}

/// How far a box of colours is spread: its widest channel, and that width weighed by its pixels.
fn spread(heaps: &[(usize, Heap)]) -> (usize, u64) {
    let value = |heap: &Heap, channel: usize| heap.sums[channel] / heap.count.max(1);
    let width = |channel: usize| {
        let values = || heaps.iter().map(|(_, heap)| value(heap, channel));
        values().max().unwrap_or(0) - values().min().unwrap_or(0)
    };
    let widest = (0..3).max_by_key(|channel| width(*channel)).unwrap_or(0);
    let count: u64 = heaps.iter().map(|(_, heap)| u64::from(heap.count)).sum();
    // The root of the count: a few pixels of a colour of their own (a link, an icon) keep it beside a large page.
    (widest, u64::from(width(widest)).pow(2) * count.isqrt())
}

fn cut(used: Vec<(usize, Heap)>) -> Vec<Vec<(usize, Heap)>> {
    let mut boxes = vec![(spread(&used), used)];
    while boxes.len() < COLOURS {
        let widest = (0..boxes.len()).max_by_key(|at| boxes.get(*at).map(|((_, spread), _)| *spread));
        let Some(((channel, spread_of_it), mut heaps)) = widest.map(|at| boxes.swap_remove(at)) else {
            break;
        };
        if spread_of_it == 0 {
            boxes.push(((channel, 0), heaps));
            break;
        }
        heaps.sort_unstable_by_key(|(_, heap)| heap.sums[channel] / heap.count.max(1));
        let half = heaps.iter().map(|(_, heap)| u64::from(heap.count)).sum::<u64>() / 2;
        let mut before = 0;
        let middle = heaps.iter().position(|(_, heap)| {
            before += u64::from(heap.count);
            before > half
        });
        let rest = heaps.split_off(middle.unwrap_or(0).clamp(1, heaps.len() - 1));
        boxes.extend([heaps, rest].map(|part| (spread(&part), part)));
    }
    boxes.into_iter().map(|(_, heaps)| heaps).collect()
}

/// Six rows of pixels, colour by colour.
struct Band {
    width: usize,
    /// For each colour a character for every column, and the columns it is in.
    bits: Vec<u8>,
    columns: Vec<(usize, usize)>,
    used: Vec<u8>,
}

impl Band {
    fn new(colours: usize, width: usize) -> Self {
        Self {
            width,
            bits: vec![0; colours * width],
            columns: vec![(usize::MAX, 0); colours],
            used: Vec::with_capacity(colours),
        }
    }

    /// Sets a pixel of column `x`.
    fn set(&mut self, colour: u8, x: usize, bit: u8) {
        let index = usize::from(colour);
        let Some(columns) = self.columns.get_mut(index) else {
            return;
        };
        if columns.0 == usize::MAX {
            self.used.push(colour);
        }
        *columns = (columns.0.min(x), columns.1.max(x + 1));
        if let Some(bits) = self.bits.get_mut(index * self.width + x) {
            *bits |= bit;
        }
    }

    fn write(&mut self, out: &mut String, rows: &[u8]) {
        for (row, line) in rows.chunks_exact(self.width).enumerate() {
            for (x, colour) in line.iter().enumerate() {
                self.set(*colour, x, 1 << row);
            }
        }
        for (at, colour) in self.used.drain(..).enumerate() {
            let index = usize::from(colour);
            let Some(columns) = self.columns.get_mut(index) else {
                continue;
            };
            let (left, right) = std::mem::replace(columns, (usize::MAX, 0));
            let Some(bits) = self.bits.get_mut(index * self.width + left..index * self.width + right) else {
                continue;
            };
            // Back to the start of the band.
            out.push_str(if at > 0 { "$#" } else { "#" });
            number(out, index);
            run(out, 0, left);
            for same in bits.chunk_by(|one, other| one == other) {
                run(out, same[0], same.len());
            }
            bits.fill(0);
        }
    }
}

/// The same six pixels `count` times.
fn run(out: &mut String, bits: u8, count: usize) {
    let character = char::from(63 + bits);
    if count >= RUN {
        out.push('!');
        number(out, count);
        out.push(character);
    } else {
        out.extend(std::iter::repeat_n(character, count));
    }
}

/// Writes a number; `write!` takes most of the time here.
fn number(out: &mut String, value: usize) {
    if value >= 10 {
        number(out, value / 10);
    }
    out.push(char::from(b'0' + u8::try_from(value % 10).unwrap_or(0)));
}

#[cfg(test)]
#[path = "live_sixel_tests.rs"]
mod tests;
