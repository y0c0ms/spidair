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
