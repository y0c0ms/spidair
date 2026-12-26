//! The window manager of the hidden display: a browser window fills it, a dialog stands in the middle, and the newest one
//! has the keys. A window without a manager cannot take keys, and a dialog would open in a corner.

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, CONFIGURE_NOTIFY_EVENT, ChangeWindowAttributesAux, ConfigureNotifyEvent, ConfigureRequestEvent,
    ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, MapState, PropMode, StackMode,
    Window, WindowClass,
};
use x11rb::rust_connection::{ReplyError, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

use crate::Windows;

x11rb::atom_manager! {
    /// The names a window manager shares with the programs.
    pub(crate) Names: NamesCookie {
        _NET_SUPPORTED,
        _NET_SUPPORTING_WM_CHECK,
        _NET_ACTIVE_WINDOW,
        _NET_WM_NAME,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_STATE_MAXIMIZED_HORZ,
        _NET_WM_STATE_MAXIMIZED_VERT,
        _NET_WORKAREA,
        UTF8_STRING,
    }
}

/// A window the manager looks after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Managed {
    id: Window,
    dialog: bool,
}

/// The windows, the newest last.
pub(crate) struct Manager {
    names: Names,
    root: Window,
    windows: Vec<Managed>,
}

impl Manager {
    /// Becomes the display's window manager.
    pub(crate) fn new(conn: &RustConnection, root: Window) -> Result<Self, ReplyError> {
        let names = Names::new(conn)?.reply()?;
        let events = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY | EventMask::STRUCTURE_NOTIFY;
        conn.change_window_attributes(root, &ChangeWindowAttributesAux::new().event_mask(events))?
            .check()?;
        // The proof that a manager runs, which toolkits look for before they trust the rest.
        let proof = conn
            .generate_id()
            .map_err(|_| x11rb::errors::ConnectionError::UnknownError)?;
        conn.create_window(
            0,
            proof,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::default(),
        )?;
        for window in [root, proof] {
            conn.change_property32(
                PropMode::REPLACE,
                window,
                names._NET_SUPPORTING_WM_CHECK,
                AtomEnum::WINDOW,
                &[proof],
            )?;
        }
        conn.change_property8(
            PropMode::REPLACE,
            proof,
            names._NET_WM_NAME,
            names.UTF8_STRING,
            b"spidair",
        )?;
        let supported = [
            names._NET_ACTIVE_WINDOW,
            names._NET_WM_STATE,
            names._NET_WM_STATE_FULLSCREEN,
            names._NET_WM_STATE_MAXIMIZED_HORZ,
            names._NET_WM_STATE_MAXIMIZED_VERT,
            names._NET_WORKAREA,
        ];
        conn.change_property32(
            PropMode::REPLACE,
            root,
            names._NET_SUPPORTED,
            AtomEnum::ATOM,
            &supported,
        )?;
        Ok(Self {
            names,
            root,
            windows: Vec::new(),
        })
    }

    /// Looks after the windows that are open already.
    pub(crate) fn adopt(&mut self, conn: &RustConnection) {
        let children = conn.query_tree(self.root).ok().and_then(|cookie| cookie.reply().ok());
        for id in children.map(|tree| tree.children).unwrap_or_default() {
            let shown = conn
                .get_window_attributes(id)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|window| window.map_state == MapState::VIEWABLE && !window.override_redirect);
            if shown {
                let dialog = is_dialog(conn, id);
                self.windows.push(Managed { id, dialog });
            }
        }
        self.focus(conn);
    }

    pub(crate) fn state(&self) -> Windows {
        Windows {
            browsers: self.windows.iter().filter(|window| !window.dialog).count(),
            dialog: self.windows.last().is_some_and(|window| window.dialog),
            drawn: false,
        }
    }

    /// Handles a window event; true when the list of windows may have changed.
    pub(crate) fn handle(&mut self, conn: &RustConnection, event: &Event, size: (u16, u16)) -> bool {
        match event {
            Event::MapRequest(event) => self.map(conn, event.window, size),
            Event::ConfigureRequest(event) => {
                self.configure(conn, event, size);
                return false;
            }
            // A window that is destroyed is taken off first.
            Event::UnmapNotify(event) => self.forget(conn, event.window),
            Event::ClientMessage(event) if event.type_ == self.names._NET_WM_STATE => {
                let [action, first, second, ..] = event.data.as_data32();
                if [first, second].contains(&self.names._NET_WM_STATE_FULLSCREEN) {
                    self.fill(conn, event.window, action != 0, size);
                }
                return false;
            }
            Event::ClientMessage(event) if event.type_ == self.names._NET_ACTIVE_WINDOW => {
                self.raise(conn, event.window);
            }
            _ => return false,
        }
        true
    }

    /// Fits every window to the display's new size.
    pub(crate) fn fit(&self, conn: &RustConnection, size: (u16, u16)) {
        let area = [0, 0, u32::from(size.0), u32::from(size.1)];
        conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.names._NET_WORKAREA,
            AtomEnum::CARDINAL,
            &area,
        )
        .ok();
        for window in &self.windows {
            if window.dialog {
                Self::centre(conn, window.id, size);
            } else {
                place(conn, window.id, (0, 0), size);
            }
        }
        conn.flush().ok();
    }

    fn map(&mut self, conn: &RustConnection, id: Window, size: (u16, u16)) {
        let dialog = is_dialog(conn, id);
        if dialog {
            Self::centre(conn, id, size);
        } else {
            self.fill(conn, id, false, size);
        }
        conn.map_window(id).ok();
        self.windows.retain(|window| window.id != id);
        self.windows.push(Managed { id, dialog });
        self.focus(conn);
    }

    /// Gives a browser window the whole display; `alone` without its tabs and address bar (a video in full screen).
    fn fill(&self, conn: &RustConnection, id: Window, alone: bool, size: (u16, u16)) {
        let mut state: Vec<Atom> = vec![
            self.names._NET_WM_STATE_MAXIMIZED_HORZ,
            self.names._NET_WM_STATE_MAXIMIZED_VERT,
        ];
        if alone {
            state.push(self.names._NET_WM_STATE_FULLSCREEN);
        }
        conn.change_property32(PropMode::REPLACE, id, self.names._NET_WM_STATE, AtomEnum::ATOM, &state)
            .ok();
        place(conn, id, (0, 0), size);
        conn.flush().ok();
    }

    fn centre(conn: &RustConnection, id: Window, (width, height): (u16, u16)) {
        let Some(own) = conn.get_geometry(id).ok().and_then(|cookie| cookie.reply().ok()) else {
            return;
        };
        let (w, h) = (own.width.min(width), own.height.min(height));
        place(conn, id, ((width - w) / 2, (height - h) / 2), (w, h));
    }

    /// A window that is not shown yet, or a dialog, may choose its size; a browser window has the display's.
    fn configure(&self, conn: &RustConnection, event: &ConfigureRequestEvent, (width, height): (u16, u16)) {
        if self
            .windows
            .iter()
            .any(|window| window.id == event.window && !window.dialog)
        {
            // A request that is refused must be answered with the size the window has, or the program believes its own.
            let kept = ConfigureNotifyEvent {
                response_type: CONFIGURE_NOTIFY_EVENT,
                sequence: 0,
                event: event.window,
                window: event.window,
                above_sibling: x11rb::NONE,
                x: 0,
                y: 0,
                width,
                height,
                border_width: 0,
                override_redirect: false,
            };
            conn.send_event(false, event.window, EventMask::STRUCTURE_NOTIFY, kept)
                .ok();
            conn.flush().ok();
            return;
        }
        let aux = ConfigureWindowAux::from_configure_request(event)
            .sibling(None)
            .stack_mode(None);
        conn.configure_window(event.window, &aux).ok();
        conn.flush().ok();
    }

    fn raise(&mut self, conn: &RustConnection, id: Window) {
        if let Some(at) = self.windows.iter().position(|window| window.id == id) {
            let window = self.windows.remove(at);
            self.windows.push(window);
            self.focus(conn);
        }
    }

    fn forget(&mut self, conn: &RustConnection, id: Window) {
        let before = self.windows.len();
        self.windows.retain(|window| window.id != id);
        if self.windows.len() != before {
            self.focus(conn);
        }
    }

    /// The newest window is in front and has the keys.
    fn focus(&self, conn: &RustConnection) {
        let Some(front) = self.windows.last() else {
            return;
        };
        conn.configure_window(front.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .ok();
        conn.set_input_focus(InputFocus::PARENT, front.id, x11rb::CURRENT_TIME)
            .ok();
        conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.names._NET_ACTIVE_WINDOW,
            AtomEnum::WINDOW,
            &[front.id],
        )
        .ok();
        conn.flush().ok();
    }
}

/// A dialog names the window it belongs to.
fn is_dialog(conn: &RustConnection, id: Window) -> bool {
    conn.get_property(false, id, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, 0, 1)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|reply| reply.value_len > 0)
}

fn place(conn: &RustConnection, id: Window, (x, y): (u16, u16), (width, height): (u16, u16)) {
    let aux = ConfigureWindowAux::new()
        .x(i32::from(x))
        .y(i32::from(y))
        .width(u32::from(width.max(1)))
        .height(u32::from(height.max(1)))
        .border_width(0);
    conn.configure_window(id, &aux).ok();
}
