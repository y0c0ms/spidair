//! Half-block fallback for terminals without graphics: each cell shows two stacked pixels, the upper one as the
//! foreground of `▀` and the lower one as its background (truecolor).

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

/// Draws the rows of `cells` (`cols` per row) from row `top` at the top-left of `area`, clipped to it.
pub(super) fn draw_window(cells: &[Pixels], cols: u16, top: u16, area: Rect, buf: &mut Buffer) {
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
                .set_style(Style::new().fg(rgb(*upper)).bg(rgb(*lower)));
        }
    }
}

fn rgb([r, g, b]: [u8; 3]) -> Color {
    Color::Rgb(r, g, b)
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
        draw_window(&cells, 2, 1, Rect::new(1, 1, 2, 1), &mut buf);
        assert_eq!(buf[(1, 1)].fg, Color::Rgb(30, 30, 30));
        assert_eq!(buf[(1, 1)].bg, Color::Rgb(31, 31, 31));
        assert_eq!(buf[(2, 1)].fg, Color::Rgb(40, 40, 40));
        assert_eq!(buf[(1, 2)].symbol(), " ", "nothing below the area");
        assert_eq!(buf[(0, 1)].symbol(), " ", "nothing left of the area");
    }
}
