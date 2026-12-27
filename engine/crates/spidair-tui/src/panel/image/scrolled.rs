//! The height of a picture that scrolls. It is as wide as the area and as high as its shape gives on the terminal's real
//! cell, so a picture that was made for that cell is not stretched, and what is laid over it stays on it.

/// The rows an image of `w x h` pixels takes `cols` cells wide, with cells of `cell` pixels. 0 when a side is 0.
pub(super) fn scrolled_rows(w: u32, h: u32, cols: u16, cell: (u16, u16)) -> u16 {
    let tall = u64::from(w) * u64::from(cell.1);
    let pixels = u64::from(h) * u64::from(cols) * u64::from(cell.0);
    (pixels + tall / 2)
        .checked_div(tall)
        .map_or(0, |rows| u16::try_from(rows.max(1)).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, RgbImage};

    use super::super::{Format, Job, Plan, process};
    use super::*;

    #[test]
    fn a_page_picture_made_for_the_cell_is_not_stretched() {
        // A letter page fitted to 80 cells of 9 x 20 pixels, as the PDF helper renders it: 47 rows of 20 pixels.
        let mut bytes = Cursor::new(Vec::new());
        RgbImage::new(720, 940)
            .write_to(&mut bytes, ImageFormat::Png)
            .expect("a PNG");
        let ready = process(&Job {
            ticket: 1,
            bytes: bytes.into_inner().into(),
            format: Format::Png,
            plan: Plan::Kitty,
            cols: 80,
            rows: u16::MAX,
            left: 0,
            visible_cols: 0,
            cell: (9, 20),
            id: 1,
            top: 0,
            visible: 0,
            overlay: None,
        })
        .expect("it decodes");
        assert_eq!((ready.cols, ready.rows), (80, 47));
    }

    #[test]
    fn the_rows_follow_the_cell_and_round_to_the_nearest() {
        assert_eq!(scrolled_rows(100, 200, 10, (10, 20)), 10);
        assert_eq!(scrolled_rows(100, 200, 10, (10, 10)), 20);
        assert_eq!(scrolled_rows(100, 200, 10, (5, 20)), 5);
        assert_eq!(scrolled_rows(100, 205, 10, (10, 20)), 10);
        assert_eq!(scrolled_rows(100, 215, 10, (10, 20)), 11);
        assert_eq!(scrolled_rows(1000, 1, 10, (10, 20)), 1, "never none");
        assert_eq!(scrolled_rows(0, 200, 10, (10, 20)), 0);
    }
}
