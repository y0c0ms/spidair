//! The marks in the PDF itself, as the standard annotations every reader shows and edits: `Square`, `Circle`, `Line`, `Ink`
//! and `FreeText`.
//!
//! The file is never rewritten. A save is an incremental update (ISO 32000-1, 7.5.6): the original bytes stay as they are, and
//! the new and changed annotations are appended after them, so the page content and what a signature covers do not change. The
//! result is checked before it takes the file's place (see [`save`]), and it takes it in one step: a crash leaves the old file
//! or the new one.
//!
//! An annotation is this program's when its name (`/NM`) starts with [`NAME_PREFIX`](crate::annot::NAME_PREFIX) and it reads
//! as a mark. The others are never touched.

mod names;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{Array, Dict, String as PdfString};
use hayro::kurbo::{Affine, Point, Rect};
use lopdf::xref::XrefRecovery;
use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, decode_text_string, dictionary, text_string};
use serde::{Deserialize, Serialize};

use self::names::{Names, is_ours, name_of};
use crate::annot::{Annot, Shape};
use crate::appearance;
use crate::render::page_sizes;
use crate::wire::AnnotNote;

/// Who signed a PDF, and whether the signature allows no change at all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    /// The names in the signatures (one may have none).
    pub names: Vec<String>,
    /// Whether the author closed the file to every change (`DocMDP` level 1).
    pub closed: bool,
}

/// The file's length and modified time: another program's write changes it.
pub type Stamp = (u64, Option<SystemTime>);

/// The stamp of the file at `path`.
pub fn stamp(path: &Path) -> std::io::Result<Stamp> {
    fs::metadata(path).map(|m| (m.len(), m.modified().ok()))
}

/// Whether the PDF has an annotation of this program.
#[must_use]
pub fn has_marks(pdf: &Pdf) -> bool {
    pdf.pages().iter().any(|page| {
        page.raw().get::<Array<'_>>("Annots").is_some_and(|annots| {
            annots
                .iter::<Dict<'_>>()
                .filter_map(|annot| annot.get::<PdfString<'_>>("NM"))
                .any(|name| is_ours(name.as_bytes()))
        })
    })
}

/// The signatures of the PDF in `bytes`, `None` when it has none. A signature names the bytes it covers, so it is never inside
/// a compressed object: a file without that key has none, and is not read further.
#[must_use]
pub fn signed(bytes: &[u8]) -> Option<Signed> {
    memchr_find(bytes, b"/ByteRange")?;
    let Ok(doc) = Document::load_mem(bytes) else {
        return Some(Signed::default());
    };
    let mut out = Signed::default();
    let mut found = false;
    for dict in doc.objects.values().filter_map(|object| object.as_dict().ok()) {
        if dict.has(b"ByteRange") && dict.has(b"Contents") {
            found = true;
            let name = dict.get(b"Name").ok().and_then(|name| decode_text_string(name).ok());
            out.names.extend(name.filter(|name| !name.is_empty()));
            out.closed |= closes_file(&doc, dict);
        }
    }
    found.then_some(out)
}

/// Whether a signature's references say that no change is allowed after it.
fn closes_file(doc: &Document, signature: &Dictionary) -> bool {
    let references = signature.get(b"Reference").ok().and_then(|r| array_of(doc, r));
    references.into_iter().flatten().any(|reference| {
        let reference = doc.dereference(reference).ok().and_then(|(_, r)| r.as_dict().ok());
        let is_mdp = |d: &&Dictionary| {
            d.get(b"TransformMethod")
                .and_then(Object::as_name)
                .is_ok_and(|n| n == b"DocMDP")
        };
        reference
            .filter(is_mdp)
            .and_then(|d| d.get(b"TransformParams").ok())
            .and_then(|p| doc.dereference(p).ok()?.1.as_dict().ok())
            .and_then(|p| p.get(b"P").and_then(Object::as_i64).ok())
            == Some(1)
    })
}

fn memchr_find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(at) = bytes.get(from..)?.iter().position(|b| *b == first) {
        if bytes[from + at..].starts_with(needle) {
            return Some(from + at);
        }
        from += at + 1;
    }
    None
}

/// The maps from the points of each page as it is shown (top-left corner, y down) to the page's own space.
fn page_maps(pdf: &Pdf) -> Vec<Affine> {
    pdf.pages()
        .iter()
        .map(|page| page.initial_transform(true).to_kurbo().inverse())
        .collect()
}

/// This program's annotations in the PDF in `bytes`, and the PDF without them: the tab draws them itself, so that they can be
/// moved and deleted.
pub fn split(bytes: &[u8], pdf: &Pdf) -> Result<(Vec<Annot>, Vec<u8>), String> {
    let doc = Document::load_mem(bytes).map_err(|e| format!("cannot read the PDF: {e}"))?;
    let marks = read(&doc, &page_maps(pdf));
    let plain = update(bytes, doc, &page_maps(pdf), &[], &[])?;
    Ok((marks, plain))
}

/// This program's annotations in `doc`, page by page.
fn read(doc: &Document, maps: &[Affine]) -> Vec<Annot> {
    let mut out = Vec::new();
    let mut names = Names::default();
    for ((number, page), map) in doc.get_pages().into_iter().zip(maps) {
        for entry in &annots_of(doc, page).1 {
            let dict = doc.dereference(entry).ok().and_then(|(_, o)| o.as_dict().ok());
            if let Some(mut mark) = dict.and_then(|dict| parse(doc, dict, number - 1, map.inverse())) {
                mark.id = names.unique(&mark.id);
                out.push(mark);
            }
        }
    }
    out
}

/// The entries of the page's `/Annots` and the object they are in: the array when it is an object of its own, else the page.
fn annots_of(doc: &Document, page: ObjectId) -> (Option<ObjectId>, Vec<Object>) {
    let entry = doc.get_dictionary(page).and_then(|dict| dict.get(b"Annots"));
    let Ok((id, array)) = entry.and_then(|entry| doc.dereference(entry)) else {
        return (None, Vec::new());
    };
    (id, array.as_array().cloned().unwrap_or_default())
}

fn array_of<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Vec<Object>> {
    doc.dereference(object).ok()?.1.as_array().ok()
}

/// The numbers of the array under `key`.
fn numbers(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<Vec<f64>> {
    let array = array_of(doc, dict.get(key).ok()?)?;
    array.iter().map(|n| n.as_float().ok().map(f64::from)).collect()
}

/// The mark that one of this program's annotations is, as another reader may have changed it. `None` for one of another program,
/// or one that is not of a kind the tab draws.
fn parse(doc: &Document, dict: &Dictionary, page: u32, to_view: Affine) -> Option<Annot> {
    let id = name_of(dict)?;
    let view = |x: f64, y: f64| {
        let p = to_view * Point::new(x, y);
        [narrow(p.x), narrow(p.y)]
    };
    let width = line_width(doc, dict).unwrap_or(1.0);
    let color = numbers(doc, dict, b"C").and_then(|c| rgb(&c));
    let rect = numbers(doc, dict, b"Rect").filter(|r| r.len() == 4)?;
    // The line of a square or a circle is inside its box.
    let boxed = || {
        let r = Rect::new(rect[0], rect[1], rect[2], rect[3]).abs();
        // `/RD` says how far the shape is inside the box (left, top, right, bottom; the top is the larger y). Without it
        // the line's middle is half its width in.
        let r = match numbers(doc, dict, b"RD").filter(|d| d.len() == 4) {
            Some(d) => Rect::new(r.x0 + d[0], r.y0 + d[3], r.x1 - d[2], r.y1 - d[1]),
            None => r.inset(-f64::from(width) / 2.0),
        };
        let r = to_view.transform_rect_bbox(r);
        [r.x0, r.y0, r.x1, r.y1].map(narrow)
    };
    let mut filled = false;
    let mut text_color = None;
    let shape = match dict.get(b"Subtype").and_then(Object::as_name).ok()? {
        kind @ (b"Square" | b"Circle") => {
            filled = numbers(doc, dict, b"IC").is_some_and(|c| !c.is_empty());
            if kind == b"Square" {
                Shape::Rect { rect: boxed() }
            } else {
                Shape::Ellipse { rect: boxed() }
            }
        }
        b"Line" => {
            let ends = numbers(doc, dict, b"L").filter(|l| l.len() == 4)?;
            let endings = dict.get(b"LE").ok().and_then(|le| array_of(doc, le));
            let arrow = endings
                .and_then(|le| le.get(1)?.as_name().ok())
                .is_some_and(|ending| ending != b"None");
            Shape::Line {
                from: view(ends[0], ends[1]),
                to: view(ends[2], ends[3]),
                arrow,
            }
        }
        b"Ink" => Shape::Ink {
            strokes: ink_lists(doc, dict)?
                .iter()
                .map(|list| list.as_chunks::<2>().0.iter().map(|[x, y]| view(*x, *y)).collect())
                .collect(),
        },
        b"FreeText" => {
            let look = dict.get(b"DA").ok().and_then(|da| da.as_str().ok());
            let (size, color) = text_look(&String::from_utf8_lossy(look.unwrap_or_default()));
            text_color = color;
            let r = to_view.transform_rect_bbox(Rect::new(rect[0], rect[1], rect[2], rect[3]).abs());
            Shape::Text {
                at: [narrow(r.x0), narrow(r.y0)],
                size,
                text: decode_text_string(dict.get(b"Contents").ok()?)
                    .ok()?
                    .replace("\r\n", "\n")
                    .replace('\r', "\n"),
            }
        }
        _ => return None,
    };
    let is_text = matches!(shape, Shape::Text { .. });
    Some(Annot {
        id,
        page,
        color: if is_text { text_color } else { color }.unwrap_or([0, 0, 0]),
        width: if is_text { 0.0 } else { width },
        filled,
        shape,
    })
}

/// The width in the annotation's border style.
fn line_width(doc: &Document, dict: &Dictionary) -> Option<f32> {
    let style = doc.dereference(dict.get(b"BS").ok()?).ok()?.1.as_dict().ok()?;
    style.get(b"W").ok()?.as_float().ok()
}

/// The coordinates of each stroke of an `Ink` annotation.
fn ink_lists(doc: &Document, dict: &Dictionary) -> Option<Vec<Vec<f64>>> {
    let coordinates = |list: &Object| {
        let list = array_of(doc, list)?;
        list.iter().map(|n| n.as_float().ok().map(f64::from)).collect()
    };
    array_of(doc, dict.get(b"InkList").ok()?)?
        .iter()
        .map(coordinates)
        .collect()
}

/// The font size and the colour of a text box's `/DA` (`1 0 0 rg /Helv 12 Tf`).
fn text_look(da: &str) -> (f32, Option<[u8; 3]>) {
    let words: Vec<&str> = da.split_whitespace().collect();
    let before = |op: &str, n: usize| -> Option<Vec<f64>> {
        let at = words.iter().rposition(|w| *w == op)?;
        words
            .get(at.checked_sub(n)?..at)?
            .iter()
            .map(|w| w.parse().ok())
            .collect()
    };
    let size = before("Tf", 1).map_or(12.0, |s| narrow(s[0]));
    let color = before("rg", 3).or_else(|| before("g", 1));
    (if size > 0.0 { size } else { 12.0 }, color.and_then(|c| rgb(&c)))
}

/// A colour of 1 (grey), 3 (RGB) or 4 (CMYK) components from 0 to 1.
fn rgb(c: &[f64]) -> Option<[u8; 3]> {
    let parts = match *c {
        [g] => [g; 3],
        [r, g, b] => [r, g, b],
        [c, m, y, k] => [c, m, y].map(|ink| (1.0 - ink) * (1.0 - k)),
        _ => return None,
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a colour clamped to 0 to 255"
    )]
    Some(parts.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8))
}

#[expect(clippy::cast_possible_truncation, reason = "a coordinate on a page: an f32 holds it")]
fn narrow(n: f64) -> f32 {
    n as f32
}

/// The PDF in `bytes` (read as `doc`) with an update after it that makes `marks` this program's annotations, and adds `notes`.
/// What did not change is not written again; with no change at all the bytes are returned as they are.
fn update(
    bytes: &[u8],
    doc: Document,
    maps: &[Affine],
    marks: &[Annot],
    notes: &[AnnotNote],
) -> Result<Vec<u8>, String> {
    let had: BTreeMap<String, Annot> = read(&doc, maps).into_iter().map(|a| (a.id.clone(), a)).collect();
    let mut out = IncrementalDocument::create_from(bytes.to_vec(), doc);
    let pages = out.get_prev_documents().get_pages();
    let mut changed = false;
    let mut names = Names::default();
    for ((number, page), map) in pages.into_iter().zip(maps) {
        let on_page = |p: u32| p == number - 1;
        let wanted: Vec<&Annot> = marks.iter().filter(|m| on_page(m.page)).collect();
        let (holder, entries) = annots_of(out.get_prev_documents(), page);
        let mut kept = Vec::with_capacity(entries.len());
        let mut there = HashSet::new();
        for entry in &entries {
            let prev = out.get_prev_documents();
            // One that does not read as a mark is not drawn by the tab: it stays in the file and in the page's picture.
            let ours = prev.dereference(entry).ok().and_then(|(id, object)| {
                let dict = object.as_dict().ok()?;
                parse(prev, dict, 0, Affine::IDENTITY)?;
                Some((id, name_of(dict)?, dict.clone()))
            });
            let Some((id, stored, dict)) = ours else {
                kept.push(entry.clone());
                continue;
            };
            let name = names.unique(&stored);
            let Some(mark) = wanted.iter().find(|m| m.id == name) else {
                continue;
            };
            if name == stored && had.get(&name).is_some_and(|old| old.looks_like(mark)) {
                kept.push(entry.clone());
            } else if let Some(id) = id.filter(|_| name == stored) {
                write_mark(&mut out, Some(id), dict, mark, page, *map);
                changed = true;
                kept.push(entry.clone());
            } else {
                // Another program put it in the list itself, or copied it under this name: it becomes an object of its own.
                kept.push(Object::Reference(write_mark(&mut out, None, dict, mark, page, *map)));
            }
            there.insert(name);
        }
        for mark in wanted.iter().filter(|m| !there.contains(&m.id)) {
            kept.push(Object::Reference(write_mark(
                &mut out,
                None,
                Dictionary::new(),
                mark,
                page,
                *map,
            )));
        }
        for (nth, note) in (0_u16..).zip(notes.iter().filter(|n| on_page(n.page))) {
            let id = out.new_document.add_object(note_annotation(note, nth, *map));
            kept.push(Object::Reference(id));
        }
        if kept == entries {
            continue;
        }
        changed = true;
        set_annots(&mut out, holder, page, kept)?;
    }
    if !changed {
        return Ok(bytes.to_vec());
    }
    let mut written = Vec::with_capacity(bytes.len() + 4096);
    out.save_to(&mut written)
        .map_err(|e| format!("cannot write the marks: {e}"))?;
    Ok(written)
}

fn set_annots(
    out: &mut IncrementalDocument,
    holder: Option<ObjectId>,
    page: ObjectId,
    list: Vec<Object>,
) -> Result<(), String> {
    if let Some(id) = holder {
        out.new_document.set_object(id, Object::Array(list));
        return Ok(());
    }
    out.opt_clone_object_to_new_document(page)
        .and_then(|()| out.new_document.get_object_mut(page))
        .and_then(Object::as_dict_mut)
        .map(|dict| dict.set("Annots", list))
        .map_err(|e| format!("cannot change a page: {e}"))
}

/// Writes the annotation of `mark` as the object `id` (a new one for `None`), from `dict`, what it was. What another reader
/// added to it stays: a comment, an author, a reply, a lock.
fn write_mark(
    out: &mut IncrementalDocument,
    id: Option<ObjectId>,
    mut dict: Dictionary,
    mark: &Annot,
    page: ObjectId,
    to_page: Affine,
) -> ObjectId {
    let [left, top, right, bottom] = mark.bounds();
    let mut shown = Rect::new(left.into(), top.into(), right.into(), bottom.into());
    if !matches!(mark.shape, Shape::Text { .. }) {
        shown = shown.inset(f64::from(mark.width) / 2.0);
    }
    if let Shape::Line { arrow: true, .. } = mark.shape {
        // The head reaches out on both sides of the line.
        for p in mark.figures().iter().flat_map(|f| &f.points) {
            shown =
                shown.union(Rect::new(p[0].into(), p[1].into(), p[0].into(), p[1].into()).inset(f64::from(mark.width)));
        }
    }
    let rect = to_page.transform_rect_bbox(shown);
    let look = out.new_document.add_object(appearance::stream(mark, rect, to_page));
    dict.set("Type", "Annot");
    dict.set("NM", text_string(&mark.id));
    dict.set("P", Object::Reference(page));
    // Printed (4) and not hidden (2), whatever else is set.
    let flags = dict.get(b"F").and_then(Object::as_i64).unwrap_or(0);
    dict.set("F", (flags | 4) & !2);
    dict.set("Rect", reals([rect.x0, rect.y0, rect.x1, rect.y1]));
    dict.set("AP", dictionary! { "N" => Object::Reference(look) });
    let color = mark.color.map(|c| f64::from(c) / 255.0);
    // The box is where the line is drawn, so nothing is left to say how far it is from it.
    dict.remove(b"RD");
    if !matches!(mark.shape, Shape::Text { .. }) {
        dict.set("C", reals(color));
        dict.set(
            "BS",
            dictionary! { "Type" => "Border", "W" => Object::Real(mark.width.into()), "S" => "S" },
        );
    }
    set_kind(&mut dict, mark, to_page);
    if let Some(id) = id {
        out.new_document.set_object(id, dict);
        id
    } else {
        out.new_document.add_object(dict)
    }
}

/// Sets the entries of the mark's own kind.
fn set_kind(dict: &mut Dictionary, mark: &Annot, to_page: Affine) {
    let color = mark.color.map(|c| f64::from(c) / 255.0);
    let at = |p: [f32; 2]| {
        let p = to_page * Point::new(p[0].into(), p[1].into());
        [p.x, p.y]
    };
    match &mark.shape {
        Shape::Rect { .. } | Shape::Ellipse { .. } => {
            let square = matches!(mark.shape, Shape::Rect { .. });
            dict.set("Subtype", if square { "Square" } else { "Circle" });
            if mark.filled {
                dict.set("IC", reals(color));
            } else {
                dict.remove(b"IC");
            }
        }
        Shape::Line { from, to, arrow } => {
            let ([x0, y0], [x1, y1]) = (at(*from), at(*to));
            dict.set("Subtype", "Line");
            dict.set("L", reals([x0, y0, x1, y1]));
            let end = if *arrow { "OpenArrow" } else { "None" };
            dict.set("LE", vec![Object::from("None"), Object::from(end)]);
        }
        Shape::Ink { strokes } => {
            let list: Vec<Object> = strokes
                .iter()
                .map(|stroke| Object::Array(stroke.iter().flat_map(|p| at(*p)).map(Object::Real).collect()))
                .collect();
            dict.set("Subtype", "Ink");
            dict.set("InkList", list);
        }
        Shape::Text { size, text, .. } => {
            let [r, g, b] = color;
            dict.set("Subtype", "FreeText");
            dict.set("Contents", text_string(text));
            let look = format!("{r:.3} {g:.3} {b:.3} rg /Helv {size:.2} Tf");
            dict.set("DA", Object::string_literal(look));
            dict.set("BS", dictionary! { "W" => 0 });
            // A rich text of another reader would still say the old words.
            dict.remove(b"RC");
            dict.remove(b"DS");
        }
    }
}

/// A Text annotation for one highlight: a closed note icon at the top left of the page with the note as its contents. The
/// `nth` note of a page is below the ones before it, so that each can be opened.
fn note_annotation(note: &AnnotNote, nth: u16, to_page: Affine) -> Dictionary {
    let top = 36.0 + 28.0 * f64::from(nth);
    let r = to_page.transform_rect_bbox(Rect::new(36.0, top, 60.0, top + 24.0));
    let mut annotation = dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Rect" => reals([r.x0, r.y0, r.x1, r.y1]),
        "Contents" => text_string(&note.text),
        "C" => reals([1.0, 0.89, 0.43]),
        "Open" => false,
        "F" => 4,
    };
    if let Some(author) = &note.author {
        annotation.set("T", text_string(author));
    }
    annotation
}

fn reals<const N: usize>(numbers: [f64; N]) -> Vec<Object> {
    numbers.map(Object::Real).to_vec()
}

/// Writes the PDF at `input` with `marks` (and `notes`) to `out`, which may be `input` itself. Returns how many annotations of
/// this program the written file has.
///
/// The new file is checked before it is put in place: the original bytes are its start, it has the same pages with the same
/// text, and it reads back with the marks that were asked for. It is written beside `out` and renamed over it, and not when the
/// file was changed by another program since `seen`.
pub fn save(
    input: &Path,
    out: &Path,
    marks: &[Annot],
    notes: &[AnnotNote],
    seen: Option<Stamp>,
) -> Result<usize, String> {
    let before = stamp(input).map_err(|e| format!("cannot open {}: {e}", input.display()))?;
    if seen.is_some_and(|seen| seen != before) {
        return Err("the PDF was changed by another program: it is read again, save once more".into());
    }
    let bytes = fs::read(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let pdf = open(&bytes)?;
    let maps = page_maps(&pdf);
    let doc = Document::load_mem(&bytes).map_err(|e| format!("cannot read the PDF: {e}"))?;
    if doc.get_pages().len() != maps.len() {
        // The renderer opens an encrypted PDF that needs no password; the writer cannot read its objects.
        return Err(if memchr_find(&bytes, b"/Encrypt").is_some() {
            "the PDF is encrypted and cannot be written: your marks stay in its notes file".into()
        } else {
            "the PDF is damaged (its pages cannot be counted): nothing was written".into()
        });
    }
    // A table that lopdf had to rebuild has no offset an update can point back to: a reader that trusts the update's own
    // table would find no pages.
    if doc.xref_recovery == Some(XrefRecovery::Reconstructed) {
        return Err("damaged PDF: nothing written, your marks are in its notes".into());
    }
    let written = update(&bytes, doc, &maps, marks, notes)?;
    let count = check(&bytes, &pdf, &written, marks)?;
    replace(out, &written, (input, before))?;
    let on_pages = notes
        .iter()
        .filter(|n| usize::try_from(n.page).is_ok_and(|p| p < maps.len()))
        .count();
    Ok(count + on_pages)
}

fn open(bytes: &[u8]) -> Result<Pdf, String> {
    Pdf::new(bytes.to_vec()).map_err(|e| format!("not a readable PDF: {e:?}"))
}

/// Checks that `written` is `original` with `marks` on it and nothing else changed. Returns how many marks it has.
fn check(original: &[u8], pdf: &Pdf, written: &[u8], marks: &[Annot]) -> Result<usize, String> {
    let fail = |what: &str| Err(format!("the PDF was not changed: the new file {what}"));
    if !written.starts_with(original) {
        return fail("does not start with the original");
    }
    let new = open(written)?;
    if page_sizes(&new) != page_sizes(pdf) {
        return fail("has other pages");
    }
    let same_content = new
        .pages()
        .iter()
        .zip(pdf.pages().iter())
        .all(|(a, b)| a.page_stream() == b.page_stream());
    if !same_content {
        return fail("shows another text");
    }
    let doc =
        Document::load_mem(written).map_err(|e| format!("the PDF was not changed: the new file does not read: {e}"))?;
    // Bytes before `%PDF-` make the update's offsets wrong: a reader would have to rebuild the index of what was written.
    if doc.xref_recovery == Some(XrefRecovery::Reconstructed) {
        return fail("would have a damaged index");
    }
    let back = read(&doc, &page_maps(&new));
    let pages = u32::try_from(new.pages().len()).unwrap_or(u32::MAX);
    let wanted: Vec<&Annot> = marks.iter().filter(|m| m.page < pages).collect();
    let all_there = back.len() == wanted.len()
        && wanted
            .iter()
            .all(|mark| back.iter().any(|b| b.id == mark.id && b.looks_like(mark)));
    if !all_there {
        return fail("does not read back with the marks");
    }
    Ok(back.len())
}

/// Puts `bytes` in the place of `out` in one step: a new file beside it, written to the disk, then renamed over it.
/// `original` is the file that was read, and its stamp then: when it is not the same any more, nothing is replaced.
fn replace(out: &Path, bytes: &[u8], original: (&Path, Stamp)) -> Result<(), String> {
    // A link stays a link: the file it names is replaced.
    let out = fs::canonicalize(out).unwrap_or_else(|_| out.to_path_buf());
    let failed = |e: std::io::Error| format!("cannot write {}: {e}", out.display());
    let temp = beside(&out);
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::options().write(true).create_new(true).open(&temp)?;
        // Narrowed before anything is in it, and a new copy of a private PDF is as private as the PDF.
        if let Ok(meta) = fs::metadata(&out).or_else(|_| fs::metadata(original.0)) {
            file.set_permissions(meta.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()
    };
    let result = write().map_err(failed).and_then(|()| {
        if stamp(original.0).ok() != Some(original.1) {
            return Err("the PDF was changed by another program while it was saved: nothing was written".into());
        }
        fs::rename(&temp, &out).map_err(failed)
    });
    if result.is_err() {
        // The rename did not happen, so the new file is still beside the old one.
        let _ = fs::remove_file(&temp);
    }
    result
}

/// A name beside `out` that no other save uses. It does not hold the name of `out`, which may already be as long as a
/// name can be.
fn beside(out: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    out.with_file_name(format!(".spidair-pdf.{}-{nanos}.tmp", std::process::id()))
}

#[cfg(test)]
mod save_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annot::{NAME_PREFIX, tick};
    use crate::fixture::{write_hello, write_page};

    fn mark(id: &str, shape: Shape) -> Annot {
        let is_text = matches!(shape, Shape::Text { .. });
        Annot {
            id: format!("{NAME_PREFIX}{id}"),
            page: 0,
            color: [221, 51, 51],
            width: if is_text { 0.0 } else { 3.0 },
            filled: false,
            shape,
        }
    }

    /// One mark of each kind.
    fn all_kinds() -> Vec<Annot> {
        let filled = Annot {
            filled: true,
            ..mark(
                "ellipse",
                Shape::Ellipse {
                    rect: [200.0, 100.0, 300.0, 160.0],
                },
            )
        };
        vec![
            mark(
                "rect",
                Shape::Rect {
                    rect: [100.0, 100.0, 180.0, 150.0],
                },
            ),
            filled,
            mark(
                "line",
                Shape::Line {
                    from: [100.0, 200.0],
                    to: [200.0, 260.0],
                    arrow: false,
                },
            ),
            mark(
                "arrow",
                Shape::Line {
                    from: [100.0, 300.0],
                    to: [40.0, 260.0],
                    arrow: true,
                },
            ),
            mark(
                "tick",
                Shape::Ink {
                    strokes: tick([300.0, 200.0, 320.0, 220.0]),
                },
            ),
            mark(
                "text",
                Shape::Text {
                    at: [100.0, 400.0],
                    size: 14.0,
                    text: "Olá, (não)\nsecond €".into(),
                },
            ),
        ]
    }

    fn marks_in(path: &Path) -> Vec<Annot> {
        let bytes = fs::read(path).expect("the file reads");
        let pdf = open(&bytes).expect("a PDF");
        read(&Document::load_mem(&bytes).expect("lopdf reads it"), &page_maps(&pdf))
    }

    fn dir_with(content: &[(&str, Object)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("paper.pdf");
        write_page(&path, content).expect("the fixture is written");
        (dir, path)
    }

    #[test]
    fn every_kind_is_saved_after_the_original_bytes_and_reads_back() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("hello.pdf");
        write_hello(&path).expect("the fixture is written");
        let original = fs::read(&path).expect("reads");
        assert_eq!(save(&path, &path, &all_kinds(), &[], None), Ok(6));
        let written = fs::read(&path).expect("reads");
        assert!(written.starts_with(&original), "the original bytes are untouched");
        let back = marks_in(&path);
        assert_eq!(back.len(), 6);
        for (was, is) in all_kinds().iter().zip(&back) {
            assert_eq!(was.id, is.id);
            assert!(was.looks_like(is), "{was:?} came back as {is:?}");
        }
        assert_eq!(
            fs::read_dir(dir.path()).expect("lists").count(),
            1,
            "no temp file is left"
        );
    }

    #[test]
    fn the_subtypes_are_the_standard_ones_and_each_has_an_appearance() {
        let (_dir, path) = dir_with(&[]);
        save(&path, &path, &all_kinds(), &[], None).expect("saved");
        let doc = Document::load(&path).expect("reads");
        let page = doc.get_pages()[&1];
        let kinds: Vec<String> = doc
            .get_page_annotations(page)
            .expect("annotations")
            .iter()
            .map(|dict| {
                assert!(dict.has(b"AP"), "an appearance: {dict:?}");
                let kind = dict.get(b"Subtype").and_then(Object::as_name).expect("a subtype");
                String::from_utf8_lossy(kind).into_owned()
            })
            .collect();
        assert_eq!(kinds, ["Square", "Circle", "Line", "Line", "Ink", "FreeText"]);
    }

    #[test]
    fn a_turned_and_cropped_page_keeps_its_marks_where_they_were_drawn() {
        // The ends of the line, shown from (100, 200) to (200, 260), in the page's own space: the crop box is
        // [50 70 550 700] and `/Rotate` turns the page clockwise.
        for (turn, ends) in [
            (90, [250.0, 170.0, 310.0, 270.0]),
            (180, [450.0, 270.0, 350.0, 330.0]),
            (270, [350.0, 600.0, 290.0, 500.0]),
        ] {
            let crop = vec![50.into(), 70.into(), 550.into(), 700.into()];
            let (_dir, path) = dir_with(&[("Rotate", turn.into()), ("CropBox", crop.into())]);
            save(&path, &path, &all_kinds(), &[], None).expect("saved");
            let back = marks_in(&path);
            assert_eq!(back.len(), 6, "turned {turn}");
            for (was, is) in all_kinds().iter().zip(&back) {
                assert!(was.looks_like(is), "turned {turn}: {was:?} came back as {is:?}");
            }
            let doc = Document::load(&path).expect("reads");
            let annots = doc.get_page_annotations(doc.get_pages()[&1]).expect("annotations");
            let line = numbers(&doc, annots[2], b"L").expect("the line's ends");
            assert_eq!(line.len(), 4);
            for (is, want) in line.iter().zip(ends) {
                assert!((is - want).abs() < 0.02, "turned {turn}: {line:?}");
            }
        }
    }

    #[test]
    fn the_saved_marks_are_drawn_where_they_are_on_the_page() {
        use crate::render::{RenderPart, render_window};
        for turn in [0, 90] {
            let (_dir, path) = dir_with(&[("Rotate", turn.into())]);
            let part = RenderPart {
                index: 0,
                scale: 1.0,
                window: [0, 0, 400, 500],
            };
            let plain = open(&fs::read(&path).expect("reads")).expect("a PDF");
            let drawn = render_window(&plain, part, &all_kinds(), &[]).expect("drawn");
            save(&path, &path, &all_kinds(), &[], None).expect("saved");
            let saved = open(&fs::read(&path).expect("reads")).expect("a PDF");
            let shown = render_window(&saved, part, &[], &[]).expect("drawn");
            let pixels = |png: &[u8]| image::load_from_memory(png).expect("a PNG").to_rgba8();
            let (drawn, shown) = (pixels(&drawn), pixels(&shown));
            let red = |p: &image::Rgba<u8>| p.0[0] > 200 && p.0[1] < 120;
            let count = drawn.pixels().filter(|p| red(p)).count();
            let apart = drawn
                .pixels()
                .zip(shown.pixels())
                .filter(|(a, b)| red(a) != red(b))
                .count();
            assert!(count > 1000, "the marks are there: {count}");
            assert!(apart * 10 < count, "turned {turn}: {apart} of {count} pixels differ");
        }
    }

    #[test]
    fn a_change_rewrites_one_mark_a_delete_removes_it_and_others_stay() {
        let other = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => reals([10.0, 10.0, 50.0, 50.0]),
            "NM" => text_string("someone-else"),
        };
        let (_dir, path) = dir_with(&[("Annots", vec![Object::Dictionary(other)].into())]);
        let mut marks = all_kinds();
        save(&path, &path, &marks, &[], None).expect("saved");
        let first = fs::read(&path).expect("reads");
        assert_eq!(save(&path, &path, &marks, &[], None), Ok(6));
        assert_eq!(
            fs::read(&path).expect("reads"),
            first,
            "nothing to write: the file is the same"
        );

        marks[0] = marks[0].moved([10.0, 5.0]);
        let gone = marks.pop().expect("the text box");
        assert_eq!(save(&path, &path, &marks, &[], None), Ok(5));
        let back = marks_in(&path);
        assert!(back[0].looks_like(&marks[0]));
        assert!(back.iter().all(|m| m.id != gone.id));
        let doc = Document::load(&path).expect("reads");
        let all = doc.get_page_annotations(doc.get_pages()[&1]).expect("annotations");
        assert_eq!(all.len(), 6, "five of ours and the other program's");
        assert_eq!(
            all[0].get(b"NM").and_then(decode_text_string).expect("a name"),
            "someone-else"
        );
    }

    #[test]
    fn what_another_reader_added_to_a_mark_stays_when_it_is_moved() {
        let (_dir, path) = dir_with(&[]);
        let marks = vec![all_kinds().remove(0)];
        save(&path, &path, &marks, &[], None).expect("saved");
        // Another reader writes a comment on the rectangle.
        let mut doc = Document::load(&path).expect("reads");
        let page = doc.get_pages()[&1];
        doc.get_page_annotations_mut(page).expect("annotations")[0].set("Contents", text_string("look here"));
        doc.save(&path).expect("another program's save");
        save(&path, &path, &[marks[0].moved([3.0, 3.0])], &[], None).expect("saved");
        let doc = Document::load(&path).expect("reads");
        let annots = doc.get_page_annotations(doc.get_pages()[&1]).expect("annotations");
        assert_eq!(
            annots[0]
                .get(b"Contents")
                .and_then(decode_text_string)
                .expect("the comment"),
            "look here"
        );
    }

    #[test]
    fn a_file_another_program_changed_is_not_written() {
        let (_dir, path) = dir_with(&[]);
        let seen = stamp(&path).expect("a stamp");
        let mut bytes = fs::read(&path).expect("reads");
        bytes.extend_from_slice(b"% more\n");
        fs::write(&path, &bytes).expect("another program's write");
        let refused = save(&path, &path, &all_kinds(), &[], Some(seen)).expect_err("refused");
        assert!(refused.contains("changed by another program"), "{refused}");
        assert_eq!(fs::read(&path).expect("reads"), bytes);
    }

    #[test]
    fn a_damaged_file_is_refused_and_left_as_it_is() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("broken.pdf");
        fs::write(&path, b"%PDF-1.5\nnot really").expect("written");
        assert!(save(&path, &path, &all_kinds(), &[], None).is_err());
        assert_eq!(fs::read(&path).expect("reads"), b"%PDF-1.5\nnot really");
        assert_eq!(fs::read_dir(dir.path()).expect("lists").count(), 1);
    }

    #[test]
    fn the_split_pdf_is_the_page_without_our_marks() {
        let (_dir, path) = dir_with(&[]);
        save(&path, &path, &all_kinds(), &[], None).expect("saved");
        let bytes = fs::read(&path).expect("reads");
        let pdf = open(&bytes).expect("a PDF");
        assert!(has_marks(&pdf));
        let (marks, plain) = split(&bytes, &pdf).expect("split");
        assert_eq!(marks.len(), 6);
        assert!(!has_marks(&open(&plain).expect("a PDF")));
    }

    #[test]
    fn a_signature_is_found_with_its_name_and_whether_it_closes_the_file() {
        // `DocMDP` level 1 closes the file; level 2 still allows forms to be filled in.
        for (level, closed) in [(1, true), (2, false)] {
            let (_dir, path) = dir_with(&[]);
            assert_eq!(signed(&fs::read(&path).expect("reads")), None);
            let mut doc = Document::load(&path).expect("reads");
            let params = dictionary! { "Type" => "TransformParams", "P" => level };
            let reference = dictionary! { "TransformMethod" => "DocMDP", "TransformParams" => params };
            doc.add_object(dictionary! {
                "Type" => "Sig",
                "Name" => text_string("Ana Dias"),
                "ByteRange" => vec![0.into(), 10.into(), 20.into(), 10.into()],
                "Contents" => Object::string_literal("x"),
                "Reference" => vec![Object::Dictionary(reference)],
            });
            doc.save(&path).expect("saved");
            let found = signed(&fs::read(&path).expect("reads")).expect("signed");
            assert_eq!(found.names, ["Ana Dias"]);
            assert_eq!(found.closed, closed, "level {level}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_stays_a_link_and_the_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, path) = dir_with(&[]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("set");
        let link = dir.path().join("link.pdf");
        std::os::unix::fs::symlink(&path, &link).expect("linked");
        save(&link, &link, &all_kinds(), &[], None).expect("saved");
        assert!(fs::symlink_metadata(&link).expect("there").file_type().is_symlink());
        assert_eq!(fs::metadata(&path).expect("there").permissions().mode() & 0o777, 0o640);
        assert_eq!(marks_in(&path).len(), 6);
    }
}
