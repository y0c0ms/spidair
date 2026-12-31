//! Puts the pictures of several windows together to one, and tells what changed.

use crate::{Frame, Span};

/// The picture of a window: 4 bytes a pixel (blue, green, red, opacity; the colours are multiplied by the opacity already).
#[derive(Debug, Clone, Default)]
pub(crate) struct Layer {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pixels: Vec<u8>,
}

/// The layers over each other, the back one first, as large as that one.
pub(crate) fn compose(layers: &[Layer]) -> Frame {
    let Some((back, front)) = layers.split_first() else {
        return Frame::default();
    };
    let mut frame = Frame::new(back.width, back.height);
    if let Some(whole) = frame.whole() {
        frame.put(whole, &back.pixels);
    }
    for layer in front {
        blend(&mut frame, layer);
    }
    frame
}

/// `layer` at another size: each pixel of the result is picked between the pixels around it (bilinear). Used when the browser
/// window is wider than the column, since it has a least width.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates within the picture: the fractions are clamped to 0..1 first"
)]
pub(crate) fn scale(layer: &Layer, (to_width, to_height): (u32, u32)) -> Layer {
    if (layer.width, layer.height) == (to_width, to_height) {
        return layer.clone();
    }
    let mut pixels = Vec::with_capacity(to_width as usize * to_height as usize * 4);
    let along = |at: u32, to: u32, from: u32| (f64::from(at) + 0.5) * f64::from(from) / f64::from(to.max(1)) - 0.5;
    for y in 0..to_height {
        for x in 0..to_width {
            let (sx, sy) = (along(x, to_width, layer.width), along(y, to_height, layer.height));
            let (x0, y0) = (sx.floor().max(0.0), sy.floor().max(0.0));
            let (fx, fy) = ((sx - x0).clamp(0.0, 1.0), (sy - y0).clamp(0.0, 1.0));
            let (x0, y0) = (x0 as u32, y0 as u32);
            let (x1, y1) = (
                (x0 + 1).min(layer.width.saturating_sub(1)),
                (y0 + 1).min(layer.height.saturating_sub(1)),
            );
            let at = |x: u32, y: u32| -> [u8; 4] {
                let base = (y as usize * layer.width as usize + x as usize) * 4;
                layer
                    .pixels
                    .get(base..base + 4)
                    .map_or([0; 4], |p| [p[0], p[1], p[2], p[3]])
            };
            let (p00, p10, p01, p11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
            let pixel: [u8; 4] = std::array::from_fn(|part| {
                let top = f64::from(p00[part]) * (1.0 - fx) + f64::from(p10[part]) * fx;
                let bottom = f64::from(p01[part]) * (1.0 - fx) + f64::from(p11[part]) * fx;
                (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8
            });
            pixels.extend_from_slice(&pixel);
        }
    }
    Layer {
        left: 0,
        top: 0,
        width: to_width,
        height: to_height,
        pixels,
    }
}

/// The pixel of the browser's window that the column shows at `at`: the column is `display` pixels, the window's picture
/// `picture`, whatever size the window was asked to have. Before there is a picture it is the column's own pixel.
pub(crate) fn to_window(at: (i32, i32), display: (i32, i32), picture: (i32, i32)) -> (i32, i32) {
    let along = |at: i32, display: i32, picture: i32| match picture {
        0 => at,
        _ => at * picture / display.max(1),
    };
    (along(at.0, display.0, picture.0), along(at.1, display.1, picture.1))
}

/// Draws `layer` over the picture; what is outside of it is cut off.
fn blend(frame: &mut Frame, layer: &Layer) {
    let columns = visible(layer.left, layer.width, frame.width());
    let Some(first) = i64::from(layer.left)
        .checked_add(i64::from(columns.0))
        .and_then(|x| u32::try_from(x).ok())
    else {
        return;
    };
    let width = columns.1.saturating_sub(columns.0);
    let rows = visible(layer.top, layer.height, frame.height());
    if width == 0 {
        return;
    }
    let mut line = Vec::with_capacity(width as usize * 4);
    for row in rows.0..rows.1 {
        let at = (row as usize * layer.width as usize + columns.0 as usize) * 4;
        let Some(over) = layer.pixels.get(at..at + width as usize * 4) else {
            return;
        };
        let Ok(y) = u32::try_from(i64::from(layer.top) + i64::from(row)) else {
            continue;
        };
        line.clear();
        let under = frame.row(y, first, width).as_chunks::<4>().0;
        for (over, under) in over.as_chunks::<4>().0.iter().zip(under) {
            line.extend_from_slice(&mix(*over, *under));
        }
        let span = Span {
            x: first,
            y,
            width,
            height: 1,
        };
        frame.put(span, &line);
    }
}

/// The part of `length` pixels from `start` on that is within `0..end`, counted from the start of them.
fn visible(start: i32, length: u32, end: u32) -> (u32, u32) {
    let within = |at: i64| u32::try_from(at.clamp(0, i64::from(length))).unwrap_or(0);
    let start = i64::from(start);
    (within(-start), within(i64::from(end) - start))
}

/// One pixel over another.
fn mix(over: [u8; 4], under: [u8; 4]) -> [u8; 4] {
    let clear = 255 - u16::from(over[3]);
    std::array::from_fn(|part| {
        let under = (u16::from(under[part]) * clear + 127) / 255;
        u8::try_from(u16::from(over[part]) + under).unwrap_or(u8::MAX)
    })
}

/// The smallest rectangle over all pixels that differ; all of `now` when it has another size.
pub(crate) fn difference(before: &Frame, now: &Frame) -> Option<Span> {
    if (before.width(), before.height()) != (now.width(), now.height()) {
        return now.whole();
    }
    let width = now.width();
    let differs = |y: &u32| before.row(*y, 0, width) != now.row(*y, 0, width);
    let top = (0..now.height()).find(differs)?;
    let bottom = (top..now.height()).rev().find(differs)? + 1;
    let (mut left, mut right) = (width, 0);
    for y in (top..bottom).filter(differs) {
        let pairs = || {
            let before = before.row(y, 0, width).as_chunks::<4>().0.iter();
            before.zip(now.row(y, 0, width).as_chunks::<4>().0)
        };
        let count = |pixels: usize| u32::try_from(pixels).unwrap_or(width);
        left = left.min(count(pairs().take_while(|(before, now)| before == now).count()));
        right = right.max(width - count(pairs().rev().take_while(|(before, now)| before == now).count()));
    }
    Some(Span {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(left: i32, top: i32, (width, height): (u32, u32), pixel: [u8; 4]) -> Layer {
        Layer {
            left,
            top,
            width,
            height,
            pixels: pixel.repeat((width * height) as usize),
        }
    }

    /// The first byte of each pixel, row by row.
    fn blues(frame: &Frame) -> Vec<Vec<u8>> {
        let row = |y| frame.row(y, 0, frame.width()).iter().step_by(4).copied().collect();
        (0..frame.height()).map(row).collect()
    }

    #[test]
    fn a_menu_lies_over_the_page_and_is_cut_at_its_edges() {
        let page = layer(0, 0, (4, 3), [10, 0, 0, 255]);
        let menu = |left, top| layer(left, top, (2, 2), [90, 0, 0, 255]);
        let with = |menu: Layer| blues(&compose(&[page.clone(), menu]));
        assert_eq!(with(menu(1, 1)), [[10, 10, 10, 10], [10, 90, 90, 10], [10, 90, 90, 10]]);
        assert_eq!(with(menu(3, 2)), [[10; 4], [10; 4], [10, 10, 10, 90]]);
        assert_eq!(with(menu(-1, -1)), [[90, 10, 10, 10], [10; 4], [10; 4]]);
        for outside in [
            menu(4, 0),
            menu(0, 3),
            menu(-2, 0),
            menu(0, -2),
            menu(i32::MIN, i32::MAX),
        ] {
            assert_eq!(with(outside), [[10; 4]; 3]);
        }
        assert_eq!(compose(&[]), Frame::default());
    }

    #[test]
    fn a_shadow_lets_the_page_through() {
        let page = layer(0, 0, (1, 1), [200, 200, 200, 255]);
        let shadow = layer(0, 0, (1, 1), [0, 0, 0, 51]);
        assert_eq!(blues(&compose(&[page.clone(), shadow])), [[160]]);
        let clear = layer(0, 0, (1, 1), [0; 4]);
        assert_eq!(blues(&compose(&[page, clear])), [[200]]);
    }

    #[test]
    fn only_what_differs_changed() {
        let before = compose(&[layer(0, 0, (6, 5), [1, 1, 1, 255])]);
        assert_eq!(difference(&before, &before.clone()), None);
        let mut now = before.clone();
        let dot = |x, y| Span {
            x,
            y,
            width: 1,
            height: 1,
        };
        now.put(dot(4, 1), &[9; 4]);
        assert_eq!(difference(&before, &now), Some(dot(4, 1)));
        now.put(dot(2, 3), &[9; 4]);
        let both = Span {
            x: 2,
            y: 1,
            width: 3,
            height: 3,
        };
        assert_eq!(difference(&before, &now), Some(both));
        let smaller = compose(&[layer(0, 0, (6, 4), [1, 1, 1, 255])]);
        assert_eq!(difference(&before, &smaller), smaller.whole(), "another size");
    }
}

#[cfg(test)]
mod scale_tests {
    use super::*;

    #[test]
    fn a_wider_window_is_scaled_to_the_column() {
        let mut layer = Layer {
            left: 0,
            top: 0,
            width: 4,
            height: 2,
            pixels: Vec::new(),
        };
        for y in 0..2 {
            for x in 0..4 {
                let blue = 200 * u8::from(x >= 2);
                layer
                    .pixels
                    .extend_from_slice(&[blue, 0, u8::try_from(y * 100).unwrap_or(0), 255]);
            }
        }
        let small = scale(&layer, (2, 1));
        assert_eq!((small.width, small.height), (2, 1));
        let at = |x: usize| small.pixels[x * 4];
        assert!(at(0) < 60 && at(1) > 140, "{:?}", small.pixels);
        assert_eq!(scale(&layer, (4, 2)).pixels, layer.pixels, "the same size is the same");
    }

    /// At a scale of 150 % Chrome's window is 750 pixels wide at least, more than the 520 it was asked for.
    #[test]
    fn a_click_lands_on_the_pixel_the_scaled_picture_shows() {
        assert_eq!(to_window((200, 100), (400, 600), (750, 600)), (375, 100));
        assert_eq!(to_window((480, 599), (600, 600), (750, 600)), (600, 599));
        assert_eq!(to_window((31, 7), (800, 600), (800, 600)), (31, 7));
        assert_eq!(to_window((31, 7), (800, 600), (0, 0)), (31, 7), "no picture yet");
    }
}
