//! A small X program for the tests of the hidden display and of the tab that shows it: one window that fills itself with
//! colours, tells what mouse and keys it gets, and copies. It stands in the browser's place.

#![expect(
    clippy::unwrap_used,
    reason = "test support: a lost display fails the test with its reason"
)]

use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, PropMode,
    Rectangle, SelectionNotifyEvent, Window, WindowClass,
};
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

/// How long a test waits for something that must come.
const PATIENCE: Duration = Duration::from_secs(5);

/// Waits until `ready`, up to five seconds.
///
/// # Panics
/// It did not come.
pub fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !ready() {
        assert!(Instant::now() < end, "no {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Connects to the display that `env` names (`DISPLAY`, `XAUTHORITY`), with its cookie or without.
///
/// # Errors
/// The display refuses.
pub fn connect(env: &[(String, String)], cookie: bool) -> Result<RustConnection, String> {
    let value = |name: &str| env.iter().find(|(key, _)| key == name).unwrap().1.clone();
    let socket = format!("/tmp/.X11-unix/X{}", value("DISPLAY").trim_start_matches(':'));
    let (stream, _) = DefaultStream::from_unix_stream(UnixStream::connect(socket).unwrap()).unwrap();
    let (name, data) = if cookie {
        let file = std::fs::read(value("XAUTHORITY")).unwrap();
        (b"MIT-MAGIC-COOKIE-1".to_vec(), file[file.len() - 16..].to_vec())
    } else {
        (Vec::new(), Vec::new())
    };
    RustConnection::connect_to_stream_with_auth_info(stream, 0, name, data).map_err(|error| error.to_string())
}

/// The titles of the windows on the display that `env` names, as their programs set them.
///
/// # Panics
/// The display refuses.
pub fn titles(env: &[(String, String)]) -> Vec<String> {
    let conn = connect(env, true).unwrap();
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
    let (name, utf8) = (atom("_NET_WM_NAME"), atom("UTF8_STRING"));
    let windows = conn
        .query_tree(conn.setup().roots[0].root)
        .unwrap()
        .reply()
        .unwrap()
        .children;
    windows
        .into_iter()
        .filter_map(|window| {
            // A window may be gone by now.
            let reply = conn
                .get_property(false, window, name, utf8, 0, 256)
                .ok()?
                .reply()
                .ok()?;
            (!reply.value.is_empty()).then(|| String::from_utf8_lossy(&reply.value).into_owned())
        })
        .collect()
}

/// What the program got from the mouse or the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// A button went down (4 to 7 are the wheel) at a place, with these modifiers held.
    Press(u8, (i16, i16), u16),
    /// A button was let go.
    Release(u8, (i16, i16)),
    /// The mouse moved here.
    Move((i16, i16)),
    /// A key, as the symbol a program reads, with these modifiers held. Shift, Ctrl and Alt themselves are left out.
    Key(u32, u16),
}

/// The program. See the [module docs](self).
pub struct XProgram {
    conn: RustConnection,
    window: Window,
}

impl XProgram {
    /// Opens the window on the display that `env` names, and waits until it is shown.
    ///
    /// # Panics
    /// The display does not show it.
    pub fn open(env: &[(String, String)]) -> Self {
        let conn = connect(env, true).unwrap();
        let window = window(&conn, None);
        let program = Self { conn, window };
        program.event("window on the display", |event| {
            matches!(event, Event::Expose(_)).then_some(())
        });
        program
    }

    /// Opens a dialog of the window, `size` large.
    pub fn dialog(&self) -> Window {
        window(&self.conn, Some(self.window))
    }

    /// Closes a dialog.
    pub fn close(&self, window: Window) {
        self.conn.destroy_window(window).unwrap();
        self.conn.flush().unwrap();
    }

    /// Takes a window off the display without closing it.
    pub fn hide(&self, window: Window) {
        self.conn.unmap_window(window).unwrap();
        self.conn.flush().unwrap();
    }

    /// Closes the program's own window; the program goes on without one.
    pub fn close_window(&self) {
        self.close(self.window);
    }

    /// The place and size of a window (the program's own without one).
    pub fn place(&self, window: Option<Window>) -> (i16, i16, u16, u16) {
        let place = self
            .conn
            .get_geometry(window.unwrap_or(self.window))
            .unwrap()
            .reply()
            .unwrap();
        (place.x, place.y, place.width, place.height)
    }

    /// Asks for another size of a window (the program's own without one).
    pub fn ask_for_size(&self, window: Option<Window>, width: u32, height: u32) {
        let aux = ConfigureWindowAux::new().width(width).height(height);
        self.conn.configure_window(window.unwrap_or(self.window), &aux).unwrap();
        self.conn.flush().unwrap();
    }

    /// The next size the program's window is told.
    pub fn told_size(&self) -> (u16, u16) {
        self.event("size", |event| match event {
            Event::ConfigureNotify(event) if event.window == self.window => Some((event.width, event.height)),
            _ => None,
        })
    }

    /// How many sizes the display's monitor knows.
    pub fn monitor_sizes(&self) -> usize {
        let root = self.conn.setup().roots[0].root;
        self.conn
            .randr_get_screen_resources(root)
            .unwrap()
            .reply()
            .unwrap()
            .modes
            .len()
    }

    /// How often a second the display's monitor draws.
    pub fn refresh_rate(&self) -> u32 {
        let root = self.conn.setup().roots[0].root;
        let monitor = self.conn.randr_get_screen_resources(root).unwrap().reply().unwrap();
        let now = self
            .conn
            .randr_get_crtc_info(monitor.crtcs[0], 0)
            .unwrap()
            .reply()
            .unwrap()
            .mode;
        let mode = monitor.modes.iter().find(|mode| mode.id == now).unwrap();
        mode.dot_clock / (u32::from(mode.htotal) * u32::from(mode.vtotal)).max(1)
    }

    /// The window that has the keys.
    pub fn focused(&self) -> Window {
        self.conn.get_input_focus().unwrap().reply().unwrap().focus
    }

    /// The program's window.
    pub fn window(&self) -> Window {
        self.window
    }

    /// Whether the program's window carries the state `name` (such as `_NET_WM_STATE_FULLSCREEN`).
    pub fn has_state(&self, name: &str) -> bool {
        let states = self
            .conn
            .get_property(false, self.window, self.atom("_NET_WM_STATE"), AtomEnum::ATOM, 0, 16)
            .unwrap()
            .reply()
            .unwrap();
        let wanted = self.atom(name);
        states
            .value32()
            .is_some_and(|mut states| states.any(|state| state == wanted))
    }

    /// Asks the window manager to add (or take away) the full-screen state, as a video does.
    pub fn ask_for_full_screen(&self, on: bool) {
        self.ask_the_manager(
            "_NET_WM_STATE",
            [u32::from(on), self.atom("_NET_WM_STATE_FULLSCREEN"), 0, 0, 0],
        );
    }

    /// Sends the window manager a message about the program's window, such as `_NET_ACTIVE_WINDOW` (to come to the front).
    pub fn ask_the_manager(&self, message: &str, data: [u32; 5]) {
        let (kind, root) = (self.atom(message), self.conn.setup().roots[0].root);
        let message = x11rb::protocol::xproto::ClientMessageEvent::new(32, self.window, kind, data);
        let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
        self.conn.send_event(false, root, mask, message).unwrap();
        self.conn.flush().unwrap();
    }

    /// Gives the window a mouse pointer of one pixel in the colour `colour` (`0xRRGGBB`).
    pub fn set_pointer(&self, colour: u32) {
        let ids: Vec<u32> = std::iter::from_fn(|| self.conn.generate_id().ok()).take(3).collect();
        let [dot, gc, pointer] = ids[..] else { return };
        self.conn.create_pixmap(1, dot, self.window, 1, 1).unwrap();
        self.conn.create_gc(gc, dot, &CreateGCAux::new().foreground(1)).unwrap();
        let all = Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        self.conn.poly_fill_rectangle(dot, gc, &[all]).unwrap();
        // The protocol has 16 bits a colour.
        let [_, red, green, blue] = colour.to_be_bytes().map(|part| u16::from(part) * 0x101);
        self.conn
            .create_cursor(pointer, dot, dot, red, green, blue, 0, 0, 0, 0, 0)
            .unwrap();
        let aux = x11rb::protocol::xproto::ChangeWindowAttributesAux::new().cursor(pointer);
        self.conn.change_window_attributes(self.window, &aux).unwrap();
        self.conn.flush().unwrap();
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    /// The first event `pick` takes; the ones before it are dropped.
    ///
    /// # Panics
    /// None came.
    pub fn event<T>(&self, what: &str, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let mut found = None;
        wait(what, || {
            while found.is_none()
                && let Some(event) = self.conn.poll_for_event().unwrap()
            {
                found = pick(&event);
            }
            found.is_some()
        });
        found.unwrap()
    }

    /// Fills a rectangle of the window with a colour (`0xRRGGBB`).
    pub fn draw(&self, colour: u32, (x, y): (i16, i16), (width, height): (u16, u16)) {
        let gc = self.conn.generate_id().unwrap();
        self.conn
            .create_gc(gc, self.window, &CreateGCAux::new().foreground(colour))
            .unwrap();
        self.conn
            .poly_fill_rectangle(self.window, gc, &[Rectangle { x, y, width, height }])
            .unwrap();
        self.conn.free_gc(gc).unwrap();
        self.conn.flush().unwrap();
    }

    /// The next input.
    pub fn input(&self) -> Input {
        self.event("input", |event| self.read_input(event))
    }

    /// The next input that is no move of the mouse.
    pub fn press(&self) -> Input {
        self.event("press", |event| {
            self.read_input(event).filter(|input| !matches!(input, Input::Move(_)))
        })
    }

    /// Every input that has come so far.
    pub fn inputs(&self) -> Vec<Input> {
        // What the display was sent before this is there after a round trip.
        self.conn.sync().unwrap();
        std::iter::from_fn(|| self.conn.poll_for_event().unwrap())
            .filter_map(|event| self.read_input(&event))
            .collect()
    }

    fn read_input(&self, event: &Event) -> Option<Input> {
        match event {
            Event::ButtonPress(event) => Some(Input::Press(
                event.detail,
                (event.event_x, event.event_y),
                u16::from(event.state),
            )),
            Event::ButtonRelease(event) => Some(Input::Release(event.detail, (event.event_x, event.event_y))),
            Event::MotionNotify(event) => Some(Input::Move((event.event_x, event.event_y))),
            Event::KeyPress(event) => {
                let state = u16::from(event.state);
                let map = self
                    .conn
                    .get_keyboard_mapping(event.detail, 1)
                    .unwrap()
                    .reply()
                    .unwrap();
                // A key with one symbol has it with Shift too.
                let shifted = map.keysyms[usize::from(state & 1)];
                let symbol = if shifted == 0 { map.keysyms[0] } else { shifted };
                (!(0xffe1..=0xffee).contains(&symbol)).then_some(Input::Key(symbol, state))
            }
            _ => None,
        }
    }

    /// Copies `text`: takes the clipboard and hands the text over when the display asks for it. A text longer than `piece`
    /// goes in pieces, as a program sends a long one.
    pub fn copy(&self, text: &str, piece: usize) {
        self.conn
            .set_selection_owner(self.window, self.atom("CLIPBOARD"), x11rb::CURRENT_TIME)
            .unwrap();
        self.conn.flush().unwrap();
        let request = self.event("question for the copy", |event| match event {
            Event::SelectionRequest(event) => Some(*event),
            _ => None,
        });
        let put = |kind: u32, bytes: &[u8]| {
            self.conn
                .change_property8(PropMode::REPLACE, request.requestor, request.property, kind, bytes)
                .unwrap();
        };
        let long = text.len() > piece;
        if long {
            let aux = x11rb::protocol::xproto::ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            self.conn.change_window_attributes(request.requestor, &aux).unwrap();
            put(self.atom("INCR"), &[0; 4]);
        } else {
            put(request.target, text.as_bytes());
        }
        let answer = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: request.property,
        };
        self.conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, answer)
            .unwrap();
        self.conn.flush().unwrap();
        if !long {
            return;
        }
        // Each piece goes when the one before was taken; an empty one says that it was the last.
        let end: &[u8] = &[];
        for part in text.as_bytes().chunks(piece).chain(std::iter::once(end)) {
            self.event("room for the next piece", |event| match event {
                Event::PropertyNotify(event) if event.atom == request.property => {
                    (event.state == x11rb::protocol::xproto::Property::DELETE).then_some(())
                }
                _ => None,
            });
            put(request.target, part);
            self.conn.flush().unwrap();
        }
    }

    /// Up to 4,000 bytes of `property` from byte `from`, and how many bytes come after them.
    fn piece(&self, property: Atom, from: usize) -> (Vec<u8>, u32) {
        let at = u32::try_from(from / 4).unwrap();
        let reply = self
            .conn
            .get_property(false, self.window, property, AtomEnum::ANY, at, 1000);
        let reply = reply.unwrap().reply().unwrap();
        (reply.value, reply.bytes_after)
    }

    /// Asks for the clipboard's text as `target` (`UTF8_STRING`, `TARGETS`); `None` when its owner has none of that kind.
    pub fn clipboard(&self, target: &str) -> Option<Vec<u8>> {
        let property = self.atom("PASTED");
        self.conn
            .convert_selection(
                self.window,
                self.atom("CLIPBOARD"),
                self.atom(target),
                property,
                x11rb::CURRENT_TIME,
            )
            .unwrap();
        self.conn.flush().unwrap();
        let answer = self.event("answer of the clipboard", |event| match event {
            Event::SelectionNotify(event) => Some(event.property),
            _ => None,
        });
        (answer != x11rb::NONE).then(|| {
            // Read in pieces of 4,000 bytes until none is left, then taken away.
            let (mut all, mut left) = self.piece(property, 0);
            while left > 0 {
                let (more, after) = self.piece(property, all.len());
                all.extend(more);
                left = after;
            }
            self.conn.delete_property(self.window, property).unwrap();
            self.conn.flush().unwrap();
            all
        })
    }
}

/// A window of 50x40 pixels at (5, 5); of `owner`, when it is a dialog.
fn window(conn: &RustConnection, owner: Option<Window>) -> Window {
    let window = conn.generate_id().unwrap();
    let events = EventMask::KEY_PRESS
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION
        | EventMask::STRUCTURE_NOTIFY
        | EventMask::PROPERTY_CHANGE
        | EventMask::EXPOSURE;
    let aux = CreateWindowAux::new().event_mask(events);
    let root = conn.setup().roots[0].root;
    conn.create_window(24, window, root, 5, 5, 50, 40, 0, WindowClass::INPUT_OUTPUT, 0, &aux)
        .unwrap();
    if let Some(owner) = owner {
        conn.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_TRANSIENT_FOR,
            AtomEnum::WINDOW,
            &[owner],
        )
        .unwrap();
    }
    conn.map_window(window).unwrap();
    conn.flush().unwrap();
    window
}
