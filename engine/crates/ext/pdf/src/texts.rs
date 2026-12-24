//! The pictures of the text boxes. The helper draws them with the font a PDF reader has; until one arrives for a new size or
//! zoom, the one before it is stretched.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use image::RgbaImage;
use spidair_pdf::annot::{Annot, Shape};
use spidair_pdf::paint::Stamp;

/// What a picture was made for: a number of the text, its colour, its size and the scale.
pub type LookId = u64;

struct Picture {
    look: LookId,
    /// The text and the colour, without the size: a picture of another text is not stretched into its place.
    words: u64,
    stamp: Stamp,
}

/// The pictures of the text boxes, by the mark's name.
#[derive(Default)]
pub struct Texts {
    have: BTreeMap<String, Picture>,
    asked: BTreeMap<LookId, (String, u64)>,
    /// Looks the helper could not draw: not asked again.
    failed: BTreeSet<LookId>,
    rev: u64,
}

fn number(parts: impl IntoIterator<Item = u64>) -> u64 {
    parts.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash: u64, part| {
        (hash.rotate_left(5) ^ part).wrapping_mul(0x517c_c1b7_2722_0a95)
    })
}

/// The number of the text and its colour, `None` for a mark that is not a text box.
fn words_of(mark: &Annot) -> Option<u64> {
    let Shape::Text { text, .. } = &mark.shape else {
        return None;
    };
    let color = mark.color.map(u64::from);
    Some(number(text.bytes().map(u64::from).chain(color)))
}

fn look_of(mark: &Annot, scale: f32) -> Option<LookId> {
    let Shape::Text { size, .. } = &mark.shape else {
        return None;
    };
    Some(number([
        words_of(mark)?,
        u64::from(size.to_bits()),
        u64::from(scale.to_bits()),
    ]))
}

impl Texts {
    /// Changes when a picture arrives.
    #[must_use]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// The picture of the text box, stretched when it was made for another size. `None` while there is none of this text, and
    /// for another mark.
    #[must_use]
    pub fn stamp(&self, mark: &Annot) -> Option<Stamp> {
        let words = words_of(mark)?;
        let picture = self.have.get(&mark.id).filter(|p| p.words == words)?;
        Some(picture.stamp.clone())
    }

    /// The look to ask the helper for, when the picture the box has is not for this text, size and scale. It counts as asked.
    pub fn wants(&mut self, mark: &Annot, scale: f32) -> Option<LookId> {
        let look = look_of(mark, scale)?;
        let there = self.have.get(&mark.id).is_some_and(|p| p.look == look);
        if there || self.failed.contains(&look) || self.asked.contains_key(&look) {
            return None;
        }
        self.asked.insert(look, (mark.id.clone(), words_of(mark)?));
        Some(look)
    }

    /// Whether a picture was asked for and is not back.
    #[must_use]
    pub fn waiting(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The helper's answer for `look`: the PNG, or `None` when it failed.
    pub fn arrived(&mut self, look: LookId, png: Option<&[u8]>) {
        let Some((id, words)) = self.asked.remove(&look) else {
            return;
        };
        let decoded = png.and_then(|png| image::load_from_memory(png).ok());
        let Some(picture) = decoded.map(image::DynamicImage::into_rgba8) else {
            self.failed.insert(look);
            return;
        };
        let picture: Arc<RgbaImage> = Arc::new(picture);
        self.rev += 1;
        let stamp = Stamp { picture, rev: look };
        self.have.insert(id, Picture { look, words, stamp });
    }

    /// Forgets what is on its way: the file is read again, and the answers for the old one are dropped. The pictures stay,
    /// they depend on the text and not on the file.
    pub fn forget_asked(&mut self) {
        self.asked.clear();
    }

    /// Forgets what was asked for: another document is open.
    pub fn clear(&mut self) {
        *self = Self {
            rev: self.rev + 1,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str, size: f32) -> Annot {
        Annot {
            id: "spidair-t".into(),
            page: 0,
            color: [0, 0, 0],
            width: 0.0,
            filled: false,
            shape: Shape::Text {
                at: [0.0, 0.0],
                size,
                text: text.into(),
            },
        }
    }

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        RgbaImage::new(2, 2)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("a PNG");
        out.into_inner()
    }

    #[test]
    fn a_picture_is_asked_once_and_stands_in_for_another_size_but_not_for_other_words() {
        let mut texts = Texts::default();
        let small = text("hi", 12.0);
        let look = texts.wants(&small, 1.0).expect("asked");
        assert_eq!(texts.wants(&small, 1.0), None, "it is on its way");
        assert!(texts.stamp(&small).is_none());
        texts.arrived(look, Some(&png()));
        assert!(!texts.waiting());
        assert_eq!(texts.stamp(&small).map(|s| s.rev), Some(look));
        assert_eq!(texts.stamp(&text("hi", 20.0)).map(|s| s.rev), Some(look), "stretched");
        assert!(
            texts.wants(&text("hi", 20.0), 1.0).is_some(),
            "and the right one is asked for"
        );
        assert!(texts.stamp(&text("ho", 12.0)).is_none());
    }

    #[test]
    fn a_text_the_helper_cannot_draw_is_not_asked_again() {
        let mut texts = Texts::default();
        let look = texts.wants(&text("hi", 12.0), 1.0).expect("asked");
        texts.arrived(look, None);
        assert_eq!(texts.wants(&text("hi", 12.0), 1.0), None);
    }
}
