//! The Canvas view of the side panel: one list, newest first, of what the session showed in it: the mermaid diagrams
//! it opened and the images the transcript shows (tool results and assistant messages), one shown at a time, each
//! with its own scroll. The view also hosts the PDF view ([`SideView::host`]): an open PDF is an entry labelled with its
//! file name, and the panel draws the PDF view in this tab while that entry is shown.
//!
//! The view owns a [`Viewer`] for the diagrams and keeps the images itself, in the order they were opened. The view
//! draws only its body (the rows, no border): the header shows the title `Canvas` and the meta `n/m`, the position
//! of the shown entry in newest-first order over the count of both kinds. Keys while focused: `→` shows the next older
//! entry, `←` the next newer one (both wrap), `↑`/`↓` scroll a row, `PgUp`/`PgDn` a page, `Shift+←`/`Shift+→` (or
//! `h`/`l`) scroll a chart four columns left or right. The wheel scrolls three rows; a horizontal wheel or trackpad
//! (`ScrollLeft`/`ScrollRight`) and `Shift`+wheel scroll four columns. A chart wider than the body is cut at the right;
//! the offsets are clamped to its size and kept per diagram. When columns are hidden the foot row ends in `◂` (hidden
//! on the left) and/or `▸` (hidden on the right), kept visible when the hint is cut, and the hint then names the scroll
//! keys. An image is drawn with the terminal's image protocol (kitty, or half blocks, per [`Caps`] and the
//! `panel.images` mode) in the body; with the mode off, or for a type that is not PNG or JPEG, its text label is shown
//! instead, so the entry is still listed. An image is scaled by its zoom level (100 % fits the body's width) and scrolls
//! like the chart does: the same keys and wheel move its window, `Shift+←`/`Shift+→` (or `h`/`l`) pan it sideways when
//! zoomed wider than the body, and it scrolls until it has left the body (a kitty image scrolled out is deleted from the
//! terminal; a sixel picture that moved triggers a full repaint of the screen). The app opens diagrams with
//! [`DiagramsView::open`] and selects one from a click on a transcript placeholder with [`DiagramsView::select`]; it
//! adds images with [`DiagramsView::show_image`].

use std::any::Any;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use spidair_types::ImageContent;

use super::{Badge, DIVIDER_COLS, RenderCtx, SideView, ViewIcon};
use crate::keys::{self, PanelAction, PanelContext};
use crate::panel::image::{Caps, Format, ImageMode, ImageView, Plan, open_in_system_viewer, write_temp_file};
use crate::panel::motion;
use crate::panel::viewer::{self, DiagramId, Viewer, ViewerConfig};
use crate::panel::wheel::Wheel;
use crate::panel::zoom::{self, ZoomChange};
use crate::text;
use crate::theme::Token;
use crate::transcript::{image_label, size_text};

/// Columns a horizontal key press or wheel notch scrolls.
const SCROLL_COLS: i32 = 4;
/// The marker for columns hidden on the left, and on the right.
const MORE_LEFT: &str = "◂";
const MORE_RIGHT: &str = "▸";
/// Shown in the body when nothing has been opened.
const NONE_TEXT: &str =
    "no diagrams yet · a mermaid diagram or an image in an answer opens here: ask the agent to draw one";
/// The dim line at the foot of the body, under the chart.
const HINT_PLAIN: &str = "ctrl+drag pans";
/// The same line for a chart wider than the body: it names the horizontal scroll keys too.
const HINT: &str = "ctrl+drag pans · shift+←/→ h/l scroll";
/// The dim line at the foot of an image's body: the step keys and zoom (an image has no full screen).
const IMAGE_HINT: &str = "ctrl+drag pans · +/- zoom";
/// The same line for an image wider than the body: it names the horizontal pan keys too.
const IMAGE_PAN_HINT: &str = "ctrl+drag · shift+←/→ h/l pan";
/// The columns the foot's buttons take, the open button's among them.
const BUTTONS_COLS: usize = 27;
/// The button that opens an image in the system viewer, with its keys.
const OPEN_BUTTON: &str = "[open o]";
/// What the first row says after the label of a type the tab does not draw.
const NOT_DRAWN_TEXT: &str = "this type is not drawn here";
/// What the first row says after an image's label when the terminal cannot draw it.
const NO_IMAGES_TEXT: &str = "This terminal shows no images.";
/// What stands in for a file that is no picture inside.
const BROKEN_TEXT: &str = "This file cannot be read as a picture.";
/// The same, when the `panel.images` setting is off.
const IMAGES_OFF_TEXT: &str = "Images are off (Settings, Side panel).";

/// The entry the list shows: a diagram by its cache id, an image by its key (a hash of its base64 data), a hosted view
/// by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// A mermaid diagram.
    Diagram(DiagramId),
    /// An image.
    Image(u64),
    /// A view this tab hosts (the PDF view); the panel draws it.
    Hosted(&'static str),
}

/// The text after an image's label when the terminal cannot draw it: the setting, or the terminal.
fn text_reason(mode: ImageMode) -> &'static str {
    if mode == ImageMode::Off {
        IMAGES_OFF_TEXT
    } else {
        NO_IMAGES_TEXT
    }
}

/// The progress row while a mermaid fence streams: how many of its lines arrived.
fn drawing_text(lines: usize) -> String {
    let noun = if lines == 1 { "line" } else { "lines" };
    format!("drawing… {lines} {noun}")
}

/// An image entry: its label, the view that draws it (its plan is text when the mode is off), and its decoded file for
/// the system viewer (`None` for a type the decoder does not take).
struct Image {
    key: u64,
    label: String,
    /// The image's zoom level, an index into [`zoom::STEPS`].
    zoom: usize,
    view: ImageView,
    /// The decoded file and the extension the system viewer knows it by.
    source: Option<(Arc<[u8]>, &'static str)>,
    /// Why the image is not drawn, when it is not: fixed when it was listed, as its drawing plan is.
    why: &'static str,
}

/// One entry of the list, in the order it was opened.
enum Entry {
    Diagram(DiagramId),
    Image(Box<Image>),
    /// A hosted view, listed by the file it shows.
    Hosted {
        id: &'static str,
        label: String,
    },
}

impl Entry {
    fn shown(&self) -> Shown {
        match self {
            Self::Diagram(id) => Shown::Diagram(*id),
            Self::Image(image) => Shown::Image(image.key),
            Self::Hosted { id, .. } => Shown::Hosted(id),
        }
    }
}

/// The side panel's Canvas view. Its id stays `diagrams`, the tab's name until 30 Dec 2026: saved layouts hold it. See the [module docs](self).
pub struct DiagramsView {
    viewer: Viewer,
    /// Where the pointer was at the last move of a ctrl+drag that pans the shown item.
    drag: Option<(u16, u16)>,
    /// The zoom buttons of the last frame's foot row.
    buttons: Vec<(Rect, ZoomChange)>,
    /// The button that opens the shown image outside, as last drawn.
    open_button: Option<Rect>,
    /// Every entry, oldest first (the newest is last).
    entries: Vec<Entry>,
    /// Index into `entries` of the shown entry; `None` before anything was opened.
    current: Option<usize>,
    /// The `panel.images` mode and the terminal's capabilities, for the images added from now on.
    images: ImageMode,
    caps: Caps,
    /// Opens a file in the system viewer (`open_in_system_viewer` in production, a recorder in tests).
    opener: fn(&Path) -> io::Result<()>,
    /// Body lines received so far of the mermaid fence the answer is drawing, see [`Self::set_drawing`].
    drawing: Option<usize>,
}

impl DiagramsView {
    /// A view with nothing opened, its viewer made from `config`. Images are drawn in the `auto` mode until
    /// [`Self::set_images`] says otherwise.
    #[must_use]
    pub fn with_config(config: ViewerConfig) -> Self {
        Self {
            viewer: Viewer::new(config),
            drag: None,
            buttons: Vec::new(),
            open_button: None,
            entries: Vec::new(),
            current: None,
            images: ImageMode::Auto,
            caps: Caps::default(),
            opener: open_in_system_viewer,
            drawing: None,
        }
    }

    /// Sets the body lines received of the mermaid fence the answer is drawing (`None` when no fence streams). Returns
    /// `true` when a fence started to draw.
    pub fn set_drawing(&mut self, lines: Option<usize>) -> bool {
        let started = self.drawing.is_none() && lines.is_some();
        self.drawing = lines;
        started
    }

    /// The body lines received of the mermaid fence the answer is drawing, `None` when none streams.
    #[must_use]
    pub fn drawing(&self) -> Option<usize> {
        self.drawing
    }

    /// Sets the image mode and the terminal's capabilities for the images added from now on (an image already listed
    /// keeps the view it was made with).
    pub fn set_images(&mut self, mode: ImageMode, caps: Caps) {
        self.images = mode;
        self.caps = caps;
    }

    /// The image mode and capabilities the view gives new images.
    #[must_use]
    pub fn images(&self) -> (ImageMode, Caps) {
        (self.images, self.caps)
    }

    /// Opens diagram `id` (from the cache) and makes it the shown one. A diagram opened before is selected again, at
    /// the scroll it was left at. An unknown id does nothing.
    pub fn open(&mut self, id: DiagramId) {
        if viewer::stats(id).is_none() {
            return;
        }
        self.viewer.show(id);
        let pos = self.position(Shown::Diagram(id)).unwrap_or_else(|| {
            self.entries.push(Entry::Diagram(id));
            self.entries.len() - 1
        });
        self.move_to(pos);
    }

    /// Makes the opened diagram `id` the shown one (a click on its transcript placeholder). `false` for an id that
    /// was not opened in this session.
    pub fn select(&mut self, id: DiagramId) -> bool {
        let Some(pos) = self.position(Shown::Diagram(id)) else {
            return false;
        };
        if !self.viewer.select_id(id) {
            return false;
        }
        self.move_to(pos);
        true
    }

    /// Lists `image` (an image block of a tool result or an assistant message) and makes it the shown entry. An image
    /// listed before (the same data) is selected again, at the scroll it was left at.
    pub fn show_image(&mut self, image: &ImageContent) {
        self.list_image(image, image_label(image));
    }

    /// [`Self::show_image`], but what is on show stays on show: the image is one more entry to step to.
    pub fn list_behind(&mut self, image: &ImageContent) {
        let on_show = self.current;
        self.show_image(image);
        if let Some(on_show) = on_show {
            self.move_to(on_show);
        }
    }

    /// [`Self::show_image`] with the text `label` for its foot.
    fn list_image(&mut self, image: &ImageContent, label: String) {
        let key = key_of(&image.data);
        if let Some(pos) = self.position(Shown::Image(key)) {
            self.move_to(pos);
            return;
        }
        let format = match image.mime_type.as_str() {
            "image/png" => Some(Format::Png),
            "image/jpeg" => Some(Format::Jpeg),
            _ => None,
        };
        let extension = match image.mime_type.as_str() {
            "image/png" => Some("png"),
            "image/jpeg" => Some("jpg"),
            "image/gif" => Some("gif"),
            "image/webp" => Some("webp"),
            _ => None,
        };
        let bytes = STANDARD.decode(&image.data);
        // A file that is no picture inside is not drawn: the pane says so, where it stayed empty.
        let broken = matches!((format, &bytes), (Some(format), Ok(bytes)) if !is_picture(bytes, format));
        let why = match format {
            Some(_) if broken => BROKEN_TEXT,
            Some(_) => text_reason(self.images),
            None => NOT_DRAWN_TEXT,
        };
        // A type the decoder does not take is listed with its label; the system viewer may still show it.
        let mut view = ImageView::with_caps(
            if format.is_some() && !broken {
                self.images
            } else {
                ImageMode::Off
            },
            self.caps,
        );
        view.set_scrolling(true);
        view.set_scroll_out(true);
        let mut source = None;
        if let (Some(extension), Ok(bytes)) = (extension, bytes) {
            let bytes: Arc<[u8]> = Arc::from(bytes);
            if let Some(format) = format {
                view.set_source(Arc::clone(&bytes), format);
            }
            source = Some((bytes, extension));
        }
        self.entries.push(Entry::Image(Box::new(Image {
            key,
            label,
            zoom: zoom::DEFAULT_STEP,
            view,
            source,
            why,
        })));
        self.move_to(self.entries.len() - 1);
    }

    /// The viewer, for the app.
    pub fn viewer_mut(&mut self) -> &mut Viewer {
        &mut self.viewer
    }

    /// The viewer, to read its state (the shown diagram, its scroll, the order).
    #[must_use]
    pub fn viewer(&self) -> &Viewer {
        &self.viewer
    }

    /// How many entries the list holds: the diagrams and the images the session opened (the view is drawn only with
    /// some).
    #[must_use]
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// The shown diagram's id; `None` before anything was opened, and while an image is shown.
    #[must_use]
    pub fn current(&self) -> Option<DiagramId> {
        match self.shown() {
            Some(Shown::Diagram(id)) => Some(id),
            _ => None,
        }
    }

    /// The shown entry, `None` before anything was opened.
    #[must_use]
    pub fn shown(&self) -> Option<Shown> {
        self.current.and_then(|i| self.entries.get(i)).map(Entry::shown)
    }

    /// Shows the newest closed mermaid fence of an assistant message's `text` when it can be drawn (see
    /// [`Viewer::open_newest`]).
    pub fn open_newest(&mut self, text: &str, diagram_cap: u16) {
        let before = self.viewer.current_id();
        self.viewer.open_newest(text, diagram_cap);
        match self.viewer.current_id() {
            Some(id) if Some(id) != before => self.open(id),
            _ => {}
        }
    }

    /// The kitty escapes the images queued while drawing, to write after the frame is flushed (see
    /// [`ImageView::take_pending_write`]); `None` when nothing is queued.
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        let mut out: Option<Vec<u8>> = None;
        for entry in &mut self.entries {
            if let Entry::Image(image) = entry
                && let Some(bytes) = image.view.take_pending_write()
            {
                out.get_or_insert_with(Vec::new).extend_from_slice(&bytes);
            }
        }
        out
    }

    /// Whether an image's sixel picture moved, was clipped differently or was removed since the last call (see
    /// [`ImageView::take_full_repaint`]): the app then repaints the whole screen once. True at most once per change.
    pub fn take_full_repaint(&mut self) -> bool {
        let mut repaint = false;
        for entry in &mut self.entries {
            if let Entry::Image(image) = entry {
                repaint |= image.view.take_full_repaint();
            }
        }
        repaint
    }

    /// The Canvas tab is not drawn: its kitty images must leave the terminal too (see [`ImageView::hide`]). A no-op
    /// for an image not on the terminal.
    pub fn hide_images(&mut self) {
        for entry in &mut self.entries {
            if let Entry::Image(image) = entry {
                image.view.hide();
            }
        }
    }

    /// Whether the shown image's picture is still being made. Nothing wakes the screen when it is ready.
    fn picture_pending(&self) -> bool {
        let current = self.current.and_then(|i| self.entries.get(i));
        matches!(current, Some(Entry::Image(image)) if image.view.pending())
    }

    /// The position of `shown` in `entries`.
    fn position(&self, shown: Shown) -> Option<usize> {
        self.entries.iter().position(|e| e.shown() == shown)
    }

    /// Makes entry `next` the shown one: the viewer follows a diagram, and an image that was shown leaves the terminal
    /// (its kitty placement is removed; it is placed again when shown).
    fn move_to(&mut self, next: usize) {
        if self.current == Some(next) {
            return;
        }
        if let Some(Entry::Image(image)) = self.current.and_then(|c| self.entries.get_mut(c)) {
            image.view.hide();
        }
        if let Some(Entry::Diagram(id)) = self.entries.get(next) {
            self.viewer.select_id(*id);
        }
        self.current = Some(next);
    }

    /// Zooms the shown item by `change`. A diagram is laid out again at the new level (see [`Viewer::zoom`]), an image
    /// rescales through [`ImageView::set_zoom`]. The hosted PDF handles its own zoom through the same level table; the
    /// keys are the tab's either way.
    fn zoom(&mut self, change: ZoomChange) {
        match self.shown() {
            Some(Shown::Diagram(_)) => {
                self.viewer.zoom(change);
            }
            Some(Shown::Image(_)) => {
                if let Some(Entry::Image(image)) = self.current.and_then(|i| self.entries.get_mut(i)) {
                    Self::zoom_image(image, change);
                }
            }
            Some(Shown::Hosted(_)) | None => {}
        }
    }

    /// Draws the zoom buttons at the left of the last row of `area` and returns the rest of it, for the hint.
    fn zoom_buttons(&mut self, area: Rect, buf: &mut Buffer, theme: &crate::theme::Theme) -> Rect {
        if area.height == 0 || area.width < BUTTONS_MIN_WIDTH {
            return area;
        }
        let mut x = area.x;
        for (text, change) in BUTTONS {
            let width = u16::try_from(text.len()).unwrap_or(u16::MAX);
            buf.set_string(x, area.bottom() - 1, text, theme.fg(Token::Accent));
            self.buttons.push((Rect::new(x, area.bottom() - 1, width, 1), change));
            x += width + 1;
        }
        Rect::new(x, area.y, area.right() - x, area.height)
    }

    /// Moves the shown image's zoom by `change` in the shared level table.
    fn zoom_image(image: &mut Image, change: ZoomChange) {
        let next = zoom::next(image.zoom, change);
        if next != image.zoom {
            image.zoom = next;
            image.view.set_zoom(zoom::percent(next));
        }
    }

    /// Steps one entry along the newest-first order, wrapping at both ends: `older` goes to the next older entry.
    fn step(&mut self, older: bool) {
        let n = self.entries.len();
        let Some(cur) = self.current.filter(|_| n > 0) else {
            return;
        };
        let next = if older { (cur + n - 1) % n } else { (cur + 1) % n };
        self.move_to(next);
    }

    /// The scroll keys and the wheel: `diagram` moves the viewer while a diagram is shown, `image` moves the shown
    /// image's window. Nothing is scrolled before anything was opened, or while a hosted view is shown.
    fn scroll(&mut self, diagram: impl FnOnce(&mut Viewer), image: impl FnOnce(&mut ImageView)) {
        match self.shown() {
            Some(Shown::Diagram(_)) => diagram(&mut self.viewer),
            Some(Shown::Image(_)) => {
                if let Some(Entry::Image(shown)) = self.current.and_then(|i| self.entries.get_mut(i)) {
                    image(&mut shown.view);
                }
            }
            Some(Shown::Hosted(_)) | None => {}
        }
    }
}

/// Whether `bytes` start as a picture of `format` does: its header names a size. Only the header is read.
fn is_picture(bytes: &[u8], format: Format) -> bool {
    let format = match format {
        Format::Png => image::ImageFormat::Png,
        Format::Jpeg => image::ImageFormat::Jpeg,
    };
    image::ImageReader::with_format(io::Cursor::new(bytes), format)
        .into_dimensions()
        .is_ok()
}

/// The key of an image: a hash of its base64 data.
fn key_of(data: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

/// The MIME type of an image file the Canvas view shows (PNG or JPEG, by extension), `None` for any other file.
fn image_file_mime(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        _ => None,
    }
}

/// Whether `path` is an image file the Canvas view shows (PNG or JPEG): the Files tab opens it there.
#[must_use]
pub fn is_image_file(path: &Path) -> bool {
    image_file_mime(path).is_some()
}

impl Default for DiagramsView {
    fn default() -> Self {
        Self::with_config(ViewerConfig::default())
    }
}

/// The zoom buttons of the foot row, with what each does (`fit` is the size the diagram opens at).
const BUTTONS: [(&str, ZoomChange); 3] = [
    ("[-]", ZoomChange::Out),
    ("[+]", ZoomChange::In),
    ("[fit ^0]", ZoomChange::Reset),
];
/// The narrowest body whose foot holds the buttons beside some of the hint.
const BUTTONS_MIN_WIDTH: u16 = 24;

/// The hint line at the foot of a body of `area` (the panel's shared [`super::foot`]).
fn foot(area: Rect, buf: &mut Buffer, theme: &crate::theme::Theme, text: &str) {
    super::foot(area, buf, theme, &[text]);
}

/// Draws [`OPEN_BUTTON`] on the last row of `area` from column `x`, and returns its cells.
fn open_button(area: Rect, x: u16, buf: &mut Buffer, theme: &crate::theme::Theme) -> Option<Rect> {
    let y = area.bottom().checked_sub(1).filter(|_| area.height > 0)?;
    let (end, _) = buf.set_stringn(
        x,
        y,
        OPEN_BUTTON,
        usize::from(area.right().saturating_sub(x)),
        theme.fg(Token::Accent),
    );
    Some(Rect::new(x, y, end - x, 1))
}

/// What is left of `row` one column past `button`.
fn right_of(row: Rect, button: Option<Rect>) -> Rect {
    let x = button.map_or(row.x, |button| (button.right() + 1).min(row.right()));
    Rect::new(x, row.y, row.right() - x, row.height)
}

/// The foot row with the hint and, in its last two cells, `◂` when columns are hidden on the left and `▸` when on the
/// right. The hint is cut before them, so the markers stay visible when it is cut.
fn foot_with_markers(area: Rect, buf: &mut Buffer, theme: &crate::theme::Theme, hint: &str, hidden: (bool, bool)) {
    let (left, right) = hidden;
    if !(left || right) || area.height == 0 || area.width < 2 {
        foot(area, buf, theme, hint);
        return;
    }
    foot(Rect::new(area.x, area.y, area.width - 2, area.height), buf, theme, hint);
    let y = area.bottom() - 1;
    let style = theme.fg(Token::Text);
    if left {
        buf.set_stringn(area.right() - 2, y, MORE_LEFT, 1, style);
    }
    if right {
        buf.set_stringn(area.right() - 1, y, MORE_RIGHT, 1, style);
    }
}

impl SideView for DiagramsView {
    fn id(&self) -> &'static str {
        "diagrams"
    }

    fn title(&self) -> &'static str {
        "Canvas"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Diagram
    }

    fn shows_picture(&self) -> bool {
        let shown = |entry: &Entry| matches!(entry, Entry::Image(image) if image.view.on_terminal());
        self.entries.iter().any(shown)
    }

    fn shows_documents(&self) -> bool {
        true
    }

    fn tick_shown(&mut self, _now: Instant, shown: bool) -> bool {
        shown && self.picture_pending()
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        (shown && self.picture_pending()).then(|| now + Duration::from_millis(motion::FRAME_MS))
    }

    fn accepts(&self, path: &Path) -> bool {
        is_image_file(path)
    }

    /// Lists the image file as an image entry, shown at once. A file that cannot be read is not listed.
    fn open_file(&mut self, path: &Path) {
        let Some(mime_type) = image_file_mime(path) else {
            return;
        };
        if let Ok(bytes) = std::fs::read(path) {
            // Named by its file, as the operator chose it.
            let name = path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let label = format!("{name} · {}", size_text(bytes.len()));
            let image = ImageContent {
                data: STANDARD.encode(bytes),
                mime_type: mime_type.to_owned(),
            };
            self.list_image(&image, label);
        }
    }

    fn meta(&self) -> String {
        match self.current.and_then(|i| self.entries.get(i)) {
            // The open PDF is named by its file, so the header says which entry is shown.
            Some(Entry::Hosted { label, .. }) => label.clone(),
            // A diagram or image shows its zoom level (100% or the level it was zoomed to).
            Some(Entry::Diagram(_)) => zoom::label(self.viewer.zoom_step()),
            Some(Entry::Image(image)) => zoom::label(image.zoom),
            None => String::new(),
        }
    }

    /// The entries are "items", counted from the newest, as `→` goes; a document counts its own "pages".
    fn items(&self) -> Option<(usize, usize)> {
        let count = self.entries.len();
        let at = self.current.filter(|_| count > 1)?;
        Some((count - at, count))
    }

    /// A dot when a diagram arrived while the tab is not current or the rail shows (the panel shows it only then).
    fn badge(&self) -> Badge {
        Badge::Dot
    }

    /// The shown chart's natural width plus the divider. The viewer caps the chart's width when it opens (see
    /// `Viewer::open_newest`), so the column always fits it. An image has no width of its own: the user's width.
    fn wanted_width(&self, _total: u16) -> Option<u16> {
        match self.shown()? {
            Shown::Diagram(_) => self.viewer.diagram().map(|d| d.width.saturating_add(DIVIDER_COLS)),
            Shown::Image(_) | Shown::Hosted(_) => None,
        }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.buttons.clear();
        self.open_button = None;
        let area = match self.drawing {
            Some(lines) if area.height > 0 => {
                let progress = Line::styled(drawing_text(lines), cx.theme.fg(Token::Dim));
                let cut = text::truncate(&progress, usize::from(area.width), "…");
                buf.set_line(area.x, area.y, &cut, area.width);
                Rect::new(area.x, area.y + 1, area.width, area.height - 1)
            }
            _ => area,
        };
        match self.shown() {
            Some(Shown::Diagram(_)) if self.viewer.diagram().is_some() => {
                // The chart takes the rows above the last; the last row is the hint, cut with an ellipsis when narrow.
                let chart = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
                self.viewer.render_body(chart, buf, cx.theme);
                let hint = if self.viewer.max_hscroll() > 0 {
                    HINT
                } else {
                    HINT_PLAIN
                };
                let rest = self.zoom_buttons(area, buf, cx.theme);
                foot_with_markers(rest, buf, cx.theme, hint, self.viewer.hidden_cols());
            }
            Some(Shown::Image(_)) => self.render_image(area, buf, cx),
            // The panel draws the hosted view in this tab (see `SideView::hosted_shown`), so nothing is drawn here.
            Some(Shown::Hosted(_)) => {}
            _ => {
                super::draw_empty(area, buf, cx.theme, NONE_TEXT);
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        if keys::panel_action(key, PanelContext::Diagrams) == Some(PanelAction::OpenImage) {
            return self.open_image();
        }
        if let Some(change) = zoom::from_key(key) {
            self.zoom(change);
            return true;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let sideways = match keys::panel_action(key, PanelContext::Diagrams) {
            Some(PanelAction::ScrollLeft) => Some(-SCROLL_COLS),
            Some(PanelAction::ScrollRight) => Some(SCROLL_COLS),
            _ => None,
        };
        if let Some(cols) = sideways {
            self.scroll(|v| v.scroll_cols(cols), |i| i.scroll_cols(cols));
            return true;
        }
        match key.code {
            // Shift+←/→ is the horizontal scroll (matched above); only an unshifted arrow steps.
            KeyCode::Right | KeyCode::Left if shift && plain => {}
            KeyCode::Right => self.step(true),
            KeyCode::Left => self.step(false),
            KeyCode::Up => self.scroll(|v| v.scroll_by(-1), |i| i.scroll_by(-1)),
            KeyCode::Down => self.scroll(|v| v.scroll_by(1), |i| i.scroll_by(1)),
            KeyCode::PageUp => self.scroll(Viewer::page_up, |i| i.scroll_page(false)),
            KeyCode::PageDown => self.scroll(Viewer::page_down, |i| i.scroll_page(true)),
            _ => return false,
        }
        true
    }

    fn grabs_press(&self, ev: MouseEvent, _area: Rect) -> bool {
        ev.kind == MouseEventKind::Down(MouseButton::Left) && ev.modifiers.contains(KeyModifiers::CONTROL)
    }

    fn on_mouse(&mut self, ev: MouseEvent, area: Rect, wheel: Wheel) -> bool {
        if let Some(change) = zoom::from_wheel(ev) {
            self.zoom(change);
            return true;
        }
        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let at = Position::new(ev.column, ev.row);
                if self.open_button.is_some_and(|button| button.contains(at)) {
                    return self.open_image();
                }
                if let Some(&(_, change)) = self.buttons.iter().find(|(button, _)| button.contains(at)) {
                    self.zoom(change);
                    return true;
                }
                // Held with ctrl, the press takes hold of the picture.
                if self.grabs_press(ev, area) {
                    self.drag = Some((ev.column, ev.row));
                    return true;
                }
                return false;
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some((column, row)) = self.drag else {
                    return false;
                };
                // The picture follows the pointer: the view moves the other way.
                let cols = i32::from(column) - i32::from(ev.column);
                let lines = i32::from(row) - i32::from(ev.row);
                self.scroll(
                    |v| {
                        v.scroll_cols(cols);
                        v.scroll_by(lines);
                    },
                    |i| {
                        i.scroll_cols(cols);
                        i.scroll_by(lines);
                    },
                );
                self.drag = Some((ev.column, ev.row));
                return true;
            }
            MouseEventKind::Up(MouseButton::Left) => return self.drag.take().is_some(),
            _ => {}
        }
        let shift = ev.modifiers.contains(KeyModifiers::SHIFT);
        match ev.kind {
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollUp if ev.kind == MouseEventKind::ScrollLeft || shift => {
                self.scroll(|v| v.scroll_cols(-SCROLL_COLS), |i| i.scroll_cols(-SCROLL_COLS));
                true
            }
            MouseEventKind::ScrollRight | MouseEventKind::ScrollDown
                if ev.kind == MouseEventKind::ScrollRight || shift =>
            {
                self.scroll(|v| v.scroll_cols(SCROLL_COLS), |i| i.scroll_cols(SCROLL_COLS));
                true
            }
            MouseEventKind::ScrollUp => {
                let lines = i32::from(wheel.lines);
                self.scroll(|v| v.scroll_by(-lines), |i| i.scroll_by(-lines));
                true
            }
            MouseEventKind::ScrollDown => {
                let lines = i32::from(wheel.lines);
                self.scroll(|v| v.scroll_by(lines), |i| i.scroll_by(lines));
                true
            }
            _ => false,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn hosted_shown(&self) -> Option<&'static str> {
        match self.shown() {
            Some(Shown::Hosted(id)) => Some(id),
            _ => None,
        }
    }

    fn show_hosted(&mut self, hosted: &'static str, label: &str) {
        // The view's one file: a PDF opened again replaces its entry's label, and the entry keeps its place.
        let entry = Entry::Hosted {
            id: hosted,
            label: label.to_owned(),
        };
        let pos = if let Some(pos) = self.position(Shown::Hosted(hosted)) {
            self.entries[pos] = entry;
            pos
        } else {
            self.entries.push(entry);
            self.entries.len() - 1
        };
        self.move_to(pos);
    }
}

impl DiagramsView {
    /// Opens the shown image in the system viewer: its file in the temporary folder, then the viewer on it. False when an
    /// image is not shown (a diagram, or nothing), so the key is not taken.
    fn open_image(&mut self) -> bool {
        let Some(Entry::Image(image)) = self.current.and_then(|i| self.entries.get(i)) else {
            return false;
        };
        let Some((bytes, extension)) = &image.source else {
            return false;
        };
        // A failed write or viewer start leaves the image as it was; the key is taken either way.
        let _ = write_temp_file(bytes, extension).and_then(|path| (self.opener)(&path));
        true
    }

    /// Draws the shown image: with a drawing plan, its window (from its scroll) fits the rows above the last; the last
    /// row is its label and the step keys. With the text plan (mode off), the label is the first row and the last row the step keys.
    fn render_image(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let Some(current) = self.current else {
            return;
        };
        let Some(Entry::Image(image)) = self.entries.get_mut(current) else {
            return;
        };
        let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        if image.view.plan() == Plan::Text {
            // Each wraps on rows of its own: on one row the reason was cut off in a column of the usual width.
            let width = usize::from(area.width).max(1);
            let rows = [image.label.as_str(), image.why]
                .into_iter()
                .flat_map(|part| text::wrap(&Line::styled(part.to_owned(), cx.theme.fg(Token::Dim)), width));
            for (y, line) in (body.y..body.bottom()).zip(rows) {
                buf.set_line(body.x, y, &line, body.width);
            }
            if image.source.is_some() {
                self.open_button = open_button(area, area.x, buf, cx.theme);
            }
        } else {
            // A column too narrow for the zoom buttons has none for this one either.
            let openable = image.source.is_some() && area.width >= BUTTONS_MIN_WIDTH;
            // A column too narrow for the open button beside the file's name gives the button a row of its own.
            let above = openable && usize::from(area.width) < BUTTONS_COLS + image.label.chars().count();
            let body = Rect::new(body.x, body.y, body.width, body.height.saturating_sub(u16::from(above)));
            image.view.render(body, buf);
            let hidden = image.view.hidden_cols();
            let hint = if hidden.0 || hidden.1 {
                IMAGE_PAN_HINT
            } else {
                IMAGE_HINT
            };
            let text = format!("{} · {hint}", image.label);
            let mut rest = self.zoom_buttons(area, buf, cx.theme);
            if above {
                let row = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
                self.open_button = open_button(row, area.x, buf, cx.theme);
            } else if openable {
                self.open_button = open_button(area, rest.x, buf, cx.theme);
                rest = right_of(rest, self.open_button);
            }
            foot_with_markers(rest, buf, cx.theme, &text, hidden);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::*;
    use crate::panel::image::env_hint;
    use crate::panel::side::SidePanel;
    use crate::panel::viewer::lookup;
    use crate::theme::Theme;

    const FLOW: &str = "```mermaid\nflowchart TD\n  A[Start run] --> B[Done]\n```\n";
    const TALL: &str = "```mermaid\nflowchart TD\n  A[Step one] --> B[Step two]\n  B --> C[Step three]\n  C --> D[Step four]\n  D --> E[Step five]\n  E --> F[Step six]\n  F --> G[Step seven]\n  G --> H[Step eight]\n  H --> I[Step nine]\n  I --> J[Step ten]\n  J --> K[Step eleven]\n  K --> L[Step twelve]\n```\n";

    /// The mermaid source inside a fence (the text between the fence lines).
    fn source(fence: &str) -> String {
        fence
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The id of a fence, rendered into the cache.
    fn id_of(fence: &str) -> DiagramId {
        lookup(&source(fence)).map(|(id, _)| id).unwrap_or_default()
    }

    /// A panel holding one `DiagramsView`, current.
    fn panel() -> SidePanel {
        SidePanel::new(vec![Box::new(DiagramsView::default()) as Box<dyn SideView>], true)
    }

    fn view(p: &mut SidePanel) -> &mut DiagramsView {
        p.view_mut::<DiagramsView>().expect("the diagrams view")
    }

    /// Renders `p` into a `total`-column screen, the panel at the width it wants there. Returns the screen.
    fn draw_buf(p: &mut SidePanel, total: u16) -> Buffer {
        let w = p.width(total, 65);
        let mut buf = Buffer::empty(Rect::new(0, 0, total, 10));
        p.render(
            Rect::new(total - w, 0, w, 10),
            &mut buf,
            &Theme::default(),
            Instant::now(),
        );
        buf
    }

    /// Renders `p` into a `total`-column screen, the panel at the width it wants there. Returns the screen rows.
    fn draw(p: &mut SidePanel, total: u16) -> Vec<String> {
        let buf = draw_buf(p, total);
        (0..10)
            .map(|y| (0..total).map(|x| buf[(x, y)].symbol().to_owned()).collect())
            .collect()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn scroll_of(p: &mut SidePanel) -> usize {
        view(p).viewer_mut().scroll()
    }

    #[test]
    fn shows_one_diagram_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut p = panel();
            view(&mut p).open(id_of(FLOW));
            let rows = draw(&mut p, total);
            assert!(
                rows[0].contains("100%"),
                "{total}: the level stays in the header: {rows:#?}"
            );
            assert_eq!((view(&mut p).meta().as_str(), view(&mut p).items()), ("100%", None));
            assert!(rows.iter().any(|r| r.contains("Start")), "{total}: {rows:#?}");
            assert!(!rows.iter().any(|r| r.contains("no diagra")), "{total}: {rows:#?}");
        }
    }

    #[test]
    fn shows_no_diagrams_yet_without_one() {
        for total in [36, 60] {
            let mut p = panel();
            let rows = draw(&mut p, total);
            let words: Vec<&str> = rows.iter().flat_map(|row| row.split_whitespace()).collect();
            let text = words.join(" ");
            assert!(text.contains("no") && text.contains("diagrams"), "{total}: {rows:#?}");
            // A column of 10 cells and 10 rows cannot hold it all; at 18 cells it reads to its last word.
            assert!(
                total < 60 || text.contains("draw one"),
                "{total}: it says how to get one, to the last word: {rows:#?}"
            );
            assert_eq!(view(&mut p).meta(), "", "no meta without diagrams");
        }
    }

    #[test]
    fn right_and_left_step_newest_first_and_keep_each_scroll() {
        let mut p = panel();
        // A third, oldest entry: with two, a step either way lands on the same one.
        view(&mut p).open(id_of(REDIRECT));
        view(&mut p).open(id_of(TALL));
        draw(&mut p, 60);
        view(&mut p).on_key(key(KeyCode::Down));
        view(&mut p).on_key(key(KeyCode::Down));
        assert_eq!(scroll_of(&mut p), 2);
        view(&mut p).open(id_of(FLOW));
        draw(&mut p, 60);
        assert_eq!(view(&mut p).viewer_mut().current_id(), Some(id_of(FLOW)));
        assert_eq!(scroll_of(&mut p), 0, "a new diagram starts at row 0");

        assert!(view(&mut p).on_key(key(KeyCode::Right)));
        assert_eq!(
            view(&mut p).viewer_mut().current_id(),
            Some(id_of(TALL)),
            "Right goes to the older one"
        );
        assert_eq!(scroll_of(&mut p), 2, "TALL keeps its scroll");
        assert_eq!(view(&mut p).items(), Some((2, 3)));

        assert!(view(&mut p).on_key(key(KeyCode::Left)));
        assert_eq!(view(&mut p).viewer_mut().current_id(), Some(id_of(FLOW)));
        assert_eq!(scroll_of(&mut p), 0);
        assert_eq!(view(&mut p).items(), Some((1, 3)));
    }

    #[test]
    fn left_from_the_newest_wraps_to_the_oldest_and_other_keys_are_not_used() {
        let mut p = panel();
        view(&mut p).open(id_of(TALL));
        view(&mut p).open(id_of(FLOW));
        assert!(
            view(&mut p).on_key(key(KeyCode::Left)),
            "Left from the newest wraps to the oldest"
        );
        assert_eq!(view(&mut p).viewer_mut().current_id(), Some(id_of(TALL)));
        assert!(
            view(&mut p).on_key(key(KeyCode::Right)),
            "Right from the oldest wraps to the newest"
        );
        assert_eq!(view(&mut p).viewer_mut().current_id(), Some(id_of(FLOW)));
        assert!(!view(&mut p).on_key(key(KeyCode::Char('x'))), "other keys are not used");
    }

    #[test]
    fn up_down_and_pages_scroll_within_the_rows() {
        let mut p = panel();
        view(&mut p).open(id_of(TALL));
        draw(&mut p, 60);
        assert!(view(&mut p).on_key(key(KeyCode::Up)));
        assert_eq!(scroll_of(&mut p), 0, "up at the top stays");
        view(&mut p).on_key(key(KeyCode::Down));
        assert_eq!(scroll_of(&mut p), 1);
        view(&mut p).on_key(key(KeyCode::Up));
        assert_eq!(scroll_of(&mut p), 0);
        view(&mut p).on_key(key(KeyCode::PageDown));
        let after_page = scroll_of(&mut p);
        assert!(after_page > 1, "a page is more than a row: {after_page}");
        view(&mut p).on_key(key(KeyCode::PageUp));
        assert_eq!(scroll_of(&mut p), 0);
        for _ in 0..200 {
            view(&mut p).on_key(key(KeyCode::Down));
        }
        let bottom = scroll_of(&mut p);
        view(&mut p).on_key(key(KeyCode::Down));
        assert_eq!(scroll_of(&mut p), bottom, "scroll stops at the last row");
    }

    #[test]
    fn wheel_scrolls_one_line_and_a_left_press_is_not_used() {
        let mut p = panel();
        view(&mut p).open(id_of(TALL));
        draw(&mut p, 60);
        let area = Rect::new(0, 0, 10, 10);
        let v = view(&mut p);
        assert!(v.on_mouse(wheel(MouseEventKind::ScrollDown), area, Wheel::default()));
        assert_eq!(v.viewer_mut().scroll(), 1, "one wheel event is one line");
        assert!(v.on_mouse(wheel(MouseEventKind::ScrollUp), area, Wheel::default()));
        assert_eq!(v.viewer_mut().scroll(), 0);
        let press = wheel(MouseEventKind::Down(MouseButton::Left));
        assert!(!v.on_mouse(press, area, Wheel::default()));
        assert_eq!(v.viewer_mut().scroll(), 0);
    }

    #[test]
    fn open_of_a_new_id_makes_it_current_and_select_finds_opened_ones() {
        let mut p = panel();
        let v = view(&mut p);
        v.open(id_of(FLOW));
        v.open(id_of(TALL));
        assert_eq!(v.viewer_mut().current_id(), Some(id_of(TALL)));
        v.open(id_of(FLOW));
        assert_eq!(v.viewer_mut().count(), 2, "an opened diagram is not listed twice");
        assert_eq!(v.count(), 2, "nor in the tab's list");
        assert_eq!(v.items(), Some((2, 2)), "the first one is shown again at its place");
        assert_eq!(v.viewer_mut().current_id(), Some(id_of(FLOW)));
        assert!(v.select(id_of(TALL)));
        assert_eq!(v.viewer_mut().current_id(), Some(id_of(TALL)));
        assert!(
            !v.select(id_of("```mermaid\nflowchart TD\n  Z --> Y\n```")),
            "never opened"
        );
    }

    #[test]
    fn wanted_width_is_the_shown_diagram_only() {
        let mut v = DiagramsView::default();
        assert_eq!(v.wanted_width(60), None);
        v.open(id_of(FLOW));
        let width = v.viewer.diagram().map(|d| d.width);
        assert!(width.is_some());
        assert_eq!(
            v.wanted_width(60),
            width.map(|w| w + DIVIDER_COLS),
            "the chart plus the divider"
        );
        v.show_image(&png_image(8));
        assert_eq!(v.wanted_width(60), None, "an image asks for no width");
    }

    /// The flowchart of the panel review example: its `Redirect to sign-in` box is the widest row.
    const REDIRECT: &str = "```mermaid\nflowchart TD\n    A[Client request] --> B{Session valid?}\n    B -->|yes| C[Load session]\n    B -->|no| D[Redirect to sign-in]\n    C --> E[Render page]\n```\n";

    /// Draws the Canvas tab with `fence` open at `total` columns, `height` rows: the screen as cells.
    fn screen_of(fence: &str, total: u16, height: u16) -> (SidePanel, Buffer) {
        let mut p = panel();
        view(&mut p).open_newest(fence, 200);
        let w = p.width(total, 60);
        let mut buf = Buffer::empty(Rect::new(0, 0, total, height));
        p.render(
            Rect::new(total - w, 0, w, height),
            &mut buf,
            &Theme::default(),
            Instant::now(),
        );
        (p, buf)
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    #[test]
    fn chart_fits_the_column_at_120_columns() {
        let total = 120;
        let (mut p, buf) = screen_of(REDIRECT, total, 30);
        let w = p.width(total, 60);
        let d_width = view(&mut p).viewer().diagram().map(|d| d.width).expect("shown");
        assert_eq!(
            w,
            d_width + DIVIDER_COLS,
            "the column is the chart and the divider, not narrower"
        );
        let last = total - 1;
        let y = (0..30)
            .find(|&y| row_text(&buf, y).contains("Redirect to sign-in"))
            .expect("box row");
        assert_eq!(
            buf[(last, y)].symbol(),
            "│",
            "the box's right border is drawn: {}",
            row_text(&buf, y)
        );
        assert_eq!(buf[(last, y - 1)].symbol(), "┐", "the box's top-right corner is drawn");
        assert_eq!(
            buf[(last, y + 1)].symbol(),
            "┘",
            "the box's bottom-right corner is drawn"
        );
        // No cell of the chart is drawn in the divider's column or left of the body.
        for y in 0..30 {
            assert_eq!(
                buf[(total - w, y)].symbol(),
                "┃",
                "row {y}: the divider stays at the column's left edge"
            );
        }
    }

    #[test]
    fn chart_text_uses_the_text_colour_not_the_code_colour() {
        let (_p, buf) = screen_of(REDIRECT, 120, 30);
        let theme = Theme::default();
        let y = (0..30)
            .find(|&y| row_text(&buf, y).contains("Redirect"))
            .expect("box row");
        let x = (0..120)
            .find(|&x| buf[(x, y)].symbol() == "R")
            .expect("the R of Redirect");
        assert_eq!(
            buf[(x, y)].fg,
            theme.color(Token::Text),
            "diagram ink is the text token"
        );
        assert_ne!(
            theme.color(Token::Text),
            theme.color(Token::MdCodeBlock),
            "not the yellow-green code colour"
        );
    }

    #[test]
    fn hint_line_is_the_foot_of_the_body_and_dim() {
        let (_p, buf) = screen_of(REDIRECT, 120, 14);
        let theme = Theme::default();
        let hint = "ctrl+drag pans";
        let y = (0..14).find(|&y| row_text(&buf, y).contains(hint)).expect("hint row");
        // Rows of a 14-row column: 0 header, 1 rule, 2..=11 body, 12 rule, 13 key hint. The hint is the last body row.
        assert_eq!(
            y,
            11,
            "the hint sits on the body's last row, above the rule: {}",
            row_text(&buf, y)
        );
        let text = row_text(&buf, y);
        let byte = text.find(hint).expect("the hint");
        let x = u16::try_from(text.get(..byte).expect("a char boundary").chars().count()).expect("a column");
        assert_eq!(buf[(x, y)].fg, theme.color(Token::Dim));
        assert!(
            row_text(&buf, 12).contains("─"),
            "the rule is below the hint: {}",
            row_text(&buf, 12)
        );
    }

    #[test]
    fn hint_is_cut_with_an_ellipsis_when_narrow() {
        let mut v = DiagramsView::default();
        v.open(id_of(FLOW));
        let theme = Theme::default();
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 4));
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: crate::prompt_frame::icons::IconMode::Unicode,
        };
        v.render(Rect::new(0, 0, 12, 4), &mut buf, &cx);
        let last = row_text(&buf, 3);
        let hint = last.trim_end().trim_end_matches('▸').trim_end_matches('◂').trim_end();
        assert!(hint.starts_with("ctrl+dr"), "{last:?}");
        assert!(hint.ends_with('…'), "{last:?}");
        assert!(!last.contains("pans"), "the cut hint drops its end: {last:?}");
    }

    #[test]
    fn a_scrolled_image_is_drawn_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut p = panel();
            let v = view(&mut p);
            v.set_images(
                ImageMode::Auto,
                Caps {
                    kitty: false,
                    sixel: false,
                    color: true,
                    truecolor: true,
                },
            );
            // A 16 x 64 picture: taller than the body at these widths, so it scrolls.
            let img = RgbImage::from_fn(16, 64, |_, y| {
                let v = u8::try_from(y * 4).unwrap_or(u8::MAX);
                Rgb([v, 255 - v, 90])
            });
            let mut bytes = Vec::new();
            DynamicImage::ImageRgb8(img)
                .write_to(&mut io::Cursor::new(&mut bytes), ImageFormat::Png)
                .expect("encode");
            view(&mut p).show_image(&ImageContent {
                data: STANDARD.encode(bytes),
                mime_type: "image/png".into(),
            });
            let is_cells = |c: &str| c == "▀" || c == "▄";
            let first_row = |buf: &Buffer| {
                (0..10)
                    .find(|&y| (0..total).any(|x| is_cells(buf[(x, y)].symbol())))
                    .expect("the picture is drawn")
            };
            let mut before = draw_buf(&mut p, total);
            let drawn = |buf: &Buffer| (0..10).any(|y| (0..total).any(|x| is_cells(buf[(x, y)].symbol())));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !drawn(&before) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
                before = draw_buf(&mut p, total);
            }
            let top = first_row(&before);
            view(&mut p).on_key(key(KeyCode::Down));
            view(&mut p).on_key(key(KeyCode::Down));
            view(&mut p).on_key(key(KeyCode::Down));
            let after = draw_buf(&mut p, total);

            let w = p.width(total, 65);
            let cols = total - w..total;
            // Natural row 3 is the first body row after three presses: the same cells, three rows up.
            for x in cols {
                let shifted = (
                    before[(x, top + 3)].symbol(),
                    before[(x, top + 3)].fg,
                    before[(x, top + 3)].bg,
                );
                let now = (after[(x, top)].symbol(), after[(x, top)].fg, after[(x, top)].bg);
                assert_eq!(
                    now, shifted,
                    "{total} columns: the window is three rows down at column {x}"
                );
            }
            let header: String = (0..total).map(|x| after[(x, 0)].symbol()).collect();
            // At 36 columns the divider's second column leaves no room for the title; the glyph stays.
            assert!(
                header.contains('D') || (total == 36 && header.contains('◇')),
                "{total}: {header:?}"
            );
            let rows: Vec<String> = (0..10)
                .map(|y| (0..total).map(|x| after[(x, y)].symbol()).collect())
                .collect();
            assert!(
                rows.iter().any(|r| r.contains("[image")),
                "the label is on the foot: {rows:#?}"
            );
        }
    }

    thread_local! {
        /// The paths the recording opener was asked to open on this test's thread, in order (each test runs on its own
        /// thread, so parallel tests do not see each other's).
        static OPENED: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the opener's type returns a Result, as the system viewer's does"
    )]
    fn record_open(path: &Path) -> io::Result<()> {
        OPENED.with_borrow_mut(|opened| opened.push(path.to_path_buf()));
        Ok(())
    }

    fn png_image(w: u32) -> ImageContent {
        let mut bytes = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(w, 4, Rgb([9, 9, 9])))
            .write_to(&mut io::Cursor::new(&mut bytes), ImageFormat::Png)
            .expect("encode");
        ImageContent {
            data: STANDARD.encode(bytes),
            mime_type: "image/png".into(),
        }
    }

    /// Every type the system viewer knows is written under its own extension.
    #[test]
    fn o_opens_each_type_of_image_under_its_extension() {
        let mut p = panel();
        view(&mut p).opener = record_open;
        for (mime, extension) in [("image/jpeg", "jpg"), ("image/gif", "gif"), ("image/webp", "webp")] {
            let image = ImageContent {
                data: STANDARD.encode(mime),
                mime_type: mime.into(),
            };
            view(&mut p).show_image(&image);
            assert!(view(&mut p).on_key(key(KeyCode::Char('o'))), "{mime}");
            let opened = OPENED.with_borrow_mut(Vec::pop).expect("a file was opened");
            assert_eq!(opened.extension().and_then(|e| e.to_str()), Some(extension));
            std::fs::remove_file(&opened).expect("cleanup");
        }
    }

    // The picture is decoded off the screen's thread and nothing wakes the screen for it: without frames of its own an
    // opened image stayed blank until a key was pressed (live test, 2 January 2027).
    #[test]
    fn a_shown_image_asks_for_frames_until_its_picture_is_taken() {
        let mut p = panel();
        view(&mut p).set_images(
            ImageMode::Auto,
            Caps {
                kitty: true,
                sixel: false,
                color: true,
                truecolor: true,
            },
        );
        view(&mut p).show_image(&png_image(8));
        let start = Instant::now();
        draw_buf(&mut p, 200);
        assert_eq!(
            view(&mut p).deadline_shown(start, true),
            Some(start + Duration::from_millis(motion::FRAME_MS)),
            "the next frame"
        );
        assert_eq!(
            view(&mut p).deadline_shown(start, false),
            None,
            "a hidden tab asks for none"
        );
        assert!(!view(&mut p).tick_shown(start, false));
        while view(&mut p).tick_shown(Instant::now(), true) {
            assert!(start.elapsed() < Duration::from_secs(10), "the picture arrives");
            thread::sleep(Duration::from_millis(2));
            draw_buf(&mut p, 200);
        }
        assert_eq!(view(&mut p).deadline_shown(start, true), None);
        assert!(view(&mut p).shows_picture(), "the picture is on the terminal");
    }

    #[test]
    fn an_image_the_terminal_cannot_draw_says_so_and_o_or_enter_opens_it() {
        let mut p = panel();
        view(&mut p).set_images(
            ImageMode::Auto,
            Caps {
                kitty: false,
                sixel: false,
                color: false,
                truecolor: false,
            },
        );
        let image = png_image(8);
        view(&mut p).show_image(&image);
        let rows = draw(&mut p, 200);
        assert!(rows.iter().any(|r| r.contains("[image: image/png")), "{rows:#?}");
        assert!(
            rows.iter().any(|r| r.contains("This terminal shows no images."))
                && rows.iter().any(|r| r.contains("[image: image/png")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains("[open o]")), "{rows:#?}");
        // A narrow column keeps the reason whole and the key in sight.
        let narrow = draw(&mut p, 100);
        let all: Vec<&str> = narrow
            .iter()
            .filter_map(|r| r.split('┃').next_back())
            .map(str::trim)
            .collect();
        let all = all.join(" ");
        assert!(
            all.contains("This terminal shows no images.") && all.contains("[open o]"),
            "{narrow:#?}"
        );
        view(&mut p).opener = record_open;
        assert!(view(&mut p).on_key(key(KeyCode::Char('o'))));
        let opened = OPENED.with_borrow_mut(Vec::pop).expect("a file was opened");
        assert_eq!(opened.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(
            std::fs::read(&opened).expect("the written file"),
            STANDARD.decode(&image.data).expect("base64")
        );
        std::fs::remove_file(&opened).expect("cleanup");

        // With the setting off, the first row names the setting instead; Enter opens the image too.
        view(&mut p).set_images(ImageMode::Off, Caps::default());
        view(&mut p).show_image(&png_image(9));
        let rows = draw(&mut p, 200);
        assert!(rows.iter().any(|r| r.contains("Images are off")), "{rows:#?}");
        assert!(view(&mut p).on_key(key(KeyCode::Enter)));
        let opened = OPENED.with_borrow_mut(Vec::pop).expect("a file was opened");
        std::fs::remove_file(&opened).expect("cleanup");
    }

    /// The caps a herdr pane on Windows gets with no query (`TERM` stays `xterm-256color`), as `detect` builds them.
    fn herdr_windows_caps() -> Caps {
        let hint = env_hint(
            |key| match key {
                "TERM" => Some("xterm-256color".to_owned()),
                "TERM_PROGRAM" => Some("herdr".to_owned()),
                _ => None,
            },
            true,
        );
        Caps {
            kitty: hint.kitty,
            sixel: false,
            color: hint.color,
            truecolor: hint.truecolor,
        }
    }

    #[test]
    fn herdr_on_windows_draws_the_image_as_half_blocks_and_o_opens_it() {
        let mut p = panel();
        view(&mut p).set_images(ImageMode::Auto, herdr_windows_caps());
        view(&mut p).show_image(&png_image(8));
        let total = 60;
        let drawn = |buf: &Buffer| (0..10).any(|y| (0..total).any(|x| buf[(x, y)].symbol() == "▀"));
        let mut buf = draw_buf(&mut p, total);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !drawn(&buf) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
            buf = draw_buf(&mut p, total);
        }
        assert!(drawn(&buf), "the Canvas area is drawn with half blocks, not left empty");

        view(&mut p).opener = record_open;
        assert!(view(&mut p).on_key(key(KeyCode::Char('o'))));
        let opened = OPENED.with_borrow_mut(Vec::pop).expect("a file was opened");
        assert_eq!(opened.extension().and_then(|e| e.to_str()), Some("png"));
        std::fs::remove_file(&opened).expect("cleanup");
    }

    #[test]
    fn o_and_enter_are_not_taken_by_a_diagram() {
        let mut p = panel();
        view(&mut p).open(id_of(FLOW));
        assert!(!view(&mut p).on_key(key(KeyCode::Char('o'))));
        assert!(!view(&mut p).on_key(key(KeyCode::Enter)));
    }

    #[test]
    fn no_hint_without_a_diagram() {
        let mut p = panel();
        // Wide enough that a hint would be drawn whole.
        let rows = draw(&mut p, 200);
        assert!(!rows.iter().any(|r| r.contains("other diagrams")), "{rows:#?}");
        assert!(!rows.iter().any(|r| r.contains("←/→")), "{rows:#?}");
    }

    #[test]
    fn the_row_over_the_canvas_counts_its_items_and_its_buttons_step_them() {
        let mut p = panel();
        view(&mut p).open(id_of(FLOW));
        view(&mut p).show_image(&png_image(8));
        let row_of = |buf: &Buffer| (0..10).find(|&y| row_text(buf, y).contains("item 1 of 2"));
        let buf = draw_buf(&mut p, 120);
        let y = row_of(&buf).expect("the newest item is the first of two");
        let x = (0..120).find(|&x| buf[(x, y)].symbol() == "›").expect("the button on");
        p.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(view(&mut p).items(), Some((2, 2)));
    }
}

#[cfg(test)]
mod pan_tests;
