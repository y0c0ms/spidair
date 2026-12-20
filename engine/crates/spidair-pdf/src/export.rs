//! The export of the PDF tab: a copy of the PDF with the pen strokes as standard Ink annotations and the notes as Text
//! annotations, so any PDF viewer shows them.
//!
//! The strokes are in page points from the top-left corner of the page, as the view draws them; PDF user space has its
//! origin at the bottom left, so each y is taken from the page's height. A page with a `MediaBox` that does not start at
//! 0,0 or a rotated page is not placed exactly; the page sizes come from the PDF's own `MediaBox`.

use std::path::Path;

use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};

use crate::wire::{AnnotNote, InkStroke};

/// The Text annotation's box, in points, from the page's top-left corner.
const NOTE_BOX: [f32; 4] = [36.0, 36.0, 60.0, 60.0];

/// Writes `out` as a copy of `input` with the annotations added. Returns how many were added.
pub fn export(input: &Path, out: &Path, strokes: &[InkStroke], notes: &[AnnotNote]) -> Result<usize, String> {
    let mut doc = Document::load(input).map_err(|e| format!("cannot read the PDF: {e}"))?;
    let pages = doc.get_pages();
    let mut added = 0;
    for stroke in strokes {
        let Some(&page) = pages.get(&(stroke.page + 1)) else {
            continue;
        };
        let height = page_height(&doc, page);
        let annot = ink_annotation(stroke, height);
        add_annotation(&mut doc, page, annot)?;
        added += 1;
    }
    for note in notes {
        let Some(&page) = pages.get(&(note.page + 1)) else {
            continue;
        };
        let height = page_height(&doc, page);
        add_annotation(&mut doc, page, note_annotation(note, height))?;
        added += 1;
    }
    doc.save(out)
        .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    Ok(added)
}

/// The height of a page in points, from its `MediaBox` (792 when it has none).
fn page_height(doc: &Document, page: ObjectId) -> f32 {
    let media: Option<Vec<f32>> = doc
        .get_object(page)
        .ok()
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"MediaBox").ok())
        .and_then(|o| o.as_array().ok())
        .map(|a| a.iter().map(number).collect());
    match media {
        Some(b) if b.len() == 4 => (b[3] - b[1]).abs(),
        _ => 792.0,
    }
}

/// An Ink annotation for one stroke: its path in PDF user space, its colour and its width.
fn ink_annotation(stroke: &InkStroke, height: f32) -> Dictionary {
    let path: Vec<Object> = stroke
        .points
        .iter()
        .flat_map(|p| [real(p[0]), real(height - p[1])])
        .collect();
    let (min_x, max_x, min_y, max_y) = stroke
        .points
        .iter()
        .fold((f32::MAX, f32::MIN, f32::MAX, f32::MIN), |(a, b, c, d), p| {
            (a.min(p[0]), b.max(p[0]), c.min(p[1]), d.max(p[1]))
        });
    let pad = stroke.width / 2.0 + 1.0;
    let rect = vec![
        real(min_x - pad),
        real(height - (max_y + pad)),
        real(max_x + pad),
        real(height - (min_y - pad)),
    ];
    dictionary! {
        "Type" => "Annot",
        "Subtype" => "Ink",
        "Rect" => rect,
        "InkList" => vec![Object::Array(path)],
        "C" => colour(stroke.color),
        "BS" => dictionary! { "W" => real(stroke.width) },
        "F" => 4,
    }
}

/// A Text annotation for one note: a closed note icon at the top left of the page with the note's text as its contents.
fn note_annotation(note: &AnnotNote, height: f32) -> Dictionary {
    let [x0, y0, x1, y1] = NOTE_BOX;
    dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => vec![
            real(x0),
            real(height - y1),
            real(x1),
            real(height - y0),
        ],
        "Contents" => Object::String(note.text.as_bytes().to_vec(), lopdf::StringFormat::Literal),
        "C" => colour([255, 227, 110]),
        "Open" => false,
        "F" => 4,
    }
}

/// A colour as the PDF `C` array of 0-1 values.
fn colour(rgb: [u8; 3]) -> Vec<Object> {
    rgb.iter().map(|c| real(f32::from(*c) / 255.0)).collect()
}

/// A PDF real number from a coordinate or a width.
fn real(value: f32) -> Object {
    Object::Real(f64::from(value))
}

/// The number an object holds, 0 when it holds none.
fn number(object: &Object) -> f32 {
    object.as_float().unwrap_or(0.0)
}

/// Adds `annot` to the page's `/Annots` array (made when the page has none), through the annotation's object id.
fn add_annotation(doc: &mut Document, page: ObjectId, annot: Dictionary) -> Result<(), String> {
    let id = doc.add_object(annot);
    let dict = doc
        .get_object_mut(page)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("a page is not a dictionary: {e}"))?;
    match dict.get_mut(b"Annots").and_then(Object::as_array_mut) {
        Ok(list) => list.push(Object::Reference(id)),
        Err(_) => dict.set("Annots", vec![Object::Reference(id)]),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_hello;

    #[test]
    fn the_export_adds_an_ink_annotation_per_stroke_and_a_text_annotation_per_note() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let input = dir.path().join("hello.pdf");
        let out = dir.path().join("hello.annotated.pdf");
        write_hello(&input).expect("the fixture is written");
        let strokes = vec![InkStroke {
            page: 0,
            points: vec![[10.0, 10.0], [100.0, 20.0]],
            color: [221, 51, 51],
            width: 3.0,
        }];
        let notes = vec![AnnotNote {
            page: 0,
            text: "Energy per request".into(),
        }];
        let added = export(&input, &out, &strokes, &notes).expect("the copy is written");
        assert_eq!(added, 2);
        let doc = Document::load(&out).expect("the copy reads back");
        let page = *doc.get_pages().get(&1).expect("page 1");
        let annots = doc
            .get_object(page)
            .and_then(Object::as_dict)
            .and_then(|d| d.get(b"Annots"))
            .and_then(Object::as_array)
            .expect("the page lists its annotations");
        assert_eq!(annots.len(), 2);
        let subtypes: Vec<String> = annots
            .iter()
            .filter_map(|a| a.as_reference().ok())
            .filter_map(|id| doc.get_object(id).ok().and_then(|o| o.as_dict().ok()))
            .filter_map(|d| {
                d.get(b"Subtype")
                    .ok()
                    .and_then(|s| s.as_name().ok())
                    .map(|n| String::from_utf8_lossy(n).into_owned())
            })
            .collect();
        assert_eq!(subtypes, vec!["Ink".to_owned(), "Text".to_owned()]);
    }

    #[test]
    fn a_stroke_on_a_page_that_does_not_exist_is_skipped() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let input = dir.path().join("hello.pdf");
        let out = dir.path().join("out.pdf");
        write_hello(&input).expect("the fixture is written");
        let strokes = vec![InkStroke {
            page: 4,
            points: vec![[1.0, 1.0]],
            color: [0, 0, 0],
            width: 1.0,
        }];
        assert_eq!(export(&input, &out, &strokes, &[]), Ok(0));
    }
}
