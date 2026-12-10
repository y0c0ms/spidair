//! Read tool behaviours found unpinned by mutation testing (`cargo mutants -p spidair-tools`): image sniffing edge
//! cases (Pi's `utils/mime.js`), the inline image size limit, and line selection at the storage caps.
#![expect(clippy::unwrap_used, reason = "test helpers fail loudly")]

use std::path::Path;

use serde_json::{Value, json};
use spidair_tools::ReadTool;
use spidair_types::{ContentBlock, Tool, ToolContext, ToolOutcome, ToolOutput, blocks_text};

async fn read(dir: &Path, args: Value) -> ToolOutput {
    let ctx = ToolContext {
        cwd: dir.to_path_buf(),
        ..ToolContext::default()
    };
    match ReadTool.execute("c".into(), args, ctx).await.unwrap() {
        ToolOutcome::Done(out) => out,
        ToolOutcome::Pending(_) => panic!("expected Done"),
    }
}

/// Writes `bytes` to a file in a new temp dir and reads it whole.
async fn read_bytes(bytes: &[u8]) -> ToolOutput {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f"), bytes).unwrap();
    read(dir.path(), json!({"path": "f"})).await
}

/// The image type the read tool reported, or `None` when it read the file as text.
async fn sniffed(bytes: &[u8]) -> Option<String> {
    let out = read_bytes(bytes).await;
    assert!(!out.is_error, "{:?}", out.content);
    let text = blocks_text(&out.content);
    let rest = text.strip_prefix("Read image file [")?;
    Some(rest[..rest.find(']').unwrap()].to_owned())
}

const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn chunk(kind: &[u8], data_len: u32) -> Vec<u8> {
    let mut c = data_len.to_be_bytes().to_vec();
    c.extend_from_slice(kind);
    c.resize(c.len() + data_len as usize + 4, 0);
    c
}

fn png(chunks: &[(&[u8], u32)]) -> Vec<u8> {
    let mut b = PNG_SIG.to_vec();
    for (kind, len) in chunks {
        b.extend(chunk(kind, *len));
    }
    b
}

/// A BMP header of `len` bytes: file size, pixel data offset, DIB header size, color planes and bits per pixel
/// (fields past `len` are left out).
fn bmp(size: u32, pixels: u32, dib: u32, planes: u16, bpp: u16, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len.max(30)];
    b[..2].copy_from_slice(b"BM");
    b[2..6].copy_from_slice(&size.to_le_bytes());
    b[10..14].copy_from_slice(&pixels.to_le_bytes());
    b[14..18].copy_from_slice(&dib.to_le_bytes());
    let at = if dib == 12 { 22 } else { 26 };
    b[at..at + 2].copy_from_slice(&planes.to_le_bytes());
    b[at + 2..at + 4].copy_from_slice(&bpp.to_le_bytes());
    b.truncate(len);
    b
}

#[tokio::test]
async fn png_sniffing_edges() {
    // The shortest PNG Pi accepts: signature, IHDR length and type.
    assert_eq!(
        sniffed(&png(&[(b"IHDR", 13)])[..16]).await.as_deref(),
        Some("image/png")
    );
    // A file ending right after the IHDR chunk.
    let ihdr_only = png(&[(b"IHDR", 13)]);
    assert_eq!(ihdr_only.len(), 33);
    assert_eq!(sniffed(&ihdr_only).await.as_deref(), Some("image/png"));
    // acTL only makes a PNG animated before the first IDAT.
    let late_actl = png(&[(b"IHDR", 13), (b"IDAT", 0), (b"acTL", 8)]);
    assert_eq!(sniffed(&late_actl).await.as_deref(), Some("image/png"));
    let apng = png(&[(b"IHDR", 13), (b"acTL", 8), (b"IDAT", 0)]);
    assert_eq!(sniffed(&apng).await, None);
}

#[tokio::test]
async fn riff_needs_webp() {
    assert_eq!(sniffed(b"RIFF\x24\0\0\0WAVEfmt ").await, None);
    assert_eq!(sniffed(b"RIFX\x24\0\0\0WEBPVP8 ").await, None);
    assert_eq!(sniffed(b"RIFF\x24\0\0\0WEBPVP8 ").await.as_deref(), Some("image/webp"));
}

#[tokio::test]
async fn bmp_sniffing_edges() {
    let cases: [(&str, Vec<u8>, bool); 7] = [
        (
            "24 bit, size and offsets over one byte",
            bmp(300, 54, 40, 1, 24, 300),
            true,
        ),
        ("8 bit with a palette", bmp(2000, 1078, 40, 1, 8, 2000), true),
        ("pixel data inside the headers", bmp(300, 30, 40, 1, 24, 300), false),
        ("pixel data past the file size", bmp(300, 300, 40, 1, 24, 300), false),
        ("26 byte OS/2 header", bmp(0, 26, 12, 1, 24, 26), true),
        ("25 bytes", bmp(0, 26, 12, 1, 24, 25), false),
        ("29 byte Windows header", bmp(0, 54, 40, 1, 24, 29), false),
    ];
    for (what, bytes, is_bmp) in cases {
        let got = sniffed(&bytes).await;
        assert_eq!(got.as_deref() == Some("image/bmp"), is_bmp, "{what}: {got:?}");
    }
    let out = read_bytes(&bmp(300, 54, 40, 1, 24, 300)).await;
    assert_eq!(
        blocks_text(&out.content),
        "Read image file [image/bmp]\n[Image omitted: could not be converted to a supported inline image format.]"
    );
}

#[tokio::test]
async fn images_up_to_the_inline_limit_are_sent() {
    let mut bytes = png(&[(b"IHDR", 13), (b"IDAT", 0)]);
    bytes.resize(6000, 0);
    let out = read_bytes(&bytes).await;
    assert!(matches!(
        out.content.as_slice(),
        [ContentBlock::Text(_), ContentBlock::Image(_)]
    ));
    // 4608KB of base64 is the limit (3.375MB raw).
    bytes.resize(3_538_944, 0);
    let out = read_bytes(&bytes).await;
    assert!(blocks_text(&out.content).ends_with("could not be resized below the inline image size limit.]"));
    bytes.truncate(3_538_941);
    let out = read_bytes(&bytes).await;
    assert!(matches!(
        out.content.as_slice(),
        [ContentBlock::Text(_), ContentBlock::Image(_)]
    ));
}

#[tokio::test]
async fn a_limit_reaching_the_last_line_has_no_continue_notice() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f"), "a\nb\nc").unwrap();
    let out = read(dir.path(), json!({"path": "f", "limit": 3})).await;
    assert_eq!(blocks_text(&out.content), "a\nb\nc");
    let out = read(dir.path(), json!({"path": "f", "offset": 2, "limit": 2})).await;
    assert_eq!(blocks_text(&out.content), "b\nc");
    let out = read(dir.path(), json!({"path": "f", "limit": 2})).await;
    assert_eq!(
        blocks_text(&out.content),
        "a\nb\n\n[1 more lines in file. Use offset=3 to continue.]"
    );
}

/// Reads `content` whole; returns the text and the truncation details.
async fn read_text(content: &str, args: Value) -> (String, Value) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f"), content).unwrap();
    let mut args = args;
    args["path"] = json!("f");
    let out = read(dir.path(), args).await;
    let details = out.details.map_or(Value::Null, |d| d["truncation"].clone());
    (blocks_text(&out.content), details)
}

#[tokio::test]
async fn an_empty_line_right_after_the_line_cap_still_truncates() {
    // Storing stops one line past the caps; an empty line there must not end the text with a bare newline.
    let content = format!("{}\nx", "a\n".repeat(2000));
    let (text, _) = read_text(&content, json!({})).await;
    assert!(
        text.ends_with("a\na\n\n[Showing lines 1-2000 of 2002. Use offset=2001 to continue.]"),
        "{}",
        &text[text.len() - 80..]
    );
}

#[tokio::test]
async fn an_empty_line_right_after_the_byte_cap_still_cuts_by_bytes() {
    // 512 lines filling 50KB exactly, then an empty line and one more.
    let mut lines = vec!["a".repeat(99); 511];
    lines.push("a".repeat(100));
    assert_eq!(lines.join("\n").len(), 51_200);
    let content = format!("{}\n\nx", lines.join("\n"));
    let (text, details) = read_text(&content, json!({})).await;
    assert!(
        text.ends_with("\n\n[Showing lines 1-512 of 514 (50.0KB limit). Use offset=513 to continue.]"),
        "{}",
        &text[text.len() - 80..]
    );
    assert_eq!(details["truncatedBy"], "bytes");
    // A first line of exactly 50KB is shown; the empty line after it is what is over the limit.
    let content = format!("{}\n\nx", "a".repeat(51_200));
    let (text, _) = read_text(&content, json!({})).await;
    assert_eq!(
        text,
        format!(
            "{}\n\n[Showing lines 1-1 of 3 (50.0KB limit). Use offset=2 to continue.]",
            "a".repeat(51_200)
        )
    );
}

#[tokio::test]
async fn truncation_totals_describe_the_whole_selection() {
    // A selection ending in an empty line: that line is the trailing newline, not a line (Pi's counting).
    let content = format!("{}\nb", "a\n".repeat(2001));
    let (text, details) = read_text(&content, json!({"limit": 2002})).await;
    assert!(text.ends_with("[Showing lines 1-2000 of 2003. Use offset=2001 to continue.]"));
    assert_eq!(details["totalLines"], 2001);
    assert_eq!(details["totalBytes"], 4002);
    // Totals count lines past what is stored for display.
    let content = format!("{}a", "a\n".repeat(2999));
    let (_, details) = read_text(&content, json!({})).await;
    assert_eq!(
        (details["totalLines"].clone(), details["totalBytes"].clone()),
        (json!(3000), json!(5999))
    );
}
