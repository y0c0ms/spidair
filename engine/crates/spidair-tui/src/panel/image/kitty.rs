//! Kitty graphics protocol, written out of band: the image data goes once as `a=t` (chunks of at most 4096 base64
//! bytes), then `a=p` places it over the cells of the panel area. Each escape is wrapped in a cursor save/restore at
//! the area's top-left so the terminal's cursor is left where ratatui put it. Replies are suppressed (`q=2`).

use std::fmt::Write as _;
use std::io::Write as _;

use image::DynamicImage;

/// Largest base64 payload of one escape sequence (the protocol's limit).
const CHUNK: usize = 4096;
/// The placement id every view uses: a re-placement with the same image and placement id replaces the old one.
const PLACEMENT: u32 = 1;

/// Transmits `img` as image `id` (stored, not displayed: `a=t`), in chunks. The pixels are raw RGB (`f=24`), or RGBA
/// (`f=32`) when the picture has alpha so that it stays transparent on the terminal, deflated with zlib (`o=z`): on a
/// 1200x800 text page the base64 payload is 81 KB against 3.84 MB raw and 277 KB PNG, and it is the fastest of the three
/// to prepare (see the commit message for the numbers). `None` when the deflate fails.
pub(super) fn transmit(img: impl Into<DynamicImage>, id: u32) -> Option<String> {
    let img = img.into();
    let (w, h) = (img.width(), img.height());
    let (format, raw) = if img.color().has_alpha() {
        ("32", img.into_rgba8().into_raw())
    } else {
        ("24", img.into_rgb8().into_raw())
    };
    let data = base64(&zlib(&raw)?);
    let pieces: Vec<&[u8]> = data.as_bytes().chunks(CHUNK).collect();
    let mut out = String::with_capacity(data.len() + pieces.len() * 16 + 96);
    for (i, piece) in pieces.iter().enumerate() {
        let more = u8::from(i + 1 < pieces.len());
        let payload = String::from_utf8_lossy(piece);
        if i == 0 {
            let _ = write!(
                out,
                "\x1b_Ga=t,f={format},o=z,s={w},v={h},i={id},q=2,m={more};{payload}\x1b\\"
            );
        } else {
            let _ = write!(out, "\x1b_Gm={more};{payload}\x1b\\");
        }
    }
    Some(out)
}

/// The raw pixels deflated as a zlib stream (RFC 1950), the form `o=z` asks for. Fast level: the cost is the worker's.
fn zlib(raw: &[u8]) -> Option<Vec<u8>> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::with_capacity(raw.len() / 16), flate2::Compression::fast());
    enc.write_all(raw).ok()?;
    enc.finish().ok()
}

/// Displays the transmitted image `id` over `cols x rows` cells at the cursor (`C=1`: cursor stays).
pub(super) fn place(id: u32, cols: u16, rows: u16) -> String {
    format!("\x1b_Ga=p,i={id},p={PLACEMENT},c={cols},r={rows},C=1,q=2\x1b\\")
}

/// Displays columns `left..left + cols` and rows `top..top + rows` of image `id`, a picture of `full_cols x full_rows`
/// cells of `cell` pixels, over `cols x rows` cells: the source rectangle is cut from the picture (`x`, `y`, `w`, `h` in
/// pixels), so the terminal shows only that window. The whole picture is [`place`], byte for byte.
#[expect(
    clippy::too_many_arguments,
    reason = "the image size, the window and the cell are each a pair"
)]
pub(super) fn place_window(
    id: u32,
    cols: u16,
    rows: u16,
    left: u16,
    top: u16,
    cell: (u16, u16),
    full_cols: u16,
    full_rows: u16,
) -> String {
    if left == 0 && top == 0 && cols == full_cols && rows == full_rows {
        return place(id, cols, rows);
    }
    let (cell_w, cell_h) = (u32::from(cell.0), u32::from(cell.1));
    let x = u32::from(left) * cell_w;
    let y = u32::from(top) * cell_h;
    let (w, h) = (u32::from(cols) * cell_w, u32::from(rows) * cell_h);
    format!("\x1b_Ga=p,i={id},p={PLACEMENT},c={cols},r={rows},x={x},y={y},w={w},h={h},C=1,q=2\x1b\\")
}

/// Frees image `id` and its placements.
pub(super) fn delete(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

/// `body` written with the cursor moved to `(x, y)` (0-based cell) and restored afterwards.
pub(super) fn positioned(x: u16, y: u16, body: &str) -> String {
    format!("\x1b7\x1b[{};{}H{body}\x1b8", u32::from(y) + 1, u32::from(x) + 1)
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for group in data.chunks(3) {
        let byte = |i: usize| u32::from(group.get(i).copied().unwrap_or(0));
        let n = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for i in 0..4u32 {
            if usize::try_from(i).is_ok_and(|i| i <= group.len()) {
                let sextet = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                out.push(char::from(ALPHABET[sextet]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(&[1, 2]), "AQI=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
    }

    /// The payload of a one-chunk transmit, decoded: the zlib stream inflated to the raw RGB bytes.
    fn inflate_payload(escape: &str) -> Vec<u8> {
        use base64::Engine as _;
        use std::io::Read as _;
        let body = escape.strip_prefix("\x1b_G").expect("APC G start");
        let (_, data) = body.split_once(';').expect("keys;data");
        let data = data.strip_suffix("\x1b\\").expect("ST");
        let z = base64::engine::general_purpose::STANDARD.decode(data).expect("base64");
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&z[..])
            .read_to_end(&mut raw)
            .expect("zlib");
        raw
    }

    #[test]
    fn small_image_is_one_chunk_with_zlib_raw_rgb() {
        let img = RgbImage::from_pixel(2, 1, Rgb([1, 2, 3]));
        let out = transmit(img, 7).expect("zlib");
        assert!(
            out.starts_with("\x1b_Ga=t,f=24,o=z,s=2,v=1,i=7,q=2,m=0;"),
            "the escape keys: {out:.80}"
        );
        assert!(out.ends_with("\x1b\\"));
        assert_eq!(
            inflate_payload(&out),
            vec![1, 2, 3, 1, 2, 3],
            "zlib of the 2 RGB pixels"
        );
    }

    #[test]
    fn flat_page_compresses_far_below_raw() {
        let img = RgbImage::from_pixel(1200, 800, Rgb([250, 250, 248]));
        let out = transmit(img, 2).expect("zlib");
        assert!(
            out.len() < 1200 * 800 * 3 / 100,
            "{} escape bytes for a flat page",
            out.len()
        );
    }

    #[test]
    fn large_image_is_chunked_and_well_formed() {
        // Noise, so the deflated stream is large enough for several chunks.
        let mut seed: u32 = 7;
        let img = RgbImage::from_fn(100, 100, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, _] = seed.to_be_bytes();
            Rgb([r, g, b])
        });
        let out = transmit(img.clone(), 1).expect("zlib");
        let escapes: Vec<&str> = out.split("\x1b\\").filter(|s| !s.is_empty()).collect();
        assert!(
            escapes.len() > 3,
            "30000 bytes need several chunks, got {}",
            escapes.len()
        );
        let mut payload_len = 0;
        for (i, esc) in escapes.iter().enumerate() {
            let body = esc.strip_prefix("\x1b_G").expect("APC G start");
            let (keys, data) = body.split_once(';').expect("keys;data");
            let last = i + 1 == escapes.len();
            if i == 0 {
                assert!(keys.starts_with("a=t,f=24,o=z,s=100,v=100,i=1,q=2"), "{keys}");
                assert!(keys.ends_with("m=1"), "{keys}");
            } else {
                assert_eq!(keys, if last { "m=0" } else { "m=1" });
            }
            assert!(data.len() <= CHUNK, "chunk of {} bytes", data.len());
            assert!(
                data.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
            );
            payload_len += data.len();
        }
        assert_eq!(payload_len, base64(&zlib(img.as_raw()).expect("zlib")).len());
    }

    #[test]
    fn placement_escape() {
        assert_eq!(place(3, 12, 6), "\x1b_Ga=p,i=3,p=1,c=12,r=6,C=1,q=2\x1b\\");
    }

    #[test]
    fn window_placement_cuts_the_source_rows_and_columns() {
        assert_eq!(place_window(3, 12, 6, 0, 0, (10, 20), 12, 6), place(3, 12, 6));
        assert_eq!(
            place_window(3, 12, 3, 0, 2, (10, 20), 12, 9),
            "\x1b_Ga=p,i=3,p=1,c=12,r=3,x=0,y=40,w=120,h=60,C=1,q=2\x1b\\"
        );
        assert_eq!(
            place_window(3, 8, 3, 2, 1, (10, 20), 12, 9),
            "\x1b_Ga=p,i=3,p=1,c=8,r=3,x=20,y=20,w=80,h=60,C=1,q=2\x1b\\"
        );
    }

    #[test]
    fn delete_and_positioned_wrap() {
        assert_eq!(delete(5), "\x1b_Ga=d,d=I,i=5,q=2\x1b\\");
        assert_eq!(positioned(2, 1, "X"), "\x1b7\x1b[2;3HX\x1b8");
    }
}
