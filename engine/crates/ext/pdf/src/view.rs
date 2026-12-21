//! The PDF tab: a PDF's pages in one continuous column, drawn by the `spidair-pdf` helper and the image widget.
//!
//! The body is the mode toolbar (row 0), the pages (the rows between), and the key hints (the last row). A page is fitted
//! to the column at 100 %; `+`/`-` and Ctrl+wheel zoom it through the side panel's shared level table, and at more than
//! 100 % a horizontal pan shows its visible columns. Each visible page is one [`ImageView`] that is cut to its window
//! by its own top row, so scrolling moves the
//! picture without rendering it again. A page is rendered by the helper in the background for its (file, page, zoom,
//! pan, width) key; a result for a key that is no longer current is dropped.
//!
//! Send page attaches the page to the prompt as a PNG; Page text puts the page's text in the prompt; Open hands the file
//! to the system viewer. Highlight, Pen and Erase are selectable here and gain their behaviour in later phases.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use spidair_pdf::wire::{AnnotNote, InkStroke, PageSize, Reply, Request};
use spidair_tui::panel::cell::cell_px;
use spidair_tui::panel::image::{Caps, Format, ImageMode, ImageView, open_in_system_viewer};
use spidair_tui::panel::side::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::panel::zoom::{self, ZoomChange};
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use crate::highlight::{self, Highlight};
use crate::ink::{self, Colour, Pen};
use crate::layout::{self, Layout};
use crate::synctex;
use crate::toolbar::{self, Hit, Mode};
use crate::worker::{Done, Worker, helper_path};

/// The width of a sent page, in pixels: enough to read it, small enough for a prompt.
const SEND_WIDTH_PX: u16 = 1000;
/// Columns one horizontal key press or wheel step pans by (in cells, multiplied by the cell width).
const PAN_CELLS: u32 = 4;
/// The tallest sent page, in pixels.
const MAX_SEND_HEIGHT_PX: u32 = 8000;
/// The longest count typed before `g`.
const MAX_COUNT_DIGITS: usize = 5;
/// How long a page that is still being drawn waits before the screen is drawn again.
const REDRAW: Duration = Duration::from_millis(16);
/// How long the tab may stay hidden before its page images are freed. The pages render again when it is shown; the
/// document stays open (see [`PdfView::tick_shown`]).
const FREE_HIDDEN_AFTER: Duration = Duration::from_mins(10);
/// How often the open file is checked for a change (live reload).
const CHECK_EVERY: Duration = Duration::from_millis(1000);
/// The key line in highlight mode with nothing selected.
const HINT_HIGHLIGHT: &str = "drag over lines · j/k line · V select · a ask · n note · y copy · s scroll";
/// The key line at the foot of the body.
const HINT: &str = "j/k scroll · g page · +/- zoom · s/h/p/e mode · t text · o open · enter send page";
/// The keys the `?` overlay lists.
const KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "j k",
        action: "scroll",
    },
    KeyHelp {
        key: "g",
        action: "go to page (type its number first)",
    },
    KeyHelp {
        key: "+ -",
        action: "zoom",
    },
    KeyHelp {
        key: "shift+← →",
        action: "pan when zoomed",
    },
    KeyHelp {
        key: "s h p e",
        action: "mode",
    },
    KeyHelp {
        key: "t",
        action: "page text to the prompt",
    },
    KeyHelp {
        key: "o",
        action: "open in the system viewer",
    },
    KeyHelp {
        key: "enter",
        action: "send the page to the prompt",
    },
];

/// What a finished helper job was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// The document's page sizes.
    Info(u64),
    /// One page's window, for the key it was asked for.
    Page(PageKey),
    /// The page sent to the prompt as an image.
    Send(u64),
    /// The page's text, for the prompt.
    Text(u64),
    /// The text lines of a page, for the highlights.
    Lines(u64, usize),
    /// The export of the annotated copy.
    Export(u64),
}

/// The inputs of one page render. A page is drawn again only when one of them changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageKey {
    /// The file's generation: a file opened after this one has a new one.
    generation: u64,
    /// The page, from 0.
    page: usize,
    /// The zoom in percent.
    zoom: u16,
    /// The horizontal pan of this page, in pixels.
    pan: u32,
    /// The column width in cells.
    cols: u16,
    /// The page's ink revision: a change of its strokes draws the page again.
    ink: u64,
    /// The highlighted lines on the page: a change of them draws the page again.
    marks: u64,
}

/// The rows the pen picker takes at the top of the page area: the colours, the hex line and the width.
const PICKER_ROWS: u16 = 3;

/// The state of the PDF tab. See the [module docs](self).
pub struct PdfView {
    title: String,
    path: Option<PathBuf>,
    generation: u64,
    pages: Vec<PageSize>,
    worker: Option<Worker<Tag>>,
    error: Option<String>,
    mode: Mode,
    zoom: u16,
    /// The first document row the page area shows.
    top: u32,
    /// The horizontal offset in pixels, clamped per page.
    pan: u32,
    /// The layout of the last render (its zoom and width decide the rows).
    layout: Option<Layout>,
    /// The page the viewport's first row is on, for the header.
    current_page: usize,
    /// A page to go to at the next render (`g`).
    goto: Option<usize>,
    /// The digits typed for `g`.
    count: String,
    /// The images of the visible pages, by page, with the key they were drawn for.
    images: BTreeMap<usize, (PageKey, ImageView)>,
    /// The keys of the renders asked for and not yet back, by page.
    asked: BTreeMap<usize, PageKey>,
    /// When the tab was last seen hidden, while it is hidden (see [`FREE_HIDDEN_AFTER`]).
    hidden_since: Option<Instant>,
    /// Kitty escapes for images that left the screen, to write with the next frame.
    kitty_out: Vec<u8>,
    images_mode: ImageMode,
    caps: Caps,
    /// The toolbar's segments on the last render, for clicks.
    hits: Vec<Hit>,
    /// The body on the last render.
    body: Rect,
    request: Option<ViewRequest>,
    meta: String,
    /// The text lines of each page, by page, as the helper extracted them (the references count them).
    lines: BTreeMap<usize, Vec<String>>,
    /// The box of each line of a page, by page, in the order of `lines` (empty when the helper sent no boxes).
    boxes: BTreeMap<usize, Vec<[f32; 4]>>,
    /// The lines a mouse selection picked, on their page: they are the selection while they are there.
    picked: Option<(usize, Vec<usize>)>,
    /// The page and point where a press starts a mouse selection (until its release).
    pick_drag: Option<(usize, [f32; 2])>,
    /// The pages whose lines were asked for and are not back yet.
    asked_lines: BTreeSet<usize>,
    /// The highlights of the open file, also kept in its sidecar.
    highlights: Vec<Highlight>,
    /// The line the highlight cursor is on, on `cursor_page`.
    cursor: usize,
    cursor_page: usize,
    /// The line a selection started on (`V`), on `cursor_page`.
    anchor: Option<usize>,
    /// The open file's length and modified time when it was last read: a change reloads it.
    stamp: Option<(u64, Option<SystemTime>)>,
    /// When the open file is next checked for a change.
    next_check: Option<Instant>,
    /// The pen strokes of the open file, saved in its sidecar.
    ink: Vec<InkStroke>,
    /// The stroke being drawn (between the press and the release).
    stroke: Option<InkStroke>,
    /// Whether an erase or a stroke is in progress (its release saves the notes).
    drawing: bool,
    /// The pen: the colour and width the next stroke gets.
    pen: Pen,
    /// Whether the pen picker is open (the colours and the width, in pen mode).
    picker_open: bool,
    /// The hex digits typed for a custom colour, while one is being typed.
    hex_entry: Option<String>,
    /// A line for the hint row that is not an error (the export's result).
    notice: Option<String>,
    /// Where the pen mark of the toolbar was drawn on the last draw (a click there opens the picker).
    pen_mark: Option<Rect>,
    /// The PNG every page draws in the app-level tests, which run no helper (see [`PdfView::open_test_document`]).
    #[cfg(test)]
    test_picture: Option<Vec<u8>>,
}

impl Default for PdfView {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfView {
    /// A tab with no document open.
    #[must_use]
    pub fn new() -> Self {
        Self {
            title: "PDF".into(),
            path: None,
            generation: 0,
            pages: Vec::new(),
            worker: None,
            error: None,
            mode: Mode::Scroll,
            zoom: 100,
            top: 0,
            pan: 0,
            layout: None,
            current_page: 0,
            goto: None,
            count: String::new(),
            images: BTreeMap::new(),
            asked: BTreeMap::new(),
            hidden_since: None,
            kitty_out: Vec::new(),
            images_mode: ImageMode::Auto,
            caps: Caps::default(),
            hits: Vec::new(),
            body: Rect::default(),
            request: None,
            meta: String::new(),
            lines: BTreeMap::new(),
            boxes: BTreeMap::new(),
            picked: None,
            pick_drag: None,
            asked_lines: BTreeSet::new(),
            highlights: Vec::new(),
            cursor: 0,
            cursor_page: 0,
            anchor: None,
            stamp: None,
            next_check: None,
            ink: Vec::new(),
            stroke: None,
            drawing: false,
            pen: Pen::default(),
            picker_open: false,
            hex_entry: None,
            notice: None,
            pen_mark: None,
            #[cfg(test)]
            test_picture: None,
        }
    }

    /// The mode the toolbar shows.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The zoom in percent.
    #[must_use]
    pub fn zoom(&self) -> u16 {
        self.zoom
    }

    /// The index of the zoom in the shared level table (an unknown percent starts from 100 %).
    fn zoom_step(&self) -> usize {
        zoom::STEPS
            .iter()
            .position(|&p| p == self.zoom)
            .unwrap_or(zoom::DEFAULT_STEP)
    }

    /// The page the viewport starts on (0-based), as of the last render.
    #[must_use]
    pub fn current_page(&self) -> usize {
        self.current_page
    }

    /// The error the tab shows, if any.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Makes the document `path` the open one: the helper reads its page sizes, and the view starts at its first page.
    pub fn open_path(&mut self, path: &Path) {
        self.generation += 1;
        self.path = Some(path.to_path_buf());
        self.title = path
            .file_name()
            .map_or_else(|| "PDF".into(), |n| n.to_string_lossy().into_owned());
        self.pages.clear();
        self.layout = None;
        self.top = 0;
        self.pan = 0;
        self.goto = None;
        self.error = None;
        self.retire_all();
        self.asked.clear();
        self.asked_lines.clear();
        self.lines.clear();
        self.boxes.clear();
        self.picked = None;
        self.pick_drag = None;
        self.cursor = 0;
        self.cursor_page = 0;
        self.anchor = None;
        self.stamp = fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
        let notes = highlight::load(path).unwrap_or_else(|e| {
            self.error = Some(e);
            highlight::Notes::default()
        });
        self.highlights = notes.highlights;
        self.ink = notes.ink;
        self.stroke = None;
        self.drawing = false;
        let Some(helper) = helper_path() else {
            self.error =
                Some("the PDF helper (spidair-pdf) is not installed next to spidair; set SPIDAIR_PDF_HELPER".into());
            return;
        };
        let worker = self.worker.get_or_insert_with(|| Worker::spawn(helper));
        worker.submit(
            Tag::Info(self.generation),
            Request::Info {
                path: path.to_path_buf(),
            },
        );
    }

    /// Sends the request of a finished job to the app's queue or the view's state.
    fn finish(&mut self, done: Done<Tag>) {
        match done.tag {
            Tag::Info(generation) if generation == self.generation => match done.reply {
                Ok(Reply {
                    ok: true,
                    pages: Some(pages),
                    ..
                }) => self.pages = pages,
                Ok(reply) => self.error = Some(reply.error.unwrap_or_else(|| "the PDF has no pages".into())),
                Err(e) => self.error = Some(e),
            },
            Tag::Page(key) if key.generation == self.generation => self.page_done(key, done.reply),
            Tag::Send(generation) if generation == self.generation => {
                match done.reply.map(|r| (r.ok, r.png, r.error)) {
                    Ok((true, Some(png), _)) => match STANDARD.decode(png) {
                        Ok(bytes) => {
                            self.request = Some(ViewRequest::AttachImage {
                                bytes,
                                mime: "image/png".into(),
                            });
                        }
                        Err(e) => self.error = Some(format!("the page did not decode: {e}")),
                    },
                    Ok((_, _, error)) => self.error = Some(error.unwrap_or_else(|| "the page did not render".into())),
                    Err(e) => self.error = Some(e),
                }
            }
            Tag::Text(generation) if generation == self.generation => match done.reply {
                Ok(Reply {
                    ok: true,
                    text: Some(text),
                    ..
                }) if !text.trim().is_empty() => self.request = Some(ViewRequest::InsertPrompt(text)),
                Ok(Reply { ok: true, .. }) => self.error = Some("the page has no text".into()),
                Ok(reply) => self.error = Some(reply.error.unwrap_or_else(|| "the page has no text".into())),
                Err(e) => self.error = Some(e),
            },
            Tag::Lines(generation, page) if generation == self.generation => self.lines_done(page, done.reply),
            Tag::Export(generation) if generation == self.generation => self.export_done(done.reply),
            // A result for a file that is no longer open.
            _ => {}
        }
    }

    /// A render of the page came back. Only the render asked for last is kept: one for a key that is no longer asked
    /// (the page was drawn at another zoom, width or ink since) is stale, and is dropped, not drawn.
    fn page_done(&mut self, key: PageKey, reply: Result<Reply, String>) {
        if self.asked.get(&key.page) != Some(&key) {
            return;
        }
        self.asked.remove(&key.page);
        match reply.map(|r| (r.ok, r.png, r.error)) {
            Ok((true, Some(png), _)) => match STANDARD.decode(png) {
                Ok(bytes) => self.install(key, bytes),
                Err(e) => self.error = Some(format!("the page did not decode: {e}")),
            },
            Ok((_, _, error)) => self.error = Some(error.unwrap_or_else(|| "the page did not render".into())),
            Err(e) => self.error = Some(e),
        }
    }

    /// The text lines of `page` arrived: they are kept, and the page's highlights are found again in them.
    fn lines_done(&mut self, page: usize, reply: Result<Reply, String>) {
        self.asked_lines.remove(&page);
        match reply {
            Ok(Reply {
                ok: true,
                text: Some(text),
                lines: geometry,
                ..
            }) => {
                // The helper's lines with their boxes are the page's lines; an older helper's text is split by its rows.
                let (lines, boxes): (Vec<String>, Vec<[f32; 4]>) = match geometry {
                    Some(geometry) if !geometry.is_empty() => geometry.into_iter().map(|l| (l.text, l.bbox)).unzip(),
                    _ => (
                        text.lines()
                            .map(str::trim)
                            .filter(|line| !line.is_empty())
                            .map(str::to_owned)
                            .collect(),
                        Vec::new(),
                    ),
                };
                self.reanchor_page(page, &lines);
                self.lines.insert(page, lines);
                self.boxes.insert(page, boxes);
            }
            Ok(reply) => self.error = Some(reply.error.unwrap_or_else(|| "the page has no text".into())),
            Err(e) => self.error = Some(e),
        }
    }

    /// The export's reply: its count is the notice, a failure is the error.
    fn export_done(&mut self, reply: Result<Reply, String>) {
        match reply {
            Ok(Reply {
                ok: true,
                text: Some(count),
                ..
            }) => self.notice = Some(format!("exported {count} annotations to the copy next to the PDF")),
            Ok(reply) => self.error = Some(reply.error.unwrap_or_else(|| "the export failed".into())),
            Err(e) => self.error = Some(e),
        }
    }

    /// Puts a rendered page in its view, replacing the one it was drawn over (which leaves the terminal first).
    fn install(&mut self, key: PageKey, bytes: Vec<u8>) {
        if let Some((_, old)) = self.images.remove(&key.page) {
            self.retire(old);
        }
        let mut view = self.new_view();
        view.set_source(bytes, Format::Png);
        self.images.insert(key.page, (key, view));
    }

    /// A new image view for the page images, with the mode and capabilities the app gave the tab.
    fn new_view(&self) -> ImageView {
        let mut view = ImageView::with_caps(self.images_mode, self.caps);
        view.set_scrolling(true);
        view
    }

    /// Takes an image off the terminal and keeps its kitty delete for the next frame.
    fn retire(&mut self, mut view: ImageView) {
        view.hide();
        if let Some(bytes) = view.take_pending_write() {
            self.kitty_out.extend_from_slice(&bytes);
        }
    }

    /// Frees the page images once the tab has been hidden for [`FREE_HIDDEN_AFTER`]: the terminal's copies go and the
    /// renders asked for are forgotten, so the visible pages render again when the tab is shown. The document and its
    /// page sizes stay. A shown tab forgets the time it was hidden at.
    fn free_when_hidden(&mut self, now: Instant, shown: bool) {
        if shown {
            self.hidden_since = None;
            return;
        }
        let since = *self.hidden_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= FREE_HIDDEN_AFTER && !self.images.is_empty() {
            self.retire_all();
            self.asked.clear();
        }
    }

    /// Takes every page image off the terminal.
    fn retire_all(&mut self) {
        let images = std::mem::take(&mut self.images);
        for (_, (_, view)) in images {
            self.retire(view);
        }
    }

    /// Scrolls the page area by `rows` (negative goes up); the render keeps the top inside the document.
    fn scroll_rows(&mut self, rows: i64) {
        let next = i64::from(self.top).saturating_add(rows).max(0);
        self.top = u32::try_from(next).unwrap_or(u32::MAX);
    }

    /// Moves the zoom by `change` in the shared level table; a level change resets the horizontal pan.
    fn change_zoom(&mut self, change: ZoomChange) {
        let next = zoom::percent(zoom::next(self.zoom_step(), change));
        if next != self.zoom {
            self.zoom = next;
            self.pan = 0;
        }
    }

    /// Pans the page horizontally by one step (negative goes left), only when the page is wider than the column.
    fn pan_step(&mut self, left: bool) {
        let step = PAN_CELLS.saturating_mul(u32::from(cell_px().0));
        self.pan = if left {
            self.pan.saturating_sub(step)
        } else {
            self.pan.saturating_add(step)
        };
    }

    /// The page the count typed before `g` names (1-based), or page 1 when none is typed.
    fn take_goto(&mut self) {
        let page = self.count.parse::<usize>().ok().filter(|p| *p >= 1).unwrap_or(1);
        self.count.clear();
        self.goto = Some(page.saturating_sub(1).min(self.pages.len().saturating_sub(1)));
    }

    /// Asks the helper for `tag` and `request`. With no document open or no helper, the tab says why instead.
    fn ask(&mut self, tag: Tag, request: Request) {
        match self.worker.as_ref() {
            Some(worker) => worker.submit(tag, request),
            None => self.error = Some("no PDF is open".into()),
        }
    }

    /// Sends the current page to the prompt as a PNG `SEND_WIDTH_PX` wide.
    fn send_page(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let page = self.current_page;
        let Some(size) = self.pages.get(page).copied() else {
            return;
        };
        let scale = f32::from(SEND_WIDTH_PX) / size.w.max(1.0);
        let h = layout::rows_for_pixels(size.h * scale, 1).min(MAX_SEND_HEIGHT_PX);
        self.ask(
            Tag::Send(self.generation),
            Request::Render {
                path,
                page: u32::try_from(page).unwrap_or(0),
                scale,
                x: 0,
                y: 0,
                w: u32::from(SEND_WIDTH_PX),
                h,
                ink: self.page_ink(page),
                marks: Vec::new(),
            },
        );
    }

    /// The text of the current page, for the prompt.
    fn page_text(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let page = u32::try_from(self.current_page).unwrap_or(0);
        self.ask(Tag::Text(self.generation), Request::Text { path, page });
    }

    /// Hands the file to the system viewer.
    fn open_system(&mut self) {
        if let Some(path) = self.path.clone()
            && let Err(e) = open_in_system_viewer(&path)
        {
            self.error = Some(format!("cannot open the viewer: {e}"));
        }
    }

    /// The page area of the body: the rows between the toolbar and the hint row, one column in on each side.
    fn page_area(body: Rect) -> Rect {
        if body.height < 3 || body.width < 3 {
            return Rect::new(body.x, body.y, body.width, 0);
        }
        Rect::new(body.x + 1, body.y + 1, body.width - 2, body.height - 2)
    }

    /// Lays the pages out for this body and keeps the top row in the document.
    fn lay_out(&mut self, area: Rect) -> Layout {
        let cols = area.width.saturating_sub(2).max(1);
        let cell = cell_px();
        let fresh = Layout::new(&self.pages, cols, cell, self.zoom);
        let mut top = match self.layout.as_ref() {
            Some(old) if old.zoom != self.zoom || old.cols != cols || old.cell != cell => {
                fresh.rescale_top(old, self.top)
            }
            _ => self.top,
        };
        if let Some(page) = self.goto.take()
            && let Some(slot) = fresh.slots.get(page)
        {
            top = slot.top;
        }
        let height = u32::from(Self::page_area(area).height);
        self.top = fresh.clamp_top(top, height);
        self.current_page = fresh.page_at(self.top).unwrap_or(0);
        self.sync_cursor();
        self.meta = match self.pages.len() {
            0 => String::new(),
            n => format!(
                "{}/{} · {}{}",
                self.current_page + 1,
                n,
                zoom::label(self.zoom_step()),
                match self.highlights.len() {
                    0 => String::new(),
                    k => format!(" · {k} notes"),
                }
            ),
        };
        self.layout = Some(fresh.clone());
        fresh
    }

    /// Asks for the renders the visible pages need and drops the images that left the page area.
    fn request_pages(&mut self, layout: &Layout, shown: &[layout::Shown], cols: u16, cell: (u16, u16)) {
        let (Some(path), Some(_)) = (self.path.clone(), self.worker.as_ref()) else {
            return;
        };
        let visible: Vec<usize> = shown.iter().map(|s| s.page).collect();
        let stale: Vec<usize> = self.images.keys().copied().filter(|p| !visible.contains(p)).collect();
        for page in stale {
            if let Some((_, view)) = self.images.remove(&page) {
                self.retire(view);
            }
        }
        for s in shown {
            let page_size = self.pages[s.page];
            let key = self.key_for(s.page, cols, cell);
            let ready = self.images.get(&s.page).is_some_and(|(k, _)| *k == key);
            if ready || self.asked.get(&s.page) == Some(&key) {
                continue;
            }
            self.asked.insert(s.page, key);
            let pixels_per_point = layout::scale(page_size.w, cols, cell.0, self.zoom);
            let w = u32::from(cols) * u32::from(cell.0);
            let h = layout.slots[s.page].rows * u32::from(cell.1);
            let request = Request::Render {
                path: path.clone(),
                page: u32::try_from(s.page).unwrap_or(0),
                scale: pixels_per_point,
                x: key.pan,
                y: 0,
                w,
                h,
                ink: self.page_ink(s.page),
                marks: self.page_marks(s.page),
            };
            self.ask(Tag::Page(key), request);
        }
    }

    /// The key a page is drawn for now: the file, the page, the zoom and the width, and the pan clamped to the page.
    fn key_for(&self, page: usize, cols: u16, cell: (u16, u16)) -> PageKey {
        let width = self.pages.get(page).map_or(0.0, |p| p.w);
        PageKey {
            generation: self.generation,
            page,
            zoom: self.zoom,
            pan: self.pan.min(layout::max_pan(width, cols, cell.0, self.zoom)),
            cols,
            ink: self.ink_revision(page),
            marks: marks_revision(&self.page_marks(page)),
        }
    }

    /// Draws the toolbar, the visible pages and the hint row into `area`.
    fn draw(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, tier: spidair_tui::prompt_frame::icons::IconMode) {
        self.body = area;
        self.hits = toolbar::render(
            Rect::new(area.x, area.y, area.width, 1.min(area.height)),
            buf,
            theme,
            self.mode,
            tier,
        );
        self.draw_pen_mark(area, buf, tier);
        if area.height == 0 {
            return;
        }
        let hint_row = area.bottom() - 1;
        if let Some(error) = self.error.as_deref() {
            buf.set_stringn(area.x, hint_row, error, usize::from(area.width), theme.fg(Token::Error));
        } else {
            let hint = self.hint_text();
            buf.set_stringn(area.x, hint_row, &hint, usize::from(area.width), theme.fg(Token::Dim));
        }
        if self.pages.is_empty() {
            let text = if self.path.is_some() {
                "opening…"
            } else {
                "open a PDF from the Files tab"
            };
            if area.height > 2 {
                buf.set_stringn(area.x, area.y + 1, text, usize::from(area.width), theme.fg(Token::Dim));
            }
            return;
        }
        let page_area = Self::page_area(area);
        if page_area.height == 0 {
            return;
        }
        let cols = page_area.width.max(1);
        let cell = cell_px();
        let layout = self.lay_out(area);
        if self.mode == Mode::Highlight {
            let page = self.current_page;
            self.request_lines(page);
        }
        let shown = layout.visible(self.top, u32::from(page_area.height));
        #[cfg(test)]
        self.install_test_picture(&shown, cols, cell);
        self.request_pages(&layout, &shown, cols, cell);
        let picker = self.picker_rect(page_area);
        for s in &shown {
            let screen_row = u16::try_from(s.screen_row).unwrap_or(u16::MAX);
            let rows = u16::try_from(s.rows).unwrap_or(0);
            // The picker is drawn over the top rows of the page area, and a kitty or sixel picture is drawn over the
            // cells, so the picture starts below the rows the picker covers: its cells there are the picker's.
            let covered = picker
                .map_or(0, |rect| rect.height.saturating_sub(screen_row))
                .min(rows);
            let rect = Rect::new(page_area.x, page_area.y + screen_row + covered, cols, rows - covered);
            let offset = s.offset + u32::from(covered);
            let key = self.key_for(s.page, cols, cell);
            match self.images.get_mut(&s.page) {
                Some((drawn, view)) if *drawn == key => {
                    view.set_top(u16::try_from(offset).unwrap_or(u16::MAX));
                    view.render(rect, buf);
                }
                _ if rect.height > 0 => {
                    buf.set_stringn(
                        rect.x,
                        rect.y,
                        "rendering…",
                        usize::from(rect.width),
                        theme.fg(Token::Dim),
                    );
                }
                _ => {}
            }
        }
        self.drop_offscreen_images(&shown);
        if picker.is_some() {
            self.draw_picker(page_area, buf, theme, tier);
        }
    }

    /// Images of pages the viewport no longer shows are drawn with an empty area, which takes them off the terminal.
    fn drop_offscreen_images(&mut self, shown: &[layout::Shown]) {
        for (page, (_, view)) in &mut self.images {
            if !shown.iter().any(|s| s.page == *page) {
                view.hide();
            }
        }
    }

    /// Whether any drawn page is still waiting for its picture to decode (the screen must draw again).
    fn decoding(&self) -> bool {
        self.images.values().any(|(_, view)| view.natural_rows().is_none())
    }
}

impl PdfView {
    /// Switches the mode; a selection made in the old mode is dropped.
    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.anchor = None;
        self.picked = None;
        self.pick_drag = None;
        self.stroke = None;
        self.drawing = false;
        if mode != Mode::Pen {
            self.picker_open = false;
            self.hex_entry = None;
        }
    }

    /// Restarts the highlight cursor when the page changed: it starts on the page's first line, with no selection.
    fn sync_cursor(&mut self) {
        if self.cursor_page != self.current_page {
            self.cursor = 0;
            self.cursor_page = self.current_page;
            self.anchor = None;
        }
    }

    /// The text lines of the current page, empty until they arrive.
    fn current_lines(&self) -> &[String] {
        self.lines.get(&self.current_page).map_or(&[], Vec::as_slice)
    }

    /// `j`/`k` (and the arrows): move the highlight cursor in highlight mode, scroll otherwise.
    fn step(&mut self, rows: i64) {
        if self.mode == Mode::Highlight {
            self.move_cursor(rows);
        } else {
            self.scroll_rows(rows);
        }
    }

    /// Moves the highlight cursor by `rows` lines of the current page (clamped to it); asks for the page's lines when
    /// they are not there yet.
    fn move_cursor(&mut self, rows: i64) {
        self.sync_cursor();
        self.picked = None;
        let count = self.current_lines().len();
        if count == 0 {
            let page = self.current_page;
            self.request_lines(page);
            return;
        }
        let last = i64::try_from(count - 1).unwrap_or(i64::MAX);
        let next = (i64::try_from(self.cursor).unwrap_or(0) + rows).clamp(0, last);
        self.cursor = usize::try_from(next).unwrap_or(0);
    }

    /// `V`: starts a selection on the cursor's line, or drops the selection.
    fn toggle_anchor(&mut self) {
        self.sync_cursor();
        self.picked = None;
        if self.anchor.is_some() {
            self.anchor = None;
        } else if !self.current_lines().is_empty() {
            self.anchor = Some(self.cursor);
        }
    }

    /// The selected lines and their page (0-based): the mouse's pick, else the keyboard's run on the current page. `None`
    /// with no selection.
    fn selection(&self) -> Option<(usize, Vec<usize>)> {
        if let Some((page, lines)) = &self.picked {
            return (!lines.is_empty()).then(|| (*page, lines.clone()));
        }
        let anchor = self.anchor?;
        if self.cursor_page != self.current_page {
            return None;
        }
        let (first, last) = (anchor.min(self.cursor), anchor.max(self.cursor));
        Some((self.current_page, (first..=last).collect()))
    }

    /// The text lines of `page`, empty until they arrive.
    fn page_lines(&self, page: usize) -> &[String] {
        self.lines.get(&page).map_or(&[], Vec::as_slice)
    }

    /// The highlight the selection makes, `None` with no selection or no lines.
    fn selected_highlight(&self) -> Option<Highlight> {
        let (page, lines) = self.selection()?;
        let quote = highlight::quote(self.page_lines(page), &lines);
        if quote.is_empty() {
            return None;
        }
        Some(Highlight {
            page,
            lines,
            quote,
            note: None,
        })
    }

    /// The boxes of the selected lines on `page`, which the page's render lays the highlight over.
    fn page_marks(&self, page: usize) -> Vec<[f32; 4]> {
        let Some((selected, lines)) = self.selection() else {
            return Vec::new();
        };
        if selected != page {
            return Vec::new();
        }
        let boxes = self.boxes.get(&page).map_or(&[][..], Vec::as_slice);
        lines.iter().filter_map(|&line| boxes.get(line).copied()).collect()
    }

    /// A drag of a mouse selection to the cell `column`, `row`: the lines whose boxes the rectangle from `start` to that
    /// point covers. A point on another page keeps the last pick: a selection is one page's lines.
    fn pick_drag_to(&mut self, page: usize, start: [f32; 2], column: u16, row: u16) {
        let Some((point_page, point)) = self.doc_point(column, row) else {
            return;
        };
        if point_page == page {
            self.picked = Some((page, self.lines_where(page, |bbox| box_meets(bbox, start, point))));
        }
    }

    /// The lines of `page` whose box `hit` accepts, in order.
    fn lines_where(&self, page: usize, hit: impl Fn([f32; 4]) -> bool) -> Vec<usize> {
        self.boxes.get(&page).map_or_else(Vec::new, |boxes| {
            boxes
                .iter()
                .enumerate()
                .filter(|(_, bbox)| hit(**bbox))
                .map(|(line, _)| line)
                .collect()
        })
    }

    /// The name of the open file, for the references.
    fn file_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map_or_else(|| "PDF".into(), |n| n.to_string_lossy().into_owned())
    }

    /// Ask (`a`): the selected passage goes to the prompt with its references (and its `SyncTeX` source when there is one).
    fn act_ask(&mut self) {
        let Some(h) = self.selected_highlight() else {
            return self.no_selection();
        };
        let source = self.path.as_deref().and_then(|p| synctex::reference_for(p, &h.quote));
        let text = highlight::ask_text(&self.file_name(), &h, source.as_deref());
        self.request = Some(ViewRequest::InsertPrompt(format!("{text} ")));
        self.anchor = None;
        self.picked = None;
    }

    /// Note (`n`): the selected passage is kept as a highlight with a note, saved in the sidecar. The note's text is
    /// typed later (phase 3); for now the note is the highlight itself.
    fn act_note(&mut self) {
        let Some(mut h) = self.selected_highlight() else {
            return self.no_selection();
        };
        h.note = Some(String::new());
        self.highlights.push(h);
        self.anchor = None;
        self.picked = None;
        self.save_notes();
    }

    /// Copy (`y`): the selected passage's text goes to the clipboard.
    fn act_copy(&mut self) {
        let Some(h) = self.selected_highlight() else {
            return self.no_selection();
        };
        self.request = Some(ViewRequest::CopyText(h.quote));
        self.anchor = None;
        self.picked = None;
    }

    fn no_selection(&mut self) {
        self.error = Some("select lines first: V, then j or k".into());
    }

    /// Writes the highlights and the ink to the sidecar of the open file.
    fn save_notes(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let notes = highlight::Notes {
            highlights: self.highlights.clone(),
            ink: self.ink.clone(),
        };
        if let Err(e) = highlight::save(&path, &notes) {
            self.error = Some(e);
        }
    }

    /// Finds the page's highlights again by their quotes after the page's text arrived.
    fn reanchor_page(&mut self, page: usize, lines: &[String]) {
        for h in self.highlights.iter_mut().filter(|h| h.page == page) {
            if let Some((first, last)) = highlight::reanchor(lines, &h.quote) {
                h.lines = (first..=last).collect();
            }
        }
    }

    /// Asks the helper for the text lines of `page`, once.
    fn request_lines(&mut self, page: usize) {
        if self.lines.contains_key(&page) || self.asked_lines.contains(&page) {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        if self.worker.is_none() {
            return;
        }
        self.asked_lines.insert(page);
        let number = u32::try_from(page).unwrap_or(0);
        self.ask(Tag::Lines(self.generation, page), Request::Text { path, page: number });
    }

    /// The key line: the mode's keys, or the selection's references and what the keys do with it.
    fn hint_text(&self) -> String {
        if let Some(notice) = self.notice.as_deref() {
            return notice.to_owned();
        }
        match self.mode {
            Mode::Pen if self.hex_entry.is_some() => {
                "type six hex digits · enter sets the colour · backspace undoes a digit".into()
            }
            Mode::Pen if self.picker_open => "1-8 colour · +/- width · x custom colour · c close the picker".into(),
            Mode::Pen => "drag to draw · 1-8 colour · +/- width · c picker · u undo · x export · s scroll".into(),
            Mode::Erase => "drag over a stroke to erase it · u undo · x export · s scroll".into(),
            Mode::Highlight => self.highlight_hint(),
            Mode::Scroll => HINT.to_owned(),
        }
    }

    /// The key line of the highlight mode: its keys, or the selection's references and what the keys do with it.
    fn highlight_hint(&self) -> String {
        match self.selection() {
            Some((page, lines)) => format!(
                "{} · a ask · n note · y copy · V clear",
                highlight::lines_ref(page, &lines)
            ),
            None => HINT_HIGHLIGHT.to_owned(),
        }
    }

    /// Live reload: when the open file changed on disk, it is read again and the view stays on its page. Returns true
    /// when it reloaded. The file is checked once a second, not on every draw.
    fn check_file(&mut self, now: Instant) -> bool {
        if self.next_check.is_some_and(|t| now < t) {
            return false;
        }
        self.next_check = Some(now + CHECK_EVERY);
        let Some(path) = self.path.clone() else {
            return false;
        };
        let Some(stamp) = fs::metadata(&path).ok().map(|m| (m.len(), m.modified().ok())) else {
            return false;
        };
        if self.stamp.is_none_or(|old| old == stamp) {
            return false;
        }
        let top = self.top;
        self.open_path(&path);
        self.top = top;
        true
    }
}

impl PdfView {
    /// The strokes of `page`, for the helper to draw on it.
    fn page_ink(&self, page: usize) -> Vec<InkStroke> {
        self.ink
            .iter()
            .filter(|s| usize::try_from(s.page).ok() == Some(page))
            .cloned()
            .collect()
    }

    /// A number that changes when the strokes of `page` change: its page is then drawn again.
    fn ink_revision(&self, page: usize) -> u64 {
        let (count, points) = self
            .ink
            .iter()
            .filter(|s| usize::try_from(s.page).ok() == Some(page))
            .fold((0_u64, 0_u64), |(n, p), s| {
                (n + 1, p + u64::try_from(s.points.len()).unwrap_or(0))
            });
        count * 1_000_003 + points
    }

    /// The scale (pixels per point) of `page` at the current zoom and column, `None` when the page or the layout is not
    /// there yet.
    fn page_scale(&self, page: usize) -> Option<f32> {
        let layout = self.layout.as_ref()?;
        let size = self.pages.get(page)?;
        let scale = layout::scale(size.w, layout.cols, layout.cell.0, self.zoom);
        (scale > 0.0).then_some(scale)
    }

    /// The page and its point (in page points from the top-left corner) under the cell `column`, `row` of the last draw,
    /// `None` outside the page area.
    fn doc_point(&self, column: u16, row: u16) -> Option<(usize, [f32; 2])> {
        let area = Self::page_area(self.body);
        if !cell_in(area, column, row) {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let row_doc = self.top + u32::from(row - area.y);
        let page = layout.page_at(row_doc)?;
        let slot = layout.slots[page];
        let scale = self.page_scale(page)?;
        let (cell_w, cell_h) = layout.cell;
        let pan = self
            .pan
            .min(layout::max_pan(self.pages[page].w, layout.cols, cell_w, self.zoom));
        let x_px = f32::from(column - area.x) * f32::from(cell_w) + f32::from(u16::try_from(pan).unwrap_or(u16::MAX));
        let row_in_page = u16::try_from(row_doc - slot.top).unwrap_or(u16::MAX);
        let y_px = (f32::from(row_in_page) + 0.5) * f32::from(cell_h);
        Some((page, [x_px / scale, y_px / scale]))
    }

    /// The pen's width on `page` in page points: its pixels at the fitted width.
    fn pen_width_pt(&self, page: usize) -> f32 {
        let Some(layout) = self.layout.as_ref() else {
            return f32::from(self.pen.width_px);
        };
        let fit = f32::from(layout.cols) * f32::from(layout.cell.0);
        ink::width_points(self.pen.width_px, self.pages[page].w, fit)
    }

    /// The eraser's reach on `page` in page points: a cell and a half.
    fn erase_radius(&self, page: usize) -> f32 {
        let cell_w = self.layout.as_ref().map_or(10, |l| l.cell.0);
        self.page_scale(page)
            .map_or(1.0, |scale| 1.5 * f32::from(cell_w) / scale)
    }

    /// A press in the page area: starts a stroke in pen mode, erases what it touches in erase mode. `false` when the cell
    /// is not on a page.
    fn pen_down(&mut self, column: u16, row: u16) -> bool {
        let Some((page, point)) = self.doc_point(column, row) else {
            return false;
        };
        match self.mode {
            Mode::Pen => {
                self.stroke = Some(InkStroke {
                    page: u32::try_from(page).unwrap_or(0),
                    points: vec![point],
                    color: self.pen.rgb(),
                    width: self.pen_width_pt(page),
                });
            }
            Mode::Erase => self.erase_at(page, point),
            _ => return false,
        }
        self.drawing = true;
        true
    }

    /// A drag with the button down: extends the stroke, or erases where the eraser goes.
    fn pen_drag(&mut self, column: u16, row: u16) -> bool {
        if !self.drawing {
            return false;
        }
        let Some((page, point)) = self.doc_point(column, row) else {
            return true;
        };
        match self.mode {
            Mode::Pen => {
                if let Some(stroke) = self
                    .stroke
                    .as_mut()
                    .filter(|s| usize::try_from(s.page).ok() == Some(page))
                {
                    stroke.points.push(point);
                }
            }
            Mode::Erase => self.erase_at(page, point),
            _ => {}
        }
        true
    }

    /// The release: the stroke is kept (a press with no movement is a dot), and the notes are saved.
    fn pen_up(&mut self) -> bool {
        if !self.drawing {
            return false;
        }
        self.drawing = false;
        if let Some(stroke) = self.stroke.take() {
            self.ink.push(stroke);
        }
        self.save_notes();
        true
    }

    /// Removes every stroke of `page` that the eraser at `point` touches.
    fn erase_at(&mut self, page: usize, point: [f32; 2]) {
        let radius = self.erase_radius(page);
        self.ink
            .retain(|s| !(usize::try_from(s.page).ok() == Some(page) && ink::erase_hit(s, point, radius)));
    }

    /// The keys of the pen picker, while it is open or a custom colour is typed. `Some` when the picker takes the key.
    fn picker_key(&mut self, key: KeyEvent) -> Option<bool> {
        if self.mode != Mode::Pen {
            return None;
        }
        if let Some(entry) = self.hex_entry.clone() {
            match key.code {
                KeyCode::Char('x') => self.hex_entry = None,
                KeyCode::Char(c) if c.is_ascii_hexdigit() && entry.len() < 6 => {
                    self.hex_entry = Some(format!("{entry}{c}"));
                }
                KeyCode::Backspace => {
                    let mut shorter = entry;
                    shorter.pop();
                    self.hex_entry = Some(shorter);
                }
                KeyCode::Enter => match ink::parse_hex(&entry) {
                    Some(rgb) => {
                        self.pen.colour = Colour::Custom(rgb);
                        self.hex_entry = None;
                    }
                    None => self.error = Some("a custom colour is six hex digits, such as ff8800".into()),
                },
                _ => {}
            }
            return Some(true);
        }
        // The colours and the width are the pen's keys in pen mode, picker open or not (the hint line says so). `x` and
        // `c` are the picker's only: with it closed `x` exports and `c` opens it (see `on_char`).
        match key.code {
            KeyCode::Char(c @ '1'..='8') => {
                let index = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .map_or(0, |d| d - 1);
                self.pen.colour = Colour::Default(index);
                Some(true)
            }
            KeyCode::Char('+' | '=') => {
                self.pen.change_width(1);
                Some(true)
            }
            KeyCode::Char('-') => {
                self.pen.change_width(-1);
                Some(true)
            }
            KeyCode::Char('x') if self.picker_open => {
                self.hex_entry = Some(String::new());
                Some(true)
            }
            KeyCode::Char('c') if self.picker_open => {
                self.picker_open = false;
                Some(true)
            }
            _ => None,
        }
    }

    /// The pen mark at the right end of the toolbar row: a dot in the pen's colour and its width. Its cells are remembered
    /// for a click (a click opens the picker).
    fn draw_pen_mark(&mut self, area: Rect, buf: &mut Buffer, tier: spidair_tui::prompt_frame::icons::IconMode) {
        self.pen_mark = None;
        if area.height == 0 {
            return;
        }
        let dot = match tier {
            spidair_tui::prompt_frame::icons::IconMode::Ascii => "o",
            _ => "●",
        };
        let text = format!("{dot} {} px ", self.pen.width_px);
        let width = u16::try_from(UnicodeWidthStr::width(text.as_str())).unwrap_or(0);
        // The toolbar's segments come first: the mark goes only where they leave room.
        let toolbar_end = self.hits.iter().map(|h| h.area.right()).max().unwrap_or(area.x);
        if width == 0 || area.right().saturating_sub(width) <= toolbar_end {
            return;
        }
        let x = area.right() - width;
        let [r, g, b] = self.pen.rgb();
        buf.set_stringn(
            x,
            area.y,
            &text,
            usize::from(width),
            Style::default().fg(Color::Rgb(r, g, b)),
        );
        self.pen_mark = Some(Rect::new(x, area.y, width, 1));
    }

    /// The rows the open picker is drawn over, at the top of `page_area`: `None` when no picker is drawn (closed, not in
    /// pen mode, or the area is too small for it).
    fn picker_rect(&self, page_area: Rect) -> Option<Rect> {
        let drawn =
            self.picker_open && self.mode == Mode::Pen && page_area.height >= PICKER_ROWS && page_area.width >= 12;
        drawn.then(|| Rect::new(page_area.x, page_area.y, page_area.width, PICKER_ROWS))
    }

    /// The picker: the eight colours (the chosen one underlined), the custom colour, and the width with a preview. It is
    /// drawn over the top rows of the page area (see [`PdfView::picker_rect`]).
    fn draw_picker(
        &self,
        page_area: Rect,
        buf: &mut Buffer,
        theme: &Theme,
        tier: spidair_tui::prompt_frame::icons::IconMode,
    ) {
        let left = page_area.x + 1;
        let top_row = page_area.y;
        let mut col = left;
        buf.set_stringn(
            col,
            top_row,
            "colours ",
            usize::from(page_area.right() - col),
            theme.fg(Token::Dim),
        );
        col += 8;
        for (i, rgb) in ink::DEFAULT_COLOURS.iter().enumerate() {
            let [red, green, blue] = *rgb;
            let mut style = Style::default().fg(Color::Rgb(red, green, blue));
            if self.pen.colour == Colour::Default(i) {
                style = style.add_modifier(Modifier::UNDERLINED | Modifier::BOLD);
            }
            buf.set_stringn(
                col,
                top_row,
                "■ ",
                usize::from(page_area.right().saturating_sub(col)),
                style,
            );
            col += 2;
        }
        let hex = if let Some(typed) = self.hex_entry.as_deref() {
            format!("hex #{typed}_")
        } else {
            let [red, green, blue] = self.pen.rgb();
            format!("hex #{red:02x}{green:02x}{blue:02x}")
        };
        buf.set_stringn(
            left,
            top_row + 1,
            &hex,
            usize::from(page_area.width.saturating_sub(2)),
            theme.fg(Token::Text),
        );
        let [red, green, blue] = self.pen.rgb();
        let width = self.pen.width_px;
        let line = format!("width {width} px  ");
        buf.set_stringn(
            left,
            top_row + 2,
            &line,
            usize::from(page_area.width.saturating_sub(2)),
            theme.fg(Token::Text),
        );
        let glyph = match tier {
            spidair_tui::prompt_frame::icons::IconMode::Ascii => {
                if width <= 4 {
                    "-"
                } else {
                    "#"
                }
            }
            _ => ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][usize::from((width - 1) / 2).min(7)],
        };
        let preview = glyph.repeat(12);
        let used = u16::try_from(UnicodeWidthStr::width(line.as_str())).unwrap_or(0);
        let room = page_area.width.saturating_sub(2 + used);
        buf.set_stringn(
            left + used,
            top_row + 2,
            &preview,
            usize::from(room),
            Style::default().fg(Color::Rgb(red, green, blue)),
        );
    }

    /// Exports the open file as `<name>.annotated.pdf` next to it: the strokes as Ink annotations, the highlights as Text
    /// annotations. The helper writes it; the result comes back as a notice.
    fn export(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let stem = path
            .file_stem()
            .map_or_else(|| "copy".to_owned(), |s| s.to_string_lossy().into_owned());
        let out = path.with_file_name(format!("{stem}.annotated.pdf"));
        let notes: Vec<AnnotNote> = self
            .highlights
            .iter()
            .map(|h| AnnotNote {
                page: u32::try_from(h.page).unwrap_or(0),
                text: match h.note.as_deref() {
                    Some(note) if !note.is_empty() => format!("{}: {note}", h.quote),
                    _ => h.quote.clone(),
                },
            })
            .collect();
        self.notice = None;
        let generation = self.generation;
        self.ask(
            Tag::Export(generation),
            Request::Export {
                path,
                out,
                strokes: self.ink.clone(),
                notes,
            },
        );
    }
}

#[cfg(test)]
impl PdfView {
    /// Opens a document of `pages` letter pages without a helper, for the app-level tests: each page draws `picture`
    /// (a PNG) at the first draw that shows it, as a helper's render would.
    pub(crate) fn open_test_document(&mut self, path: &Path, pages: usize, picture: Vec<u8>) {
        self.path = Some(path.to_path_buf());
        self.pages = vec![PageSize { w: 612.0, h: 792.0 }; pages];
        self.test_picture = Some(picture);
    }

    /// Gives `page` its text lines and their boxes, as a helper's reply would (no helper runs in the app-level tests).
    pub(crate) fn set_test_lines(&mut self, page: usize, lines: &[(&str, [f32; 4])]) {
        self.lines
            .insert(page, lines.iter().map(|(text, _)| (*text).to_owned()).collect());
        self.boxes.insert(page, lines.iter().map(|(_, bbox)| *bbox).collect());
    }

    /// Puts the test picture on the pages the frame shows, for the key the frame draws them at.
    fn install_test_picture(&mut self, shown: &[layout::Shown], cols: u16, cell: (u16, u16)) {
        let Some(picture) = self.test_picture.clone() else {
            return;
        };
        for s in shown {
            let key = self.key_for(s.page, cols, cell);
            if self.images.get(&s.page).is_none_or(|(drawn, _)| *drawn != key) {
                self.install(key, picture.clone());
            }
        }
    }
}

/// Whether `bbox` (left, top, right, bottom) and the rectangle with corners `a` and `b` overlap; a point is a rectangle
/// with one corner.
fn box_meets(bbox: [f32; 4], a: [f32; 2], b: [f32; 2]) -> bool {
    let (x0, x1) = (a[0].min(b[0]), a[0].max(b[0]));
    let (y0, y1) = (a[1].min(b[1]), a[1].max(b[1]));
    bbox[0] <= x1 && bbox[2] >= x0 && bbox[1] <= y1 && bbox[3] >= y0
}

/// A number that changes when the highlighted boxes change.
fn marks_revision(marks: &[[f32; 4]]) -> u64 {
    marks.iter().flatten().fold(marks.len() as u64, |hash, v| {
        hash.wrapping_mul(31).wrapping_add(u64::from(v.to_bits()))
    })
}

/// Whether the cell `column`, `row` is inside `rect`.
fn cell_in(rect: Rect, column: u16, row: u16) -> bool {
    rect.height > 0
        && rect.width > 0
        && column >= rect.x
        && column < rect.right()
        && row >= rect.y
        && row < rect.bottom()
}

impl SideView for PdfView {
    fn id(&self) -> &'static str {
        "pdf"
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn host(&self) -> Option<&'static str> {
        Some("diagrams")
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Diagram
    }

    fn meta(&self) -> String {
        self.meta.clone()
    }

    fn zoom_label(&self) -> Option<String> {
        Some(zoom::label(self.zoom_step()))
    }

    fn badge(&self) -> Badge {
        Badge::None
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.draw(area, buf, cx.theme, cx.icons);
    }

    fn accepts(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
    }

    fn open_file(&mut self, path: &Path) {
        self.open_path(path);
    }

    fn set_image_caps(&mut self, mode: ImageMode, caps: Caps) {
        if mode != self.images_mode || caps != self.caps {
            self.images_mode = mode;
            self.caps = caps;
            self.retire_all();
        }
    }

    fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        let mut out = std::mem::take(&mut self.kitty_out);
        for (_, view) in self.images.values_mut() {
            if let Some(bytes) = view.take_pending_write() {
                out.extend_from_slice(&bytes);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn take_full_repaint(&mut self) -> bool {
        let mut repaint = false;
        for (_, view) in self.images.values_mut() {
            repaint |= view.take_full_repaint();
        }
        repaint
    }

    fn hide_images(&mut self) {
        for (_, view) in self.images.values_mut() {
            view.hide();
            if let Some(bytes) = view.take_pending_write() {
                self.kitty_out.extend_from_slice(&bytes);
            }
        }
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        let mut changed = false;
        while let Some(done) = self.worker.as_ref().and_then(Worker::try_next) {
            self.finish(done);
            changed = true;
        }
        changed |= self.check_file(now);
        self.free_when_hidden(now, shown);
        changed || (shown && self.decoding())
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        let decoding = (shown && self.decoding()).then(|| now + REDRAW);
        let freed = (!shown && !self.images.is_empty())
            .then(|| (self.hidden_since.unwrap_or(now) + FREE_HIDDEN_AFTER).max(now));
        [decoding, freed].into_iter().flatten().min()
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            if let Some(change) = zoom::from_key(key) {
                self.change_zoom(change);
                return true;
            }
            return false;
        }
        if let Some(taken) = self.picker_key(key) {
            return taken;
        }
        if let Some(change) = zoom::from_key(key) {
            self.change_zoom(change);
            return true;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page_rows = i64::from(Self::page_area(self.body).height.saturating_sub(1)).max(1);
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() && self.count.len() < MAX_COUNT_DIGITS => {
                self.count.push(c);
                return true;
            }
            KeyCode::Char('g') => {
                self.take_goto();
                return true;
            }
            KeyCode::Char(c) => {
                self.count.clear();
                return self.on_char(c);
            }
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            KeyCode::PageDown => self.scroll_rows(page_rows),
            KeyCode::PageUp => self.scroll_rows(-page_rows),
            KeyCode::Left if shift => self.pan_step(true),
            KeyCode::Right if shift => self.pan_step(false),
            KeyCode::Enter => self.send_page(),
            _ => return false,
        }
        self.count.clear();
        true
    }

    fn grabs_press(&self, ev: MouseEvent, area: Rect) -> bool {
        if ev.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        // The toolbar row (its segments and the pen mark), and the page area while a pen or the eraser is the mode: a
        // press there is the view's, and its moves and release come to the view too (see `on_mouse`).
        let toolbar = Rect::new(area.x, area.y, area.width, 1.min(area.height));
        cell_in(toolbar, ev.column, ev.row)
            || (cell_in(Self::page_area(area), ev.column, ev.row) && self.page_grabs_press(ev))
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        if let Some(change) = zoom::from_wheel(ev) {
            self.change_zoom(change);
            return true;
        }
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.pen_mark.is_some_and(|mark| cell_in(mark, ev.column, ev.row)) {
                    self.set_mode(Mode::Pen);
                    self.picker_open = !self.picker_open;
                    return true;
                }
                if self
                    .picker_rect(Self::page_area(self.body))
                    .is_some_and(|rect| cell_in(rect, ev.column, ev.row))
                {
                    return true;
                }
                if self.mode == Mode::Highlight
                    && let Some((page, point)) = self.doc_point(ev.column, ev.row)
                    && self.boxes.get(&page).is_some_and(|b| !b.is_empty())
                {
                    self.pick_drag = Some((page, point));
                    self.picked = Some((page, self.lines_where(page, |bbox| box_meets(bbox, point, point))));
                    return true;
                }
                if matches!(self.mode, Mode::Pen | Mode::Erase) && self.pen_down(ev.column, ev.row) {
                    return true;
                }
                let hit = self.hits.iter().find(|h| {
                    ev.column >= h.area.x
                        && ev.column < h.area.right()
                        && ev.row >= h.area.y
                        && ev.row < h.area.bottom()
                });
                match hit.map(|h| h.mode) {
                    Some(mode) => {
                        self.set_mode(mode);
                        true
                    }
                    None => false,
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((page, start)) = self.pick_drag {
                    self.pick_drag_to(page, start, ev.column, ev.row);
                    return true;
                }
                self.pen_drag(ev.column, ev.row)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.pick_drag.take().is_some() {
                    return true;
                }
                self.pen_up()
            }
            MouseEventKind::ScrollUp => {
                self.scroll_rows(-i64::from(wheel.lines));
                true
            }
            MouseEventKind::ScrollDown => {
                self.scroll_rows(i64::from(wheel.lines));
                true
            }
            MouseEventKind::ScrollLeft => {
                self.pan_step(true);
                true
            }
            MouseEventKind::ScrollRight => {
                self.pan_step(false);
                true
            }
            _ => false,
        }
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        KEYS
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl PdfView {
    /// Whether a press on the page area takes the view's drag: a stroke or an erase in pen and eraser mode, a text
    /// selection in highlight mode when the page has text boxes (the helper sent them).
    fn page_grabs_press(&self, ev: MouseEvent) -> bool {
        match self.mode {
            Mode::Pen | Mode::Erase => true,
            Mode::Highlight => self
                .doc_point(ev.column, ev.row)
                .is_some_and(|(page, _)| self.boxes.get(&page).is_some_and(|b| !b.is_empty())),
            Mode::Scroll => false,
        }
    }

    /// The key a letter does in the tab (after the count was taken): the modes, zoom, the actions.
    fn on_char(&mut self, c: char) -> bool {
        if let Some(mode) = Mode::from_key(c) {
            self.set_mode(mode);
            return true;
        }
        match c {
            'j' => self.step(1),
            'k' => self.step(-1),
            'V' if self.mode == Mode::Highlight => self.toggle_anchor(),
            'a' if self.mode == Mode::Highlight => self.act_ask(),
            'n' if self.mode == Mode::Highlight => self.act_note(),
            'y' if self.mode == Mode::Highlight => self.act_copy(),
            'G' => self.goto = Some(self.pages.len().saturating_sub(1)),
            't' => self.page_text(),
            'o' => self.open_system(),
            'c' if self.mode == Mode::Pen => self.picker_open = !self.picker_open,
            'u' => {
                self.ink.pop();
                self.save_notes();
            }
            'x' => self.export(),
            _ => return false,
        }
        true
    }
}

impl Drop for PdfView {
    fn drop(&mut self) {
        self.retire_all();
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;
    use spidair_pdf::wire::PageSize;
    use spidair_tui::panel::side::RenderCtx;
    use spidair_tui::prompt_frame::icons::IconMode;
    use spidair_tui::theme::Theme;

    use super::*;

    const LETTER: PageSize = PageSize { w: 612.0, h: 792.0 };

    /// A view with `n` letter pages laid out (no helper): the pages are what a reply would have given.
    fn with_pages(n: usize) -> PdfView {
        let mut view = PdfView::new();
        view.pages = vec![LETTER; n];
        view.path = Some(PathBuf::from("/t/thesis.pdf"));
        view
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(c: char) -> KeyEvent {
        key(KeyCode::Char(c))
    }

    /// Draws the view into a `w x h` body and returns its rows.
    fn draw(view: &mut PdfView, w: u16, h: u16) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Unicode,
        };
        view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_owned()).collect())
            .collect()
    }

    #[test]
    fn the_view_is_hosted_by_the_diagrams_tab_and_has_no_tab_of_its_own() {
        use spidair_tui::panel::side::{SidePanel, SideView, diagrams::DiagramsView};
        let diagrams: Box<dyn SideView> = Box::new(DiagramsView::default());
        let mut panel = SidePanel::new(vec![diagrams], true);
        assert_eq!(
            panel.register(Box::new(PdfView::new())),
            Some(0),
            "hosted by the tab at index 0"
        );
        assert_eq!(panel.view_ids(), vec!["diagrams"], "no strip icon of its own");
        assert!(
            panel.view::<PdfView>().is_some(),
            "still reachable for the file it opens"
        );
    }

    #[test]
    fn the_hosted_pdf_zooms_through_the_shared_level_in_the_diagrams_tab() {
        use spidair_tui::panel::side::{SidePanel, SideView, diagrams::DiagramsView};
        let mut pdf = with_pages(1);
        pdf.path = Some(PathBuf::from("/t/report.pdf"));
        let diagrams: Box<dyn SideView> = Box::new(DiagramsView::default());
        let mut panel = SidePanel::new(vec![diagrams], true);
        assert_eq!(panel.register(Box::new(pdf)), Some(0));
        assert!(panel.show_in_host("pdf", "report.pdf"));
        panel.set_focused(true);
        let area = Rect::new(0, 0, 40, 12);
        let theme = Theme::default();
        let header = |panel: &mut SidePanel| {
            let mut buf = Buffer::empty(area);
            panel.render(area, &mut buf, &theme, Instant::now());
            (0..area.width).map(|x| buf[(x, 0)].symbol()).collect::<String>()
        };
        let at_100 = header(&mut panel);
        assert!(at_100.contains("100%"), "header names the shared level: {at_100:?}");
        assert!(panel.handle_key(typed('+')));
        assert_eq!(panel.view::<PdfView>().map(PdfView::zoom), Some(125));
        let at_125 = header(&mut panel);
        assert!(at_125.contains("125%"), "header follows the PDF zoom: {at_125:?}");
        assert!(panel.handle_key(KeyEvent::new(KeyCode::Char('='), KeyModifiers::CONTROL)));
        assert_eq!(panel.view::<PdfView>().map(PdfView::zoom), Some(150));
        assert!(panel.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::CONTROL)));
        assert_eq!(panel.view::<PdfView>().map(PdfView::zoom), Some(125));
        assert!(panel.handle_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::CONTROL)));
        assert_eq!(panel.view::<PdfView>().map(PdfView::zoom), Some(100));

        let _ = header(&mut panel);
        let up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: area.x + 5,
            row: area.y + 5,
            modifiers: KeyModifiers::CONTROL,
        };
        panel.handle_mouse(up);
        assert_eq!(
            panel.view::<PdfView>().map(PdfView::zoom),
            Some(125),
            "ctrl+wheel over the body zooms the hosted PDF through the shared level"
        );
    }

    #[test]
    fn the_mode_keys_select_the_modes_and_g_goes_to_the_typed_page() {
        let mut view = with_pages(12);
        assert!(view.on_key(typed('p')));
        assert_eq!(view.mode(), Mode::Pen);
        assert!(view.on_key(typed('s')));
        assert_eq!(view.mode(), Mode::Scroll);
        assert!(view.on_key(typed('1')) && view.on_key(typed('2')));
        assert!(view.on_key(typed('g')));
        assert_eq!(view.goto, Some(11), "page 12 is the twelfth, from 0 it is 11");
        assert!(!view.on_key(typed('q')), "a letter with no meaning is not taken");
    }

    #[test]
    fn g_alone_goes_to_the_first_page() {
        let mut view = with_pages(3);
        assert!(view.on_key(typed('g')));
        assert_eq!(view.goto, Some(0));
    }

    #[test]
    fn zoom_uses_the_shared_levels_and_a_zoom_change_resets_the_pan() {
        let mut view = with_pages(1);
        view.pan = 500;
        assert!(view.on_key(typed('+')));
        assert_eq!(view.zoom(), 125, "the shared table's step above 100");
        assert_eq!(view.pan, 0);
        assert!(view.on_key(typed('-')));
        assert_eq!(view.zoom(), 100);
        assert!(view.on_key(typed('-')));
        assert_eq!(view.zoom(), 75);
    }

    #[test]
    fn the_ctrl_zoom_keys_use_the_shared_levels() {
        let mut view = with_pages(1);
        let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        assert!(view.on_key(ctrl('=')));
        assert_eq!(view.zoom(), 125, "ctrl+= zooms in through the shared level");
        assert!(view.on_key(ctrl('0')));
        assert_eq!(view.zoom(), 100, "ctrl+0 resets");
        assert!(view.on_key(ctrl('+')));
        assert_eq!(view.zoom(), 125, "ctrl++ too");
        assert!(view.on_key(ctrl('-')));
        assert_eq!(view.zoom(), 100, "ctrl+- zooms out");
        assert!(view.on_key(ctrl('-')));
        assert_eq!(view.zoom(), 75, "ctrl+- zooms out one shared level");
        assert!(view.on_key(ctrl('0')));
        assert_eq!(view.zoom(), 100, "ctrl+0 resets from below 100 too");
    }

    #[test]
    fn j_and_k_and_the_arrows_scroll_one_row_and_the_top_never_goes_negative() {
        let mut view = with_pages(2);
        assert!(view.on_key(typed('j')));
        assert!(view.on_key(key(KeyCode::Down)));
        assert_eq!(view.top, 2);
        assert!(view.on_key(typed('k')) && view.on_key(key(KeyCode::Up)) && view.on_key(key(KeyCode::Up)));
        assert_eq!(view.top, 0);
    }

    #[test]
    fn a_scroll_past_the_end_is_clamped_by_the_render() {
        let mut view = with_pages(2);
        view.scroll_rows(10_000);
        let rows = draw(&mut view, 40, 12);
        let total = Layout::new(&view.pages, 38, cell_px(), 100).total;
        assert_eq!(
            view.top,
            total - 10,
            "the last row of the document is at the bottom of a 10-row page area"
        );
        assert!(
            rows[0].contains("Scroll"),
            "the toolbar is the first row: {:?}",
            rows[0]
        );
        assert!(
            rows[11].contains("j/k scroll"),
            "the hint is the last row: {:?}",
            rows[11]
        );
    }

    #[test]
    fn shift_arrows_pan_by_four_cells_of_pixels() {
        let mut view = with_pages(1);
        let step = PAN_CELLS * u32::from(cell_px().0);
        assert!(view.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT)));
        assert_eq!(view.pan, step);
        assert!(view.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT)));
        assert_eq!(view.pan, 0);
    }

    #[test]
    fn the_tab_takes_pdf_files_and_no_others() {
        let view = PdfView::new();
        assert!(view.accepts(Path::new("/t/Thesis.PDF")));
        assert!(!view.accepts(Path::new("/t/notes.txt")));
        assert!(!view.accepts(Path::new("/t/index.html")), "HTML is not rendered here");
    }

    #[test]
    fn a_page_reply_for_an_old_file_is_dropped() {
        let mut view = with_pages(1);
        view.generation = 2;
        view.finish(Done {
            tag: Tag::Info(1),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                pages: Some(vec![PageSize { w: 100.0, h: 100.0 }; 5]),
                ..Reply::default()
            }),
        });
        assert_eq!(
            view.pages.len(),
            1,
            "the old file's page count does not replace the open file's"
        );
    }

    #[test]
    fn a_page_count_reply_for_the_open_file_sets_the_pages() {
        let mut view = PdfView::new();
        view.generation = 4;
        view.finish(Done {
            tag: Tag::Info(4),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                pages: Some(vec![LETTER; 3]),
                ..Reply::default()
            }),
        });
        assert_eq!(view.pages.len(), 3);
        assert_eq!(view.error(), None);
    }

    #[test]
    fn a_failed_reply_shows_its_error_in_the_hint_row() {
        let mut view = PdfView::new();
        view.generation = 1;
        view.finish(Done {
            tag: Tag::Info(1),
            reply: Ok(Reply::failed(1, "not a readable PDF")),
        });
        let rows = draw(&mut view, 50, 6);
        assert!(rows[5].contains("not a readable PDF"), "{:?}", rows[5]);
    }

    #[test]
    fn with_no_document_the_body_says_how_to_open_one() {
        let mut view = PdfView::new();
        let rows = draw(&mut view, 50, 6);
        assert!(rows[1].contains("open a PDF from the Files tab"), "{:?}", rows[1]);
    }

    /// A hidden tab frees its page images after ten minutes and keeps its document; a shown tab keeps them.
    #[test]
    fn a_hidden_pdf_tab_frees_its_page_images_after_ten_minutes() {
        let mut view = with_pages(3);
        let t0 = Instant::now();
        let page = PageKey {
            generation: 0,
            page: 0,
            zoom: 100,
            pan: 0,
            cols: 80,
            ink: 0,
            marks: 0,
        };
        let image = view.new_view();
        view.images.insert(0, (page, image));
        view.tick_shown(t0, false);
        view.tick_shown(t0 + Duration::from_mins(9), false);
        assert_eq!(view.images.len(), 1, "hidden for nine minutes: the page stays");
        assert_eq!(view.deadline_shown(t0, false), Some(t0 + Duration::from_mins(10)));
        view.tick_shown(t0 + Duration::from_mins(10), false);
        assert!(view.images.is_empty(), "hidden for ten minutes: the page is freed");
        assert_eq!(view.pages.len(), 3, "the document stays open");
        assert_eq!(view.deadline_shown(t0 + Duration::from_mins(10), false), None);
    }
}

#[cfg(test)]
mod highlight_tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use spidair_pdf::wire::{PageSize, Reply};

    use super::*;

    fn typed(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// A view on `dir/thesis.pdf` with `n` pages, in highlight mode, with page 0's `lines` in place of the helper's.
    fn highlighting(dir: &Path, lines: &[&str]) -> PdfView {
        let mut view = PdfView::new();
        view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 2];
        view.path = Some(dir.join("thesis.pdf"));
        view.lines.insert(0, lines.iter().map(|l| (*l).to_owned()).collect());
        assert!(view.on_key(typed('h')));
        view
    }

    #[test]
    fn v_then_j_selects_lines_and_a_asks_with_their_references() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["one", "two", "three"]);
        assert!(view.on_key(typed('V')));
        assert!(view.on_key(typed('j')));
        assert_eq!(view.selection(), Some((0, vec![0, 1])));
        assert!(view.on_key(typed('a')));
        match view.take_request() {
            Some(ViewRequest::InsertPrompt(text)) => {
                assert!(text.starts_with("[thesis.pdf p1 p1.t1–t2] \"one two\""), "{text}");
            }
            other => panic!("expected the prompt insert, got {other:?}"),
        }
        assert_eq!(view.selection(), None, "asking ends the selection");
    }

    #[test]
    fn y_copies_the_selected_quote_and_a_key_without_a_selection_says_so() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["alpha", "beta"]);
        assert!(view.on_key(typed('a')));
        assert_eq!(view.take_request(), None, "no selection, nothing is asked");
        assert!(view.error().is_some_and(|e| e.contains("select lines first")));
        assert!(view.on_key(typed('V')) && view.on_key(typed('j')) && view.on_key(typed('y')));
        assert_eq!(view.take_request(), Some(ViewRequest::CopyText("alpha beta".into())));
    }

    #[test]
    fn n_keeps_the_selection_as_a_highlight_in_the_sidecar() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["alpha", "beta", "gamma"]);
        assert!(view.on_key(typed('V')) && view.on_key(typed('j')) && view.on_key(typed('j')));
        assert!(view.on_key(typed('n')));
        assert_eq!(view.highlights.len(), 1);
        assert_eq!(view.highlights[0].quote, "alpha beta gamma");
        let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads back");
        assert_eq!(saved.highlights, view.highlights);
    }

    #[test]
    fn a_page_reply_reanchors_the_highlights_of_that_page_by_their_quote() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["Intro"]);
        view.highlights.push(Highlight {
            page: 0,
            lines: vec![0],
            quote: "Energy per request falls with batching".into(),
            note: None,
        });
        view.generation = 3;
        view.finish(Done {
            tag: Tag::Lines(3, 0),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                text: Some("Intro\nEnergy per request\nfalls with batching on every node.".into()),
                ..Reply::default()
            }),
        });
        assert_eq!(view.highlights[0].lines, vec![1, 2]);
        assert_eq!(view.lines.get(&0).map(Vec::len), Some(3));
    }

    #[test]
    fn a_changed_file_is_read_again_and_the_view_keeps_its_place() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = dir.path().join("thesis.pdf");
        fs::write(&pdf, b"first version").expect("written");
        let mut view = PdfView::new();
        view.open_path(&pdf);
        view.top = 40;
        let generation = view.generation;
        // The first check takes the stamp; a later change to the file reloads it.
        assert!(!view.check_file(Instant::now()));
        fs::write(&pdf, b"second, longer version").expect("written");
        let later = Instant::now() + CHECK_EVERY * 2;
        assert!(view.check_file(later), "the change reloads the file");
        assert_eq!(view.generation, generation + 1);
        assert_eq!(view.top, 40, "the view keeps its place");
    }
}

#[cfg(test)]
mod coverage_tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_pdf::wire::{PageSize, Reply};
    use spidair_tui::panel::cell::cell_px;
    use spidair_tui::panel::image::{Caps, ImageMode};
    use spidair_tui::panel::side::RenderCtx;
    use spidair_tui::panel::wheel::Wheel;
    use spidair_tui::prompt_frame::icons::IconMode;
    use spidair_tui::theme::Theme;

    use super::*;

    /// A view with two letter pages and no helper, laid out by a paint.
    fn with_pages() -> PdfView {
        let mut view = PdfView::new();
        view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 2];
        view.path = Some(PathBuf::from("/t/thesis.pdf"));
        view
    }

    /// Paints the view into a `w x h` body (as the app does before a key or a click) and returns the rows.
    fn paint(view: &mut PdfView, w: u16, h: u16) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Ascii,
        };
        view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_owned()).collect())
            .collect()
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    #[test]
    fn a_click_on_a_toolbar_segment_selects_its_mode() {
        let mut view = with_pages();
        paint(&mut view, 40, 12);
        let pen = view
            .hits
            .iter()
            .find(|h| h.mode == Mode::Pen)
            .expect("the pen segment")
            .area;
        let click = mouse(
            MouseEventKind::Down(MouseButton::Left),
            pen.x,
            pen.y,
            KeyModifiers::NONE,
        );
        assert!(view.on_mouse(click, Rect::default(), Wheel::default()));
        assert_eq!(view.mode(), Mode::Pen);
        let elsewhere = mouse(MouseEventKind::Down(MouseButton::Left), 39, 11, KeyModifiers::NONE);
        assert!(
            !view.on_mouse(elsewhere, Rect::default(), Wheel::default()),
            "the hint row takes no click"
        );
    }

    #[test]
    fn the_wheel_scrolls_and_ctrl_wheel_zooms_and_sideways_wheel_pans() {
        let mut view = with_pages();
        let wheel = Wheel::default();
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollDown, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
        assert_eq!(view.top, u32::from(wheel.lines));
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollUp, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
        assert_eq!(view.top, 0);
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollUp, 5, 5, KeyModifiers::CONTROL),
            Rect::default(),
            wheel
        ));
        assert_eq!(view.zoom(), 125);
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollDown, 5, 5, KeyModifiers::CONTROL),
            Rect::default(),
            wheel
        ));
        assert_eq!(view.zoom(), 100);
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollRight, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollLeft, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
        assert!(!view.on_mouse(
            mouse(MouseEventKind::Moved, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
    }

    #[test]
    fn a_page_image_for_the_current_key_is_drawn_and_one_for_another_key_is_not() {
        let mut view = with_pages();
        view.set_image_caps(ImageMode::Off, Caps::default());
        let cols = 38;
        let key = view.key_for(0, cols, cell_px());
        view.install(key, b"not really a png".to_vec());
        let rows = paint(&mut view, 40, 12);
        assert!(rows[1].contains("[image]"), "the page's image is drawn: {:?}", rows[1]);
        view.zoom = 150;
        let rows = paint(&mut view, 40, 12);
        assert!(
            rows[1].contains("rendering"),
            "a page at another zoom waits for its render: {:?}",
            rows[1]
        );
    }

    #[test]
    fn a_page_scrolled_out_of_the_column_is_taken_off_the_screen() {
        let mut view = with_pages();
        view.set_image_caps(ImageMode::Off, Caps::default());
        let key = view.key_for(0, 38, cell_px());
        view.install(key, b"x".to_vec());
        view.top = 60;
        paint(&mut view, 40, 12);
        assert_eq!(view.take_kitty_write(), None, "a text image leaves no escape behind");
        assert!(!view.take_full_repaint());
        view.hide_images();
        assert_eq!(view.take_kitty_write(), None);
    }

    #[test]
    fn a_finished_send_leaves_the_page_for_the_prompt_as_a_png() {
        let mut view = with_pages();
        view.generation = 1;
        view.finish(Done {
            tag: Tag::Send(1),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                png: Some("aGVsbG8=".into()),
                ..Reply::default()
            }),
        });
        assert_eq!(
            view.take_request(),
            Some(ViewRequest::AttachImage {
                bytes: b"hello".to_vec(),
                mime: "image/png".into(),
            })
        );
    }

    #[test]
    fn a_render_for_a_key_no_longer_asked_is_dropped() {
        let mut view = with_pages();
        view.generation = 1;
        let stale = view.key_for(0, 38, cell_px());
        // The page was asked for again at another zoom: the old render must not be drawn.
        view.zoom = 150;
        let current = view.key_for(0, 38, cell_px());
        view.asked.insert(0, current);
        view.finish(Done {
            tag: Tag::Page(stale),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                png: Some("aGVsbG8=".into()),
                ..Reply::default()
            }),
        });
        assert!(!view.images.contains_key(&0), "the stale render is not installed");
        assert_eq!(
            view.asked.get(&0),
            Some(&current),
            "the asked render is still waited for"
        );
    }

    #[test]
    fn a_page_with_no_text_says_so_and_sends_nothing_to_the_prompt() {
        let mut view = with_pages();
        view.generation = 2;
        view.finish(Done {
            tag: Tag::Text(2),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                text: Some("  \n".into()),
                ..Reply::default()
            }),
        });
        assert_eq!(view.take_request(), None, "an empty text is not sent");
        assert_eq!(view.error(), Some("the page has no text"));
    }

    #[test]
    fn a_finished_text_job_puts_the_page_text_in_the_prompt() {
        let mut view = with_pages();
        view.generation = 2;
        view.finish(Done {
            tag: Tag::Text(2),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                text: Some("Energy per request".into()),
                ..Reply::default()
            }),
        });
        assert_eq!(
            view.take_request(),
            Some(ViewRequest::InsertPrompt("Energy per request".into()))
        );
    }

    #[test]
    fn a_failed_job_says_why_in_the_hint_row() {
        let mut view = with_pages();
        view.generation = 1;
        let key = view.key_for(0, 38, cell_px());
        view.asked.insert(0, key);
        view.finish(Done {
            tag: Tag::Page(key),
            reply: Ok(Reply::failed(1, "no page 9")),
        });
        assert_eq!(view.error(), Some("no page 9"));
        view.finish(Done {
            tag: Tag::Send(1),
            reply: Err("the PDF helper took too long".into()),
        });
        assert_eq!(view.error(), Some("the PDF helper took too long"));
        view.finish(Done {
            tag: Tag::Lines(1, 0),
            reply: Ok(Reply::failed(1, "no text")),
        });
        assert_eq!(view.error(), Some("no text"));
        view.asked.insert(0, key);
        view.finish(Done {
            tag: Tag::Page(key),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                png: Some("!!! not base64".into()),
                ..Reply::default()
            }),
        });
        assert!(view.error().is_some_and(|e| e.contains("did not decode")));
    }

    #[test]
    fn a_result_for_an_older_file_is_dropped_whatever_it_is() {
        let mut view = with_pages();
        view.generation = 5;
        view.finish(Done {
            tag: Tag::Text(4),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                text: Some("old".into()),
                ..Reply::default()
            }),
        });
        view.finish(Done {
            tag: Tag::Lines(4, 0),
            reply: Ok(Reply::failed(1, "old")),
        });
        assert_eq!(view.take_request(), None);
        assert_eq!(view.error(), None);
    }

    #[test]
    fn paging_and_the_other_keys_are_taken_or_left_as_they_are() {
        let mut view = with_pages();
        paint(&mut view, 40, 12);
        assert!(view.on_key(key(KeyCode::PageDown, KeyModifiers::NONE)));
        assert!(view.top > 0, "a page down scrolls");
        assert!(view.on_key(key(KeyCode::PageUp, KeyModifiers::NONE)));
        assert!(
            view.on_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            "enter is taken even with nothing to send"
        );
        assert!(
            !view.on_key(key(KeyCode::Left, KeyModifiers::NONE)),
            "a plain arrow left is not the tab's"
        );
        assert!(
            !view.on_key(key(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            "ctrl keys are not the tab's"
        );
        assert!(view.on_key(key(KeyCode::Char('t'), KeyModifiers::NONE)));
        assert!(
            view.error().is_some_and(|e| e.contains("no PDF is open")),
            "no helper: the text says so"
        );
    }

    #[test]
    fn asking_for_page_lines_without_a_helper_asks_for_nothing() {
        let mut view = with_pages();
        view.worker = None;
        view.request_lines(0);
        assert!(view.asked_lines.is_empty());
        assert_eq!(view.take_request(), None);
    }

    #[test]
    fn the_image_caps_and_the_repaint_flag_are_taken_with_no_images() {
        let mut view = PdfView::new();
        view.set_image_caps(ImageMode::Auto, Caps::default());
        view.set_image_caps(ImageMode::Auto, Caps::default());
        assert!(!view.take_full_repaint());
        assert_eq!(view.take_kitty_write(), None);
    }
}

#[cfg(test)]
mod pen_tests {
    use std::time::Instant;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_pdf::wire::PageSize;
    use spidair_tui::panel::side::RenderCtx;
    use spidair_tui::prompt_frame::icons::IconMode;
    use spidair_tui::theme::Theme;
    use tempfile::TempDir;

    use super::*;
    use crate::ink::DEFAULT_COLOURS;

    /// A view on a temp folder's `thesis.pdf` with two letter pages (no helper: the pages are what a reply gives).
    fn view_in(dir: &TempDir) -> PdfView {
        let mut view = PdfView::new();
        view.pages = vec![PageSize { w: 612.0, h: 792.0 }; 2];
        view.path = Some(dir.path().join("thesis.pdf"));
        view
    }

    fn typed(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Paints the view into a `w x h` body (as the app does before a key or a click) and returns the rows.
    fn paint(view: &mut PdfView, w: u16, h: u16) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Ascii,
        };
        view.render(Rect::new(0, 0, w, h), &mut buf, &cx);
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_owned()).collect())
            .collect()
    }

    /// Draws one stroke from cell (5, 2) to cell (9, 3) with the mouse, in the mode the view is in.
    fn drag_a_stroke(view: &mut PdfView) {
        assert!(view.on_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 2),
            Rect::default(),
            Wheel::default()
        ));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 9, 3),
            Rect::default(),
            Wheel::default()
        ));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 9, 3),
            Rect::default(),
            Wheel::default()
        ));
    }

    #[test]
    fn a_drag_in_pen_mode_draws_a_stroke_on_the_page_and_saves_it() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 12);
        assert!(view.on_key(typed('p')));
        drag_a_stroke(&mut view);
        assert_eq!(view.ink.len(), 1);
        let stroke = &view.ink[0];
        assert_eq!(stroke.page, 0, "the first page");
        assert!(stroke.points.len() >= 2, "a drag keeps its points");
        assert_eq!(stroke.color, DEFAULT_COLOURS[0], "the default pen is the first colour");
        let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads back");
        assert_eq!(saved.ink, view.ink, "the stroke is in the sidecar");
    }

    #[test]
    fn a_press_with_no_movement_is_a_dot() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 12);
        assert!(view.on_key(typed('p')));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 5, 2),
            Rect::default(),
            Wheel::default()
        ));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 5, 2),
            Rect::default(),
            Wheel::default()
        ));
        assert_eq!(view.ink.len(), 1);
        assert_eq!(view.ink[0].points.len(), 1);
    }

    #[test]
    fn the_eraser_removes_the_strokes_it_touches() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 12);
        assert!(view.on_key(typed('p')));
        drag_a_stroke(&mut view);
        assert!(view.on_key(typed('e')));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 6, 2),
            Rect::default(),
            Wheel::default()
        ));
        assert!(view.on_mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 6, 2),
            Rect::default(),
            Wheel::default()
        ));
        assert!(view.ink.is_empty(), "the eraser on the stroke removes it");
    }

    #[test]
    fn u_undoes_the_last_stroke() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 12);
        assert!(view.on_key(typed('p')));
        drag_a_stroke(&mut view);
        assert!(view.on_key(typed('u')));
        assert_eq!(view.ink, Vec::new());
    }

    #[test]
    fn the_colour_and_width_keys_work_in_pen_mode_with_the_picker_closed() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(!view.picker_open);
        assert!(view.on_key(typed('5')));
        assert_eq!(view.pen.colour, Colour::Default(4));
        assert!(view.on_key(typed('-')));
        assert_eq!(view.pen.width_px, 2);
        assert!(view.on_key(typed('+')));
        assert!(view.on_key(typed('=')));
        assert_eq!(view.pen.width_px, 4);
        assert!(!view.picker_open, "the keys did not open the picker");
    }

    #[test]
    fn x_exports_with_the_picker_closed_and_types_a_colour_with_it_open() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(view.on_key(typed('c')));
        assert!(view.on_key(typed('x')));
        assert_eq!(
            view.hex_entry.as_deref(),
            Some(""),
            "x with the picker open types a colour"
        );
        view.hex_entry = None;
        view.picker_open = false;
        assert!(view.on_key(typed('x')), "x with the picker closed is the export key");
        assert_eq!(view.hex_entry, None, "the export does not type a colour");
    }

    #[test]
    fn the_picker_chooses_a_default_colour_and_the_width() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(view.on_key(typed('c')));
        assert!(view.picker_open, "c opens the picker in pen mode");
        assert!(view.on_key(typed('2')));
        assert_eq!(view.pen.colour, Colour::Default(1));
        assert!(view.on_key(typed('+')));
        assert_eq!(view.pen.width_px, 4);
        assert!(view.on_key(typed('c')));
        assert!(!view.picker_open);
    }

    #[test]
    fn a_custom_colour_is_typed_as_hex_and_applied_on_enter() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(view.on_key(typed('c')));
        assert!(view.on_key(typed('x')));
        for c in "ff8800".chars() {
            assert!(view.on_key(typed(c)));
        }
        assert!(view.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(view.pen.colour, Colour::Custom([255, 136, 0]));
        assert_eq!(view.hex_entry, None);
    }

    #[test]
    fn a_custom_colour_that_is_not_six_hex_digits_is_refused_and_kept_for_editing() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(view.on_key(typed('c')));
        assert!(view.on_key(typed('x')));
        assert!(view.on_key(typed('f')));
        assert!(view.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(
            view.hex_entry.as_deref(),
            Some("f"),
            "the short entry stays for editing"
        );
        assert!(view.error().is_some_and(|e| e.contains("six hex digits")));
    }

    #[test]
    fn the_pen_mark_shows_the_width_and_a_click_on_it_opens_the_picker() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        let rows = paint(&mut view, 60, 12);
        assert!(
            rows[0].contains("3 px"),
            "the pen mark is on the toolbar row: {:?}",
            rows[0]
        );
        assert!(view.on_key(typed('e')), "a mode other than pen");
        paint(&mut view, 60, 12);
        let mark = view.pen_mark.expect("the pen mark has cells after a draw");
        let click = mouse(MouseEventKind::Down(MouseButton::Left), mark.x, mark.y);
        assert!(view.on_mouse(click, Rect::default(), Wheel::default()));
        assert_eq!(view.mode(), Mode::Pen);
        assert!(view.picker_open);
    }

    #[test]
    fn the_picker_is_drawn_over_the_page_area_when_open() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        assert!(view.on_key(typed('p')));
        assert!(view.on_key(typed('c')));
        let rows = paint(&mut view, 40, 12);
        assert!(rows[1].contains("colours"), "the picker's first row: {:?}", rows[1]);
        assert!(rows[3].contains("width 3 px"), "the width row: {:?}", rows[3]);
    }
}
