//! Mouse input on the questionnaire: a click on a row or a choice, the wheel over the list.

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

use super::{AskDialog, Hit};
use crate::component::Handled;

impl AskDialog {
    pub(super) fn mouse(&mut self, event: MouseEvent) -> Handled {
        if !self.area.contains(Position::new(event.column, event.row)) {
            return Handled::Ignored;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(&(_, hit)) = self.hits.iter().find(|(y, _)| *y == event.row) else {
                    return Handled::Ignored;
                };
                self.click(hit);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if self.on_submit() {
                    self.choice ^= 1;
                } else {
                    self.move_focus(event.kind == MouseEventKind::ScrollDown, false);
                }
            }
            _ => return Handled::Ignored,
        }
        Handled::Consumed
    }

    /// A click focuses its row or choice; on the one already in focus it does what Enter does.
    fn click(&mut self, hit: Hit) {
        match hit {
            Hit::Row(row) if self.focus_row() == Some(row) => self.activate(row),
            Hit::Row(row) => self.focus_on(row),
            Hit::Choice(i) if i == self.choice => self.choose(i),
            Hit::Choice(i) => self.choice = i,
        }
    }
}
