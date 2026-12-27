//! The marks the PDF tab draws: pen strokes, shapes and text boxes, in page points from the page's top-left corner as the page
//! is shown. One model for the screen, the notes file and the PDF: [`Annot::figures`] is what is painted, and
//! [`store`](crate::store) writes each as the standard annotation of its kind.

use serde::{Deserialize, Serialize};

use crate::metrics;
use crate::paint::Figure;

/// What an annotation's name (`/NM`) starts with when this program made it. Others are shown and never changed.
pub const NAME_PREFIX: &str = "spidair-";
/// The space between a text box's edge and its text, in points.
pub const TEXT_PAD: f32 = 2.0;
/// The height of a text line, in font sizes.
pub const LINE_HEIGHT: f32 = 1.2;
/// The smallest side a shape is resized to, in points.
const MIN_SIDE: f32 = 4.0;
/// Corners of the outline an ellipse is painted with.
const ELLIPSE_CORNERS: u16 = 96;

/// One mark on a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annot {
    /// Its name: unique, and kept in the PDF, so a mark is found again after a save.
    pub id: String,
    /// The page, from 0.
    pub page: u32,
    /// The colour, `[r, g, b]`.
    pub color: [u8; 3],
    /// The line's width in points (a text box has none).
    pub width: f32,
    /// Whether a rectangle or an ellipse is filled with its colour.
    #[serde(default)]
    pub filled: bool,
    /// What it is.
    #[serde(flatten)]
    pub shape: Shape,
}

/// The kinds of marks. A box is `[left, top, right, bottom]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    /// Pen strokes, each a line through its points. A tick is one, a cross two.
    Ink {
        /// The strokes.
        strokes: Vec<Vec<[f32; 2]>>,
    },
    /// A rectangle.
    Rect {
        /// The middle of its line.
        rect: [f32; 4],
    },
    /// An ellipse in a box.
    Ellipse {
        /// The box it touches.
        rect: [f32; 4],
    },
    /// A straight line.
    Line {
        /// Where it starts.
        from: [f32; 2],
        /// Where it ends.
        to: [f32; 2],
        /// Whether it ends in an arrow head.
        #[serde(default)]
        arrow: bool,
    },
    /// Text on the page. The box is as large as the text.
    Text {
        /// The top-left corner of its box.
        at: [f32; 2],
        /// The font size in points.
        size: f32,
        /// The text; a new line starts at each `\n`.
        text: String,
    },
}

/// A place where a mark is grabbed: to move it, or to pull one of its handles (its number in [`Annot::handles`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grab {
    /// The whole mark.
    Body,
    /// The handle with this number.
    Handle(usize),
}

impl Annot {
    /// The box around the points of the mark, without its line's width.
    #[must_use]
    pub fn bounds(&self) -> [f32; 4] {
        match &self.shape {
            Shape::Ink { strokes } => around(strokes.iter().flatten().copied()),
            Shape::Rect { rect } | Shape::Ellipse { rect } => upright(*rect),
            Shape::Line { from, to, .. } => around([*from, *to]),
            Shape::Text { at, size, text } => {
                let [w, h] = metrics::text_size(text, *size);
                [at[0], at[1], at[0] + w + 2.0 * TEXT_PAD, at[1] + h + 2.0 * TEXT_PAD]
            }
        }
    }

    /// What is painted for it, in order. A text box paints nothing here: its picture comes from the helper, which has the font.
    #[must_use]
    pub fn figures(&self) -> Vec<Figure> {
        let color = opaque(self.color);
        let line = Some((color, self.width));
        let open = |points: Vec<[f32; 2]>| Figure {
            points,
            closed: false,
            line,
            fill: None,
            stamp: None,
        };
        match &self.shape {
            Shape::Ink { strokes } => strokes.iter().cloned().map(open).collect(),
            Shape::Rect { rect } => vec![self.outline(corners(*rect).to_vec())],
            Shape::Ellipse { rect } => vec![self.outline(ellipse(*rect))],
            Shape::Line { from, to, arrow } => {
                let mut figures = vec![open(vec![*from, *to])];
                figures.extend(arrow.then(|| arrow_head(*from, *to, self.width)).flatten().map(open));
                figures
            }
            Shape::Text { .. } => Vec::new(),
        }
    }

    fn outline(&self, points: Vec<[f32; 2]>) -> Figure {
        Figure {
            points,
            closed: true,
            line: Some((opaque(self.color), self.width)),
            fill: self.filled.then(|| opaque(self.color)),
            stamp: None,
        }
    }

    /// Whether the two marks are the same but for the rounding of the numbers in a file. Their names are not compared.
    #[must_use]
    pub fn looks_like(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
        let points = |a: &[[f32; 2]], b: &[[f32; 2]]| {
            a.len() == b.len() && a.iter().zip(b).all(|(p, q)| near(p[0], q[0]) && near(p[1], q[1]))
        };
        let boxes = |a: &[f32; 4], b: &[f32; 4]| a.iter().zip(b).all(|(a, b)| near(*a, *b));
        let shape = match (&self.shape, &other.shape) {
            (Shape::Ink { strokes: a }, Shape::Ink { strokes: b }) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| points(a, b))
            }
            (Shape::Rect { rect: a }, Shape::Rect { rect: b })
            | (Shape::Ellipse { rect: a }, Shape::Ellipse { rect: b }) => boxes(&upright(*a), &upright(*b)),
            (
                Shape::Line { from, to, arrow },
                Shape::Line {
                    from: from_b,
                    to: to_b,
                    arrow: arrow_b,
                },
            ) => arrow == arrow_b && points(&[*from, *to], &[*from_b, *to_b]),
            (
                Shape::Text { at, size, text },
                Shape::Text {
                    at: at_b,
                    size: size_b,
                    text: text_b,
                },
            ) => text == text_b && near(*size, *size_b) && points(&[*at], &[*at_b]),
            _ => false,
        };
        shape
            && near(self.width, other.width)
            && (self.page, self.color, self.filled) == (other.page, other.color, other.filled)
    }

    /// Whether the point `at` is on the mark, `reach` points around it: on its line, or anywhere in a filled shape or a text box.
    #[must_use]
    pub fn hit(&self, at: [f32; 2], reach: f32) -> bool {
        let whole = match &self.shape {
            Shape::Text { .. } => inside(self.bounds(), at, reach),
            // Nothing is drawn in the corners of an ellipse's box.
            Shape::Ellipse { rect } => self.filled && in_ellipse(*rect, at),
            _ => self.filled && inside(self.bounds(), at, reach),
        };
        if whole {
            return true;
        }
        let near = reach + self.width / 2.0;
        self.figures().iter().any(|figure| {
            let closing = figure.closed.then(|| [figure.points.last(), figure.points.first()]);
            let closing = closing.and_then(|[a, b]| Some([*a?, *b?]));
            let mut segments = figure.points.windows(2).map(|pair| [pair[0], pair[1]]).chain(closing);
            match figure.points.as_slice() {
                [only] => distance(*only, *only, at) <= near,
                _ => segments.any(|[a, b]| distance(a, b, at) <= near),
            }
        })
    }

    /// The places its size is changed at: the two ends of a line; for the others the corners of the box (top left, top right,
    /// bottom right, bottom left) and, for a rectangle and an ellipse, the middles of its sides (top, right, bottom, left).
    #[must_use]
    pub fn handles(&self) -> Vec<[f32; 2]> {
        if let Shape::Line { from, to, .. } = &self.shape {
            return vec![*from, *to];
        }
        let bounds = self.bounds();
        let mut out = corners(bounds).to_vec();
        if matches!(self.shape, Shape::Rect { .. } | Shape::Ellipse { .. }) {
            let [left, top, right, bottom] = bounds;
            let (mid_x, mid_y) = (f32::midpoint(left, right), f32::midpoint(top, bottom));
            out.extend([[mid_x, top], [right, mid_y], [mid_x, bottom], [left, mid_y]]);
        }
        out
    }

    /// The mark moved by `by`.
    #[must_use]
    pub fn moved(&self, by: [f32; 2]) -> Self {
        let shift = |p: [f32; 2]| [p[0] + by[0], p[1] + by[1]];
        self.mapped(shift)
    }

    /// The mark with its handle `handle` pulled to `to`. `regular` keeps a rectangle a square and an ellipse a circle, and a
    /// line at a multiple of 45 degrees. A pen stroke keeps its proportions, a text box changes its font size.
    #[must_use]
    pub fn resized(&self, handle: usize, to: [f32; 2], regular: bool) -> Self {
        match &self.shape {
            Shape::Line { from, to: end, arrow } => {
                let fixed = if handle == 0 { *end } else { *from };
                let pulled = if regular { snapped(fixed, to) } else { to };
                let (from, to) = if handle == 0 { (pulled, fixed) } else { (fixed, pulled) };
                self.with(Shape::Line {
                    from,
                    to,
                    arrow: *arrow,
                })
            }
            Shape::Rect { .. } => self.with(Shape::Rect {
                rect: pull(self.bounds(), handle, to, regular),
            }),
            Shape::Ellipse { .. } => self.with(Shape::Ellipse {
                rect: pull(self.bounds(), handle, to, regular),
            }),
            Shape::Ink { .. } | Shape::Text { .. } => self.scaled(handle, to),
        }
    }

    /// Scales the mark about the corner opposite to `handle`, in both directions alike.
    fn scaled(&self, handle: usize, to: [f32; 2]) -> Self {
        let bounds = self.bounds();
        let all = corners(bounds);
        let (pulled, fixed) = (all[handle % 4], all[(handle + 2) % 4]);
        let was = distance(fixed, fixed, pulled).max(f32::EPSILON);
        // How far `to` is along the box's diagonal.
        let along = ((to[0] - fixed[0]) * (pulled[0] - fixed[0]) + (to[1] - fixed[1]) * (pulled[1] - fixed[1])) / was;
        let factor = (along / was).max(MIN_SIDE / was);
        let scale = |p: [f32; 2]| {
            [
                fixed[0] + (p[0] - fixed[0]) * factor,
                fixed[1] + (p[1] - fixed[1]) * factor,
            ]
        };
        if let Shape::Text { size, text, .. } = &self.shape {
            let size = (size * factor).clamp(4.0, 200.0);
            let [w, h] = metrics::text_size(text, size);
            let (w, h) = (w + 2.0 * TEXT_PAD, h + 2.0 * TEXT_PAD);
            // The fixed corner stays where it is.
            let at = [
                if handle == 0 || handle == 3 {
                    fixed[0] - w
                } else {
                    fixed[0]
                },
                if handle < 2 { fixed[1] - h } else { fixed[1] },
            ];
            return self.with(Shape::Text {
                at,
                size,
                text: text.clone(),
            });
        }
        self.mapped(scale)
    }

    fn with(&self, shape: Shape) -> Self {
        Self { shape, ..self.clone() }
    }

    /// The mark with every point mapped by `map` (a move or an even scale).
    fn mapped(&self, map: impl Fn([f32; 2]) -> [f32; 2]) -> Self {
        let map_box = |[left, top, right, bottom]: [f32; 4]| {
            let ([x0, y0], [x1, y1]) = (map([left, top]), map([right, bottom]));
            [x0, y0, x1, y1]
        };
        self.with(match &self.shape {
            Shape::Ink { strokes } => Shape::Ink {
                strokes: strokes
                    .iter()
                    .map(|stroke| stroke.iter().copied().map(&map).collect())
                    .collect(),
            },
            Shape::Rect { rect } => Shape::Rect { rect: map_box(*rect) },
            Shape::Ellipse { rect } => Shape::Ellipse { rect: map_box(*rect) },
            Shape::Line { from, to, arrow } => Shape::Line {
                from: map(*from),
                to: map(*to),
                arrow: *arrow,
            },
            Shape::Text { at, size, text } => Shape::Text {
                at: map(*at),
                size: *size,
                text: text.clone(),
            },
        })
    }
}

/// The end of a line from `from` towards `to` at the nearest multiple of 45 degrees.
#[must_use]
pub fn snapped(from: [f32; 2], to: [f32; 2]) -> [f32; 2] {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let step = std::f32::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    let length = dx * angle.cos() + dy * angle.sin();
    [from[0] + length * angle.cos(), from[1] + length * angle.sin()]
}

/// The box dragged from `from` to `to`; with `regular` its sides are as long as the longer one.
#[must_use]
pub fn dragged_box(from: [f32; 2], to: [f32; 2], regular: bool) -> [f32; 4] {
    let (mut dx, mut dy) = (to[0] - from[0], to[1] - from[1]);
    if regular {
        let side = dx.abs().max(dy.abs());
        (dx, dy) = (side.copysign(dx), side.copysign(dy));
    }
    upright([from[0], from[1], from[0] + dx, from[1] + dy])
}

/// A tick in the box `rect`, as a pen stroke.
#[must_use]
pub fn tick([left, top, right, bottom]: [f32; 4]) -> Vec<Vec<[f32; 2]>> {
    let at = |x: f32, y: f32| [left + (right - left) * x, top + (bottom - top) * y];
    vec![vec![at(0.0, 0.55), at(0.36, 1.0), at(1.0, 0.0)]]
}

/// A cross in the box `rect`, as two pen strokes.
#[must_use]
pub fn cross([left, top, right, bottom]: [f32; 4]) -> Vec<Vec<[f32; 2]>> {
    vec![vec![[left, top], [right, bottom]], vec![[right, top], [left, bottom]]]
}

/// `bounds` with the handle `handle` (see [`Annot::handles`]) at `to`.
fn pull(bounds: [f32; 4], handle: usize, to: [f32; 2], regular: bool) -> [f32; 4] {
    let [left, top, right, bottom] = bounds;
    if handle < 4 {
        return dragged_box(corners(bounds)[(handle + 2) % 4], to, regular);
    }
    let mut out = match handle {
        4 => [left, to[1], right, bottom],
        5 => [left, top, to[0], bottom],
        6 => [left, top, right, to[1]],
        _ => [to[0], top, right, bottom],
    };
    if regular {
        // The other direction follows, about the middle of the box.
        if handle.is_multiple_of(2) {
            let (middle, half) = (f32::midpoint(left, right), (out[3] - out[1]).abs() / 2.0);
            (out[0], out[2]) = (middle - half, middle + half);
        } else {
            let (middle, half) = (f32::midpoint(top, bottom), (out[2] - out[0]).abs() / 2.0);
            (out[1], out[3]) = (middle - half, middle + half);
        }
    }
    upright(out)
}

/// The two lines of an arrow head at `to`, as one line through the tip; `None` when the line has no length.
fn arrow_head(from: [f32; 2], to: [f32; 2], width: f32) -> Option<Vec<[f32; 2]>> {
    let length = distance(from, from, to);
    if length < f32::EPSILON {
        return None;
    }
    let (ux, uy) = ((to[0] - from[0]) / length, (to[1] - from[1]) / length);
    let size = (width * 4.0).max(8.0).min(length);
    // 30 degrees to each side.
    let (sin, cos) = std::f32::consts::FRAC_PI_6.sin_cos();
    let wing = |side: f32| {
        [
            to[0] - size * (ux * cos - side * uy * sin),
            to[1] - size * (uy * cos + side * ux * sin),
        ]
    };
    Some(vec![wing(1.0), to, wing(-1.0)])
}

fn ellipse(rect: [f32; 4]) -> Vec<[f32; 2]> {
    let [left, top, right, bottom] = upright(rect);
    let (cx, cy) = (f32::midpoint(left, right), f32::midpoint(top, bottom));
    (0..ELLIPSE_CORNERS)
        .map(|i| {
            let (sin, cos) = (std::f32::consts::TAU * f32::from(i) / f32::from(ELLIPSE_CORNERS)).sin_cos();
            [cx + (right - left) / 2.0 * cos, cy + (bottom - top) / 2.0 * sin]
        })
        .collect()
}

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

/// The corners of a box: top left, top right, bottom right, bottom left.
fn corners([left, top, right, bottom]: [f32; 4]) -> [[f32; 2]; 4] {
    [[left, top], [right, top], [right, bottom], [left, bottom]]
}

/// The box with its left before its right and its top before its bottom.
fn upright([x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
    [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]
}

/// The box around points; an empty one at the corner for none.
fn around(points: impl IntoIterator<Item = [f32; 2]>) -> [f32; 4] {
    points
        .into_iter()
        .map(|[x, y]| [x, y, x, y])
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
        .unwrap_or_default()
}

fn inside([left, top, right, bottom]: [f32; 4], [x, y]: [f32; 2], reach: f32) -> bool {
    x >= left - reach && x <= right + reach && y >= top - reach && y <= bottom + reach
}

/// Whether `at` is inside the ellipse of the box `rect`. What is near its line is the line's to say.
fn in_ellipse(rect: [f32; 4], [x, y]: [f32; 2]) -> bool {
    let [left, top, right, bottom] = upright(rect);
    let across = (x - f32::midpoint(left, right)) / ((right - left) / 2.0);
    let down = (y - f32::midpoint(top, bottom)) / ((bottom - top) / 2.0);
    across * across + down * down <= 1.0
}

/// How far `at` is from the segment between `a` and `b`.
fn distance(a: [f32; 2], b: [f32; 2], at: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((at[0] - a[0]) * dx + (at[1] - a[1]) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (at[0] - a[0] - t * dx).hypot(at[1] - a[1] - t * dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn annot(shape: Shape) -> Annot {
        Annot {
            id: "spidair-1".into(),
            page: 0,
            color: [221, 51, 51],
            width: 2.0,
            filled: false,
            shape,
        }
    }

    fn close(a: [f32; 4], b: [f32; 4]) {
        assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01), "{a:?} is not {b:?}");
    }

    #[test]
    fn a_rectangle_is_hit_on_its_line_and_a_filled_one_inside_too() {
        let mut rect = annot(Shape::Rect {
            rect: [10.0, 10.0, 110.0, 60.0],
        });
        assert!(rect.hit([60.0, 11.0], 2.0), "the top line");
        assert!(rect.hit([10.0, 40.0], 2.0), "the closing line");
        assert!(!rect.hit([60.0, 35.0], 2.0), "the page shows through the middle");
        rect.filled = true;
        assert!(rect.hit([60.0, 35.0], 2.0));
        assert!(!rect.hit([200.0, 35.0], 2.0));
    }

    #[test]
    fn a_filled_ellipse_is_not_hit_in_the_corners_of_its_box() {
        let mut oval = annot(Shape::Ellipse {
            rect: [100.0, 200.0, 300.0, 260.0],
        });
        oval.filled = true;
        for inside in [[200.0, 230.0], [260.0, 242.0], [130.0, 225.0], [200.0, 250.0]] {
            assert!(oval.hit(inside, 2.0), "{inside:?}");
        }
        assert!(oval.hit([299.0, 230.0], 2.0), "its right end");
        assert!(oval.hit([200.0, 262.0], 2.0), "just under it");
        for corner in [[295.0, 204.0], [105.0, 256.0], [105.0, 204.0], [295.0, 256.0]] {
            assert!(!oval.hit(corner, 2.0), "a corner of the box: {corner:?}");
        }
        assert!(!oval.hit([310.0, 230.0], 2.0), "beside it");
    }

    #[test]
    fn a_text_box_is_hit_in_the_middle_of_it() {
        let text = annot(Shape::Text {
            at: [100.0, 100.0],
            size: 20.0,
            text: "Hello there".into(),
        });
        let [left, top, right, bottom] = text.bounds();
        assert!(text.hit([f32::midpoint(left, right), f32::midpoint(top, bottom)], 1.0));
        assert!(!text.hit([right + 5.0, top], 1.0));
    }

    #[test]
    fn a_shape_dragged_up_and_left_has_an_upright_box_and_shift_makes_it_a_square() {
        assert_eq!(
            dragged_box([100.0, 80.0], [40.0, 60.0], false),
            [40.0, 60.0, 100.0, 80.0]
        );
        assert_eq!(
            dragged_box([100.0, 80.0], [40.0, 60.0], true),
            [40.0, 20.0, 100.0, 80.0]
        );
    }

    #[test]
    fn a_corner_a_side_and_the_whole_shape_can_be_pulled() {
        let shape = annot(Shape::Ellipse {
            rect: [10.0, 10.0, 110.0, 60.0],
        });
        close(
            shape.resized(2, [150.0, 90.0], false).bounds(),
            [10.0, 10.0, 150.0, 90.0],
        );
        close(
            shape.resized(2, [150.0, 90.0], true).bounds(),
            [10.0, 10.0, 150.0, 150.0],
        );
        close(
            shape.resized(5, [210.0, 0.0], false).bounds(),
            [10.0, 10.0, 210.0, 60.0],
        );
        close(
            shape.resized(0, [150.0, 90.0], false).bounds(),
            [110.0, 60.0, 150.0, 90.0],
        );
        close(shape.moved([5.0, -5.0]).bounds(), [15.0, 5.0, 115.0, 55.0]);
    }

    #[test]
    fn a_line_is_pulled_at_its_ends_and_snaps_to_45_degrees() {
        let line = annot(Shape::Line {
            from: [0.0, 0.0],
            to: [100.0, 0.0],
            arrow: true,
        });
        assert_eq!(line.handles().len(), 2);
        // The end that was pulled moves and the other stays: the arrow's head is at `to`.
        let Shape::Line { from, to, .. } = line.resized(1, [50.0, 48.0], true).shape else {
            panic!("still a line");
        };
        assert_eq!(from, [0.0, 0.0]);
        assert!((to[0] - 49.0).abs() < 0.01 && (to[1] - 49.0).abs() < 0.01, "{to:?}");
        let Shape::Line { from, to, .. } = line.resized(0, [-20.0, 0.0], false).shape else {
            panic!("still a line");
        };
        assert_eq!((from, to), ([-20.0, 0.0], [100.0, 0.0]));
        assert_eq!(line.figures().len(), 2, "the line and its head");
        assert!(line.hit([50.0, 2.0], 2.0) && !line.hit([50.0, 20.0], 2.0));
    }

    #[test]
    fn a_pen_stroke_keeps_its_proportions_and_text_changes_its_size() {
        let ink = annot(Shape::Ink {
            strokes: tick([0.0, 0.0, 40.0, 20.0]),
        });
        // Off the diagonal: both sides still grow by one factor, how far along the diagonal it is (3800 / 2000).
        close(ink.resized(2, [80.0, 30.0], false).bounds(), [0.0, 0.0, 76.0, 38.0]);
        let text = annot(Shape::Text {
            at: [100.0, 100.0],
            size: 12.0,
            text: "Hello".into(),
        });
        let [left, top, right, bottom] = text.bounds();
        let to = [left + 2.0 * (right - left), top + 2.0 * (bottom - top)];
        let Shape::Text { at, size, .. } = text.resized(2, to, false).shape else {
            panic!("still a text box");
        };
        assert_eq!(at, [100.0, 100.0], "the opposite corner stays");
        assert!((size - 24.0).abs() < 0.01, "twice the size: {size}");
    }

    #[test]
    fn a_mark_reads_back_from_its_json() {
        let shapes = [
            Shape::Ink {
                strokes: cross([0.0, 0.0, 9.0, 9.0]),
            },
            Shape::Line {
                from: [1.0, 2.0],
                to: [3.0, 4.0],
                arrow: true,
            },
            Shape::Text {
                at: [1.0, 2.0],
                size: 12.0,
                text: "a\nb".into(),
            },
        ];
        for shape in shapes {
            let mark = annot(shape);
            let json = serde_json::to_string(&mark).expect("json");
            assert_eq!(serde_json::from_str::<Annot>(&json).expect("reads"), mark, "{json}");
        }
    }
}
