// Vendored from cellophane (https://github.com/km-clay/cellophane, MIT, see LICENSE-cellophane),
// commit 2f4b62cb9729f021f3489b11b77b4e482eaaa88d, src/animator.rs (`Animation`) and src/ratatui_widget.rs.
// Changes: `Animation::update` takes the elapsed `dt` and the terminal-sized `initial_frame`/`init_with` pair is
// one `init(Frame)` with a default; input forwarding (`on_event`) and the `Animator` terminal lifecycle (alt
// screen, raw mode, own diffing writer) are dropped (the TUI owns the terminal, ratatui diffs); `frame_interval`
// is added for the `Ticker`; the widget needs no color conversion (cells hold ratatui colors), skips
// continuation cells and is always built (no feature flag).

use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::Widget;

use crate::frame::{Cell, CellFlags, Frame};

/// The shortest time between two frames (60 frames per second).
pub const FRAME_CAP: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// How early a frame may come: timers wake on whole milliseconds, so frames on a [`FRAME_CAP`] grid are 16 or 17 ms
/// apart. Allowing them this much early keeps 60 frames per second instead of drifting to 55.
pub const FRAME_SLACK: Duration = Duration::from_millis(1);

/// A terminal animation. The [`Ticker`](crate::Ticker) calls [`update`](Animation::update) with the time
/// since the previous call and stops calling once [`is_done`](Animation::is_done) is true.
pub trait Animation {
    /// Start with `initial` (its size is the area the animation gets). Default: adopt its size.
    fn init(&mut self, initial: Frame) {
        self.resize(initial.width(), initial.height());
    }
    /// Advance by `dt` and return the frame to show.
    fn update(&mut self, dt: Duration) -> Frame;
    /// `true` once the animation has finished.
    fn is_done(&self) -> bool {
        false
    }
    /// The area changed to `w` x `h` cells.
    fn resize(&mut self, w: usize, h: usize);
    /// How often the animation wants a new frame; the ticker never goes faster than [`FRAME_CAP`].
    fn frame_interval(&self) -> Duration {
        FRAME_CAP
    }
}

/// A ratatui widget that draws a [`Frame`] at the top left of the area, clipped to it.
pub struct AnimationWidget<'a> {
    frame: &'a Frame,
}

impl<'a> AnimationWidget<'a> {
    /// A widget showing `frame`.
    pub fn new(frame: &'a Frame) -> Self {
        Self { frame }
    }
}

impl Widget for AnimationWidget<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let area = area.intersection(buf.area);
        for (y, row) in (area.y..area.bottom()).zip(self.frame.cells()) {
            draw_row(row, area.x, area.right(), y, buf);
        }
    }
}

fn draw_row(row: &[Cell], left: u16, right: u16, y: u16, buf: &mut Buffer) {
    let mut sym = [0; 4];
    for (x, cell) in (left..right).zip(row) {
        let Some(out) = buf.cell_mut((x, y)) else { continue };
        out.reset();
        // continuation cells stay blank (ratatui skips them when diffing); a wide char cut by the edge is a space
        let fits = x + 1 < right || cell.ch().width() < 2;
        if !cell.flags().contains(CellFlags::WIDE_CONTINUATION) {
            out.set_symbol(if fits { cell.ch().as_str(&mut sym) } else { " " })
                .set_style(cell.style());
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Modifier};

    use super::*;
    use crate::FrameBuilder;

    #[test]
    fn renders_frame_into_buffer_clipped() {
        let mut b = FrameBuilder::new(6, 0);
        b.feed_str("\x1b[1;31mab\x1b[0m中x\nline2!\nhidden");
        let frame = b.build();
        let mut buf = Buffer::empty(Rect::new(0, 0, 7, 3));
        AnimationWidget::new(&frame).render(Rect::new(1, 1, 5, 2), &mut buf);
        let rows: Vec<String> = (0..3)
            .map(|y| (0..7).map(|x| buf.cell((x, y)).unwrap().symbol().to_string()).collect())
            .collect();
        assert_eq!(rows, ["       ", " ab中 x ", " line2 "]);
        let out = buf.cell((1, 1)).unwrap();
        assert_eq!(
            (out.fg, out.bg, out.modifier),
            (Color::Red, Color::Reset, Modifier::BOLD)
        );
    }

    #[test]
    fn wide_char_at_the_edge_becomes_space() {
        let mut b = FrameBuilder::new(4, 1);
        b.feed_str("a中");
        let frame = b.build();
        let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
        AnimationWidget::new(&frame).render(buf.area, &mut buf);
        assert_eq!(buf.cell((1, 0)).unwrap().symbol(), " ");
    }

    struct Fixed;
    impl Animation for Fixed {
        fn update(&mut self, _dt: Duration) -> Frame {
            Frame::default()
        }
        fn resize(&mut self, _w: usize, _h: usize) {}
    }

    #[test]
    fn animation_defaults() {
        let mut a = Fixed;
        a.init(Frame::with_capacity(1, 1));
        assert!(!a.is_done());
        assert_eq!(a.frame_interval(), FRAME_CAP);
        assert_eq!(a.update(Duration::ZERO), Frame::default());
    }
}
