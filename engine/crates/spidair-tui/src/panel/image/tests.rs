//! The image plan from the terminal's caps, and the half-block picture: the cells of a known picture and its scaling.

use std::io::Cursor;
use std::sync::Arc;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use ratatui::style::Color;

use super::caps::{EnvHint, env_hint};
use super::*;

/// The caps the environment gives a herdr pane on Windows (`TERM` stays `xterm-256color`), as `detect` builds them.
fn herdr_caps(windows: bool) -> Caps {
    let hint: EnvHint = env_hint(
        |key| match key {
            "TERM" => Some("xterm-256color".to_owned()),
            "TERM_PROGRAM" => Some("herdr".to_owned()),
            _ => None,
        },
        windows,
    );
    Caps {
        kitty: hint.kitty,
        sixel: false,
        color: hint.color,
        truecolor: hint.truecolor,
    }
}

/// The red, green and blue of pixel `(x, y)` of [`known_picture`].
fn pixel(x: u32, y: u32) -> [u8; 3] {
    [
        u8::try_from(x * 60).unwrap_or(0),
        u8::try_from(y * 60).unwrap_or(0),
        128,
    ]
}

/// A 4 x 4 opaque RGBA PNG: pixel `(x, y)` is [`pixel`] with alpha 255.
fn known_picture() -> Vec<u8> {
    let img = RgbaImage::from_fn(4, 4, |x, y| {
        let [r, g, b] = pixel(x, y);
        Rgba([r, g, b, 255])
    });
    encode(&DynamicImage::ImageRgba8(img))
}

/// A `w` x `h` opaque PNG of one colour.
fn flat_picture(w: u32, h: u32) -> Vec<u8> {
    encode(&DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        w,
        h,
        Rgba([9, 9, 9, 255]),
    )))
}

fn encode(img: &DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("encode");
    bytes
}

/// A half-block job for a picture of `bytes` in a `cols` by `rows` area.
fn half_block_job(bytes: Vec<u8>, cols: u16, rows: u16) -> Job {
    Job {
        ticket: 1,
        bytes: Arc::from(bytes),
        format: Format::Png,
        plan: Plan::HalfBlock,
        cols,
        rows,
        left: 0,
        visible_cols: 0,
        cell: (8, 16),
        id: 1,
        top: 0,
        visible: 0,
        overlay: None,
    }
}

#[test]
fn herdr_on_windows_has_no_graphics_and_draws_half_blocks() {
    let caps = herdr_caps(true);
    assert_eq!((caps.kitty, caps.sixel), (false, false));
    assert_eq!(plan(ImageMode::Auto, caps), Plan::HalfBlock);
    assert_eq!(plan(ImageMode::On, caps), Plan::HalfBlock);
    assert_eq!(
        plan(ImageMode::Off, caps),
        Plan::Text,
        "the setting off always gives text"
    );
}

#[test]
fn herdr_on_linux_keeps_kitty() {
    assert_eq!(plan(ImageMode::Auto, herdr_caps(false)), Plan::Kitty);
}

#[test]
fn a_terminal_without_colour_gets_the_text_placeholder() {
    let no_colour = Caps {
        kitty: false,
        sixel: false,
        color: false,
        truecolor: false,
    };
    assert_eq!(plan(ImageMode::Auto, no_colour), Plan::Text);
    assert_eq!(
        plan(ImageMode::On, no_colour),
        Plan::HalfBlock,
        "on asks for half blocks anyway"
    );
}

#[test]
fn a_known_4x4_picture_is_4_by_2_cells_with_its_pixels() {
    let ready = process(&half_block_job(known_picture(), 4, 2)).expect("the picture decodes");
    assert_eq!((ready.cols, ready.rows), (4, 2));
    let Body::Cells(cells) = ready.body else {
        panic!("half blocks are cells");
    };
    let expected: Vec<halfblock::Pixels> = (0..2)
        .flat_map(|row| (0..4).map(move |x| [pixel(x, 2 * row), pixel(x, 2 * row + 1)]))
        .collect();
    assert_eq!(
        cells, expected,
        "the upper pixel is the top row of the cell, the lower one the bottom"
    );

    let area = Rect::new(0, 0, 4, 2);
    let mut buf = Buffer::empty(area);
    halfblock::draw_window(
        &halfblock::Window {
            cells: &cells,
            cols: 4,
            top: 0,
            left: 0,
        },
        area,
        &mut buf,
        true,
    );
    for row in 0..2u16 {
        for x in 0..4u32 {
            let cell = &buf[(u16::try_from(x).unwrap_or(0), row)];
            let [top, bottom] = [pixel(x, 2 * u32::from(row)), pixel(x, 2 * u32::from(row) + 1)];
            assert_eq!(cell.symbol(), "▀");
            assert_eq!(cell.fg, Color::Rgb(top[0], top[1], top[2]));
            assert_eq!(cell.bg, Color::Rgb(bottom[0], bottom[1], bottom[2]));
        }
    }
}

#[test]
fn without_truecolor_the_same_cells_take_palette_indices() {
    let ready = process(&half_block_job(known_picture(), 4, 2)).expect("the picture decodes");
    let Body::Cells(cells) = ready.body else {
        panic!("half blocks are cells");
    };
    let area = Rect::new(0, 0, 4, 2);
    let mut buf = Buffer::empty(area);
    halfblock::draw_window(
        &halfblock::Window {
            cells: &cells,
            cols: 4,
            top: 0,
            left: 0,
        },
        area,
        &mut buf,
        false,
    );
    // Pixel (0, 0) is [0, 0, 128]: its nearest palette colour is the cube's (0, 0, 135), index 18.
    assert_eq!(buf[(0, 0)].fg, Color::Indexed(18));
}

#[test]
fn a_picture_is_scaled_to_its_cells_keeping_the_aspect_ratio() {
    // 40 x 8 pixels in 20 x 20 cells: 20 columns wide, and 2 rows (a cell is twice as tall as it is wide, so the
    // 40 x 8 picture is 20 cells by 2). Its pixel grid is 20 x 4, the same 5:1 ratio.
    let wide = process(&half_block_job(flat_picture(40, 8), 20, 20)).expect("decodes");
    assert_eq!((wide.cols, wide.rows), (20, 2));
    let Body::Cells(cells) = wide.body else {
        panic!("half blocks are cells");
    };
    assert_eq!(cells.len(), 20 * 2);

    // 10 x 40 pixels in 20 x 4 cells: 2 columns by 4 rows, a 2 x 8 pixel grid, the same 1:4 ratio.
    let tall = process(&half_block_job(flat_picture(10, 40), 20, 4)).expect("decodes");
    assert_eq!((tall.cols, tall.rows), (2, 4));
    let Body::Cells(cells) = tall.body else {
        panic!("half blocks are cells");
    };
    assert_eq!(cells.len(), 2 * 4);
}

#[test]
fn fit_keeps_the_picture_inside_the_box() {
    assert_eq!(fit(40, 8, 20, 20), (20, 2), "wider than tall: the width fills");
    assert_eq!(fit(10, 40, 20, 4), (2, 4), "taller than the box: the height fills");
    assert_eq!(fit(16, 16, 10, 10), (10, 5), "a square is half as many rows as columns");
}
