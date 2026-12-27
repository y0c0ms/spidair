//! The interface every UI part implements.

use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use crate::theme::Theme;

/// Whether a component used an input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handled {
    /// The component used the event; the app stops passing it on and redraws.
    Consumed,
    /// Not for this component; the app offers it to the next one.
    Ignored,
}

/// A part of the screen: transcript, editor, dialog, footer, widget.
///
/// The app asks each component for its [`height`](Component::height) at the current width, splits the screen with a
/// ratatui layout and calls [`render`](Component::render) with the area it got. Both take `&mut self` so a component
/// can cache its wrapped lines per width. Input goes to the focused component first (a dialog, else the editor);
/// what it [`Handled::Ignored`] goes to the app's own bindings. Results that leave the component (submitted text,
/// a dialog choice) are read through the component's own API, not through this trait.
pub trait Component {
    /// Rows the component wants at `width` columns (the app may give it fewer).
    fn height(&mut self, width: u16) -> u16;

    /// Draws into `area` of `buf`; must not touch cells outside `area`.
    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme);

    /// Handles a key press. Default: not interested.
    fn handle_key(&mut self, _key: KeyEvent) -> Handled {
        Handled::Ignored
    }

    /// Handles pasted text (bracketed paste). Default: not interested.
    fn handle_paste(&mut self, _text: &str) -> Handled {
        Handled::Ignored
    }

    /// Handles a mouse event over the component (the app routes it here while the component is in front). Default:
    /// not interested.
    fn handle_mouse(&mut self, _event: MouseEvent) -> Handled {
        Handled::Ignored
    }

    /// Where the terminal cursor goes when this component has focus, given the area it was last rendered in.
    /// Default: hidden.
    fn cursor(&self, _area: Rect) -> Option<Position> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers};

    struct Label(&'static str);

    impl Component for Label {
        fn height(&mut self, _width: u16) -> u16 {
            1
        }
        fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
            buf.set_string(area.x, area.y, self.0, theme.fg(crate::Token::Accent));
        }
    }

    #[test]
    fn defaults_ignore_input_and_hide_cursor() {
        let mut label = Label("hi");
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        assert_eq!(label.height(4), 1);
        label.render(area, &mut buf, &Theme::default());
        assert_eq!(buf[(1, 0)].symbol(), "i");
        let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(label.handle_key(key), Handled::Ignored);
        assert_eq!(label.handle_paste("x"), Handled::Ignored);
        assert_eq!(label.cursor(area), None);
    }
}
