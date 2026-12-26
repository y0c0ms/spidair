//! The display on systems that have none: it never starts.

use std::path::Path;

use crate::{Button, Error, Frame, Key, Mods, Pointer, Result, Span, Wake, Windows};

/// The hidden display (Linux only: on this system it cannot be made).
#[derive(Debug)]
pub struct Desk(std::convert::Infallible);

#[expect(missing_docs, reason = "the Linux type documents them; none can be called here")]
impl Desk {
    pub fn start(_dir: &Path, _size: (u16, u16), _wake: Wake) -> Result<Self> {
        Err(Error::Unsupported)
    }
    pub fn attach(_dir: &Path, _wake: Wake) -> Result<Self> {
        Err(Error::Unsupported)
    }
    pub fn end(&self) {}
    pub fn heard(&self) {}
    pub fn let_go(&self) {}
    pub fn browser_env(&self) -> Vec<(String, String)> {
        match self.0 {}
    }
    pub fn size(&self) -> (u16, u16) {
        match self.0 {}
    }
    pub fn resize(&self, _size: (u16, u16)) {}
    pub fn is_alive(&self) -> bool {
        false
    }
    pub fn look(&self, _with: &mut dyn FnMut(&Frame, Span)) {}
    pub fn redraw(&self) {}
    pub fn watch(&self, _on: bool) {}
    pub fn windows(&self) -> Windows {
        match self.0 {}
    }
    pub fn pointer(&self) -> Pointer {
        match self.0 {}
    }
    pub fn point(&self, _x: u16, _y: u16) {}
    pub fn button(&self, _button: Button, _down: bool, _mods: Mods) {}
    pub fn wheel(&self, _right: i32, _down: i32, _mods: Mods) {}
    pub fn key(&self, _key: Key, _mods: Mods) {}
    pub fn paste(&self, _text: String) {}
    pub fn take_copied(&self) -> Option<String> {
        None
    }
}
