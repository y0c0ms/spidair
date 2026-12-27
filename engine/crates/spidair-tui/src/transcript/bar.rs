//! The transcript's scrollbar as a control: a press on the thumb grabs it and a drag moves the conversation with it,
//! a press on the track jumps there (the thumb centred on the pointer), and the release lets go. The bar is the one
//! the last render drew ([`Drawn`]), so its column follows the transcript's area: with the side column open the bar
//! sits beside the divider, and a press on it is the bar's, never the divider's or a text selection's.

use ratatui::layout::{Position, Rect};

use super::{ROWS_PROBE, Transcript};
use crate::scrollbar;

/// The scrollbar the last render drew: its column, and the window over the conversation it showed (rows above the
/// screen, on it and below it, each counted up to the probe limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drawn {
    pub(super) column: Rect,
    pub(super) above: usize,
    pub(super) visible: usize,
    pub(super) below: usize,
}

impl Drawn {
    fn total(self) -> usize {
        self.above + self.visible + self.below
    }

    /// The thumb's first cell and length, as `render` painted them.
    fn thumb(self) -> (usize, usize) {
        scrollbar::thumb(self.total(), self.visible, self.above, usize::from(self.column.height))
    }
}

impl Transcript {
    /// The grab point of a press at `(x, y)`: `Some(cells from the thumb's top)` when the press is on the scrollbar
    /// the last render drew (a press on the track grabs the thumb by its middle), `None` anywhere else.
    pub fn scrollbar_grab(&self, x: u16, y: u16) -> Option<u16> {
        let bar = self.drawn_bar?;
        if !bar.column.contains(Position::new(x, y)) {
            return None;
        }
        let (top, size) = bar.thumb();
        let row = usize::from(y - bar.column.y);
        let grab = if (top..top + size).contains(&row) {
            row - top
        } else {
            size / 2
        };
        Some(u16::try_from(grab).unwrap_or(0))
    }

    /// Moves the conversation so the thumb's top sits `grab` cells above row `y`. The thumb's last cell means the
    /// bottom: the view follows new output again, as the end key does. Does nothing without a drawn scrollbar.
    pub fn scrollbar_drag(&mut self, y: u16, grab: u16) {
        let Some(mut bar) = self.drawn_bar else {
            return;
        };
        let (_, size) = bar.thumb();
        let track = usize::from(bar.column.height).saturating_sub(size);
        let span = bar.total().saturating_sub(bar.visible);
        if track == 0 || span == 0 {
            return;
        }
        let cell = usize::from(y.saturating_sub(bar.column.y).saturating_sub(grab)).min(track);
        if cell == track {
            self.scroll_to_bottom();
            bar.below = 0;
            bar.above = span;
            self.drawn_bar = Some(bar);
            return;
        }
        // The top of the track is the start, however far it is: the rows above are counted only so far.
        if cell == 0 {
            self.scroll_to_top();
            bar.above = 0;
            bar.below = span;
            self.drawn_bar = Some(bar);
            return;
        }
        let target = cell * span / track;
        let delta = i64::try_from(target).unwrap_or(i64::MAX) - i64::try_from(bar.above).unwrap_or(i64::MAX);
        self.scroll_by(i32::try_from(delta).unwrap_or(if delta < 0 { i32::MIN } else { i32::MAX }));
        // The next render recounts; until then a second drag event of the same gesture measures from here, so the
        // conversation does not run ahead of the pointer.
        bar.below = bar.total().saturating_sub(target + bar.visible);
        bar.above = target;
        self.drawn_bar = Some(bar);
    }
}

impl Transcript {
    /// The rows of the whole conversation above the one `top` names, counted until [`ROWS_PROBE`]. While history waits
    /// to become blocks there is more above than any count reaches, so it is [`ROWS_PROBE`] then.
    pub(super) fn rows_above(&mut self, width: u16, top: (usize, usize)) -> usize {
        if self.has_history() {
            return ROWS_PROBE;
        }
        self.rows_above_upto(width, top, ROWS_PROBE)
    }

    /// The rows of the blocks above the one `top` names, counted until `cap`.
    pub(super) fn rows_above_upto(&mut self, width: u16, top: (usize, usize), cap: usize) -> usize {
        let mut above = top.1;
        for i in (0..top.0).rev() {
            if above >= cap {
                return cap;
            }
            above += self.block_height(i, width);
        }
        above
    }

    /// The rows of the conversation below the last row of the last render, counted until [`ROWS_PROBE`].
    pub(super) fn rows_below(&mut self, width: u16) -> usize {
        let Some(&(block, line)) = self.keys.last() else {
            return 0;
        };
        let mut below = self.block_height(block, width).saturating_sub(line + 1);
        for i in block + 1..self.blocks.len() {
            if below >= ROWS_PROBE {
                return ROWS_PROBE;
            }
            below += self.block_height(i, width);
        }
        below
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use crate::Component;
    use crate::theme::{Theme, Token};
    use crate::transcript::Transcript;

    /// A transcript of `n` numbered one-line notes, rendered once into `area`.
    fn rendered(n: usize, area: Rect) -> (Transcript, Buffer) {
        let mut t = Transcript::new();
        let now = Instant::now();
        for i in 0..n {
            t.push_note(&format!("line {i}"), Token::Muted, now);
        }
        let mut buf = Buffer::empty(area);
        t.render(area, &mut buf, &Theme::default());
        (t, buf)
    }

    /// The number of the first `line N` on screen.
    fn first_line(t: &mut Transcript, area: Rect) -> usize {
        let mut buf = Buffer::empty(area);
        t.render(area, &mut buf, &Theme::default());
        let screen: String = (area.y..area.y + area.height)
            .flat_map(|y| (area.x..area.x + area.width - 1).map(move |x| (x, y)))
            .map(|cell| buf[cell].symbol().to_owned())
            .collect();
        let at = screen
            .find("line ")
            .unwrap_or_else(|| panic!("a numbered line on screen: {screen:?}"));
        crate::text::slice_or_empty(&screen, at + 5..)
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|d| d.parse().ok())
            .unwrap_or_else(|| panic!("a number after `line`: {screen:?}"))
    }

    /// The bar's column is the last one of the transcript's area wherever that area is: at x = 39 of a 40-wide
    /// transcript drawn from x = 0 (the side column taking the rest of the screen), not the screen's last column.
    #[test]
    fn a_press_on_the_bar_grabs_it_and_nowhere_else() {
        let area = Rect::new(0, 0, 40, 10);
        let (t, _) = rendered(200, area);
        assert!(t.scrollbar_grab(39, 9).is_some(), "the bar is the area's last column");
        assert_eq!(t.scrollbar_grab(38, 9), None, "the text beside it is not the bar");
        assert_eq!(t.scrollbar_grab(40, 9), None, "the divider beside it is not the bar");
    }

    #[test]
    fn dragging_the_thumb_to_the_top_shows_the_start_and_to_the_bottom_follows_again() {
        let area = Rect::new(0, 0, 40, 10);
        let (mut t, _) = rendered(200, area);
        assert!(t.is_at_bottom());
        let grab = t.scrollbar_grab(39, 9).expect("the thumb is at the bottom");
        t.scrollbar_drag(0, grab);
        assert!(!t.is_at_bottom());
        assert_eq!(first_line(&mut t, area), 0, "the top of the track is the start");
        let grab = t.scrollbar_grab(39, 0).expect("the thumb is at the top");
        t.scrollbar_drag(9, grab);
        assert!(t.is_at_bottom(), "the last cell means the bottom");
    }

    #[test]
    fn a_press_on_the_track_jumps_there() {
        let area = Rect::new(0, 0, 40, 11);
        let (mut t, _) = rendered(400, area);
        let grab = t.scrollbar_grab(39, 5).expect("the track");
        t.scrollbar_drag(5, grab);
        let n = first_line(&mut t, area);
        assert!(
            (120..=280).contains(&n),
            "the middle of the track is the middle of the conversation: {n}"
        );
    }

    #[test]
    fn a_conversation_that_fits_has_no_bar_to_grab() {
        let area = Rect::new(0, 0, 40, 10);
        let (t, _) = rendered(3, area);
        assert_eq!(t.scrollbar_grab(39, 0), None);
    }

    /// The rows above are counted only so far: the top of the track is the start all the same.
    #[test]
    fn the_top_of_the_track_is_the_start_of_a_long_conversation() {
        let area = Rect::new(0, 0, 40, 10);
        let (mut t, _) = rendered(5000, area);
        let grab = t.scrollbar_grab(39, 9).expect("the thumb is at the bottom");
        t.scrollbar_drag(0, grab);
        assert_eq!(first_line(&mut t, area), 0);
    }
}
