//! The PDF tab: a PDF's pages in one continuous column, drawn by the `spidair-pdf` helper and the image widget.
//!
//! The body is the mode toolbar (row 0), the pages (the rows between), and the key hints (the last row). A page is fitted
//! to the column at 100 %; `+`/`-` and Ctrl+wheel zoom it through the side panel's shared level table, and at more than
//! 100 % a horizontal pan shows its visible columns. Each visible page is one [`ImageView`] that is cut to its window
//! by its own top row, so scrolling moves the
//! picture without rendering it again. A page is rendered by the helper in the background for its (file, page, zoom,
//! pan, width) key ([`crate::pages`]). What is drawn on a page is not part of its picture: it is a layer over it
//! ([`crate::overlay`]), so a stroke never sends the page again.
//!
//! Send page attaches the page to the prompt as a PNG; Page text puts the page's text in the prompt; Open hands the file
//! to the system viewer. What is drawn on the pages is in [`marking`].

mod agent;
#[cfg(test)]
mod agent_tests;
mod button_bar;
mod marking;
#[cfg(test)]
mod marking_tests;
mod panning;
#[cfg(test)]
mod panning_tests;
#[cfg(test)]
mod review_tests;
mod saving;
mod scrollbars;
#[cfg(test)]
mod scrollbars_tests;
mod selecting;
mod word_tab;

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use spidair_pdf::annot::Annot;
use spidair_pdf::paint;
use spidair_pdf::store::Signed;
use spidair_pdf::wire::{PageSize, Reply, Request};
use spidair_tui::panel::cell::{cell_px, take_mouse_cells};
use spidair_tui::panel::image::{Caps, ImageMode, ImageView, Plan, open_in_system_viewer, plan};
use spidair_tui::panel::side::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use spidair_tui::panel::wheel::Wheel;
use spidair_tui::panel::zoom::{self, ZoomChange};
use spidair_tui::prompt_frame::icons::IconMode;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use crate::highlight::{self, Highlight};
use crate::ink::{self, Colour, Pen};
use crate::layout::{self, Layout};
use crate::marks::Marks;
use crate::overlay::{Level, Overlay};
use crate::pages::{PageKey, Pages, Spot};
use crate::shapes::Shapes;
use crate::sheet::Place;
use crate::synctex;
use crate::texts::Texts;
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
const HINT_HIGHLIGHT: &str = "drag over lines, or V and j/k · then a ask · n note · y copy · d delete · s scroll";
/// The key line at the foot of the body.
const HINT: &str = "j/k scroll · drag over text to comment on it · drag blank paper to move";
/// The keys the `?` overlay lists.
const KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "c",
        action: "comment on the selected text (drag over it first)",
    },
    KeyHelp {
        key: "y",
        action: "say OK to the selected text",
    },
    KeyHelp {
        key: "j k",
        action: "scroll",
    },
    KeyHelp {
        key: "g",
        action: "go to page (then type its number, or type it first)",
    },
    KeyHelp {
        key: ", .",
        action: "previous and next page",
    },
    KeyHelp {
        key: "+ -",
        action: "zoom (also ctrl+wheel, at the pointer)",
    },
    KeyHelp {
        key: "drag",
        action: "move the page (scroll mode; h selects text)",
    },
    KeyHelp {
        key: "shift+wheel ← →",
        action: "pan sideways when zoomed",
    },
    KeyHelp {
        key: "scroll bars",
        action: "click to jump, drag the thumb",
    },
    KeyHelp {
        key: "s h p a e",
        action: "scroll, highlight, pen, shapes, erase",
    },
    KeyHelp {
        key: "tab",
        action: "select a mark; then arrows move it, d deletes",
    },
    KeyHelp {
        key: "u U",
        action: "undo, redo",
    },
    KeyHelp {
        key: "w",
        action: "save the marks in the PDF",
    },
    KeyHelp {
        key: "x",
        action: "save a copy with the marks",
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
    /// The save of the marks in the PDF.
    Save(u64),
    /// The picture of a text box, by its look (see [`crate::texts`]).
    TextBox(u64, u64),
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
    /// The zoom, the top row and the part of a row the last zoom rounded away.
    zoom_rest: Option<(u16, u32, f32)>,
    /// The horizontal offset in pixels, clamped per page.
    pan: u32,
    /// The layout of the last render (its zoom and width decide the rows).
    layout: Option<Layout>,
    /// The page the viewport's first row is on, for the header.
    current_page: usize,
    /// A page to go to at the next render (`g`, the agent).
    goto: Option<usize>,
    /// The point on that page, from its top, the render brings near the top of the view (the agent's text; 0 for `g`).
    goto_y: f32,
    /// The agent's calls, the first of which waits for the helper (the page sizes, the text of pages, a copy).
    calls: VecDeque<agent::Waiting>,
    /// The text the agent found last and its line, so the same text again goes to its next place.
    found: Option<agent::Found>,
    /// The file the agent's last answer named.
    agent_saw: Option<PathBuf>,
    /// The words of the changes the agent proposes to this document's sources, as a page shows them.
    proposed: Vec<String>,
    /// The answers of the searches that go to a proposal: nobody reads them, but the search stops without one.
    unread: Vec<tokio::sync::oneshot::Receiver<String>>,
    /// The name of the copy the helper is writing.
    copying: Option<String>,
    /// What came of the last copy.
    copied: Option<String>,
    /// The digits typed for `g`.
    count: String,
    /// The pictures of the pages near the viewport.
    pictures: Pages,
    /// What is drawn over them: the selection, the ink, the stroke in progress.
    overlay: Overlay,
    /// The keys of the renders asked for and not yet back, by page, with their scale (pixels per point).
    asked: BTreeMap<usize, (PageKey, f32)>,
    /// The render of each page that failed last: it is not asked for again until its key changes.
    failed: BTreeMap<usize, PageKey>,
    /// When the tab was last seen hidden, while it is hidden (see [`FREE_HIDDEN_AFTER`]).
    hidden_since: Option<Instant>,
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
    /// The left and right edge of each character of each line of a page, in the order of `lines` (empty from a helper that
    /// sent none): what the agent's mark is cut to.
    chars: BTreeMap<usize, Vec<Vec<[f32; 2]>>>,
    /// The lines a mouse selection picked, on their page: they are the selection while they are there.
    picked: Option<(usize, Vec<usize>)>,
    /// The page and point where a press starts a mouse selection (until its release).
    pick_drag: Option<(usize, [f32; 2])>,
    /// The text a mouse drag selected in scroll mode, on its page, marked until the next press.
    text_selection: Option<(usize, highlight::Span)>,
    /// The scroll bars of the last draw.
    bars: Vec<scrollbars::Bar>,
    /// The scroll bar's thumb held by the mouse, and the cell of it that was pressed (until its release).
    bar_grab: Option<(scrollbars::Axis, u16)>,
    /// A press that drags the page, or is a click when it does not move (until its release).
    page_press: Option<panning::PagePress>,
    /// The pages whose lines were asked for and are not back yet.
    asked_lines: BTreeSet<usize>,
    /// The highlights of the open file, also kept in its sidecar.
    highlights: Vec<Highlight>,
    /// The highlights the operator removed with the last change: `u` brings them back.
    erased: Vec<Highlight>,
    /// The line the highlight cursor is on, on `cursor_page`.
    cursor: usize,
    cursor_page: usize,
    /// The line a selection started on (`V`), on `cursor_page`.
    anchor: Option<usize>,
    /// The open file's length and modified time when it was last read: a change reloads it.
    stamp: Option<(u64, Option<SystemTime>)>,
    /// When the open file is next checked for a change.
    next_check: Option<Instant>,
    /// What is drawn on the pages, saved in the notes file at every change and in the PDF when asked.
    marks: Marks,
    /// Why the notes file does not read, when it does not: it is then not written either.
    notes_error: Option<String>,
    /// Why the last save was refused: the one message that a new read of the changed file does not take away.
    refused: Option<String>,
    /// The notes file as it was read, until the helper has said which marks are in the PDF.
    noted: Option<highlight::Notes>,
    /// The shapes button: the shape a drag draws, and the menu.
    shapes: Shapes,
    /// What the button held down on a page does.
    drag: Option<marking::Drag>,
    /// The text being typed on a page.
    typing: Option<marking::Typing>,
    /// The pictures of the text boxes.
    texts: Texts,
    /// Counts the changes of the drag and of the selection: their sheets are cut again when it changed.
    live_rev: u64,
    /// The pages of the last draw.
    shown_pages: Vec<usize>,
    /// For each page of the last draw whose picture is of this reading: the page, and from which part of its height to
    /// which was on show.
    drawn_spans: Vec<(usize, f32, f32)>,
    /// Who signed the PDF, when it is signed.
    signed: Option<Signed>,
    /// When `w` was last pressed while the warning before a signed PDF is changed is up, `None` while it is not.
    confirm_signed: Option<Instant>,
    /// The notes file as this view last had it: what differs from it here is what this view changed.
    synced: highlight::Notes,
    /// The marks on their way into the PDF.
    saving: Option<Vec<Annot>>,
    /// Whether the terminal was asked to send Shift with the mouse (it keeps it for its own selection otherwise).
    shift_asked: bool,
    /// The pen: the colour and width the next stroke gets.
    pen: Pen,
    /// Whether the pen picker is open (the colours and the width, in pen mode).
    picker_open: bool,
    /// The hex digits typed for a custom colour, while one is being typed.
    hex_entry: Option<String>,
    /// The Word file on show, when the pages are a drawing of one.
    word: Option<Box<crate::word::Word>>,
    /// What the operator decided on a Word file's proposals, for the agent's next call.
    decided: Vec<String>,
    /// A line for the hint row that is not an error (the export's result).
    notice: Option<String>,
    /// Where the pen mark of the toolbar was drawn on the last draw (a click there opens the picker).
    pen_mark: Option<Rect>,
    /// Where `Save` was drawn on it, while there is something to save.
    save_mark: Option<Rect>,
    /// What is clicked besides the page and the toolbar.
    clickable: button_bar::Clickable,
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
            word: None,
            decided: Vec::new(),
            generation: 0,
            pages: Vec::new(),
            worker: None,
            error: None,
            mode: Mode::Scroll,
            zoom: 100,
            top: 0,
            zoom_rest: None,
            pan: 0,
            layout: None,
            current_page: 0,
            goto: None,
            goto_y: 0.0,
            calls: VecDeque::new(),
            found: None,
            agent_saw: None,
            proposed: Vec::new(),
            unread: Vec::new(),
            copying: None,
            copied: None,
            count: String::new(),
            pictures: Pages::default(),
            overlay: Overlay::default(),
            asked: BTreeMap::new(),
            failed: BTreeMap::new(),
            hidden_since: None,
            images_mode: ImageMode::Auto,
            caps: Caps::default(),
            hits: Vec::new(),
            body: Rect::default(),
            request: None,
            meta: String::new(),
            lines: BTreeMap::new(),
            boxes: BTreeMap::new(),
            chars: BTreeMap::new(),
            picked: None,
            pick_drag: None,
            page_press: None,
            text_selection: None,
            bars: Vec::new(),
            bar_grab: None,
            asked_lines: BTreeSet::new(),
            highlights: Vec::new(),
            erased: Vec::new(),
            cursor: 0,
            cursor_page: 0,
            anchor: None,
            stamp: None,
            next_check: None,
            marks: Marks::default(),
            notes_error: None,
            noted: None,
            refused: None,
            shapes: Shapes::default(),
            drag: None,
            typing: None,
            texts: Texts::default(),
            live_rev: 0,
            shown_pages: Vec::new(),
            drawn_spans: Vec::new(),
            signed: None,
            confirm_signed: None,
            synced: highlight::Notes::default(),
            saving: None,
            shift_asked: false,
            pen: Pen::default(),
            picker_open: false,
            hex_entry: None,
            notice: None,
            pen_mark: None,
            save_mark: None,
            clickable: button_bar::Clickable::default(),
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
        if spidair_tui::panel::side::document::is_word(path) {
            return self.open_word(path);
        }
        self.word = None;
        self.clear_document();
        self.read_document(path);
    }

    /// Lets the open document's pages go.
    fn clear_document(&mut self) {
        // A text being typed on the document that goes is kept with it.
        self.keep_typed();
        self.notice = None;
        self.synced = highlight::Notes::default();
        self.pages.clear();
        self.layout = None;
        self.top = 0;
        self.pan = 0;
        self.pictures.clear();
        self.texts.clear();
        self.marks = Marks::default();
    }

    /// Reads the document at `path` and its notes. The pages on the screen stay until the new ones are rendered, so a file
    /// that is written again while it is open does not blank the tab.
    fn read_document(&mut self, path: &Path) {
        self.generation += 1;
        self.path = Some(path.to_path_buf());
        if self.word.is_none() {
            self.title = path
                .file_name()
                .map_or_else(|| "PDF".into(), |n| n.to_string_lossy().into_owned());
        }
        self.goto = None;
        self.error = None;
        self.asked.clear();
        self.failed.clear();
        self.asked_lines.clear();
        self.lines.clear();
        self.boxes.clear();
        self.text_selection = None;
        self.chars.clear();
        self.drawn_spans.clear();
        self.picked = None;
        self.pick_drag = None;
        self.cursor = 0;
        self.cursor_page = 0;
        self.anchor = None;
        self.stamp = fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
        let notes = highlight::load(path);
        // A notes file that does not read is left as it is: writing over it would lose what is in it.
        self.notes_error = notes.as_ref().err().cloned();
        self.error.clone_from(&self.notes_error);
        let notes = notes.unwrap_or_default();
        self.highlights.clone_from(&notes.highlights);
        self.erased.clear();
        self.synced.highlights.clone_from(&notes.highlights);
        self.noted = Some(notes);
        self.texts.forget_asked();
        self.drag = None;
        self.typing = None;
        self.confirm_signed = None;
        self.saving = None;
        self.copying = None;
        self.live_rev += 1;
        let Some(helper) = helper_path() else {
            // What to do comes first: the line is cut at the column's end. An update made by 0.2.11 leaves the helper out.
            self.error = Some(format!(
                "no PDF helper: run `spidair update --to {}` (it is the program spidair-pdf next to spidair)",
                env!("CARGO_PKG_VERSION")
            ));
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
                    annots,
                    signed,
                    ..
                }) => {
                    self.pages = pages;
                    self.signed = signed;
                    self.merge_marks(annots);
                }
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
            Tag::Save(generation) if generation == self.generation => self.save_done(done.reply),
            Tag::TextBox(generation, look) if generation == self.generation => {
                let png = done.reply.ok().and_then(|r| STANDARD.decode(r.png?).ok());
                self.texts.arrived(look, png.as_deref());
            }
            // A result for a file that is no longer open.
            _ => {}
        }
    }

    /// A render of the page came back. One that was not asked for (the file was opened again since) is dropped.
    fn page_done(&mut self, key: PageKey, reply: Result<Reply, String>) {
        let Some((_, scale)) = self.asked.get(&key.page).copied().filter(|(asked, _)| *asked == key) else {
            return;
        };
        self.asked.remove(&key.page);
        let picture = match reply.map(|r| (r.ok, r.png, r.error)) {
            Ok((true, Some(png), _)) => STANDARD
                .decode(png)
                .map_err(|e| format!("the page did not decode: {e}")),
            Ok((_, _, error)) => Err(error.unwrap_or_else(|| "the page did not render".into())),
            Err(e) => Err(e),
        };
        match picture {
            Ok(bytes) => {
                self.failed.remove(&key.page);
                self.install(key, scale, bytes);
            }
            Err(e) => {
                self.failed.insert(key.page, key);
                self.error = Some(e);
            }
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
                let mut chars = Vec::new();
                let (lines, boxes): (Vec<String>, Vec<[f32; 4]>) = match geometry {
                    Some(geometry) if !geometry.is_empty() => geometry
                        .into_iter()
                        .map(|l| {
                            chars.push(l.chars);
                            (l.text, l.bbox)
                        })
                        .unzip(),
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
                self.chars.insert(page, chars);
            }
            failed => {
                self.error = Some(match failed {
                    Ok(reply) => reply.error.unwrap_or_else(|| "the page has no text".into()),
                    Err(e) => e,
                });
                // Not asked again until the file is read again: each answer draws the screen, which would ask once more.
                self.lines.insert(page, Vec::new());
            }
        }
    }

    /// The export's reply: its count is the notice, a failure is the error.
    fn export_done(&mut self, reply: Result<Reply, String>) {
        let name = self.copying.take().unwrap_or_default();
        let failed = match reply {
            Ok(Reply {
                ok: true,
                text: Some(count),
                ..
            }) => {
                self.notice = Some(format!("{count} marks and notes in {name}"));
                self.copied.clone_from(&self.notice);
                return;
            }
            Ok(reply) => reply.error.unwrap_or_else(|| "the export failed".into()),
            Err(e) => e,
        };
        self.copied = Some(format!("no copy: {failed}"));
        self.error = Some(failed);
    }

    /// Hands a rendered page to the pictures: it is shown when it is decoded, in the place of the one before it.
    fn install(&mut self, key: PageKey, scale: f32, bytes: Vec<u8>) {
        let view = self.new_view();
        self.pictures.install(key, scale, bytes, view);
    }

    /// A new image view for the page images, with the mode and capabilities the app gave the tab.
    fn new_view(&self) -> ImageView {
        let mut view = ImageView::with_caps(self.images_mode, self.caps);
        view.set_scrolling(true);
        view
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
        if now.saturating_duration_since(since) >= FREE_HIDDEN_AFTER && !self.pictures.is_empty() {
            self.pictures.clear();
            self.asked.clear();
        }
    }

    /// Scrolls the page area by `rows` (negative goes up); the render keeps the top inside the document.
    fn scroll_rows(&mut self, rows: i64) {
        let next = i64::from(self.top).saturating_add(rows).max(0);
        self.top = u32::try_from(next).unwrap_or(u32::MAX);
    }

    /// Moves the zoom by `change` in the shared level table, about the middle of the view (see [`Self::zoom_about`]).
    fn change_zoom(&mut self, change: ZoomChange) {
        self.zoom_about(change, None);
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
        self.goto_y = 0.0;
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
                annots: self.marks.on_page(page).map(|m| Annot::clone(m)).collect(),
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
        // A place asked for before the document's pages are known waits for them.
        if !self.pages.is_empty()
            && let Some(page) = self.goto.take()
            && let Some(slot) = fresh.slots.get(page)
        {
            top = slot.top + self.goto_rows(page, &fresh);
        }
        let height = u32::from(self.page_area(area).height);
        self.top = fresh.clamp_top(top, height);
        self.current_page = fresh.page_at(self.top).unwrap_or(0);
        self.sync_cursor();
        if let Some(page) = self.pages.get(self.current_page) {
            // Else steps past the page's edge pile up and the same number of steps back does nothing.
            self.pan = self.pan.min(layout::max_pan(page.w, cols, cell.0, self.zoom));
        }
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

    /// Asks for the renders the visible pages need, then for the page before and after them, so a scroll finds them ready.
    /// A page has one render in flight: a zoom that goes on asks for its last level only.
    fn request_pages(&mut self, layout: &Layout, visible: &[usize]) {
        let (Some(path), Some(_)) = (self.path.clone(), self.worker.as_ref()) else {
            return;
        };
        // Between a change of the file and the helper's answer the page sizes are the old file's: a picture asked for
        // now would be scaled for them and kept.
        if self.noted.is_some() {
            return;
        }
        let near = near_pages(visible, self.pages.len());
        let missing: Vec<usize> = near
            .iter()
            .copied()
            .filter(|page| !self.pictures.has(&self.key_for(*page, layout.cols, layout.cell)))
            .collect();
        let first = missing.iter().any(|page| visible.contains(page));
        for page in missing {
            if self.asked.contains_key(&page) || (first && !visible.contains(&page)) {
                continue;
            }
            let key = self.key_for(page, layout.cols, layout.cell);
            if self.failed.get(&page) == Some(&key) {
                continue;
            }
            let scale = layout::scale(self.pages[page].w, layout.cols, layout.cell.0, self.zoom);
            self.asked.insert(page, (key, scale));
            let w = u32::from(layout.cols) * u32::from(layout.cell.0);
            let h = layout.slots[page].rows * u32::from(layout.cell.1);
            // A window over the helper's limits (a very long page, a high zoom) is drawn smaller and stretched.
            let small = layout::render_factor(w, h);
            // The width is cut to whole pixels, so the factor is taken from that width: else the picture comes out taller
            // than the page's rows, and marks land beside the text.
            let narrow = layout::shrunk(w, small).max(1);
            #[expect(clippy::cast_possible_truncation, reason = "a factor from 0 to 1: an f32 holds it")]
            let small = (f64::from(narrow) / f64::from(w.max(1))) as f32;
            let request = Request::Render {
                path: path.clone(),
                page: u32::try_from(page).unwrap_or(0),
                scale: scale * small,
                x: layout::shrunk(key.pan, small),
                y: 0,
                w: narrow,
                h: layout::shrunk(h, small),
                annots: Vec::new(),
                marks: Vec::new(),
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
            cell,
        }
    }

    /// Draws the toolbar, the visible pages and the hint row into `area`.
    fn draw(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
        self.body = area;
        self.bars.clear();
        self.clickable.clear_hits();
        let look = toolbar::Look {
            active: self.mode,
            shape: self.shapes.tool,
            tier,
            reserve: self.right_marks_width(),
        };
        let row = Rect::new(area.x, area.y, area.width, 1.min(area.height));
        self.hits = toolbar::render(row, buf, theme, look);
        self.draw_right_marks(area, buf, theme, tier);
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
        let page_area = self.page_area(area);
        if page_area.height == 0 {
            return;
        }
        let layout = self.lay_out(area);
        if self.mode == Mode::Highlight {
            let page = self.current_page;
            self.request_lines(page);
        }
        self.draw_pages(page_area, buf, theme, &layout);
        // In scroll mode a drag from text selects it: the lines of the pages on show are needed before the press.
        if self.mode == Mode::Scroll {
            for page in self.shown_pages.clone() {
                self.request_lines(page);
            }
        }
        self.draw_bars(buf, theme, tier);
        self.draw_buttons(area, buf, theme);
        if let Some(buttons) = self.quote_buttons_area(page_area, &layout) {
            let sixel = plan(self.images_mode, self.caps) == Plan::Sixel;
            let buttons = if sixel {
                buf.set_string(area.x, hint_row, " ".repeat(usize::from(area.width)), Style::default());
                Rect::new(area.x, hint_row, buttons.width, 1)
            } else {
                buttons
            };
            self.draw_quote_buttons(buttons, buf, theme);
        }
        self.note_change_drawn(Instant::now());
        if self.picker_rect(page_area).is_some() {
            self.draw_picker(page_area, buf, theme, tier);
        }
        if let Some(menu) = self.menu_area(page_area) {
            self.shapes.draw_menu(menu, buf, theme, tier, &self.pen);
        }
        if let Some(warning) = self.warning_area(page_area) {
            self.draw_warning(warning, buf, theme, tier);
        }
    }

    /// Draws the visible pages with what is drawn on them. The picker, the menu and a text being typed lie over the page, and a
    /// kitty or sixel picture is drawn over the cells, so the pictures leave their cells out.
    fn draw_pages(&mut self, page_area: Rect, buf: &mut Buffer, theme: &Theme, layout: &Layout) {
        let shown = layout.visible(self.top, u32::from(page_area.height));
        let visible: Vec<usize> = shown.iter().map(|s| s.page).collect();
        #[cfg(test)]
        self.install_test_picture(&near_pages(&visible, self.pages.len()), layout);
        self.request_pages(layout, &visible);
        let near = near_pages(&visible, self.pages.len());
        self.pictures.keep(&visible, &near);
        self.overlay.keep(&visible);
        self.shown_pages.clone_from(&visible);
        self.drawn_spans.clear();
        let mut holes: Vec<Rect> = self.picker_rect(page_area).into_iter().collect();
        holes.extend(self.menu_area(page_area));
        holes.extend(self.warning_area(page_area));
        let plan = plan(self.images_mode, self.caps);
        if plan != Plan::Sixel {
            holes.extend(self.quote_buttons_area(page_area, layout));
        }
        let mut spots = Vec::with_capacity(shown.len());
        for s in &shown {
            let spot = spot_of(s, page_area, if plan == Plan::Sixel { &holes } else { &[] });
            if spot.area.is_empty() {
                continue;
            }
            self.request_texts(s.page);
            self.set_sheets(s.page, layout);
            let texts = self.cell_texts(s.page, spot);
            holes.extend(texts.iter().map(|(area, _)| *area));
            if plan == Plan::Sixel {
                self.pictures.lay_over(s.page, self.overlay.flat(s.page, spot).as_ref());
            }
            let key = self.key_for(s.page, layout.cols, layout.cell);
            let scale = layout::scale(self.pages[s.page].w, layout.cols, layout.cell.0, self.zoom);
            if !self.pictures.draw(&key, scale, spot, &holes, buf) {
                let width = usize::from(spot.area.width);
                let why = self.no_picture_text(s.page, &key);
                buf.set_stringn(spot.area.x, spot.area.y, why, width, theme.fg(Token::Dim));
            }
            if self.pictures.shows(&key) {
                #[expect(clippy::cast_precision_loss, reason = "a page's height in rows is small")]
                let [rows, top, bottom] =
                    [layout.slots[s.page].rows.max(1), spot.offset, s.offset + s.rows].map(|row| row as f32);
                self.drawn_spans.push((s.page, top / rows, bottom / rows));
            }
            if plan == Plan::HalfBlock {
                self.overlay.blend(s.page, spot, buf, self.caps);
            }
            for (area, mark) in &texts {
                self.draw_cell_text(*area, mark, buf);
            }
            spots.push((s.page, spot));
        }
        for page in near.into_iter().filter(|page| !visible.contains(page)) {
            self.pictures.decode_ahead(page, page_area);
        }
        if plan == Plan::Kitty {
            self.overlay.show(&spots, page_area, &holes, layout.cell);
        }
    }

    /// What stands where a page has no picture yet.
    fn no_picture_text(&self, page: usize, key: &PageKey) -> &'static str {
        if self.failed.get(&page) == Some(key) {
            "this page cannot be drawn"
        } else {
            "rendering…"
        }
    }

    /// Cuts the sheets of `page`: the selected lines, its ink, the stroke being drawn. Unchanged ones are kept.
    fn set_sheets(&mut self, page: usize, layout: &Layout) {
        let size = self.pages[page].w;
        let place = Place {
            scale: layout::scale(size, layout.cols, layout.cell.0, self.zoom),
            pan: layout::pixels(self.key_for(page, layout.cols, layout.cell).pan),
            cols: layout.cols,
            rows: layout.slots[page].rows,
            cell: layout.cell,
        };
        if self.highlights.iter().any(|h| h.page == page) {
            self.request_lines(page);
        }
        let marks = self.page_marks(page);
        self.overlay.set(page, Level::Marks, place, marks_revision(&marks), || {
            marks
                .iter()
                .flat_map(|&(bbox, colour, agent)| {
                    let line = agent.then(|| paint::underline(bbox, colour)).flatten();
                    paint::mark_in(bbox, colour).into_iter().chain(line)
                })
                .collect()
        });
        let still = self.still_rev();
        if !self.overlay.has(page, Level::Ink, place, still) {
            let figures = self.still_figures(page);
            self.overlay.set(page, Level::Ink, place, still, || figures);
        }
        if !self.overlay.has(page, Level::Live, place, self.live_rev) {
            let (live, handles) = (self.live_figures(page), self.handle_figures(page));
            self.overlay.set(page, Level::Live, place, self.live_rev, || live);
            self.overlay.set(page, Level::Handles, place, self.live_rev, || handles);
        }
    }

    /// Whether any drawn page is still waiting for its picture to decode (the screen must draw again).
    fn decoding(&self) -> bool {
        self.pictures.waiting()
    }
}

impl PdfView {
    /// Switches the mode; a selection made in the old mode is dropped.
    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.anchor = None;
        self.picked = None;
        self.pick_drag = None;
        self.page_press = None;
        self.drag = None;
        self.keep_typed();
        self.shapes.close();
        self.confirm_signed = None;
        self.text_selection = None;
        if mode != Mode::Scroll {
            self.marks.select(None);
        }
        self.live_rev += 1;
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

    /// The box `bbox` of `line` of `page` cut to the part of `span` on it; whole where the characters' places are not known.
    fn cut_to(&self, mut bbox: [f32; 4], page: usize, line: usize, span: highlight::Span) -> [f32; 4] {
        let chars = self.chars.get(&page).and_then(|lines| lines.get(line));
        let edge = |at: usize| chars.and_then(|chars| chars.get(at));
        if line == span.first {
            bbox[0] = edge(span.start).map_or(bbox[0], |c| c[0]);
        }
        if line == span.last {
            // A span that ends before the line's first character takes none of it.
            bbox[2] = match span.end.checked_sub(1) {
                Some(at) => edge(at).map_or(bbox[2], |c| c[1]),
                None => bbox[0],
            };
        }
        bbox
    }

    /// Where the quoted words of `h` lie in its lines, `None` when they are not there or the lines have not come.
    fn words_of(&self, h: &Highlight) -> Option<highlight::Span> {
        let lines = self.page_lines(h.page).get(*h.lines.first()?..=*h.lines.last()?)?;
        let span = highlight::find_span(lines, &h.quote, 0)?;
        let from = h.lines[0];
        Some(highlight::Span {
            first: span.first + from,
            last: span.last + from,
            ..span
        })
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
            by: None,
            color: None,
        })
    }

    /// The boxes of the kept highlights and of the selected lines on `page`, each with its colour and whether the agent
    /// made it: the sheet over the page's picture draws them.
    fn page_marks(&self, page: usize) -> Vec<([f32; 4], [u8; 3], bool)> {
        let boxes = self.boxes.get(&page).map_or(&[][..], Vec::as_slice);
        let kept = self.highlights.iter().filter(|h| h.page == page);
        let mut marks: Vec<_> = kept
            .flat_map(|h| {
                let look = (h.colour(), h.by_agent());
                // The agent's mark is on its words; the operator's is on the lines he picked.
                let words = h.by_agent().then(|| self.words_of(h)).flatten();
                h.lines.iter().filter_map(move |&line| {
                    let bbox = *boxes.get(line)?;
                    let bbox = words.map_or(bbox, |span| self.cut_to(bbox, page, line, span));
                    Some((bbox, look.0, look.1))
                })
            })
            .collect();
        for quote in &self.proposed {
            if let Some((at, first, last)) = self.proposed_spot(quote)
                && at == page
            {
                let orange = [255, 150, 40];
                marks.extend((first..=last).filter_map(|line| boxes.get(line).map(|&b| (b, orange, false))));
            }
        }
        if let Some((selected, lines)) = self.selection()
            && selected == page
        {
            let yellow = highlight::OPERATOR_COLOUR;
            marks.extend(
                lines
                    .iter()
                    .filter_map(|&line| boxes.get(line).map(|&b| (b, yellow, false))),
            );
        }
        let selected = self.selection_boxes(page).into_iter();
        marks.extend(selected.map(|b| (b, highlight::OPERATOR_COLOUR, false)));
        marks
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
        self.shown()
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

    /// Delete (`d`): the highlights that hold a selected line go.
    fn act_remove(&mut self) {
        let Some((page, lines)) = self.selection() else {
            return self.no_selection();
        };
        self.remove_highlights(|h| h.page == page && h.lines.iter().any(|line| lines.contains(line)));
        self.anchor = None;
        self.picked = None;
    }

    /// Removes the highlights `gone` accepts and keeps them for `u`.
    fn remove_highlights(&mut self, gone: impl Fn(&Highlight) -> bool) {
        let (removed, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.highlights).into_iter().partition(gone);
        self.highlights = kept;
        if !removed.is_empty() {
            self.live_rev += 1;
            self.save_notes();
            self.erased = removed;
        }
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

    /// Finds the page's highlights again by their quotes after the page's text arrived.
    fn reanchor_page(&mut self, page: usize, lines: &[String]) {
        for h in self.highlights.iter_mut().filter(|h| h.page == page) {
            let was = h.lines.first().copied().unwrap_or(0);
            if let Some((first, last)) = highlight::reanchor(lines, &h.quote, was) {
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
        if let Some(hint) = self.word_hint() {
            return hint;
        }
        if let Some(hint) = self.marking_hint() {
            return hint;
        }
        match self.mode {
            Mode::Pen if self.hex_entry.is_some() => {
                "type six hex digits · enter sets the colour · backspace undoes a digit".into()
            }
            Mode::Pen if self.picker_open => "1-8 colour · +/- width · x custom colour · c close the picker".into(),
            Mode::Pen => {
                "drag to draw · shift straight · 1-8 colour · +/- width · c picker · u undo · w save in PDF".into()
            }
            Mode::Shapes => self.shapes_hint(),
            Mode::Erase => "drag over a mark to erase it · u undo · w save in PDF · s scroll".into(),
            Mode::Highlight => self.highlight_hint(),
            // Save has its place on the toolbar; in a column too narrow for it this row names its key.
            Mode::Scroll if self.marks.unsaved() > 0 && self.save_mark.is_none() => {
                format!("w save your marks in the PDF · {HINT}")
            }
            Mode::Scroll => HINT.to_owned(),
        }
    }

    /// The key line of the highlight mode: its keys, or the selection's references and what the keys do with it.
    fn highlight_hint(&self) -> String {
        match self.selection() {
            Some((page, lines)) => format!(
                "{} · a ask · n note · y copy · d delete · V clear",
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
        // A Word file saved by the operator is drawn again; the drawn copy is not watched.
        if let Some(word) = &mut self.word {
            let changed =
                !word.drawing() && crate::word::stamp_of(&word.file).is_some_and(|new| Some(new) != word.stamp);
            if changed {
                word.draw();
            }
            return false;
        }
        let Some(path) = self.path.clone() else {
            return false;
        };
        let Some(stamp) = fs::metadata(&path).ok().map(|m| (m.len(), m.modified().ok())) else {
            return false;
        };
        // The save that is on its way changes the file too: its reply takes the new stamp.
        // A drag or a text being typed is finished first.
        let busy = self.saving.is_some() || self.drag.is_some() || self.typing.is_some();
        // A file that was not there when it was read has no stamp: it is there now.
        if busy || self.stamp.is_some_and(|old| old == stamp) {
            return false;
        }
        // Why a save was refused (the file changed, say) stays until the next key. Any other message is of the file as it
        // was: a half written file that does not read, above all.
        let said = self.error.take().filter(|e| self.refused.as_ref() == Some(e));
        self.read_document(&path);
        self.error = said.or_else(|| self.error.take());
        true
    }
}

impl PdfView {
    /// The scale (pixels per point) of `page` at the current zoom and column, `None` when the page or the layout is not
    /// there yet.
    fn page_scale(&self, page: usize) -> Option<f32> {
        let layout = self.layout.as_ref()?;
        let size = self.pages.get(page)?;
        let scale = layout::scale(size.w, layout.cols, layout.cell.0, self.zoom);
        (scale > 0.0).then_some(scale)
    }

    /// The page and its point (in page points from the top-left corner) under the pointer in the cell `column`, `row` of the
    /// last draw, `None` outside the page area: the pointer's own position on a terminal that reports pixels, the middle of
    /// the cell on another.
    fn doc_point(&self, column: u16, row: u16) -> Option<(usize, [f32; 2])> {
        let middle = (f32::from(column) + 0.5, f32::from(row) + 0.5);
        self.doc_point_at((column, row), take_mouse_cells(column, row).unwrap_or(middle))
    }

    /// [`Self::doc_point`] at the middle of the cell, for a question about a press that is not handled yet.
    fn peek_point(&self, column: u16, row: u16) -> Option<(usize, [f32; 2])> {
        self.doc_point_at((column, row), (f32::from(column) + 0.5, f32::from(row) + 0.5))
    }

    /// [`Self::doc_point`] for the pointer at the fractional cell `at`, inside the cell `column`, `row`.
    fn doc_point_at(&self, (column, row): (u16, u16), at: (f32, f32)) -> Option<(usize, [f32; 2])> {
        let area = self.page_area(self.body);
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
        let x_px = (at.0 - f32::from(area.x)) * f32::from(cell_w) + layout::pixels(pan);
        // Whole rows of the page down to the cell's, then the part of a row inside it.
        let row_in_page = f32::from(u16::try_from(row_doc - slot.top).unwrap_or(u16::MAX));
        let y_px = (row_in_page + (at.1 - f32::from(row)).clamp(0.0, 1.0)) * f32::from(cell_h);
        Some((page, [x_px / scale, y_px / scale]))
    }

    /// The keys of the pen picker, while it is open or a custom colour is typed. `Some` when the picker takes the key.
    fn picker_key(&mut self, key: KeyEvent) -> Option<bool> {
        if !matches!(self.mode, Mode::Pen | Mode::Shapes) {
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

    /// The words at the right end of the toolbar row: `Save` while a mark is not in the PDF, and the pen (a dot in its colour
    /// and its width).
    fn right_marks(&self, tier: IconMode) -> [String; 2] {
        let dot = match tier {
            IconMode::Ascii => "o",
            _ => "●",
        };
        let save = if self.marks.unsaved() > 0 { " Save " } else { "" };
        [save.to_owned(), format!("{dot} {} px ", self.pen.width_px)]
    }

    /// The cells those words take, with one before them.
    fn right_marks_width(&self) -> u16 {
        let words = self.right_marks(IconMode::Unicode);
        let width: usize = words.iter().map(|w| UnicodeWidthStr::width(w.as_str())).sum();
        u16::try_from(width + 1).unwrap_or(0)
    }

    /// Draws them where the toolbar's segments leave room, the pen mark first. Their cells are remembered for a click: on the
    /// pen mark it opens the picker, on Save it saves.
    fn draw_right_marks(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
        self.pen_mark = None;
        self.save_mark = None;
        if area.height == 0 {
            return;
        }
        let [save, pen] = self.right_marks(tier);
        let toolbar_end = self.hits.iter().map(|h| h.area.right()).max().unwrap_or(area.x) + 1;
        let [r, g, b] = self.pen.rgb();
        let mut right = area.right();
        let mut put = |text: &str, style: Style| -> Option<Rect> {
            let width = u16::try_from(UnicodeWidthStr::width(text)).ok().filter(|w| *w > 0)?;
            let x = right.checked_sub(width).filter(|x| *x >= toolbar_end)?;
            buf.set_stringn(x, area.y, text, usize::from(width), style);
            right = x;
            Some(Rect::new(x, area.y, width, 1))
        };
        // Work that is not in the PDF yet is worth more than the pen's look when there is no room for both.
        let save_style = theme.fg(Token::Warning).add_modifier(Modifier::UNDERLINED);
        self.save_mark = put(&save, save_style);
        self.pen_mark = put(&pen, Style::default().fg(Color::Rgb(r, g, b)));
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
    fn draw_picker(&self, page_area: Rect, buf: &mut Buffer, theme: &Theme, tier: IconMode) {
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
            IconMode::Ascii => {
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
}

#[cfg(test)]
impl PdfView {
    /// Opens a document of `pages` letter pages without a helper, for the app-level tests: each page draws `picture`
    /// (a PNG) at the first draw that shows it, as a helper's render would.
    pub(crate) fn open_test_document(&mut self, path: &Path, pages: usize, picture: Vec<u8>) {
        self.path = Some(path.to_path_buf());
        self.pages = vec![PageSize { w: 612.0, h: 792.0 }; pages];
        self.test_picture = Some(picture);
        // A file that is there is as it was read: the live reload would read it again with no helper.
        self.stamp = fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
    }

    /// Gives `page` its text lines and their boxes, as a helper's reply would (no helper runs in the app-level tests).
    pub(crate) fn set_test_lines(&mut self, page: usize, lines: &[(&str, [f32; 4])]) {
        self.lines
            .insert(page, lines.iter().map(|(text, _)| (*text).to_owned()).collect());
        self.boxes.insert(page, lines.iter().map(|(_, bbox)| *bbox).collect());
    }

    /// The page on show, from 0.
    pub(crate) fn test_page(&self) -> usize {
        self.current_page
    }

    /// Puts the test picture on the pages the frame shows, for the key the frame draws them at.
    fn install_test_picture(&mut self, visible: &[usize], layout: &Layout) {
        let Some(picture) = self.test_picture.clone() else {
            return;
        };
        for &page in visible {
            let key = self.key_for(page, layout.cols, layout.cell);
            if !self.pictures.has(&key) {
                let scale = layout::scale(self.pages[page].w, layout.cols, layout.cell.0, self.zoom);
                self.install(key, scale, picture.clone());
            }
        }
    }
}

/// The pages of `visible` and the one before and after them, in a document of `count`.
fn near_pages(visible: &[usize], count: usize) -> Vec<usize> {
    let (Some(&first), Some(&last)) = (visible.first(), visible.last()) else {
        return Vec::new();
    };
    (first.saturating_sub(1)..=(last + 1).min(count.saturating_sub(1))).collect()
}

/// Where the shown part of a page goes in `page_area`. A sixel picture is not cut around `holes` (there it starts below them).
fn spot_of(shown: &layout::Shown, page_area: Rect, holes: &[Rect]) -> Spot {
    let screen_row = u16::try_from(shown.screen_row).unwrap_or(u16::MAX);
    let rows = u16::try_from(shown.rows).unwrap_or(0);
    let top = page_area.y.saturating_add(screen_row);
    let covered = holes
        .iter()
        .map(|hole| hole.bottom().saturating_sub(top))
        .max()
        .unwrap_or(0)
        .min(rows);
    Spot {
        area: Rect::new(page_area.x, top + covered, page_area.width, rows - covered),
        offset: shown.offset + u32::from(covered),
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
fn marks_revision(marks: &[([f32; 4], [u8; 3], bool)]) -> u64 {
    marks.iter().fold(marks.len() as u64, |hash, (bbox, colour, agent)| {
        let parts = bbox.iter().map(|v| u64::from(v.to_bits()));
        let look = colour.iter().map(|&c| u64::from(c)).chain([u64::from(*agent)]);
        parts
            .chain(look)
            .fold(hash, |hash, v| hash.wrapping_mul(31).wrapping_add(v))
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
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf") || e.eq_ignore_ascii_case("docx"))
    }

    fn open_file(&mut self, path: &Path) {
        self.open_path(path);
    }

    fn open_document(&self) -> Option<&Path> {
        self.shown()
    }

    fn show_source_line(&mut self, file: &Path, line: u32) -> bool {
        let Some((pdf, dir)) = self.path.as_deref().and_then(|pdf| Some((pdf, pdf.parent()?))) else {
            return false;
        };
        let found = synctex::sidecar_path(pdf).and_then(|gz| synctex::place_of(&gz, dir, file, line));
        let Some((page, at)) = found else {
            return false;
        };
        self.go(page, at[1] - 10.0);
        true
    }

    fn show_proposals(&mut self, proposed: &[(PathBuf, String)]) {
        self.show_proposed(proposed);
    }

    fn agent_call(
        &mut self,
        call: spidair_tui::panel::side::document::DocCall,
    ) -> Option<spidair_tui::panel::side::document::DocCall> {
        self.take_call(call);
        None
    }

    fn set_image_caps(&mut self, mode: ImageMode, caps: Caps) {
        if mode != self.images_mode || caps != self.caps {
            self.images_mode = mode;
            self.caps = caps;
            self.pictures.clear();
        }
    }

    fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        // Everything new goes up before anything old comes down: no moment between two escapes lacks the page or its ink.
        let (mut out, pages_down) = self.pictures.take_writes();
        let (tiles_up, tiles_down) = self.overlay.take_writes();
        for part in [tiles_up, pages_down, tiles_down] {
            out.extend(part);
        }
        out.extend_from_slice(self.ask_for_shift());
        (!out.is_empty()).then_some(out)
    }

    fn shows_picture(&self) -> bool {
        self.pictures.on_terminal() || self.overlay.on_terminal()
    }

    fn take_full_repaint(&mut self) -> bool {
        self.pictures.take_full_repaint()
    }

    fn on_paste(&mut self, text: &str) -> bool {
        self.type_text(text);
        self.typing.is_some()
    }

    fn takes_esc(&self) -> bool {
        self.esc_closes()
    }

    fn modal(&self) -> bool {
        self.typing.is_some() || self.clickable.page_entry.is_some()
    }

    fn lost_focus(&mut self) {
        // The keys are elsewhere now: a menu that waits for one closes, and typed text is kept.
        self.shapes.close();
        self.clickable.page_entry = None;
        self.keep_typed();
    }

    fn hide_images(&mut self) {
        self.pictures.hide();
        self.overlay.hide();
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        let mut changed = false;
        // The app takes one request a tick: the next reply waits until the request before it is taken.
        while self.request.is_none()
            && let Some(done) = self.worker.as_ref().and_then(Worker::try_next)
        {
            self.finish(done);
            changed = true;
        }
        if changed {
            self.serve_calls();
        }
        // A click on another tab does not take the focus from the view: what was typed is kept all the same.
        if !shown {
            self.keep_typed();
        }
        changed |= self.drain_word();
        changed |= self.check_file(now);
        self.free_when_hidden(now, shown);
        changed || (shown && self.decoding())
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        // A reply the helper has not sent is polled for too: nothing else wakes the screen for it.
        let office = self.word.as_ref().is_some_and(|word| word.drawing());
        let busy = office || self.worker.as_ref().is_some_and(Worker::busy);
        // An agent's call waits for the helper whether the tab is shown or not.
        let waits = busy && !self.calls.is_empty();
        let decoding = ((shown && (self.decoding() || busy)) || waits || office).then(|| now + REDRAW);
        let freed = (!shown && !self.pictures.is_empty())
            .then(|| (self.hidden_since.unwrap_or(now) + FREE_HIDDEN_AFTER).max(now));
        [decoding, freed].into_iter().flatten().min()
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.forget_messages();
        if self.entry_key(key) {
            return true;
        }
        if self.shapes.is_open() && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            self.menu_key(key);
            return true;
        }
        if self.word_key(key, Instant::now()) {
            return true;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            if let Some(change) = zoom::from_key(key) {
                self.change_zoom(change);
                return true;
            }
            let back = !key.modifiers.contains(KeyModifiers::SHIFT);
            match key.code {
                KeyCode::Char('z' | 'Z') if key.modifiers.contains(KeyModifiers::CONTROL) => self.undo(back),
                KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => self.undo(false),
                _ => return false,
            }
            return true;
        }
        if key.code == KeyCode::Esc && self.esc_drops() {
            return true;
        }
        if let Some(taken) = self.selected_key(key) {
            return taken;
        }
        if let Some(taken) = self.picker_key(key) {
            return taken;
        }
        if let Some(change) = zoom::from_key(key) {
            self.change_zoom(change);
            return true;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page_rows = i64::from(self.page_area(self.body).height.saturating_sub(1)).max(1);
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() && self.count.len() < MAX_COUNT_DIGITS => {
                self.count.push(c);
                return true;
            }
            KeyCode::Char('g') => {
                if self.count.is_empty() {
                    self.clickable.page_entry = Some(String::new());
                } else {
                    self.take_goto();
                }
                return true;
            }
            KeyCode::Char(c) => {
                self.count.clear();
                return self.on_char(c);
            }
            KeyCode::Delete | KeyCode::Backspace if self.mode == Mode::Highlight => self.act_remove(),
            KeyCode::Down => self.step(1),
            KeyCode::Up => self.step(-1),
            KeyCode::PageDown => self.scroll_rows(page_rows),
            KeyCode::PageUp => self.scroll_rows(-page_rows),
            KeyCode::Left if shift => self.pan_step(true),
            KeyCode::Right if shift => self.pan_step(false),
            KeyCode::Enter => self.send_page(),
            KeyCode::Tab => return self.select_next(true),
            KeyCode::BackTab => return self.select_next(false),
            _ => return false,
        }
        self.count.clear();
        true
    }

    fn grabs_press(&self, ev: MouseEvent, area: Rect) -> bool {
        if ev.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        // The toolbar row (its segments, the pen mark and Save), and the page area while a press there draws or takes a mark: a
        // press there is the view's, and its moves and release come to the view too (see `on_mouse`).
        let toolbar = Rect::new(area.x, area.y, area.width, 1.min(area.height));
        let page_area = self.page_area(area);
        cell_in(toolbar, ev.column, ev.row)
            || self.button_at(ev.column, ev.row).is_some()
            || self
                .clickable
                .quote
                .is_some_and(|b| b.iter().any(|&b| cell_in(b, ev.column, ev.row)))
            || self.bar_at(ev.column, ev.row).is_some()
            || self.marking_grabs(ev, page_area)
            || (cell_in(page_area, ev.column, ev.row) && self.page_grabs_press(ev))
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        if let Some(change) = zoom::from_wheel(ev) {
            let middle = (f32::from(ev.column) + 0.5, f32::from(ev.row) + 0.5);
            self.zoom_about(change, Some(take_mouse_cells(ev.column, ev.row).unwrap_or(middle)));
            return true;
        }
        // Shift with the wheel goes sideways; some terminals send it as a sideways wheel already.
        let sideways = ev.modifiers.contains(KeyModifiers::SHIFT);
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.forget_messages();
                self.left_press(ev)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((page, start)) = self.pick_drag {
                    self.pick_drag_to(page, start, ev.column, ev.row);
                    return true;
                }
                self.drag_bar(ev) || self.drag_page(ev) || self.drag_to(ev)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.bar_grab.take().is_some() || self.release_page(ev) {
                    let _ = take_mouse_cells(ev.column, ev.row);
                    return true;
                }
                // The release's pixel position is taken too: the next press in this cell would get it.
                let _ = take_mouse_cells(ev.column, ev.row);
                self.pick_drag.take().is_some() || self.release()
            }
            MouseEventKind::ScrollUp if sideways => {
                self.pan_step(true);
                true
            }
            MouseEventKind::ScrollDown if sideways => {
                self.pan_step(false);
                true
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
    /// The next key or press takes the last message off the hint row. Why no page is there stays.
    fn forget_messages(&mut self) {
        self.notice = None;
        if !self.pages.is_empty() {
            self.error = None;
        }
    }

    /// A key while text or a page number is being typed; false with neither.
    fn entry_key(&mut self, key: KeyEvent) -> bool {
        if self.typing.is_some() {
            self.typing_key(key);
        } else if self.clickable.page_entry.is_some() {
            self.page_entry_key(key);
        } else {
            return false;
        }
        true
    }

    /// `esc`: the marked text, the warning of a signed file or the picker goes; false with none of them.
    fn esc_drops(&mut self) -> bool {
        if self.text_selection.take().is_some() || self.confirm_signed.take().is_some() {
            return true;
        }
        let picking = std::mem::take(&mut self.picker_open);
        if picking {
            self.hex_entry = None;
        }
        picking
    }

    /// A press of the left button: the open menu first, then the toolbar, then the page.
    fn left_press(&mut self, ev: MouseEvent) -> bool {
        // A release that was lost leaves no page and no thumb held.
        self.page_press = None;
        self.bar_grab = None;
        if let Some(key) = self.button_at(ev.column, ev.row) {
            self.on_key(key);
            return true;
        }
        if self.press_quote_button(ev.column, ev.row) {
            return true;
        }
        self.text_selection = None;
        let at = |rect: Option<Rect>| rect.is_some_and(|rect| cell_in(rect, ev.column, ev.row));
        let segment = self.hits.iter().find(|h| at(Some(h.area))).map(|h| h.mode);
        if self.shapes.is_open() && segment != Some(Mode::Shapes) {
            self.press_with_menu(ev.column, ev.row);
            return true;
        }
        if self.press_bar(ev) {
            return true;
        }
        if at(self.save_mark) {
            // While the warning is up only `w` answers it: the second press of a double click would not have read it.
            if self.confirm_signed.is_none() {
                self.save_in_pdf();
            }
            return true;
        }
        if at(self.pen_mark) {
            let open = self.picker_open;
            self.set_mode(Mode::Pen);
            self.picker_open = !open;
            return true;
        }
        if at(self.picker_rect(self.page_area(self.body))) {
            return true;
        }
        match segment {
            Some(Mode::Shapes) => self.toggle_shapes(),
            Some(mode) => self.set_mode(mode),
            None => return self.press_on_page(ev),
        }
        true
    }

    /// A press on a page: a text selection in highlight mode, else what [`marking`] makes of it.
    fn press_on_page(&mut self, ev: MouseEvent) -> bool {
        if self.mode != Mode::Highlight {
            let on_page = self.peek_point(ev.column, ev.row).is_some();
            let taken = self.press(ev);
            // In scroll mode a press that takes no mark holds the page: a drag moves it, a click asks for its source.
            if self.mode == Mode::Scroll && self.drag.is_none() && on_page {
                self.hold_page(ev, !taken);
                return true;
            }
            return taken;
        }
        let Some((page, point)) = self.doc_point(ev.column, ev.row) else {
            return false;
        };
        if self.boxes.get(&page).is_none_or(Vec::is_empty) {
            return false;
        }
        self.pick_drag = Some((page, point));
        self.picked = Some((page, self.lines_where(page, |bbox| box_meets(bbox, point, point))));
        true
    }

    /// The escape that asks the terminal to send Shift with the mouse while a drag draws (XTSHIFTESCAPE), once per change: a
    /// terminal keeps Shift for its own text selection otherwise.
    fn ask_for_shift(&mut self) -> &'static [u8] {
        let wanted = self.mode != Mode::Highlight && (self.mode != Mode::Scroll || self.marks.selected().is_some());
        if wanted == self.shift_asked {
            return b"";
        }
        self.shift_asked = wanted;
        if wanted { b"\x1b[>1s" } else { b"\x1b[>0s" }
    }

    /// Whether a press on the page area starts a drag of the view's: in scroll mode the page moves, in highlight mode a
    /// text selection starts, when the page has text boxes (the helper sent them).
    fn page_grabs_press(&self, ev: MouseEvent) -> bool {
        let Some((page, _)) = self.peek_point(ev.column, ev.row) else {
            return false;
        };
        match self.mode {
            Mode::Scroll => true,
            Mode::Highlight => self.boxes.get(&page).is_some_and(|b| !b.is_empty()),
            _ => false,
        }
    }

    /// Asks the app for the source line `SyncTeX` places at the cell; false when the PDF has none there.
    fn ask_source(&mut self, column: u16, row: u16) -> bool {
        let Some((page, at)) = self.doc_point(column, row) else {
            return false;
        };
        let Some((pdf, dir)) = self.path.as_deref().and_then(|pdf| Some((pdf, pdf.parent()?))) else {
            return false;
        };
        let found = synctex::sidecar_path(pdf).and_then(|gz| synctex::source_at(&gz, dir, page, at));
        let Some((file, line)) = found.filter(|(file, _)| file.is_file()) else {
            return false;
        };
        let root_dir = dir.to_path_buf();
        self.request = Some(ViewRequest::ShowSource { root_dir, file, line });
        true
    }

    /// The key a letter does in the tab (after the count was taken): the modes, zoom, the actions.
    fn on_char(&mut self, c: char) -> bool {
        // `a` asks about the selected lines in highlight mode; without a selection it is the shapes key it is everywhere else.
        let asks = c == 'a' && self.mode == Mode::Highlight && self.selection().is_some();
        // The capital of a mode key is that mode too, but not `U` or `V`, which have their own meaning.
        match Mode::from_key(c).filter(|_| !asks) {
            Some(Mode::Shapes) => {
                self.toggle_shapes();
                return true;
            }
            Some(mode) => {
                self.set_mode(mode);
                return true;
            }
            None => {}
        }
        match c {
            'c' | 'y' if self.mode == Mode::Scroll && self.text_selection.is_some() => {
                return self.quote_selection(c == 'y');
            }
            ',' => self.turn_page(false),
            '.' => self.turn_page(true),
            'j' => self.step(1),
            'k' => self.step(-1),
            'V' if self.mode == Mode::Highlight => self.toggle_anchor(),
            'a' if self.mode == Mode::Highlight => self.act_ask(),
            'n' if self.mode == Mode::Highlight => self.act_note(),
            'y' if self.mode == Mode::Highlight => self.act_copy(),
            'd' if self.mode == Mode::Highlight => self.act_remove(),
            'G' => self.goto = Some(self.pages.len().saturating_sub(1)),
            't' => self.page_text(),
            'o' => self.open_system(),
            'f' if self.mode == Mode::Shapes => self.shapes.filled = !self.shapes.filled,
            'c' if self.mode == Mode::Pen => self.picker_open = !self.picker_open,
            'u' => self.undo(true),
            'U' => self.undo(false),
            'w' => self.save_in_pdf(),
            'x' => self.export(),
            _ => return false,
        }
        true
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
    fn g_alone_takes_a_page_number_and_enter_alone_goes_to_the_first_page() {
        let mut view = with_pages(3);
        assert!(view.on_key(typed('g')));
        assert_eq!(view.goto, None);
        assert!(view.on_key(key(KeyCode::Enter)));
        assert_eq!(view.goto, Some(0));
    }

    #[test]
    fn zoom_uses_the_shared_levels_and_before_the_first_draw_starts_at_the_left_edge() {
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
            total - u32::from(view.page_area(view.body).height),
            "the last row of the document is at the bottom of the page area"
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
        let page = view.key_for(0, 80, (10, 20));
        view.install(page, 1.0, b"x".to_vec());
        view.tick_shown(t0, false);
        view.tick_shown(t0 + Duration::from_mins(9), false);
        assert!(!view.pictures.is_empty(), "hidden for nine minutes: the page stays");
        assert_eq!(view.deadline_shown(t0, false), Some(t0 + Duration::from_mins(10)));
        view.tick_shown(t0 + Duration::from_mins(10), false);
        assert!(view.pictures.is_empty(), "hidden for ten minutes: the page is freed");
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
        assert!(view.on_key(typed('y')));
        assert_eq!(view.take_request(), None, "no selection, nothing is copied");
        assert!(view.error().is_some_and(|e| e.contains("select lines first")));
        assert!(view.on_key(typed('V')) && view.on_key(typed('j')) && view.on_key(typed('y')));
        assert_eq!(view.take_request(), Some(ViewRequest::CopyText("alpha beta".into())));
    }

    #[test]
    fn a_without_a_selection_is_the_shapes_key_in_highlight_mode_too() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["alpha", "beta"]);
        assert!(view.on_key(typed('a')));
        assert_eq!(view.take_request(), None);
        assert_eq!(view.mode(), Mode::Shapes);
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
    fn d_removes_the_highlights_of_the_selected_lines_and_u_brings_them_back() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = highlighting(dir.path(), &["alpha", "beta", "gamma"]);
        // A note on the first line and one on the second: only the selected line's goes.
        assert!(view.on_key(typed('V')) && view.on_key(typed('n')));
        assert!(view.on_key(typed('j')) && view.on_key(typed('V')) && view.on_key(typed('n')));
        let first = view.highlights[0].clone();
        let second = view.highlights[1].clone();
        assert!(view.on_key(typed('V')));
        let drawn = view.live_rev;
        assert!(view.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)));
        assert_eq!(view.highlights, std::slice::from_ref(&first));
        assert!(view.live_rev > drawn, "the sheet is drawn again");
        let pdf = dir.path().join("thesis.pdf");
        assert_eq!(
            highlight::load(&pdf).expect("the sidecar").highlights,
            std::slice::from_ref(&first)
        );
        let drawn = view.live_rev;
        assert!(view.on_key(typed('u')));
        assert!(view.live_rev > drawn, "and again with it back");
        assert_eq!(view.highlights, [first, second]);
        assert_eq!(highlight::load(&pdf).expect("the sidecar").highlights, view.highlights);
        assert!(view.on_key(typed('V')) && view.on_key(typed('d')));
        assert_eq!(view.highlights.len(), 1, "`d` is the same key");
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
            by: None,
            color: None,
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
        assert_eq!(view.pan, PAN_CELLS * u32::from(cell_px().0));
        assert!(view.on_mouse(
            mouse(MouseEventKind::ScrollLeft, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
        assert_eq!(view.pan, 0);
        assert!(!view.on_mouse(
            mouse(MouseEventKind::Moved, 5, 5, KeyModifiers::NONE),
            Rect::default(),
            wheel
        ));
    }

    #[test]
    fn a_page_image_is_drawn_and_stays_at_another_zoom_until_the_new_one_is_there() {
        let mut view = with_pages();
        view.set_image_caps(ImageMode::Off, Caps::default());
        let rows = paint(&mut view, 40, 12);
        assert!(rows[1].contains("rendering"), "no picture yet: {:?}", rows[1]);
        let key = view.key_for(0, 38, cell_px());
        view.install(key, 1.0, b"not really a png".to_vec());
        let rows = paint(&mut view, 40, 12);
        assert!(rows[1].contains("[image]"), "the page's image is drawn: {:?}", rows[1]);
        view.zoom = 150;
        let rows = paint(&mut view, 40, 12);
        assert!(
            rows[1].contains("[image]"),
            "a page at another zoom shows the picture it has until the new one is there: {:?}",
            rows[1]
        );
    }

    // The sheet with the marks goes up in the first frame, the page's picture when it is decoded. A frame with a sheet
    // alone said it had no picture, and a debug build stopped on it (live test, 2 January 2027).
    #[test]
    fn a_mark_sheet_without_its_page_is_a_picture_on_the_terminal() {
        let caps = Caps {
            kitty: true,
            sixel: false,
            color: true,
            truecolor: true,
        };
        let mut view = PdfView::new();
        view.set_image_caps(ImageMode::On, caps);
        view.open_test_document(Path::new("/t/thesis.pdf"), 1, b"no picture yet".to_vec());
        view.marks.add(Annot {
            id: "spidair-1".into(),
            page: 0,
            color: [221, 51, 51],
            width: 4.0,
            filled: true,
            shape: spidair_pdf::annot::Shape::Rect {
                rect: [50.0, 20.0, 400.0, 200.0],
            },
        });
        paint(&mut view, 40, 12);
        let written = String::from_utf8_lossy(&view.take_kitty_write().unwrap_or_default()).into_owned();
        assert!(written.contains("a=p,"), "the sheet is placed: {written:?}");
        assert!(view.shows_picture());
        view.hide_images();
        assert!(!view.shows_picture());
    }

    #[test]
    fn a_page_scrolled_out_of_the_column_is_taken_off_the_screen() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(64, 80, image::Rgb([250, 250, 248]))
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("a PNG");
        let caps = Caps {
            kitty: true,
            sixel: false,
            color: true,
            truecolor: true,
        };
        let mut view = PdfView::new();
        view.set_image_caps(ImageMode::On, caps);
        view.open_test_document(Path::new("/t/thesis.pdf"), 2, png.into_inner());
        assert!(!view.shows_picture());
        // The picture is decoded on its own thread.
        let start = Instant::now();
        let shown = loop {
            paint(&mut view, 40, 12);
            let written = String::from_utf8_lossy(&view.take_kitty_write().unwrap_or_default()).into_owned();
            if written.contains("a=p,") {
                break written;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "the first page is placed");
            std::thread::sleep(Duration::from_millis(5));
        };
        let id = shown
            .split("a=p,i=")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .expect("the placed image");
        assert!(view.shows_picture());
        view.top = 60;
        paint(&mut view, 40, 12);
        let written = String::from_utf8_lossy(&view.take_kitty_write().unwrap_or_default()).into_owned();
        assert!(
            written.contains(&format!("a=d,d=i,i={id},")),
            "the first page's placement is removed: {written:?}"
        );
        view.hide_images();
        assert!(!view.shows_picture());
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
        view.asked.insert(0, (current, 1.0));
        view.finish(Done {
            tag: Tag::Page(stale),
            reply: Ok(Reply {
                id: 1,
                ok: true,
                png: Some("aGVsbG8=".into()),
                ..Reply::default()
            }),
        });
        assert!(view.pictures.is_empty(), "the stale render is not installed");
        assert_eq!(
            view.asked.get(&0),
            Some(&(current, 1.0)),
            "the asked render is still waited for"
        );
    }

    #[test]
    fn a_render_that_failed_is_not_asked_again_for_the_same_view() {
        let mut view = with_pages();
        let key = view.key_for(0, 38, cell_px());
        view.asked.insert(0, (key, 1.0));
        view.finish(Done {
            tag: Tag::Page(key),
            reply: Ok(Reply::failed(1, "the window is too big to draw")),
        });
        assert_eq!(view.failed.get(&0), Some(&key));
        assert!(view.asked.is_empty());
        assert!(
            view.deadline_shown(Instant::now(), true).is_none(),
            "nothing to poll for"
        );
        // A worker to ask: the next draws leave the page alone until its view changes.
        view.worker = Some(Worker::spawn(PathBuf::from("/no/such/helper")));
        paint(&mut view, 40, 12);
        assert!(!view.asked.contains_key(&0), "the same view is not asked for again");
        view.zoom = 150;
        paint(&mut view, 40, 12);
        assert!(view.asked.contains_key(&0), "another zoom is");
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
        view.asked.insert(0, (key, 1.0));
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
        view.asked.insert(0, (key, 1.0));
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

    /// How many points the only stroke of a pen mark has.
    fn points_of(mark: &Annot) -> usize {
        match &mark.shape {
            spidair_pdf::annot::Shape::Ink { strokes } => strokes[0].len(),
            other => panic!("not a pen stroke: {other:?}"),
        }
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
        assert_eq!(view.marks.all().len(), 1);
        let stroke = &view.marks.all()[0];
        assert_eq!(stroke.page, 0, "the first page");
        assert!(points_of(stroke) >= 2, "a drag keeps its points");
        assert_eq!(stroke.color, DEFAULT_COLOURS[0], "the default pen is the first colour");
        let saved = highlight::load(&dir.path().join("thesis.pdf")).expect("the sidecar reads back");
        assert_eq!(saved.marks, view.marks.to_vec(), "the stroke is in the sidecar");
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
        assert_eq!(view.marks.all().len(), 1);
        assert_eq!(points_of(&view.marks.all()[0]), 1);
    }

    #[test]
    fn the_eraser_removes_the_strokes_it_touches() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 18);
        assert!(view.on_key(typed('p')));
        drag_a_stroke(&mut view);
        // A second stroke well below, which the eraser does not touch.
        for (kind, column, row) in [
            (MouseEventKind::Down(MouseButton::Left), 5, 8),
            (MouseEventKind::Drag(MouseButton::Left), 9, 9),
            (MouseEventKind::Up(MouseButton::Left), 9, 9),
        ] {
            assert!(view.on_mouse(mouse(kind, column, row), Rect::default(), Wheel::default()));
        }
        assert_eq!(view.marks.all().len(), 2);
        let far = view.marks.all()[1].id.clone();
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
        let left: Vec<&str> = view.marks.all().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(left, [far.as_str()], "only the stroke under the eraser is removed");
    }

    #[test]
    fn u_undoes_the_last_stroke() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let mut view = view_in(&dir);
        paint(&mut view, 40, 12);
        assert!(view.on_key(typed('p')));
        drag_a_stroke(&mut view);
        assert!(view.on_key(typed('u')));
        assert_eq!(view.marks.to_vec(), Vec::new());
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
        // No helper runs here, so the export that was asked for says so.
        assert_eq!(view.error(), Some("no PDF is open"));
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
