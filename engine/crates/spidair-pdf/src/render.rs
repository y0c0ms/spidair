//! Page rendering with hayro: a window of one page at a scale, as PNG bytes, with the page's marks drawn on it.

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::color::{AlphaColor, Srgb};
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings, render_into};
use image::{DynamicImage, ImageFormat};

use crate::annot::{Annot, Shape};
use crate::paint::{self, Figure, Window};
use crate::textbox;
use crate::wire::{MAX_PIXELS, MAX_SIDE, PageSize};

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

/// Which part of which page is drawn: the page from 0, the pixels per point, and the window `x, y, w, h` in pixels of the
/// scaled page.
#[derive(Debug, Clone, Copy)]
pub struct RenderPart {
    /// The page, from 0.
    pub index: u32,
    /// Pixels per point.
    pub scale: f32,
    /// The window's left, top, width and height.
    pub window: [u32; 4],
}

/// Draws the window `part` on white, with the highlighted boxes `lines` and the marks `annots` of that page over it, and
/// encodes it as PNG.
pub fn render_window(pdf: &Pdf, part: RenderPart, annots: &[Annot], lines: &[[f32; 4]]) -> Result<Vec<u8>, String> {
    let png = draw_page(pdf, part, WHITE)?;
    if annots.is_empty() && lines.is_empty() {
        return Ok(png);
    }
    draw_overlay(&png, part, annots, lines)
}

/// Draws the window `part` of a page on `ground` and encodes it as PNG. Refuses a window over [`MAX_SIDE`] or [`MAX_PIXELS`]
/// before drawing it, so one request cannot take the memory of the whole helper.
pub fn draw_page(pdf: &Pdf, part: RenderPart, ground: AlphaColor<Srgb>) -> Result<Vec<u8>, String> {
    let RenderPart { index, scale, window } = part;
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
            target_init: TargetInit::Clear(ground),
            ..RasterizerSettings::default()
        },
    );
    pixmap.into_png().map_err(|e| format!("cannot encode the page: {e}"))
}

/// Draws `lines` and then `annots` over the PNG of the window `part`, and encodes the result as PNG again.
fn draw_overlay(png: &[u8], part: RenderPart, annots: &[Annot], lines: &[[f32; 4]]) -> Result<Vec<u8>, String> {
    let mut picture = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|e| format!("cannot draw the overlay: {e}"))?
        .to_rgba8();
    let [x, y, w, h] = part.window;
    #[expect(
        clippy::cast_precision_loss,
        reason = "window origins are pixel offsets, far below the 2^24 an f32 holds exactly"
    )]
    let window = Window {
        scale: [part.scale; 2],
        origin: [x as f32, y as f32],
        size: (w, h),
    };
    let figures: Vec<Figure> = lines
        .iter()
        .filter_map(|bbox| paint::mark(*bbox))
        .chain(annots.iter().flat_map(Annot::figures))
        .collect();
    if let Some(layer) = paint::paint(&figures, window) {
        image::imageops::overlay(&mut picture, &layer, 0, 0);
    }
    for text in annots.iter().filter(|a| matches!(a.shape, Shape::Text { .. })) {
        let [left, top, ..] = text.bounds();
        let at = |edge: f32, from: u32| whole(edge * part.scale) - i64::from(from);
        let letters = textbox::picture(text, part.scale)?;
        image::imageops::overlay(&mut picture, &letters, at(left, x), at(top, y));
    }
    let mut out = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(picture)
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("cannot encode the overlay: {e}"))?;
    Ok(out.into_inner())
}

#[expect(clippy::cast_possible_truncation, reason = "a pixel position on a page")]
fn whole(px: f32) -> i64 {
    px.round() as i64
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

    fn part(index: u32, window: [u32; 4]) -> RenderPart {
        RenderPart {
            index,
            scale: 1.0,
            window,
        }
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
        let png = render_window(&pdf, part(0, [0, 0, 300, 400]), &[], &[]).expect("the window draws");
        assert_eq!(png_size(&png), (300, 400));
    }

    #[test]
    fn a_window_past_the_page_is_a_refusal_not_a_crash() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        let err = render_window(&pdf, part(3, [0, 0, 10, 10]), &[], &[]).expect_err("page 4 of one");
        assert!(err.contains("no page 4"), "{err}");
    }

    #[test]
    fn a_window_over_the_pixel_budget_is_refused_before_it_is_drawn() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        let err = render_window(&pdf, part(0, [0, 0, 5000, 5000]), &[], &[]).expect_err("25 Mpx is over the budget");
        assert!(err.contains("too big"), "{err}");
    }

    #[test]
    fn a_pen_stroke_is_drawn_over_the_page_in_its_colour() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let pdf = open_hello(&dir);
        // A horizontal red stroke at y = 100 pt, 10 pt wide, from x = 50 to x = 250 pt; the window is the page at 1 px a pt.
        let stroke = Annot {
            id: "spidair-1".into(),
            page: 0,
            color: [221, 51, 51],
            width: 10.0,
            filled: false,
            shape: Shape::Ink {
                strokes: vec![vec![[50.0, 100.0], [250.0, 100.0]]],
            },
        };
        let png = render_window(&pdf, part(0, [0, 0, 300, 200]), std::slice::from_ref(&stroke), &[]).expect("drawn");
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
        let png = render_window(&pdf, part(0, [0, 0, 300, 120]), &[], &[mark]).expect("drawn");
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
