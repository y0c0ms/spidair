//! Image widget for panels: [`ImageView`] takes encoded JPEG or PNG bytes. A worker thread decodes them and prepares
//! what to draw (kitty escape bytes, sixel, or half-block cell colours); the UI thread only takes the finished result
//! and draws it. A new frame replaces an unstarted one (see `slot`), so a burst costs one decode, not one per frame.
//!
//! By default the picture is fitted inside the area (the box case) and never scrolls. With [`ImageView::set_scrolling`]
//! it is drawn at its natural size instead: the area's width, and the height the aspect ratio gives at that width. Then
//! it scrolls like text: [`ImageView::scroll_by`] moves a top offset in cell rows, and a render draws the window of the
//! picture from that row, clipped to the area.
//!
//! The terminal's protocol comes from [`caps::detect`] and the user's [`ImageMode`]: kitty graphics when the terminal
//! has it, else sixel, else half blocks with colour, else the text placeholder `[image]`. Half blocks are the fallback
//! for every terminal without graphics (Windows Terminal, conhost, and herdr on Windows, whose panes pass no graphics):
//! truecolor when the terminal has it, else the 256-colour palette.

#[cfg(test)]
mod tests;

mod caps;
mod external;
mod halfblock;
mod kitty;
mod sixel;
mod slot;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

pub use caps::{Caps, EnvHint, QUERY, detect, env_hint, parse_cell_size, parse_reply, probed_cell_px};
pub use external::{open_in_system_viewer, write_temp_file};

use crate::panel::cell::cell_px;
use slot::Slot;

/// Text shown instead of the image when images are off or unsupported.
const PLACEHOLDER: &str = "[image]";
/// The user's image setting (`auto`, `on`, `off`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageMode {
    /// What the terminal supports; text when it has no colour at all.
    #[default]
    Auto,
    /// Graphics when possible: kitty, else half blocks.
    On,
    /// Always text.
    Off,
}

impl ImageMode {
    /// `auto`, `on` or `off`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "on" => Some(Self::On),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The encoded format of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// JPEG (the browser view's frames).
    Jpeg,
    /// PNG.
    Png,
}

/// How an [`ImageView`] draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// The placeholder text.
    Text,
    /// Kitty graphics placement.
    Kitty,
    /// Sixel graphics at the panel's pixels.
    Sixel,
    /// Half-block cells.
    HalfBlock,
}

/// The protocol for `mode` on a terminal with `caps`: kitty, else sixel, else half blocks, else text.
pub fn plan(mode: ImageMode, caps: Caps) -> Plan {
    match mode {
        ImageMode::Off => Plan::Text,
        _ if caps.kitty => Plan::Kitty,
        _ if caps.sixel => Plan::Sixel,
        ImageMode::On => Plan::HalfBlock,
        ImageMode::Auto if caps.color => Plan::HalfBlock,
        ImageMode::Auto => Plan::Text,
    }
}

/// Cells `(cols, rows)` that an image of `w x h` pixels takes inside a `cols x rows` box, keeping its aspect ratio.
/// A cell is taken to be twice as tall as wide.
fn fit(w: u32, h: u32, cols: u16, rows: u16) -> (u16, u16) {
    if w == 0 || h == 0 || cols == 0 || rows == 0 {
        return (0, 0);
    }
    // Rounded integer quotients: full height at `cols` wide is cols*h/(2w), full width at `rows` tall is 2w*rows/h.
    let (w, h) = (u64::from(w), u64::from(h));
    let full_h = (u64::from(cols) * h + w) / (2 * w);
    if full_h <= u64::from(rows) {
        return (cols, saturate(full_h.max(1)));
    }
    let full_w = (2 * w * u64::from(rows) + h / 2) / h;
    (saturate(full_w.max(1)).min(cols), rows)
}

/// The cells an image of `w x h` pixels takes at the top-left of `area` when it is fitted inside `area` (the box case,
/// as the browser column maps a cell to a point of the page). Empty when the image or the area is.
pub fn drawn_rect(w: u32, h: u32, area: Rect) -> Rect {
    let (cols, rows) = fit(w, h, area.width, area.height);
    Rect::new(area.x, area.y, cols, rows)
}

fn saturate(n: u64) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// A frame queued for the worker.
struct Job {
    seq: u64,
    /// Which submit this is: a finished result older than the one shown is dropped.
    ticket: u64,
    bytes: Arc<[u8]>,
    format: Format,
    plan: Plan,
    /// The area's width in cells. The picture is fitted to `cols` by `rows`: `rows` is the area's height, or unbounded
    /// when the picture scrolls (then it takes its natural height at `cols`).
    cols: u16,
    rows: u16,
    /// The terminal cell in pixels: kitty draws the picture at `cols * cell.0` by `rows * cell.1` pixels, 1:1.
    cell: (u16, u16),
    id: u32,
    /// Sixel only: the window's first row and the rows asked for (the area's height).
    top: u16,
    visible: u16,
}

/// A frame the worker has prepared.
struct Ready {
    seq: u64,
    ticket: u64,
    /// The natural picture: its cells.
    cols: u16,
    rows: u16,
    cell: (u16, u16),
    body: Body,
}

enum Body {
    /// The whole picture as kitty `a=t` escapes, under image id `id`.
    Kitty {
        transmit: String,
        id: u32,
    },
    /// The window of the picture from row `top`, cut to `rows` rows (fewer than the `asked` rows when the picture ends
    /// first), as one sixel DCS string drawn at the area's top-left.
    Sixel {
        data: String,
        top: u16,
        asked: u16,
        rows: u16,
    },
    Cells(Vec<halfblock::Pixels>),
}

/// What a submitted job is for: the frame, the area's width, the height the picture may take, the cell size, and for
/// sixel the top row and the rows asked.
type Key = (u64, u16, u16, (u16, u16), u16, u16);

/// Kitty image ids: every submitted frame takes a new one, so a re-transmit never reuses the id on the terminal.
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// A panel image: set the source, render it into a rect. Decoding happens off the UI thread.
pub struct ImageView {
    plan: Plan,
    slot: Option<Arc<Slot<Job, Ready>>>,
    source: Option<(Arc<[u8]>, Format)>,
    seq: u64,
    /// The ticket of the last job submitted.
    last_ticket: u64,
    submitted: Option<Key>,
    /// Boxed: a finished frame is large, and a view sits inline in its owner's enum.
    shown: Option<Box<Ready>>,
    /// Whether the picture takes its natural height and scrolls (see [`ImageView::set_scrolling`]).
    scrolling: bool,
    /// Whether a scrolled picture may leave the area entirely (see [`ImageView::set_scroll_out`]).
    scroll_out: bool,
    /// Rows of the picture scrolled off the top.
    top: u16,
    /// Rows of the area the last render drew into.
    body_rows: u16,
    /// The kitty image id whose data is on the terminal.
    transmitted: Option<u32>,
    /// The frame, area, first row and rows a sixel picture was last drawn for: sixel has no ids, so it is re-sent only
    /// when one of them changes.
    sixel_drawn: Option<(u64, Rect, u16, u16)>,
    /// Set when a sixel picture moved, was clipped differently or was removed: its cells are blank in both frames, so
    /// only a full repaint of the screen removes the old one (see [`ImageView::take_full_repaint`]).
    full_repaint: bool,
    /// Kitty escapes drawn since the last [`ImageView::take_pending_write`], to write after the frame is flushed.
    pending: Option<Vec<u8>>,
    /// The caps the view was made with: half blocks take 24-bit colour from them (else the 256-colour palette).
    caps: Caps,
}

impl ImageView {
    /// A view for `mode` on the detected terminal.
    pub fn new(mode: ImageMode) -> Self {
        Self::with_caps(mode, detect())
    }

    /// A view for `mode` on a terminal with `caps`.
    pub fn with_caps(mode: ImageMode, caps: Caps) -> Self {
        Self {
            plan: plan(mode, caps),
            slot: None,
            source: None,
            seq: 0,
            last_ticket: 0,
            submitted: None,
            shown: None,
            scrolling: false,
            scroll_out: false,
            top: 0,
            body_rows: 0,
            transmitted: None,
            sixel_drawn: None,
            full_repaint: false,
            pending: None,
            caps,
        }
    }

    /// What this view draws.
    pub fn plan(&self) -> Plan {
        self.plan
    }

    /// Replaces the frame. Nothing is decoded until the next [`ImageView::render`]. The scroll position is kept.
    pub fn set_source(&mut self, bytes: impl Into<Arc<[u8]>>, format: Format) {
        self.seq += 1;
        self.source = Some((bytes.into(), format));
    }

    /// Switches between the two sizes. Off (the default): the picture is fitted inside the area and never scrolls. On:
    /// the picture takes its natural height at the area's width and scrolls (see [`ImageView::scroll_by`]). The top
    /// offset goes back to 0.
    pub fn set_scrolling(&mut self, on: bool) {
        self.scrolling = on;
        self.top = 0;
    }

    /// Lets a scrolling picture scroll until it has left the area entirely: the largest top offset is then the natural
    /// height, so the area can end empty (and a kitty picture is deleted, see [`ImageView::render`]). Off by default,
    /// where the last row of the picture stays visible. Only meaningful with [`ImageView::set_scrolling`] on.
    pub fn set_scroll_out(&mut self, on: bool) {
        self.scroll_out = on;
    }

    /// Moves the top offset by a page of the last render's area (its rows), down or up. A no-op before a render.
    pub fn scroll_page(&mut self, down: bool) {
        let page = i32::from(self.body_rows);
        self.scroll_by(if down { page } else { -page });
    }

    /// The picture's height in cell rows at the width it was last drawn at (the fitted height when not scrolling), `None`
    /// until a frame has finished.
    pub fn natural_rows(&self) -> Option<u16> {
        self.shown.as_ref().map(|ready| ready.rows)
    }

    /// Rows of the picture scrolled off the top. Always 0 when not scrolling.
    pub fn top(&self) -> u16 {
        self.top
    }

    /// Sets the top offset to `top` rows. The next [`ImageView::render`] clamps it to the picture and the area, as a
    /// scroll does; a document page drawn in a window that starts inside it uses this to start at its own row.
    pub fn set_top(&mut self, top: u16) {
        self.top = top;
    }

    /// Moves the top offset by `rows` (negative goes up), clamped to `0..=max_top`, where `max_top` is the natural
    /// height minus the rows of the last render's area (saturating; the natural height with
    /// [`ImageView::set_scroll_out`]). Before a frame has finished there is no natural height, so a positive delta is
    /// a no-op; a negative one still goes up to 0. Not scrolling: a no-op.
    pub fn scroll_by(&mut self, rows: i32) {
        let max = self.max_top().unwrap_or(self.top);
        let top = i32::from(self.top).saturating_add(rows).clamp(0, i32::from(max));
        self.top = u16::try_from(top).unwrap_or(0);
    }

    /// Whether a sixel picture moved, was clipped differently or was removed since the last call: its cells are blank in
    /// both frames, so ratatui writes nothing for it and the caller must repaint the whole screen to remove the old
    /// picture. True once after such a change, false otherwise. Only sixel sets it.
    pub fn take_full_repaint(&mut self) -> bool {
        std::mem::take(&mut self.full_repaint)
    }

    /// Draws the window of the newest finished picture into `area`: rows `top..top + area.height` of the picture,
    /// clipped to `area` and top-left aligned to it (when not scrolling, the whole fitted picture). Half blocks write the cells. Kitty and sixel are not in the
    /// buffer: their cells stay blank and the escapes queue for [`ImageView::take_pending_write`]. An empty `area` (or a
    /// window with no rows left in the picture) removes the drawn image (see [`ImageView::hide`]).
    ///
    /// Returns true when it queued a kitty or sixel placement or blanked its cells; false otherwise (half blocks,
    /// nothing finished yet, or a sixel picture still being encoded for this window).
    pub fn render(&mut self, area: Rect, buf: &mut Buffer) -> bool {
        if self.plan == Plan::Text {
            if !area.is_empty() {
                buf.set_stringn(area.x, area.y, PLACEHOLDER, usize::from(area.width), Style::default());
            }
            return false;
        }
        self.body_rows = area.height;
        if area.is_empty() {
            self.hide();
            return false;
        }
        let fresh = self.slot.as_ref().and_then(|slot| slot.take());
        if let Some(ready) = fresh.filter(|r| self.shown.as_ref().is_none_or(|shown| r.ticket >= shown.ticket)) {
            self.shown = Some(Box::new(ready));
        }
        self.clamp_top();
        self.submit_if_changed(area);
        self.draw(area, buf)
    }

    /// The kitty escapes to write to the terminal after the frame is flushed, or `None` when nothing is queued. A new
    /// image is transmitted once (`a=t`, the previous one deleted); every draw after that places the visible window of
    /// it (`a=p`) at the area's top-left, with the cursor saved and restored. Sixel pictures are queued here too.
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        self.pending.take()
    }

    /// Removes the drawn image from the terminal: queues the kitty delete of its id (for the next
    /// [`ImageView::take_pending_write`]) and forgets that it is on the terminal, so the next draw transmits it again.
    /// Nothing is queued when no kitty image is on the terminal, so a second call is a no-op.
    ///
    /// Sixel has no ids and no delete: when a sixel picture was drawn, this forgets it and asks for a full repaint (see
    /// [`ImageView::take_full_repaint`]).
    pub fn hide(&mut self) {
        if let Some(id) = self.transmitted.take() {
            self.pending
                .get_or_insert_with(Vec::new)
                .extend_from_slice(kitty::delete(id).as_bytes());
        }
        if self.sixel_drawn.take().is_some() {
            self.full_repaint = true;
        }
    }

    /// The largest top offset for the last render's area, `None` before a frame has finished. Always 0 when not
    /// scrolling. With [`ImageView::set_scroll_out`] it is the natural height, so the window can be empty.
    fn max_top(&self) -> Option<u16> {
        if !self.scrolling {
            return Some(0);
        }
        let rows = self.natural_rows()?;
        Some(if self.scroll_out {
            rows
        } else {
            rows.saturating_sub(self.body_rows)
        })
    }

    fn clamp_top(&mut self) {
        if let Some(max) = self.max_top() {
            self.top = self.top.min(max);
        }
    }

    fn submit_if_changed(&mut self, area: Rect) {
        let Some((bytes, format)) = self.source.clone() else {
            return;
        };
        let cell = cell_px();
        // Sixel is cut to the window before it is encoded, so its job depends on the top row and the rows asked. The
        // other plans take the whole picture, which does not change when the view scrolls.
        let (top, asked) = if self.plan == Plan::Sixel {
            (self.top, area.height)
        } else {
            (0, 0)
        };
        // The picture takes the area's height when fitted, and any height when it scrolls.
        let rows = if self.scrolling { u16::MAX } else { area.height };
        let key = (self.seq, area.width, rows, cell, top, asked);
        if self.submitted == Some(key) {
            return;
        }
        self.submitted = Some(key);
        self.last_ticket += 1;
        let slot = self.slot.get_or_insert_with(|| Slot::spawn(process));
        slot.submit(Job {
            seq: self.seq,
            ticket: self.last_ticket,
            bytes,
            format,
            plan: self.plan,
            cols: area.width,
            rows,
            cell,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            top,
            visible: asked,
        });
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) -> bool {
        let Some(ready) = self.shown.as_ref() else {
            return false;
        };
        if ready.cols > area.width || (!self.scrolling && ready.rows > area.height) {
            return false;
        }
        let top = self.top;
        let visible = ready.rows.saturating_sub(top).min(area.height);
        if visible == 0 {
            self.hide();
            return false;
        }
        let cols = ready.cols;
        match &ready.body {
            Body::Cells(cells) => {
                halfblock::draw_window(cells, cols, top, area, buf, self.caps.truecolor);
                false
            }
            Body::Sixel {
                data,
                top: shown_top,
                asked,
                rows,
            } => {
                // The picture for another window is still being encoded: nothing is drawn for this one yet.
                if *shown_top != top || *asked != area.height {
                    return false;
                }
                let key = (ready.seq, area, top, *rows);
                if self.sixel_drawn != Some(key) {
                    // A picture on the screen for another window is moved or clipped: only a repaint removes it.
                    let moved = self.sixel_drawn.replace(key).is_some();
                    self.full_repaint |= moved;
                    let picture = kitty::positioned(area.x, area.y, data);
                    self.pending
                        .get_or_insert_with(Vec::new)
                        .extend_from_slice(picture.as_bytes());
                }
                blank(buf, cells_of(area.x, area.y, cols, *rows));
                true
            }
            Body::Kitty { transmit, id } => {
                let place = kitty::place_window(*id, cols, visible, top, ready.cell, ready.rows);
                queue_kitty(&mut self.pending, &mut self.transmitted, area, (*id, transmit), &place);
                blank(buf, cells_of(area.x, area.y, cols, visible));
                true
            }
        }
    }
}

impl Drop for ImageView {
    fn drop(&mut self) {
        if let Some(slot) = &self.slot {
            slot.close();
        }
    }
}

/// The worker's job: decode, fit to the job's cells, prepare what the view's plan draws. Sixel encodes only the job's
/// window. `None` on undecodable bytes.
fn process(job: &Job) -> Option<Ready> {
    let format = match job.format {
        Format::Jpeg => ImageFormat::Jpeg,
        Format::Png => ImageFormat::Png,
    };
    let img = image::load_from_memory_with_format(&job.bytes, format).ok()?;
    let (cols, rows) = fit(img.width(), img.height(), job.cols, job.rows);
    if cols == 0 || rows == 0 {
        return None;
    }
    // The picture's pixels: the columns' and rows' real cell pixels (kitty and sixel draw 1:1 at that size).
    let (cell_w, cell_h) = (u32::from(job.cell.0), u32::from(job.cell.1));
    let (w, h) = (u32::from(cols) * cell_w, u32::from(rows) * cell_h);
    let body = match job.plan {
        Plan::Kitty => Body::Kitty {
            transmit: kitty::transmit(at_size_keep(img, w, h), job.id)?,
            id: job.id,
        },
        Plan::Sixel => {
            // Sixel cannot be cut on the terminal: the window's pixel rows are cut here, before the encode.
            let shown = job.visible.min(rows.saturating_sub(job.top));
            if shown == 0 {
                return None;
            }
            let picture = at_size(img, w, h);
            let window =
                image::imageops::crop_imm(&picture, 0, u32::from(job.top) * cell_h, w, u32::from(shown) * cell_h)
                    .to_image();
            Body::Sixel {
                data: sixel::encode(&window),
                top: job.top,
                asked: job.visible,
                rows: shown,
            }
        }
        // One pixel per column and two per row: the box filter averages each cell's pixels into its colours.
        Plan::HalfBlock => Body::Cells(halfblock::cells(&scaled(&img, u32::from(cols), u32::from(rows) * 2))),
        Plan::Text => return None,
    };
    Some(Ready {
        seq: job.seq,
        ticket: job.ticket,
        cols,
        rows,
        cell: job.cell,
        body,
    })
}

/// Queues, for `area`'s top-left, the transmit of kitty image `id` (only when the terminal does not have it yet; the
/// image it replaces is deleted first) and then `place`. Written after the frame is flushed.
fn queue_kitty(
    pending: &mut Option<Vec<u8>>,
    transmitted: &mut Option<u32>,
    area: Rect,
    (id, transmit): (u32, &str),
    place: &str,
) {
    let mut out = String::new();
    if *transmitted != Some(id) {
        if let Some(old) = transmitted.replace(id) {
            out.push_str(&kitty::delete(old));
        }
        out.push_str(transmit);
    }
    out.push_str(place);
    pending
        .get_or_insert_with(Vec::new)
        .extend_from_slice(kitty::positioned(area.x, area.y, &out).as_bytes());
}

/// The cells of a `cols x rows` block at `(x, y)`.
fn cells_of(x: u16, y: u16, cols: u16, rows: u16) -> impl Iterator<Item = (u16, u16)> {
    (y..y + rows).flat_map(move |yy| (x..x + cols).map(move |xx| (xx, yy)))
}

/// Blanks `cells`: ratatui then never writes escape bytes into them, and their diff is empty.
fn blank(buf: &mut Buffer, cells: impl IntoIterator<Item = (u16, u16)>) {
    for pos in cells {
        if let Some(cell) = buf.cell_mut(pos) {
            cell.set_symbol(" ");
        }
    }
}

/// `img` at `w x h` pixels, box-filtered (each output pixel averages the source pixels it covers; see
/// [`halfblock::cells`]). Used for the half-block grid, where a source pixel is averaged into one cell colour.
fn scaled(img: &DynamicImage, w: u32, h: u32) -> RgbImage {
    img.thumbnail_exact(w, h).to_rgb8()
}

/// `img` at exactly `w x h` pixels. A frame already that size is passed through without a resample; otherwise it is
/// resampled with Catmull-Rom (a bicubic kernel, sharper than a box filter).
fn at_size(img: DynamicImage, w: u32, h: u32) -> RgbImage {
    at_size_keep(img, w, h).into_rgb8()
}

/// `img` at exactly `w x h` pixels, alpha kept (the kitty path draws a transparent picture transparent).
fn at_size_keep(img: DynamicImage, w: u32, h: u32) -> DynamicImage {
    if img.width() == w && img.height() == h {
        return img;
    }
    img.resize_exact(w, h, FilterType::CatmullRom)
}
