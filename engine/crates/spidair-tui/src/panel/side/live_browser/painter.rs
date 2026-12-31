//! The way the page's pixels are drawn: kitty's pictures, or sixel where the terminal has only that.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_desk::{Frame, Span};

use crate::panel::image::{Caps, Carrier, Live, LiveSixel, draws_sixel};

/// The page on the terminal.
pub(super) enum Painter {
    Kitty(Live),
    Sixel(LiveSixel),
}

impl Default for Painter {
    fn default() -> Self {
        Self::Kitty(Live::default())
    }
}

impl Painter {
    /// Whether a terminal with `caps` shows pictures one of them can draw.
    pub(super) fn can_draw(caps: Caps) -> bool {
        caps.kitty || caps.sixel || draws_sixel()
    }

    /// Takes the one for a terminal with `caps`.
    pub(super) fn choose(&mut self, caps: Caps) {
        let is_sixel = matches!(self, Self::Sixel(_));
        let wants_sixel = !caps.kitty && Self::can_draw(caps);
        if is_sixel != wants_sixel {
            *self = if wants_sixel {
                Self::Sixel(LiveSixel::default())
            } else {
                Self::default()
            };
        }
    }

    /// Whether the picture is part of the text's cells: what is drawn there takes it off, and blank cells must be written to do so.
    pub(super) fn is_in_cells(&self) -> bool {
        matches!(self, Self::Sixel(_))
    }

    pub(super) fn set_carrier(&mut self, carrier: Carrier) {
        if let Self::Kitty(live) = self {
            live.set_carrier(carrier);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Kitty(live) => live.is_empty(),
            Self::Sixel(live) => live.is_empty(),
        }
    }

    pub(super) fn needs_whole(&self, area: Rect, cell: (u16, u16)) -> bool {
        match self {
            Self::Kitty(live) => live.needs_whole(area, cell),
            Self::Sixel(live) => live.needs_whole(area, cell),
        }
    }

    pub(super) fn paint(&mut self, frame: &Frame, changed: Span, area: Rect, cell: (u16, u16), now: Instant) {
        match self {
            Self::Kitty(live) => live.paint(frame, changed, area, cell, now),
            Self::Sixel(live) => live.paint(frame, changed, area, cell),
        }
    }

    pub(super) fn cover(&self, buf: &mut Buffer) {
        match self {
            Self::Kitty(live) => live.cover(buf),
            Self::Sixel(live) => live.cover(buf),
        }
    }

    pub(super) fn hide(&mut self) {
        match self {
            Self::Kitty(live) => live.hide(),
            Self::Sixel(live) => live.hide(),
        }
    }

    /// Whether pixels of the picture were left where it no longer is, once: only a repaint of the screen removes them.
    pub(super) fn take_left_behind(&mut self) -> bool {
        match self {
            Self::Kitty(_) => false,
            Self::Sixel(live) => live.take_left_behind(),
        }
    }

    pub(super) fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        match self {
            Self::Kitty(live) => live.take_pending_write(),
            Self::Sixel(live) => live.take_pending_write(),
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;

    use super::*;

    #[test]
    fn the_painter_draws_with_the_picture_the_terminal_has() {
        let mut painter = Painter::default();
        assert!(!painter.is_in_cells() && painter.is_empty());
        painter.choose(Caps {
            kitty: true,
            sixel: true,
            ..Caps::default()
        });
        assert!(!painter.is_in_cells(), "kitty panes are not text cells");
        painter.choose(Caps {
            kitty: false,
            sixel: true,
            ..Caps::default()
        });
        assert!(painter.is_in_cells() && painter.is_empty());
        let (cell, area) = ((4, 4), Rect::new(1, 1, 3, 2));
        assert!(painter.needs_whole(area, cell));
        let mut frame = Frame::new(12, 8);
        frame.put(frame.whole().unwrap(), &[9, 8, 7, 0].repeat(12 * 8));
        painter.paint(&frame, frame.whole().unwrap(), area, cell, Instant::now());
        assert!(!painter.is_empty() && !painter.needs_whole(area, cell));
        let mut buf = Buffer::empty(Rect::new(0, 0, 5, 4));
        buf.set_string(1, 1, "abc", ratatui::style::Style::default());
        painter.cover(&mut buf);
        assert_eq!(buf[(1, 1)].symbol(), " ");
        painter.hide();
        assert!(painter.is_empty());
    }
}
