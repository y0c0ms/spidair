//! A transparent layer over a picture, in tiles: what is drawn on a page (pen strokes, marks) goes on it, so the picture
//! under it is sent to the terminal once and stays there. Only a tile whose content changed is sent again, and the new
//! tile is on the screen before the old one is deleted, so no frame lacks either of them.
//!
//! Kitty graphics only: a half-block or sixel picture has no layers, its owner blends the marks into it instead (see
//! [`super::blend_half_blocks`] and [`super::ImageView::set_overlay`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use image::RgbaImage;
use ratatui::layout::Rect;

use super::{NEXT_ID, kitty, pieces};

/// The depth of the lowest sheet, below the text (0) and above the page pictures.
const SHEETS_BELOW_TEXT: i32 = 10;

/// Which tile: the sheet (sheets are stacked, a higher one is on top), the page, and the tile's column and row on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TileKey {
    /// The sheet, from 0 (the lowest).
    pub sheet: u8,
    /// The page the tile is on.
    pub page: usize,
    /// The tile's column in the page's tile grid.
    pub col: u16,
    /// The tile's row in the page's tile grid.
    pub row: u16,
}

/// One tile of a frame: what it shows (`rev` changes with it) and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    /// Which tile it is.
    pub key: TileKey,
    /// A number that changes when the tile's content does: a tile with the same one is not painted again.
    pub rev: u64,
    /// The tile's size in cells.
    pub cells: (u16, u16),
    /// The screen column and row of its top-left cell; it may be outside the clip area.
    pub at: (i32, i32),
}

/// A tile the terminal has.
struct Sent {
    rev: u64,
    /// The image id, `None` for a tile that painted empty.
    id: Option<u32>,
    /// How many placements it has now (a hole in the clip area cuts a tile into pieces).
    placed: usize,
}

/// The tiles on the terminal. See the [module docs](self).
#[derive(Default)]
pub struct Layer {
    sent: BTreeMap<TileKey, Sent>,
    /// Escapes that put pictures up, then those that take old ones down: the owner writes them in this order.
    up: Vec<u8>,
    down: Vec<u8>,
}

impl Layer {
    /// Shows exactly `tiles`, cut to `clip` without `holes`; `paint` gives the pixels of a tile that is new or changed
    /// (`None` or a fully transparent picture for an empty one). `cell` is the terminal cell in pixels.
    pub fn show(
        &mut self,
        tiles: &[Tile],
        clip: Rect,
        holes: &[Rect],
        cell: (u16, u16),
        mut paint: impl FnMut(&Tile) -> Option<RgbaImage>,
    ) {
        let wanted: BTreeSet<TileKey> = tiles.iter().map(|t| t.key).collect();
        for tile in tiles {
            if self.sent.get(&tile.key).is_none_or(|sent| sent.rev != tile.rev) {
                self.send(tile, paint(tile));
            }
            self.place(tile, clip, holes, cell);
        }
        let gone: Vec<TileKey> = self.sent.keys().filter(|k| !wanted.contains(k)).copied().collect();
        for key in gone {
            self.forget(key);
        }
    }

    /// Transmits the tile's new picture; the old one is deleted after everything of this frame is up.
    fn send(&mut self, tile: &Tile, pixels: Option<RgbaImage>) {
        self.forget(tile.key);
        let id = pixels.filter(|img| img.pixels().any(|p| p.0[3] > 0)).and_then(|img| {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            self.up.extend_from_slice(kitty::transmit_png(&img, id)?.as_bytes());
            Some(id)
        });
        self.sent.insert(
            tile.key,
            Sent {
                rev: tile.rev,
                id,
                placed: 0,
            },
        );
    }

    /// Places the parts of the tile the clip area shows. Written each frame: a scroll of the text moves placements.
    fn place(&mut self, tile: &Tile, clip: Rect, holes: &[Rect], cell: (u16, u16)) {
        let Some(sent) = self.sent.get_mut(&tile.key) else {
            return;
        };
        let Some(id) = sent.id else {
            return;
        };
        let parts = visible_part(tile, clip).map_or_else(Vec::new, |part| pieces(part, holes));
        let z = i32::from(tile.key.sheet) - SHEETS_BELOW_TEXT;
        for (n, part) in (1_u32..).zip(&parts) {
            let offset = |screen: u16, origin: i32, cell_px: u16| {
                u32::try_from(i32::from(screen) - origin).unwrap_or(0) * u32::from(cell_px)
            };
            let src = [
                offset(part.x, tile.at.0, cell.0),
                offset(part.y, tile.at.1, cell.1),
                u32::from(part.width) * u32::from(cell.0),
                u32::from(part.height) * u32::from(cell.1),
            ];
            let place = kitty::place_part(id, n, z, (part.width, part.height), src);
            self.up
                .extend_from_slice(kitty::positioned(part.x, part.y, &place).as_bytes());
        }
        kitty::drop_placements(&mut self.down, id, parts.len(), sent.placed);
        sent.placed = parts.len();
    }

    fn forget(&mut self, key: TileKey) {
        if let Some(id) = self.sent.remove(&key).and_then(|sent| sent.id) {
            self.down.extend_from_slice(kitty::delete(id).as_bytes());
        }
    }

    /// Whether a tile's picture is on the terminal.
    #[must_use]
    pub fn on_terminal(&self) -> bool {
        self.sent.values().any(|sent| sent.id.is_some())
    }

    /// Takes every tile off the terminal; the next [`Layer::show`] sends them again.
    pub fn hide(&mut self) {
        for id in std::mem::take(&mut self.sent).into_values().filter_map(|sent| sent.id) {
            self.down.extend_from_slice(kitty::delete(id).as_bytes());
        }
    }

    /// The escapes since the last call, to write after the frame: those that put pictures up, and those that take old
    /// pictures down, which go after every picture of the frame is up.
    pub fn take_writes(&mut self) -> (Vec<u8>, Vec<u8>) {
        (std::mem::take(&mut self.up), std::mem::take(&mut self.down))
    }
}

/// The screen cells of `tile` inside `clip`, `None` when it has none there.
fn visible_part(tile: &Tile, clip: Rect) -> Option<Rect> {
    let span = |at: i32, size: u16, lo: u16, hi: u16| {
        let start = at.max(i32::from(lo));
        let end = (at + i32::from(size)).min(i32::from(hi));
        Some((
            u16::try_from(start).ok()?,
            u16::try_from(end - start).ok().filter(|n| *n > 0)?,
        ))
    };
    let (x, width) = span(tile.at.0, tile.cells.0, clip.x, clip.right())?;
    let (y, height) = span(tile.at.1, tile.cells.1, clip.y, clip.bottom())?;
    Some(Rect::new(x, y, width, height))
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    const CLIP: Rect = Rect::new(10, 5, 40, 20);
    const CELL: (u16, u16) = (10, 20);

    fn tile(col: u16, rev: u64, at: (i32, i32)) -> Tile {
        Tile {
            key: TileKey {
                sheet: 0,
                page: 0,
                col,
                row: 0,
            },
            rev,
            cells: (4, 2),
            at,
        }
    }

    #[expect(clippy::unnecessary_wraps, reason = "the shape `Layer::show` asks for")]
    fn red(_: &Tile) -> Option<RgbaImage> {
        Some(RgbaImage::from_pixel(40, 40, Rgba([255, 0, 0, 255])))
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn only_the_changed_tile_is_sent_again_and_its_old_picture_goes_last() {
        let mut layer = Layer::default();
        layer.show(&[tile(0, 1, (10, 5)), tile(1, 1, (14, 5))], CLIP, &[], CELL, red);
        let (up, down) = layer.take_writes();
        assert_eq!(text(&up).matches("a=t").count(), 2);
        assert!(down.is_empty(), "nothing was up before");

        layer.show(&[tile(0, 1, (10, 5)), tile(1, 2, (14, 5))], CLIP, &[], CELL, red);
        let (up, down) = layer.take_writes();
        assert_eq!(text(&up).matches("a=t").count(), 1, "the unchanged tile is not sent");
        assert_eq!(text(&up).matches("a=p").count(), 2, "both are placed");
        assert!(!text(&up).contains("a=d"), "no delete before the new picture is up");
        assert_eq!(
            text(&down).matches("a=d").count(),
            1,
            "the old picture of the changed one"
        );
    }

    #[test]
    fn a_tile_past_the_edge_is_cut_and_one_outside_is_not_placed() {
        let mut layer = Layer::default();
        layer.show(&[tile(0, 1, (8, 5)), tile(1, 1, (60, 5))], CLIP, &[], CELL, red);
        let up = text(&layer.take_writes().0);
        assert_eq!(up.matches("a=p").count(), 1);
        assert!(up.contains("c=2,r=2,x=20,y=0,w=20,h=40"), "{up}");
    }

    #[test]
    fn a_hole_cuts_the_tile_and_closing_it_leaves_one_placement() {
        let mut layer = Layer::default();
        let hole = Rect::new(11, 5, 2, 1);
        layer.show(&[tile(0, 1, (10, 5))], CLIP, &[hole], CELL, red);
        let up = text(&layer.take_writes().0);
        assert_eq!(up.matches("a=p").count(), 3, "left, right and below: {up}");
        layer.show(&[tile(0, 1, (10, 5))], CLIP, &[], CELL, red);
        let (up, down) = layer.take_writes();
        assert_eq!(text(&up).matches("a=p").count(), 1);
        assert_eq!(text(&down).matches("d=i").count(), 2, "the two other pieces go");
    }

    #[test]
    fn a_picture_is_on_the_terminal_from_its_sending_until_the_layer_is_hidden() {
        let mut layer = Layer::default();
        layer.show(&[tile(0, 1, (10, 5))], CLIP, &[], CELL, |_| None);
        assert!(!layer.on_terminal(), "an empty tile has no picture");
        layer.show(&[tile(0, 2, (10, 5))], CLIP, &[], CELL, red);
        assert!(layer.on_terminal());
        layer.hide();
        assert!(!layer.on_terminal());
    }

    #[test]
    fn an_empty_tile_sends_nothing_and_a_tile_not_shown_is_deleted() {
        let mut layer = Layer::default();
        layer.show(&[tile(0, 1, (10, 5))], CLIP, &[], CELL, |_| None);
        assert_eq!(layer.take_writes().0, Vec::<u8>::new());
        layer.show(&[tile(0, 2, (10, 5))], CLIP, &[], CELL, red);
        layer.take_writes();
        layer.show(&[], CLIP, &[], CELL, red);
        assert_eq!(text(&layer.take_writes().1).matches("a=d,d=I").count(), 1);
    }
}
