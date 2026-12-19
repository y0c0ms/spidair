//! Half-block fallback for terminals without graphics: each cell shows two stacked pixels, the upper one as the
//! foreground of `▀` and the lower one as its background. The colours are truecolor, or for a terminal without it the
//! nearest colour of the 256-colour palette.

use image::RgbImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

/// The upper and the lower pixel of one cell.
pub(super) type Pixels = [[u8; 3]; 2];

/// Cell colours of an image of `cols x 2*rows` pixels, row-major (`cols` cells per row).
pub(super) fn cells(img: &RgbImage) -> Vec<Pixels> {
    let (w, h) = img.dimensions();
    let mut out = Vec::with_capacity(usize::try_from(w * (h / 2)).unwrap_or(0));
    for y in 0..h / 2 {
        for x in 0..w {
            out.push([img.get_pixel(x, 2 * y).0, img.get_pixel(x, 2 * y + 1).0]);
        }
    }
    out
}

/// Draws the rows of `cells` (`cols` per row) from row `top` at the top-left of `area`, clipped to it. `truecolor` picks
/// 24-bit colours; otherwise each pixel takes its nearest 256-colour index (see [`ansi256`]).
pub(super) fn draw_window(cells: &[Pixels], cols: u16, top: u16, area: Rect, buf: &mut Buffer, truecolor: bool) {
    let cols = usize::from(cols);
    if cols == 0 {
        return;
    }
    let first = usize::from(top) * cols;
    for (i, [upper, lower]) in cells.iter().enumerate().skip(first) {
        let rel = i - first;
        let (Ok(dx), Ok(dy)) = (u16::try_from(rel % cols), u16::try_from(rel / cols)) else {
            continue;
        };
        if dx >= area.width || dy >= area.height {
            continue;
        }
        if let Some(cell) = buf.cell_mut((area.x + dx, area.y + dy)) {
            cell.set_symbol("▀")
                .set_style(Style::new().fg(colour(*upper, truecolor)).bg(colour(*lower, truecolor)));
        }
    }
}

fn colour(rgb: [u8; 3], truecolor: bool) -> Color {
    if truecolor {
        let [r, g, b] = rgb;
        Color::Rgb(r, g, b)
    } else {
        Color::Indexed(ansi256(rgb))
    }
}

/// The 256-colour palette index nearest to `rgb`: the 6x6x6 colour cube (16 to 231, levels 0, 95, 135, 175, 215, 255) or
/// the grey ramp (232 to 255, 8 to 238 in steps of 10), whichever is nearer. A tie goes to the cube.
pub(super) fn ansi256(rgb: [u8; 3]) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let [r, g, b] = rgb;
    let level = |c: u8| (0..6).min_by_key(|&i| c.abs_diff(LEVELS[i])).unwrap_or(0);
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube = [LEVELS[ri], LEVELS[gi], LEVELS[bi]];
    let cube_index = 16 + 36 * ri + 6 * gi + bi;
    let mean = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let step = (mean.saturating_sub(8) + 5) / 10;
    let grey_value = u8::try_from(8 + 10 * step.min(23)).unwrap_or(u8::MAX);
    let grey = [grey_value; 3];
    if squared_distance(rgb, grey) < squared_distance(rgb, cube) {
        u8::try_from(232 + step.min(23)).unwrap_or(u8::MAX)
    } else {
        u8::try_from(cube_index).unwrap_or(u8::MAX)
    }
}

fn squared_distance(a: [u8; 3], b: [u8; 3]) -> u32 {
    a.iter()
        .zip(b)
        .map(|(&x, y)| (i32::from(x) - i32::from(y)).unsigned_abs().pow(2))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_starts_at_the_given_row_and_clips_to_the_area() {
        // 2 cols x 2 rows; row 1 is the bottom pair.
        let px = |v: u8| [[v, v, v], [v + 1, v + 1, v + 1]];
        let cells = vec![px(10), px(20), px(30), px(40)];
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 3));
        draw_window(&cells, 2, 1, Rect::new(1, 1, 2, 1), &mut buf, true);
        assert_eq!(buf[(1, 1)].fg, Color::Rgb(30, 30, 30));
        assert_eq!(buf[(1, 1)].bg, Color::Rgb(31, 31, 31));
        assert_eq!(buf[(2, 1)].fg, Color::Rgb(40, 40, 40));
        assert_eq!(buf[(1, 2)].symbol(), " ", "nothing below the area");
        assert_eq!(buf[(0, 1)].symbol(), " ", "nothing left of the area");
    }

    #[test]
    fn palette_fallback_draws_the_nearest_256_colour_index() {
        let px = [[255, 0, 0], [0, 0, 255]];
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        draw_window(&[px], 1, 0, Rect::new(0, 0, 1, 1), &mut buf, false);
        assert_eq!(buf[(0, 0)].symbol(), "▀");
        assert_eq!(buf[(0, 0)].fg, Color::Indexed(196), "pure red is the cube's 196");
        assert_eq!(buf[(0, 0)].bg, Color::Indexed(21), "pure blue is the cube's 21");
    }

    #[test]
    fn ansi256_picks_cube_or_grey_ramp() {
        assert_eq!(ansi256([0, 0, 0]), 16, "black: the cube's corner");
        assert_eq!(ansi256([255, 255, 255]), 231, "white: the cube's far corner");
        assert_eq!(ansi256([255, 0, 0]), 196);
        assert_eq!(ansi256([8, 8, 8]), 232, "the grey ramp's first step");
        assert_eq!(
            ansi256([128, 128, 128]),
            244,
            "a grey between the cube's levels is on the ramp"
        );
        assert_eq!(
            ansi256([250, 250, 250]),
            231,
            "a near-white is the cube's white, not the ramp's 238"
        );
    }

    #[test]
    fn truecolor_keeps_the_pixels() {
        let px = [[1, 2, 3], [4, 5, 6]];
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        draw_window(&[px], 1, 0, Rect::new(0, 0, 1, 1), &mut buf, true);
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(1, 2, 3));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(4, 5, 6));
    }
}
