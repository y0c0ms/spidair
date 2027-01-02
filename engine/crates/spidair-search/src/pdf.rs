//! PDF text for `fetch_content`: the text of each page, in order, with a marker per page. Parsing runs on the blocking
//! pool; a panic or a malformed file is a [`SearchError::Parse`], never a crash of the agent.

use std::fmt::Write as _;

use lopdf::Document;

use crate::SearchError;

const MAGIC: &[u8] = b"%PDF-";

/// Whether a body of this content type may be a PDF: by its type, or because a generic type says nothing about the
/// bytes (then the magic decides).
pub(crate) fn may_be_pdf(mime: &str) -> bool {
    mime == "application/pdf" || matches!(mime, "" | "application/octet-stream" | "binary/octet-stream")
}

/// Whether a response of type `mime` with this `body` is a PDF.
pub(crate) fn is_pdf(mime: &str, body: &[u8]) -> bool {
    mime == "application/pdf" || (may_be_pdf(mime) && body.starts_with(MAGIC))
}

/// The text of a PDF: `--- page N ---` before each page. A page whose text cannot be read is marked as such and the
/// rest is kept. A document with no text at all (scanned or image-only) is an error.
pub(crate) async fn extract_text(body: Vec<u8>) -> Result<String, SearchError> {
    tokio::task::spawn_blocking(move || text_of(&body))
        .await
        .map_err(|e| SearchError::Parse(format!("PDF text extraction failed: {e}")))?
}

fn text_of(body: &[u8]) -> Result<String, SearchError> {
    let doc = Document::load_mem(body).map_err(|e| SearchError::Parse(format!("not a readable PDF: {e}")))?;
    let mut out = String::new();
    let mut any_text = false;
    for number in doc.get_pages().into_keys() {
        let _ = write!(out, "\n\n--- page {number} ---\n");
        match doc.extract_text(&[number]) {
            Ok(text) => {
                let text = text.trim();
                any_text |= !text.is_empty();
                out.push_str(text);
            }
            Err(e) => {
                let _ = write!(out, "[text of this page could not be read: {e}]");
            }
        }
    }
    if !any_text {
        return Err(SearchError::Parse(
            "PDF has no extractable text: it is scanned or image-only, and this engine does not OCR it; \
             find a text version of the document or ask the user to paste the passage"
                .to_owned(),
        ));
    }
    Ok(out.trim_start().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &[u8] = include_bytes!("../tests/fixtures/hello.pdf");

    #[test]
    fn sniffing_follows_the_type_and_the_magic() {
        assert!(is_pdf("application/pdf", b"anything"));
        assert!(is_pdf("application/octet-stream", b"%PDF-1.4 rest"));
        assert!(is_pdf("", b"%PDF-1.7"));
        assert!(!is_pdf("application/octet-stream", b"PK\x03\x04"));
        assert!(!is_pdf("text/plain", b"%PDF-1.4"));
        assert!(!may_be_pdf("image/png"));
    }

    #[tokio::test]
    async fn fixture_text_has_a_page_marker_and_the_known_string() {
        let text = extract_text(HELLO.to_vec()).await.unwrap();
        assert_eq!(text, "--- page 1 ---\nHello from the spidair PDF fixture");
    }

    #[tokio::test]
    async fn malformed_input_is_a_parse_error_not_a_panic() {
        for body in [
            b"%PDF-1.4\n".as_slice(),
            b"%PDF-1.4\n1 0 obj << /Type /Pages /Kids [ 9 0 R".as_slice(),
            &HELLO[..HELLO.len() / 2],
            b"\x00\xff garbage".as_slice(),
        ] {
            let err = extract_text(body.to_vec()).await.unwrap_err();
            assert!(matches!(err, SearchError::Parse(_)), "{err}");
        }
    }

    #[tokio::test]
    async fn a_pdf_without_text_is_refused() {
        let doc = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n";
        let err = extract_text(doc.to_vec()).await.unwrap_err();
        assert!(err.to_string().contains("no extractable text"), "{err}");
        assert!(err.to_string().contains("does not OCR it"), "{err}");
    }
}
