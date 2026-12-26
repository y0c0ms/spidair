//! Spinner and the working indicator (spinner + message with a highlight sweeping across it), after Pi's
//! `Loader` (pi-tui) and the status-line spinner. Colors come from the TUI theme as plain ratatui styles.

use std::time::Duration;

use ratatui::style::{Color, Style};
use unicode_segmentation::UnicodeSegmentation;

use crate::count;
use crate::frame::Frame;
use crate::widget::Animation;

/// Pi's braille spinner frames.
pub const BRAILLE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Pi's spinner step.
pub const SPINNER_INTERVAL: Duration = Duration::from_millis(80);
/// Speed of the highlight across the message, in graphemes per second.
const SHIMMER_SPEED: f64 = 18.0;
/// Half width of the highlight band, in graphemes.
const SHIMMER_HALF: f64 = 3.0;
/// Pause between two sweeps, in graphemes of travel.
const SHIMMER_GAP: f64 = 12.0;

/// A braille spinner that steps every `interval`. Draws its symbol at the top left of its area.
#[derive(Clone, Debug)]
pub struct Spinner {
    interval: Duration,
    style: Style,
    elapsed: Duration,
    width: usize,
    height: usize,
}

impl Spinner {
    /// A spinner stepping every `interval` (Pi: [`SPINNER_INTERVAL`]) drawn in `style`, area 1x1.
    pub fn new(interval: Duration, style: Style) -> Self {
        Self {
            interval,
            style,
            elapsed: Duration::ZERO,
            width: 1,
            height: 1,
        }
    }
    /// The current symbol.
    pub fn symbol(&self) -> &'static str {
        let step = self.elapsed.as_nanos() / self.interval.as_nanos().max(1);
        BRAILLE[usize::try_from(step % 10).unwrap_or(0)]
    }
    fn advance(&mut self, dt: Duration) {
        self.elapsed += dt;
    }
}

impl Animation for Spinner {
    fn update(&mut self, dt: Duration) -> Frame {
        self.advance(dt);
        let mut frame = Frame::with_capacity(self.width, self.height);
        frame.put_str(0, 0, self.symbol(), self.style);
        frame
    }
    fn resize(&mut self, w: usize, h: usize) {
        self.width = w;
        self.height = h;
    }
    fn frame_interval(&self) -> Duration {
        self.interval
    }
}

/// Spinner, a space, then the message in `text` style with a `highlight` band sweeping left to right. RGB colors
/// blend smoothly; other colors switch inside the band. Draws on the first row of its area.
#[derive(Clone, Debug)]
pub struct WorkingIndicator {
    spinner: Spinner,
    message: String,
    text: Style,
    highlight: Color,
}

impl WorkingIndicator {
    /// An indicator showing `message`; area 1 row, as wide as the text.
    pub fn new(message: impl Into<String>, spinner: Style, text: Style, highlight: Color) -> Self {
        let message = message.into();
        let mut spinner = Spinner::new(SPINNER_INTERVAL, spinner);
        spinner.width = message.graphemes(true).count() + 2;
        Self {
            spinner,
            message,
            text,
            highlight,
        }
    }
    /// Replace the message.
    pub fn set_message(&mut self, message: impl Into<String>) {
        self.message = message.into();
    }
    /// The message.
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Highlight strength (0..=1) of grapheme `i` of `len` at the current time.
    fn shimmer(&self, i: usize, len: usize) -> f64 {
        let cycle = count(len) + 2.0 * SHIMMER_HALF + SHIMMER_GAP;
        let pos = (self.spinner.elapsed.as_secs_f64() * SHIMMER_SPEED) % cycle - SHIMMER_HALF;
        (1.0 - (count(i) - pos).abs() / SHIMMER_HALF).max(0.0)
    }
}

impl Animation for WorkingIndicator {
    fn update(&mut self, dt: Duration) -> Frame {
        self.spinner.advance(dt);
        let s = &self.spinner;
        let mut frame = Frame::with_capacity(s.width, s.height);
        let mut col = frame.put_str(0, 0, s.symbol(), s.style);
        col = frame.put_str(0, col, " ", self.text);
        let len = self.message.graphemes(true).count();
        let base = self.text.fg.unwrap_or(Color::Reset);
        for (i, g) in self.message.graphemes(true).enumerate() {
            let fg = blend(base, self.highlight, self.shimmer(i, len));
            col = frame.put_str(0, col, g, self.text.fg(fg));
        }
        frame
    }
    fn resize(&mut self, w: usize, h: usize) {
        self.spinner.resize(w, h);
    }
}

/// `a` moved toward `b` by `t` (0..=1).
fn blend(a: Color, b: Color, t: f64) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => Color::Rgb(mix(r1, r2, t), mix(g1, g2, t), mix(b1, b2, t)),
        _ if t >= 0.5 => b,
        _ => a,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255 before the cast"
)]
fn mix(a: u8, b: u8, t: f64) -> u8 {
    (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
        .round()
        .clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget;

    use super::*;
    use crate::AnimationWidget;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn spinner_steps_through_braille_frames() {
        let mut s = Spinner::new(SPINNER_INTERVAL, Style::new().fg(Color::Cyan));
        let mut seen = vec![];
        for _ in 0..11 {
            let f = s.update(ms(80));
            seen.push(f.get_cell(0, 0).unwrap().ch().to_string());
        }
        let expected: Vec<String> = BRAILLE
            .iter()
            .cycle()
            .skip(1)
            .take(11)
            .map(ToString::to_string)
            .collect();
        assert_eq!(seen, expected);
        assert_eq!(s.frame_interval(), SPINNER_INTERVAL);
        s.update(ms(30));
        assert_eq!(s.symbol(), BRAILLE[1], "irregular dts keep the phase (910 ms)");
        s.update(ms(50));
        assert_eq!(s.symbol(), BRAILLE[2]);
        s.resize(3, 2);
        assert_eq!(s.update(Duration::ZERO).dims(), Some((2, 3)));
    }

    fn fg_row(f: &Frame) -> Vec<Color> {
        (2..f.width()).map(|c| f.get_cell(0, c).unwrap().fg()).collect()
    }

    #[test]
    fn shimmer_moves_across_the_message() {
        let base = Color::Rgb(100, 100, 100);
        let hi = Color::Rgb(250, 250, 250);
        let mut w = WorkingIndicator::new("Working...", Style::new().fg(Color::Cyan), Style::new().fg(base), hi);
        let first = w.update(Duration::ZERO);
        assert_eq!(first.get_cell(0, 0).unwrap().fg(), Color::Cyan);
        assert_eq!(first.get_cell(0, 2).unwrap().ch().as_char(), Some('W'));
        let brightest = |f: &Frame| {
            let row = fg_row(f);
            (0..row.len())
                .max_by_key(|&i| if let Color::Rgb(r, ..) = row[i] { r } else { 0 })
                .unwrap()
        };
        let p0 = brightest(&w.update(ms(100)));
        let p1 = brightest(&w.update(ms(150)));
        assert!(p1 > p0, "highlight moved right: {p0} -> {p1}");
        let row = fg_row(&w.update(Duration::ZERO));
        assert!(row.contains(&base) && row.iter().any(|c| *c != base), "{row:?}");
    }

    #[test]
    fn shimmer_with_named_colors_switches() {
        let mut w = WorkingIndicator::new("abcdefgh", Style::new(), Style::new().fg(Color::Gray), Color::White);
        w.resize(20, 1);
        let row = fg_row(&w.update(ms(200)));
        assert!(
            row.iter()
                .all(|c| matches!(c, Color::Gray | Color::White | Color::Reset)),
            "{row:?}"
        );
        assert!(row.contains(&Color::White));
        w.set_message("new");
        assert_eq!(w.message(), "new");
        assert_eq!(
            w.update(Duration::ZERO).get_cell(0, 4).unwrap().ch().as_char(),
            Some('w')
        );
    }

    /// Cost of one `WorkingIndicator` frame rendered into a 120x2 buffer (run with `--release -- --ignored`).
    #[test]
    #[ignore = "timing, prints the per-frame cost"]
    fn working_indicator_frame_cost() {
        let mut w = WorkingIndicator::new(
            "Working... reading crates/spidair-anim/src/spinner.rs and planning the next edit",
            Style::new().fg(Color::Rgb(0, 200, 255)),
            Style::new().fg(Color::Rgb(120, 120, 120)),
            Color::Rgb(255, 255, 255),
        );
        w.resize(120, 2);
        let area = Rect::new(0, 0, 120, 2);
        let mut buf = Buffer::empty(area);
        let start = Instant::now();
        for _ in 0..600 {
            let frame = w.update(FRAME_CAP_DT);
            AnimationWidget::new(&frame).render(area, &mut buf);
        }
        let per = start.elapsed() / 600;
        let cpu = per.as_secs_f64() * 60.0 * 100.0;
        println!("WorkingIndicator 120x2: {per:?} per frame, {cpu:.3}% of one core at 60 fps");
    }

    const FRAME_CAP_DT: Duration = crate::FRAME_CAP;
}
