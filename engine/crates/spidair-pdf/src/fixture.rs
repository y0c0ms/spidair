//! One-page PDFs for the tests: a US Letter page with the given content stream, Helvetica as /F1, written with lopdf.

use std::path::Path;

use lopdf::{Document, Object, Stream, dictionary};

/// Writes the fixture PDF to `path`: a page with "Hello" in Helvetica.
pub(crate) fn write_hello(path: &Path) -> Result<(), String> {
    write_pdf(path, b"BT /F1 24 Tf 72 700 Td (Hello) Tj ET")
}

/// Writes a one-page US Letter PDF to `path` whose content stream is `content`.
pub(crate) fn write_pdf(path: &Path, content: &[u8]) -> Result<(), String> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let leaf_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![leaf_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).map(|_| ()).map_err(|e| e.to_string())
}
