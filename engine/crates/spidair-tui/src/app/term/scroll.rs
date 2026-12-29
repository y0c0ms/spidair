//! A backend that scrolls a band of rows with the terminal's own scroll region when the frame only moved rows up.
//!
//! ratatui diffs each frame against the last one and writes every changed cell. A transcript that grows at the bottom
//! moves all its rows up as lines are added, so the diff rewrites the whole transcript, a few kilobytes per frame. This
//! backend keeps a copy of what the screen shows. When rows moved up (the new rows are the old ones shifted), it
//! scrolls that band with DECSTBM and SU, then writes only the cells that still differ. Rows outside the band are
//! not touched.
//!
//! The scroll moves whole rows, and a terminal moves the pictures on them too: a page in the side column went up with the
//! transcript and stayed there, cut (operator, 2026-12-27). So nothing is scrolled while a picture is on the screen
//! ([`Pictures`]): the changed cells are written, and no picture is ever moved.
//!
//! The sequences are VT100 and xterm: SGR reset (the rows the terminal inserts take the default background), DECSTBM
//! to the band, SU by the shift, and DECSTBM reset (which also homes the cursor; ratatui moves before each run of cells).
//! Ghostty, `WezTerm`, xterm and tmux implement them. Terminals without them would show scrolled rows wrong; the
//! scroll is only used when at least [`MIN_BAND`] rows would otherwise be rewritten.

use std::cell::Cell as Slot;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Rect, Size};

/// The largest shift searched for; a bigger move is rewritten as usual (rare, and the search costs per frame).
const MAX_SHIFT: u16 = 8;
/// A band is scrolled only when at least this many of its rows change.
const MIN_BAND: u16 = 4;

/// Rows `top..bottom` of the next frame are rows `top+shift..bottom+shift` of the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Band {
    top: u16,
    bottom: u16,
    shift: u16,
}

fn row(buf: &Buffer, y: u16) -> &[Cell] {
    let w = usize::from(buf.area.width);
    &buf.content[usize::from(y) * w..][..w]
}

/// The longest band that moved up and would otherwise be rewritten, if any.
fn find_band(prev: &Buffer, next: &Buffer) -> Option<Band> {
    let h = next.area.height;
    // Cheap first: a band needs MIN_BAND changed rows, and most frames change fewer.
    if (0..h).filter(|&y| row(prev, y) != row(next, y)).count() < usize::from(MIN_BAND) {
        return None;
    }
    let mut best: Option<Band> = None;
    for shift in 1..=MAX_SHIFT.min(h) {
        let mut y = 0;
        while y + shift < h {
            if row(prev, y + shift) != row(next, y) {
                y += 1;
                continue;
            }
            let top = y;
            while y + shift < h && row(prev, y + shift) == row(next, y) {
                y += 1;
            }
            let len = y - top;
            let changed = (top..y).filter(|&r| row(prev, r) != row(next, r)).count();
            let longer = best.is_none_or(|b| len > b.bottom - b.top);
            if len >= MIN_BAND && changed >= usize::from(MIN_BAND) && longer {
                best = Some(Band { top, bottom: y, shift });
            }
        }
    }
    best
}

/// Moves the band's rows up in `buf` as the terminal does after the scroll; the rows it inserts are blank.
fn shift_up(buf: &mut Buffer, band: Band) {
    let w = usize::from(buf.area.width);
    let (top, bottom, k) = (usize::from(band.top), usize::from(band.bottom), usize::from(band.shift));
    buf.content[top * w..(bottom + k) * w].rotate_left(k * w);
    for cell in &mut buf.content[bottom * w..(bottom + k) * w] {
        *cell = Cell::EMPTY;
    }
}

fn write_scroll(out: &mut impl Write, band: Band) -> io::Result<()> {
    // DECSTBM takes 1-based inclusive rows: the band plus the `shift` rows that scroll in at its bottom.
    write!(
        out,
        "\x1b[0m\x1b[{};{}r\x1b[{}S\x1b[r",
        band.top + 1,
        band.bottom + band.shift,
        band.shift
    )
}

/// ratatui's crossterm backend, plus a copy of the screen that scrolls a band instead of rewriting it.
pub(super) struct ScrollBackend<W: Write> {
    inner: CrosstermBackend<W>,
    /// What the terminal shows: the last frame.
    shown: Buffer,
    /// The last size the backend reported (`size` takes `&self`, so it is a cell).
    area: Slot<Rect>,
    cursor_visible: bool,
    /// Where the cursor was last put. The screen is the alternate one and every frame places the cursor, so this is
    /// what `get_cursor_position` answers: asking the terminal (`ESC [6n`) blocked up to 2 s on each clear and ended
    /// the session with "The cursor position could not be read" on a terminal that does not answer.
    cursor: Position,
    pictures: Pictures,
}

/// Whether a picture is on the screen, told by who draws the frame while it is drawn. A clone tells the same backend.
#[derive(Debug, Clone, Default)]
pub(super) struct Pictures(Arc<Shown>);

#[derive(Debug, Default)]
struct Shown {
    now: AtomicBool,
    before: AtomicBool,
}

impl Pictures {
    /// Says whether the frame being drawn has a picture. The one before it counts too: its pictures leave the terminal only
    /// after the frame is written.
    pub(super) fn set(&self, shown: bool) {
        let before = self.0.now.swap(shown, Ordering::Relaxed);
        self.0.before.store(before, Ordering::Relaxed);
    }

    fn any(&self) -> bool {
        self.0.now.load(Ordering::Relaxed) || self.0.before.load(Ordering::Relaxed)
    }
}

impl<W: Write> ScrollBackend<W> {
    /// A backend for a screen of `area`; the screen is taken as blank, so the caller clears it first.
    pub(super) fn new(inner: CrosstermBackend<W>, area: Rect) -> Self {
        Self {
            inner,
            shown: Buffer::empty(area),
            area: Slot::new(area),
            cursor_visible: false,
            cursor: Position::ORIGIN,
            pictures: Pictures::default(),
        }
    }

    /// Where the drawer of a frame says whether it has a picture.
    pub(super) fn pictures(&self) -> Pictures {
        self.pictures.clone()
    }
}

impl<W: Write> Backend for ScrollBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        if self.shown.area != self.area.get() {
            self.shown = Buffer::empty(self.area.get());
        }
        let mut next = self.shown.clone();
        for (x, y, cell) in content {
            next[(x, y)] = cell.clone();
        }
        let mut prev = std::mem::replace(&mut self.shown, next);
        let band = if self.pictures.any() {
            None
        } else {
            find_band(&prev, &self.shown)
        };
        if let Some(band) = band {
            shift_up(&mut prev, band);
            write_scroll(&mut self.inner, band)?;
        }
        let changes = prev.diff(&self.shown);
        self.inner.draw(changes.into_iter())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        if !std::mem::replace(&mut self.cursor_visible, false) {
            return Ok(());
        }
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.cursor_visible = true;
        // A terminal that is gone is found by the flush of the same frame. Here an error would reach ratatui's `Drop`, which
        // prints it to the same dead terminal: that print panics, and the panic report ended the engine with an abort
        // before its clean-up (two core dumps, 2026-12-24).
        self.inner.show_cursor().ok();
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.cursor)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.cursor = position.into();
        self.inner.set_cursor_position(self.cursor)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    /// The whole screen is erased from its first cell on, not with `ESC [2J`: that one also frees the kitty pictures on the
    /// screen with their data (Ghostty, and herdr, which has its terminal model), and a view that then places the picture it
    /// has sent places nothing. ratatui clears at every resize, so the page of an open PDF went blank with it.
    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        if !matches!(clear_type, ClearType::All) {
            return self.inner.clear_region(clear_type);
        }
        self.shown = Buffer::empty(self.area.get());
        write!(self.inner, "\x1b[0m\x1b[H\x1b[J")
    }

    fn size(&self) -> io::Result<Size> {
        let size = self.inner.size()?;
        self.area.set(Rect::from(size));
        Ok(size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

impl<W: Write> Write for ScrollBackend<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(&mut self.inner)
    }
}
