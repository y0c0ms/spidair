//! The transcript's scrollbar under the mouse: a left press on it grabs the thumb, a drag moves the conversation, the
//! release lets go. It is checked before the side column and the text selection, so a press one cell left of the
//! divider is the bar's (it used to start a selection, and a near miss resized the column instead).

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use super::App;

impl App {
    /// Handles `m` when it belongs to the scrollbar: a press on the bar the last frame drew, or the drag and the
    /// release of a grab it started. Returns whether it was the bar's. The edit pane covers the transcript, so with it
    /// open there is no bar to press.
    pub(super) fn scrollbar_mouse(&mut self, m: MouseEvent) -> bool {
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if !self.edit.is_open() => {
                let Some(grab) = self.shown_transcript_mut().scrollbar_grab(m.column, m.row) else {
                    return false;
                };
                self.selection = None;
                self.bar_grab = Some(grab);
                self.shown_transcript_mut().scrollbar_drag(m.row, grab);
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(grab) = self.bar_grab else {
                    return false;
                };
                self.shown_transcript_mut().scrollbar_drag(m.row, grab);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => self.bar_grab.take().is_some(),
            _ => false,
        }
    }

    /// A left press on the chat's "new messages" button goes to the end and follows again. Returns whether it was the
    /// button's.
    pub(super) fn news_click(&mut self, m: MouseEvent) -> bool {
        let pressed = m.kind == MouseEventKind::Down(MouseButton::Left)
            && self.chat_on_show()
            && self.shown_transcript().news_button_at(m.column, m.row);
        if pressed {
            self.shown_transcript_mut().scroll_to_bottom();
        }
        pressed
    }
}
