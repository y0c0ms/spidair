//! The run panel's keyboard. j and k move the selected run through the visible rows and space collapses the selected
//! run's workers; Esc gives the focus back. They act only while the panel holds the focus: a press inside the side
//! column gives it, a press outside releases it (see `mouse` in the app shell). Otherwise the keys reach the prompt as
//! before, and the side panel's own keys (alt+0 Settings, its view's keys when focused) come first.

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::App;
use crate::panel::side::agents::AgentsView;

/// Who holds the keyboard: the prompt (the default) or the run panel.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    #[default]
    Prompt,
    Panel,
}

impl App {
    /// A left press at `m`: inside the side column it gives the Agents panel the focus, anywhere else it releases it.
    pub(super) fn run_focus_press(&mut self, m: MouseEvent) {
        if !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            return;
        }
        let inside = self.side_area.contains(Position::new(m.column, m.row));
        self.rail.focus = if inside { Focus::Panel } else { Focus::Prompt };
    }

    /// The agents' run panel, when the Agents tab is the shown one and has runs.
    fn run_panel_mut(&mut self) -> Option<&mut crate::panel::RunPanel> {
        if self.side.current_id() != Some("agents") {
            return None;
        }
        self.side
            .view_mut::<AgentsView>()
            .filter(|agents| !agents.is_empty())
            .map(|agents| &mut agents.runs)
    }

    /// j and k step the selection, space collapses the selected run, Esc releases the focus, while the panel holds it
    /// with no dialog open. True when `key` was one of them.
    pub(super) fn run_key(&mut self, key: KeyEvent) -> bool {
        if self.rail.focus != Focus::Panel || !key.modifiers.is_empty() || !self.dialogs.is_empty() {
            return false;
        }
        if key.code == KeyCode::Esc {
            self.rail.focus = Focus::Prompt;
            return true;
        }
        let Some(runs) = self.run_panel_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Char('j') => runs.step_selection(1),
            KeyCode::Char('k') => runs.step_selection(-1),
            KeyCode::Char(' ') => runs.toggle_selected(),
            _ => return false,
        };
        true
    }
}
