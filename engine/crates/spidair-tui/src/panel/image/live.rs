//! A live picture on a kitty terminal (the Browser tab's page), painted with as little as possible.
//!
//! The terminal keeps every picture it was sent ([`Sheet`]). For each cell row of a new frame the painter looks for a sheet
//! that has the same pixels, at any height in it, and places that part there. So a page that scrolls by a few pixels costs a
//! few short escapes and the strip that came into view, a bar that stays on the top stays, and what was seen before is not
//! sent again. Only pixels the terminal does not have go out, in a new sheet.
//!
//! A cell always shows its pixels one to one: nothing is scaled. New parts are placed before old ones are taken off, within
//! the frame's synchronized update, so no frame lacks a part.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Clear, Widget as _};
use spidair_desk::{Frame, Span};

use super::{NEXT_ID, kitty};

/// The width of a block in cells: a frame is compared in blocks of one cell row.
const BLOCK: u16 = 8;
/// The width of the last block: a page's scroll bar is there, and it changes with every step.
const EDGE: u16 = 2;
/// The most sheets the terminal keeps for us.
const SHEETS: usize = 160;
/// The most pixel bytes the terminal keeps for us (it stores 4 a pixel): several screens to scroll back over.
const BYTES: usize = 96 << 20;
/// How long a file waits for the terminal to read it before it is removed.
const FILE_LIFE: Duration = Duration::from_secs(5);

/// How pixels reach the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Carrier {
    /// In the terminal's own stream, packed: works everywhere, also over a network.
    #[default]
    Stream,
    /// In shared memory (`/dev/shm`): the terminal runs on this computer.
    Memory,
    /// In a temporary file that the terminal removes: a multiplexer on this computer.
    File,
}

/// A picture the terminal has.
struct Sheet {
    id: u32,
    /// The blocks it covers.
    blocks: Range<usize>,
    left: u32,
    width: u32,
    height: u32,
    /// For each block the sum of the cell-high window that starts at each row.
    sums: Vec<Vec<u64>>,
    used: u64,
}

/// Where a block's pixels are: the sheet's id and the row in it.
type Source = (u32, u32);

/// A part of a sheet on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    sheet: u32,
    row: u32,
    first: usize,
    last: usize,
    top: u16,
    rows: u16,
}

/// The painter. See the [module docs](self).
#[derive(Default)]
pub struct Live {
    carrier: Carrier,
    area: Rect,
    cell: (u16, u16),
    /// The cell columns of each block.
    blocks: Vec<Range<u16>>,
    /// The sum of each pixel row of each block.
    lines: Vec<Vec<u64>>,
    sheets: Vec<Sheet>,
    /// Where a window of pixels was last sent, by its sum and block.
    known: HashMap<(usize, u64), Source>,
    /// What each block of each cell row shows.
    shown: Vec<Vec<Option<Source>>>,
    pieces: Vec<(u32, Piece)>,
    placement: u32,
    clock: u64,
    up: Vec<u8>,
    down: Vec<u8>,
    files: Vec<(Instant, PathBuf)>,
    sent: u64,
}

impl Live {
    /// Sets how pixels go to the terminal.
    pub fn set_carrier(&mut self, carrier: Carrier) {
        self.carrier = carrier;
    }

    /// How many pixels were sent since the last call.
    pub fn take_sent(&mut self) -> u64 {
        std::mem::take(&mut self.sent)
    }

    /// Whether nothing is on the terminal, so the next frame must come whole.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// Whether a picture over `area` with cells of `cell` pixels must come whole.
    #[must_use]
    pub fn needs_whole(&self, area: Rect, cell: (u16, u16)) -> bool {
        (self.area, self.cell) != (area, cell)
    }

    /// Paints `frame` over `area` with cells of `cell` pixels; `changed` is the part that differs from the last frame.
    /// Another area or cell size than before needs the whole frame.
    pub fn paint(&mut self, frame: &Frame, changed: Span, area: Rect, cell: (u16, u16), now: Instant) {
        if area.is_empty() || cell.0 == 0 || cell.1 == 0 {
            return;
        }
        self.sweep(now);
        if self.needs_whole(area, cell) {
            self.lay_out(area, cell);
        }
        self.clock += 1;
        // While the size changes the browser's picture is behind: the rest is filled until it comes.
        let size = (frame.width(), frame.height());
        let wanted = (
            size.0.max(u32::from(area.width) * u32::from(cell.0)),
            size.1.max(u32::from(area.height) * u32::from(cell.1)),
        );
        let padded = (wanted != size).then(|| frame.padded(wanted.0, wanted.1));
        let (frame, changed) = padded
            .as_ref()
            .map_or((frame, changed), |padded| (padded, whole(padded)));
        self.sum(frame, changed);
        let tall = usize::from(cell.1);
        let windows: Vec<Vec<u64>> = self
            .lines
            .iter()
            .map(|lines| lines.chunks_exact(tall).map(window).collect())
            .collect();
        let mut found = self.find(&windows);
        let moved = self.moved(&found);
        for (rows, blocks) in missing(&found) {
            self.send(frame, rows.clone(), blocks.clone(), moved);
            // The new sheet is the last one: everything it covers comes from it.
            let Some(sheet) = self.sheets.last() else { continue };
            let top = sheet_top(rows.start, cell.1, moved);
            for (row, line) in found.iter_mut().enumerate().take(rows.end).skip(rows.start) {
                let source = Some((sheet.id, to_u32(row * tall) - top));
                let part = line.get_mut(blocks.clone()).unwrap_or_default();
                part.iter_mut()
                    .filter(|block| block.is_none())
                    .for_each(|block| *block = source);
            }
        }
        self.area = area;
        self.place(&found);
        self.shown = found;
        self.evict();
    }

    /// Empties the cells under the picture. It lies below the text (see [`DEPTH`]), and a multiplexer may show text that is
    /// marked as hidden (herdr does), so there must be none.
    pub fn cover(&self, buf: &mut Buffer) {
        Clear.render(self.area.intersection(buf.area), buf);
    }

    /// Splits the width into blocks and forgets what was laid out for another size. The sheets stay when the cells do.
    fn lay_out(&mut self, area: Rect, cell: (u16, u16)) {
        let lines = usize::from(area.height) * usize::from(cell.1);
        let place = |area: Rect| (area.x, area.y, area.width);
        if (place(self.area), self.cell) == (place(area), cell) && !self.pieces.is_empty() {
            // Only its height changed (a notice took a row): what is on the terminal stays.
            for block in &mut self.lines {
                block.resize(lines, 0);
            }
            self.shown.truncate(usize::from(area.height));
            self.area = area;
            return;
        }
        self.hide();
        self.blocks = blocks(area.width);
        self.cell = cell;
        self.lines = vec![vec![0; lines]; self.blocks.len()];
        self.area = area;
    }

    /// The pixel columns of `blocks`: the first and the width.
    fn columns(&self, blocks: &Range<usize>) -> (u32, u32) {
        let edge = |cell: Option<u16>| u32::from(cell.unwrap_or(0)) * u32::from(self.cell.0);
        let left = edge(self.blocks.get(blocks.start).map(|block| block.start));
        let right = edge(
            blocks
                .end
                .checked_sub(1)
                .and_then(|last| self.blocks.get(last))
                .map(|block| block.end),
        );
        (left, right.saturating_sub(left))
    }

    /// Sums the pixel rows that changed.
    fn sum(&mut self, frame: &Frame, changed: Span) {
        for index in 0..self.blocks.len() {
            let (left, width) = self.columns(&(index..index + 1));
            let lines = self.lines.get_mut(index).into_iter().flatten();
            let rows = (0..).zip(lines).skip(changed.y as usize);
            for (y, line) in rows.take(changed.height as usize) {
                *line = sum(frame.row(y, left, width));
            }
        }
    }

    /// Where each block's pixels already are: first where the block above goes on, then where the one to the left does (so
    /// that few parts cover the screen), then where it was, then anywhere.
    fn find(&self, windows: &[Vec<u64>]) -> Vec<Vec<Option<Source>>> {
        let mut found: Vec<Vec<Option<Source>>> = Vec::with_capacity(usize::from(self.area.height));
        for row in 0..usize::from(self.area.height) {
            let above = row.checked_sub(1).and_then(|above| found.get(above));
            let mut line: Vec<Option<Source>> = Vec::with_capacity(windows.len());
            for (block, sums) in windows.iter().enumerate() {
                let above = above.and_then(|line| *line.get(block)?);
                let left = line.last().copied().flatten();
                line.push(
                    sums.get(row)
                        .and_then(|want| self.source(row, block, *want, [above, left])),
                );
            }
            found.push(line);
        }
        found
    }

    /// The place of the pixels with the sum `want`, given the places of the blocks above and to the left.
    fn source(&self, row: usize, block: usize, want: u64, [above, left]: [Option<Source>; 2]) -> Option<Source> {
        let goes_on = above.map(|(sheet, at)| (sheet, at + u32::from(self.cell.1)));
        let before = self.shown.get(row).and_then(|line| *line.get(block)?);
        [goes_on, left, before]
            .into_iter()
            .flatten()
            .find(|source| self.has(*source, block, want))
            .or_else(|| self.known.get(&(block, want)).copied())
    }

    fn has(&self, (id, row): Source, block: usize, want: u64) -> bool {
        self.sheets
            .iter()
            .rev()
            .find(|sheet| sheet.id == id)
            .is_some_and(|sheet| {
                block
                    .checked_sub(sheet.blocks.start)
                    .and_then(|column| sheet.sums.get(column)?.get(row as usize))
                    == Some(&want)
            })
    }

    /// Whether the picture moved: a block shows a part of the same sheet it showed before, at another height.
    fn moved(&self, found: &[Vec<Option<Source>>]) -> bool {
        let pairs = found.iter().flatten().zip(self.shown.iter().flatten());
        pairs
            .filter(|(now, before)| matches!((now, before), (Some(now), Some(before)) if now != before))
            .count()
            > 2
    }

    /// Sends a rectangle of blocks as a new sheet. While the picture moves the sheet takes a cell more above and below, so
    /// that the rows over its seams are whole in it at the next step.
    fn send(&mut self, frame: &Frame, rows: Range<usize>, blocks: Range<usize>, moved: bool) {
        let tall = u32::from(self.cell.1);
        let (left, width) = self.columns(&blocks);
        let top = sheet_top(rows.start, self.cell.1, moved);
        let bottom = (to_u32(rows.end) * tall + if moved { tall } else { 0 }).min(u32::from(self.area.height) * tall);
        let height = bottom - top;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
        for y in top..bottom {
            let row = frame.row(y, left, width);
            for [blue, green, red, _] in row.as_chunks::<4>().0 {
                pixels.extend_from_slice(&[*red, *green, *blue]);
            }
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let escapes = match self.in_file(&pixels, id) {
            Some((medium, name)) => kitty::transmit_named(id, (width, height), medium, &name),
            None => kitty::transmit_rgb(id, (width, height), &pixels).unwrap_or_default(),
        };
        self.sent += u64::from(width) * u64::from(height);
        self.up.extend_from_slice(escapes.as_bytes());
        let sums: Vec<Vec<u64>> = blocks
            .clone()
            .map(|block| {
                let lines = self
                    .lines
                    .get(block)
                    .and_then(|lines| lines.get(top as usize..bottom as usize));
                windows(lines.unwrap_or_default(), usize::from(self.cell.1))
            })
            .collect();
        for (block, sums) in blocks.clone().zip(&sums) {
            for (row, sum) in (0..).zip(sums) {
                self.known.insert((block, *sum), (id, row));
            }
        }
        self.sheets.push(Sheet {
            id,
            blocks,
            left,
            width,
            height,
            sums,
            used: self.clock,
        });
    }

    /// Puts the pixels where a terminal on this computer reads them: the protocol's name for the way, and the file's name.
    fn in_file(&mut self, pixels: &[u8], id: u32) -> Option<(char, String)> {
        let (medium, named, path) = write_shared(self.carrier, id, pixels)?;
        self.files.push((Instant::now(), path));
        Some((medium, named))
    }

    /// Removes the files the terminal did not take.
    fn sweep(&mut self, now: Instant) {
        self.files.retain(|(at, path)| {
            let keep = now.saturating_duration_since(*at) < FILE_LIFE;
            if !keep {
                fs::remove_file(path).ok();
            }
            keep
        });
    }

    /// Places what is new and takes off what is not shown any more.
    fn place(&mut self, found: &[Vec<Option<Source>>]) {
        let wanted = pieces(found, u32::from(self.cell.1));
        for piece in &wanted {
            if let Some(sheet) = self.sheets.iter_mut().find(|sheet| sheet.id == piece.sheet) {
                sheet.used = self.clock;
            }
        }
        let mut kept = Vec::with_capacity(wanted.len());
        for piece in wanted {
            if let Some(at) = self.pieces.iter().position(|(_, shown)| *shown == piece) {
                kept.push(self.pieces.swap_remove(at));
                continue;
            }
            self.placement = self.placement % 0x00ff_ffff + 1;
            let Some(sheet) = self.sheets.iter().find(|sheet| sheet.id == piece.sheet) else {
                continue;
            };
            let blocks = piece.first..piece.last + 1;
            let (left, width) = self.columns(&blocks);
            let (cw, ch) = (u32::from(self.cell.0), u32::from(self.cell.1));
            let source = [left - sheet.left, piece.row, width, u32::from(piece.rows) * ch];
            let cells = (u16::try_from(width / cw).unwrap_or(u16::MAX), piece.rows);
            let column = self.blocks.get(piece.first).map_or(0, |block| block.start);
            let escape = kitty::place_part(piece.sheet, self.placement, DEPTH, cells, source);
            let at = (self.area.x + column, self.area.y + piece.top);
            self.up
                .extend_from_slice(kitty::positioned(at.0, at.1, &escape).as_bytes());
            kept.push((self.placement, piece));
        }
        for (placement, piece) in std::mem::replace(&mut self.pieces, kept) {
            self.down
                .extend_from_slice(kitty::unplace(piece.sheet, placement).as_bytes());
        }
    }

    /// Frees the sheets that were not shown for the longest time when there are too many.
    fn evict(&mut self) {
        let size = |sheet: &Sheet| sheet.width as usize * sheet.height as usize * 4;
        let mut bytes: usize = self.sheets.iter().map(size).sum();
        while self.sheets.len() > SHEETS || bytes > BYTES {
            let oldest = (0..self.sheets.len()).min_by_key(|at| self.sheets.get(*at).map(|sheet| sheet.used));
            let Some(at) = oldest.filter(|at| self.sheets.get(*at).is_some_and(|sheet| sheet.used < self.clock)) else {
                return;
            };
            let sheet = self.sheets.remove(at);
            bytes -= size(&sheet);
            self.known.retain(|_, (id, _)| *id != sheet.id);
            self.down.extend_from_slice(kitty::delete(sheet.id).as_bytes());
        }
    }

    /// Takes the picture off the terminal; the next frame must come whole.
    pub fn hide(&mut self) {
        for sheet in std::mem::take(&mut self.sheets) {
            self.down.extend_from_slice(kitty::delete(sheet.id).as_bytes());
        }
        self.known.clear();
        self.shown.clear();
        self.pieces.clear();
        self.area = Rect::ZERO;
    }

    /// The escapes to write after the frame, once.
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        let mut out = std::mem::take(&mut self.up);
        out.append(&mut self.down);
        (!out.is_empty()).then_some(out)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        for (_, path) in &self.files {
            fs::remove_file(path).ok();
        }
    }
}

/// How the name of a file with pixels starts; the process id and the picture's id follow. The word is what the protocol asks of a
/// temporary file's name, so a terminal removes no other file.
const FILE_NAME: &str = "tty-graphics-protocol-spidair-";
/// How old a file must be before another spidair takes it for left behind.
#[cfg(any(unix, test))]
const LEFT: Duration = Duration::from_mins(1);

/// Removes the pictures of a spidair that was killed before its terminal read them: they hold what a page showed.
#[cfg(any(unix, test))]
pub(super) fn remove_left_behind(dirs: &[PathBuf], is_alive: impl Fn(u32) -> bool) {
    let entries = dirs.iter().filter_map(|dir| fs::read_dir(dir).ok()).flatten().flatten();
    for entry in entries {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|name| name.strip_prefix(FILE_NAME)?.split('-').next()?.parse().ok());
        let old = || {
            let written = entry.metadata().and_then(|data| data.modified());
            written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= LEFT))
        };
        if owner.is_some_and(|pid| !is_alive(pid)) && old() {
            fs::remove_file(entry.path()).ok();
        }
    }
}

/// Writes `pixels` for the terminal to read in the way of `carrier`: the protocol's letter for it, the name the terminal gets
/// and the file. Only this user can read it. `None` for the stream, or when it cannot be written.
pub(super) fn write_shared(carrier: Carrier, id: u32, pixels: &[u8]) -> Option<(char, String, PathBuf)> {
    let name = format!("{FILE_NAME}{}-{id}", std::process::id());
    let (medium, path, named) = match carrier {
        Carrier::Stream => return None,
        Carrier::Memory => ('s', PathBuf::from("/dev/shm").join(&name), name),
        Carrier::File => {
            let path = std::env::temp_dir().join(&name);
            let named = path.to_str()?.to_owned();
            ('t', path, named)
        }
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path).and_then(|mut file| file.write_all(pixels)).ok()?;
    Some((medium, named, path))
}

/// Under the text, so that what the app draws over the page (a menu, a dialog) is seen.
const DEPTH: i32 = -1;

fn whole(frame: &Frame) -> Span {
    Span {
        x: 0,
        y: 0,
        width: frame.width(),
        height: frame.height(),
    }
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// The first pixel row of a sheet for the cell rows from `row`.
fn sheet_top(row: usize, tall: u16, moved: bool) -> u32 {
    to_u32(row.saturating_sub(usize::from(moved))) * u32::from(tall)
}

/// The cell columns of each block of a picture this many cells wide.
pub(super) fn blocks(width: u16) -> Vec<Range<u16>> {
    let main = width.saturating_sub(EDGE);
    (0..main)
        .step_by(usize::from(BLOCK))
        .map(|left| left..(left + BLOCK).min(main))
        .chain(std::iter::once(main..width))
        .filter(|block| !block.is_empty())
        .collect()
}

/// The rectangles of blocks with no source. The last block (the scroll bar) has its own, and rows are put together only
/// while that sends little that the terminal has.
pub(super) fn missing<T>(found: &[Vec<Option<T>>]) -> Vec<(Range<usize>, Range<usize>)> {
    let edge = found.first().map_or(0, |line| line.len().saturating_sub(1));
    let mut out: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for part in [0..edge, edge..edge + 1] {
        let before = out.len();
        for (row, line) in found.iter().enumerate() {
            let is_gap = |block: &usize| line.get(*block).is_some_and(Option::is_none);
            let mut gaps = part.clone().filter(is_gap);
            let Some(first) = gaps.next() else { continue };
            let last = gaps.next_back().unwrap_or(first) + 1;
            let above = out
                .get_mut(before..)
                .and_then(<[_]>::last_mut)
                .filter(|(rows, blocks)| {
                    let both = blocks.end.max(last) - blocks.start.min(first);
                    let apart = rows.len() * blocks.len() + (last - first);
                    rows.end == row && (rows.len() + 1) * both <= apart * 2
                });
            if let Some((rows, blocks)) = above {
                rows.end = row + 1;
                *blocks = blocks.start.min(first)..blocks.end.max(last);
                continue;
            }
            out.push((row..row + 1, first..last));
        }
    }
    out
}

/// The parts that cover the screen: neighbours from the same place of the same sheet are one.
fn pieces(found: &[Vec<Option<Source>>], tall: u32) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    // The parts of the row above, which the next row may go on.
    let mut open: Vec<usize> = Vec::new();
    for (top, line) in (0_u16..).zip(found) {
        let mut runs: Vec<Piece> = Vec::new();
        for (block, source) in line.iter().enumerate() {
            let Some((sheet, row)) = *source else { continue };
            match runs.last_mut() {
                Some(run) if run.last + 1 == block && (run.sheet, run.row) == (sheet, row) => run.last = block,
                _ => runs.push(Piece {
                    sheet,
                    row,
                    first: block,
                    last: block,
                    top,
                    rows: 1,
                }),
            }
        }
        let mut next = Vec::with_capacity(runs.len());
        for run in runs {
            let goes_on = |piece: &Piece| {
                (piece.sheet, piece.first, piece.last) == (run.sheet, run.first, run.last)
                    && piece.row + u32::from(piece.rows) * tall == run.row
            };
            let above = open.iter().copied().find(|at| out.get(*at).is_some_and(goes_on));
            if let Some(piece) = above.and_then(|at| out.get_mut(at)) {
                piece.rows += 1;
                next.extend(above);
            } else {
                next.push(out.len());
                out.push(run);
            }
        }
        open = next;
    }
    out
}

/// The odd number the sums are built with.
const BASE: u64 = 0x9e37_79b9_7f4a_7c15;

/// A sum of a pixel row.
fn sum(row: &[u8]) -> u64 {
    let mut sum = 0xcbf2_9ce4_8422_2325_u64;
    for pair in row.chunks(8) {
        let mut word = [0; 8];
        if let Some(word) = word.get_mut(..pair.len()) {
            word.copy_from_slice(pair);
        }
        // The fourth byte of a pixel says nothing.
        sum = (sum ^ (u64::from_le_bytes(word) & 0x00ff_ffff_00ff_ffff))
            .wrapping_mul(BASE)
            .rotate_left(29);
    }
    sum
}

/// The sum of a cell-high window from the sums of its rows.
fn window(rows: &[u64]) -> u64 {
    rows.iter()
        .fold(0, |sum, row| sum.wrapping_mul(BASE).wrapping_add(*row))
}

/// The sums of the windows of `tall` rows from each row on, each made from the one before.
fn windows(rows: &[u64], tall: usize) -> Vec<u64> {
    let Some(first) = rows.get(..tall) else {
        return Vec::new();
    };
    let top = (1..tall).fold(1_u64, |power, _| power.wrapping_mul(BASE));
    let mut sum = window(first);
    let mut out = Vec::with_capacity(rows.len() - tall + 1);
    out.push(sum);
    for (gone, new) in rows.iter().zip(rows.iter().skip(tall)) {
        sum = sum
            .wrapping_sub(gone.wrapping_mul(top))
            .wrapping_mul(BASE)
            .wrapping_add(*new);
        out.push(sum);
    }
    out
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
