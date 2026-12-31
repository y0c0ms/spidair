//! Image widget for panels: [`ImageView`] takes encoded JPEG or PNG bytes. A worker thread decodes them and prepares
//! what to draw (kitty escape bytes, sixel, or half-block cell colours); the UI thread only takes the finished result
//! and draws it. A new frame replaces an unstarted one (see `slot`), so a burst costs one decode, not one per frame.
//!
//! By default the picture is fitted inside the area (the box case) and never scrolls. With [`ImageView::set_scrolling`]
//! it is drawn at the area's width scaled by [`ImageView::set_zoom`] (100 % fits the body's width), and the height the
//! aspect ratio gives at that width. Then it scrolls like text: [`ImageView::scroll_by`] moves a top offset in cell rows,
//! [`ImageView::scroll_cols`] a left offset in columns when the picture is wider than the area, and a render draws the
//! window of the picture from those offsets, clipped to the area.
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
mod layer;
mod live;
mod live_sixel;
mod pending;
mod scrolled;
mod sixel;
mod slot;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbImage, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

pub use caps::{
    Caps, EnvHint, QUERY, asks_at_start, browser_tab_is_on, carrier, detect, draws_sixel, env_hint, has_browser_tab,
    parse_cell_size, parse_reply, pixel_mouse_supported, probed_cell_px,
};
pub use external::{open_in_system_browser, open_in_system_viewer, write_temp_file};
pub use layer::{Layer, Tile, TileKey};
pub use live::{Carrier, Live};
pub use live_sixel::LiveSixel;

use crate::panel::cell::cell_px;
use crate::panel::zoom;
use pending::spawn_worker;
use scrolled::scrolled_rows;
use slot::Slot;

/// The depth of a picture drawn with [`ImageView::render_part`]: under the text, and under the sheets of a [`Layer`].
const PAGE_DEPTH: i32 = -20;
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
    /// Which submit this is: a finished result older than the one shown is dropped.
    ticket: u64,
    bytes: Arc<[u8]>,
    format: Format,
    plan: Plan,
    /// The picture's scaled width in cells (the area's width at the zoom). The picture is fitted to `cols` by `rows`:
    /// `rows` is the area's height, or unbounded when the picture scrolls (then it takes its natural height at `cols`).
    cols: u16,
    rows: u16,
    /// Sixel only: the window's first column and the columns asked (the area's width).
    left: u16,
    visible_cols: u16,
    /// The terminal cell in pixels: kitty draws the picture at `cols * cell.0` by `rows * cell.1` pixels, 1:1.
    cell: (u16, u16),
    id: u32,
    /// Sixel only: the window's first row and the rows asked for (the area's height).
    top: u16,
    visible: u16,
    /// Sixel only: what is laid over the picture before it is encoded (sixel has no layers).
    overlay: Option<Arc<RgbaImage>>,
}

/// A frame the worker has prepared.
struct Ready {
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
    /// The window of the picture from `left`, `top`, cut to `cols` columns and `rows` rows (fewer than the asked window
    /// when the picture ends first), as one sixel DCS string drawn at the area's top-left.
    Sixel {
        data: String,
        top: u16,
        left: u16,
        asked_cols: u16,
        asked_rows: u16,
        cols: u16,
        rows: u16,
    },
    Cells(Vec<halfblock::Pixels>),
}

/// What a submitted job is for: the frame, the zoom, the scaled width, the height the picture may take, the cell size,
/// the left offset, and for sixel the top row, the columns asked, the rows asked and the overlay's revision.
type Key = (u64, u16, u16, u16, u16, (u16, u16), u16, u16, u16, u64);

/// What a sixel picture on the screen was drawn for: the job, the area, the window's first column and row, and the columns
/// and rows it has.
type SixelKey = (u64, Rect, u16, u16, u16, u16);

/// Whether the sixel picture drawn for `old` must be cleared for the one for `new`: it was moved, or has cells that the new
/// one does not cover. New content in the same window is drawn over the old one.
fn sticks_out(old: &SixelKey, new: &SixelKey) -> bool {
    (old.1, old.2, old.3) != (new.1, new.2, new.3) || old.4 > new.4 || old.5 > new.5
}

/// Kitty image ids: every submitted frame takes a new one, so a re-transmit never reuses the id on the terminal.
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
/// One count of jobs for all views: a sixel picture is known on screen by its job, and a view that takes over another's
/// place must not have a job of the same number.
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// A panel image: set the source, render it into a rect. Decoding happens off the UI thread.
pub struct ImageView {
    plan: Plan,
    slot: Option<Arc<Slot<Job, Ready>>>,
    source: Option<(Arc<[u8]>, Format)>,
    seq: u64,
    /// The ticket of the last job submitted.
    last_ticket: u64,
    /// The ticket of the last job the worker could make nothing of.
    failed: Arc<AtomicU64>,
    submitted: Option<Key>,
    /// Boxed: a finished frame is large, and a view sits inline in its owner's enum.
    shown: Option<Box<Ready>>,
    /// Whether the picture takes its natural height and scrolls (see [`ImageView::set_scrolling`]).
    scrolling: bool,
    /// The zoom level in percent: the picture takes this share of the body's width (see [`ImageView::set_zoom`]).
    zoom: u16,
    /// Whether a scrolled picture may leave the area entirely (see [`ImageView::set_scroll_out`]).
    scroll_out: bool,
    /// Rows and columns of the picture scrolled off the top and left.
    top: u16,
    left: u16,
    /// Rows and columns of the area the last render drew into.
    body_rows: u16,
    body_cols: u16,
    /// The kitty image id whose data is on the terminal.
    transmitted: Option<u32>,
    /// The job, area, first column, first row, columns and rows a sixel picture was last drawn for: sixel has no ids,
    /// so it is re-sent only when one of them changes.
    sixel_drawn: Option<SixelKey>,
    /// Set when a sixel picture moved, was clipped differently or was removed: its cells are blank in both frames, so
    /// only a full repaint of the screen removes the old one (see [`ImageView::take_full_repaint`]).
    full_repaint: bool,
    /// Kitty escapes drawn since the last [`ImageView::take_pending_write`], to write after the frame is flushed.
    pending: Option<Vec<u8>>,
    /// How many placements [`ImageView::render_part`] has on the terminal (holes cut the picture into pieces).
    placed: usize,
    /// Sixel only: the overlay and its revision (see [`ImageView::set_overlay`]).
    overlay: Option<(u64, Arc<RgbaImage>)>,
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
            failed: Arc::default(),
            submitted: None,
            shown: None,
            scrolling: false,
            scroll_out: false,
            zoom: 100,
            top: 0,
            left: 0,
            body_rows: 0,
            body_cols: 0,
            transmitted: None,
            sixel_drawn: None,
            full_repaint: false,
            pending: None,
            placed: 0,
            overlay: None,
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
    /// the picture takes its natural height at the scaled area width and scrolls (see [`ImageView::scroll_by`]). The
    /// offsets go back to 0.
    pub fn set_scrolling(&mut self, on: bool) {
        self.scrolling = on;
        self.top = 0;
        self.left = 0;
    }

    /// Sets the zoom level in percent (see [`crate::panel::zoom`]): the picture takes this share of the body's width.
    /// 100 fits the body's width; more is wider than the body and pans sideways. A no-op for the same level.
    pub fn set_zoom(&mut self, percent: u16) {
        self.zoom = percent.max(1);
    }

    /// The zoom level in percent.
    #[must_use]
    pub fn zoom(&self) -> u16 {
        self.zoom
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

    /// The picture's width in cell columns at the zoom it was last drawn at, `None` until a frame has finished.
    pub fn natural_cols(&self) -> Option<u16> {
        self.shown.as_ref().map(|ready| ready.cols)
    }

    /// Rows of the picture scrolled off the top. Always 0 when not scrolling.
    pub fn top(&self) -> u16 {
        self.top
    }

    /// Columns of the picture scrolled off the left. Always 0 when not scrolling or the picture fits the body.
    pub fn left(&self) -> u16 {
        self.left
    }

    /// The largest left offset for the last render's area, `None` before a frame has finished. Always 0 when not
    /// scrolling.
    pub fn max_left(&self) -> Option<u16> {
        if !self.scrolling {
            return Some(0);
        }
        let cols = self.natural_cols()?;
        Some(cols.saturating_sub(self.body_cols))
    }

    /// Which sides hide columns: `(left, right)`. Both false when the picture fits the body.
    pub fn hidden_cols(&self) -> (bool, bool) {
        let max = self.max_left().unwrap_or(0);
        (self.left > 0, self.left < max)
    }

    /// Moves the left offset by `cols` (negative goes left), clamped to `0..=max_left`. A no-op before a frame has
    /// finished or when not scrolling.
    pub fn scroll_cols(&mut self, cols: i32) {
        let max = self.max_left().unwrap_or(self.left);
        let left = i32::from(self.left).saturating_add(cols).clamp(0, i32::from(max));
        self.left = u16::try_from(left).unwrap_or(0);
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

    /// Draws the window of the newest finished picture into `area`: the rows from `top` and columns from `left`, clipped
    /// to `area` and top-left aligned to it (when not scrolling, the whole fitted picture). Half blocks write the cells.
    /// Kitty and sixel are not in the buffer: their cells stay blank and the escapes queue for
    /// [`ImageView::take_pending_write`]. An empty `area` (or a window with no cells left in the picture) removes the
    /// drawn image (see [`ImageView::hide`]).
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
        self.body_cols = area.width;
        if area.is_empty() {
            self.hide();
            return false;
        }
        let fresh = self.slot.as_ref().and_then(|slot| slot.take());
        if let Some(ready) = fresh.filter(|r| self.shown.as_ref().is_none_or(|shown| r.ticket >= shown.ticket)) {
            self.shown = Some(Box::new(ready));
        }
        self.clamp_top();
        self.clamp_left();
        self.submit_if_changed(area);
        self.draw(area, buf)
    }

    /// Asks for the picture as it is drawn in `area` and takes it when it has finished: `true` once there is one. Its owner
    /// draws it with [`ImageView::render_part`] (or [`ImageView::render`] for sixel and text), and shows the one before it until then.
    pub fn prepare(&mut self, area: Rect) -> bool {
        if self.plan == Plan::Text {
            // The placeholder needs no picture.
            return true;
        }
        let fresh = self.slot.as_ref().and_then(|slot| slot.take());
        if let Some(ready) = fresh {
            self.shown = Some(Box::new(ready));
        }
        if self.shown.is_none() {
            self.body_rows = area.height;
            self.body_cols = area.width;
            self.submit_if_changed(area);
        }
        self.shown.is_some()
    }

    /// Takes the place of `old` on a sixel terminal: the new picture is drawn over it, so the screen is not cleared.
    pub fn take_over(&mut self, old: &mut Self) {
        self.sixel_drawn = old.sixel_drawn.take();
    }

    /// Draws the pixels `src` (x, y, width, height) of the finished picture over `area`, stretched when they are not its
    /// size, and not in `holes` (where a menu is). A picture made for another zoom or width stands in this way until the
    /// new one is ready. Kitty and half blocks; nothing is drawn for the other plans.
    pub fn render_part(&mut self, area: Rect, src: [f32; 4], holes: &[Rect], buf: &mut Buffer) {
        let Some(ready) = self.shown.as_ref().filter(|_| !area.is_empty()) else {
            return;
        };
        match &ready.body {
            Body::Cells(cells) => {
                let window = halfblock::Window {
                    cells,
                    cols: ready.cols,
                    top: 0,
                    left: 0,
                };
                halfblock::draw_part(&window, ready.cell, src, area, buf, self.caps.truecolor);
            }
            Body::Kitty { transmit, id } => {
                let out = self.pending.get_or_insert_with(Vec::new);
                if self.transmitted != Some(*id) {
                    self.transmitted = Some(*id);
                    out.extend_from_slice(transmit.as_bytes());
                }
                let parts = pieces(area, holes);
                for (n, part) in (1_u32..).zip(&parts) {
                    let place =
                        kitty::place_part(*id, n, PAGE_DEPTH, (part.width, part.height), part_of(src, area, *part));
                    out.extend_from_slice(kitty::positioned(part.x, part.y, &place).as_bytes());
                }
                kitty::drop_placements(out, *id, parts.len(), self.placed);
                self.placed = parts.len();
                blank(buf, area.positions().map(|p| (p.x, p.y)));
            }
            Body::Sixel { .. } => {}
        }
    }

    /// The finished picture's size in pixels, `None` until there is one.
    pub fn natural_px(&self) -> Option<(u32, u32)> {
        let ready = self.shown.as_ref()?;
        Some((
            u32::from(ready.cols) * u32::from(ready.cell.0),
            u32::from(ready.rows) * u32::from(ready.cell.1),
        ))
    }

    /// Takes a picture drawn with [`ImageView::render_part`] off the screen and leaves its data on the terminal, so it is
    /// not sent again when it comes back.
    pub fn unplace(&mut self) {
        if let Some(id) = self.transmitted.filter(|_| self.placed > 0) {
            kitty::drop_placements(self.pending.get_or_insert_with(Vec::new), id, 0, self.placed);
        }
        self.placed = 0;
    }

    /// Sixel only: lays `overlay` (the pixels of the window the next [`ImageView::render`] shows; the number changes with it)
    /// over the picture before it is encoded. The picture on the screen stays until the new one is ready.
    pub fn set_overlay(&mut self, overlay: Option<(u64, Arc<RgbaImage>)>) {
        self.overlay = overlay;
    }

    /// The kitty escapes to write to the terminal after the frame is flushed, or `None` when nothing is queued. A new
    /// image is transmitted once (`a=t`, the previous one deleted after it is placed); every draw after that places the visible window of
    /// it (`a=p`) at the area's top-left, with the cursor saved and restored. Sixel pictures are queued here too.
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        self.pending.take()
    }

    /// Whether the terminal has this picture, on the screen or (after [`ImageView::unplace`]) ready to be placed again.
    pub fn on_terminal(&self) -> bool {
        self.transmitted.is_some() || self.sixel_drawn.is_some()
    }

    /// Removes the drawn image from the terminal: queues the kitty delete of its id (for the next
    /// [`ImageView::take_pending_write`]) and forgets that it is on the terminal, so the next draw transmits it again.
    /// Nothing is queued when no kitty image is on the terminal, so a second call is a no-op.
    ///
    /// Sixel has no ids and no delete: when a sixel picture was drawn, this forgets it and asks for a full repaint (see
    /// [`ImageView::take_full_repaint`]).
    pub fn hide(&mut self) {
        self.placed = 0;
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

    fn clamp_left(&mut self) {
        let natural = zoom::scaled_cols(self.body_cols, self.zoom);
        let target = if self.scrolling {
            natural.saturating_sub(self.body_cols)
        } else {
            0
        };
        self.left = self.left.min(target);
    }

    fn submit_if_changed(&mut self, area: Rect) {
        let Some((bytes, format)) = self.source.clone() else {
            return;
        };
        let cell = cell_px();
        let cols = zoom::scaled_cols(area.width, self.zoom);
        let max_left = if self.scrolling {
            cols.saturating_sub(area.width)
        } else {
            0
        };
        self.left = self.left.min(max_left);
        // Sixel is cut to the window before it is encoded, so its job depends on the offsets and the cells asked. The
        // other plans take the whole picture, which does not change when the view scrolls.
        let (top, left, asked, asked_cols) = if self.plan == Plan::Sixel {
            (
                self.top,
                self.left,
                area.height,
                cols.saturating_sub(self.left).min(area.width),
            )
        } else {
            (0, 0, 0, 0)
        };
        // The picture takes the area's height when fitted, and any height when it scrolls.
        let rows = if self.scrolling { u16::MAX } else { area.height };
        let overlay = self.overlay.as_ref().filter(|_| self.plan == Plan::Sixel);
        let laid = overlay.map_or(0, |(rev, _)| *rev);
        let key = (
            self.seq, self.zoom, cols, rows, left, cell, top, asked, asked_cols, laid,
        );
        if self.submitted == Some(key) {
            return;
        }
        self.submitted = Some(key);
        self.last_ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let slot = self.slot.get_or_insert_with(|| spawn_worker(&self.failed));
        slot.submit(Job {
            ticket: self.last_ticket,
            bytes,
            format,
            plan: self.plan,
            cols,
            rows,
            left,
            visible_cols: asked_cols,
            cell,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            top,
            visible: asked,
            overlay: overlay.map(|(_, img)| Arc::clone(img)),
        });
    }

    fn draw(&mut self, area: Rect, buf: &mut Buffer) -> bool {
        let Some(ready) = self.shown.as_ref() else {
            return false;
        };
        if !self.scrolling && (ready.cols > area.width || ready.rows > area.height) {
            return false;
        }
        let (top, left) = (self.top, self.left);
        let visible_rows = ready.rows.saturating_sub(top).min(area.height);
        let visible_cols = ready.cols.saturating_sub(left).min(area.width);
        if visible_rows == 0 || visible_cols == 0 {
            self.hide();
            return false;
        }
        let cols = ready.cols;
        match &ready.body {
            Body::Cells(cells) => {
                halfblock::draw_window(
                    &halfblock::Window { cells, cols, top, left },
                    area,
                    buf,
                    self.caps.truecolor,
                );
                false
            }
            Body::Sixel {
                data,
                top: shown_top,
                left: shown_left,
                asked_cols,
                asked_rows,
                cols: window_cols,
                rows: window_rows,
            } => {
                // The picture for another window is still being encoded: nothing is drawn for this one yet.
                if *shown_top != top || *shown_left != left || *asked_rows != area.height || *asked_cols != visible_cols
                {
                    return false;
                }
                let key = (ready.ticket, area, left, top, *window_cols, *window_rows);
                if self.sixel_drawn != Some(key) {
                    // A picture on the screen for another window is moved or clipped: only a repaint removes it.
                    let old = self.sixel_drawn.replace(key);
                    self.full_repaint |= old.is_some_and(|old| sticks_out(&old, &key));
                    let picture = kitty::positioned(area.x, area.y, data);
                    self.pending
                        .get_or_insert_with(Vec::new)
                        .extend_from_slice(picture.as_bytes());
                }
                blank(buf, cells_of(area.x, area.y, *window_cols, *window_rows));
                true
            }
            Body::Kitty { transmit, id } => {
                let place = kitty::place_window(
                    *id,
                    visible_cols,
                    visible_rows,
                    left,
                    top,
                    ready.cell,
                    ready.cols,
                    ready.rows,
                );
                queue_kitty(&mut self.pending, &mut self.transmitted, area, (*id, transmit), &place);
                blank(buf, cells_of(area.x, area.y, visible_cols, visible_rows));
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
    // A picture that scrolls takes the rows the real cell gives it; one fitted in a box keeps the box's 1:2 cell.
    let (cols, rows) = if job.rows == u16::MAX {
        (job.cols, scrolled_rows(img.width(), img.height(), job.cols, job.cell))
    } else {
        fit(img.width(), img.height(), job.cols, job.rows)
    };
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
            // Sixel cannot be cut on the terminal: the window's pixel rows and columns are cut here, before the encode.
            let shown_rows = job.visible.min(rows.saturating_sub(job.top));
            let shown_cols = job.visible_cols.min(cols.saturating_sub(job.left));
            if shown_rows == 0 || shown_cols == 0 {
                return None;
            }
            let picture = at_size(img, w, h);
            let mut window = image::imageops::crop_imm(
                &picture,
                u32::from(job.left) * cell_w,
                u32::from(job.top) * cell_h,
                u32::from(shown_cols) * cell_w,
                u32::from(shown_rows) * cell_h,
            )
            .to_image();
            if let Some(overlay) = &job.overlay {
                lay_over(&mut window, overlay);
            }
            Body::Sixel {
                data: sixel::encode(&window),
                top: job.top,
                left: job.left,
                asked_cols: job.visible_cols,
                asked_rows: job.visible,
                cols: shown_cols,
                rows: shown_rows,
            }
        }
        // One pixel per column and two per row: the box filter averages each cell's pixels into its colours.
        Plan::HalfBlock => Body::Cells(halfblock::cells(&scaled(&img, u32::from(cols), u32::from(rows) * 2))),
        Plan::Text => return None,
    };
    Some(Ready {
        ticket: job.ticket,
        cols,
        rows,
        cell: job.cell,
        body,
    })
}

/// Lays `overlay` over `picture`, top-left aligned.
fn lay_over(picture: &mut RgbImage, overlay: &RgbaImage) {
    for (x, y, top) in overlay.enumerate_pixels().filter(|(_, _, top)| top.0[3] > 0) {
        if let Some(pixel) = picture.get_pixel_mut_checked(x, y) {
            pixel.0 = halfblock::over(top.0, pixel.0);
        }
    }
}

/// Lays `overlay` (one pixel per column, two per row of `area`) over the half-block picture already drawn in `area`: the
/// marks on a page, for a terminal without graphics.
pub fn blend_half_blocks(overlay: &RgbaImage, area: Rect, buf: &mut Buffer, caps: Caps) {
    halfblock::blend(overlay, area, buf, caps.truecolor);
}

/// `area` without `holes`, as rectangles: a picture is drawn over the cells, so it is cut where a menu lies on it.
pub fn pieces(area: Rect, holes: &[Rect]) -> Vec<Rect> {
    let mut parts = vec![area];
    for hole in holes {
        parts = parts.into_iter().flat_map(|part| around(part, *hole)).collect();
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// The parts of `area` above, left of, right of and below `hole`; `area` itself when they do not meet.
fn around(area: Rect, hole: Rect) -> Vec<Rect> {
    let cut = area.intersection(hole);
    if cut.is_empty() {
        return vec![area];
    }
    vec![
        Rect::new(area.x, area.y, area.width, cut.y - area.y),
        Rect::new(area.x, cut.y, cut.x - area.x, cut.height),
        Rect::new(cut.right(), cut.y, area.right() - cut.right(), cut.height),
        Rect::new(area.x, cut.bottom(), area.width, area.bottom() - cut.bottom()),
    ]
}

/// Queues, for `area`'s top-left, the transmit of kitty image `id` (only when the terminal does not have it yet; the
/// image it replaces is deleted last) and `place`. Written after the frame is flushed.
fn queue_kitty(
    pending: &mut Option<Vec<u8>>,
    transmitted: &mut Option<u32>,
    area: Rect,
    (id, transmit): (u32, &str),
    place: &str,
) {
    let mut out = String::new();
    let mut old = None;
    if *transmitted != Some(id) {
        old = transmitted.replace(id);
        out.push_str(transmit);
    }
    out.push_str(place);
    // The old picture goes after the new one is up: a terminal, or a multiplexer before it, that draws between two escapes
    // shows one of them, never a blank.
    if let Some(old) = old {
        out.push_str(&kitty::delete(old));
    }
    pending
        .get_or_insert_with(Vec::new)
        .extend_from_slice(kitty::positioned(area.x, area.y, &out).as_bytes());
}

/// The pixels of `src` that `part` shows, where `src` is stretched over `area`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel positions inside a picture: rounded, and never negative"
)]
fn part_of(src: [f32; 4], area: Rect, part: Rect) -> [u32; 4] {
    let span = |start: f32, len: f32, from: u16, size: u16, whole: u16| {
        let px = len / f32::from(whole.max(1));
        let lo = (start + px * f32::from(from)).round().max(0.0);
        let hi = (start + px * f32::from(from + size)).round().max(lo + 1.0);
        (lo as u32, (hi - lo) as u32)
    };
    let (x, w) = span(src[0], src[2], part.x - area.x, part.width, area.width);
    let (y, h) = span(src[1], src[3], part.y - area.y, part.height, area.height);
    [x, y, w, h]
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
