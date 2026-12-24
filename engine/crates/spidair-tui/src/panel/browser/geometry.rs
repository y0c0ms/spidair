//! Where the browser column's picture is in the terminal, and which page point a terminal cell is. Pure: rectangles and
//! numbers in, numbers out.
//!
//! The picture is the cells [`crate::panel::image::drawn_rect`] gives for the frame's pixel size inside the column's
//! body (top-left aligned, aspect kept). A cell maps to the page by its centre: the fraction of the drawn rectangle it
//! sits at, times the page size in CSS pixels. A cell outside the picture does not map. The page size is the frame's
//! layout viewport (`css_width` x `css_height`), or its pixel size when the server did not send the CSS size.

use ratatui::layout::{Position, Rect};

/// Cells of one header button: its glyph with a blank either side.
pub(super) const BUTTON_WIDTH: u16 = 3;

/// Cells the header's buttons take: four buttons of [`BUTTON_WIDTH`] cells, so button `i` starts at offset `3 * i`.
pub(super) const BUTTONS_WIDTH: u16 = 4 * BUTTON_WIDTH;

/// Where the URL field starts, from the header's left edge: the buttons and a blank cell.
pub(super) const FIELD_OFFSET: u16 = BUTTONS_WIDTH + 1;

/// A header button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Button {
    /// History back.
    Back,
    /// History forward.
    Forward,
    /// Reload.
    Reload,
    /// The element picker: toggles pick mode.
    Pick,
}

/// The buttons in drawing order.
pub(super) const BUTTONS: [Button; 4] = [Button::Back, Button::Forward, Button::Reload, Button::Pick];

/// The button at `offset` cells from the header's left edge (each button's three cells count); `None` past the buttons.
pub(super) fn header_button(offset: u16) -> Option<Button> {
    BUTTONS
        .get(usize::from(offset / BUTTON_WIDTH))
        .copied()
        .filter(|_| offset < BUTTONS_WIDTH)
}

/// The left edge offset of `button` from the header's left edge.
#[cfg(test)]
pub(super) fn button_offset(button: Button) -> u16 {
    let index = BUTTONS.iter().position(|b| *b == button).unwrap_or(0);
    u16::try_from(index).unwrap_or(0) * BUTTON_WIDTH
}

/// The page size in CSS pixels of a frame: its CSS size per axis when the server sent it, else its pixel size. `None`
/// when either is zero.
pub(super) fn page_size(css: (Option<u32>, Option<u32>), pixels: (u32, u32)) -> Option<(u32, u32)> {
    let width = css.0.unwrap_or(pixels.0);
    let height = css.1.unwrap_or(pixels.1);
    (width > 0 && height > 0).then_some((width, height))
}

/// The page point (CSS pixels) under terminal `cell`, when the cell is inside `drawn`. The cell's centre gives the
/// fraction of the rectangle on each axis, and the fraction scales the page size.
pub(super) fn cell_to_css(cell: (u16, u16), drawn: Rect, page: (u32, u32)) -> Option<(f64, f64)> {
    if drawn.is_empty() || !drawn.contains(Position::new(cell.0, cell.1)) {
        return None;
    }
    let x = fraction(cell.0, drawn.x, drawn.width) * f64::from(page.0);
    let y = fraction(cell.1, drawn.y, drawn.height) * f64::from(page.1);
    Some((x, y))
}

/// Where a cell at `origin + offset` sits along a side of `len` cells: the centre's fraction.
fn fraction(cell: u16, origin: u16, len: u16) -> f64 {
    (f64::from(cell) - f64::from(origin) + 0.5) / f64::from(len)
}

/// `cell` moved to the nearest cell of `drawn`: a drag or a release that left the picture still has a point on it.
/// An empty `drawn` returns `cell` unchanged.
pub(super) fn clamp_to(cell: (u16, u16), drawn: Rect) -> (u16, u16) {
    if drawn.is_empty() {
        return cell;
    }
    (
        cell.0.clamp(drawn.x, drawn.right() - 1),
        cell.1.clamp(drawn.y, drawn.bottom() - 1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A half-block picture: 40 columns by 12 rows at (10, 5), on a 1280 x 800 page.
    const DRAWN: Rect = Rect {
        x: 10,
        y: 5,
        width: 40,
        height: 12,
    };
    const PAGE: (u32, u32) = (1280, 800);

    #[test]
    fn half_block_cell_centres_map_to_fractions_of_the_page() {
        // The first cell's centre is half a cell in: 0.5 / 40 of the width, 0.5 / 12 of the height.
        let (x, y) = cell_to_css((10, 5), DRAWN, PAGE).expect("inside");
        assert!((x - 1280.0 * 0.5 / 40.0).abs() < 1e-9);
        assert!((y - 800.0 * 0.5 / 12.0).abs() < 1e-9);
        // The last cell's centre is at 39.5 / 40 and 11.5 / 12.
        let (x, y) = cell_to_css((49, 16), DRAWN, PAGE).expect("inside");
        assert!((x - 1280.0 * 39.5 / 40.0).abs() < 1e-9);
        assert!((y - 800.0 * 11.5 / 12.0).abs() < 1e-9);
    }

    #[test]
    fn the_page_centre_is_the_centre_of_the_picture() {
        // 30 columns wide: the middle column is cell 10 + 15 = 25, centre 25.5 - 10 = 15.5 of 30 cells.
        let drawn = Rect::new(10, 5, 30, 10);
        let (x, y) = cell_to_css((25, 10), drawn, (1000, 600)).expect("inside");
        assert!((x - 1000.0 * 15.5 / 30.0).abs() < 1e-9);
        assert!((y - 600.0 * 5.5 / 10.0).abs() < 1e-9);
    }

    #[test]
    fn kitty_picture_maps_the_same_way_over_its_cells() {
        // A kitty placement covers the same cells the half-block picture would: the mapping is the cell rectangle,
        // whatever the protocol draws in it.
        let kitty = Rect::new(0, 1, 72, 30);
        let (x, y) = cell_to_css((36, 16), kitty, (1920, 1080)).expect("inside");
        assert!((x - 1920.0 * 36.5 / 72.0).abs() < 1e-9);
        assert!((y - 1080.0 * 15.5 / 30.0).abs() < 1e-9);
    }

    #[test]
    fn letterboxed_picture_rejects_cells_in_the_bars() {
        // Two pictures in a 40 x 12 body at (0, 1): a wide one letterboxed top and bottom, a tall one blank on the right.
        let body = Rect::new(0, 1, 40, 12);
        let drawn = crate::panel::image::drawn_rect(1600, 800, body);
        assert_eq!(
            drawn,
            Rect::new(0, 1, 40, 10),
            "a 2:1 image fills the width, letterboxed on top and bottom"
        );
        let narrow = crate::panel::image::drawn_rect(400, 800, body);
        assert_eq!(
            narrow,
            Rect::new(0, 1, 12, 12),
            "a tall image fills the height, blank on the right"
        );
        assert_eq!(
            cell_to_css((12, 3), narrow, PAGE),
            None,
            "the blank right of the picture"
        );
        assert!(cell_to_css((11, 3), narrow, PAGE).is_some());
        assert_eq!(cell_to_css((3, 0), narrow, PAGE), None, "the row above the picture");
    }

    #[test]
    fn cells_outside_the_picture_do_not_map() {
        assert_eq!(cell_to_css((9, 5), DRAWN, PAGE), None, "left of it");
        assert_eq!(cell_to_css((50, 5), DRAWN, PAGE), None, "right of it");
        assert_eq!(cell_to_css((10, 4), DRAWN, PAGE), None, "above it");
        assert_eq!(cell_to_css((10, 17), DRAWN, PAGE), None, "below it");
        assert_eq!(cell_to_css((0, 0), Rect::default(), PAGE), None, "no picture");
    }

    #[test]
    fn page_size_prefers_the_css_size_per_axis() {
        assert_eq!(page_size((Some(1280), Some(800)), (2560, 1600)), Some((1280, 800)));
        assert_eq!(
            page_size((None, None), (2560, 1600)),
            Some((2560, 1600)),
            "no CSS size: the pixels"
        );
        assert_eq!(page_size((Some(1000), None), (2560, 1600)), Some((1000, 1600)));
        assert_eq!(page_size((None, None), (0, 1600)), None, "an empty frame has no page");
    }

    #[test]
    fn clamp_keeps_a_drag_on_the_picture() {
        assert_eq!(clamp_to((0, 0), DRAWN), (10, 5));
        assert_eq!(clamp_to((200, 200), DRAWN), (49, 16));
        assert_eq!(clamp_to((12, 7), DRAWN), (12, 7), "inside stays put");
        assert_eq!(clamp_to((3, 3), Rect::default()), (3, 3));
    }

    #[test]
    fn header_buttons_are_three_cells_apart() {
        assert_eq!(header_button(0), Some(Button::Back));
        assert_eq!(header_button(2), Some(Button::Back));
        assert_eq!(header_button(3), Some(Button::Forward));
        assert_eq!(header_button(6), Some(Button::Reload));
        assert_eq!(header_button(8), Some(Button::Reload));
        assert_eq!(header_button(9), Some(Button::Pick));
        assert_eq!(header_button(11), Some(Button::Pick));
        assert_eq!(
            header_button(BUTTONS_WIDTH),
            None,
            "the gap and the field start after the buttons"
        );
        assert_eq!(header_button(FIELD_OFFSET), None);
        for button in BUTTONS {
            assert_eq!(header_button(button_offset(button)), Some(button));
        }
    }
}
