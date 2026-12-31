//! The Browser tab: the operator's own Chromium, live, in the side column.
//!
//! The browser is a real one (tabs, address bar, menus, dialogs, sign-ins) on a hidden display ([`Desk`]). This view shows
//! that display's pixels one to one ([`Painter`]) and gives it the mouse and the keys. It draws nothing of its own over the
//! page; one line under it says who is using the browser and how to get back.
//!
//! **Keys.** A click on the page, `alt+<n>` or Enter gives the browser every key, Esc and Ctrl+C too, until `ctrl+\`, as the
//! shell in the Jobs tab does. The wheel and the pointer work without that.
//!
//! **Clipboard.** What the operator copies in the browser goes to his clipboard; a paste brings his clipboard's text in.
//!
//! **Pictures.** The page needs Linux or Windows (the hidden display) and a terminal with pictures, kitty's protocol or sixel. Elsewhere
//! the tab says so in a line and offers the page in the computer's browser.

mod draw;
mod input;
mod painter;

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_browser_view::PauseReason;
use spidair_desk::{Button, Desk, Key, Mods, Pointer};

use self::painter::Painter;
use super::{Badge, KeyHelp, RenderCtx, SideView, ViewIcon, ViewRequest};
use crate::panel::cell::cell_px;
use crate::panel::image::{Caps, Carrier, ImageMode};
use crate::panel::pointer_grid::PointerGrid;
use crate::theme::Theme;

/// How long the column's size must rest before the browser gets it.
const SETTLE: Duration = Duration::from_millis(60);
/// The same for a few rows less: a notice that comes and goes leaves the page alone. Rows that come back are empty until the
/// browser has them, so it gets them at once.
const SETTLE_ROWS: Duration = Duration::from_secs(3);
/// How many rows such a notice takes at most.
const FEW_ROWS: u16 = 4;
/// How often the browser gets a new size while the column's still changes.
const FOLLOW: Duration = Duration::from_millis(200);
/// A browser that has shown no window for this long after its last one has closed.
const GONE: Duration = Duration::from_millis(1500);

/// Where the browser is.
#[derive(Debug, Clone)]
enum State {
    /// Not started, or closed by the operator (`again`).
    Closed { again: bool },
    /// Asked for at this time.
    Starting(Instant),
    /// It runs on this display.
    Running(Arc<Desk>),
    /// It did not start: why.
    Failed(String),
}

/// What the agent does with the browser.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Agent {
    /// The agent drives the browser now.
    pub driving: bool,
    /// Why it does not, when the operator stopped it or took over.
    pub paused: Option<PauseReason>,
    /// What it does, in its words (`click "Sign in"`).
    pub step: Option<String>,
}

/// The Browser tab. See the [module docs](self).
#[expect(
    clippy::struct_excessive_bools,
    reason = "each says one thing about the mouse, the keys or a request, and they are independent"
)]
pub struct LiveBrowser {
    /// The buttons in the panel's foot row: hide the panel, close the browser.
    foot: [Rect; 2],
    /// F6 opened the browser: its address bar gets the keys as soon as its window is there (a restored page takes them).
    to_address: bool,
    /// The operator asked to close the browser.
    close: bool,
    /// The operator asked to hide the panel.
    hide: bool,
    state: State,
    live: Painter,
    /// Something of the app's lies over the tab, and the cells must be written anew: both matter for a picture in the cells.
    covered: bool,
    repaint: bool,
    caps: Option<(ImageMode, Caps)>,
    /// Reads the computer's clipboard for a paste.
    read_clipboard: fn() -> std::io::Result<Option<String>>,
    /// Reads the mouse's pixel on the screen, where the terminal tells only its cell; and where the cells are, as far as it is known.
    screen_pointer: fn() -> Option<(i32, i32)>,
    grid: PointerGrid,
    /// This system has the hidden display the browser runs on (Linux, Windows).
    has_display: bool,
    /// The browser's clipboard is the operator's own (Windows); elsewhere it has one of its own.
    shared_clipboard: bool,
    agent: Agent,
    /// The address of the page in front, when the agent's connection told it.
    url: Option<String>,
    /// The cells the page is drawn in, and their size in pixels.
    page: Rect,
    cell: (u16, u16),
    /// The button drawn last: a click on it is Enter, or lets the agent go on.
    button: Rect,
    /// The size the page's cells ask for, since when, and the size the browser was given.
    want: ((u16, u16), Option<Instant>),
    given: (u16, u16),
    given_at: Option<Instant>,
    /// The browser has the keys.
    keys: bool,
    held: Option<Button>,
    wheel: input::Notches,
    /// The mouse is over the page, and the pointer shape the terminal was told.
    over: bool,
    told: Option<Pointer>,
    /// The terminal reports every move of the mouse (while the page is on the screen).
    moves: bool,
    /// Since when no window is open.
    empty: Option<Instant>,
    request: Option<ViewRequest>,
    open: bool,
    /// The operator asked for the browser and stayed on the tab.
    asked: bool,
    /// The agent has used the browser: the line under the page that says what it does stays from then on.
    agent_line: bool,
    resume: bool,
    stop: bool,
    out: Vec<u8>,
}

impl Default for LiveBrowser {
    fn default() -> Self {
        Self {
            foot: [Rect::ZERO; 2],
            to_address: false,
            close: false,
            hide: false,
            state: State::Closed { again: false },
            live: Painter::default(),
            covered: false,
            repaint: false,
            caps: None,
            read_clipboard: crate::clipboard_image::read_text,
            screen_pointer: spidair_desk::screen_pointer,
            grid: PointerGrid::default(),
            has_display: cfg!(any(target_os = "linux", windows)),
            shared_clipboard: cfg!(windows),
            agent: Agent::default(),
            url: None,
            page: Rect::ZERO,
            cell: (0, 0),
            button: Rect::ZERO,
            want: ((0, 0), None),
            given: (0, 0),
            given_at: None,
            keys: false,
            held: None,
            wheel: input::Notches::default(),
            over: false,
            told: None,
            moves: false,
            empty: None,
            request: None,
            open: false,
            asked: false,
            agent_line: false,
            resume: false,
            stop: false,
            out: Vec::new(),
        }
    }
}

impl LiveBrowser {
    /// The browser runs on `desk`.
    pub fn started(&mut self, desk: Arc<Desk>) {
        desk.heard();
        self.take_off();
        self.given = (0, 0);
        self.empty = None;
        // Who asked for the browser goes on in it: its address bar waits for an address.
        self.keys |= std::mem::take(&mut self.asked);
        self.state = State::Running(desk);
    }

    /// The browser did not start. What fails after it runs is the agent's connection to it: the browser stays.
    pub fn failed(&mut self, why: String) {
        if self.is_running() {
            return;
        }
        self.take_off();
        self.state = State::Failed(why);
    }

    /// The browser was stopped (the agent closed it, or the session ends).
    pub fn stopped(&mut self) {
        self.take_off();
        self.keys = false;
        self.to_address = false;
        self.state = State::Closed { again: true };
    }

    /// The screen was cleared under a picture that is part of the cells: it must come whole again.
    pub fn screen_cleared(&mut self) {
        if self.live.is_in_cells() {
            self.live.hide();
        }
    }

    /// Takes the page off the terminal.
    fn take_off(&mut self) {
        self.repaint |= self.live.is_in_cells() && self.live_shown();
        self.live.hide();
    }

    /// Something of the app's lies over the tab (a panel, a box). A picture that is part of the cells must not be drawn over it,
    /// and is gone where that was.
    pub fn set_covered(&mut self, covered: bool) {
        if std::mem::replace(&mut self.covered, covered) && !covered && self.live.is_in_cells() {
            self.live.hide();
            self.repaint = true;
        }
    }

    /// What the agent does with the browser now.
    pub fn set_agent(&mut self, agent: Agent) {
        self.agent_line |= agent.driving || agent.paused.is_some();
        self.agent = agent;
    }

    /// What the agent did with the browser last.
    #[must_use]
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    /// The address of the page in front.
    pub fn set_url(&mut self, url: String) {
        self.url = Some(url);
    }

    /// How a picture's pixels reach the terminal.
    pub fn set_carrier(&mut self, carrier: Carrier) {
        self.live.set_carrier(carrier);
    }

    /// The browser runs and shows a page.
    #[must_use]
    pub fn is_running(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    /// The operator asked for the browser: once per press.
    pub fn take_open(&mut self) -> bool {
        std::mem::take(&mut self.open)
    }

    /// The operator let the agent go on.
    pub fn take_resume(&mut self) -> bool {
        std::mem::take(&mut self.resume)
    }

    /// Closes the browser, when one runs: the tab says so at once and the host ends it. False without one.
    pub fn close_browser(&mut self) -> bool {
        if !self.is_running() {
            return false;
        }
        self.stopped();
        self.agent = Agent::default();
        self.close = true;
        true
    }

    /// Whether the browser is to be closed, once.
    pub fn take_close(&mut self) -> bool {
        std::mem::take(&mut self.close)
    }

    /// Whether the panel is to be hidden, once.
    pub fn take_hide(&mut self) -> bool {
        std::mem::take(&mut self.hide)
    }

    /// The operator clicked or typed while the agent was using the browser: it must wait.
    pub fn take_stop(&mut self) -> bool {
        std::mem::take(&mut self.stop)
    }

    /// Makes the agent wait, or lets it go on (Ctrl+X). False when it neither drives nor waits.
    pub fn stop_or_go_on(&mut self) -> bool {
        self.stop = self.agent.driving;
        self.resume = self.agent.paused.is_some();
        self.stop || self.resume
    }

    /// Gives the keys to the browser's address bar (F6); without a browser it asks for one, which opens there.
    pub fn go_to_address(&mut self) {
        if let Some(desk) = self.desk() {
            let ctrl = Mods {
                ctrl: true,
                ..Mods::default()
            };
            desk.key(Key::Char('l'), ctrl);
            self.keys = true;
            return;
        }
        self.to_address = true;
        if !matches!(self.state, State::Starting(_)) {
            self.ask_to_open(Instant::now());
        }
    }

    fn desk(&self) -> Option<&Arc<Desk>> {
        match &self.state {
            State::Running(desk) => Some(desk),
            _ => None,
        }
    }

    /// The terminal shows pictures; `true` until it was asked, so the first frame does not say no too early.
    fn has_pictures(&self) -> bool {
        self.caps
            .is_none_or(|(mode, caps)| mode != ImageMode::Off && Painter::can_draw(caps))
    }

    /// Whether the browser can be shown here at all.
    fn can_show(&self) -> bool {
        self.has_display && self.has_pictures()
    }

    fn ask_to_open(&mut self, now: Instant) {
        if self.can_show() {
            self.open = true;
            self.asked = true;
            self.state = State::Starting(now);
        } else if let Some(url) = self.url.clone().filter(|url| url.starts_with("http")) {
            self.request = Some(ViewRequest::OpenUrl(url));
        }
    }

    /// Whether the browser has every key now.
    #[must_use]
    pub fn has_keys(&self) -> bool {
        self.keys && self.is_running()
    }

    /// The operator does something in the browser himself.
    fn own_input(&mut self) {
        if self.agent.driving {
            self.agent.driving = false;
            self.stop = true;
        }
    }

    /// What the display's news changed: a copy, the end of the browser. True when the screen must be drawn.
    pub fn news(&mut self, now: Instant) -> bool {
        let Some(desk) = self.desk().map(Arc::clone) else {
            return false;
        };
        desk.heard();
        if let Some(text) = desk.take_copied() {
            self.request = Some(ViewRequest::CopyQuietly(text));
        }
        let windows = desk.windows();
        if windows.browsers > 0 {
            self.empty = None;
            if windows.drawn && std::mem::take(&mut self.to_address) {
                self.go_to_address();
            }
        } else if self.given != (0, 0) && self.empty.is_none() && self.live_shown() {
            self.empty = Some(now);
        }
        if !desk.is_alive() {
            self.stopped();
        }
        true
    }

    fn live_shown(&self) -> bool {
        !self.live.is_empty()
    }

    /// Gives the browser the size of its cells, once it rests.
    fn fit(&mut self, now: Instant) {
        let (size, since) = self.want;
        let rested = since.is_none_or(|since| now.saturating_duration_since(since) >= self.settle())
            || self.settle() == SETTLE
                && self
                    .given_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= FOLLOW);
        if size == self.given || size.0 == 0 || !(rested || self.given == (0, 0)) {
            return;
        }
        if let Some(desk) = self.desk() {
            desk.resize(size);
            self.given = size;
            self.given_at = Some(now);
            self.want.1 = None;
        }
    }

    /// The operator uses the browser here: it has this tab's size again when another spidair that shows it gave it its own.
    fn take_size(&self, desk: &Desk) {
        if self.given != (0, 0) && desk.size() != self.given {
            desk.resize(self.given);
        }
    }

    /// How long the wanted size must rest.
    fn settle(&self) -> Duration {
        let (want, given) = (self.want.0, self.given);
        let few = want.0 == given.0
            && (given.1.saturating_sub(FEW_ROWS.saturating_mul(self.cell.1))..given.1).contains(&want.1);
        if few { SETTLE_ROWS } else { SETTLE }
    }

    /// Turns the reports of every mouse move on or off: hover needs them, and nothing else in the app does.
    fn report_moves(&mut self, on: bool) {
        if self.moves != on {
            self.moves = on;
            // Without them the terminal must report presses and drags again: the modes replace each other.
            let modes: &[u8] = if on { b"\x1b[?1003h" } else { b"\x1b[?1003l\x1b[?1002h" };
            self.out.extend_from_slice(modes);
        }
    }

    /// Tells the terminal the pointer's shape over the page (OSC 22), and its own shape elsewhere.
    fn show_pointer(&mut self) {
        let shape = self.over.then(|| self.desk().map(|desk| desk.pointer())).flatten();
        if shape != self.told {
            self.told = shape;
            let name = shape.map_or("default", Pointer::name);
            self.out.extend_from_slice(format!("\x1b]22;{name}\x1b\\").as_bytes());
        }
    }

    /// Every mouse event while the tab is drawn (see [`Self::wants_mouse`]). `at` is the exact position in cells.
    pub fn mouse(&mut self, event: MouseEvent, at: (f32, f32), now: Instant) {
        self.pointer_event(event, at, now);
    }

    /// The place in cells of a mouse the terminal reported in this cell: exact where the system tells its pixel, else the middle.
    pub fn place_in_cell(&mut self, column: u16, row: u16) -> (f32, f32) {
        match (self.screen_pointer)() {
            Some(at) => self.grid.moved((column, row), at, cell_px()),
            None => (f32::from(column) + 0.5, f32::from(row) + 0.5),
        }
    }

    /// Whether a mouse event at this cell is the page's: it is over it, or a button pressed there is still held.
    #[must_use]
    pub fn wants_mouse(&self, column: u16, row: u16) -> bool {
        let at = Position::new(column, row);
        self.held.is_some()
            || self.page.contains(at)
            || self.button.contains(at)
            || self.foot.iter().any(|b| b.contains(at))
    }

    /// Lets go of a press on the page whose release never came (a dialog that opened in between took it), or the page would keep
    /// the button and the tab every later mouse event. A new press, or a move with no button, shows that it is over.
    pub fn release_lost_press(&mut self, kind: MouseEventKind) {
        if matches!(kind, MouseEventKind::Down(_) | MouseEventKind::Moved) && self.held.take().is_some() {
            self.let_go();
        }
    }

    fn let_go(&self) {
        if let Some(desk) = self.desk() {
            desk.let_go();
        }
    }

    /// The mouse left the page.
    pub fn mouse_left(&mut self) {
        self.over = false;
        self.show_pointer();
    }
}

/// The scale the browser draws at for a terminal cell this high: text about as large as the terminal's. A screen with
/// twice the pixels has cells twice as high.
#[must_use]
pub fn scale_for(cell: (u16, u16)) -> f32 {
    match cell.1 {
        0..=29 => 1.0,
        30..=37 => 1.5,
        38..=54 => 2.0,
        _ => 3.0,
    }
}

impl SideView for LiveBrowser {
    fn id(&self) -> &'static str {
        "browser"
    }

    fn title(&self) -> &'static str {
        "Browser"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Browser
    }

    /// Who reads the screen as text (the phone's view of the pane) finds the page empty: this says what is there.
    fn meta(&self) -> String {
        if self.live_shown() {
            "shown as a picture".to_owned()
        } else {
            String::new()
        }
    }

    fn draw_foot(&mut self, row: Rect, buf: &mut Buffer, theme: &Theme) -> bool {
        self.foot(row, buf, theme)
    }

    fn runs(&self) -> bool {
        self.is_running()
    }

    fn is_picture(&self) -> bool {
        self.is_running()
    }

    fn badge(&self) -> Badge {
        if self.agent.driving { Badge::Dot } else { Badge::None }
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        self.draw(area, buf, cx);
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.press(key)
    }

    fn on_paste(&mut self, text: &str) -> bool {
        self.paste(text)
    }

    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }

    fn set_image_caps(&mut self, mode: ImageMode, caps: Caps) {
        self.live.choose(caps);
        self.caps = Some((mode, caps));
    }

    fn take_kitty_write(&mut self) -> Option<Vec<u8>> {
        let mut out = self.live.take_pending_write().unwrap_or_default();
        out.append(&mut self.out);
        (!out.is_empty()).then_some(out)
    }

    fn shows_picture(&self) -> bool {
        self.live_shown()
    }

    fn take_full_repaint(&mut self) -> bool {
        std::mem::take(&mut self.repaint) | self.live.take_left_behind()
    }

    fn hide_images(&mut self) {
        // Nothing of the page is on the screen, so none of it has to be read.
        if let Some(desk) = self.desk() {
            desk.watch(false);
        }
        if self.live_shown() {
            self.take_off();
        }
        self.page = Rect::ZERO;
        self.button = Rect::ZERO;
        self.foot = [Rect::ZERO; 2];
        self.over = false;
        self.show_pointer();
        self.report_moves(false);
    }

    fn key_help(&self) -> &'static [KeyHelp] {
        const ELSEWHERE: &[KeyHelp] = &[KeyHelp {
            key: "enter",
            action: "open the page in my browser",
        }];
        const HIDE: KeyHelp = KeyHelp {
            key: "alt+\\",
            action: "hide the panel, the browser goes on",
        };
        const CLOSE: KeyHelp = KeyHelp {
            key: "shift+f6",
            action: "close the browser (tabs and sign-ins are kept)",
        };
        const PAGE: &[KeyHelp] = &[
            KeyHelp {
                key: "ctrl+\\",
                action: "back to the prompt",
            },
            HIDE,
            CLOSE,
        ];
        const REST: &[KeyHelp] = &[
            KeyHelp {
                key: "click",
                action: "or type: the browser gets the keys",
            },
            HIDE,
            CLOSE,
        ];
        const CARD: &[KeyHelp] = &[KeyHelp {
            key: "enter",
            action: "open the browser",
        }];
        const DIALOG: &[KeyHelp] = &[
            KeyHelp {
                key: "esc",
                action: "close this window",
            },
            KeyHelp {
                key: "ctrl+\\",
                action: "back to the prompt",
            },
        ];
        if self.keys && self.desk().is_some_and(|desk| desk.windows().dialog) {
            return DIALOG;
        }
        if !self.can_show() {
            return if self.url.is_some() { ELSEWHERE } else { &[] };
        }
        match (self.keys, self.is_running()) {
            (true, _) => PAGE,
            (false, true) => REST,
            (false, false) => CARD,
        }
    }

    fn modal(&self) -> bool {
        self.keys
    }

    fn takes_quit_keys(&self) -> bool {
        self.keys
    }

    fn takes_alt_digits(&self) -> bool {
        self.keys
    }

    fn lost_focus(&mut self) {
        self.keys = false;
        self.asked = false;
        if self.held.take().is_some() {
            self.let_go();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        if !shown {
            return false;
        }
        self.fit(now);
        if self
            .empty
            .is_some_and(|since| now.saturating_duration_since(since) >= GONE)
        {
            self.empty = None;
            self.stopped();
            return true;
        }
        // The seconds a start takes are counted on the screen.
        matches!(self.state, State::Starting(_)) || self.desk().is_some() && !self.live_shown()
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        if !shown {
            return None;
        }
        let waits = matches!(self.state, State::Starting(_)) || self.desk().is_some() && !self.live_shown();
        [
            waits.then(|| now + Duration::from_millis(250)),
            // Without a browser nobody takes the size: waiting for that would never end.
            self.want
                .1
                .filter(|_| self.desk().is_some())
                .map(|since| since + self.settle()),
            self.empty.map(|since| since + GONE),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod running_tests;
#[cfg(test)]
mod tests;
