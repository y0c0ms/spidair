//! A Windows device-independent bitmap (the bytes of `CF_DIB` / `CF_DIBV5` clipboard data) as PNG. Pure: bytes in, bytes
//! out, so it compiles and is tested on every OS. The input is hostile: every length and offset is checked before it is
//! used, and a layout this does not read is an error, never a guess.

use std::fmt::Display;
use std::io;

use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

/// `BI_RGB`: uncompressed pixels.
const BI_RGB: u32 = 0;
/// `BI_BITFIELDS`: uncompressed pixels whose channels the masks name.
const BI_BITFIELDS: u32 = 3;

/// Converts a DIB to PNG bytes.
///
/// Reads 24 and 32 bits per pixel, uncompressed (`BI_RGB`) or with channel masks (`BI_BITFIELDS`, 32 bits), rows
/// bottom-up or top-down, under a 40, 108 or 124 byte header. A 32-bit image whose alpha is zero everywhere is opaque:
/// screenshots are written that way.
///
/// # Errors
/// A layout this does not read (a palette, run-length or JPEG/PNG data), or bytes shorter than the header and the rows
/// the header describes.
pub fn dib_to_png(dib: &[u8]) -> io::Result<Vec<u8>> {
    let header = Header::parse(dib)?;
    let rgba = header.rgba(dib)?;
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&rgba, header.width, header.height, ExtendedColorType::Rgba8)
        .map_err(io::Error::other)?;
    Ok(png)
}

/// What the decoder reads from a DIB: the header's size and layout, and where the pixels are.
struct Header {
    width: u32,
    height: u32,
    /// Rows are stored from the top (a negative height in the header), not bottom-up.
    top_down: bool,
    /// Bytes per pixel: 3 or 4.
    bytes_per_pixel: usize,
    /// Bytes per stored row, padded to a multiple of four.
    stride: usize,
    /// Byte offset of the first stored row.
    pixels_at: usize,
    /// The masks of red, green, blue and alpha within a pixel's value; 0 where the pixel has no such channel.
    masks: [u32; 4],
}

impl Header {
    fn parse(dib: &[u8]) -> io::Result<Self> {
        let header_size: usize = match u32_at(dib, 0)? {
            40 => 40,
            108 => 108,
            124 => 124,
            other => return Err(unsupported(format!("a {other}-byte header (40, 108 and 124 are read)"))),
        };
        let width_signed = i32_at(dib, 4)?;
        let height_signed = i32_at(dib, 8)?;
        let bits = u16_at(dib, 14)?;
        let compression = u32_at(dib, 16)?;
        let width = u32::try_from(width_signed)
            .ok()
            .filter(|width| *width > 0)
            .ok_or_else(|| unsupported(format!("a width of {width_signed} pixels")))?;
        let height = height_signed.unsigned_abs();
        if height == 0 {
            return Err(unsupported("a height of 0 pixels"));
        }
        let (masks, pixels_at) = match (compression, bits) {
            (BI_RGB, 24) => ([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0], header_size),
            (BI_RGB, 32) => ([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000], header_size),
            (BI_BITFIELDS, 32) => bitfield_masks(dib, header_size)?,
            _ => {
                return Err(unsupported(format!(
                    "{bits} bits per pixel with compression {compression}"
                )));
            }
        };
        let bytes_per_pixel = usize::from(bits / 8);
        let overflow = || bad("the image's dimensions overflow");
        let row_bytes = as_len(width).checked_mul(bytes_per_pixel).ok_or_else(overflow)?;
        let stride = row_bytes.checked_next_multiple_of(4).ok_or_else(overflow)?;
        let rows = as_len(height);
        let end = stride
            .checked_mul(rows - 1)
            .and_then(|before_last| before_last.checked_add(row_bytes))
            .and_then(|rows_end| rows_end.checked_add(pixels_at));
        if end.is_none_or(|end| end > dib.len()) {
            return Err(bad("the pixels are cut short of the rows the header describes"));
        }
        Ok(Self {
            width,
            height,
            top_down: height_signed < 0,
            bytes_per_pixel,
            stride,
            pixels_at,
            masks,
        })
    }

    /// The pixels as RGBA bytes, top row first. Every pixel read is within the bytes `parse` checked.
    fn rgba(&self, dib: &[u8]) -> io::Result<Vec<u8>> {
        let columns = as_len(self.width);
        let rows = as_len(self.height);
        let mut out = Vec::with_capacity(columns * rows * 4);
        let mut any_alpha = false;
        for out_row in 0..rows {
            let source_row = if self.top_down { out_row } else { rows - 1 - out_row };
            let row_start = self.pixels_at + source_row * self.stride;
            for column in 0..columns {
                let at = row_start + column * self.bytes_per_pixel;
                let pixel = dib
                    .get(at..at + self.bytes_per_pixel)
                    .ok_or_else(|| bad("the pixels are cut short"))?;
                let value = pixel
                    .iter()
                    .rev()
                    .fold(0u32, |value, byte| (value << 8) | u32::from(*byte));
                let alpha = channel(value, self.masks[3]);
                any_alpha |= alpha != 0;
                out.extend([
                    channel(value, self.masks[0]),
                    channel(value, self.masks[1]),
                    channel(value, self.masks[2]),
                    alpha,
                ]);
            }
        }
        if !any_alpha {
            for alpha in out.iter_mut().skip(3).step_by(4) {
                *alpha = u8::MAX;
            }
        }
        Ok(out)
    }
}

/// The masks of a `BI_BITFIELDS` image and where its pixels start. After a 40-byte header come three masks: red, green,
/// blue. A 108- or 124-byte header holds them in its own fields, the alpha mask too.
fn bitfield_masks(dib: &[u8], header_size: usize) -> io::Result<([u32; 4], usize)> {
    if header_size == 40 {
        return Ok(([u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, 0], 52));
    }
    Ok((
        [u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, u32_at(dib, 52)?],
        header_size,
    ))
}

/// One channel of a pixel `value`: the bits under `mask`, scaled to 0..=255 (a 5-bit channel's 31 becomes 255). 0 for an
/// empty mask.
fn channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let full = u64::from(mask >> shift);
    let bits = u64::from((value & mask) >> shift);
    u8::try_from(bits * 255 / full).unwrap_or(u8::MAX)
}

/// A length in bytes as `usize`. A value past `usize` saturates, and then fails the length check.
fn as_len(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn le_bytes<const N: usize>(dib: &[u8], at: usize) -> io::Result<[u8; N]> {
    dib.get(at..at + N)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| bad("the header is cut short"))
}

fn u16_at(dib: &[u8], at: usize) -> io::Result<u16> {
    Ok(u16::from_le_bytes(le_bytes(dib, at)?))
}

fn u32_at(dib: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(le_bytes(dib, at)?))
}

fn i32_at(dib: &[u8], at: usize) -> io::Result<i32> {
    Ok(i32::from_le_bytes(le_bytes(dib, at)?))
}

/// The error for a DIB whose bytes do not hold what its header says.
fn bad(what: impl Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("clipboard image: {what}"))
}

/// The error for a DIB layout this does not read.
fn unsupported(what: impl Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("clipboard image: unsupported DIB ({what})"),
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{BI_BITFIELDS, BI_RGB, dib_to_png};

    /// The 3x2 picture the 24-bit tests encode: the top row red, green, blue; the bottom row (1,2,3), (4,5,6), (7,8,9).
    const RGBA_3X2: [u8; 24] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255,
    ];
    /// The top row as stored: 24-bit BGR, three pixels, before the row's padding.
    const TOP_ROW_BGR: [u8; 9] = [0, 0, 255, 0, 255, 0, 255, 0, 0];
    /// The bottom row as stored.
    const BOTTOM_ROW_BGR: [u8; 9] = [3, 2, 1, 6, 5, 4, 9, 8, 7];

    /// A DIB of `header_size` bytes: the 40 fields, then `masks` (the three or four masks, as a 108- or 124-byte header or
    /// a 40-byte header's trailer holds them), then zeros up to the header's size, then `pixels`.
    fn dib(
        header_size: u32,
        (width, height): (i32, i32),
        bits: u16,
        compression: u32,
        masks: &[u32],
        pixels: &[u8],
    ) -> Vec<u8> {
        let mut out = header_size.to_le_bytes().to_vec();
        out.extend(width.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(bits.to_le_bytes());
        out.extend(compression.to_le_bytes());
        out.extend([0u8; 20]);
        for mask in masks {
            out.extend(mask.to_le_bytes());
        }
        let header_len = usize::try_from(header_size).unwrap();
        out.resize(out.len().max(header_len), 0);
        out.extend(pixels);
        out
    }

    /// The stored rows, each padded with zeros to a multiple of four bytes, in the order given.
    fn padded(rows: &[&[u8]]) -> Vec<u8> {
        rows.iter()
            .flat_map(|row| {
                row.iter()
                    .copied()
                    .chain(std::iter::repeat_n(0, (4 - row.len() % 4) % 4))
            })
            .collect()
    }

    /// The PNG `dib` converts to, decoded: (width, height, RGBA bytes, top row first).
    fn decoded(dib: &[u8]) -> (u32, u32, Vec<u8>) {
        let png = dib_to_png(dib).expect("a DIB this reads");
        let rgba = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("the PNG decodes")
            .to_rgba8();
        (rgba.width(), rgba.height(), rgba.into_raw())
    }

    /// The message for a DIB this does not read.
    fn refused(dib: &[u8]) -> String {
        dib_to_png(dib).expect_err("a DIB this does not read").to_string()
    }

    #[test]
    fn a_bottom_up_24_bit_dib_decodes_its_padded_rows_bottom_first() {
        let pixels = padded(&[BOTTOM_ROW_BGR.as_slice(), TOP_ROW_BGR.as_slice()]);
        assert_eq!(
            decoded(&dib(40, (3, 2), 24, BI_RGB, &[], &pixels)),
            (3, 2, RGBA_3X2.to_vec())
        );
    }

    #[test]
    fn a_top_down_24_bit_dib_keeps_its_rows_in_order() {
        let pixels = padded(&[TOP_ROW_BGR.as_slice(), BOTTOM_ROW_BGR.as_slice()]);
        assert_eq!(
            decoded(&dib(40, (3, -2), 24, BI_RGB, &[], &pixels)),
            (3, 2, RGBA_3X2.to_vec())
        );
    }

    #[test]
    fn the_40_108_and_124_byte_headers_read_alike() {
        let pixels = padded(&[BOTTOM_ROW_BGR.as_slice(), TOP_ROW_BGR.as_slice()]);
        for header_size in [40, 108, 124] {
            assert_eq!(
                decoded(&dib(header_size, (3, 2), 24, BI_RGB, &[], &pixels)),
                (3, 2, RGBA_3X2.to_vec()),
                "a {header_size}-byte header"
            );
        }
    }

    #[test]
    fn a_32_bit_dib_whose_alpha_is_all_zero_is_opaque() {
        // Screenshots are written with a zero alpha byte in every pixel.
        let bottom = [3, 2, 1, 0, 6, 5, 4, 0, 9, 8, 7, 0];
        let top = [0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 0];
        let pixels = [bottom.as_slice(), top.as_slice()].concat();
        assert_eq!(
            decoded(&dib(40, (3, 2), 32, BI_RGB, &[], &pixels)),
            (3, 2, RGBA_3X2.to_vec())
        );
    }

    #[test]
    fn a_32_bit_dib_with_some_alpha_keeps_its_alpha() {
        let bottom = [3, 2, 1, 0, 6, 5, 4, 0, 9, 8, 7, 0];
        let top = [0, 0, 255, 128, 0, 255, 0, 0, 255, 0, 0, 255];
        let pixels = [bottom.as_slice(), top.as_slice()].concat();
        assert_eq!(
            decoded(&dib(40, (3, 2), 32, BI_RGB, &[], &pixels)),
            (
                3,
                2,
                vec![
                    255, 0, 0, 128, 0, 255, 0, 0, 0, 0, 255, 255, //
                    1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0,
                ]
            )
        );
    }

    #[test]
    fn bitfields_after_a_40_byte_header_take_their_masks_in_the_order_given() {
        // Red in the low byte: the pixel bytes are R, G, B, unused.
        let masks = [0x0000_00FF, 0x0000_FF00, 0x00FF_0000];
        let top = [10, 20, 30, 0, 40, 50, 60, 0];
        let bottom = [70, 80, 90, 0, 100, 110, 120, 0];
        let pixels = [top.as_slice(), bottom.as_slice()].concat();
        assert_eq!(
            decoded(&dib(40, (2, -2), 32, BI_BITFIELDS, &masks, &pixels)),
            (
                2,
                2,
                vec![10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255],
            )
        );
    }

    #[test]
    fn a_124_byte_header_bitfields_dib_keeps_its_alpha_mask() {
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000];
        let bottom = [90, 80, 70, 0, 120, 110, 100, 0];
        let top = [30, 20, 10, 200, 60, 50, 40, 100];
        let pixels = [bottom.as_slice(), top.as_slice()].concat();
        assert_eq!(
            decoded(&dib(124, (2, 2), 32, BI_BITFIELDS, &masks, &pixels)),
            (
                2,
                2,
                vec![10, 20, 30, 200, 40, 50, 60, 100, 70, 80, 90, 0, 100, 110, 120, 0],
            )
        );
    }

    #[test]
    fn a_5_bit_channel_scales_to_the_full_range() {
        // White (31, 31, 31) becomes 255; a red of 1 becomes 8.
        let pixels = [0xFF, 0x7F, 0, 0, 0, 4, 0, 0];
        assert_eq!(
            decoded(&dib(108, (2, 1), 32, BI_BITFIELDS, &[0x7C00, 0x03E0, 0x001F], &pixels)),
            (2, 1, vec![255, 255, 255, 255, 8, 0, 0, 255])
        );
    }

    #[test]
    fn an_8_bit_palette_dib_is_refused() {
        assert!(refused(&dib(40, (2, 2), 8, BI_RGB, &[], &[0; 8])).contains("8 bits per pixel"));
    }

    #[test]
    fn run_length_and_jpeg_compression_are_refused() {
        assert!(refused(&dib(40, (2, 2), 24, 1, &[], &[0; 12])).contains("compression 1"));
        assert!(refused(&dib(40, (2, 2), 24, 4, &[], &[0; 12])).contains("compression 4"));
    }

    #[test]
    fn bitfields_at_24_bits_are_refused() {
        let masks = [0x00FF_0000, 0x0000_FF00, 0x0000_00FF];
        assert!(refused(&dib(40, (2, 2), 24, BI_BITFIELDS, &masks, &[0; 12])).contains("24 bits per pixel"));
    }

    #[test]
    fn an_unknown_header_size_is_refused() {
        assert!(refused(&dib(64, (2, 2), 24, BI_RGB, &[], &[0; 12])).contains("64-byte header"));
    }

    #[test]
    fn a_zero_or_negative_width_and_a_zero_height_are_refused() {
        assert!(refused(&dib(40, (0, 2), 24, BI_RGB, &[], &[0; 12])).contains("width of 0"));
        assert!(refused(&dib(40, (-3, 2), 24, BI_RGB, &[], &[0; 12])).contains("width of -3"));
        assert!(refused(&dib(40, (2, 0), 24, BI_RGB, &[], &[0; 12])).contains("height of 0"));
    }

    #[test]
    fn a_dib_cut_short_of_its_last_row_is_refused() {
        let pixels = padded(&[BOTTOM_ROW_BGR.as_slice(), TOP_ROW_BGR.as_slice()]);
        let whole = dib(40, (3, 2), 24, BI_RGB, &[], &pixels);
        assert!(refused(&whole[..whole.len() - 4]).contains("cut short"));
    }

    #[test]
    fn bytes_shorter_than_a_header_are_refused() {
        assert!(refused(&[]).contains("cut short"));
        assert!(refused(&[40, 0, 0, 0, 1]).contains("cut short"));
    }

    proptest! {
        #[test]
        fn hostile_bytes_are_refused_or_converted_and_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..600)) {
            let _ = dib_to_png(&bytes);
        }

        #[test]
        fn a_plausible_header_over_random_pixels_never_panics(
            header_size in prop_oneof![Just(40u32), Just(108), Just(124), 0u32..=200],
            width in any::<i32>(),
            height in any::<i32>(),
            bits in prop_oneof![Just(24u16), Just(32), any::<u16>()],
            compression in prop_oneof![Just(BI_RGB), Just(BI_BITFIELDS), any::<u32>()],
            masks in proptest::collection::vec(any::<u32>(), 0..4),
            pixels in proptest::collection::vec(any::<u8>(), 0..600),
        ) {
            let _ = dib_to_png(&dib(header_size, (width, height), bits, compression, &masks, &pixels));
        }
    }
}
