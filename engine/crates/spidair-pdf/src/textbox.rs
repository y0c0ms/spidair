//! The picture of a text box, drawn with the font a PDF reader uses for it: the tab lays it over the page as it lays a stroke.

use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::TRANSPARENT;
use image::RgbaImage;
use lopdf::{Document, Object, Stream, dictionary};

use crate::annot::{Annot, Shape};
use crate::appearance::{helvetica, text_content};
use crate::render::{RenderPart, draw_page};

/// The picture of the text box `annot` at `scale` pixels per point, transparent around its letters.
pub fn picture(annot: &Annot, scale: f32) -> Result<RgbaImage, String> {
    let Shape::Text { size, text, .. } = &annot.shape else {
        return Err("only a text box has a picture".into());
    };
    let [left, top, right, bottom] = annot.bounds();
    let (width, height) = (right - left, bottom - top);
    let content = text_content(annot.color, *size, text, height);
    let bytes = page_with(content, [width, height]).map_err(|e| format!("cannot draw the text: {e}"))?;
    let pdf = Pdf::new(bytes).map_err(|e| format!("cannot draw the text: {e:?}"))?;
    let part = RenderPart {
        index: 0,
        scale,
        window: [0, 0, pixels(width * scale), pixels(height * scale)],
    };
    let png = draw_page(&pdf, part, TRANSPARENT)?;
    image::load_from_memory(&png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| format!("cannot draw the text: {e}"))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a picture's side in pixels: at least 1, and the renderer refuses one that is too long"
)]
fn pixels(side: f32) -> u32 {
    side.ceil().max(1.0) as u32
}

/// A PDF of one page of `size` points with `content` on it.
fn page_with(content: String, size: [f32; 2]) -> lopdf::Result<Vec<u8>> {
    let mut doc = Document::with_version("1.5");
    let pages = doc.new_object_id();
    let content = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let [width, height] = size.map(|n| Object::Real(n.into()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), width, height],
        "Contents" => content,
        "Resources" => dictionary! { "Font" => dictionary! { "Helv" => helvetica() } },
    });
    let tree = dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 };
    doc.objects.insert(pages, tree.into());
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Annot {
        Annot {
            id: "spidair-t".into(),
            page: 0,
            color: [221, 51, 51],
            width: 0.0,
            filled: false,
            shape: Shape::Text {
                at: [50.0, 50.0],
                size: 20.0,
                text: text.into(),
            },
        }
    }

    #[test]
    fn the_letters_are_in_the_colour_and_the_page_shows_around_them() {
        let picture = picture(&text("HIH\nolá"), 2.0).expect("drawn");
        let inked: Vec<(u32, u32)> = picture
            .enumerate_pixels()
            .filter(|(_, _, p)| p.0 == [221, 51, 51, 255])
            .map(|(x, y, _)| (x, y))
            .collect();
        assert!(inked.len() > 200, "letters are drawn: {} pixels", inked.len());
        assert_eq!(picture.get_pixel(0, 0).0[3], 0, "the corner is clear");
        let (_, height) = picture.dimensions();
        assert!(inked.iter().any(|(_, y)| *y < height / 2), "the first line");
        assert!(inked.iter().any(|(_, y)| *y > height / 2), "the second line");
        // Nothing of a letter is cut at the box's edges.
        let (width, _) = picture.dimensions();
        let edge = |x: u32, y: u32| x == 0 || y == 0 || x == width - 1 || y == height - 1;
        assert!(!inked.iter().any(|(x, y)| edge(*x, *y)));
    }
}
