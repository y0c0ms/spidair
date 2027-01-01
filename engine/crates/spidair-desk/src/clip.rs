//! The display's clipboard: what the browser copies is read, and what the operator pastes is offered to it.

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::rust_connection::{ReplyError, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

/// The longest text taken from the browser, in the protocol's words of four bytes.
const LONGEST_WORDS: u32 = 2 << 20;
/// The same in bytes.
const LONGEST: usize = 8 << 20;
/// What a request needs beside the text it carries.
const REQUEST: usize = 64;

x11rb::atom_manager! {
    /// The names of the clipboard's protocol.
    pub(crate) Names: NamesCookie {
        CLIPBOARD,
        INCR,
        TARGETS,
        UTF8_STRING,
        SPIDAIR_COPIED,
    }
}

/// The clipboard's window and what goes through it.
pub(crate) struct Clipboard {
    names: Names,
    window: Window,
    /// The text offered to the browser.
    offered: String,
    /// The pieces of a long text that the browser sends one after the other.
    pieces: Option<Vec<u8>>,
}

impl Clipboard {
    pub(crate) fn new(conn: &RustConnection, root: Window) -> Result<Self, ReplyError> {
        let names = Names::new(conn)?.reply()?;
        let window = conn
            .generate_id()
            .map_err(|_| x11rb::errors::ConnectionError::UnknownError)?;
        let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
        conn.create_window(0, window, root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux)?;
        conn.xfixes_select_selection_input(window, names.CLIPBOARD, SelectionEventMask::SET_SELECTION_OWNER)?;
        Ok(Self {
            names,
            window,
            offered: String::new(),
            pieces: None,
        })
    }

    /// Offers `text` to the browser's next paste.
    pub(crate) fn offer(&mut self, conn: &RustConnection, text: String) {
        self.offered = text;
        conn.set_selection_owner(self.window, self.names.CLIPBOARD, x11rb::CURRENT_TIME)
            .ok();
        conn.flush().ok();
    }

    /// Handles a clipboard event; the text when the browser copied one and it is here whole.
    pub(crate) fn handle(&mut self, conn: &RustConnection, event: &Event) -> Option<String> {
        match event {
            Event::XfixesSelectionNotify(event) if event.owner != self.window => {
                let names = &self.names;
                conn.convert_selection(
                    self.window,
                    names.CLIPBOARD,
                    names.UTF8_STRING,
                    names.SPIDAIR_COPIED,
                    x11rb::CURRENT_TIME,
                )
                .ok();
                conn.flush().ok();
                None
            }
            // A refusal leaves nothing to take.
            Event::SelectionNotify(_) => {
                let (kind, bytes) = self.take(conn)?;
                if kind == self.names.INCR {
                    self.pieces = Some(Vec::new());
                    return None;
                }
                text(bytes)
            }
            // The next piece; the window has no other property that changes.
            Event::PropertyNotify(event) if event.state == Property::NEW_VALUE => {
                let pieces = self.pieces.as_mut()?;
                let sofar = pieces.len();
                let (_, bytes) = self.take(conn)?;
                let pieces = self.pieces.as_mut()?;
                if goes_on(sofar, bytes.len()) {
                    pieces.extend(bytes);
                    return None;
                }
                text(self.pieces.take()?)
            }
            Event::SelectionRequest(event) => {
                self.answer(conn, event);
                None
            }
            _ => None,
        }
    }

    /// Reads what the browser put into our window, and tells it that it was read.
    fn take(&self, conn: &RustConnection) -> Option<(Atom, Vec<u8>)> {
        let reply = conn
            .get_property(
                true,
                self.window,
                self.names.SPIDAIR_COPIED,
                AtomEnum::ANY,
                0,
                LONGEST_WORDS,
            )
            .ok()?
            .reply()
            .ok()?;
        Some((reply.type_, reply.value))
    }

    /// Gives the offered text to the program that asks.
    fn answer(&self, conn: &RustConnection, event: &SelectionRequestEvent) {
        let names = &self.names;
        let property = if event.property == x11rb::NONE {
            event.target
        } else {
            event.property
        };
        let given = if event.target == names.TARGETS {
            let targets = [names.TARGETS, names.UTF8_STRING];
            conn.change_property32(PropMode::REPLACE, event.requestor, property, AtomEnum::ATOM, &targets)
                .is_ok()
        } else if event.target == names.UTF8_STRING && fits(self.offered.len(), conn.maximum_request_bytes()) {
            let bytes = self.offered.as_bytes();
            conn.change_property8(PropMode::REPLACE, event.requestor, property, names.UTF8_STRING, bytes)
                .is_ok()
        } else {
            false
        };
        let answer = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: event.time,
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            property: if given { property } else { x11rb::NONE },
        };
        conn.send_event(false, event.requestor, EventMask::NO_EVENT, answer)
            .ok();
        conn.flush().ok();
    }
}

fn text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes).ok().filter(|text| !text.is_empty())
}

/// Whether more pieces come after one of `piece` bytes, with `sofar` bytes before it. An empty piece is the last.
fn goes_on(sofar: usize, piece: usize) -> bool {
    piece > 0 && sofar < LONGEST
}

/// Whether a text of `length` bytes goes in one request of at most `largest`.
fn fits(length: usize, largest: usize) -> bool {
    length + REQUEST <= largest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_go_on_until_an_empty_one_or_the_limit() {
        assert!(goes_on(0, 1) && goes_on(LONGEST - 1, 1));
        assert!(!goes_on(5, 0) && !goes_on(LONGEST, 1));
    }

    #[test]
    fn a_text_goes_in_one_request_with_room_for_its_head() {
        assert!(fits(36, 100) && !fits(37, 100));
    }
}
