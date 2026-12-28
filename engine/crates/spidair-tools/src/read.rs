//! The `read` tool (Pi's `read.js`): text files by line range with head truncation and a continue notice, images
//! as image blocks.

use std::io::Read;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_image::Fit;
use spidair_types::{
    BoxFuture, CancelToken, ConstrainedSampling, ContentBlock, Error, Result, StrictMode, Tool, ToolContext, ToolDef,
    ToolOutcome, ToolOutput,
};

use crate::escape::escape_control_chars;
use crate::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, Limits, Truncation, format_size, truncate_head};
use crate::{Body, check_cancel, encoding, finish, io_text, parse_args, path};

/// Reads files.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadTool;

#[derive(Deserialize)]
pub(crate) struct ReadArgs {
    path: String,
    offset: Option<f64>,
    limit: Option<f64>,
}

impl Tool for ReadTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "read".into(),
            description: format!(
                "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are \
                 sent as attachments. For text files, output is truncated to {DEFAULT_MAX_LINES} lines or {}KB \
                 (whichever is hit first). Use offset/limit for large files. When you need the full file, continue \
                 with offset until complete.",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path to the file to read (relative or absolute)"},
                    "offset": {"type": "number", "description": "Line number to start reading from (1-indexed)"},
                    "limit": {"type": "number", "description": "Maximum number of lines to read"},
                },
                "required": ["path"],
            }),
            constrained_sampling: Some(ConstrainedSampling::JsonSchema {
                strict: StrictMode::Prefer,
            }),
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            check_cancel(&ctx)?;
            let args = match parse_args::<ReadArgs>("read", &args) {
                Ok(args) => args,
                Err(out) => return Ok(ToolOutcome::Done(out)),
            };
            let cancel = ctx.cancel.clone();
            let run = tokio::task::spawn_blocking(move || read(&args, &ctx));
            match cancel.run_until_cancelled(run).await {
                Some(joined) => finish(escape_body(joined.map_err(|e| Error::Tool(e.to_string()))?)),
                None => Err(Error::Aborted),
            }
        })
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "offsets are clamped to >= 0 first"
)]
fn read(args: &ReadArgs, ctx: &ToolContext) -> Body {
    let abs = path::resolve_read_path(&args.path, &ctx.cwd);
    let mut file = match std::fs::File::open(&abs) {
        Ok(f) => f,
        Err(e) => return Ok(Err(io_text(&e, "access", &abs))),
    };
    let mut head = Vec::with_capacity(4100);
    if let Err(e) = (&mut file).take(4100).read_to_end(&mut head) {
        return Ok(Err(io_text(&e, "read", &abs)));
    }
    if let Some(mime) = image_mime(&head) {
        let bytes = std::fs::read(&abs).map_err(Error::Io)?;
        return Ok(Ok(image_output(mime, &bytes)));
    }
    let utf16 = encoding::utf16_of(&head);
    // A file with a NUL is no text in a code page.
    let page = !head.contains(&0);
    let file = std::io::Cursor::new(head).chain(file);
    let file: Box<dyn Read> = match utf16 {
        Some(kind) => Box::new(encoding::Decoded::new(file, kind)),
        None => Box::new(file),
    };
    // Offset is 1-indexed; 0 and missing mean the start.
    let start = args.offset.map_or(0, |o| (o.trunc() - 1.0).max(0.0) as usize);
    let limit = args.limit.map(|l| l.trunc().max(0.0) as usize);
    let sel = match select_lines(file, start, limit, page, &ctx.cancel) {
        Ok(sel) => sel,
        Err(Error::Io(e)) => return Ok(Err(io_text(&e, "read", &abs))),
        Err(e) => return Err(e),
    };
    if start >= sel.total_file_lines {
        let offset = args.offset.unwrap_or_default();
        return Ok(Err(format!(
            "Offset {offset} is beyond end of file ({} lines total)",
            sel.total_file_lines
        )));
    }
    let encoding = match utf16 {
        Some(kind) => Some(kind.name()),
        None => sel.in_code_page.then_some("Windows-1252"),
    };
    let mut out = text_output(&args.path, start, limit, sel);
    if let Some((name, ContentBlock::Text(text))) = encoding.zip(out.content.first_mut()) {
        text.text.push_str(&encoding::note(name));
    }
    Ok(Ok(out))
}

/// The read body with control characters shown as `\xNN`: a failure text too, as Node escapes every read text.
fn escape_body(body: Body) -> Body {
    body.map(|out| out.map(escape_output).map_err(|e| escape_control_chars(&e)))
}

/// Shows control characters as `\xNN` in the text the model sees: every text block, and the text in the truncation
/// details (the string form of the same output).
fn escape_output(mut out: ToolOutput) -> ToolOutput {
    for block in &mut out.content {
        if let Some(text) = block.as_text().map(escape_control_chars) {
            *block = ContentBlock::text(text);
        }
    }
    let details_text = out.details.as_mut().and_then(|d| d.pointer_mut("/truncation/content"));
    if let Some(text) = details_text.filter(|t| t.is_string()) {
        let escaped = escape_control_chars(text.as_str().unwrap_or_default());
        *text = Value::String(escaped);
    }
    out
}

fn text_output(path: &str, start: usize, limit: Option<usize>, sel: Selection) -> ToolOutput {
    let note = sel.endings.note();
    let mut out = shown_lines(path, start, limit, sel);
    if let Some((note, ContentBlock::Text(text))) = note.zip(out.content.first_mut()) {
        text.text.push_str(&note);
    }
    out
}

/// The selected lines and the notice of what is left out.
fn shown_lines(path: &str, start: usize, limit: Option<usize>, sel: Selection) -> ToolOutput {
    let Selection {
        total_file_lines: total,
        truncation: t,
        first_line_bytes,
        ..
    } = sel;
    let first = start + 1;
    let max = format_size(DEFAULT_MAX_BYTES);
    let text = if t.first_line_exceeds_limit {
        let size = format_size(first_line_bytes);
        format!(
            "[Line {first} is {size}, exceeds {max} limit. Use bash: sed -n '{first}p' {path} | head -c {DEFAULT_MAX_BYTES}]"
        )
    } else if t.truncated {
        let last = first + t.output_lines - 1;
        let why = if t.truncated_by == Some(crate::truncate::TruncatedBy::Lines) {
            String::new()
        } else {
            format!(" ({max} limit)")
        };
        format!(
            "{}\n\n[Showing lines {first}-{last} of {total}{why}. Use offset={} to continue.]",
            t.content,
            last + 1
        )
    } else {
        let shown_end = limit.map(|l| start.saturating_add(l).min(total));
        return match shown_end {
            Some(end) if end < total => ToolOutput::text(format!(
                "{}\n\n[{} more lines in file. Use offset={} to continue.]",
                t.content,
                total - end,
                end + 1
            )),
            _ => ToolOutput::text(t.content),
        };
    };
    ToolOutput::text(text).with_details(json!({ "truncation": t }))
}

/// The read result for an image: a text note and the image block, scaled to the attach limits when it is over them (the
/// note then gives the sizes), or the note alone when it cannot be sent.
fn image_output(mime: &str, bytes: &[u8]) -> ToolOutput {
    if mime == "image/bmp" {
        return ToolOutput::text(format!(
            "Read image file [{mime}]\n[Image omitted: could not be converted to a supported inline image format.]"
        ));
    }
    let (note, data, mime) = match spidair_image::fit(bytes, spidair_image::ATTACH) {
        Fit::Unchanged => (mime.to_owned(), spidair_image::to_base64(bytes), mime.to_owned()),
        Fit::Scaled(scaled) => (
            scaled.label(),
            spidair_image::to_base64(&scaled.bytes),
            scaled.kind.mime().to_owned(),
        ),
        Fit::Unscalable => {
            return ToolOutput::text(format!(
                "Read image file [{mime}]\n[Image omitted: could not be resized below the inline image size limit.]"
            ));
        }
    };
    ToolOutput {
        content: vec![
            ContentBlock::text(format!("Read image file [{note}]")),
            ContentBlock::image(data, mime),
        ],
        ..ToolOutput::default()
    }
}

/// The image type of a file from its first bytes (Pi's `detectSupportedImageMimeType`).
fn image_mime(b: &[u8]) -> Option<&'static str> {
    let at = |off: usize, s: &[u8]| b.get(off..off + s.len()) == Some(s);
    if at(0, &[0xff, 0xd8, 0xff]) {
        return (b.get(3) != Some(&0xf7)).then_some("image/jpeg");
    }
    if at(0, b"\x89PNG\r\n\x1a\n") {
        return (be32(b, 8) == 13 && at(12, b"IHDR") && !animated_png(b)).then_some("image/png");
    }
    if at(0, b"GIF87a") || at(0, b"GIF89a") {
        return Some("image/gif");
    }
    if at(0, b"RIFF") && at(8, b"WEBP") {
        return Some("image/webp");
    }
    (at(0, b"BM") && is_bmp(b)).then_some("image/bmp")
}

fn be32(b: &[u8], off: usize) -> u32 {
    b.get(off..off + 4)
        .map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn le(b: &[u8], off: usize, n: usize) -> u32 {
    (0..n)
        .map(|i| u32::from(b.get(off + i).copied().unwrap_or(0)) << (8 * i))
        .sum()
}

fn animated_png(b: &[u8]) -> bool {
    let mut off = 8;
    while off + 8 <= b.len() {
        match &b[off + 4..off + 8] {
            b"acTL" => return true,
            b"IDAT" => return false,
            _ => {}
        }
        let next = off + 12 + be32(b, off) as usize;
        if next > b.len() {
            return false;
        }
        off = next;
    }
    false
}

fn is_bmp(b: &[u8]) -> bool {
    if b.len() < 26 {
        return false;
    }
    let (size, pixels, dib) = (le(b, 2, 4), le(b, 10, 4), le(b, 14, 4));
    if (size != 0 && size < 26) || pixels < 14 + dib || (size != 0 && pixels >= size) {
        return false;
    }
    let (planes, bpp) = match dib {
        12 => (le(b, 22, 2), le(b, 24, 2)),
        40..=124 if b.len() >= 30 => (le(b, 26, 2), le(b, 28, 2)),
        _ => return false,
    };
    planes == 1 && [1, 4, 8, 16, 24, 32].contains(&bpp)
}

/// The selected lines of a file, read in chunks so memory does not grow with the file.
struct Selection {
    /// Lines in the whole file (`split("\n").length`).
    total_file_lines: usize,
    /// Head truncation of the selected lines, with totals of the whole selection.
    truncation: Truncation,
    /// Bytes of the first selected line.
    first_line_bytes: usize,
    endings: Endings,
    /// A selected line is not UTF-8 and was read as Windows-1252.
    in_code_page: bool,
}

/// How the lines of the whole file end.
#[derive(Debug, Default, Clone, Copy)]
struct Endings {
    crlf: usize,
    lf: usize,
}

impl Endings {
    /// The CR of a CRLF is not shown, so a file that has both kinds says it: text in it cannot be told apart by its lines.
    fn note(self) -> Option<String> {
        let Self { crlf, lf } = self;
        (crlf > 0 && lf > 0).then(|| {
            format!("\n\n[Mixed line endings: CRLF on {crlf} lines, LF on {lf}. `edit` keeps those of each line.]")
        })
    }
}

/// Line selection state: only lines truncation can show are stored; the rest are counted.
#[derive(Default)]
struct Selector {
    stored: Vec<String>,
    stored_bytes: usize,
    storing_done: bool,
    current: Vec<u8>,
    current_bytes: usize,
    current_has_text: bool,
    selected_lines: usize,
    selected_bytes: usize,
    first_line_bytes: usize,
    last_line_empty: bool,
    page: CodePage,
}

/// Whether lines that are not UTF-8 are read as Windows-1252.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CodePage {
    /// The file is no text: they are not.
    #[default]
    Never,
    /// They would be; every line so far is UTF-8.
    Allowed,
    /// One was.
    Used,
}

impl Selector {
    fn append(&mut self, piece: &[u8]) {
        self.current_has_text = true;
        // A line over the byte cap is never shown: never store all of a huge line.
        if !self.storing_done && self.current.len() <= DEFAULT_MAX_BYTES {
            self.current.extend_from_slice(piece);
        }
        self.current_bytes += piece.len();
    }

    /// The line is complete. `crlf`: a CRLF ended it, and its CR, which is the last byte so far, belongs to the end.
    fn finish_line(&mut self, crlf: bool) {
        if crlf {
            self.current_bytes -= 1;
            self.current_has_text = self.current_bytes > 0;
            // A line over the cap is not stored to its end; it is not shown either.
            if self.current.last() == Some(&b'\r') {
                self.current.pop();
            }
        }
        if !self.storing_done {
            if self.selected_lines == 0 {
                self.first_line_bytes = self.current_bytes;
            }
            // Storing goes one line past the caps so truncation decides as for the full text.
            let past = self.stored.len() > DEFAULT_MAX_LINES || self.stored_bytes > DEFAULT_MAX_BYTES;
            // Of a line that was not stored to its end the last character may be cut.
            let whole = self.current.len() == self.current_bytes;
            let read = (self.page != CodePage::Never && whole)
                .then(|| encoding::from_code_page(&self.current))
                .flatten();
            if read.is_some() {
                self.page = CodePage::Used;
            }
            let text = read.unwrap_or_else(|| String::from_utf8_lossy(&self.current).into_owned());
            self.stored_bytes += text.len() + usize::from(!self.stored.is_empty());
            self.stored.push(text);
            self.storing_done = past;
        }
        self.selected_bytes += self.current_bytes;
        self.selected_lines += 1;
        self.last_line_empty = !self.current_has_text;
        self.current.clear();
        self.current_bytes = 0;
        self.current_has_text = false;
    }
}

/// `page`: lines that are not UTF-8 are read as Windows-1252.
fn select_lines(
    mut file: impl Read,
    start: usize,
    limit: Option<usize>,
    page: bool,
    cancel: &CancelToken,
) -> Result<Selection> {
    let end = limit.map_or(usize::MAX, |l| start.saturating_add(l));
    let mut sel = Selector {
        page: if page { CodePage::Allowed } else { CodePage::Never },
        ..Selector::default()
    };
    let mut line = 0;
    let mut endings = Endings::default();
    // The last byte of the read before: the CR and the LF of a pair may come in two.
    let mut before = 0;
    let mut buf = vec![0; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Aborted);
        }
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        let mut pos = 0;
        while pos < n {
            let selected = line >= start && line < end;
            let newline = buf[pos..n].iter().position(|&b| b == b'\n').map(|i| pos + i);
            let seg_end = newline.unwrap_or(n);
            if selected && seg_end > pos {
                sel.append(&buf[pos..seg_end]);
            }
            let Some(nl) = newline else { break };
            let crlf = nl.checked_sub(1).map_or(before, |i| buf[i]) == b'\r';
            if crlf {
                endings.crlf += 1;
            } else {
                endings.lf += 1;
            }
            if selected {
                sel.finish_line(crlf);
            }
            line += 1;
            pos = nl + 1;
        }
        before = buf[n - 1];
    }
    if line >= start && line < end {
        sel.finish_line(false);
    }
    let selected_bytes = sel.selected_bytes + sel.selected_lines.saturating_sub(1);
    let truncation = Truncation {
        total_lines: if selected_bytes == 0 {
            0
        } else {
            sel.selected_lines - usize::from(sel.last_line_empty)
        },
        total_bytes: selected_bytes,
        ..truncate_head(&sel.stored.join("\n"), Limits::default())
    };
    Ok(Selection {
        total_file_lines: line + 1,
        truncation,
        first_line_bytes: sel.first_line_bytes,
        endings,
        in_code_page: sel.page == CodePage::Used,
    })
}

#[cfg(test)]
mod tests {
    use base64::Engine;

    use super::*;

    fn ctx(dir: &std::path::Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_path_buf(),
            ..ToolContext::default()
        }
    }

    async fn run(dir: &std::path::Path, args: Value) -> ToolOutput {
        match ReadTool.execute("c".into(), args, ctx(dir)).await.unwrap() {
            ToolOutcome::Done(out) => out,
            ToolOutcome::Pending(_) => panic!("pending"),
        }
    }

    fn text(out: &ToolOutput) -> &str {
        out.content[0].as_text().unwrap()
    }

    fn numbered(n: usize) -> String {
        format!(
            "{}\n",
            (1..=n).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n")
        )
    }

    #[tokio::test]
    async fn whole_file_and_ranges() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), numbered(10)).unwrap();
        let out = run(dir.path(), json!({"path": "a.txt"})).await;
        assert_eq!(text(&out), numbered(10));
        assert!(out.details.is_none());
        let out = run(dir.path(), json!({"path": "a.txt", "offset": 3, "limit": 2})).await;
        assert_eq!(
            text(&out),
            "line 3\nline 4\n\n[7 more lines in file. Use offset=5 to continue.]"
        );
        let out = run(dir.path(), json!({"path": "@a.txt", "offset": 10})).await;
        assert_eq!(text(&out), "line 10\n");
        let out = run(dir.path(), json!({"path": "a.txt", "offset": 11})).await;
        assert_eq!(text(&out), "");
        let out = run(dir.path(), json!({"path": "a.txt", "offset": 12})).await;
        assert!(out.is_error);
        assert_eq!(text(&out), "Offset 12 is beyond end of file (11 lines total)");
        let out = run(dir.path(), json!({"path": "a.txt", "limit": 0})).await;
        assert_eq!(text(&out), "\n\n[11 more lines in file. Use offset=1 to continue.]");
        let out = run(dir.path(), json!({"path": "missing.txt"})).await;
        let want = format!(
            "ENOENT: no such file or directory, access '{}'",
            dir.path().join("missing.txt").display()
        );
        assert_eq!((text(&out), out.is_error), (want.as_str(), true));
        let out = run(dir.path(), json!({"path": 3})).await;
        assert!(text(&out).starts_with("Validation failed for tool \"read\""));
    }

    #[tokio::test]
    async fn null_optional_arguments_mean_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), numbered(10)).unwrap();
        let omitted = run(dir.path(), json!({"path": "a.txt"})).await;
        let nulls = run(dir.path(), json!({"path": "a.txt", "offset": null, "limit": null})).await;
        assert_eq!((text(&nulls), nulls.is_error), (text(&omitted), omitted.is_error));
        let out = run(dir.path(), json!({"path": null})).await;
        assert!(out.is_error);
        assert!(text(&out).starts_with("Validation failed for tool \"read\""));
    }

    #[tokio::test]
    async fn the_cr_of_a_crlf_is_not_shown_and_the_bom_is() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("w.txt"), "\u{feff}a\r\nb\r\n").unwrap();
        let out = run(dir.path(), json!({"path": "w.txt"})).await;
        assert_eq!(text(&out), "\u{feff}a\nb\n");
    }

    #[tokio::test]
    async fn a_file_in_another_encoding_is_read_and_named() {
        let dir = tempfile::tempdir().unwrap();
        let read = async |bytes: &[u8], args: Value| {
            std::fs::write(dir.path().join("f"), bytes).unwrap();
            let mut all = json!({"path": "f"});
            all.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
            text(&run(dir.path(), all).await).to_owned()
        };
        let note = |name: &str| {
            format!(
                "\n\n[The file is {name}, not UTF-8. edit does not change it and write would make it UTF-8: use bash to keep the encoding.]"
            )
        };
        // What `>` of Windows PowerShell 5.1 writes.
        let utf16: Vec<u8> = "\u{feff}olá €\r\nb\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            read(&utf16, json!({})).await,
            format!("olá €\nb\n{}", note("UTF-16 LE"))
        );
        let more = "\n\n[1 more lines in file. Use offset=3 to continue.]";
        let second = read(&utf16, json!({"offset": 2, "limit": 1})).await;
        assert_eq!(second, format!("b{more}{}", note("UTF-16 LE")));
        // A CSV of Excel. It is said where such a line is shown.
        let csv = b"nome;valor\r\na\xe7\xe3o;10 \x80\r\n";
        let shown = read(csv, json!({})).await;
        assert_eq!(shown, format!("nome;valor\nação;10 €\n{}", note("Windows-1252")));
        assert!(!read(csv, json!({"limit": 1})).await.contains("Windows-1252"));
        // No text: a NUL.
        assert_eq!(read(b"x\0\xff\n", json!({})).await, "x\\x00\u{fffd}\n");
        // A line too long to show is cut in a character, which makes it no Windows-1252.
        let long = read("é".repeat(100_000).as_bytes(), json!({})).await;
        assert!(long.starts_with("[Line 1 is") && !long.contains("Windows"), "{long}");
    }

    /// Only the CR of a pair is a line end. The two halves of one may come in two reads: the first read is of 4100 bytes.
    #[tokio::test]
    async fn a_cr_that_ends_no_line_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let read = async |raw: &str, args: Value| {
            std::fs::write(dir.path().join("f"), raw).unwrap();
            let mut all = json!({"path": "f"});
            all.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
            text(&run(dir.path(), all).await).to_owned()
        };
        assert_eq!(
            read("50%\r100%\r\nx\r\r\ny\r", json!({})).await,
            "50%\\x0d100%\nx\\x0d\ny\\x0d"
        );
        let long = "a".repeat(4099);
        assert_eq!(
            read(&format!("{long}\r\nb\r\n"), json!({})).await,
            format!("{long}\nb\n")
        );
        // An empty line is one in both kinds of files.
        for end in ["\n", "\r\n"] {
            let raw = ["a", "", "b", ""].join(end);
            let more = "\n\n[2 more lines in file. Use offset=3 to continue.]";
            assert_eq!(read(&raw, json!({"limit": 2})).await, format!("a\n{more}"));
        }
    }

    #[tokio::test]
    async fn the_size_of_a_crlf_file_is_that_of_the_text_shown() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("w.txt"), "é\r\n".repeat(2500)).unwrap();
        let details = run(dir.path(), json!({"path": "w.txt"})).await.details.unwrap();
        assert_eq!(details["truncation"]["totalBytes"], 2500 * 3);
        assert_eq!(details["truncation"]["totalLines"], 2500);
        // A line just within the limit, and one that is over it by a byte.
        for (len, shown) in [(DEFAULT_MAX_BYTES, true), (DEFAULT_MAX_BYTES + 1, false)] {
            std::fs::write(dir.path().join("w.txt"), format!("{}\r\n", "x".repeat(len))).unwrap();
            let out = run(dir.path(), json!({"path": "w.txt", "limit": 1})).await;
            assert_eq!(text(&out).starts_with("xxx"), shown, "{len}");
            assert!(!text(&out).contains("x0d"), "{len}");
        }
    }

    /// The totals of a part of a file do not depend on its line ends: an empty last line is not counted.
    #[tokio::test]
    async fn the_totals_are_those_of_a_file_with_lf() {
        let dir = tempfile::tempdir().unwrap();
        let totals = async |last: &str, end: &str| {
            let mut lines = vec!["line"; 2100];
            lines.extend([last, "after"]);
            std::fs::write(dir.path().join("f"), lines.join(end)).unwrap();
            let out = run(dir.path(), json!({"path": "f", "limit": 2101})).await;
            out.details.unwrap()["truncation"].clone()
        };
        for (last, counted) in [("", 2100), ("text", 2101)] {
            let lf = totals(last, "\n").await;
            assert_eq!(lf["totalLines"], counted);
            assert_eq!(totals(last, "\r\n").await, lf, "{last:?}");
        }
    }

    #[tokio::test]
    async fn mixed_line_endings_are_said_in_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let note = "\n\n[Mixed line endings: CRLF on 2 lines, LF on 1. `edit` keeps those of each line.]";
        std::fs::write(dir.path().join("m.txt"), "a\r\nb\nc\r\nd").unwrap();
        let out = run(dir.path(), json!({"path": "m.txt"})).await;
        assert_eq!(text(&out), format!("a\nb\nc\nd{note}"));
        // The whole file counts, not only the lines shown.
        let out = run(dir.path(), json!({"path": "m.txt", "limit": 1})).await;
        let more = "\n\n[3 more lines in file. Use offset=2 to continue.]";
        assert_eq!(text(&out), format!("a{more}{note}"));
    }

    #[tokio::test]
    async fn truncation_notices() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("long.txt"), numbered(2500)).unwrap();
        let out = run(dir.path(), json!({"path": "long.txt"})).await;
        assert!(text(&out).ends_with("line 2000\n\n[Showing lines 1-2000 of 2501. Use offset=2001 to continue.]"));
        let details = out.details.unwrap();
        assert_eq!(details["truncation"]["totalLines"], 2500);
        assert_eq!(details["truncation"]["truncatedBy"], "lines");
        let out = run(dir.path(), json!({"path": "long.txt", "offset": 2001})).await;
        assert!(text(&out).starts_with("line 2001\n") && out.details.is_none());

        let wide = format!(
            "{}\n",
            (0..100)
                .map(|i| format!("{i:03}{}", "x".repeat(1000)))
                .collect::<Vec<_>>()
                .join("\n")
        );
        std::fs::write(dir.path().join("wide.txt"), wide).unwrap();
        let out = run(dir.path(), json!({"path": "wide.txt", "offset": 2})).await;
        assert!(text(&out).ends_with("\n\n[Showing lines 2-51 of 101 (50.0KB limit). Use offset=52 to continue.]"));

        std::fs::write(dir.path().join("one.txt"), "y".repeat(200_000)).unwrap();
        let out = run(dir.path(), json!({"path": "one.txt"})).await;
        assert_eq!(
            text(&out),
            "[Line 1 is 195.3KB, exceeds 50.0KB limit. Use bash: sed -n '1p' one.txt | head -c 51200]"
        );
        assert_eq!(out.details.unwrap()["truncation"]["firstLineExceedsLimit"], true);
    }

    #[tokio::test]
    async fn images() {
        let dir = tempfile::tempdir().unwrap();
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0; 17]);
        png.extend_from_slice(b"\0\0\0\0IDAT");
        std::fs::write(dir.path().join("p.png"), &png).unwrap();
        let out = run(dir.path(), json!({"path": "p.png"})).await;
        assert_eq!(text(&out), "Read image file [image/png]");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        assert_eq!(out.content[1], ContentBlock::image(b64, "image/png"));
        let mut bmp = vec![0u8; 40];
        bmp[..2].copy_from_slice(b"BM");
        bmp[10] = 54;
        bmp[14] = 40;
        bmp[26] = 1;
        bmp[28] = 24;
        std::fs::write(dir.path().join("b.bmp"), &bmp).unwrap();
        let out = run(dir.path(), json!({"path": "b.bmp"})).await;
        assert!(text(&out).starts_with("Read image file [image/bmp]\n[Image omitted: could not be converted"));
        assert_eq!(out.content.len(), 1);
        let big = image_output("image/gif", &vec![0; spidair_image::ATTACH_MAX_BASE64]);
        assert!(text(&big).ends_with("below the inline image size limit.]"));
    }

    #[tokio::test]
    async fn an_image_over_the_attach_limit_is_read_scaled_and_the_note_gives_both_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut wide = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(3000, 1000, image::Rgb([200, 80, 40])))
            .write_to(&mut std::io::Cursor::new(&mut wide), image::ImageFormat::Png)
            .unwrap();
        std::fs::write(dir.path().join("wide.png"), &wide).unwrap();
        let out = run(dir.path(), json!({"path": "wide.png"})).await;
        assert_eq!(
            text(&out),
            format!(
                "Read image file [image/png, {} KB, scaled 3000x1000 → 2000x667]",
                wide.len().div_ceil(1024)
            )
        );
        let ContentBlock::Image(image) = &out.content[1] else {
            panic!("the image block follows the note")
        };
        let bytes = spidair_image::from_base64(&image.data).unwrap();
        assert_eq!(spidair_image::dimensions(&bytes), Some((2000, 667)));
    }

    #[test]
    fn sniffing() {
        assert_eq!(image_mime(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(image_mime(b"\xff\xd8\xff\xf7"), None);
        assert_eq!(image_mime(b"GIF89a.."), Some("image/gif"));
        assert_eq!(image_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(image_mime(b"BM"), None);
        assert_eq!(image_mime(b"plain text"), None);
        let mut apng = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        apng.extend_from_slice(&[0; 17]);
        apng.extend_from_slice(b"\0\0\0\x08acTL");
        assert_eq!(image_mime(&apng), None);
        let mut bmp = vec![0u8; 30];
        bmp[..2].copy_from_slice(b"BM");
        bmp[10] = 26;
        bmp[14] = 12;
        bmp[22] = 1;
        bmp[24] = 8;
        assert_eq!(image_mime(&bmp), Some("image/bmp"));
        bmp[24] = 7;
        assert_eq!(image_mime(&bmp), None);
        bmp[2] = 20;
        assert_eq!(image_mime(&bmp), None);
    }

    #[test]
    fn selection_counts_and_cancel() {
        let cancel = CancelToken::new();
        let sel = select_lines("a\nb\n".as_bytes(), 0, None, false, &cancel).unwrap();
        assert_eq!(
            (
                sel.total_file_lines,
                sel.truncation.total_lines,
                sel.truncation.total_bytes
            ),
            (3, 2, 4)
        );
        let sel = select_lines("".as_bytes(), 0, None, false, &cancel).unwrap();
        assert_eq!((sel.total_file_lines, sel.truncation.total_lines), (1, 0));
        let sel = select_lines("a\nbb\nc".as_bytes(), 1, Some(1), false, &cancel).unwrap();
        assert_eq!((sel.truncation.content.as_str(), sel.truncation.total_bytes), ("bb", 2));
        cancel.cancel();
        assert!(matches!(
            select_lines("a".as_bytes(), 0, None, false, &cancel),
            Err(Error::Aborted)
        ));
    }

    #[tokio::test]
    async fn cancelled_before_start() {
        let c = ToolContext::default();
        c.cancel.cancel();
        assert!(matches!(
            ReadTool.execute("c".into(), json!({"path": "x"}), c).await,
            Err(Error::Aborted)
        ));
    }

    /// A reader that gives each of `steps` in turn, then the end.
    struct Steps(std::collections::VecDeque<std::io::Result<&'static [u8]>>);

    impl Read for Steps {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(step) = self.0.pop_front() else { return Ok(0) };
            let bytes = step?;
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    /// An interrupted read (a signal on a network file) is tried again; any other error is not the end of the file.
    #[test]
    fn an_interrupted_read_goes_on_and_a_failed_one_is_an_error() {
        let select = |error: std::io::ErrorKind| {
            let steps = Steps([Ok(b"a\nb".as_slice()), Err(error.into()), Ok(b"c\n")].into());
            select_lines(steps, 0, None, false, &CancelToken::new()).map(|sel| sel.truncation.content)
        };
        assert_eq!(select(std::io::ErrorKind::Interrupted).unwrap(), "a\nbc\n");
        assert!(matches!(select(std::io::ErrorKind::TimedOut), Err(Error::Io(_))));
    }

    /// Reading a log of many gigabytes must not hold it in memory: only what can be shown is stored.
    #[test]
    fn a_selection_stores_no_more_than_it_can_show() {
        // One huge line, in the pieces it is read in.
        let mut sel = Selector::default();
        let piece = "x".repeat(65_536);
        for _ in 0..20 {
            sel.append(piece.as_bytes());
        }
        assert!(sel.current.len() <= 51_200 + 65_536, "{} bytes", sel.current.len());
        // Nothing after a line over the byte limit can be shown: one more line is stored, to see that it was cut.
        let lines = |sel: &mut Selector, line: &[u8], count: usize| {
            for _ in 0..count {
                sel.append(line);
                sel.finish_line(false);
            }
        };
        sel.finish_line(false);
        lines(&mut sel, b"short", 100);
        assert_eq!(sel.stored.len(), 2);

        let mut sel = Selector::default();
        lines(&mut sel, b"short", 5_000);
        assert!(sel.stored.len() <= 2_002, "{} lines", sel.stored.len());
        let mut sel = Selector::default();
        lines(&mut sel, &[b'x'; 1_000], 1_000);
        assert!(sel.stored.len() < 60, "52 lines are 50 KB: {}", sel.stored.len());
    }
}
