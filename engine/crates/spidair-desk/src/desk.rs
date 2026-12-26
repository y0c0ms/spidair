//! The display: the thread that follows it, and the calls the view makes.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::randr::{ConnectionExt as _, ModeInfo, Rotation};
use x11rb::protocol::xfixes::{ConnectionExt as _, CursorNotifyMask};
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ImageFormat, Window};
use x11rb::rust_connection::{ReplyError, RustConnection};

use crate::clip::Clipboard;
use crate::cursors;
use crate::input::{self, Keyboard};
use crate::manager::Manager;
use crate::server::{self, Address, LARGEST};
use crate::{Button, Error, Frame, Key, Mods, Pointer, Result, Span, Wake, Watch, Windows};

/// A copy counts as the operator's own when he did something this short a time before: a page (or the agent that drives it)
/// cannot fill his clipboard by itself.
const OWN_COPY: Duration = Duration::from_secs(2);

/// How often a second the browser draws: as often as the terminal shows a picture.
const RATE: u32 = 60;

/// What the display's thread and the view share.
struct Shared {
    conn: RustConnection,
    root: Window,
    wake: Wake,
    told: AtomicBool,
    alive: AtomicBool,
    /// The view looks at the pixels: while it does not, none are read and nobody is called for them.
    watched: AtomicBool,
    keyboard: Mutex<Keyboard>,
    clipboard: Mutex<Clipboard>,
    seen: Mutex<Seen>,
}

/// What the thread saw last.
#[derive(Default)]
struct Seen {
    frame: Frame,
    /// The part that changed since the view looked.
    changed: Option<Span>,
    windows: Windows,
    pointer: Pointer,
    copied: Option<String>,
    /// The operator's last click or key.
    input: Option<Instant>,
    held: Vec<Button>,
}

impl Shared {
    /// Calls the view, once until it has heard ([`Desk::heard`]).
    fn tell(&self) {
        if !self.told.swap(true, Ordering::AcqRel) {
            (self.wake)();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The hidden display. See the [crate docs](crate).
pub struct Desk {
    shared: Arc<Shared>,
    address: Address,
    /// The server, when this display started it: it ends with it.
    server: Mutex<Option<(Child, Option<Watch>)>>,
    /// Where its mouse pointers are; without them the terminal's pointer keeps its shape.
    pointers: Option<PathBuf>,
}

impl std::fmt::Debug for Desk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Desk")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Desk {
    /// Starts a display of `size` pixels with its files in `dir`; `wake` is called when there is something new.
    ///
    /// # Errors
    /// Xvfb is missing or does not start, or `dir` cannot be written.
    pub fn start(dir: &Path, size: (u16, u16), wake: Wake) -> Result<Self> {
        let (mut server, address) = server::start(dir)?;
        // The browser is asked to end first and needs a moment.
        let watch = Watch::over(server.id(), 3).ok();
        match follow(&address, Role::Owner(size), wake) {
            Ok(shared) => Ok(Self {
                shared,
                address,
                server: Mutex::new(Some((server, watch))),
                pointers: cursors::write(dir).ok(),
            }),
            Err(error) => {
                server::stop(&mut server);
                Err(error)
            }
        }
    }

    /// Shows the display another spidair started with its files in `dir`; it ends with that one.
    ///
    /// # Errors
    /// None runs.
    pub fn attach(dir: &Path, wake: Wake) -> Result<Self> {
        let address = server::running(dir)?;
        Ok(Self {
            // The one that started it may be gone (it was killed): then this one looks after its windows.
            shared: follow(&address, Role::Guest, wake)?,
            address,
            server: Mutex::new(None),
            pointers: None,
        })
    }

    /// Ends the display when it was started here. The browser on it should have ended before.
    pub fn end(&self) {
        if let Some((mut server, watch)) = lock(&self.server).take() {
            drop(watch);
            server::stop(&mut server);
            std::fs::remove_file(&self.address.cookies).ok();
        }
    }

    /// The environment that puts a program on this display.
    #[must_use]
    pub fn browser_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("DISPLAY".to_owned(), format!(":{}", self.address.number)),
            ("XAUTHORITY".to_owned(), self.address.cookies.display().to_string()),
        ];
        env.extend(
            self.pointers
                .iter()
                .map(|dir| ("XCURSOR_PATH".to_owned(), dir.display().to_string())),
        );
        env
    }

    /// The display's size in pixels.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        let seen = lock(&self.shared.seen);
        let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
        (side(seen.frame.width()), side(seen.frame.height()))
    }

    /// Gives the display another size; the browser's windows follow.
    pub fn resize(&self, (width, height): (u16, u16)) {
        let (width, height) = (width.clamp(64, LARGEST.0), height.clamp(64, LARGEST.1));
        if self.size() == (width, height) {
            return;
        }
        // A display that ended meanwhile says so itself.
        set_size(&self.shared.conn, self.shared.root, (width, height)).ok();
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

    /// Whether the view shows the picture. A page may change all the time (a video): while nobody looks, its pixels are not
    /// read and the view is not called for them. Turned on again, the whole picture is read at once.
    pub fn watch(&self, on: bool) {
        if self.shared.watched.swap(on, Ordering::AcqRel) != on && on {
            read(&self.shared, whole(&self.shared));
        }
    }

    /// Counts the whole picture as changed: the next look gets all of it.
    pub fn redraw(&self) {
        lock(&self.shared.seen).all_changed();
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
        input::point(&self.shared.conn, self.shared.root, (x, y));
    }

    /// Presses or lets go of a mouse button.
    pub fn button(&self, button: Button, down: bool, mods: Mods) {
        {
            let mut seen = lock(&self.shared.seen);
            seen.input = Some(Instant::now());
            seen.held.retain(|held| *held != button);
            if down {
                seen.held.push(button);
            }
        }
        input::button(&self.shared.conn, &mut lock(&self.shared.keyboard), button, down, mods);
    }

    /// Lets go of every button that is held: the mouse left the view.
    pub fn let_go(&self) {
        let held = std::mem::take(&mut lock(&self.shared.seen).held);
        for button in held {
            input::button(
                &self.shared.conn,
                &mut lock(&self.shared.keyboard),
                button,
                false,
                Mods::default(),
            );
        }
    }

    /// Turns the wheel by steps: right and down are positive.
    pub fn wheel(&self, right: i32, down: i32, mods: Mods) {
        input::wheel(&self.shared.conn, &mut lock(&self.shared.keyboard), (right, down), mods);
    }

    /// Presses a key.
    pub fn key(&self, key: Key, mods: Mods) {
        lock(&self.shared.seen).input = Some(Instant::now());
        input::key(&self.shared.conn, &mut lock(&self.shared.keyboard), key, mods);
    }

    /// Pastes `text` where the browser's cursor is.
    pub fn paste(&self, text: String) {
        lock(&self.shared.clipboard).offer(&self.shared.conn, text);
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        input::key(
            &self.shared.conn,
            &mut lock(&self.shared.keyboard),
            Key::Char('v'),
            ctrl,
        );
    }

    /// The text the operator copied in the browser since the last call.
    #[must_use]
    pub fn take_copied(&self) -> Option<String> {
        lock(&self.shared.seen).copied.take()
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.end();
    }
}

impl Seen {
    fn all_changed(&mut self) {
        self.changed = Some(Span {
            x: 0,
            y: 0,
            width: self.frame.width(),
            height: self.frame.height(),
        });
    }
}

/// Gives the display another size: its one monitor gets a mode of that size, since a screen cannot be smaller than its
/// monitor. The server is held meanwhile, so no program sees the steps between.
fn set_size(conn: &RustConnection, root: Window, size: (u16, u16)) -> std::result::Result<(), ReplyError> {
    conn.grab_server()?;
    let done = change_mode(conn, root, size);
    conn.ungrab_server()?;
    conn.flush()?;
    done
}

fn change_mode(
    conn: &RustConnection,
    root: Window,
    (width, height): (u16, u16),
) -> std::result::Result<(), ReplyError> {
    let now = conn.randr_get_screen_resources(root)?.reply()?;
    let (Some(crtc), Some(output)) = (now.crtcs.first().copied(), now.outputs.first().copied()) else {
        return Ok(());
    };
    let before = conn.randr_get_crtc_info(crtc, 0)?.reply()?.mode;
    let name = format!("spidair-{width}x{height}-{before}");
    let mode = ModeInfo {
        width,
        height,
        dot_clock: u32::from(width) * u32::from(height) * RATE,
        htotal: width,
        vtotal: height,
        name_len: u16::try_from(name.len()).unwrap_or(0),
        ..ModeInfo::default()
    };
    let mode = conn.randr_create_mode(root, mode, name.as_bytes())?.reply()?.mode;
    conn.randr_add_output_mode(output, mode)?.check()?;
    let set = |mode: u32, outputs: &[u32]| -> std::result::Result<(), ReplyError> {
        conn.randr_set_crtc_config(crtc, 0, 0, 0, 0, mode, Rotation::ROTATE0, outputs)?
            .reply()?;
        Ok(())
    };
    set(x11rb::NONE, &[])?;
    // The size in millimetres gives 96 dots an inch, so nothing scales text by it.
    let mm = |pixels: u16| (u32::from(pixels) * 254 / 960).max(1);
    conn.randr_set_screen_size(root, width, height, mm(width), mm(height))?
        .check()?;
    set(mode, &[output])?;
    if before != x11rb::NONE {
        conn.randr_delete_output_mode(output, before)?.ignore_error();
        conn.randr_destroy_mode(before)?.ignore_error();
    }
    Ok(())
}

/// How a display is followed.
#[derive(Clone, Copy)]
enum Role {
    /// It was started here, for this size.
    Owner((u16, u16)),
    /// Another spidair started it.
    Guest,
}

/// Connects and starts the thread.
fn follow(address: &Address, role: Role, wake: Wake) -> Result<Arc<Shared>> {
    let conn = server::connect(address)?;
    let failed = |error: ReplyError| Error::Server(error.to_string());
    let root = conn.setup().roots.first().map_or(0, |screen| screen.root);
    let manager = match role {
        Role::Owner(size) => {
            set_size(&conn, root, size).map_err(failed)?;
            Some(Manager::new(&conn, root).map_err(failed)?)
        }
        // Refused while the other one manages the windows.
        Role::Guest => Manager::new(&conn, root).ok().map(|mut manager| {
            manager.adopt(&conn);
            manager
        }),
    };
    if manager.is_none() {
        let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        conn.change_window_attributes(root, &aux).ok();
    }
    let clipboard = subscribe(&conn, root).map_err(failed)?;
    let now = conn
        .get_geometry(root)
        .map_err(|error| Error::Server(error.to_string()))?
        .reply()
        .map_err(failed)?;
    let mut seen = Seen {
        frame: Frame::new(u32::from(now.width), u32::from(now.height)),
        ..Seen::default()
    };
    if let Some(manager) = &manager {
        seen.windows = manager.state();
    } else {
        // The other spidair manages the windows; a browser is there, or that one would have ended the display.
        seen.windows.browsers = 1;
    }
    let shared = Arc::new(Shared {
        keyboard: Mutex::new(Keyboard::read(&conn)?),
        conn,
        root,
        wake,
        told: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        watched: AtomicBool::new(true),
        clipboard: Mutex::new(clipboard),
        seen: Mutex::new(seen),
    });
    if let Some(manager) = &manager {
        manager.fit(&shared.conn, (now.width, now.height));
    }
    let thread = Arc::clone(&shared);
    thread::Builder::new()
        .name("spidair-desk".into())
        .spawn(move || run(&thread, manager))?;
    Ok(shared)
}

/// Asks for the events: changed pixels, the pointer's shape, copies.
fn subscribe(conn: &RustConnection, root: Window) -> std::result::Result<Clipboard, ReplyError> {
    conn.xfixes_query_version(5, 0)?.reply()?;
    conn.damage_query_version(1, 1)?.reply()?;
    let clipboard = Clipboard::new(conn, root)?;
    conn.xfixes_select_cursor_input(root, CursorNotifyMask::DISPLAY_CURSOR)?;
    let damage = conn
        .generate_id()
        .map_err(|_| x11rb::errors::ConnectionError::UnknownError)?;
    conn.damage_create(damage, root, ReportLevel::NON_EMPTY)?;
    conn.flush()?;
    Ok(clipboard)
}

/// The display's thread: it ends with the connection.
fn run(shared: &Shared, mut manager: Option<Manager>) {
    // On a display that ran before there is a picture already.
    read(shared, whole(shared));
    while let Ok(event) = shared.conn.wait_for_event() {
        if handle(shared, manager.as_mut(), &event).is_err() {
            break;
        }
    }
    shared.alive.store(false, Ordering::Release);
    shared.tell();
}

fn whole(shared: &Shared) -> Span {
    let seen = lock(&shared.seen);
    Span {
        x: 0,
        y: 0,
        width: seen.frame.width(),
        height: seen.frame.height(),
    }
}

fn handle(shared: &Shared, manager: Option<&mut Manager>, event: &Event) -> std::result::Result<(), ReplyError> {
    let conn = &shared.conn;
    match event {
        Event::DamageNotify(event) if !shared.watched.load(Ordering::Acquire) => {
            // Taken note of, so that the server tells of the next change.
            conn.damage_subtract(event.damage, x11rb::NONE, x11rb::NONE)?;
            conn.flush()?;
        }
        Event::DamageNotify(event) => {
            let region = conn
                .generate_id()
                .map_err(|_| x11rb::errors::ConnectionError::UnknownError)?;
            conn.xfixes_create_region(region, &[])?;
            conn.damage_subtract(event.damage, x11rb::NONE, region)?;
            let part = conn.xfixes_fetch_region(region)?.reply()?.extents;
            conn.xfixes_destroy_region(region)?;
            read(
                shared,
                Span {
                    x: u32::try_from(part.x).unwrap_or(0),
                    y: u32::try_from(part.y).unwrap_or(0),
                    width: u32::from(part.width),
                    height: u32::from(part.height),
                },
            );
        }
        Event::ConfigureNotify(event) if event.window == shared.root => {
            {
                let mut seen = lock(&shared.seen);
                seen.frame = Frame::new(u32::from(event.width), u32::from(event.height));
                seen.changed = None;
            }
            if let Some(manager) = manager {
                manager.fit(conn, (event.width, event.height));
            }
            read(shared, whole(shared));
        }
        Event::XfixesCursorNotify(_) => {
            let picture = conn.xfixes_get_cursor_image()?.reply()?.cursor_image;
            let pointer = Pointer(picture.first().copied().and_then(cursors::name_of));
            lock(&shared.seen).pointer = pointer;
            shared.tell();
        }
        event => {
            let copied = lock(&shared.clipboard).handle(conn, event);
            if let Some(text) = copied {
                let mut seen = lock(&shared.seen);
                if seen
                    .input
                    .is_some_and(|at| (Duration::ZERO..OWN_COPY).contains(&at.elapsed()))
                {
                    seen.copied = Some(text);
                }
                drop(seen);
                shared.tell();
            }
            let size = {
                let whole = whole(shared);
                (
                    u16::try_from(whole.width).unwrap_or(u16::MAX),
                    u16::try_from(whole.height).unwrap_or(u16::MAX),
                )
            };
            if let Some(manager) = manager
                && manager.handle(conn, event, size)
            {
                let mut seen = lock(&shared.seen);
                let drawn = seen.windows.drawn && manager.state().browsers > 0;
                seen.windows = Windows {
                    drawn,
                    ..manager.state()
                };
                drop(seen);
                shared.tell();
            }
        }
    }
    Ok(())
}

/// Reads a part of the display into the picture and tells the view.
fn read(shared: &Shared, span: Span) {
    let whole = whole(shared);
    let Some(span) = span.within(whole.width, whole.height) else {
        return;
    };
    let short = |v: u32| i16::try_from(v).unwrap_or(i16::MAX);
    let size = |v: u32| u16::try_from(v).unwrap_or(u16::MAX);
    let image = shared.conn.get_image(
        ImageFormat::Z_PIXMAP,
        shared.root,
        short(span.x),
        short(span.y),
        size(span.width),
        size(span.height),
        !0,
    );
    // A resize between the event and the read fails here; its own event reads everything again.
    let Some(image) = image.ok().and_then(|cookie| cookie.reply().ok()) else {
        return;
    };
    {
        let mut seen = lock(&shared.seen);
        seen.frame.put(span, &image.data);
        seen.changed = Some(seen.changed.map_or(span, |before| before.with(span)));
        // A page that goes white later is still a page.
        if !seen.windows.drawn {
            seen.windows.drawn = is_drawn(&seen.frame);
        }
    }
    shared.tell();
}

/// Whether a window has more on it than one empty colour: looked for on a coarse grid.
fn is_drawn(frame: &Frame) -> bool {
    let mut colours = std::collections::BTreeSet::new();
    for y in (0..frame.height()).step_by(7) {
        for [blue, green, red, _] in frame.row(y, 0, frame.width()).as_chunks::<4>().0.iter().step_by(7) {
            colours.insert([*blue, *green, *red]);
            if colours.len() > 3 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_drawn_once_it_has_more_than_a_few_colours() {
        let bars = |colours: u8| {
            let mut frame = Frame::new(70, 14);
            for at in 0..colours {
                let bar = Span {
                    x: u32::from(at) * 7,
                    y: 0,
                    width: 7,
                    height: 14,
                };
                frame.put(bar, &[at + 1; 7 * 14 * 4]);
            }
            is_drawn(&frame)
        };
        // The rest of the picture is one more colour.
        assert!(!bars(0) && !bars(2) && bars(3) && bars(9));
    }
}
