//! Behaviour tests that kill mutants `cargo mutants -p spidair-anim` missed (ANSI colors and wrapping, cell
//! helpers, stream reveal across a split grapheme, the working indicator's shimmer, ticker edges).

use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use spidair_anim::{
    Animation, Cell, CellFlags, FRAME_CAP, Frame, FrameBuilder, Grapheme, SPINNER_INTERVAL, Spinner, StreamReveal,
    Ticker, WorkingIndicator,
};

fn build(cols: usize, s: &str) -> Frame {
    let mut b = FrameBuilder::new(cols, 0);
    b.feed_str(s);
    b.build()
}

#[test]
fn sgr_30_to_37_map_to_their_own_colors() {
    let f = build(4, "\x1b[32ma\x1b[37mb");
    assert_eq!(f.get_cell(0, 0).unwrap().fg(), Color::Green);
    assert_eq!(f.get_cell(0, 1).unwrap().fg(), Color::Gray);
}

#[test]
fn wide_char_in_a_one_column_grid_stays_on_the_first_row() {
    let f = build(1, "中");
    assert_eq!(f.height(), 1, "nothing to wrap from column 0");
    assert_eq!(f.get_cell(0, 0).unwrap().ch().to_string(), "中");
}

#[test]
fn put_str_marks_continuation_only_after_wide_chars() {
    let mut f = Frame::with_capacity(3, 1);
    assert_eq!(f.put_str(0, 0, "a", Style::new()), 1);
    assert_eq!(f.get_cell(0, 1), Some(&Cell::default()));
}

#[test]
fn cell_helpers() {
    assert!(!Grapheme::from("ab").is_whitespace());
    assert!(!Cell::from('x').is_empty());
    assert_eq!(CellFlags::BOLD | CellFlags::BOLD, CellFlags::BOLD);
    assert_eq!(CellFlags::BOLD.union(CellFlags::BOLD), CellFlags::BOLD);
    let mut c = Cell::default();
    c.set_fg(Color::Red);
    c.set_flags(CellFlags::BOLD);
    assert_eq!((c.fg(), c.flags()), (Color::Red, CellFlags::BOLD));
}

#[test]
fn reveal_extends_a_grapheme_split_across_pushes() {
    let t0 = Instant::now();
    let mut r = StreamReveal::new();
    r.push("ae", t0);
    assert!(!r.is_caught_up());
    r.flush();
    assert!(r.is_caught_up());
    assert_eq!(r.visible(t0), "ae");
    r.push("\u{301}x", t0);
    r.flush();
    assert_eq!(r.visible(t0), "ae\u{301}x");
}

/// Foreground colors of the message cells (after spinner and space).
#[expect(clippy::unwrap_used, reason = "test helper: the frame is as wide as the message")]
fn message_fg(f: &Frame) -> Vec<Color> {
    (2..f.width()).map(|c| f.get_cell(0, c).unwrap().fg()).collect()
}

#[test]
fn shimmer_position_and_rgb_blend_are_exact() {
    let base = Color::Rgb(30, 30, 30);
    let mut w = WorkingIndicator::new(
        "0123456789",
        Style::new(),
        Style::new().fg(base),
        Color::Rgb(120, 120, 120),
    );
    assert_eq!(
        message_fg(&w.update(Duration::ZERO)),
        vec![base; 10],
        "starts left of the text"
    );
    // 2 s at 18 cells/s = 36 cells; the cycle is 10 + 2*3 + 12 = 28 cells, so the peak is at 36 - 28 - 3 = 5
    let grey: Vec<Color> = [30, 30, 30, 60, 90, 120, 90, 60, 30, 30]
        .into_iter()
        .map(|v| Color::Rgb(v, v, v))
        .collect();
    assert_eq!(message_fg(&w.update(Duration::from_secs(2))), grey);
}

#[test]
fn shimmer_with_named_colors_switches_at_half() {
    let mut w = WorkingIndicator::new("0123456789", Style::new(), Style::new().fg(Color::Gray), Color::White);
    let (g, h) = (Color::Gray, Color::White);
    assert_eq!(message_fg(&w.update(Duration::ZERO)), vec![g; 10]);
    assert_eq!(
        message_fg(&w.update(Duration::from_secs(2))),
        [g, g, g, g, h, h, h, g, g, g]
    );
    w.resize(20, 2);
    assert_eq!(w.update(Duration::ZERO).dims(), Some((2, 20)));
}

#[test]
fn init_sizes_the_animation() {
    let mut s = Spinner::new(SPINNER_INTERVAL, Style::new());
    s.init(Frame::with_capacity(4, 2));
    assert_eq!(s.update(Duration::ZERO).dims(), Some((2, 4)));
}

#[test]
fn remove_keeps_the_other_animations() {
    let t0 = Instant::now();
    let mut t = Ticker::new();
    let a = t.add(Spinner::new(SPINNER_INTERVAL, Style::new()), 1, 1, t0);
    let b = t.add(Spinner::new(SPINNER_INTERVAL, Style::new()), 1, 1, t0);
    assert!(t.remove(a));
    assert!(t.frame(a).is_none());
    assert!(t.frame(b).is_some());
}

struct Steady;

impl Animation for Steady {
    fn update(&mut self, _dt: Duration) -> Frame {
        Frame::with_capacity(1, 1)
    }
    fn resize(&mut self, _w: usize, _h: usize) {}
}

#[test]
fn a_frame_is_allowed_exactly_one_cap_later() {
    let t0 = Instant::now();
    let mut t = Ticker::new();
    t.add(Steady, 1, 1, t0);
    assert!(t.tick(t0));
    assert!(t.tick(t0 + FRAME_CAP));
}
