//! What is drawn over the pages: the selected lines, the kept ink, the stroke in progress and the handles, each a sheet of its own. On a
//! kitty terminal the sheets are transparent tiles over the page pictures and only a changed tile is sent; on the others
//! they are blended into the picture. Either way the page itself is not rendered again for them.

use std::collections::BTreeMap;
use std::sync::Arc;

use image::RgbaImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_pdf::paint::{Figure, Window};
use spidair_tui::panel::image::{Caps, Layer, Tile, TileKey, blend_half_blocks};

use crate::layout::pixels;
use crate::pages::Spot;
use crate::sheet::{Place, Sheet, TILE};

/// The sheets, the lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// The selected text lines.
    Marks,
    /// The ink that is kept.
    Ink,
    /// The mark being drawn or changed.
    Live,
    /// The box and the handles of the selected mark.
    Handles,
}

struct Kept {
    rev: u64,
    place: Place,
    sheet: Sheet,
}

/// The sheets of the pages on the screen. See the [module docs](self).
#[derive(Default)]
pub struct Overlay {
    kept: BTreeMap<(usize, Level), Kept>,
    layer: Layer,
}

impl Overlay {
    /// Whether a sheet is on the terminal; one can be up before its page's picture.
    pub fn on_terminal(&self) -> bool {
        self.layer.on_terminal()
    }

    /// Sets the sheet `level` of `page`: `figures` is asked only when `rev` or the place changed.
    pub fn set(&mut self, page: usize, level: Level, place: Place, rev: u64, figures: impl FnOnce() -> Vec<Figure>) {
        if !self.has(page, level, place, rev) {
            let sheet = Sheet::new(figures(), &place);
            self.kept.insert((page, level), Kept { rev, place, sheet });
        }
    }

    /// Whether the sheet `level` of `page` is the one for `rev` and `place`.
    #[must_use]
    pub fn has(&self, page: usize, level: Level, place: Place, rev: u64) -> bool {
        self.kept
            .get(&(page, level))
            .is_some_and(|k| k.rev == rev && k.place == place)
    }

    /// Forgets the sheets of the pages that are not in `pages`.
    pub fn keep(&mut self, pages: &[usize]) {
        self.kept.retain(|(page, _), _| pages.contains(page));
    }

    /// Kitty: shows the tiles of the pages at `spots`, cut to `clip` without `holes`.
    pub fn show(&mut self, spots: &[(usize, Spot)], clip: Rect, holes: &[Rect], cell: (u16, u16)) {
        let mut tiles = Vec::new();
        for (page, spot) in spots {
            let top = i32::from(spot.area.y) - i32::try_from(spot.offset).unwrap_or(i32::MAX);
            let bottom = i32::from(spot.area.bottom());
            for ((_, level), kept) in self.kept.range((*page, Level::Marks)..=(*page, Level::Handles)) {
                let place = place_hash(&kept.place);
                let on_screen = kept.sheet.tiles.iter().map(|(&(col, row), cut)| Tile {
                    key: TileKey {
                        sheet: *level as u8,
                        page: *page,
                        col,
                        row,
                    },
                    rev: cut.rev ^ place,
                    cells: Sheet::tile_cells((col, row), &kept.place),
                    at: (
                        i32::from(spot.area.x) + i32::from(col) * i32::from(TILE.0),
                        top + i32::from(row) * i32::from(TILE.1),
                    ),
                });
                tiles.extend(
                    on_screen.filter(|t| t.at.1 < bottom && t.at.1 + i32::from(TILE.1) > i32::from(spot.area.y)),
                );
            }
        }
        let kept = &self.kept;
        self.layer.show(&tiles, clip, holes, cell, |tile| {
            let level = [Level::Marks, Level::Ink, Level::Live, Level::Handles][usize::from(tile.key.sheet)];
            let kept = kept.get(&(tile.key.page, level))?;
            kept.sheet.paint_tile((tile.key.col, tile.key.row), &kept.place)
        });
    }

    /// Half blocks: blends the sheets of `page` into the cells drawn at `spot`.
    pub fn blend(&self, page: usize, spot: Spot, buf: &mut Buffer, caps: Caps) {
        for (_, kept) in self.kept.range((page, Level::Marks)..=(page, Level::Handles)) {
            if kept.sheet.tiles.is_empty() {
                continue;
            }
            let (cell_w, cell_h) = (f32::from(kept.place.cell.0), f32::from(kept.place.cell.1));
            // One pixel a column, two a row.
            let window = Window {
                scale: [kept.place.scale / cell_w, 2.0 * kept.place.scale / cell_h],
                origin: [kept.place.pan / cell_w, 2.0 * pixels(spot.offset)],
                size: (u32::from(spot.area.width), 2 * u32::from(spot.area.height)),
            };
            if let Some(picture) = kept.sheet.paint_window(window) {
                blend_half_blocks(&picture, spot.area, buf, caps);
            }
        }
    }

    /// Sixel: the sheets of `page` in the window at `spot` as one picture, with a number that changes with it.
    pub fn flat(&self, page: usize, spot: Spot) -> Option<(u64, Arc<RgbaImage>)> {
        let mut out: Option<(u64, RgbaImage)> = None;
        for ((_, level), kept) in self.kept.range((page, Level::Marks)..=(page, Level::Handles)) {
            if kept.sheet.tiles.is_empty() {
                continue;
            }
            let cell = kept.place.cell;
            let window = Window {
                scale: [kept.place.scale; 2],
                origin: [kept.place.pan, pixels(spot.offset) * f32::from(cell.1)],
                size: (
                    u32::from(spot.area.width) * u32::from(cell.0),
                    u32::from(spot.area.height) * u32::from(cell.1),
                ),
            };
            let Some(picture) = kept.sheet.paint_window(window) else {
                continue;
            };
            let rev = kept
                .sheet
                .tiles
                .values()
                .fold(*level as u64 + 1, |h, cut| h.rotate_left(7) ^ cut.rev)
                ^ place_hash(&kept.place).wrapping_add(u64::from(spot.offset));
            out = Some(match out.take() {
                None => (rev, picture),
                Some((below_rev, mut below)) => {
                    image::imageops::overlay(&mut below, &picture, 0, 0);
                    (below_rev.rotate_left(9) ^ rev, below)
                }
            });
        }
        out.map(|(rev, picture)| (rev, Arc::new(picture)))
    }

    /// Takes the tiles off the terminal; the next [`Overlay::show`] sends them again.
    pub fn hide(&mut self) {
        self.layer.hide();
    }

    /// The escapes of the last frame: those that put tiles up, and those that take old ones down.
    pub fn take_writes(&mut self) -> (Vec<u8>, Vec<u8>) {
        self.layer.take_writes()
    }
}

/// A number that changes with where the page is: a tile painted for another place is not this one.
fn place_hash(place: &Place) -> u64 {
    let scale = u64::from(place.scale.to_bits());
    let pan = u64::from(place.pan.to_bits()) << 32;
    let cells = u64::from(place.cols) << 48 | u64::from(place.cell.0) << 16 | u64::from(place.cell.1);
    (scale ^ pan ^ cells).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}
