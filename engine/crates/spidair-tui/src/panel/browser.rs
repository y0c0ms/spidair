//! Browser live view for the panel: [`BrowserView`] takes the browser frame stream (wire v1 envelope, session protocol 2,
//! see `docs/engine/PANEL-VIEWS.md` section 4), draws the newest frame through an [`ImageView`], and sends the operator's
//! input back to the browser: mouse, wheel, keys, paste, navigation.
//!
//! The view does not tick. Feed it the events of a `spidair_browser_view::ViewClient` with [`BrowserView::apply`],
//! draw it with [`BrowserView::render`], and sleep until the next frame is due from [`BrowserView::last_frame_at`].
//! Frames with a `seq` not above the last accepted one are dropped; a frame's JPEG is decoded by the image worker, never
//! on the UI thread.
//!
//! # The column rule
//!
//! The app shows the view in the right column when [`BrowserView::shown`] says so: the stream is active AND one of
//!
//! - the view is pinned: the browser tool opened it ([`BrowserView::pin`], from `BrowserRequest::Open`), or
//! - the agent drives the browser and auto-open is on (`panel.autoOpenBrowser`), or
//! - the operator has control: a `hello` or `status` with `reason: user`, the agent is paused until resume.
//!
//! A `status` with `driving: false` and `reason: stop` closes an auto-opened column, but not a pinned one. The end of the
//! stream closes it ([`BrowserView::end`]), and so does the tool's close (which also unpins). The diagram viewer takes
//! the column over the browser view while it is open (the app checks that).
//!
//! # Input
//!
//! The image has focus after a left press in it ([`Focus::View`]). With the view focused, [`BrowserView::key`] sends
//! keys to the page; Esc releases the focus (the prompt gets the keys again); Ctrl+R reloads; Alt+Left and Alt+Right go
//! back and forward; a paste goes to the page as text. The app decides Ctrl+X (stop while driving, resume while
//! paused: [`BrowserView::control`]), F6, Ctrl+L and Ctrl+C before this view sees a key.
//!
//! # The URL bar
//!
//! The header's first row is the toolbar: back, forward, reload and pick buttons, then the URL field (see [`header`]).
//! The field always shows the current URL (cut in the middle when long), or a dim `Search or type a URL`. A left click
//! on it, `p` on the side panel's Browser tab (the tab's own key, as `p` is the Files tab's path row: see
//! `panel::side::browser`), F6, or Ctrl+L (while the page view or the URL line has the keys; else Ctrl+L stays
//! `/model`) focuses the URL line ([`Focus::Url`]), with or without a stream. Keys typed there never reach the page or
//! the prompt (Ctrl+C is the app's); `backspace`, `delete`, the arrows, Home/End and Ctrl+U (which empties the row)
//! edit it, because retyping an address is otherwise a hold on a key. Esc drops the edit and returns the focus to where
//! it was (the prompt or the page). Enter runs
//! [`url::normalize`]: an address gets `https://` when it has no scheme, other text becomes a search (the
//! `panel.browserSearchUrl` template, see [`BrowserView::set_search_url`]), and a scheme other than `http(s)` is an
//! error in the foot. With a stream, Enter sends `navigate` and focuses the page. Without one the URL is kept pending, the
//! view is `opening`, and the app takes an open request with [`BrowserView::take_open_request`] (the host opens the
//! browser, see `AppCommand::OpenBrowser`); the stream's `hello` then queues the `navigate` for the pending URL
//! ([`BrowserView::take_queued_input`]). A failed open ([`BrowserView::open_failed`]) is shown in the body until the next
//! Enter. Without a stream the body is a hint (`Type a URL above (F6) to open the browser.`), or `Opening the
//! browser…`.
//!
//! The reload button is a spinner while a navigation was sent and no `nav` or frame came since, or the browser is
//! opening. Buttons and the field highlight under the pointer ([`BrowserView::mouse`] takes the pointer's moves); a
//! disabled button (no history that way, or no stream for reload and pick) is dim and does nothing. The foot row (below
//! the page) shows, in this order: the URL line's error, the last refused input's error (`No page in view: rebuild the
//! fork (spidair browser setup)` for an old fork), the agent's caption, or a dim key hint.
//!
//! Pick mode (the element picker): the header's picker button or Ctrl+E (with the view focused) toggles it, and it sends
//! `pick` on the feed. While it is on the page highlights the element under the pointer, the view sends no mouse input
//! (a click is the daemon's), and Esc cancels it (`pick` off). A `picked` event inserts the element's text into the
//! prompt at its cursor (see [`element_text`]) and ends pick mode. Pick mode works with the prompt focused too.
//!
//! Ctrl+X resumes whenever the stream is paused (`reason` stop or user), even with the column closed: a stop closes an
//! auto-opened column, and the resume key stays live through the paused stream. After a resume the column stays closed
//! unless the column rule opens it (the agent driving again, or the operator's control).
//!
//! A terminal cell maps to a page point by its centre within the picture (see [`geometry`]). A press outside the picture
//! is not sent; a drag or release that leaves it is clamped to its edge; a wheel outside it is not sent. The header's
//! back, forward and reload buttons send history back, forward and reload when they are enabled (from the last `nav`).
//!
//! Every input carries an id; [`BrowserView::last_input_latency`] is the time from sending the last acknowledged one to
//! its ack (the report's figure, not drawn).
//!
//! # Tab bar
//!
//! For the side tabs: [`BrowserView::tab_label`] (`"browser"`), [`BrowserView::tab_meta`] (the URL's host, or empty
//! before the first frame) and [`BrowserView::is_loading`] (a navigation was sent and no `nav` or frame came since).
//! The driving or takeover state is not in the header: it is the tab's badge, [`BrowserView::badge`]. The side panel's
//! Browser tab draws it as its dot while the tab is not current (see `panel::side::browser`).

mod geometry;
mod header;
mod keys;
mod proto;
mod render;
mod url;
mod viewport;

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::text::slice_or_empty;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton as TermButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use spidair_browser_view::{Direction, MouseAction, MouseButton, ViewInput};

pub use header::Look;
pub use proto::{CaptionPhase, Frame, PauseReason, ViewEvent, stop_text};
pub use url::UrlLine;
pub use viewport::{Viewport, ViewportSync, dpr_override, viewport_for};

use super::image::{Caps, Format, ImageMode, ImageView, drawn_rect};
use crate::panel::settings::DEFAULT_SEARCH_URL;
use crate::panel::wheel::{BROWSER_PX_PER_LINE, Wheel};
use crate::theme::Theme;
use geometry::{Button, FIELD_OFFSET, cell_to_css, clamp_to, header_button, page_size};
use header::Hover;

/// Shown in the image area while the stream is up and no frame has arrived (drawn by [`render`], its own module).
const WAITING: &str = "waiting for the browser…";
/// The body without a stream.
const IDLE_HINT: &str = "Type a URL above (F6) to open the browser.";
/// The body while the browser opens.
const OPENING: &str = "Opening the browser";
/// What an old fork answers to an input sent with no page open; the foot says how to fix it.
const NO_PAGE_ERROR: &str = "no page in view";
/// The foot's text for [`NO_PAGE_ERROR`].
const NO_PAGE_FOOT: &str = "No page in view: rebuild the fork (spidair browser setup)";
/// The foot's text for a refusal that carried no words.
const REFUSED_FOOT: &str = "The page did not open.";
/// The colours of [`BrowserView::render`] without a [`Look`].
static DEFAULT_THEME: LazyLock<Theme> = LazyLock::new(Theme::default);
/// After a frame arrives, the view redraws for this long: the image worker decodes off the UI thread, and the redraw
/// that shows the decoded frame comes from the app's tick inside this window.
const DECODE_WINDOW: Duration = Duration::from_millis(250);
/// Sent inputs remembered for their ack; an older one is forgotten (its ack then times nothing).
const SENT_KEPT: usize = 64;

/// The column width for a `total`-column terminal: `max_width_pct` percent of it (the settings' cap).
pub fn panel_width(total: u16, max_width_pct: u16) -> u16 {
    let cols = u32::from(total) * u32::from(max_width_pct) / 100;
    u16::try_from(cols).unwrap_or(u16::MAX)
}

/// Where the keys go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Focus {
    /// The prompt (the editor) has the keys. The view is shown but not focused.
    Prompt,
    /// The view has the keys: they go to the page.
    View,
    /// The URL line has the keys.
    Url(UrlLine),
}

/// What Ctrl+X asks of the stream: stop the agent while it drives, resume it while it is paused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// The agent is driving: send the stop command (once per stream until the agent runs again).
    Stop,
    /// The agent is paused (stopped or taken by the operator): send the resume command.
    Resume,
}

/// The column's settings: whether driving opens it, and whether the browser tool pinned it open.
#[derive(Debug, Clone, Copy)]
struct Column {
    auto_open: bool,
    /// The browser tool opened the view: the column shows whatever the agent does (see the module docs).
    pinned: bool,
}

/// Whether history back and forward are possible, from the newest `nav`.
#[derive(Debug, Clone, Copy, Default)]
struct Nav {
    back: bool,
    forward: bool,
}

/// The tab's badge state: what the agent and the operator do with the browser. The side tabs' dot badge reads it through
/// [`BrowserView::badge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserBadge {
    /// The agent drives the browser.
    Driving,
    /// The operator took the browser (`reason: user`): the agent is paused until resume.
    Takeover,
    /// The operator stopped the agent (`reason: stop`).
    Stopped,
    /// No badge: the agent is not driving and not paused.
    None,
}

/// The prompt text of a picked element: `[element: <ref> · css: <css>]`, or `[element: css: <css>]` when the page gave no
/// ref.
pub fn element_text(ref_: &str, css: &str) -> String {
    if ref_.is_empty() {
        format!("[element: css: {css}]")
    } else {
        format!("[element: {ref_} · css: {css}]")
    }
}

/// The live view of one browser tab: the newest frame, its URL and title, the caption of the agent's current step,
/// whether the agent is driving, and the operator's focus and input.
pub struct BrowserView {
    image: ImageView,
    url: String,
    title: String,
    last_seq: Option<u64>,
    caption: Option<String>,
    driving: bool,
    last_frame_at: Option<Instant>,
    /// The stream from its `hello` to its end; `None` between streams.
    session: Option<Session>,
    /// The column settings: auto-open and the pin (see the module docs).
    column: Column,
    /// Pixel size of the newest accepted frame (what the picture is fitted from).
    image_px: Option<(u32, u32)>,
    /// Page size in CSS pixels of the newest accepted frame (what the picture's cells map onto).
    page: Option<(u32, u32)>,
    nav: Nav,
    /// A navigation was sent and no `nav` or frame came since.
    loading: bool,
    focus: Focus,
    /// The column's rectangle as last drawn (the header row is its first row).
    area: Rect,
    /// The image body as last drawn: the header and the caption row are not part of it.
    body: Rect,
    /// The button of the press in the picture, until its release.
    pressed: Option<MouseButton>,
    /// Where on the page that press was last, for the release of one whose `Up` never came.
    pressed_at: (f64, f64),
    /// Pick mode is on (see the module docs).
    picking: bool,
    /// The spinner's clock starts here.
    epoch: Instant,
    /// The search URL template of the URL bar (see [`url::search_template`]).
    search_url: String,
    /// What the pointer is over in the header.
    hover: Option<Hover>,
    /// The hover changed since the app last looked ([`BrowserView::take_redraw`]).
    redraw: Redraw,
    /// Where Esc returns the focus from the URL line: [`Focus::View`] when it was opened from the page, else the prompt.
    url_return: Focus,
    /// A URL was entered with no stream: the browser is opening and this is navigated to on the `hello`.
    pending_url: Option<String>,
    /// An open request for the app to take ([`BrowserView::take_open_request`]).
    open_request: Option<String>,
    /// Why the last open failed, shown in the body until the next Enter.
    open_error: Option<String>,
    /// The foot's message for the last refused input (an old fork with no page).
    ack_error: Option<String>,
    /// An input queued by the view itself (the pending URL's navigate), for the app to send.
    queued: Option<(u64, ViewInput)>,
    /// A change of pick mode not yet sent: the app takes it with [`BrowserView::take_pick_request`].
    pick_request: Option<bool>,
    /// The prompt text of the element the last `picked` event named, until the app takes it.
    picked: Option<String>,
    /// The id of the last input sent (ids count from 1).
    last_id: u64,
    /// The id of the last navigation sent (navigate, history, reload): a refusal of that one is a page that did not
    /// open, and the foot says so (see [`BrowserView::note_refusal`]).
    last_navigation: Option<u64>,
    /// Sent inputs waiting for their ack: id and send time.
    sent: Vec<(u64, Instant)>,
    latency: Option<Duration>,
}

/// Whether the header changed since the app last looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Redraw {
    Clean,
    Changed,
}

/// One stream's state.
#[derive(Debug, Clone, Copy)]
struct Session {
    /// Why the agent is not driving, while the operator stopped it or took the browser.
    reason: Option<PauseReason>,
    /// The stop command was sent and the agent has not driven again: a second stop is not sent.
    stop_sent: bool,
}

impl BrowserView {
    /// A view for `mode` on the detected terminal.
    pub fn new(mode: ImageMode) -> Self {
        Self::with_image(ImageView::new(mode))
    }

    /// A view for `mode` on a terminal with `caps`.
    pub fn with_caps(mode: ImageMode, caps: Caps) -> Self {
        Self::with_image(ImageView::with_caps(mode, caps))
    }

    fn with_image(image: ImageView) -> Self {
        Self {
            image,
            url: String::new(),
            title: String::new(),
            last_seq: None,
            caption: None,
            driving: false,
            last_frame_at: None,
            session: None,
            column: Column {
                auto_open: true,
                pinned: false,
            },
            image_px: None,
            page: None,
            nav: Nav::default(),
            loading: false,
            focus: Focus::Prompt,
            area: Rect::default(),
            body: Rect::default(),
            pressed: None,
            pressed_at: (0.0, 0.0),
            picking: false,
            epoch: Instant::now(),
            search_url: DEFAULT_SEARCH_URL.to_owned(),
            hover: None,
            redraw: Redraw::Clean,
            url_return: Focus::Prompt,
            pending_url: None,
            open_request: None,
            open_error: None,
            ack_error: None,
            queued: None,
            pick_request: None,
            picked: None,
            last_id: 0,
            last_navigation: None,
            sent: Vec::new(),
            latency: None,
        }
    }

    /// Whether driving opens the column (`panel.autoOpenBrowser`; on by default).
    pub fn set_auto_open(&mut self, on: bool) {
        self.column.auto_open = on;
    }

    /// Sets the search URL template of the URL bar (`panel.browserSearchUrl`); one without `{query}`, or not `http(s)`,
    /// is replaced by the default when text is searched.
    pub fn set_search_url(&mut self, template: &str) {
        template.clone_into(&mut self.search_url);
    }

    /// Pins the view: the column shows while the stream is active, whatever the agent does (the browser tool's open).
    pub fn pin(&mut self) {
        self.column.pinned = true;
    }

    /// True while the column is drawn: a stream is active and the column rule wants it (see the module docs). The app
    /// also checks that the diagram viewer is not open over it.
    pub fn shown(&self) -> bool {
        self.session.is_some_and(|s| {
            self.column.pinned || (self.driving && self.column.auto_open) || s.reason == Some(PauseReason::User)
        })
    }

    /// True between `hello` and the end of the stream.
    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    /// Whether the agent is driving the browser (from `hello` and `status`).
    pub fn is_driving(&self) -> bool {
        self.driving
    }

    /// Why the agent is paused, while it is: [`PauseReason::Stop`] or [`PauseReason::User`].
    pub fn pause_reason(&self) -> Option<PauseReason> {
        self.session.as_ref().and_then(|s| s.reason)
    }

    /// The caption of the agent's current step, as the server sent it.
    pub fn caption(&self) -> Option<&str> {
        self.caption.as_deref()
    }

    /// URL of the newest accepted frame (or of the newest `nav`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Title of the newest accepted frame (or of the newest `nav`).
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether history back is possible (from the newest `nav`).
    pub fn can_go_back(&self) -> bool {
        self.nav.back
    }

    /// Whether history forward is possible (from the newest `nav`).
    pub fn can_go_forward(&self) -> bool {
        self.nav.forward
    }

    /// Ends the stream: the column closes, the session and the pin are cleared, the focus is released, and inputs still
    /// waiting for an ack are forgotten. The image stays until the next stream's first frame.
    pub fn end(&mut self) {
        self.session = None;
        self.column.pinned = false;
        self.driving = false;
        self.caption = None;
        self.last_seq = None;
        if !matches!(self.focus, Focus::Url(_)) {
            self.focus = Focus::Prompt;
        }
        self.pressed = None;
        self.loading = false;
        self.ack_error = None;
        self.hover = None;
        if self.pending_url.take().is_some() {
            // The stream went away before the browser said hello: the open did not work out.
            self.open_error = Some("The browser closed before it opened.".to_owned());
        }
        self.nav = Nav::default();
        self.sent.clear();
        self.last_navigation = None;
        self.picking = false;
        self.pick_request = None;
        self.picked = None;
    }

    /// What Ctrl+X does now: [`Control::Stop`] while the agent drives (once per stream), [`Control::Resume`] while it is
    /// paused, `None` otherwise (and for a second stop).
    pub fn control(&mut self) -> Option<Control> {
        let session = self.session.as_mut()?;
        if self.driving {
            if session.stop_sent {
                return None;
            }
            session.stop_sent = true;
            Some(Control::Stop)
        } else if session.reason.is_some() {
            session.stop_sent = false;
            Some(Control::Resume)
        } else {
            None
        }
    }

    /// The kitty escapes to write after the frame is flushed (see [`ImageView::take_pending_write`]).
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        self.image.take_pending_write()
    }

    /// The column is not drawn: removes its kitty image from the terminal (see [`ImageView::hide`]) and forgets the
    /// image area, so no viewport is sized from a column that is not there.
    pub fn hide(&mut self) {
        self.image.hide();
        self.body = Rect::default();
    }

    /// The image area as last drawn: the column's rows without its header and caption row. `None` while the column is
    /// not drawn (its viewport is sized from this).
    pub fn image_area(&self) -> Option<Rect> {
        (!self.body.is_empty()).then_some(self.body)
    }

    /// True while a frame that arrived recently may still be decoding: the app redraws until the decoded frame shows.
    pub fn decoding_at(&self, now: Instant) -> bool {
        self.last_frame_at
            .is_some_and(|t| now.saturating_duration_since(t) < DECODE_WINDOW)
    }

    /// Applies one event from the view stream, at the current time (see [`BrowserView::apply_at`]).
    pub fn apply(&mut self, event: ViewEvent) {
        self.apply_at(event, Instant::now());
    }

    /// Applies one event from the view stream that arrived at `now`. `hello` starts a session, so the sequence check
    /// starts over. The column follows the column rule (see the module docs); `status` sets the driving state and the
    /// pause reason. A `start` caption sets the caption line and an `end` caption clears it. An `ack` closes the latency
    /// of its input; a `nav` sets the URL, title and the header's enabled buttons.
    pub fn apply_at(&mut self, event: ViewEvent, now: Instant) {
        match event {
            ViewEvent::Hello { driving, reason, .. } => {
                self.driving = driving;
                self.last_seq = None;
                self.session = Some(Session {
                    reason,
                    stop_sent: false,
                });
                self.open_error = None;
                if let Some(target) = self.pending_url.take() {
                    self.queued = Some(self.send(ViewInput::Navigate(target), now));
                }
            }
            ViewEvent::Frame(frame) => self.accept_frame(frame, now),
            ViewEvent::Caption { phase, text, .. } => {
                self.caption = match phase {
                    CaptionPhase::Start => Some(text),
                    CaptionPhase::End => None,
                };
            }
            ViewEvent::Status { driving, reason, .. } => {
                self.driving = driving;
                if let Some(s) = self.session.as_mut() {
                    s.reason = reason;
                    s.stop_sent &= !driving;
                }
            }
            ViewEvent::Ack { id, ok, error } => {
                if let Some(i) = self.sent.iter().position(|(sent, _)| *sent == id) {
                    let (_, at) = self.sent.remove(i);
                    self.latency = Some(now.saturating_duration_since(at));
                }
                if !ok {
                    self.loading = false;
                    let navigation = self.last_navigation == Some(id);
                    self.note_refusal(error.as_deref(), navigation);
                }
            }
            ViewEvent::Picked { ref_, css, .. } => {
                if self.picking {
                    self.set_picking(false);
                    self.picked = Some(element_text(&ref_, &css));
                }
            }
            ViewEvent::Nav {
                url,
                title,
                can_back,
                can_forward,
                ..
            } => {
                self.url = url;
                self.ack_error = None;
                self.title = title.unwrap_or_default();
                self.nav = Nav {
                    back: can_back,
                    forward: can_forward,
                };
                self.loading = false;
            }
        }
        if !self.shown() {
            // The URL line works without a stream: only the page's focus goes.
            if self.focus == Focus::View {
                self.focus = Focus::Prompt;
            }
            self.set_picking(false);
        }
    }

    /// An input was refused with `error`: the foot says so until a page arrives. An old fork with no page open gets its
    /// own message for any input. A refused `navigation` (navigate, history, reload) shows the fork's words: it used to
    /// leave the body on its skeleton and the tab's icon shimmering, with nothing said. Other refused inputs (a click,
    /// a key while a page loads) say nothing.
    fn note_refusal(&mut self, error: Option<&str>, navigation: bool) {
        let text = match error {
            Some(e) if e.contains(NO_PAGE_ERROR) => NO_PAGE_FOOT.to_owned(),
            _ if !navigation => return,
            Some(e) if !e.trim().is_empty() => format!("The page did not open: {}", e.trim()),
            _ => REFUSED_FOOT.to_owned(),
        };
        self.ack_error = Some(text);
    }

    /// The refusal the foot shows (see [`BrowserView::note_refusal`]), until a frame, a navigation or a new Enter.
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        self.ack_error.as_deref()
    }

    fn accept_frame(&mut self, frame: Frame, now: Instant) {
        if self.last_seq.is_some_and(|last| frame.seq <= last) {
            return;
        }
        self.last_seq = Some(frame.seq);
        self.url = frame.url;
        self.ack_error = None;
        self.title = frame.title;
        self.page = page_size((frame.css_width, frame.css_height), (frame.width, frame.height));
        self.image_px = Some((frame.width, frame.height));
        self.loading = false;
        self.image.set_source(frame.jpeg, Format::Jpeg);
        self.last_frame_at = Some(now);
    }

    /// When the last accepted frame arrived. The caller sleeps until the next frame is due; `None` before the first.
    pub fn last_frame_at(&self) -> Option<Instant> {
        self.last_frame_at
    }

    /// The focus: who has the keys.
    pub fn focus(&self) -> &Focus {
        &self.focus
    }

    /// True while the view or the URL line has the keys (the prompt does not).
    pub fn has_focus(&self) -> bool {
        self.focus != Focus::Prompt
    }

    /// Focuses the URL line with the current URL (F6, Ctrl+L, a click on the field). It works with or without a stream.
    /// Esc later returns the focus to where it was now (the page or the prompt). Already focused: nothing changes.
    pub fn focus_url(&mut self) {
        if matches!(self.focus, Focus::Url(_)) {
            return;
        }
        self.url_return = if self.focus == Focus::View {
            Focus::View
        } else {
            Focus::Prompt
        };
        self.focus = Focus::Url(UrlLine::new(self.shown_url()));
    }

    /// The URL the field shows when not editing: the one being opened, else the page's.
    fn shown_url(&self) -> &str {
        self.pending_url.as_deref().unwrap_or(&self.url)
    }

    /// Whether the URL line has the keys.
    pub fn url_focused(&self) -> bool {
        matches!(self.focus, Focus::Url(_))
    }

    /// The URL to open the browser with, once: entered with no stream. The app sends it to the host
    /// (`AppCommand::OpenBrowser`).
    pub fn take_open_request(&mut self) -> Option<String> {
        self.open_request.take()
    }

    /// The input the view queued itself (the navigate to the pending URL after the `hello`), once, with its id. The app
    /// sends it on the feed.
    pub fn take_queued_input(&mut self) -> Option<(u64, ViewInput)> {
        self.queued.take()
    }

    /// The open failed: the pending URL is dropped and `message` shows in the body until the next Enter.
    pub fn open_failed(&mut self, message: impl Into<String>) {
        self.pending_url = None;
        self.open_request = None;
        self.open_error = Some(message.into());
    }

    /// True while the browser opens: a URL was entered with no stream and no `hello` came yet.
    pub fn is_opening(&self) -> bool {
        self.pending_url.is_some()
    }

    /// Whether the Browser tab needs the side column even with no stream: the URL line has the keys, the browser is
    /// opening, or a failed open's message is shown.
    pub fn wants_column(&self) -> bool {
        self.url_focused() || self.is_opening() || self.open_error.is_some()
    }

    /// Drops the URL line's focus back to the prompt (the column cannot be drawn, so the line would take keys unseen).
    pub fn leave_url(&mut self) {
        if self.url_focused() {
            self.focus = Focus::Prompt;
        }
    }

    /// True while the reload button shows its spinner: loading or opening.
    pub fn is_spinning(&self) -> bool {
        self.loading || self.is_opening()
    }

    /// Whether the header changed (the pointer moved onto or off a button) since the last call: the app redraws.
    pub fn take_redraw(&mut self) -> bool {
        std::mem::replace(&mut self.redraw, Redraw::Clean) == Redraw::Changed
    }

    /// The pointer left the column: nothing is hovered.
    pub fn clear_hover(&mut self) {
        self.set_hover(None);
    }

    fn set_hover(&mut self, hover: Option<Hover>) {
        if self.hover != hover {
            self.hover = hover;
            self.redraw = Redraw::Changed;
        }
    }

    /// Whether the button is enabled now: history needs the last `nav`'s direction, reload and pick need a stream.
    fn enabled(&self, button: Button) -> bool {
        match button {
            Button::Reload => self.is_active() || self.is_spinning(),
            Button::Pick => self.is_active(),
            Button::Back => self.nav.back,
            Button::Forward => self.nav.forward,
        }
    }

    /// What is under header column offset `offset`: an enabled button, or the field.
    fn hover_at(&self, offset: u16) -> Option<Hover> {
        match header_button(offset) {
            Some(button) => self.enabled(button).then_some(Hover::Button(button)),
            None => (offset >= FIELD_OFFSET).then_some(Hover::Field),
        }
    }

    /// Whether pick mode is on (see the module docs).
    pub fn picking(&self) -> bool {
        self.picking
    }

    /// Toggles pick mode: the header's picker button and Ctrl+E (with the view focused) call it. The change is queued for
    /// [`BrowserView::take_pick_request`].
    pub fn toggle_pick(&mut self) {
        let on = !self.picking;
        self.set_picking(on);
    }

    /// Leaves pick mode without an element (Esc). The `pick` off is queued for [`BrowserView::take_pick_request`].
    pub fn cancel_pick(&mut self) {
        self.set_picking(false);
    }

    /// The pick mode change to send as `pick` since the last call (`Some(on)`), if any.
    pub fn take_pick_request(&mut self) -> Option<bool> {
        self.pick_request.take()
    }

    /// The prompt text of the element the last `picked` event named (see [`element_text`]), once: the app inserts it.
    pub fn take_picked(&mut self) -> Option<String> {
        self.picked.take()
    }

    fn set_picking(&mut self, on: bool) {
        if self.picking == on {
            return;
        }
        self.picking = on;
        self.pressed = None;
        self.pick_request = Some(on);
    }

    /// The URL line while it has the focus.
    pub fn url_edit(&self) -> Option<&UrlLine> {
        match &self.focus {
            Focus::Url(line) => Some(line),
            _ => None,
        }
    }

    /// The round trip of the last acknowledged input: from its send to its `ack`. `None` before the first ack.
    pub fn last_input_latency(&self) -> Option<Duration> {
        self.latency
    }

    /// The tab bar's label of this view.
    pub fn tab_label(&self) -> &'static str {
        "browser"
    }

    /// The tab bar's detail: the host of the URL, or empty before the first frame.
    pub fn tab_meta(&self) -> String {
        host_of(&self.url)
    }

    /// True while a navigation (navigate, history or reload) was sent and no `nav` or frame came since.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// The tab's badge state: driving, the operator's takeover or stop, or none. The header does not show it (the side
    /// tabs' badge does; see the module docs).
    pub fn badge(&self) -> BrowserBadge {
        if self.driving {
            return BrowserBadge::Driving;
        }
        match self.pause_reason() {
            Some(PauseReason::Stop) => BrowserBadge::Stopped,
            Some(PauseReason::User) => BrowserBadge::Takeover,
            None => BrowserBadge::None,
        }
    }

    /// The picture's rectangle and the page size it shows, while a frame is drawn. The rectangle is
    /// [`drawn_rect`] of the frame's pixel size in the body (what [`ImageView`] draws, top-left aligned).
    fn drawn(&self) -> Option<(Rect, (u32, u32))> {
        let (w, h) = self.image_px?;
        let page = self.page?;
        let rect = drawn_rect(w, h, self.body);
        (!rect.is_empty()).then_some((rect, page))
    }

    fn in_header(&self, cell: (u16, u16)) -> bool {
        cell.1 == self.area.y && self.area.contains(Position::new(cell.0, cell.1))
    }

    /// Whether the column takes a mouse event at `column`, `row` now: a cell inside it, or the release or drag of a press
    /// that began in the picture (wherever the pointer went).
    pub fn takes_mouse(&self, column: u16, row: u16) -> bool {
        self.pressed.is_some() || self.area.contains(Position::new(column, row))
    }

    /// Whether `kind` is the drag or release of a press that began in the picture. Those are the page's wherever the
    /// pointer went, the header row included: a release the header took would leave the button held for good.
    fn holds(&self, kind: MouseEventKind) -> bool {
        matches!(kind, MouseEventKind::Drag(button) | MouseEventKind::Up(button) if self.pressed == Some(keys::button(button)))
    }

    /// Releases a press whose `Up` never came (a dialog that opened in between took it): called for a new press, or the
    /// view would take every later mouse event.
    pub fn release_lost_press(&mut self, now: Instant) -> Option<(u64, ViewInput)> {
        let button = self.pressed.take()?;
        let (x, y) = self.pressed_at;
        Some(self.send(
            ViewInput::Mouse {
                action: MouseAction::Up,
                x,
                y,
                button,
                click_count: 1,
                modifiers: 0,
            },
            now,
        ))
    }

    /// A mouse event over the column (see [`BrowserView::takes_mouse`]). A left press in the picture focuses the view and
    /// sends a press; a drag or release of that press sends its move or release, clamped to the picture; the wheel in
    /// the picture sends a wheel step (100 CSS pixels per notch). A press on the header's `<`, `>` or `r` sends history
    /// back, forward or reload when enabled. Anything else, and any press outside the picture, sends nothing. The
    /// returned input has an id for its ack. A wheel event scrolls `wheel.lines` lines of the page.
    pub fn mouse(&mut self, event: MouseEvent, now: Instant, wheel: Wheel) -> Option<(u64, ViewInput)> {
        let cell = (event.column, event.row);
        let modifiers = keys::modifier_bits(event.modifiers);
        if !self.holds(event.kind) && self.in_header(cell) {
            return self.header_mouse(event.kind, cell.0, now);
        }
        self.clear_hover();
        // Pick mode: no mouse input reaches the page (the header above still takes its buttons).
        if self.picking {
            return None;
        }
        match event.kind {
            MouseEventKind::Down(button) => {
                let (drawn, page) = self.drawn()?;
                let (x, y) = cell_to_css(cell, drawn, page)?;
                let button = keys::button(button);
                self.focus = Focus::View;
                self.pressed = Some(button);
                self.pressed_at = (x, y);
                Some(self.send(
                    ViewInput::Mouse {
                        action: MouseAction::Down,
                        x,
                        y,
                        button,
                        click_count: 1,
                        modifiers,
                    },
                    now,
                ))
            }
            MouseEventKind::Drag(button) if self.pressed == Some(keys::button(button)) => {
                let (drawn, page) = self.drawn()?;
                let (x, y) = cell_to_css(clamp_to(cell, drawn), drawn, page)?;
                self.pressed_at = (x, y);
                Some(self.send(
                    ViewInput::Mouse {
                        action: MouseAction::Move,
                        x,
                        y,
                        button: keys::button(button),
                        click_count: 1,
                        modifiers,
                    },
                    now,
                ))
            }
            MouseEventKind::Up(button) if self.pressed == Some(keys::button(button)) => {
                self.pressed = None;
                let (drawn, page) = self.drawn()?;
                let (x, y) = cell_to_css(clamp_to(cell, drawn), drawn, page)?;
                Some(self.send(
                    ViewInput::Mouse {
                        action: MouseAction::Up,
                        x,
                        y,
                        button: keys::button(button),
                        click_count: 1,
                        modifiers,
                    },
                    now,
                ))
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let (drawn, page) = self.drawn()?;
                let (x, y) = cell_to_css(cell, drawn, page)?;
                let delta_y = wheel_delta_px(event.kind, wheel);
                Some(self.send(
                    ViewInput::Wheel {
                        x,
                        y,
                        delta_x: 0.0,
                        delta_y,
                        modifiers,
                    },
                    now,
                ))
            }
            _ => None,
        }
    }

    /// A mouse event on the header row: the pointer's move sets the hover; a left press on a button (see
    /// [`BrowserView::header_click`]) or on the URL field (focuses it); nothing else.
    fn header_mouse(&mut self, kind: MouseEventKind, column: u16, now: Instant) -> Option<(u64, ViewInput)> {
        let offset = column.checked_sub(self.area.x)?;
        match kind {
            MouseEventKind::Moved => {
                self.set_hover(self.hover_at(offset));
                None
            }
            MouseEventKind::Down(TermButton::Left) => self.header_click(offset, now),
            _ => None,
        }
    }

    /// A left press on the header `offset` cells from its left edge: the button under it, when enabled (the picker
    /// toggles pick mode, its change is queued, see [`BrowserView::take_pick_request`]), or the URL field, which takes
    /// the focus.
    fn header_click(&mut self, offset: u16, now: Instant) -> Option<(u64, ViewInput)> {
        let Some(button) = header_button(offset) else {
            if offset >= FIELD_OFFSET {
                self.focus_url();
            }
            return None;
        };
        if !self.enabled(button) {
            return None;
        }
        let input = match button {
            Button::Back => ViewInput::History(Direction::Back),
            Button::Forward => ViewInput::History(Direction::Forward),
            Button::Reload => ViewInput::Reload,
            Button::Pick => {
                self.toggle_pick();
                return None;
            }
        };
        Some(self.send(input, now))
    }

    /// A key press while the view or the URL line has the focus (the app decides the keys it keeps first). Returns the
    /// input to send, if any; the key is taken either way while the view has the focus.
    pub fn key(&mut self, key: KeyEvent, now: Instant) -> Option<(u64, ViewInput)> {
        match self.focus {
            Focus::Prompt => None,
            Focus::View => self.view_key(key, now),
            Focus::Url(_) => self.url_key(key, now),
        }
    }

    fn view_key(&mut self, key: KeyEvent, now: Instant) -> Option<(u64, ViewInput)> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let input = match key.code {
            // Pick mode: Esc cancels it and keeps the focus.
            KeyCode::Esc if self.picking => {
                self.cancel_pick();
                return None;
            }
            KeyCode::Esc => {
                self.focus = Focus::Prompt;
                return None;
            }
            KeyCode::Char('e') if ctrl && !alt => {
                self.toggle_pick();
                return None;
            }
            KeyCode::Char('r') if ctrl && !alt => ViewInput::Reload,
            KeyCode::Left if alt => ViewInput::History(Direction::Back),
            KeyCode::Right if alt => ViewInput::History(Direction::Forward),
            _ => keys::view_input(key)?,
        };
        Some(self.send(input, now))
    }

    fn url_key(&mut self, key: KeyEvent, now: Instant) -> Option<(u64, ViewInput)> {
        let Focus::Url(line) = &mut self.focus else {
            return None;
        };
        match key.code {
            KeyCode::Enter => match url::normalize(&line.text(), &self.search_url) {
                Ok(target) => {
                    self.open_error = None;
                    self.ack_error = None;
                    if self.session.is_some() {
                        self.focus = Focus::View;
                        Some(self.send(ViewInput::Navigate(target), now))
                    } else {
                        // No stream: keep the URL, ask the app to open the browser; the `hello` navigates.
                        self.focus = Focus::Prompt;
                        self.pending_url = Some(target.clone());
                        self.open_request = Some(target);
                        None
                    }
                }
                Err(message) => {
                    line.set_error(message);
                    None
                }
            },
            KeyCode::Esc => {
                // The edit is dropped; the focus goes back to where F6 (or the click) took it from.
                self.focus = if self.url_return == Focus::View && self.session.is_some() {
                    Focus::View
                } else {
                    Focus::Prompt
                };
                None
            }
            KeyCode::Backspace => {
                line.backspace();
                None
            }
            KeyCode::Delete => {
                line.delete();
                None
            }
            KeyCode::Left => {
                line.left();
                None
            }
            KeyCode::Right => {
                line.right();
                None
            }
            KeyCode::Home => {
                line.home();
                None
            }
            KeyCode::End => {
                line.end();
                None
            }
            // Ctrl+U empties the row, as it empties the prompt's line: retyping an address is otherwise a hold on
            // backspace.
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                line.clear();
                None
            }
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                let mut utf8 = [0; 4];
                line.insert(c.encode_utf8(&mut utf8));
                None
            }
            _ => None,
        }
    }

    /// Pasted text: to the page while the view has the focus, into the URL line while it is being edited (newlines are
    /// dropped there). `None` while the prompt has the focus, or for a paste into the page that sends nothing.
    pub fn paste(&mut self, text: &str, now: Instant) -> Option<(u64, ViewInput)> {
        match &mut self.focus {
            Focus::Prompt => None,
            Focus::View => Some(self.send(ViewInput::Text(text.to_owned()), now)),
            Focus::Url(line) => {
                line.insert(text);
                None
            }
        }
    }

    /// Records an input about to be sent at `now` and returns it with its id. The caller sends it on the feed with that
    /// id; the ack closes the latency. Navigate, history and reload set [`BrowserView::is_loading`].
    fn send(&mut self, input: ViewInput, now: Instant) -> (u64, ViewInput) {
        if matches!(
            input,
            ViewInput::Navigate(_) | ViewInput::History(_) | ViewInput::Reload
        ) {
            self.loading = true;
            self.last_navigation = Some(self.last_id + 1);
        }
        self.last_id += 1;
        let id = self.last_id;
        if self.sent.len() == SENT_KEPT {
            self.sent.remove(0);
        }
        self.sent.push((id, now));
        (id, input)
    }
}

/// The host of `url` without its port or userinfo: `shop.test` for `https://shop.test:8443/cart`. Empty for a URL
/// without `://` (`about:blank`) and for no URL.
/// The pixels a wheel event of `kind` scrolls the page by: `wheel.lines` lines up (negative) or down.
fn wheel_delta_px(kind: MouseEventKind, wheel: Wheel) -> f64 {
    let px = f64::from(wheel.lines) * BROWSER_PX_PER_LINE;
    if kind == MouseEventKind::ScrollUp { -px } else { px }
}

fn host_of(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if host.starts_with('[') {
        host.find(']').map_or(host, |end| slice_or_empty(host, ..=end))
    } else {
        host.split(':').next().unwrap_or_default()
    };
    host.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;

    #[test]
    fn host_is_the_url_host_without_port_or_userinfo() {
        assert_eq!(host_of("https://shop.test:8443/cart?x=1"), "shop.test");
        assert_eq!(host_of("https://u@a.test/x"), "a.test");
        assert_eq!(host_of("https://[::1]:8080/"), "[::1]");
        assert_eq!(host_of("https://a.test"), "a.test");
        assert_eq!(host_of("about:blank"), "");
        assert_eq!(host_of(""), "");
    }

    /// The nav row (the header line of the view) at `width` columns, with the URL and title set.
    fn nav_row(width: u16) -> String {
        let mut view = BrowserView::with_caps(
            ImageMode::On,
            Caps {
                kitty: false,
                sixel: false,
                color: true,
                truecolor: true,
            },
        );
        view.url = "https://shop.example.test/checkout".to_owned();
        view.title = "Checkout - Example Shop".to_owned();
        let area = Rect::new(0, 0, width, 3);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        (0..width).map(|x| buf[(x, 0)].symbol().to_owned()).collect()
    }

    #[test]
    fn nav_row_shows_the_url_cut_in_the_middle_and_never_the_title() {
        let wide = nav_row(90);
        assert!(wide.contains("https://shop.example.test/checkout"), "{wide:?}");
        assert!(
            !wide.contains("Checkout") && !wide.contains("Example Shop"),
            "no title: {wide:?}"
        );
        // 14 columns are the buttons and the gap, one the field's padding: the rest is the URL.
        let cut = nav_row(40);
        assert!(cut.contains('…'), "{cut:?}");
        assert!(
            cut.contains("https://") && cut.trim_end().ends_with("checkout"),
            "{cut:?}"
        );
        assert!(!cut.contains("Checkout"), "{cut:?}");
    }

    #[test]
    fn tab_label_is_fixed() {
        let view = BrowserView::with_caps(ImageMode::Off, Caps::default());
        assert_eq!(view.tab_label(), "browser");
        assert_eq!(view.tab_meta(), "");
        assert!(!view.is_loading());
        assert_eq!(view.last_input_latency(), None);
    }

    #[test]
    fn panel_width_is_the_cap_share() {
        assert_eq!(panel_width(120, 60), 72);
        assert_eq!(panel_width(0, 60), 0);
    }
}

#[cfg(test)]
mod urlbar_tests;
