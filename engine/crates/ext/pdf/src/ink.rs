//! The pen of the PDF tab: the colour and width the next stroke gets, the colours the picker offers, and the erase test. A
//! stroke is an [`InkStroke`] (the helper's wire type), so the sidecar, the drawing and the export share one shape.
//!
//! The width is picked in pixels, as the screen shows it at the fitted page width; a stroke keeps its width in page points,
//! so it keeps its size on the page when the page is zoomed.

use spidair_pdf::wire::InkStroke;

/// The colours the picker offers first, in the order the keys `1` to `8` pick them.
pub const DEFAULT_COLOURS: [[u8; 3]; 8] = [
    [0xdd, 0x33, 0x33],
    [0xe0, 0x8a, 0x1e],
    [0xe5, 0xc1, 0x00],
    [0x2a, 0x9d, 0x3a],
    [0x22, 0x66, 0xcc],
    [0x7a, 0x3f, 0xcf],
    [0x22, 0x22, 0x22],
    [0xff, 0xff, 0xff],
];
/// The narrowest pen, in pixels at the fitted width.
pub const WIDTH_MIN: u8 = 1;
/// The widest pen, in pixels at the fitted width.
pub const WIDTH_MAX: u8 = 16;

/// The colour of the pen: one of the defaults, or a custom one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    /// The default colour at this index (0 to 7).
    Default(usize),
    /// A custom colour, `#rrggbb`.
    Custom([u8; 3]),
}

/// The pen: its colour and width in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pen {
    /// The colour the next stroke is drawn in.
    pub colour: Colour,
    /// The width in pixels at the fitted width, 1 to 16.
    pub width_px: u8,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            colour: Colour::Default(0),
            width_px: 3,
        }
    }
}

impl Pen {
    /// The pen's colour as RGB.
    #[must_use]
    pub fn rgb(&self) -> [u8; 3] {
        match self.colour {
            Colour::Default(i) => DEFAULT_COLOURS[i.min(DEFAULT_COLOURS.len() - 1)],
            Colour::Custom(rgb) => rgb,
        }
    }

    /// Changes the width by `delta` pixels, kept within [`WIDTH_MIN`] and [`WIDTH_MAX`].
    pub fn change_width(&mut self, delta: i32) {
        let next = i32::from(self.width_px) + delta;
        self.width_px = u8::try_from(next.clamp(i32::from(WIDTH_MIN), i32::from(WIDTH_MAX))).unwrap_or(WIDTH_MIN);
    }
}

/// A colour typed as hex: six digits, with or without a leading `#`. `None` for anything else.
#[must_use]
pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let part = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// The width of a pen of `width_px` pixels in page points, for a page `page_w` points wide drawn `fit_px` pixels wide at
/// 100 % (the column's width in pixels).
#[must_use]
pub fn width_points(width_px: u8, page_w: f32, fit_px: f32) -> f32 {
    if fit_px <= 0.0 {
        return f32::from(width_px);
    }
    f32::from(width_px) * page_w / fit_px
}

/// Whether one of the stroke's points is within `radius` points of `at` (the erase test: a stroke is erased when the eraser
/// touches it).
#[must_use]
pub fn erase_hit(stroke: &InkStroke, at: [f32; 2], radius: f32) -> bool {
    stroke.points.iter().any(|p| {
        let (dx, dy) = (p[0] - at[0], p[1] - at[1]);
        dx * dx + dy * dy <= radius * radius
    })
}

/// A smooth curve through the points of a drag. The mouse reports a cell at a time, so the raw points sit on a grid and a
/// stroke drawn between them looks like straight robotic steps; this averages each point with its neighbours (the ends
/// stay put) and cuts the corners twice (Chaikin), which keeps the curve inside the hull of the points.
#[must_use]
pub fn smooth(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut pts: Vec<[f32; 2]> = Vec::with_capacity(points.len());
    for p in points {
        if pts.last() != Some(p) {
            pts.push(*p);
        }
    }
    if pts.len() < 3 {
        return pts;
    }
    // A moving average of three: the staircase of the cell grid becomes a slope.
    let averaged: Vec<[f32; 2]> = (0..pts.len())
        .map(|i| {
            if i == 0 || i + 1 == pts.len() {
                pts[i]
            } else {
                [
                    (pts[i - 1][0] + pts[i][0] * 2.0 + pts[i + 1][0]) / 4.0,
                    (pts[i - 1][1] + pts[i][1] * 2.0 + pts[i + 1][1]) / 4.0,
                ]
            }
        })
        .collect();
    let mut out = averaged;
    for _ in 0..2 {
        let mut next = Vec::with_capacity(out.len() * 2);
        next.push(out[0]);
        for w in out.windows(2) {
            let (a, b) = (w[0], w[1]);
            next.push([a[0] * 0.75 + b[0] * 0.25, a[1] * 0.75 + b[1] * 0.25]);
            next.push([a[0] * 0.25 + b[0] * 0.75, a[1] * 0.25 + b[1] * 0.75]);
        }
        next.push(out[out.len() - 1]);
        out = next;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(points: &[[f32; 2]]) -> InkStroke {
        InkStroke {
            page: 0,
            points: points.to_vec(),
            color: [0, 0, 0],
            width: 2.0,
        }
    }

    #[test]
    fn the_width_stays_between_one_and_sixteen_pixels() {
        let mut pen = Pen::default();
        pen.change_width(-10);
        assert_eq!(pen.width_px, WIDTH_MIN);
        pen.change_width(100);
        assert_eq!(pen.width_px, WIDTH_MAX);
    }

    #[test]
    fn a_default_colour_and_a_custom_one_give_their_rgb() {
        let mut pen = Pen::default();
        assert_eq!(pen.rgb(), DEFAULT_COLOURS[0]);
        pen.colour = Colour::Custom([1, 2, 3]);
        assert_eq!(pen.rgb(), [1, 2, 3]);
    }

    #[test]
    fn a_hex_colour_is_six_digits_with_or_without_a_hash() {
        assert_eq!(parse_hex("#1a2B3c"), Some([0x1a, 0x2b, 0x3c]));
        assert_eq!(parse_hex("ff0000"), Some([255, 0, 0]));
        assert_eq!(parse_hex("ff00"), None);
        assert_eq!(parse_hex("gg0000"), None);
    }

    #[test]
    fn the_pen_width_in_points_follows_the_page_width_at_the_fitted_width() {
        // A 612 pt page drawn 306 px wide: 3 px of pen is 6 pt.
        assert!((width_points(3, 612.0, 306.0) - 6.0).abs() < 1e-4);
    }

    #[test]
    fn the_eraser_takes_a_stroke_that_passes_within_its_radius() {
        let s = stroke(&[[10.0, 10.0], [20.0, 10.0]]);
        assert!(erase_hit(&s, [12.0, 11.0], 3.0));
        assert!(!erase_hit(&s, [50.0, 50.0], 3.0));
    }

    #[test]
    fn a_smoothed_stroke_keeps_its_ends_and_stays_inside_its_points() {
        // A staircase, as a drag over cells reports it.
        let raw = [[0.0, 0.0], [10.0, 0.0], [10.0, 20.0], [20.0, 20.0], [20.0, 40.0]];
        let smooth = smooth(&raw);
        assert_eq!(smooth.first(), raw.first());
        assert_eq!(smooth.last(), raw.last());
        assert!(smooth.len() > raw.len(), "more points: a curve, not steps");
        assert!(
            smooth
                .iter()
                .all(|p| (0.0..=20.0).contains(&p[0]) && (0.0..=40.0).contains(&p[1]))
        );
    }

    #[test]
    fn smoothing_a_dot_or_a_line_changes_nothing() {
        assert_eq!(smooth(&[[1.0, 2.0]]), vec![[1.0, 2.0]]);
        assert_eq!(smooth(&[[1.0, 2.0], [1.0, 2.0]]), vec![[1.0, 2.0]]);
        assert_eq!(smooth(&[[0.0, 0.0], [4.0, 0.0]]), vec![[0.0, 0.0], [4.0, 0.0]]);
    }
}
