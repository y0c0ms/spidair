//! Page text with lopdf: the text the PDF's content streams show on one page.

use std::path::Path;

/// The text of page `index` (from 0) of the PDF at `path`. A page with no text gives an empty string.
pub fn page_text(path: &Path, index: u32) -> Result<String, String> {
    let doc = lopdf::Document::load(path).map_err(|e| format!("cannot read the PDF: {e}"))?;
    doc.extract_text(&[index + 1])
        .map_err(|e| format!("cannot read the text of page {}: {e}", index + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::write_hello;

    #[test]
    fn the_text_of_a_page_is_what_its_content_shows() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("hello.pdf");
        write_hello(&path).expect("the fixture is written");
        let text = page_text(&path, 0).expect("the page has text");
        assert!(text.contains("Hello"), "{text:?}");
    }

    #[test]
    fn a_page_past_the_end_is_an_error_with_its_number() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("hello.pdf");
        write_hello(&path).expect("the fixture is written");
        let err = page_text(&path, 5).expect_err("there is no page 6");
        assert!(err.contains("page 6"), "{err}");
    }
}
