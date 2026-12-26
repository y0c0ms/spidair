//! Half-block fallback for terminals without graphics: each cell shows two stacked pixels, the upper one as the
//! foreground of `▀` and the lower one as its background. The colours are truecolor, or for a terminal without it the
//! nearest colour of the 256-colour palette.

use image::{RgbImage, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

/// The levels of each colour in the palette's 6x6x6 cube.
const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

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

/// The window of cells to draw: `cols` cells per row, starting at column `left` and row `top`.
pub(super) struct Window<'a> {
    pub(super) cells: &'a [Pixels],
    pub(super) cols: u16,
    pub(super) top: u16,
    pub(super) left: u16,
}

/// Draws `window` at the top-left of `area`, clipped to it. `truecolor` picks 24-bit colours; otherwise each pixel
/// takes its nearest 256-colour index (see [`ansi256`]).
pub(super) fn draw_window(window: &Window<'_>, area: Rect, buf: &mut Buffer, truecolor: bool) {
    let cols = usize::from(window.cols);
    if cols == 0 {
        return;
    }
    let left = usize::from(window.left);
    for dy in 0..area.height {
        let row = usize::from(window.top) + usize::from(dy);
        let Some(base) = row.checked_mul(cols) else {
            break;
        };
        if base >= window.cells.len() {
            break;
        }
        for dx in 0..area.width {
            let col = left + usize::from(dx);
            if col >= cols {
                break;
            }
            let Some([upper, lower]) = window.cells.get(base + col) else {
                break;
            };
            if let Some(cell) = buf.cell_mut((area.x + dx, area.y + dy)) {
                cell.set_symbol("▀")
                    .set_style(Style::new().fg(colour(*upper, truecolor)).bg(colour(*lower, truecolor)));
            }
        }
    }
}

/// Draws the pixels `src` (x, y, width, height, in pixels of a picture of `cell` pixels per cell) of `window`'s cells
/// stretched over `area`: each cell takes the picture's cell nearest to its middle.
pub(super) fn draw_part(
    window: &Window<'_>,
    cell: (u16, u16),
    src: [f32; 4],
    area: Rect,
    buf: &mut Buffer,
    truecolor: bool,
) {
    let cols = usize::from(window.cols);
    let nearest = |start: f32, len: f32, i: u16, n: u16, cell_px: u16| {
        let at = (start + len * (f32::from(i) + 0.5) / f32::from(n.max(1))) / f32::from(cell_px.max(1));
        floor_index(at)
    };
    for pos in area.positions() {
        let col = nearest(src[0], src[2], pos.x - area.x, area.width, cell.0);
        let row = nearest(src[1], src[3], pos.y - area.y, area.height, cell.1);
        let pixels = if col < cols {
            window.cells.get(row * cols + col)
        } else {
            None
        };
        if let (Some([upper, lower]), Some(cell)) = (pixels, buf.cell_mut(pos)) {
            cell.set_symbol("▀")
                .set_style(Style::new().fg(colour(*upper, truecolor)).bg(colour(*lower, truecolor)));
        }
    }
}

/// A position as an index: rounded down, 0 for a negative one.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a cell position on the screen: small, and clamped to 0"
)]
fn floor_index(at: f32) -> usize {
    at.max(0.0) as usize
}

/// Lays `overlay` (one pixel per column, two per row of `area`) over the half blocks already drawn in `area`.
pub(super) fn blend(overlay: &RgbaImage, area: Rect, buf: &mut Buffer, truecolor: bool) {
    for pos in area.positions() {
        let (x, y) = (u32::from(pos.x - area.x), 2 * u32::from(pos.y - area.y));
        let (Some(upper), Some(lower)) = (overlay.get_pixel_checked(x, y), overlay.get_pixel_checked(x, y + 1)) else {
            continue;
        };
        if upper.0[3] == 0 && lower.0[3] == 0 {
            continue;
        }
        if let Some(cell) = buf.cell_mut(pos).filter(|cell| cell.symbol() == "▀") {
            let (fg, bg) = (over(upper.0, rgb_of(cell.fg)), over(lower.0, rgb_of(cell.bg)));
            cell.set_style(Style::new().fg(colour(fg, truecolor)).bg(colour(bg, truecolor)));
        }
    }
}

/// `top` (with alpha) over the opaque `under`.
pub(super) fn over(top: [u8; 4], under: [u8; 3]) -> [u8; 3] {
    let alpha = u16::from(top[3]);
    std::array::from_fn(|i| {
        let mixed = (u16::from(top[i]) * alpha + u16::from(under[i]) * (255 - alpha) + 127) / 255;
        u8::try_from(mixed).unwrap_or(u8::MAX)
    })
}

/// The red, green and blue of a colour this module drew (see [`colour`]).
fn rgb_of(colour: Color) -> [u8; 3] {
    match colour {
        Color::Rgb(r, g, b) => [r, g, b],
        Color::Indexed(n @ 16..=231) => {
            let n = n - 16;
            [n / 36, n / 6 % 6, n % 6].map(|level| LEVELS[usize::from(level)])
        }
        Color::Indexed(n @ 232..) => [8 + 10 * (n - 232); 3],
        _ => [255; 3],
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
    fn an_overlay_is_blended_over_the_half_blocks_and_leaves_the_rest() {
        let area = Rect::new(0, 0, 2, 1);
        for truecolor in [true, false] {
            let mut buf = Buffer::empty(area);
            let cells = vec![[[255; 3]; 2]; 2];
            draw_window(
                &Window {
                    cells: &cells,
                    cols: 2,
                    top: 0,
                    left: 0,
                },
                area,
                &mut buf,
                truecolor,
            );
            let mut overlay = RgbaImage::new(2, 2);
            overlay.put_pixel(0, 1, image::Rgba([255, 0, 0, 255]));
            blend(&overlay, area, &mut buf, truecolor);
            assert_eq!(rgb_of(buf[(0, 0)].fg), [255; 3], "the upper pixel is not covered");
            assert_eq!(rgb_of(buf[(0, 0)].bg), [255, 0, 0], "the lower one is");
            assert_eq!(rgb_of(buf[(1, 0)].bg), [255; 3], "the next cell is not");
        }
        assert_eq!(over([0, 0, 0, 128], [200, 200, 200]), [100, 100, 100], "half of it");
    }

    #[test]
    fn a_part_stretched_over_twice_the_cells_repeats_its_pixels() {
        let px = |v: u8| [[v; 3], [v; 3]];
        let cells = vec![px(10), px(20)];
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        let window = Window {
            cells: &cells,
            cols: 2,
            top: 0,
            left: 0,
        };
        draw_part(&window, (10, 20), [0.0, 0.0, 20.0, 20.0], area, &mut buf, true);
        let reds: Vec<u8> = (0..4).map(|x| rgb_of(buf[(x, 0)].fg)[0]).collect();
        assert_eq!(reds, [10, 10, 20, 20]);
    }

    #[test]
    fn window_starts_at_the_given_row_and_clips_to_the_area() {
        // 2 cols x 2 rows; row 1 is the bottom pair.
        let px = |v: u8| [[v, v, v], [v + 1, v + 1, v + 1]];
        let cells = vec![px(10), px(20), px(30), px(40)];
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 3));
        draw_window(
            &Window {
                cells: &cells,
                cols: 2,
                top: 1,
                left: 0,
            },
            Rect::new(1, 1, 2, 1),
            &mut buf,
            true,
        );
        assert_eq!(buf[(1, 1)].fg, Color::Rgb(30, 30, 30));
        assert_eq!(buf[(1, 1)].bg, Color::Rgb(31, 31, 31));
        assert_eq!(buf[(2, 1)].fg, Color::Rgb(40, 40, 40));
        assert_eq!(buf[(1, 2)].symbol(), " ", "nothing below the area");
        assert_eq!(buf[(0, 1)].symbol(), " ", "nothing left of the area");
    }

    #[test]
    fn window_starts_at_the_given_column_and_clips_at_the_picture_edge() {
        // 2 cols x 2 rows; column 1 is the right one.
        let px = |v: u8| [[v, v, v], [v + 1, v + 1, v + 1]];
        let cells = vec![px(10), px(20), px(30), px(40)];
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 2));
        draw_window(
            &Window {
                cells: &cells,
                cols: 2,
                top: 0,
                left: 1,
            },
            Rect::new(0, 0, 3, 2),
            &mut buf,
            true,
        );
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(20, 20, 20), "column 1 at the area's left");
        assert_eq!(buf[(1, 0)].symbol(), " ", "past the picture's right edge");
        assert_eq!(buf[(2, 0)].symbol(), " ", "past the picture's right edge");
    }

    #[test]
    fn palette_fallback_draws_the_nearest_256_colour_index() {
        let px = [[255, 0, 0], [0, 0, 255]];
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        draw_window(
            &Window {
                cells: &[px],
                cols: 1,
                top: 0,
                left: 0,
            },
            Rect::new(0, 0, 1, 1),
            &mut buf,
            false,
        );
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
        draw_window(
            &Window {
                cells: &[px],
                cols: 1,
                top: 0,
                left: 0,
            },
            Rect::new(0, 0, 1, 1),
            &mut buf,
            true,
        );
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(1, 2, 3));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(4, 5, 6));
    }
}
