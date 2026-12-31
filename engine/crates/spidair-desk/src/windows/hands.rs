//! The thread that owns the cloaked window: it looks after the browser's windows and gives them mouse and keys.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use super::win::{self, Area, Handle, Hit, Host};
use super::{Order, Shared, Shown, lock};
use crate::layers::to_window;
use crate::strokes::{Stroke, stroke, typed};
use crate::{Button, Error, Key, Mods, Pointer, Result, Windows};

/// How often new windows are looked for while the browser starts and right after an input: each is made a while before it is shown.
const NEAR: Duration = Duration::from_millis(6);
/// How often otherwise.
const FAR: Duration = Duration::from_millis(30);
/// How often the windows are looked at while nobody looks at the tab; the keyboard is guarded as often as otherwise.
const UNSEEN: Duration = Duration::from_millis(250);
/// How long after an input a window may still open.
const BUSY: Duration = Duration::from_secs(3);
/// How long modifiers stay held after the last key that needs them, when no other key follows.
const SETTLE: Duration = Duration::from_millis(25);
/// The windows stay beside the screens this long after the last step of the wheel.
const WHEEL: Duration = Duration::from_millis(200);
/// The browser tells the pointer's shape only at the next move, so the last one is told again after this time.
const AGAIN: Duration = Duration::from_millis(30);
/// Two presses at one place are a double click within these pixels.
const STILL: i32 = 4;
/// The least width and height of a browser window: Chrome has a least width of its own (about 516 pixels at 100 %). When the
/// column is narrower, the window has this size and its picture is scaled to the column.
const LEAST: (i32, i32) = (520, 300);

/// Starts the thread; it ends with the display.
///
/// # Errors
/// Windows gives no window.
pub(super) fn start(shared: &Arc<Shared>, inbox: Receiver<Order>, (width, height): (u16, u16)) -> Result<()> {
    let shared = Arc::clone(shared);
    let (ready, is_ready) = sync_channel(1);
    let size = (i32::from(width), i32::from(height));
    thread::Builder::new().name("spidair-hands".into()).spawn(move || {
        win::enter_thread();
        match Host::new() {
            Ok(host) => {
                ready.send(Ok(())).ok();
                Hands::new(host, size).run(&shared, &inbox);
            }
            Err(error) => _ = ready.send(Err(Error::Server(format!("Windows gives no window: {error}")))),
        }
        shared.alive.store(false, Ordering::Release);
        shared.ring();
        shared.tell();
    })?;
    is_ready
        .recv()
        .unwrap_or_else(|_| Err(Error::Server("its thread ended".to_owned())))
}

/// Writes a line to the file named by `SPIDAIR_DESK_TRACE`, for timing on a real machine.
fn trace(line: &str) {
    static ONCE: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    let file = ONCE.get_or_init(|| {
        std::env::var_os("SPIDAIR_DESK_TRACE")
            .and_then(|path| std::fs::OpenOptions::new().append(true).create(true).open(path).ok())
    });
    if let Some(mut file) = file.as_ref().and_then(|file| file.try_clone().ok()) {
        use std::io::Write as _;
        let _ = writeln!(
            file,
            "{} {line}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis())
        );
    }
}

struct Hands {
    host: Host,
    browser: Option<u32>,
    /// The browser's windows with tabs, the front one first, and all shown windows, the back one first.
    mains: Vec<Handle>,
    shown: Vec<Shown>,
    /// Where each browser window was put, and the place it then had: one that can't be that small is not put there for ever.
    put: Vec<(Handle, Area, Option<Area>)>,
    /// Dialogs that were put in the middle.
    placed: Vec<Handle>,
    /// The display's place on the screens (where nobody sees it) and its size.
    origin: (i32, i32),
    size: (i32, i32),
    /// The size of the browser window's own picture, which the column shows scaled.
    picture: (i32, i32),
    /// When the windows were last looked at.
    looked: Instant,
    /// The window that has the operator's keyboard, which the browser must not take.
    front: Option<Handle>,
    mouse: (i32, i32),
    held: Vec<Button>,
    /// Where the held button was pressed.
    target: Option<Handle>,
    pressed: Option<(Instant, Button, (i32, i32))>,
    again: Option<Instant>,
    mods: Mods,
    typed: Option<Instant>,
    /// The window that got it.
    taker: Option<Handle>,
    /// Since when the windows are beside the screens, for the wheel.
    turned: Option<Instant>,
    input: Instant,
}

impl Hands {
    fn new(host: Host, size: (i32, i32)) -> Self {
        Self {
            host,
            browser: None,
            mains: Vec::new(),
            shown: Vec::new(),
            put: Vec::new(),
            placed: Vec::new(),
            origin: win::corner(),
            size,
            picture: (0, 0),
            looked: Instant::now(),
            front: win::front(),
            mouse: (0, 0),
            held: Vec::new(),
            target: None,
            pressed: None,
            again: None,
            mods: Mods::default(),
            typed: None,
            taker: None,
            turned: None,
            input: Instant::now(),
        }
    }

    fn run(mut self, shared: &Shared, inbox: &Receiver<Order>) {
        loop {
            let near = self.mains.is_empty() || self.input.elapsed() < BUSY || self.turned.is_some();
            let watched = shared.watched.load(Ordering::Acquire);
            let pause = if near { NEAR } else { FAR };
            let first = match inbox.recv_timeout(pause) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if !first
                .into_iter()
                .chain(inbox.try_iter())
                .all(|order| self.follow(order))
            {
                return;
            }
            win::pump();
            self.tidy();
            if near || watched || self.looked.elapsed() >= UNSEEN {
                self.look(shared);
            } else {
                // A dialog the agent opens must not keep what the operator types meanwhile.
                self.guard_keyboard();
            }
        }
    }

    /// Does what the view asks. False when it asks for the end.
    fn follow(&mut self, order: Order) -> bool {
        match order {
            Order::Browser(pid) => self.browser = Some(pid),
            Order::Size(size) => self.size = size,
            Order::Point(at) => self.point(at),
            Order::Button(button, down, mods) => self.button(button, down, mods),
            Order::Wheel(right, down, mods) => {
                trace("wheel order");
                self.wheel((right, down), mods);
            }
            Order::Key(key, mods) => self.key(key, mods),
            Order::Type(text) => self.type_text(&text),
            Order::LetGo => {
                for button in std::mem::take(&mut self.held) {
                    self.press(button, false, Mods::default());
                }
                win::release_mouse();
            }
            Order::End => return false,
        }
        self.input = Instant::now();
        true
    }

    /// What is due after an input.
    fn tidy(&mut self) {
        let is_over = |since: Option<Instant>, wait: Duration| since.is_some_and(|since| since.elapsed() >= wait);
        if is_over(self.turned, WHEEL) {
            self.come_back();
        }
        if is_over(self.again, AGAIN) {
            self.again = None;
            self.hover();
        }
        if self.mods != Mods::default() && is_over(self.typed, SETTLE) {
            self.hold(Mods::default());
        }
    }

    /// Looks for new windows, keeps all at their place, and tells the eyes what is shown.
    fn look(&mut self, shared: &Shared) {
        self.looked = Instant::now();
        let Some(browser) = self.browser else { return };
        for window in win::strangers(browser) {
            self.host.adopt(window);
        }
        let mut windows = self.host.family();
        self.guard_keyboard();
        let before = std::mem::take(&mut self.mains);
        self.mains = windows
            .iter()
            .copied()
            .filter(|window| window.has_tabs(&self.host))
            .collect();
        self.put_mains();
        if let Some(main) = self.mains.first().filter(|main| before.first() != Some(main)) {
            // A browser that nobody uses draws itself grey and takes no keys.
            main.wake();
        }
        for dialog in windows.iter().filter(|window| window.is_dialog()) {
            if !self.placed.contains(dialog) {
                dialog.centre(self.origin, self.size);
                self.placed.push(*dialog);
            }
        }
        self.placed.retain(|dialog| windows.contains(dialog));
        if self.turned.is_some() && windows.iter().any(|window| !self.mains.contains(window)) {
            // Something opened while there is no cloak.
            self.come_back();
        }
        // What lies behind the front browser window is covered by it.
        let covered = windows.iter().position(|window| self.mains.first() == Some(window));
        windows.truncate(covered.map_or(0, |at| at + 1));
        let shown = windows.iter().rev().filter_map(|window| {
            let (left, top) = window.corner()?;
            Some(Shown {
                window: window.number(),
                left: left - self.origin.0,
                top: top - self.origin.1,
            })
        });
        let shown: Vec<Shown> = shown.collect();
        let state = Windows {
            browsers: self.mains.len(),
            dialog: windows.first().is_some_and(|window| window.is_dialog()),
            drawn: false,
        };
        let pointer = Pointer(win::pointer());
        let is_moved = shown != self.shown;
        let mut seen = lock(&shared.seen);
        let pixels = |length: u32| i32::try_from(length).unwrap_or(0);
        self.picture = (pixels(seen.picture.0), pixels(seen.picture.1));
        let state = Windows {
            drawn: seen.windows.drawn && state.browsers > 0,
            ..state
        };
        let is_new = seen.windows != state || seen.pointer != pointer;
        seen.windows = state;
        seen.pointer = pointer;
        if is_moved {
            seen.shown.clone_from(&shown);
        }
        drop(seen);
        self.shown = shown;
        if is_moved {
            shared.ring();
        }
        if is_new {
            shared.tell();
        }
    }

    /// Puts the browser's windows where the display is.
    fn put_mains(&mut self) {
        let to = Area {
            corner: self.origin,
            size: self.window_size(),
        };
        self.put.retain(|(window, ..)| self.mains.contains(window));
        for main in &self.mains {
            let is = main.area();
            let known = self.put.iter_mut().find(|(window, ..)| window == main);
            match known {
                _ if is == Some(to) => {}
                Some((_, put, stays)) if *put == to && (stays.is_none() || *stays == is) => *stays = is,
                _ => {
                    main.put(to);
                    self.put.retain(|(window, ..)| window != main);
                    self.put.push((*main, to, None));
                }
            }
        }
    }

    /// A browser that starts, and a dialog, take the keyboard: the window that had it gets it back at once.
    fn guard_keyboard(&mut self) {
        let Some(front) = win::front() else { return };
        if front.has_owner(&self.host) {
            if let Some(before) = self.front {
                before.to_front();
            }
        } else {
            self.front = Some(front);
        }
    }

    /// The size a browser window is made: the column's, but not narrower than a browser window can be.
    fn window_size(&self) -> (i32, i32) {
        (self.size.0.max(LEAST.0), self.size.1.max(LEAST.1))
    }

    /// A point of the display on the screens, where the window is: scaled as the window's picture is.
    fn on_screen(&self, at: (i32, i32)) -> (i32, i32) {
        let (x, y) = to_window(at, self.size, self.picture);
        (self.origin.0 + x, self.origin.1 + y)
    }

    /// The window under the mouse: the front one of those that are shown there.
    fn under(&self) -> Option<Handle> {
        let at = self.on_screen(self.mouse);
        let shown = self.shown.iter().rev().map(|shown| Handle::from_number(shown.window));
        shown.into_iter().find(|window| window.contains(at))
    }

    fn point(&mut self, at: (i32, i32)) {
        self.mouse = at;
        self.again = Some(Instant::now());
        self.hover();
    }

    /// Tells the window under the mouse, or the one that holds it, where the mouse is.
    fn hover(&self) {
        let at = self.on_screen(self.mouse);
        let holder = self.mains.first().and_then(|main| main.mouse_holder());
        let main = self.mains.first().copied();
        let target = match (holder, self.held.is_empty()) {
            (Some(holder), false) => Some(holder),
            _ => self.under().map(|window| {
                // The real mouse is elsewhere, so Windows says at once that it left. The page asks who holds the mouse first.
                if Some(window) == main && holder.is_none() {
                    window.hold_mouse();
                }
                window.deepest(at)
            }),
        };
        if let Some(target) = target {
            target.mouse_move(at, &self.held, self.mods);
        }
    }

    fn button(&mut self, button: Button, down: bool, mods: Mods) {
        self.come_back();
        self.hold(mods);
        self.held.retain(|held| *held != button);
        if down {
            self.held.push(button);
        }
        self.press(button, down, mods);
        self.typed = Some(Instant::now());
        self.taker = self.mains.first().copied();
    }

    fn press(&mut self, button: Button, down: bool, mods: Mods) {
        let at = self.on_screen(self.mouse);
        if !down {
            let holder = self.mains.first().and_then(|main| main.mouse_holder());
            if let Some(target) = self.target.take().map(|target| holder.unwrap_or(target)) {
                target.mouse_button(at, (button, false, false), &self.held, mods);
            }
            return;
        }
        let Some(window) = self.under() else { return };
        match window.hit(at) {
            Hit::Inside => {}
            Hit::Close if button == Button::Left => return window.close(),
            // A press on the title would start Windows' own moving, which follows the real mouse.
            Hit::Close | Hit::Edge => return,
        }
        let twice = self.pressed.is_some_and(|(when, which, place)| {
            let near = |one: i32, other: i32| one.abs_diff(other) <= STILL.unsigned_abs();
            which == button && when.elapsed() <= win::double_click() && near(place.0, at.0) && near(place.1, at.1)
        });
        self.pressed = (!twice).then(|| (Instant::now(), button, at));
        let target = window.deepest(at);
        // Not a menu: the browser window under it would lose what the menu is for.
        if self.mains.contains(&window) || window.is_dialog() {
            window.wake();
        }
        target.mouse_button(at, (button, true, twice), &self.held, mods);
        self.target = Some(target);
    }

    /// Turns the wheel. The browser asks Windows which window is under the mouse, and one that is cloaked is none: so its windows go
    /// beside the screens for as long as the wheel turns, where nobody sees them without the cloak either.
    fn wheel(&mut self, steps: (i32, i32), mods: Mods) {
        let Some(main) = self.mains.first().copied() else {
            return;
        };
        if mods.ctrl {
            // Zoom has keys too, and its bubble is a window that opens on a screen.
            let key = if steps.1 < 0 { '+' } else { '-' };
            return self.key(Key::Char(key), mods);
        }
        let under = self.under();
        if under.is_some_and(|window| window != main) || self.shown.len() > 1 {
            // A menu or a list is open: it would close if the window moved.
            if let Some(window) = under {
                window.deepest(self.on_screen(self.mouse)).scroll(steps);
            }
            return;
        }
        if self.turned.is_none() {
            // Chrome keeps a least width of its own, which grows with the scale: none of it may reach a screen.
            self.origin = win::beside_the_screens(self.window_size().0.max(self.picture.0));
            self.put_mains();
            self.host.cloak(false);
        }
        self.turned = Some(Instant::now());
        self.hold(mods);
        self.typed = Some(Instant::now());
        self.taker = Some(main);
        main.turn_wheel(self.on_screen(self.mouse), steps, mods);
        trace(&format!("wheel {steps:?} at {:?}", self.on_screen(self.mouse)));
    }

    /// The windows are at their place again: menus open within the screen they are on.
    fn come_back(&mut self) {
        if self.turned.take().is_some() {
            self.host.cloak(true);
            self.origin = win::corner();
            self.put_mains();
        }
    }

    /// Holds these modifiers for the browser, once it has taken the last key.
    fn hold(&mut self, mods: Mods) {
        if self.mods != mods {
            // The browser reads what is held when it takes a key: it must have taken the last one.
            if let Some(taker) = self.taker.take() {
                taker.wait_for_it();
            }
            win::hold(mods);
            self.mods = mods;
        }
    }

    /// The window the keys go to, awake: the top window of the browser, or its dialog. It sends a key on, and it handles the
    /// shortcuts of the browser itself (Ctrl+T, Ctrl+W).
    fn typing_window(&mut self) -> Option<Handle> {
        self.come_back();
        let front = self.shown.last().map(|shown| Handle::from_number(shown.window));
        let dialog = front.filter(|window| window.is_dialog());
        let window = dialog.or(self.mains.first().copied())?;
        if !window.is_awake() {
            window.wake();
        }
        Some(window)
    }

    fn send(&mut self, window: Handle, stroke: Stroke) {
        match stroke {
            Stroke::Key { code, mods, second } => {
                self.hold(mods);
                window.press_key(code, second, mods.alt && !mods.ctrl);
            }
            Stroke::Text(c) => {
                self.hold(Mods::default());
                window.write(c);
            }
        }
        self.typed = Some(Instant::now());
        self.taker = Some(window);
    }

    fn key(&mut self, key: Key, mods: Mods) {
        if let Some(window) = self.typing_window() {
            self.send(window, stroke(key, mods, win::place_of));
        }
    }

    /// Types `text`. The browser is waited for now and then: a thread's queue takes ten thousand messages.
    fn type_text(&mut self, text: &str) {
        let Some(window) = self.typing_window() else {
            return;
        };
        for some in typed(text).chunks(1000) {
            for stroke in some {
                self.send(window, *stroke);
            }
            window.wait_for_it();
        }
    }
}
