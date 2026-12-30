//! The side panel's width from the host and the keys: Alt+< and Alt+> (four percent a step) change it, and the value is
//! handed to the host's save hook at once, so the host can keep it for the next start (see [`App::with_rail_width`]).
//! The divider drag and the `SetPanelWidth` command are the side panel's (see `side`); a drag's release saves here too.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::App;
use crate::panel::clamp_rail_width_pct;

/// Percent of the screen width one Alt+< or Alt+> step moves the panel.
const STEP_PCT: u16 = 4;

/// The width state of the run panel's column: the hook that keeps the width, and who holds the keyboard.
#[derive(Default)]
pub(super) struct RailWidth {
    /// Called with the width the user set (percent of the screen).
    save: Option<Box<dyn Fn(u16)>>,
    /// Who holds the keyboard: the panel's own keys (j, k, space, Esc) work only while it does (see [`super::run_keys`]).
    pub(super) focus: super::run_keys::Focus,
}

impl App {
    /// The side panel starts at `pct` percent of the screen width, and `save` gets each width the user sets.
    #[must_use]
    pub fn with_rail_width(mut self, pct: u16, save: Box<dyn Fn(u16)>) -> Self {
        self.set_rail_pct(pct);
        self.rail.save = Some(save);
        self
    }

    /// The side panel's width, percent of the screen (the default until the host or a key sets it).
    #[must_use]
    pub fn rail_width_pct(&self) -> u16 {
        self.rail_pct()
    }

    /// The width the side panel is at, percent of the screen.
    pub(super) fn rail_pct(&self) -> u16 {
        self.side.width_pct()
    }

    /// Sets the width (held to the run panel's range) on the side panel. Returns true when it changed.
    pub(super) fn set_rail_pct(&mut self, pct: u16) -> bool {
        let pct = clamp_rail_width_pct(pct);
        let changed = pct != self.rail_pct();
        self.side.set_width_pct(pct);
        changed
    }

    /// Persists the width the user just set (the save hook, when one is set).
    pub(super) fn save_rail_pct(&self) {
        if let Some(save) = &self.rail.save {
            save(self.rail_pct());
        }
    }

    /// Alt+< (shrink) and Alt+> (grow) move the side panel by a step, while it is drawn and no dialog is open. True when
    /// the key was one of them.
    pub(super) fn rail_key(&mut self, key: KeyEvent) -> bool {
        let KeyCode::Char(c) = key.code else {
            return false;
        };
        if !key.modifiers.contains(KeyModifiers::ALT) || !self.dialogs.is_empty() || self.side_area.width == 0 {
            return false;
        }
        let grow = match c {
            '>' => true,
            '<' => false,
            _ => return false,
        };
        let pct = if grow {
            self.rail_pct().saturating_add(STEP_PCT)
        } else {
            self.rail_pct().saturating_sub(STEP_PCT)
        };
        if self.set_rail_pct(pct) {
            self.save_rail_pct();
        }
        true
    }
}
