//! What a save keeps of a PDF that other tools made or changed: damaged files, copied pages, annotations the tab does not
//! read, flags and long names.

use super::*;
use crate::annot::NAME_PREFIX;
use crate::fixture::write_page;

fn square(id: &str, page: u32, left: f32) -> Annot {
    Annot {
        id: format!("{NAME_PREFIX}{id}"),
        page,
        color: [221, 51, 51],
        width: 3.0,
        filled: false,
        shape: Shape::Rect {
            rect: [left, 100.0, left + 80.0, 150.0],
        },
    }
}

/// A one-page PDF with `marks` saved in it.
fn saved(marks: &[Annot]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("paper.pdf");
    write_page(&path, &[]).expect("the fixture is written");
    save(&path, &path, marks, &[], None).expect("saved");
    (dir, path)
}

/// The marks and the page picture's PDF, as the helper reads them for the tab.
fn split_file(path: &Path) -> (Vec<Annot>, Document) {
    let bytes = fs::read(path).expect("reads");
    let (marks, plain) = split(&bytes, &open(&bytes).expect("a PDF")).expect("split");
    (marks, Document::load_mem(&plain).expect("lopdf reads it"))
}

fn ids(marks: &[Annot]) -> Vec<(u32, &str)> {
    marks.iter().map(|m| (m.page, m.id.as_str())).collect()
}

/// The annotation references in the list of page `number` (from 1).
fn entries(doc: &Document, number: u32) -> Vec<Object> {
    annots_of(doc, doc.get_pages()[&number]).1
}

fn annotation(doc: &Document, entry: &Object) -> Dictionary {
    let (_, object) = doc.dereference(entry).expect("an annotation");
    object.as_dict().expect("a dictionary").clone()
}

/// Changes the first annotation of page 1, as another program would.
fn change_first(path: &Path, change: impl FnOnce(&mut Dictionary)) {
    let mut doc = Document::load(path).expect("reads");
    let id = entries(&doc, 1)[0].as_reference().expect("an object");
    change(doc.get_dictionary_mut(id).expect("the annotation"));
    doc.save(path).expect("another program's save");
}

#[test]
fn a_damaged_index_of_objects_refuses_the_save_and_leaves_the_file() {
    let (_dir, path) = saved(&[]);
    let whole = fs::read(&path).expect("reads");
    let find = |needle: &[u8]| {
        (0..whole.len())
            .rev()
            .find(|i| whole[*i..].starts_with(needle))
            .expect("there")
    };
    let mut wrong_offset = whole[..find(b"startxref")].to_vec();
    wrong_offset.extend_from_slice(b"startxref\n99\n%%EOF\n");
    // The end of the index itself is gone.
    let cut_off = whole[..find(b"startxref") - 20].to_vec();
    let header = 1 + whole.iter().position(|b| *b == b'\n').expect("a first line");
    let shifted = [&whole[..header], b"% one more line\n", &whole[header..]].concat();
    for (what, bytes) in [("offset", wrong_offset), ("cut", cut_off), ("shifted", shifted)] {
        fs::write(&path, &bytes).expect("written");
        let refused = save(&path, &path, &[square("a", 0, 100.0)], &[], None);
        assert!(
            refused.as_ref().is_err_and(|e| e.contains("damaged")),
            "{what}: {refused:?}"
        );
        assert_eq!(fs::read(&path).expect("reads"), bytes, "{what}: left as it was");
    }
}

/// Readers accept bytes before `%PDF-` and count the offsets from the header. An update counts them from the start of the
/// file, so the first save would leave an index that no longer fits and every later save would be refused.
#[test]
fn bytes_before_the_header_refuse_the_save_and_leave_the_file() {
    let (_dir, path) = saved(&[]);
    for junk in [&b"junk\n"[..], &[b' '; 900]] {
        let (_dir, path) = saved(&[]);
        let bytes = [junk, &fs::read(&path).expect("reads")].concat();
        fs::write(&path, &bytes).expect("written");
        let refused = save(&path, &path, &[square("a", 0, 100.0)], &[], None);
        assert!(refused.as_ref().is_err_and(|e| e.contains("damaged")), "{refused:?}");
        assert_eq!(fs::read(&path).expect("reads"), bytes, "left as it was");
    }
    // Without them the same file takes a mark, and then another.
    save(&path, &path, &[square("a", 0, 100.0)], &[], None).expect("saved");
    save(&path, &path, &[square("a", 0, 100.0), square("b", 0, 300.0)], &[], None).expect("saved again");
}

/// A second page that is a copy of the first, its annotation copied under the same name (`copy`), or shared.
fn add_page(path: &Path, copy: bool) {
    let mut doc = Document::load(path).expect("reads");
    let first = doc.get_pages()[&1];
    let mut list = entries(&doc, 1);
    if copy {
        let again = annotation(&doc, &list[0]);
        list[0] = Object::Reference(doc.add_object(again));
    }
    let mut leaf = doc.get_dictionary(first).expect("the page").clone();
    leaf.set("Annots", list);
    let pages = leaf.get(b"Parent").and_then(Object::as_reference).expect("the tree");
    let second = doc.add_object(leaf);
    let tree = doc.get_dictionary_mut(pages).expect("the tree");
    tree.set("Kids", vec![Object::Reference(first), Object::Reference(second)]);
    tree.set("Count", 2);
    doc.save(path).expect("another program's save");
}

#[test]
fn a_copied_page_keeps_the_marks_of_both_pages() {
    for copy in [true, false] {
        let (_dir, path) = saved(&[square("a", 0, 100.0)]);
        add_page(&path, copy);
        let (marks, _) = split_file(&path);
        assert_eq!(ids(&marks), [(0, "spidair-a"), (1, "spidair-a-2")], "copy: {copy}");

        // Moving the copy leaves the first where it is.
        let moved = [marks[0].clone(), marks[1].moved([10.0, 0.0])];
        assert_eq!(save(&path, &path, &moved, &[], None), Ok(2), "copy: {copy}");
        let (back, _) = split_file(&path);
        assert_eq!(ids(&back), ids(&moved));
        assert!(
            back[0].looks_like(&moved[0]) && back[1].looks_like(&moved[1]),
            "{back:?}"
        );

        // Deleting the first leaves the copy.
        assert_eq!(save(&path, &path, &back[1..], &[], None), Ok(1), "copy: {copy}");
        let (left, _) = split_file(&path);
        assert_eq!(ids(&left), [(1, "spidair-a-2")]);
    }
}

#[test]
fn a_name_that_is_twice_on_a_page_can_be_saved() {
    let (_dir, path) = saved(&[square("a", 0, 100.0)]);
    let mut doc = Document::load(&path).expect("reads");
    let mut list = entries(&doc, 1);
    let again = annotation(&doc, &list[0]);
    list.push(Object::Reference(doc.add_object(again)));
    let page = doc.get_pages()[&1];
    doc.get_dictionary_mut(page).expect("the page").set("Annots", list);
    doc.save(&path).expect("another program's save");
    let (marks, _) = split_file(&path);
    assert_eq!(ids(&marks), [(0, "spidair-a"), (0, "spidair-a-2")]);
    assert_eq!(save(&path, &path, &marks, &[], None), Ok(2));
    assert_eq!(split_file(&path).0.len(), 2);
}

#[test]
fn an_annotation_that_does_not_read_as_a_mark_stays_in_the_file_and_the_picture() {
    let (_dir, path) = saved(&[square("a", 0, 100.0), square("b", 0, 200.0)]);
    change_first(&path, |dict| dict.set("Subtype", "Polygon"));
    let (marks, plain) = split_file(&path);
    assert_eq!(ids(&marks), [(0, "spidair-b")]);
    let kinds = |doc: &Document| -> Vec<Vec<u8>> {
        entries(doc, 1)
            .iter()
            .map(|e| {
                let dict = annotation(doc, e);
                dict.get(b"Subtype").and_then(Object::as_name).expect("a kind").to_vec()
            })
            .collect()
    };
    assert_eq!(kinds(&plain), [b"Polygon".to_vec()], "the page's picture has it");
    save(&path, &path, &[marks[0].moved([5.0, 5.0])], &[], None).expect("saved");
    let doc = Document::load(&path).expect("reads");
    assert_eq!(kinds(&doc), [b"Polygon".to_vec(), b"Square".to_vec()]);
}

#[test]
fn a_moved_mark_keeps_its_flags_and_is_printed_and_not_hidden() {
    for (before, after) in [(132_i64, 132_i64), (2, 4)] {
        let (_dir, path) = saved(&[square("a", 0, 100.0)]);
        change_first(&path, |dict| dict.set("F", before));
        let moved = square("a", 0, 120.0);
        save(&path, &path, std::slice::from_ref(&moved), &[], None).expect("saved");
        let doc = Document::load(&path).expect("reads");
        let flags = annotation(&doc, &entries(&doc, 1)[0])
            .get(b"F")
            .and_then(Object::as_i64)
            .ok();
        assert_eq!(flags, Some(after));
    }
}

#[test]
fn the_differences_of_a_box_say_where_its_shape_is() {
    let (_dir, path) = saved(&[square("a", 0, 100.0)]);
    change_first(&path, |dict| dict.set("RD", reals([1.0, 2.0, 3.0, 4.0])));
    let (marks, _) = split_file(&path);
    // The box is half the line (1.5) wider than the shape on each side; /RD takes 1, 2, 3 and 4 from it.
    let Shape::Rect { rect } = marks[0].shape else {
        panic!("a rectangle: {marks:?}");
    };
    for (is, want) in rect.iter().zip([99.5, 100.5, 178.5, 147.5]) {
        assert!((is - want).abs() < 0.02, "{rect:?}");
    }
}

#[test]
fn another_programs_annotation_is_not_a_mark_of_this_one() {
    let (_dir, path) = saved(&[square("a", 0, 100.0)]);
    change_first(&path, |dict| dict.set("NM", text_string("someone-else")));
    let bytes = fs::read(&path).expect("reads");
    assert!(!has_marks(&open(&bytes).expect("a PDF")));
    let (marks, plain) = split_file(&path);
    assert!(marks.is_empty(), "{marks:?}");
    assert_eq!(entries(&plain, 1).len(), 1, "it stays in the page's picture");
}

#[test]
fn a_name_written_back_as_utf16_is_still_this_programs() {
    let (_dir, path) = saved(&[square("a", 0, 100.0)]);
    change_first(&path, |dict| {
        let mut name = vec![0xFE, 0xFF];
        name.extend("spidair-a".encode_utf16().flat_map(u16::to_be_bytes));
        dict.set("NM", Object::string_literal(name));
    });
    let bytes = fs::read(&path).expect("reads");
    assert!(has_marks(&open(&bytes).expect("a PDF")));
    assert_eq!(ids(&split_file(&path).0), [(0, "spidair-a")]);
}

#[test]
fn the_notes_of_a_page_are_below_each_other_and_only_written_ones_are_counted() {
    let (dir, path) = saved(&[]);
    let note = |page: u32| AnnotNote {
        page,
        text: "n".into(),
        author: None,
    };
    let out = dir.path().join("copy.pdf");
    assert_eq!(save(&path, &out, &[], &[note(0), note(1), note(0)], None), Ok(2));
    let doc = Document::load(&out).expect("reads");
    let boxes: Vec<Vec<f64>> = entries(&doc, 1)
        .iter()
        .map(|e| numbers(&doc, &annotation(&doc, e), b"Rect").expect("a box"))
        .collect();
    // 24 points a side, 36 from the top left corner of the letter page, the second under the first.
    assert_eq!(boxes, [[36.0, 732.0, 60.0, 756.0], [36.0, 704.0, 60.0, 728.0]]);
}

// Unix: a name has 255 bytes there; Windows limits the whole path as well.
#[cfg(unix)]
#[test]
fn a_pdf_with_a_name_as_long_as_a_name_can_be_is_saved() {
    let (dir, path) = saved(&[]);
    let long = dir.path().join(format!("{}.pdf", "a".repeat(250)));
    fs::rename(&path, &long).expect("renamed");
    assert_eq!(save(&long, &long, &[square("a", 0, 100.0)], &[], None), Ok(1));
}

#[cfg(unix)]
#[test]
fn a_copy_of_a_private_pdf_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, path) = saved(&[]);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("set");
    let out = dir.path().join("copy.pdf");
    save(&path, &out, &[square("a", 0, 100.0)], &[], None).expect("saved");
    assert_eq!(fs::metadata(&out).expect("there").permissions().mode() & 0o777, 0o600);
}

/// The agent's highlights go into the copy as notes with their author (pdf-agent); the operator's have none, as before.
#[test]
fn a_note_of_the_agent_names_its_author_in_the_copy() {
    let (dir, path) = saved(&[]);
    let note = |author: Option<&str>| AnnotNote {
        page: 0,
        text: "n".into(),
        author: author.map(str::to_owned),
    };
    let out = dir.path().join("copy.pdf");
    assert_eq!(
        save(&path, &out, &[], &[note(Some("spidair agent")), note(None)], None),
        Ok(2)
    );
    let doc = Document::load(&out).expect("reads");
    let authors: Vec<Option<String>> = entries(&doc, 1)
        .iter()
        .map(|e| {
            annotation(&doc, e)
                .get(b"T")
                .ok()
                .and_then(|t| decode_text_string(t).ok())
        })
        .collect();
    assert_eq!(authors, [Some("spidair agent".to_owned()), None]);
}
