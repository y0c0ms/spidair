//! The JSON-lines protocol between the `pdf` extension and the `spidair-pdf` helper. The extension writes one request per
//! line to the helper's stdin; the helper answers each one, in order, with one reply line on its stdout.
//!
//! Pages are numbered from 0. A render takes a window of the page: `scale` pixels per point, and the `x`, `y`, `w`, `h`
//! rectangle of that scaled page in pixels (so the extension asks for the visible columns only). Ink is in page points
//! from the page's top-left corner; the helper draws it into the window.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The most pixels one render may produce (`w * h`): a bigger window is refused before it is drawn.
pub const MAX_PIXELS: u64 = 12_000_000;
/// The widest or tallest side of one render, in pixels.
pub const MAX_SIDE: u32 = 8_000;

/// One request. `id` is echoed in the reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    /// The request number, echoed in the reply.
    pub id: u64,
    /// What to do.
    #[serde(flatten)]
    pub request: Request,
}

/// What a request asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The page count and every page's size in points.
    Info {
        /// The PDF file.
        path: PathBuf,
    },
    /// A window of one page, as a PNG, with the ink of that page drawn on it.
    Render {
        /// The PDF file.
        path: PathBuf,
        /// The page, from 0.
        page: u32,
        /// Pixels per point.
        scale: f32,
        /// The window's left edge, in pixels of the scaled page.
        x: u32,
        /// The window's top edge, in pixels of the scaled page.
        y: u32,
        /// The window's width in pixels.
        w: u32,
        /// The window's height in pixels.
        h: u32,
        /// The pen strokes of this page, drawn over the page (none for a plain render).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ink: Vec<InkStroke>,
        /// The highlighted boxes of this page (page points, `[x0, top, x1, bottom]`), laid over it in translucent yellow.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        marks: Vec<[f32; 4]>,
    },
    /// The text of one page.
    Text {
        /// The PDF file.
        path: PathBuf,
        /// The page, from 0.
        page: u32,
    },
    /// Writes a copy of the PDF to `out` with the ink as Ink annotations and the notes as Text annotations.
    Export {
        /// The PDF file.
        path: PathBuf,
        /// Where the copy goes.
        out: PathBuf,
        /// Every pen stroke of the document (each names its page).
        strokes: Vec<InkStroke>,
        /// The notes, one Text annotation each on its page.
        notes: Vec<AnnotNote>,
    },
}

/// One pen stroke: the page it is on (from 0), its points in page points from the top-left corner, its colour, and its
/// width in page points.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InkStroke {
    /// The page, from 0.
    pub page: u32,
    /// The points, `[x, y]` in page points from the top-left corner.
    pub points: Vec<[f32; 2]>,
    /// The colour, `[r, g, b]`.
    pub color: [u8; 3],
    /// The width in page points.
    pub width: f32,
}

/// A note for the export: a Text annotation on `page` (from 0) with `text`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotNote {
    /// The page, from 0.
    pub page: u32,
    /// The annotation's contents.
    pub text: String,
}

/// One text line of a page: its text, and its box in page points from the top-left corner (`[x0, top, x1, bottom]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextLine {
    /// The line's text, words separated by single spaces.
    pub text: String,
    /// The box: left, top, right and bottom in page points.
    pub bbox: [f32; 4],
}

/// A page's size in points (1/72 inch).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageSize {
    /// Width in points.
    pub w: f32,
    /// Height in points.
    pub h: f32,
}

/// One reply. Only the fields of the request's op are set, and only when `ok` is true; a failed request has `error`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    /// The request number this answers.
    pub id: u64,
    /// Whether the request succeeded.
    pub ok: bool,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `info`: every page's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<PageSize>>,
    /// `render`: the PNG's width and height in pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    /// `render`: the PNG, base64 (standard alphabet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    /// `text`: the page's text. `export`: how many annotations were written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// `text`: the page's lines with their boxes, in reading order. Absent when the helper could not read the boxes (the
    /// text above is still there); a helper that predates the boxes does not send the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<TextLine>>,
}

impl Reply {
    /// A failed reply for request `id`.
    #[must_use]
    pub fn failed(id: u64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(error.into()),
            ..Self::default()
        }
    }
}

/// Parses one request line. The error text names what is wrong with the line (it is sent back as the reply).
pub fn parse_request(line: &str) -> Result<Envelope, String> {
    serde_json::from_str(line).map_err(|e| format!("bad request: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_render_request_reads_its_window_from_one_json_line() {
        let line = r#"{"id":7,"op":"render","path":"/t/a.pdf","page":2,"scale":1.5,"x":0,"y":10,"w":300,"h":400}"#;
        let env = parse_request(line).expect("a valid render request");
        assert_eq!(env.id, 7);
        assert_eq!(
            env.request,
            Request::Render {
                path: PathBuf::from("/t/a.pdf"),
                page: 2,
                scale: 1.5,
                x: 0,
                y: 10,
                w: 300,
                h: 400,
                ink: Vec::new(),
                marks: Vec::new(),
            }
        );
    }

    #[test]
    fn an_export_request_carries_its_strokes_and_notes() {
        let line = r#"{"id":9,"op":"export","path":"/t/a.pdf","out":"/t/a.annotated.pdf","strokes":[{"page":0,"points":[[1.0,2.0],[3.0,4.0]],"color":[221,51,51],"width":2.0}],"notes":[{"page":1,"text":"n"}]}"#;
        let env = parse_request(line).expect("a valid export request");
        let Request::Export { strokes, notes, .. } = env.request else {
            panic!("an export request")
        };
        assert_eq!(strokes[0].color, [221, 51, 51]);
        assert_eq!(notes[0].page, 1);
    }

    #[test]
    fn an_unknown_op_is_a_parse_error_that_names_the_line() {
        let err = parse_request(r#"{"id":1,"op":"explode"}"#).expect_err("an unknown op is refused");
        assert!(err.starts_with("bad request:"), "{err}");
    }

    #[test]
    fn a_text_reply_without_lines_is_what_an_older_helper_sends() {
        // The extension reads an older helper's text reply: no `lines`, the text still there.
        let old: Reply = serde_json::from_str(r#"{"id":4,"ok":true,"text":"Hello"}"#).expect("an old text reply");
        assert_eq!(old.text.as_deref(), Some("Hello"));
        assert_eq!(old.lines, None, "the boxes are optional");
    }

    #[test]
    fn a_text_reply_carries_its_lines_with_their_boxes() {
        let line = TextLine {
            text: "Hello".into(),
            bbox: [72.0, 80.0, 126.0, 92.0],
        };
        let reply = Reply {
            id: 5,
            ok: true,
            text: Some("Hello".into()),
            lines: Some(vec![line.clone()]),
            ..Reply::default()
        };
        let back: Reply = serde_json::from_str(&serde_json::to_string(&reply).expect("serialises")).expect("parses");
        assert_eq!(back.lines, Some(vec![line]));
    }

    #[test]
    fn a_failed_reply_carries_only_the_id_and_the_error() {
        let reply = Reply::failed(3, "no such page");
        let text = serde_json::to_string(&reply).expect("a reply serialises");
        assert_eq!(text, r#"{"id":3,"ok":false,"error":"no such page"}"#);
    }
}
