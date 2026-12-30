//! Who has the keyboard: one value that the app, the side column and the file panes share.
//!
//! Each of them kept a flag of its own before, and two could be set at once: the frame named one, and the keys or a paste went
//! to the other. Now a part takes the keys by writing the one value, which takes them from whoever had them.
//!
//! What stands in front of everything (an overlay, a question, the find bar) is not here: it has the keys while it is open, and
//! whoever had them before has them again when it closes.

use std::cell::Cell;
use std::rc::Rc;

/// A part of the screen that can have the keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KeyOwner {
    /// The prompt's editor.
    #[default]
    Prompt,
    /// The file pane on show in the main area.
    File,
    /// The side column's current tab.
    Side,
}

/// A handle on the one [`KeyOwner`]: clones share it.
#[derive(Debug, Clone, Default)]
pub struct Keyboard(Rc<Cell<KeyOwner>>);

impl Keyboard {
    /// Who has the keys.
    #[must_use]
    pub fn owner(&self) -> KeyOwner {
        self.0.get()
    }

    /// Whether `part` has the keys.
    #[must_use]
    pub fn is(&self, part: KeyOwner) -> bool {
        self.owner() == part
    }

    /// `part` takes the keys from whoever has them.
    pub fn take(&self, part: KeyOwner) {
        self.0.set(part);
    }

    /// `part` gives the keys back to the prompt; nothing happens when another part has them.
    pub fn give_back(&self, part: KeyOwner) {
        if self.is(part) {
            self.take(KeyOwner::Prompt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_part_has_the_keys_and_only_it_can_give_them_back() {
        let app = Keyboard::default();
        let side = app.clone();
        assert_eq!(app.owner(), KeyOwner::Prompt);
        side.take(KeyOwner::Side);
        assert!(app.is(KeyOwner::Side));
        app.take(KeyOwner::File);
        assert!(!side.is(KeyOwner::Side), "the file took them from the column");
        side.give_back(KeyOwner::Side);
        assert!(app.is(KeyOwner::File), "the column has none to give back");
        app.give_back(KeyOwner::File);
        assert_eq!(side.owner(), KeyOwner::Prompt);
    }
}
