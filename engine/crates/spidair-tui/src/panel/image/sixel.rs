//! Sixel encoding of an RGB frame, for terminals with sixel graphics and without the kitty protocol.
//!
//! The palette is the 6 x 6 x 6 colour cube: 216 entries (at most 256), each channel quantised to six levels. A pixel's
//! colour is then a rounding, not a search, so the encoder is one pass over the pixels. The picture goes out in bands
//! of six pixel rows; each band is written colour by colour, each colour as one sixel character per column, with runs
//! of equal characters as `!n` repeats.

use std::fmt::Write as _;

use image::RgbImage;

/// Levels per colour channel: `LEVELS^3` palette entries.
const LEVELS: u32 = 6;
/// Palette entries in the cube.
const COLOURS: usize = (LEVELS * LEVELS * LEVELS) as usize;
/// Pixel rows per sixel band.
const BAND: u32 = 6;
/// Runs of at least this many equal characters are written as a `!n` repeat (shorter ones are cheaper spelled out).
const MIN_REPEAT: usize = 4;

/// The cube level of channel value `v`: 0 to 5, nearest.
fn level(v: u8) -> u8 {
    u8::try_from((u32::from(v) * (LEVELS - 1) + 127) / 255).unwrap_or(0)
}

/// The palette index of `[r, g, b]`.
fn index([r, g, b]: [u8; 3]) -> u8 {
    let (r, g, b) = (u32::from(level(r)), u32::from(level(g)), u32::from(level(b)));
    u8::try_from(r * LEVELS * LEVELS + g * LEVELS + b).unwrap_or(0)
}

/// The sixel colour definition `#n;2;r;g;b` of palette entry `n`: each level as a percentage.
fn define(out: &mut String, n: usize) {
    let n = u32::try_from(n).unwrap_or(0);
    let percent = |level: u32| level * 100 / (LEVELS - 1);
    let (r, g, b) = (n / (LEVELS * LEVELS), n / LEVELS % LEVELS, n % LEVELS);
    let _ = write!(out, "#{n};2;{};{};{}", percent(r), percent(g), percent(b));
}

/// `img` as a sixel DCS string (`ESC P q ... ESC \`), one pixel per sixel pixel, square pixels.
pub(super) fn encode(img: &RgbImage) -> String {
    let (w, h) = img.dimensions();
    let (wz, hz) = (usize::try_from(w).unwrap_or(0), usize::try_from(h).unwrap_or(0));
    let indices: Vec<u8> = img.pixels().map(|p| index(p.0)).collect();
    let mut out = String::with_capacity(wz * hz / 8 + 64);
    let _ = write!(out, "\x1bPq\"1;1;{w};{h}");
    let mut defined = [false; COLOURS];
    let mut band = 0;
    while band < hz {
        let rows = (hz - band).min(usize::try_from(BAND).unwrap_or(6));
        let lanes = band_lanes(&indices[band * wz..(band + rows) * wz], wz);
        for (i, (c, bits)) in lanes.iter().enumerate() {
            if !defined[*c] {
                defined[*c] = true;
                define(&mut out, *c);
            }
            if i > 0 {
                out.push('$');
            }
            let _ = write!(out, "#{c}");
            run_length(&mut out, bits);
        }
        band += usize::try_from(BAND).unwrap_or(6);
        if band < hz {
            out.push('-');
        }
    }
    out.push_str("\x1b\\");
    out
}

/// The palette entries used by one band of `rows * wz` pixel indices (row-major), each with its sixel bits per column
/// (bit `r` is row `r` of the band), in order of first use.
fn band_lanes(band: &[u8], wz: usize) -> Vec<(usize, Vec<u8>)> {
    let mut lanes: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut lane_of = [usize::MAX; COLOURS];
    for (i, &c) in band.iter().enumerate() {
        let (row, x) = (i / wz, i % wz);
        let c = usize::from(c);
        if lane_of[c] == usize::MAX {
            lane_of[c] = lanes.len();
            lanes.push((c, vec![0; wz]));
        }
        lanes[lane_of[c]].1[x] |= 1 << row;
    }
    lanes
}

/// The sixel characters of `bits` (one per column), with runs as repeats.
fn run_length(out: &mut String, bits: &[u8]) {
    let mut i = 0;
    while i < bits.len() {
        let value = bits[i];
        let run = bits[i..].iter().take_while(|&&b| b == value).count();
        let ch = char::from(63 + value);
        if run >= MIN_REPEAT {
            let _ = write!(out, "!{run}{ch}");
        } else {
            out.extend(std::iter::repeat_n(ch, run));
        }
        i += run;
    }
}

#[cfg(test)]
mod tests {
    use image::Rgb;

    use super::*;

    #[test]
    fn solid_band_is_one_repeat_per_colour() {
        // 6 x 6 pure red: palette entry 180 (level 5 red), all six rows set, so every column is '~' (63 + 63).
        let img = RgbImage::from_pixel(6, 6, Rgb([255, 0, 0]));
        let out = encode(&img);
        assert_eq!(out, "\x1bPq\"1;1;6;6#180;2;100;0;0#180!6~\x1b\\");
    }

    #[test]
    fn two_bands_and_two_colours_separate_with_dollar_and_dash() {
        // 2 columns, 12 rows: the top band is black on the left and white on the right, the bottom band all white.
        let img = RgbImage::from_fn(2, 12, |x, y| {
            if x == 0 && y < 6 {
                Rgb([0, 0, 0])
            } else {
                Rgb([255, 255, 255])
            }
        });
        let out = encode(&img);
        // `$` returns to the band's start between its two colours, `-` ends the first band, and none ends the last.
        assert_eq!(
            out,
            "\x1bPq\"1;1;2;12#0;2;0;0;0#0~?#215;2;100;100;100$#215?~-#215~~\x1b\\"
        );
    }

    #[test]
    fn palette_is_at_most_256_entries_and_escape_is_well_formed() {
        let img = RgbImage::from_fn(64, 37, |x, y| {
            let byte = |v: u32| u8::try_from(v % 256).unwrap_or(0);
            Rgb([byte(x * 4), byte(y * 7), byte((x ^ y) * 3)])
        });
        let out = encode(&img);
        assert!(out.starts_with("\x1bPq"));
        assert!(out.ends_with("\x1b\\"));
        for n in out.split('#').skip(1) {
            let digits: String = n.chars().take_while(char::is_ascii_digit).collect();
            let idx: usize = digits.parse().expect("colour index");
            assert!(idx < 256, "colour index {idx}");
        }
    }
}
