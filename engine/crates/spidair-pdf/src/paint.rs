//! Painting of what is drawn on a page (pen strokes, highlighted lines) into a transparent picture. The extension paints the
//! layer over the page with it, and the helper the picture of a page that is sent to the prompt, so both look the same.

use std::sync::Arc;

use image::{Rgba, RgbaImage};
use tiny_skia::{
    Color, ColorU8, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Rect, Stroke, Transform,
};

/// One figure in page points from the page's top-left corner: a line through `points`, an outline when `closed`, a dot when
/// it is one point.
#[derive(Debug, Clone, PartialEq)]
pub struct Figure {
    /// The corners, in order.
    pub points: Vec<[f32; 2]>,
    /// Whether the last point joins the first.
    pub closed: bool,
    /// The line's colour and its width in points; `None` draws no line.
    pub line: Option<([u8; 4], f32)>,
    /// The colour inside a closed figure; `None` leaves it open to the page.
    pub fill: Option<[u8; 4]>,
    /// A picture stretched over the figure's box (a text box's letters).
    pub stamp: Option<Stamp>,
}

/// A picture that is part of a sheet.
#[derive(Debug, Clone)]
pub struct Stamp {
    /// The picture, transparent where the page shows.
    pub picture: Arc<RgbaImage>,
    /// Changes with the picture: two stamps with one number are the same.
    pub rev: u64,
}

impl PartialEq for Stamp {
    fn eq(&self, other: &Self) -> bool {
        self.rev == other.rev
    }
}

impl Figure {
    /// The room the line takes on each side of its points, in points.
    #[must_use]
    pub fn margin(&self) -> f32 {
        self.line.map_or(0.0, |(_, width)| width / 2.0)
    }
}

/// The window a picture shows: `scale` pixels per point (across, down) and the pixel of the scaled page at its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Pixels per point across and down.
    pub scale: [f32; 2],
    /// The scaled page's pixel at the picture's top-left corner.
    pub origin: [f32; 2],
    /// The picture's width and height in pixels.
    pub size: (u32, u32),
}

/// Paints `figures`, in order, into a transparent picture of `window`. `None` for an empty window.
#[must_use]
pub fn paint<'a>(figures: impl IntoIterator<Item = &'a Figure>, window: Window) -> Option<RgbaImage> {
    let mut pixmap = Pixmap::new(window.size.0, window.size.1)?;
    let [scale_x, scale_y] = window.scale;
    let place = Transform::from_row(scale_x, 0.0, 0.0, scale_y, -window.origin[0], -window.origin[1]);
    for figure in figures {
        paint_figure(&mut pixmap, figure, place, scale_x.min(scale_y));
    }
    let (w, h) = window.size;
    let pixels = pixmap
        .pixels()
        .iter()
        .copied()
        .map(straight)
        .flat_map(|p| p.0)
        .collect();
    RgbaImage::from_raw(w, h, pixels)
}

fn paint_figure(pixmap: &mut Pixmap, figure: &Figure, place: Transform, scale: f32) {
    let paint_of = |[r, g, b, a]: [u8; 4]| {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(r, g, b, a));
        paint
    };
    if let Some(stamp) = &figure.stamp {
        paint_stamp(pixmap, stamp, &figure.points, place);
        return;
    }
    // A dot has no direction for a line to have: it is a disc of the line's width.
    if let ([[x, y]], Some((color, width))) = (figure.points.as_slice(), figure.line) {
        let radius = (width / 2.0).max(0.5 / scale);
        if let Some(disc) = PathBuilder::from_circle(*x, *y, radius) {
            pixmap.fill_path(&disc, &paint_of(color), FillRule::Winding, place, None);
        }
        return;
    }
    let Some(path) = path_of(figure) else {
        return;
    };
    if let Some(color) = figure.fill {
        pixmap.fill_path(&path, &paint_of(color), FillRule::Winding, place, None);
    }
    if let Some((color, width)) = figure.line {
        let stroke = Stroke {
            // Never thinner than a pixel.
            width: width.max(1.0 / scale),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint_of(color), &stroke, place, None);
    }
}

/// Stretches the stamp's picture over the box around `points`.
fn paint_stamp(pixmap: &mut Pixmap, stamp: &Stamp, points: &[[f32; 2]], place: Transform) {
    let (w, h) = stamp.picture.dimensions();
    let (Some([left, top]), Some([right, bottom])) = (points.first(), points.get(2)) else {
        return;
    };
    let Some(mut picture) = Pixmap::new(w, h) else {
        return;
    };
    for (to, from) in picture.pixels_mut().iter_mut().zip(stamp.picture.pixels()) {
        let [red, green, blue, alpha] = from.0;
        *to = ColorU8::from_rgba(red, green, blue, alpha).premultiply();
    }
    #[expect(clippy::cast_precision_loss, reason = "a picture's side in pixels")]
    let (scale_x, scale_y) = ((right - left) / w as f32, (bottom - top) / h as f32);
    let place = place.pre_concat(Transform::from_row(scale_x, 0.0, 0.0, scale_y, *left, *top));
    let paint = PixmapPaint {
        quality: FilterQuality::Bilinear,
        ..PixmapPaint::default()
    };
    pixmap.draw_pixmap(0, 0, picture.as_ref(), &paint, place, None);
}

fn path_of(figure: &Figure) -> Option<tiny_skia::Path> {
    let (first, rest) = figure.points.split_first()?;
    let mut path = PathBuilder::new();
    path.move_to(first[0], first[1]);
    for p in rest {
        path.line_to(p[0], p[1]);
    }
    if figure.closed {
        path.close();
    }
    path.finish()
}

fn straight(pixel: PremultipliedColorU8) -> Rgba<u8> {
    let c = pixel.demultiply();
    Rgba([c.red(), c.green(), c.blue(), c.alpha()])
}

/// The figure of a highlighted box (left, top, right, bottom): translucent yellow.
#[must_use]
pub fn mark(bbox: [f32; 4]) -> Option<Figure> {
    mark_in(bbox, [255, 214, 0])
}

/// The figure of a box highlighted in `rgb`, as translucent as [`mark`]'s yellow.
#[must_use]
pub fn mark_in(bbox: [f32; 4], [r, g, b]: [u8; 3]) -> Option<Figure> {
    let [left, top, right, bottom] = bbox;
    Rect::from_ltrb(left, top, right, bottom)?;
    Some(Figure {
        points: vec![[left, top], [right, top], [right, bottom], [left, bottom]],
        closed: true,
        line: None,
        fill: Some([r, g, b, 102]),
        stamp: None,
    })
}

/// The line under a box (left, top, right, bottom) in `rgb`, solid and one point wide: the agent's highlights have it, so
/// they are told from the operator's by more than their colour.
#[must_use]
pub fn underline(bbox: [f32; 4], [r, g, b]: [u8; 3]) -> Option<Figure> {
    let [left, top, right, bottom] = bbox;
    Rect::from_ltrb(left, top, right, bottom)?;
    Some(Figure {
        points: vec![[left, bottom], [right, bottom]],
        closed: false,
        line: Some(([r, g, b, 255], 1.0)),
        fill: None,
        stamp: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [221, 51, 51, 255];

    #[test]
    fn an_underline_runs_along_the_foot_of_its_box_and_an_empty_box_has_none() {
        let line = underline([10.0, 20.0, 60.0, 32.0], [1, 2, 3]).expect("a line");
        assert_eq!(line.points, [[10.0, 32.0], [60.0, 32.0]]);
        assert_eq!(line.line, Some(([1, 2, 3, 255], 1.0)));
        assert!(underline([60.0, 20.0, 10.0, 32.0], [1, 2, 3]).is_none());
    }

    fn at_scale(scale: [f32; 2], size: (u32, u32)) -> Window {
        Window {
            scale,
            origin: [0.0, 0.0],
            size,
        }
    }

    #[test]
    fn a_line_is_its_colour_along_its_width_and_the_rest_is_transparent() {
        let line = Figure {
            points: vec![[5.0, 20.0], [95.0, 20.0]],
            closed: false,
            line: Some((RED, 6.0)),
            fill: None,
            stamp: None,
        };
        let img = paint([&line], at_scale([1.0, 1.0], (100, 40))).expect("painted");
        assert_eq!(img.get_pixel(50, 20).0, RED);
        assert_eq!(img.get_pixel(50, 5).0[3], 0);
    }

    #[test]
    fn a_window_further_down_the_page_shows_the_figure_moved_up() {
        let dot = Figure {
            points: vec![[10.0, 110.0]],
            closed: false,
            line: Some((RED, 8.0)),
            fill: None,
            stamp: None,
        };
        let window = Window {
            scale: [2.0, 2.0],
            origin: [0.0, 200.0],
            size: (40, 40),
        };
        let img = paint([&dot], window).expect("painted");
        assert_eq!(img.get_pixel(20, 20).0, RED);
        assert_eq!(img.get_pixel(20, 35).0[3], 0);
    }

    #[test]
    fn a_stamp_is_stretched_over_its_box() {
        let picture = Arc::new(RgbaImage::from_pixel(10, 10, Rgba(RED)));
        let letters = Figure {
            points: vec![[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]],
            closed: true,
            line: None,
            fill: None,
            stamp: Some(Stamp { picture, rev: 1 }),
        };
        let img = paint([&letters], at_scale([1.0, 1.0], (40, 40))).expect("painted");
        assert_eq!(img.get_pixel(20, 20).0, RED);
        assert_eq!(img.get_pixel(5, 20).0[3], 0);
        assert_eq!(img.get_pixel(35, 20).0[3], 0);
    }

    #[test]
    fn a_mark_lets_the_page_through() {
        let figure = mark([0.0, 0.0, 10.0, 10.0]).expect("a box");
        let img = paint([&figure], at_scale([1.0, 1.0], (10, 10))).expect("painted");
        let [r, g, b, a] = img.get_pixel(5, 5).0;
        assert!(
            r == 255 && g.abs_diff(214) <= 1 && b == 0 && a == 102,
            "yellow, and the page shows: {:?}",
            [r, g, b, a]
        );
        assert!(mark([5.0, 5.0, 1.0, 1.0]).is_none(), "a box turned inside out");
    }
}
