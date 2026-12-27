//! The appearance streams of the marks: what a PDF reader draws for an annotation. A reader that has none draws the
//! annotation its own way or not at all, so each mark gets one that looks as it does in the tab.

use std::fmt::Write as _;

use hayro::kurbo::{Affine, Point, Rect};
use lopdf::{Object, Stream, dictionary};

use crate::annot::{Annot, LINE_HEIGHT, Shape, TEXT_PAD};
use crate::metrics;

/// How far a curve's control points are from its ends, for a quarter of a circle of radius 1.
const QUARTER: f64 = 0.552_284_75;
/// Where a line of text sits under the top of its row, in font sizes (Helvetica's ascent and half the space between lines).
const BASELINE: f32 = 0.93;

/// The Form `XObject` of the mark, for the annotation box `rect` in the page's own space, which `to_page` maps the shown
/// page's points to.
#[must_use]
pub fn stream(annot: &Annot, rect: Rect, to_page: Affine) -> Stream {
    if let Shape::Text { size, text, .. } = &annot.shape {
        return text_stream(annot, *size, text, to_page);
    }
    let [r, g, b] = annot.color.map(|c| f32::from(c) / 255.0);
    let mut out = String::new();
    let _ = writeln!(out, "{r:.3} {g:.3} {b:.3} RG {r:.3} {g:.3} {b:.3} rg");
    let _ = writeln!(out, "{:.2} w 1 J 1 j", annot.width);
    let paint = if annot.filled { "b" } else { "s" };
    if let Shape::Ellipse { .. } = &annot.shape {
        ellipse(&mut out, annot.bounds(), to_page, paint);
    } else {
        for figure in annot.figures() {
            let end = if figure.closed { paint } else { "S" };
            polyline(&mut out, &figure.points, to_page, end);
        }
    }
    let bbox: Vec<Object> = [rect.x0, rect.y0, rect.x1, rect.y1].map(Object::Real).to_vec();
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => bbox,
            "Resources" => dictionary! {},
        },
        out.into_bytes(),
    )
}

fn point(out: &mut String, at: [f32; 2], to_page: Affine, op: &str) {
    let p = to_page * Point::new(f64::from(at[0]), f64::from(at[1]));
    let _ = writeln!(out, "{:.3} {:.3} {op}", p.x, p.y);
}

fn polyline(out: &mut String, points: &[[f32; 2]], to_page: Affine, end: &str) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    point(out, *first, to_page, "m");
    // A dot is a line to itself: its round ends make the disc.
    for p in if rest.is_empty() { points } else { rest } {
        point(out, *p, to_page, "l");
    }
    let _ = writeln!(out, "{end}");
}

fn ellipse(out: &mut String, bounds: [f32; 4], to_page: Affine, end: &str) {
    let [left, top, right, bottom] = bounds.map(f64::from);
    let (cx, cy) = (f64::midpoint(left, right), f64::midpoint(top, bottom));
    let (rx, ry) = ((right - left) / 2.0, (bottom - top) / 2.0);
    let at = |x: f64, y: f64| to_page * Point::new(cx + rx * x, cy + ry * y);
    let start = at(1.0, 0.0);
    let _ = writeln!(out, "{:.3} {:.3} m", start.x, start.y);
    // From (x, y) on the unit circle a quarter turn on: the tangent there is (-y, x).
    for (x, y) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)] {
        let (to_x, to_y) = (-y, x);
        let first = at(x + QUARTER * to_x, y + QUARTER * to_y);
        let second = at(to_x + QUARTER * x, to_y + QUARTER * y);
        let to = at(to_x, to_y);
        let _ = writeln!(
            out,
            "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
            first.x, first.y, second.x, second.y, to.x, to.y
        );
    }
    let _ = writeln!(out, "{end}");
}

/// The stream of a text box: its own upright space, turned as the page is.
fn text_stream(annot: &Annot, size: f32, text: &str, to_page: Affine) -> Stream {
    let [left, top, right, bottom] = annot.bounds();
    let (width, height) = (right - left, bottom - top);
    let mut content = text_content(annot.color, size, text, height).into_bytes();
    // Text codes are bytes, so the lines are written as they are.
    content.extend_from_slice(b"\n");
    let [a, b, c, d, ..] = to_page.as_coeffs();
    // The shown page has y down, the stream's space y up.
    let matrix: Vec<Object> = [a, b, -c, -d, 0.0, 0.0].map(Object::Real).to_vec();
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), Object::Real(f64::from(width)), Object::Real(f64::from(height))],
            "Matrix" => matrix,
            "Resources" => dictionary! { "Font" => dictionary! { "Helv" => helvetica() } },
        },
        content,
    )
}

/// Helvetica, one of the fonts every reader has.
#[must_use]
pub fn helvetica() -> lopdf::Dictionary {
    dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }
}

/// The content that draws `text` in a box `height` points tall, whose origin is its bottom-left corner. The text is in hex, so
/// it is plain ASCII whatever it says.
#[must_use]
pub fn text_content(color: [u8; 3], size: f32, text: &str, height: f32) -> String {
    let [r, g, b] = color.map(|c| f32::from(c) / 255.0);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "BT {r:.3} {g:.3} {b:.3} rg /Helv {size:.2} Tf {:.3} TL",
        size * LINE_HEIGHT
    );
    let _ = writeln!(out, "{TEXT_PAD:.2} {:.3} Td", height - TEXT_PAD - BASELINE * size);
    for line in text.split('\n') {
        let hex = line.chars().fold(String::new(), |mut hex, c| {
            let _ = write!(hex, "{:02x}", metrics::code_of(c).unwrap_or(b'?'));
            hex
        });
        let _ = writeln!(out, "<{hex}> Tj T*");
    }
    out.push_str("ET");
    out
}
