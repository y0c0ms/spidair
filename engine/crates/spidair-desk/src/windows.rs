//! The hidden display on Windows, which has none: the browser's own windows, none of which is ever seen.
//!
//! spidair makes one window of its own and cloaks it (`DWMWA_CLOAK`, which Windows has for a program's own windows). Every window
//! of the browser gets it as its owner, and Windows cloaks what a cloaked window owns, from its first moment: the browser, its menus,
//! its lists and its dialogs are drawn, but on no screen, not in the taskbar and not in Alt+Tab. Windows' own screen capture
//! (`Windows.Graphics.Capture`) reads the pixels of each, and they are put together to one picture ([`layers`]).
//!
//! Two threads: the **hands** own that window, look for new ones and give the browser its mouse and keys ([`hands`]); the **eyes** read
//! the pixels ([`eyes`]). No hook, no injected code, no second desktop and no debugging port.

mod eyes;
mod hands;
#[expect(unsafe_code, reason = "the calls into Windows, confined to this module")]
mod win;
mod wire;

pub use wire::Wire;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::{Button, Error, Frame, Key, Mods, Pointer, Result, Span, Wake, Windows};

/// The smallest size of the display.
const LEAST: (u16, u16) = (64, 64);

/// What the view asks of the hands.
enum Order {
    /// The browser runs as this process.
    Browser(u32),
    Size((i32, i32)),
    Point((i32, i32)),
    Button(Button, bool, Mods),
    Wheel(i32, i32, Mods),
    Key(Key, Mods),
    /// Text to type.
    Type(String),
    LetGo,
    End,
}

/// A window of the browser that is shown: its handle and its place, seen from the display's corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shown {
    window: isize,
    left: i32,
    top: i32,
}

#[derive(Default)]
struct Seen {
    frame: Frame,
    changed: Option<Span>,
    windows: Windows,
    pointer: Pointer,
    size: (u16, u16),
    /// The size of the browser window's own picture, which `frame` is scaled from; zero while there is none.
    picture: (u32, u32),
    /// The shown windows, the back one first.
    shown: Vec<Shown>,
}

/// What the threads and the view share.
struct Shared {
    wake: Wake,
    told: AtomicBool,
    alive: AtomicBool,
    watched: AtomicBool,
    seen: Mutex<Seen>,
    /// The eyes have something to do.
    news: Mutex<bool>,
    ring: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn tell(&self) {
        if !self.told.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
    }

    /// Wakes the eyes.
    fn ring(&self) {
        *lock(&self.news) = true;
        self.ring.notify_one();
    }
}

/// The hidden display. See the [crate docs](crate).
pub struct Desk {
    shared: Arc<Shared>,
    orders: Mutex<Sender<Order>>,
}

impl std::fmt::Debug for Desk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Desk").finish_non_exhaustive()
    }
}

impl Desk {
    /// Starts a display of `size` pixels; `wake` is called when there is something new.
    ///
    /// # Errors
    /// Windows gives no window or no capture (before Windows 10 1903).
    pub fn start(_dir: &Path, size: (u16, u16), wake: Wake) -> Result<Self> {
        let shared = Arc::new(Shared {
            wake,
            told: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            watched: AtomicBool::new(true),
            seen: Mutex::new(Seen {
                size,
                ..Seen::default()
            }),
            news: Mutex::new(false),
            ring: Condvar::new(),
        });
        let (orders, inbox) = channel();
        eyes::start(&shared)?;
        if let Err(error) = hands::start(&shared, inbox, size) {
            shared.alive.store(false, Ordering::Release);
            shared.ring();
            return Err(error);
        }
        Ok(Self {
            shared,
            orders: Mutex::new(orders),
        })
    }

    /// The windows of another spidair's browser can't be shown here.
    ///
    /// # Errors
    /// Always.
    pub fn attach(_dir: &Path, _wake: Wake) -> Result<Self> {
        Err(Error::Taken)
    }

    fn order(&self, order: Order) {
        // Without the thread the display has ended, which it says itself.
        lock(&self.orders).send(order).ok();
    }

    /// The process whose windows are on this display.
    pub fn browser_is(&self, pid: u32) {
        self.order(Order::Browser(pid));
    }

    /// Ends the display. The browser on it should have ended before.
    pub fn end(&self) {
        self.order(Order::End);
        self.shared.alive.store(false, Ordering::Release);
        self.shared.ring();
    }

    /// The environment that puts a program on this display: nothing, see [`Self::browser_is`].
    #[must_use]
    pub fn browser_env(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The arguments that open the browser's first window where no screen is, until it is on this display.
    #[must_use]
    pub fn browser_args(&self) -> Vec<String> {
        let (width, height) = lock(&self.shared.seen).size;
        let (left, top) = win::beside_the_screens(i32::from(width));
        vec![
            format!("--window-position={left},{top}"),
            format!("--window-size={width},{height}"),
            // It would stop drawing: nobody sees it.
            "--disable-features=CalculateNativeWinOcclusion".to_owned(),
        ]
    }

    /// The display's size in pixels.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        lock(&self.shared.seen).size
    }

    /// Gives the display another size; the browser's windows follow. The picture from before stays until they are drawn.
    pub fn resize(&self, (width, height): (u16, u16)) {
        let size = (width.max(LEAST.0), height.max(LEAST.1));
        let before = std::mem::replace(&mut lock(&self.shared.seen).size, size);
        if before != size {
            self.order(Order::Size((i32::from(size.0), i32::from(size.1))));
        }
    }

    /// Whether the display still runs.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    /// The view goes to look now: what comes after this calls it again.
    pub fn heard(&self) {
        self.shared.told.store(false, Ordering::Release);
    }

    /// Calls `with` with the picture and the part that changed since the last look; not at all when nothing did.
    pub fn look(&self, with: &mut dyn FnMut(&Frame, Span)) {
        let mut seen = lock(&self.shared.seen);
        if let Some(changed) = seen.changed.take() {
            with(&seen.frame, changed);
        }
    }

    /// Whether the view shows the picture. While nobody looks, no pixels are read.
    pub fn watch(&self, on: bool) {
        if self.shared.watched.swap(on, Ordering::AcqRel) != on {
            self.shared.ring();
        }
    }

    /// Counts the whole picture as changed: the next look gets all of it.
    pub fn redraw(&self) {
        let mut seen = lock(&self.shared.seen);
        seen.changed = seen.frame.whole();
    }

    /// The windows that are open.
    #[must_use]
    pub fn windows(&self) -> Windows {
        lock(&self.shared.seen).windows.clone()
    }

    /// The shape of the mouse pointer where it is now.
    #[must_use]
    pub fn pointer(&self) -> Pointer {
        lock(&self.shared.seen).pointer
    }

    /// Moves the mouse to a pixel.
    pub fn point(&self, x: u16, y: u16) {
        self.order(Order::Point((i32::from(x), i32::from(y))));
    }

    /// Presses or lets go of a mouse button.
    pub fn button(&self, button: Button, down: bool, mods: Mods) {
        self.order(Order::Button(button, down, mods));
    }

    /// Lets go of every button that is held: the mouse left the view.
    pub fn let_go(&self) {
        self.order(Order::LetGo);
    }

    /// Turns the wheel by steps: right and down are positive.
    pub fn wheel(&self, right: i32, down: i32, mods: Mods) {
        self.order(Order::Wheel(right, down, mods));
    }

    /// Presses a key.
    pub fn key(&self, key: Key, mods: Mods) {
        self.order(Order::Key(key, mods));
    }

    /// Types `text` into the page. The browser shares the operator's clipboard, so what is on it is pasted with Ctrl+V as a
    /// key instead; this is for text that is not there.
    pub fn paste(&self, text: String) {
        self.order(Order::Type(text));
    }

    /// Nothing: what is copied in the browser is on the operator's clipboard already.
    #[must_use]
    pub fn take_copied(&self) -> Option<String> {
        None
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.end();
    }
}

/// The pixel of the screens the mouse is at.
#[must_use]
pub fn screen_pointer() -> Option<(i32, i32)> {
    win::screen_pointer()
}

/// Asks a browser to close its windows, as the operator would: it then keeps its tabs. False when it has none.
#[must_use]
pub fn ask_to_close(pid: u32) -> bool {
    win::ask_to_close(pid)
}
