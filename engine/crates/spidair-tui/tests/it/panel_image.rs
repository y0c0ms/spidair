//! The panel image widget with a fake stream: generated JPEG and PNG frames go in through `set_source`, the drawn
//! buffer comes out, and the kitty escapes and half-block colours are checked byte for byte or pixel for pixel.

#![expect(clippy::expect_used, reason = "test helpers fail loudly on a broken escape")]

use std::io::Cursor;
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgb, RgbImage};
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::Color;
use spidair_tui::panel::image::{Caps, Format, ImageMode, ImageView, Plan, env_hint, plan};

const KITTY: Caps = Caps {
    kitty: true,
    sixel: false,
    color: true,
    truecolor: true,
};
const TRUECOLOR: Caps = Caps {
    kitty: false,
    sixel: false,
    color: true,
    truecolor: true,
};

fn encode(img: &RgbImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img.clone())
        .write_to(&mut out, format)
        .unwrap_or_else(|e| panic!("encode test frame: {e}"));
    out.into_inner()
}

fn png(img: &RgbImage) -> Vec<u8> {
    encode(img, ImageFormat::Png)
}

/// A frame whose top half is `top` and bottom half `bottom`.
fn halves(w: u32, h: u32, top: [u8; 3], bottom: [u8; 3]) -> RgbImage {
    RgbImage::from_fn(w, h, |_, y| Rgb(if y < h / 2 { top } else { bottom }))
}

/// Renders until the view has drawn something (a half-block cell, or a kitty placement queued out of band), or fails
/// after five seconds.
fn settle(view: &mut ImageView, area: Rect) -> Buffer {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut buf = Buffer::empty(area);
        let queued = view.render(area, &mut buf);
        if queued || buf[(area.x, area.y)].symbol() != " " || Instant::now() > deadline {
            return buf;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A buffer with an `x` in every cell, so a test sees which cells a render blanked.
fn filled(area: Rect) -> Buffer {
    let mut buf = Buffer::empty(area);
    for cell in &mut buf.content {
        cell.set_symbol("x");
    }
    buf
}

fn rgb(c: Color) -> (u8, u8, u8) {
    match c {
        Color::Rgb(r, g, b) => (r, g, b),
        other => panic!("not truecolour: {other:?}"),
    }
}

fn near(actual: (u8, u8, u8), want: (u8, u8, u8), tol: u8) -> bool {
    let d = |a: u8, b: u8| a.abs_diff(b) <= tol;
    d(actual.0, want.0) && d(actual.1, want.1) && d(actual.2, want.2)
}

#[test]
fn environment_hints_and_modes() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| (*v).to_owned())
    };
    assert!(env_hint(env(&[("TERM", "xterm-kitty")]), false).kitty);
    assert!(env_hint(env(&[("TERM_PROGRAM", "ghostty")]), false).kitty);
    assert!(!env_hint(env(&[("TERM", "xterm-256color")]), false).kitty);

    assert_eq!(ImageMode::parse("auto"), Some(ImageMode::Auto));
    assert_eq!(ImageMode::parse("on"), Some(ImageMode::On));
    assert_eq!(ImageMode::parse("off"), Some(ImageMode::Off));
    assert_eq!(ImageMode::parse("maybe"), None);

    assert_eq!(plan(ImageMode::Off, KITTY), Plan::Text);
    assert_eq!(plan(ImageMode::On, TRUECOLOR), Plan::HalfBlock);
    assert_eq!(plan(ImageMode::On, KITTY), Plan::Kitty);
    assert_eq!(plan(ImageMode::Auto, KITTY), Plan::Kitty);
    assert_eq!(plan(ImageMode::Auto, TRUECOLOR), Plan::HalfBlock);
    assert_eq!(plan(ImageMode::Auto, Caps::default()), Plan::Text);
}

#[test]
fn mode_off_yields_text() {
    let mut view = ImageView::with_caps(ImageMode::Off, KITTY);
    assert_eq!(view.plan(), Plan::Text);
    view.set_source(png(&halves(8, 8, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = Rect::new(0, 0, 20, 3);
    let mut buf = Buffer::empty(area);
    assert!(!view.render(area, &mut buf));
    let row: String = (0..20).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
    assert!(row.starts_with("[image]"), "{row:?}");
    assert_eq!(buf[(0, 0)].symbol(), "[");
    assert!(!buf.content.iter().any(|c| c.diff_option == CellDiffOption::Skip));
}

/// The kitty escapes in `text` as `(keys, payload)` pairs, without their `ESC _ G` and `ESC \\` framing; cursor
/// save/restore around them is skipped.
fn escapes(text: &str) -> Vec<(String, String)> {
    text.split("\x1b\\")
        .filter_map(|esc| esc.find("\x1b_G").map(|at| &esc[at + 3..]))
        .map(|body| {
            let (keys, data) = body.split_once(';').unwrap_or((body, ""));
            (keys.to_owned(), data.to_owned())
        })
        .collect()
}

/// The image id in the `a=t` escape of `text`.
fn transmitted_id(text: &str) -> String {
    let (keys, _) = escapes(text)
        .into_iter()
        .find(|(k, _)| k.starts_with("a=t,"))
        .expect("an a=t escape");
    keys.split(',')
        .find_map(|kv| kv.strip_prefix("i="))
        .expect("an i= key")
        .to_owned()
}

/// Takes the queued bytes and strips the cursor save/move/restore around them.
fn take_wrapped(view: &mut ImageView, x: u16, y: u16) -> String {
    let bytes = view.take_pending_write().expect("a queued kitty write");
    let text = String::from_utf8(bytes).expect("utf-8 escapes");
    let head = format!("\x1b7\x1b[{};{}H", y + 1, x + 1);
    let inner = text
        .strip_prefix(&head)
        .expect("cursor saved and moved to the area's top-left");
    inner.strip_suffix("\x1b8").expect("cursor restored").to_owned()
}

/// The kitty transmit payload of `chunks` (the `(keys, data)` pairs of an `a=t` transmit), base64-decoded and
/// zlib-inflated: the raw RGB the terminal stores.
fn inflated(chunks: &[(String, String)]) -> Vec<u8> {
    use base64::Engine as _;
    use std::io::Read as _;
    let data: String = chunks.iter().map(|(_, d)| d.as_str()).collect();
    let z = base64::engine::general_purpose::STANDARD
        .decode(data)
        .expect("base64 payload");
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&z[..])
        .read_to_end(&mut raw)
        .expect("zlib payload");
    raw
}

/// A frame of pseudo-random pixels: the zlib stream is large, so the transmit spans many chunks.
fn noise(w: u32, h: u32) -> RgbImage {
    let mut seed: u32 = 0x9e37_79b9;
    RgbImage::from_fn(w, h, |_, _| {
        let mut px = [0u8; 3];
        for c in &mut px {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *c = u8::try_from(seed & 0xff).unwrap_or(0);
        }
        Rgb(px)
    })
}

#[test]
fn kitty_transmission_is_zlib_chunked_then_placed_out_of_band() {
    // 200x200 fits 10 rows as 20x10 cells (cells are 1:2), so the picture is 200x200 px at 10x20 px cells: the frame is
    // already that size and goes through unchanged. Noise deflates to about 120 KB, dozens of 4096-byte chunks.
    let frame = noise(200, 200);
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&frame), Format::Png);
    let area = Rect::new(3, 2, 40, 10);
    let _ = settle(&mut view, area);
    let inner = take_wrapped(&mut view, 3, 2);
    let all = escapes(&inner);
    let (place, chunks) = all.split_last().expect("escapes");
    assert!(chunks.len() > 10, "got {} chunks", chunks.len());
    let id = transmitted_id(&inner);

    for (i, (keys, data)) in chunks.iter().enumerate() {
        let more = if i + 1 < chunks.len() { "m=1" } else { "m=0" };
        if i == 0 {
            assert_eq!(keys, &format!("a=t,f=24,o=z,s=200,v=200,i={id},q=2,{more}"));
        } else {
            assert_eq!(keys, more);
        }
        assert!(data.len() <= 4096);
    }
    // The stored pixels are the frame's own, unresampled (1:1 with the picture's pixels).
    assert_eq!(inflated(chunks), frame.as_raw().as_slice());
    // Placement last, after the data, with the image's cell size.
    assert_eq!(place.0, format!("a=p,i={id},p=1,c=20,r=10,C=1,q=2"));
    assert_eq!(place.1, "");

    assert_image_cells(&mut view, area);
}

/// Cells of the image are blank and not skipped; cells outside it are untouched.
fn assert_image_cells(view: &mut ImageView, area: Rect) {
    let mut buf = filled(area);
    assert!(view.render(area, &mut buf));
    for y in 2..12 {
        for x in 3..43 {
            let want = if x < 23 { " " } else { "x" };
            assert_eq!(buf[(x, y)].symbol(), want, "cell {x},{y}");
            assert_ne!(buf[(x, y)].diff_option, CellDiffOption::Skip);
        }
    }
}

#[test]
fn kitty_frame_at_the_panel_pixels_is_not_resampled() {
    // 120x40 cells of 10x20 px are 1200x800 px: a 1200x800 frame is sent as it is.
    let frame = halves(1200, 800, [12, 34, 56], [200, 100, 50]);
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&frame), Format::Png);
    let area = Rect::new(0, 0, 120, 40);
    let _ = settle(&mut view, area);
    let inner = take_wrapped(&mut view, 0, 0);
    let all = escapes(&inner);
    let (place, chunks) = all.split_last().expect("escapes");
    assert!(all[0].0.starts_with("a=t,f=24,o=z,s=1200,v=800,"), "{:?}", all[0].0);
    assert_eq!(inflated(chunks), frame.as_raw().as_slice());
    let placed = format!("a=p,i={},p=1,c=120,r=40,C=1,q=2", transmitted_id(&inner));
    assert_eq!(place.0, placed);
}

#[test]
fn kitty_frame_is_drawn_while_frames_stream_faster_than_they_decode() {
    // The browser column's frames come about every 250 ms and a debug decode of a 1200x800 frame takes about that
    // long: a result used to be superseded by the next frame every time, so nothing was ever drawn. Here a new frame
    // arrives every 2 ms, far faster than any decode: the view must still draw one.
    let frame = png(&halves(1200, 800, [12, 34, 56], [200, 100, 50]));
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    let area = Rect::new(0, 0, 120, 40);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut queued = None;
    while queued.is_none() && Instant::now() < deadline {
        view.set_source(frame.clone(), Format::Png);
        let mut buf = Buffer::empty(area);
        let _ = view.render(area, &mut buf);
        queued = view.take_pending_write();
        std::thread::sleep(Duration::from_millis(2));
    }
    let bytes = queued.expect("a kitty write while frames stream faster than they decode");
    let text = String::from_utf8(bytes).expect("utf-8 escapes");
    assert!(text.contains("a=t,f=24,o=z,s=1200,v=800,"), "{text:.120}");
    assert!(text.contains("a=p,i="), "the placement is written too");
}

#[test]
fn kitty_frame_is_scaled_to_the_column_pixels() {
    // A 1600x800 frame in 60x40 cells: fit gives 60x15 cells, so the picture is 600x300 px at 10x20 px cells.
    let frame = halves(1600, 800, [200, 200, 200], [10, 10, 10]);
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&frame), Format::Png);
    let _ = settle(&mut view, Rect::new(0, 0, 60, 40));
    let inner = take_wrapped(&mut view, 0, 0);
    let all = escapes(&inner);
    assert!(all[0].0.starts_with("a=t,f=24,o=z,s=600,v=300,"), "{:?}", all[0].0);
    let (place, chunks) = all.split_last().expect("escapes");
    assert_eq!(
        place.0,
        format!("a=p,i={},p=1,c=60,r=15,C=1,q=2", transmitted_id(&inner))
    );
    // Flat halves: the top is the light grey, the bottom the dark one, sampled at 600x300.
    let raw = inflated(chunks);
    assert_eq!(raw.len(), 600 * 300 * 3);
    assert_eq!(&raw[..3], &[200, 200, 200]);
    assert_eq!(&raw[raw.len() - 3..], &[10, 10, 10]);
}

#[test]
fn kitty_still_frame_only_re_places() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let area = Rect::new(0, 0, 8, 4);
    let _ = settle(&mut view, area);
    let first = take_wrapped(&mut view, 0, 0);
    assert!(first.contains("a=t,"), "first draw transmits");
    let id = transmitted_id(&first);

    // The same frame again: a placement only, same id, nothing re-transmitted.
    for _ in 0..2 {
        let mut again = Buffer::empty(area);
        assert!(view.render(area, &mut again), "a still frame still places the image");
        assert_eq!(again[(0, 0)].symbol(), " ", "cells stay blank");
        let text = take_wrapped(&mut view, 0, 0);
        assert!(!text.contains("a=t"), "no second transmit: {text:.60}");
        assert!(!text.contains("a=d"), "nothing deleted: {text:.60}");
        assert_eq!(text, format!("\x1b_Ga=p,i={id},p=1,c=8,r=4,C=1,q=2\x1b\\"));
    }
}

#[test]
fn kitty_placement_moves_with_the_area_without_retransmit() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let _ = settle(&mut view, Rect::new(0, 0, 8, 4));
    let _ = take_wrapped(&mut view, 0, 0);
    let moved = Rect::new(5, 7, 8, 4);
    let mut buf = Buffer::empty(moved);
    assert!(view.render(moved, &mut buf));
    let text = take_wrapped(&mut view, 5, 7);
    assert!(text.contains("a=p,") && !text.contains("a=t"), "{text:.80}");
}

#[test]
fn kitty_new_frame_retransmits_with_new_id_and_deletes_the_old() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    let area = Rect::new(0, 0, 8, 4);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let _ = settle(&mut view, area);
    let first = take_wrapped(&mut view, 0, 0);
    let old = transmitted_id(&first);

    view.set_source(png(&halves(16, 16, [200, 0, 0], [0, 200, 0])), Format::Png);
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !seen.contains("a=t,") && Instant::now() < deadline {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        if let Some(bytes) = view.take_pending_write() {
            seen.push_str(&String::from_utf8(bytes).expect("utf-8"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(seen.contains("a=t,"), "new frame transmitted");
    let new = transmitted_id(&seen);
    assert_ne!(new, old, "a new frame gets a new kitty id");
    assert!(
        seen.contains(&format!("\x1b_Ga=d,d=I,i={old},q=2\x1b\\")),
        "the old image is deleted: {seen:.120}"
    );
}

#[test]
fn take_pending_write_is_empty_until_a_kitty_draw() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(png(&halves(16, 16, [255, 0, 0], [0, 0, 255])), Format::Png);
    let _ = settle(&mut view, Rect::new(0, 0, 4, 2));
    assert!(
        view.take_pending_write().is_none(),
        "half blocks write through the buffer only"
    );
}

#[test]
fn halfblock_cells_carry_upper_and_lower_colours() {
    // 16x16 with red on top and blue below, drawn into 4 cols x 2 rows: each cell is 2 px tall, so cell row 0 is
    // red/red and cell row 1 is blue/blue.
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(png(&halves(16, 16, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = Rect::new(2, 1, 4, 2);
    let buf = settle(&mut view, area);
    assert_eq!(buf[(2, 1)].symbol(), "▀");
    assert_eq!(rgb(buf[(2, 1)].fg), (255, 0, 0));
    assert_eq!(rgb(buf[(2, 1)].bg), (255, 0, 0));
    assert_eq!(rgb(buf[(5, 2)].fg), (0, 0, 255));
    assert_eq!(rgb(buf[(5, 2)].bg), (0, 0, 255));
}

#[test]
fn halfblock_upper_and_lower_pixels_are_separate_colours() {
    // 2x4 px: rows red, green, blue, white. Into 2x2 cells each cell holds two pixel rows: the upper as fg, the
    // lower as bg.
    let img = RgbImage::from_fn(2, 4, |_, y| {
        Rgb([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]][y as usize])
    });
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(png(&img), Format::Png);
    let buf = settle(&mut view, Rect::new(0, 0, 2, 2));
    assert_eq!(rgb(buf[(0, 0)].fg), (255, 0, 0));
    assert_eq!(rgb(buf[(0, 0)].bg), (0, 255, 0));
    assert_eq!(rgb(buf[(1, 1)].fg), (0, 0, 255));
    assert_eq!(rgb(buf[(1, 1)].bg), (255, 255, 255));
}

#[test]
fn halfblock_downscale_averages_the_pixels_it_covers() {
    // 40x20 with 2-px black and white stripes across. Into 10x3 cells the half-block grid is 10 columns of 4 source
    // pixels: a box filter averages two black and two white into grey. A nearest sample would be pure black or white.
    let img = RgbImage::from_fn(40, 20, |x, _| {
        if (x / 2) % 2 == 0 {
            Rgb([0, 0, 0])
        } else {
            Rgb([255, 255, 255])
        }
    });
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(png(&img), Format::Png);
    let buf = settle(&mut view, Rect::new(0, 0, 10, 3));
    for x in 0..10 {
        for (name, (r, g, b)) in [("fg", rgb(buf[(x, 1)].fg)), ("bg", rgb(buf[(x, 1)].bg))] {
            for v in [r, g, b] {
                assert!(
                    v.abs_diff(128) <= 3,
                    "column {x} {name} is {v}, not the box average of 128"
                );
            }
        }
    }
}

#[test]
fn jpeg_frames_decode() {
    let frame = RgbImage::from_pixel(64, 64, Rgb([30, 200, 60]));
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(encode(&frame, ImageFormat::Jpeg), Format::Jpeg);
    let buf = settle(&mut view, Rect::new(0, 0, 6, 3));
    // JPEG is lossy: allow a tolerance.
    assert!(near(rgb(buf[(3, 1)].fg), (30, 200, 60), 12), "{:?}", buf[(3, 1)].fg);
    assert!(near(rgb(buf[(3, 1)].bg), (30, 200, 60), 12), "{:?}", buf[(3, 1)].bg);
}

#[test]
fn burst_shows_only_the_latest_frame() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    let area = Rect::new(0, 0, 4, 2);
    let colour = |i: u8| [i.wrapping_mul(20), 255 - i.wrapping_mul(20), 90];
    for i in 0..30u8 {
        view.set_source(png(&RgbImage::from_pixel(8, 8, Rgb(colour(i)))), Format::Png);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf); // renders keep the UI moving between frames
    }
    let want = colour(29);
    let drawn = |buf: &Buffer| (buf[(0, 0)].symbol() == "▀").then(|| rgb(buf[(0, 0)].fg));
    let matches_latest = |c: Option<(u8, u8, u8)>| c.is_some_and(|c| near(c, (want[0], want[1], want[2]), 6));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        if matches_latest(drawn(&buf)) || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // Once the newest frame is drawn, no older frame comes back.
    for _ in 0..20 {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        assert!(
            matches_latest(drawn(&buf)),
            "older frame {:?} after the newest",
            drawn(&buf)
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn undecodable_bytes_draw_nothing() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(b"not an image".to_vec(), Format::Png);
    let area = Rect::new(0, 0, 4, 2);
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        assert_eq!(buf[(0, 0)].symbol(), " ");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Median of `n` timed renders of an already-ready frame into a fresh 120x40 buffer, as ratatui does each draw.
#[cfg(not(debug_assertions))]
fn median_render(view: &mut ImageView, area: Rect, n: usize) -> Duration {
    let mut times: Vec<Duration> = (0..n)
        .map(|_| {
            let mut buf = Buffer::empty(area);
            let start = Instant::now();
            view.render(area, &mut buf);
            start.elapsed()
        })
        .collect();
    times.sort();
    times[n / 2]
}

#[cfg(not(debug_assertions))]
#[test]
fn ready_frame_renders_under_2ms_on_120x40() {
    let area = Rect::new(0, 0, 120, 40);
    let frame = png(&halves(1600, 1200, [200, 40, 40], [40, 40, 200]));
    for caps in [KITTY, TRUECOLOR] {
        let mut view = ImageView::with_caps(ImageMode::On, caps);
        view.set_source(frame.clone(), Format::Png);
        settle(&mut view, area);
        let median = median_render(&mut view, area, 101);
        eprintln!(
            "render of a ready frame ({:?}) on 120x40: median {median:?}",
            view.plan()
        );
        assert!(median < Duration::from_millis(2), "median {median:?}");
    }
}

#[test]
fn hide_queues_one_delete_for_the_drawn_image() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    let area = Rect::new(0, 0, 8, 4);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let _ = settle(&mut view, area);
    let id = transmitted_id(&take_wrapped(&mut view, 0, 0));

    view.hide();
    let queued = String::from_utf8(view.take_pending_write().expect("a delete is queued")).expect("utf-8");
    assert_eq!(
        queued,
        format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"),
        "exactly the delete of the drawn id"
    );
    assert_eq!(queued.matches("a=d,").count(), 1);

    view.hide();
    assert!(view.take_pending_write().is_none(), "a second hide queues nothing");
}

#[test]
fn render_after_hide_transmits_again() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    let area = Rect::new(0, 0, 8, 4);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let _ = settle(&mut view, area);
    let id = transmitted_id(&take_wrapped(&mut view, 0, 0));

    view.hide();
    let _ = view.take_pending_write();
    let mut buf = Buffer::empty(area);
    assert!(view.render(area, &mut buf), "the still frame is placed again");
    let text = take_wrapped(&mut view, 0, 0);
    assert!(text.contains("a=t,"), "transmitted again after hide: {text:.80}");
    assert_eq!(transmitted_id(&text), id, "same frame, same id");
    assert!(
        text.ends_with(&format!("a=p,i={id},p=1,c=8,r=4,C=1,q=2\x1b\\")),
        "placed: {text:.80}"
    );
}

#[test]
fn hide_without_a_kitty_image_queues_nothing() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_source(png(&halves(16, 16, [255, 0, 0], [0, 0, 255])), Format::Png);
    let _ = settle(&mut view, Rect::new(0, 0, 4, 2));
    view.hide();
    assert!(view.take_pending_write().is_none());
}

#[test]
fn plan_order_is_kitty_then_sixel_then_halfblock_then_text() {
    let sixel = Caps {
        kitty: false,
        sixel: true,
        color: true,
        truecolor: true,
    };
    let both = Caps {
        kitty: true,
        sixel: true,
        color: true,
        truecolor: true,
    };
    assert_eq!(plan(ImageMode::On, both), Plan::Kitty);
    assert_eq!(plan(ImageMode::Auto, both), Plan::Kitty);
    assert_eq!(plan(ImageMode::On, sixel), Plan::Sixel);
    assert_eq!(plan(ImageMode::Auto, sixel), Plan::Sixel);
    assert_eq!(plan(ImageMode::On, TRUECOLOR), Plan::HalfBlock);
    assert_eq!(plan(ImageMode::Auto, Caps::default()), Plan::Text);
    assert_eq!(plan(ImageMode::Off, both), Plan::Text);
}

#[test]
fn sixel_frame_is_drawn_at_the_panel_pixels_with_a_sixel_escape() {
    let sixel = Caps {
        kitty: false,
        sixel: true,
        color: true,
        truecolor: true,
    };
    // 120x40 cells of 10x20 px: the picture is 1200x800 px, sent as sixel at the area's top-left.
    let frame = halves(1200, 800, [12, 34, 56], [200, 100, 50]);
    let mut view = ImageView::with_caps(ImageMode::On, sixel);
    view.set_source(png(&frame), Format::Png);
    let area = Rect::new(0, 0, 120, 40);
    let buf = settle(&mut view, area);
    assert_eq!(buf[(0, 0)].symbol(), " ", "sixel cells are blank in the buffer");
    let out = String::from_utf8(view.take_pending_write().expect("a sixel draw")).expect("utf-8");
    assert!(out.starts_with("\x1b7\x1b[1;1H\x1bPq\"1;1;1200;800#"), "{out:.80}");
    assert!(out.ends_with("\x1b\\\x1b8"), "cursor restored after the picture");
    // Drawn once for this frame and area: a repaint queues nothing more.
    let mut again = filled(area);
    assert!(view.render(area, &mut again));
    assert!(view.take_pending_write().is_none());
    assert_eq!(again[(0, 0)].symbol(), " ", "the repaint blanks the picture's cells");
}

/// A 40x3 area: a 200x200 picture scrolls in it as 40x20 cells of 10x20 px (a 400x400 picture).
fn tall_picture_area() -> Rect {
    Rect::new(0, 0, 40, 3)
}

#[test]
fn by_default_the_picture_is_fitted_and_does_not_scroll() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_source(png(&halves(200, 200, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = tall_picture_area();
    let _ = settle(&mut view, area);
    let _ = take_wrapped(&mut view, 0, 0);
    assert_eq!(view.natural_rows(), Some(3), "fitted: 3 rows high, 6 columns wide");
    view.scroll_by(2);
    assert_eq!(view.top(), 0, "scroll_by does nothing when not scrolling");
    let mut buf = Buffer::empty(area);
    assert!(view.render(area, &mut buf));
    let text = take_wrapped(&mut view, 0, 0);
    assert!(
        text.contains(",c=6,r=3,C=1,q=2"),
        "the whole fitted picture: {text:.120}"
    );
}

#[test]
fn natural_size_is_the_area_width_at_the_aspect_height() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_scrolling(true);
    assert_eq!(view.natural_rows(), None, "no frame finished yet");
    view.set_source(png(&halves(200, 200, [255, 0, 0], [0, 0, 255])), Format::Png);
    let _ = settle(&mut view, tall_picture_area());
    assert_eq!(view.natural_rows(), Some(20));
    assert_eq!(view.top(), 0);
}

#[test]
fn scroll_by_clamps_at_zero_and_at_the_natural_height() {
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_scrolling(true);
    view.set_source(png(&halves(16, 16, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = Rect::new(0, 0, 4, 1);
    // Before a frame has finished there is no bottom: a positive delta does nothing.
    view.scroll_by(3);
    assert_eq!(view.top(), 0);
    let _ = settle(&mut view, area);
    assert_eq!(view.natural_rows(), Some(2));
    view.scroll_by(5);
    assert_eq!(view.top(), 1, "max_top is the natural 2 rows minus the 1 body row");
    view.scroll_by(-9);
    assert_eq!(view.top(), 0, "clamped at 0");
    view.scroll_by(1);
    view.scroll_by(i32::MAX);
    assert_eq!(view.top(), 1);
}

#[test]
fn kitty_scrolled_window_places_only_its_rows() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_scrolling(true);
    view.set_source(png(&halves(200, 200, [9, 9, 9], [200, 200, 200])), Format::Png);
    let area = tall_picture_area();
    let _ = settle(&mut view, area);
    let first = take_wrapped(&mut view, 0, 0);
    let id = transmitted_id(&first);

    view.scroll_by(2);
    assert_eq!(view.top(), 2);
    let mut buf = Buffer::empty(area);
    assert!(view.render(area, &mut buf), "the window is placed");
    for y in 0..3 {
        for x in 0..40 {
            assert_eq!(buf[(x, y)].symbol(), " ", "cell ({x}, {y}) of the image is blank");
        }
    }
    // Rows 2..5 of the 20-row picture: y = 2 * 20 px, h = 3 * 20 px, the full 40 cells * 10 px wide.
    let text = take_wrapped(&mut view, 0, 0);
    assert_eq!(
        text,
        format!("\x1b_Ga=p,i={id},p=1,c=40,r=3,x=0,y=40,w=400,h=60,C=1,q=2\x1b\\"),
    );
    let rows = text.split(',').find(|kv| kv.starts_with("r=")).expect("r=");
    assert_eq!(rows, "r=3");
    assert!(text.contains(",y=40,"), "{text}");
}

#[test]
fn kitty_window_with_no_rows_deletes_and_the_next_draw_retransmits() {
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_scrolling(true);
    view.set_source(png(&halves(16, 16, [1, 2, 3], [4, 5, 6])), Format::Png);
    let area = Rect::new(0, 0, 8, 4);
    let _ = settle(&mut view, area);
    let id = transmitted_id(&take_wrapped(&mut view, 0, 0));

    // A zero-row area leaves no window: the image is removed from the terminal.
    let gone = Rect::new(0, 0, 8, 0);
    let mut buf = Buffer::empty(gone);
    assert!(!view.render(gone, &mut buf));
    let deleted = String::from_utf8(view.take_pending_write().expect("a delete")).expect("utf-8");
    assert_eq!(deleted, format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"));

    // The next draw transmits it again, under the same id, and places it.
    let mut again = Buffer::empty(area);
    assert!(view.render(area, &mut again));
    let text = take_wrapped(&mut view, 0, 0);
    assert!(text.contains("a=t,"), "re-transmitted: {text:.80}");
    assert_eq!(transmitted_id(&text), id);
}

#[test]
fn halfblock_scrolled_window_draws_natural_row_one_at_the_area_top() {
    // 16x16 red over blue in 4 columns: 2 natural rows, row 0 red and row 1 blue.
    let mut view = ImageView::with_caps(ImageMode::On, TRUECOLOR);
    view.set_scrolling(true);
    view.set_source(png(&halves(16, 16, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = Rect::new(2, 1, 4, 1);
    let _ = settle(&mut view, area);
    view.scroll_by(1);
    assert_eq!(view.top(), 1);

    let outer = Rect::new(0, 0, 10, 4);
    let mut buf = Buffer::empty(outer);
    assert!(!view.render(area, &mut buf), "half blocks draw through the buffer only");
    for x in 2..6 {
        assert_eq!(buf[(x, 1)].symbol(), "▀");
        assert_eq!(rgb(buf[(x, 1)].fg), (0, 0, 255), "natural row 1 is blue");
        assert_eq!(rgb(buf[(x, 1)].bg), (0, 0, 255), "natural row 1 is blue");
    }
    for y in 0..4 {
        for x in 0..10 {
            if area.contains((x, y).into()) {
                continue;
            }
            assert_eq!(buf[(x, y)].symbol(), " ", "({x}, {y}) is outside the area");
            assert_eq!(buf[(x, y)].fg, Color::Reset, "({x}, {y}) is outside the area");
        }
    }
}

/// Polls `view` until it queues a sixel picture, collecting the bytes it writes (up to five seconds).
fn sixel_after_scroll(view: &mut ImageView, area: Rect) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = String::new();
    while !out.contains("\x1bPq") && Instant::now() < deadline {
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        if let Some(bytes) = view.take_pending_write() {
            out.push_str(&String::from_utf8(bytes).expect("utf-8"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    out
}

#[test]
fn sixel_window_is_encoded_for_its_rows_and_a_move_asks_for_a_repaint() {
    let sixel = Caps {
        kitty: false,
        sixel: true,
        color: true,
        truecolor: true,
    };
    // 80x160 px at 10x20 px cells: 8 natural rows. Red above row 4, blue from it on (the halves split at 80 px).
    let mut view = ImageView::with_caps(ImageMode::On, sixel);
    view.set_scrolling(true);
    view.set_source(png(&halves(80, 160, [255, 0, 0], [0, 0, 255])), Format::Png);
    let area = Rect::new(0, 0, 8, 3);
    let buf = settle(&mut view, area);
    assert_eq!(buf[(0, 0)].symbol(), " ", "sixel cells are blank");
    let first = String::from_utf8(view.take_pending_write().expect("the first window")).expect("utf-8");
    assert!(first.contains("\x1bPq\"1;1;80;60#"), "rows 0..3 are 60 px: {first:.60}");
    assert!(first.contains("#180;2;100;0;0"), "the first window is red");
    assert!(!view.take_full_repaint(), "the first picture moves nothing");

    // Rows 4..7 are the blue half: the window is re-encoded from the cropped rows only.
    view.scroll_by(4);
    assert_eq!(view.top(), 4);
    let second = sixel_after_scroll(&mut view, area);
    assert!(second.contains("\x1bPq\"1;1;80;60#"), "cropped to 3 rows: {second:.60}");
    assert!(second.contains("#5;2;0;0;100"), "the window is blue");
    assert!(!second.contains("#180;"), "no red in the window: {second:.200}");

    assert!(view.take_full_repaint(), "the picture moved: a full repaint is needed");
    assert!(!view.take_full_repaint(), "true only once");
}

#[test]
fn kitty_window_in_the_frame_still_places_the_same_id() {
    // Scroll then draw again with no change: the placement is re-sent with the same id and its window.
    let mut view = ImageView::with_caps(ImageMode::On, KITTY);
    view.set_scrolling(true);
    view.set_source(png(&halves(200, 200, [9, 9, 9], [200, 200, 200])), Format::Png);
    let area = tall_picture_area();
    let _ = settle(&mut view, area);
    let id = transmitted_id(&take_wrapped(&mut view, 0, 0));
    view.scroll_by(5);
    let mut buf = Buffer::empty(area);
    assert!(view.render(area, &mut buf));
    let text = take_wrapped(&mut view, 0, 0);
    assert!(!text.contains("a=t"), "no re-transmit for a scroll: {text:.80}");
    assert!(
        text.starts_with(&format!("\x1b_Ga=p,i={id},p=1,c=40,r=3,x=0,y=100,")),
        "{text:.120}"
    );
    // A second draw with nothing changed writes the same placement again.
    let mut again = Buffer::empty(area);
    assert!(view.render(area, &mut again));
    assert_eq!(take_wrapped(&mut view, 0, 0), text);
}

/// A new view takes over from one that drew a sixel picture in the same place (a zoom or a pan of a PDF page): its own
/// picture is sent, though both are their view's first.
#[test]
fn a_sixel_view_that_takes_over_sends_its_picture() {
    let sixel = Caps {
        kitty: false,
        sixel: true,
        color: true,
        truecolor: true,
    };
    let area = Rect::new(0, 0, 8, 3);
    let view_of = |colour| {
        let mut view = ImageView::with_caps(ImageMode::On, sixel);
        view.set_source(png(&halves(80, 60, colour, colour)), Format::Png);
        view
    };
    let mut old = view_of([255, 0, 0]);
    settle(&mut old, area);
    assert!(old.take_pending_write().is_some(), "the first picture");

    let mut new = view_of([0, 0, 255]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !new.prepare(area) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    new.take_over(&mut old);
    let mut buf = Buffer::empty(area);
    new.render(area, &mut buf);
    let sent = new.take_pending_write().expect("the new picture is sent");
    assert!(
        String::from_utf8_lossy(&sent).contains("#5;2;0;0;100"),
        "it is the blue one"
    );
}
