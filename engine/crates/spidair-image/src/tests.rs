use image::{ImageFormat, Rgb, RgbImage};

use super::*;

/// A `w x h` PNG of pseudo-random pixels (a screenshot's detail does not compress to a few bytes).
fn noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut seed: u32 = 0x9e37_79b9;
    let img = RgbImage::from_fn(width, height, |_, _| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [red, green, blue, _] = seed.to_le_bytes();
        Rgb([red, green, blue])
    });
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn flat_png(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([250, 250, 252])))
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .unwrap();
    out
}

fn flat_jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new(&mut out)
        .encode_image(&DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([30, 60, 90]))))
        .unwrap();
    out
}

fn scaled(bytes: &[u8], limits: Limits) -> Scaled {
    match fit(bytes, limits) {
        Fit::Scaled(s) => s,
        other => panic!("expected a scaled image, got {other:?}"),
    }
}

#[test]
fn a_3000_by_1000_png_is_scaled_to_2000_by_667() {
    let original = flat_png(3000, 1000);
    let s = scaled(&original, ATTACH);
    assert_eq!((s.from, s.to), ((3000, 1000), (2000, 667)));
    assert_eq!(s.kind, Kind::Png, "PNG stays PNG");
    let back = image::load_from_memory_with_format(&s.bytes, ImageFormat::Png).unwrap();
    assert_eq!((back.width(), back.height()), (2000, 667));
    assert_eq!(
        s.label(),
        format!(
            "image/png, {} KB, scaled 3000x1000 → 2000x667",
            original.len().div_ceil(1024)
        )
    );
}

#[test]
fn the_label_names_the_size_of_the_original_file_and_both_sizes() {
    let s = Scaled {
        bytes: Vec::new(),
        kind: Kind::Png,
        from: (3840, 2160),
        to: (2000, 1125),
        original_len: 33 * 1024,
    };
    assert_eq!(s.label(), "image/png, 33 KB, scaled 3840x2160 → 2000x1125");
}

#[test]
fn an_image_within_the_limits_is_unchanged() {
    let png = flat_png(1200, 900);
    assert_eq!(fit(&png, ATTACH), Fit::Unchanged);
    assert!(!exceeds(&png, ATTACH));
}

#[test]
fn a_jpeg_over_the_side_limit_is_scaled_and_stays_a_jpeg() {
    let s = scaled(&flat_jpeg(2500, 500), ATTACH);
    assert_eq!(s.kind, Kind::Jpeg);
    assert_eq!(s.to, (2000, 400));
    assert_eq!(kind(&s.bytes), Some(Kind::Jpeg));
    assert_eq!(dimensions(&s.bytes), Some((2000, 400)));
}

#[test]
fn an_image_over_the_byte_limit_is_scaled_until_it_fits() {
    let png = noisy_png(400, 400);
    let limits = Limits {
        max_side: 4000,
        max_base64: 40_000,
    };
    assert!(
        exceeds(&png, limits),
        "the noisy PNG is over {} base64 bytes",
        limits.max_base64
    );
    let s = scaled(&png, limits);
    assert!(base64_len(s.bytes.len()) < limits.max_base64, "{} bytes", s.bytes.len());
    assert_eq!(
        s.from,
        (400, 400),
        "the side was within the limit: only the bytes shrink it"
    );
    assert!(s.to.0 < 400);
}

#[test]
fn scaling_the_same_bytes_gives_the_same_bytes() {
    let png = flat_png(3000, 1000);
    assert_eq!(scaled(&png, ATTACH), scaled(&png, ATTACH));
}

#[test]
fn a_gif_or_webp_over_the_side_limit_is_sized_but_not_scaled() {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&3000u16.to_le_bytes());
    gif.extend_from_slice(&1000u16.to_le_bytes());
    gif.extend_from_slice(&[0; 3]);
    assert_eq!(dimensions(&gif), Some((3000, 1000)));
    assert_eq!(fit(&gif, ATTACH), Fit::Unscalable);

    let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
    webp.extend_from_slice(&[10, 0, 0, 0, 0, 0, 0, 0]);
    webp.extend_from_slice(&[0xb7, 0x0b, 0]); // width - 1 = 2999
    webp.extend_from_slice(&[0xcf, 0x03, 0]); // height - 1 = 975
    assert_eq!(dimensions(&webp), Some((3000, 976)));
    assert_eq!(fit(&webp, ATTACH), Fit::Unscalable);
}

#[test]
fn bytes_that_are_no_image_are_unchanged_when_small() {
    assert_eq!(fit(b"not an image", ATTACH), Fit::Unchanged);
    assert_eq!(dimensions(b"not an image"), None);
}

#[test]
fn a_png_that_does_not_decode_over_the_side_limit_is_unscalable() {
    // A 3000 x 3000 PNG whose compressed pixels are damaged: its size is in the header, its pixels do not decode.
    let mut png = flat_png(3000, 3000);
    let idat = png.windows(4).position(|w| w == b"IDAT").expect("an IDAT chunk");
    png[idat + 4 + 2] ^= 0xff;
    assert_eq!(dimensions(&png), Some((3000, 3000)));
    assert_eq!(fit(&png, ATTACH), Fit::Unscalable);
}

#[test]
fn the_base64_length_is_the_length_of_the_encoded_text() {
    for len in 0..10 {
        assert_eq!(base64_len(len), to_base64(&vec![0; len]).len());
    }
}

#[test]
fn the_base64_limit_is_exclusive_so_an_image_at_the_limit_is_scaled() {
    let at_limit = Limits {
        max_side: 4000,
        max_base64: base64_len(1000),
    };
    assert!(
        exceeds(&vec![0; 1000], at_limit),
        "the base64 of 1000 bytes is the limit itself"
    );
    assert!(!exceeds(&vec![0; 999], at_limit));

    let png = noisy_png(400, 400);
    let limits = Limits {
        max_side: 4000,
        max_base64: base64_len(png.len()),
    };
    let s = scaled(&png, limits);
    assert!(base64_len(s.bytes.len()) < limits.max_base64, "{} bytes", s.bytes.len());
}
