//! Page rendering with hayro: a window of one page at a scale, as PNG bytes, with the page's pen strokes drawn on it.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};

use crate::wire::{InkStroke, MAX_PIXELS, MAX_SIDE, PageSize};

/// The page sizes of `pdf`, in points.
#[must_use]
pub fn page_sizes(pdf: &Pdf) -> Vec<PageSize> {
    pdf.pages()
        .iter()
        .map(|page| {
            let (w, h) = page.render_dimensions();
            PageSize { w, h }
        })
        .collect()
}

/// Draws the window `x, y, w, h` (in pixels) of page `index` (from 0) scaled to `scale` pixels per point, on white, with
/// `ink` (the strokes of that page) and `marks` (the highlighted boxes of that page) drawn over it, and encodes it as PNG.
/// Refuses a window over [`MAX_SIDE`] or [`MAX_PIXELS`] before drawing it, so one request cannot take the memory of the
/// whole helper.
pub fn render_window(
    pdf: &Pdf,
    index: u32,
    scale: f32,
    window: [u32; 4],
    ink: &[InkStroke],
    marks: &[[f32; 4]],
) -> Result<Vec<u8>, String> {
    let [x, y, w, h] = window;
    if w == 0 || h == 0 {
        return Err("the window is empty".into());
    }
    if w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("the window {w}x{h} is too big to draw"));
    }
    if !(scale.is_finite() && scale > 0.0) {
        return Err("the scale must be a positive number".into());
    }
    let pages = pdf.pages();
    let page = pages
        .get(index as usize)
        .ok_or_else(|| format!("no page {} in a PDF of {} pages", index + 1, pages.len()))?;
    let transform = Affine::translate((-f64::from(x), -f64::from(y)))
        * Affine::scale(f64::from(scale))
        * page.initial_transform(true).to_kurbo();
    let cache = RenderCache::new();
    let mut ctx = RenderContext::new(
        u16::try_from(w).map_err(|_| "the window is too wide".to_string())?,
        u16::try_from(h).map_err(|_| "the window is too tall".to_string())?,
    );
    render_into(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &mut ctx,
        transform,
    );
    ctx.flush();
    let mut pixmap = Pixmap::new(ctx.width(), ctx.height());
    ctx.render_with(
        &mut pixmap,
        &mut Resources::default(),
        RasterizerSettings {
            target_init: TargetInit::Clear(WHITE),
            ..RasterizerSettings::default()
        },
    );
    let png = pixmap.into_png().map_err(|e| format!("cannot encode the page: {e}"))?;
    if ink.is_empty() && marks.is_empty() {
        return Ok(png);
    }
    draw_overlay(&png, [x, y], scale, ink, marks)
}

/// The colour a highlighted box is laid over the page with, and how much of it (a translucent yellow).
const MARK: [f32; 3] = [255.0, 214.0, 0.0];
const MARK_ALPHA: f32 = 0.4;

/// Draws `marks` and then `strokes` over the PNG of a window whose top-left corner is `origin` (pixels of the scaled page)
/// at `scale` pixels per point, and encodes the result as PNG again.
fn draw_overlay(
    png: &[u8],
    origin: [u32; 2],
    scale: f32,
    strokes: &[InkStroke],
    marks: &[[f32; 4]],
) -> Result<Vec<u8>, String> {
    let mut image = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|e| format!("cannot draw the overlay: {e}"))?
        .to_rgba8();
    for bbox in marks {
        paint_mark(&mut image, origin, scale, *bbox);
    }
    for stroke in strokes {
        paint_stroke(&mut image, origin, scale, stroke);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image)
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("cannot encode the overlay: {e}"))?;
    Ok(out.into_inner())
}

/// Lays the translucent mark over the pixels of `bbox` (page points, top-left origin), clipped to the image.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel arithmetic: the box is clipped to the image before its pixels are indexed"
)]
fn paint_mark(image: &mut RgbaImage, origin: [u32; 2], scale: f32, bbox: [f32; 4]) {
    let (img_w, img_h) = image.dimensions();
    let x_lo = (bbox[0] * scale - origin[0] as f32).floor().max(0.0) as u32;
    let y_lo = (bbox[1] * scale - origin[1] as f32).floor().max(0.0) as u32;
    let x_hi = ((bbox[2] * scale - origin[0] as f32).ceil().max(0.0) as u32).min(img_w);
    let y_hi = ((bbox[3] * scale - origin[1] as f32).ceil().max(0.0) as u32).min(img_h);
    for py in y_lo..y_hi {
        for px in x_lo..x_hi {
            let pixel = image.get_pixel_mut(px, py);
            for (channel, mark) in pixel.0.iter_mut().take(3).zip(MARK) {
                *channel = (f32::from(*channel) * (1.0 - MARK_ALPHA) + mark * MARK_ALPHA) as u8;
            }
        }
    }
}

/// Paints one stroke: a disc of its width at every point, and along every segment between two points.
#[expect(
    clippy::cast_precision_loss,
    reason = "window origins are pixel offsets, far below the 2^24 an f32 holds exactly"
)]
fn paint_stroke(image: &mut RgbaImage, origin: [u32; 2], scale: f32, stroke: &InkStroke) {
    let radius = (stroke.width * scale / 2.0).max(0.5);
    let color = Rgba([stroke.color[0], stroke.color[1], stroke.color[2], 255]);
    let points: Vec<(f32, f32)> = stroke
        .points
        .iter()
        .map(|p| (p[0] * scale - origin[0] as f32, p[1] * scale - origin[1] as f32))
        .collect();
    match points.as_slice() {
        [] => {}
        [only] => fill_disc(image, *only, radius, color),
        _ => {
            for pair in points.windows(2) {
                fill_segment(image, pair[0], pair[1], radius, color);
            }
        }
    }
}

/// Fills the discs of radius `radius` centred on the points from `start` to `end`, a half pixel apart.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "the step count is a small positive number of half pixels"
)]
fn fill_segment(image: &mut RgbaImage, start: (f32, f32), end: (f32, f32), radius: f32, color: Rgba<u8>) {
    let length = (end.0 - start.0).hypot(end.1 - start.1);
    let steps = (length / 0.5).ceil().max(1.0) as u32;
    for step in 0..=steps {
        let t = step as f32 / steps as f32;
        let centre = (start.0 + (end.0 - start.0) * t, start.1 + (end.1 - start.1) * t);
        fill_disc(image, centre, radius, color);
    }
}

/// Fills the pixels whose centres are within `radius` of `centre`, clipped to the image.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "pixel arithmetic: the disc is clipped to the image before its pixels are indexed"
)]
fn fill_disc(image: &mut RgbaImage, centre: (f32, f32), radius: f32, color: Rgba<u8>) {
    let (img_w, img_h) = image.dimensions();
    let (cx, cy) = centre;
    let x_lo = (cx - radius).floor().max(0.0) as u32;
    let x_hi = ((cx + radius).ceil().max(0.0) as u32).min(img_w.saturating_sub(1));
    let y_lo = (cy - radius).floor().max(0.0) as u32;
    let y_hi = ((cy + radius).ceil().max(0.0) as u32).min(img_h.saturating_sub(1));
    for py in y_lo..=y_hi {
        for px in x_lo..=x_hi {
            let dx = px as f32 + 0.5 - cx;
            let dy = py as f32 + 0.5 - cy;
            if dx * dx + dy * dy <= radius * radius {
                image.put_pixel(px, py, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_hello;

    /// The width and height of a PNG, from its IHDR chunk.
    fn png_size(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "the output is a PNG");
        let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        (w, h)
    }

    fn open_hello(dir: &tempfile::TempDir) -> Pdf {
        let path = dir.path().join("hello.pdf");
        write_hello(&path).expect("the fixture is written");
        Pdf::new(std::fs::read(&path).expect("the fixture reads back")).expect("hayro opens the fixture")
    }

    #[test]
    fn a_page_is_its_media_box_in_points() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let sizes = page_sizes(&open_hello(&dir));
        assert_eq!(sizes, vec![PageSize { w: 612.0, h: 792.0 }]);
    }

    #[test]
    fn a_window_of_a_page_is_drawn_at_its_pixel_size() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        let png = render_window(&pdf, 0, 1.0, [0, 0, 300, 400], &[], &[]).expect("the window draws");
        assert_eq!(png_size(&png), (300, 400));
    }

    #[test]
    fn a_window_past_the_page_is_a_refusal_not_a_crash() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        let err = render_window(&pdf, 3, 1.0, [0, 0, 10, 10], &[], &[]).expect_err("page 4 of one");
        assert!(err.contains("no page 4"), "{err}");
    }

    #[test]
    fn a_window_over_the_pixel_budget_is_refused_before_it_is_drawn() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        let err = render_window(&pdf, 0, 1.0, [0, 0, 5000, 5000], &[], &[]).expect_err("25 Mpx is over the budget");
        assert!(err.contains("too big"), "{err}");
    }

    #[test]
    fn a_pen_stroke_is_drawn_over_the_page_in_its_colour() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        // A horizontal red stroke at y = 100 pt, 10 pt wide, from x = 50 to x = 250 pt; the window is the page at 1 px a pt.
        let stroke = InkStroke {
            page: 0,
            points: vec![[50.0, 100.0], [250.0, 100.0]],
            color: [221, 51, 51],
            width: 10.0,
        };
        let png = render_window(&pdf, 0, 1.0, [0, 0, 300, 200], std::slice::from_ref(&stroke), &[]).expect("drawn");
        let image = image::load_from_memory(&png).expect("a PNG").to_rgba8();
        assert_eq!(
            image.get_pixel(150, 100).0,
            [221, 51, 51, 255],
            "the middle of the stroke is red"
        );
        assert_eq!(
            image.get_pixel(150, 20).0,
            [255, 255, 255, 255],
            "away from it the page is white"
        );
    }

    #[test]
    fn a_marked_box_is_laid_over_the_page_and_the_rest_is_not() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        // A box above the fixture's text (its line is at 75 to 95 from the top): blank page under it.
        let mark = [20.0, 20.0, 120.0, 40.0];
        let png = render_window(&pdf, 0, 1.0, [0, 0, 300, 120], &[], &[mark]).expect("drawn");
        let image = image::load_from_memory(&png).expect("a PNG").to_rgba8();
        let [r, g, b, _] = image.get_pixel(60, 30).0;
        assert!(
            r > 240 && g > 200 && b < 200,
            "inside the mark the page is yellow: {:?}",
            [r, g, b]
        );
        assert_eq!(
            image.get_pixel(200, 30).0,
            [255, 255, 255, 255],
            "outside it the page is white"
        );
    }
}
