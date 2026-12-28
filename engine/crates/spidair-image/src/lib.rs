//! Image sizes the APIs accept. An image over a side or byte limit is scaled down to fit: PNG stays PNG and JPEG is
//! re-encoded at [`JPEG_QUALITY`], aspect ratio kept. GIF and WebP are sized from their headers but not scaled (no
//! encoder here), so one over a limit is [`Fit::Unscalable`]. Scaling is deterministic: the same bytes always give the
//! same bytes.
//!
//! [`ATTACH`] is the limit an image is attached with (a prompt, a file read, a tool result). The providers' request
//! limits are their own (`spidair-provider`), and they scale only the images a request would be refused for.

#[cfg(test)]
mod tests;

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader};

/// The JPEG quality of a re-encoded image.
pub const JPEG_QUALITY: u8 = 90;

/// The side (pixels) an attached image is scaled to fit: the many-image limit of the Anthropic API.
pub const ATTACH_MAX_SIDE: u32 = 2000;

/// The base64 length an attached image must stay below: Pi's inline limit, under Anthropic's 5 MB per image.
pub const ATTACH_MAX_BASE64: usize = 4608 * 1024;

/// Limits an image must fit: the longest side in pixels, and the base64 length, which must stay below `max_base64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest side allowed.
    pub max_side: u32,
    /// The base64 length must stay below this.
    pub max_base64: usize,
}

/// The limits an attached image is fitted to ([`ATTACH_MAX_SIDE`], [`ATTACH_MAX_BASE64`]).
pub const ATTACH: Limits = Limits {
    max_side: ATTACH_MAX_SIDE,
    max_base64: ATTACH_MAX_BASE64,
};

/// The image types this crate sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `image/png`.
    Png,
    /// `image/jpeg`.
    Jpeg,
    /// `image/gif`.
    Gif,
    /// `image/webp`.
    WebP,
}

impl Kind {
    /// The MIME type.
    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::WebP => "image/webp",
        }
    }
}

/// A scaled image: its bytes, the sizes before and after, and the size of the bytes it replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scaled {
    /// The image's bytes in the same type.
    pub bytes: Vec<u8>,
    /// Its type.
    pub kind: Kind,
    /// Width and height before the scaling.
    pub from: (u32, u32),
    /// Width and height after it.
    pub to: (u32, u32),
    /// The size of the original file in bytes.
    pub original_len: usize,
}

impl Scaled {
    /// The label the prompt and the Read result show: `image/png, 33 KB, scaled 3840x2160 → 2000x1125`.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}, {} KB, scaled {}x{} → {}x{}",
            self.kind.mime(),
            self.original_len.div_ceil(1024),
            self.from.0,
            self.from.1,
            self.to.0,
            self.to.1
        )
    }
}

/// The result of fitting an image to limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    /// Within the limits, or of a size this crate cannot read and small enough: kept as it is.
    Unchanged,
    /// Over a limit and scaled to fit.
    Scaled(Scaled),
    /// Over a limit and not scaled: not PNG or JPEG, or not decodable.
    Unscalable,
}

/// The image type of `bytes` from its first bytes.
#[must_use]
pub fn kind(bytes: &[u8]) -> Option<Kind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(Kind::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Kind::Gif)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some(Kind::WebP)
    } else {
        None
    }
}

/// Width and height from the header of `bytes`; `None` for a type or a header this crate does not read.
#[must_use]
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    match kind(bytes)? {
        Kind::Png => image_dimensions(bytes, ImageFormat::Png),
        Kind::Jpeg => image_dimensions(bytes, ImageFormat::Jpeg),
        Kind::Gif => Some((le(bytes, 6, 2), le(bytes, 8, 2))),
        Kind::WebP => webp_dimensions(bytes),
    }
}

fn image_dimensions(bytes: &[u8], format: ImageFormat) -> Option<(u32, u32)> {
    ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .ok()
}

/// The canvas of an extended WebP, or the frame of a lossy or lossless one (the VP8 and VP8L headers).
fn webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8X" => Some((le(b, 24, 3) + 1, le(b, 27, 3) + 1)),
        b"VP8 " => Some((le(b, 26, 2) & 0x3fff, le(b, 28, 2) & 0x3fff)),
        b"VP8L" => {
            let bits = le(b, 21, 4);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        _ => None,
    }
}

/// The unsigned little-endian integer of `n` bytes at `off` (missing bytes count as zero).
fn le(b: &[u8], off: usize, n: usize) -> u32 {
    (0..n)
        .map(|i| u32::from(b.get(off + i).copied().unwrap_or(0)) << (8 * i))
        .sum()
}

/// The length of the base64 text of `len` bytes.
#[must_use]
pub fn base64_len(len: usize) -> usize {
    len.div_ceil(3) * 4
}

/// Whether `bytes` break a limit: a side over `max_side`, or base64 of `max_base64` bytes or more.
#[must_use]
pub fn exceeds(bytes: &[u8], limits: Limits) -> bool {
    dimensions(bytes).is_some_and(|(w, h)| w.max(h) > limits.max_side) || base64_len(bytes.len()) >= limits.max_base64
}

/// The base64 `data` of an image of type `mime`, fitted to the attach limits: the data and type to attach. Data that is not
/// base64 is passed on as it is. `None` when the image is over the limits and cannot be scaled.
#[must_use]
pub fn fit_base64(data: &str, mime: &str) -> Option<(String, String)> {
    let Some(bytes) = from_base64(data) else {
        return Some((data.to_owned(), mime.to_owned()));
    };
    match fit(&bytes, ATTACH) {
        Fit::Unchanged => Some((data.to_owned(), mime.to_owned())),
        Fit::Scaled(scaled) => Some((to_base64(&scaled.bytes), scaled.kind.mime().to_owned())),
        Fit::Unscalable => None,
    }
}

/// `bytes` fitted to `limits`: kept when within them, else scaled (see the module docs).
#[must_use]
pub fn fit(bytes: &[u8], limits: Limits) -> Fit {
    if !exceeds(bytes, limits) {
        return Fit::Unchanged;
    }
    scale(bytes, limits).map_or(Fit::Unscalable, Fit::Scaled)
}

/// The scaled copy of `bytes`: the longest side brought to the limit, and to 4/5 of it again while the base64 is still
/// over the byte limit. `None` when the type cannot be scaled or the image does not decode.
fn scale(bytes: &[u8], limits: Limits) -> Option<Scaled> {
    let kind = kind(bytes)?;
    let format = match kind {
        Kind::Png => ImageFormat::Png,
        Kind::Jpeg => ImageFormat::Jpeg,
        Kind::Gif | Kind::WebP => return None,
    };
    let img = image::load_from_memory_with_format(bytes, format).ok()?;
    let from = (img.width(), img.height());
    let mut side = from.0.max(from.1).min(limits.max_side);
    loop {
        let to = fitted_size(from, side);
        let out = encode(&img.resize_exact(to.0, to.1, FilterType::Lanczos3), kind)?;
        if base64_len(out.len()) < limits.max_base64 {
            return Some(Scaled {
                bytes: out,
                kind,
                from,
                to,
                original_len: bytes.len(),
            });
        }
        if side <= 1 {
            return None;
        }
        side = (side * 4 / 5).max(1);
    }
}

/// `from` with its longest side set to `side`, the other side in proportion (rounded, at least one pixel).
fn fitted_size((w, h): (u32, u32), side: u32) -> (u32, u32) {
    let long = u64::from(w.max(h)).max(1);
    let scaled = |v: u32| {
        u32::try_from((u64::from(v) * u64::from(side) + long / 2) / long)
            .unwrap_or(u32::MAX)
            .max(1)
    };
    (scaled(w), scaled(h))
}

fn encode(img: &DynamicImage, kind: Kind) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match kind {
        Kind::Png => img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png).ok()?,
        Kind::Jpeg => JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
            .encode_image(&DynamicImage::ImageRgb8(img.to_rgb8()))
            .ok()?,
        Kind::Gif | Kind::WebP => return None,
    }
    Some(out)
}

/// The base64 text of `bytes` (the form an image block carries).
#[must_use]
pub fn to_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// The bytes of base64 `data`; `None` when it is not base64.
#[must_use]
pub fn from_base64(data: &str) -> Option<Vec<u8>> {
    STANDARD.decode(data).ok()
}
