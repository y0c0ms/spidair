//! A sheet of figures over a page, cut into tiles: which tiles the figures touch, a revision per tile that changes with what
//! it shows, and the painting of one tile. A stroke that grows changes the tile its end is in, not the ones it left.

use std::collections::BTreeMap;

use image::RgbaImage;
use spidair_pdf::paint::{Figure, Window, paint};

/// A tile's size in cells.
pub const TILE: (u16, u16) = (16, 8);

/// How a page's points map to the pixels of its window on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// Pixels per point.
    pub scale: f32,
    /// Pixels of the scaled page left of the window.
    pub pan: f32,
    /// The window's width in cells.
    pub cols: u16,
    /// The page's height in cells.
    pub rows: u32,
    /// The cell in pixels.
    pub cell: (u16, u16),
}

/// One tile of a sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    /// Changes when what the tile shows does.
    pub rev: u64,
    /// The figures that touch it, in drawing order.
    pub figures: Vec<usize>,
}

/// The figures of one page and the tiles they touch, by the tile's column and row.
#[derive(Debug, Default)]
pub struct Sheet {
    figures: Vec<Figure>,
    /// The tiles, by column and row.
    pub tiles: BTreeMap<(u16, u16), Cut>,
}

impl Sheet {
    /// Cuts `figures` into tiles at `place`.
    #[must_use]
    pub fn new(figures: Vec<Figure>, place: &Place) -> Self {
        let mut tiles = BTreeMap::new();
        for (i, figure) in figures.iter().enumerate() {
            cut(&mut tiles, i, figure, place);
        }
        Self { figures, tiles }
    }

    /// The cells of the tile at `at`: the last column's tile ends at the window's edge.
    #[must_use]
    pub fn tile_cells(at: (u16, u16), place: &Place) -> (u16, u16) {
        (TILE.0.min(place.cols.saturating_sub(at.0 * TILE.0)), TILE.1)
    }

    /// Paints the tile at `at`.
    #[must_use]
    pub fn paint_tile(&self, at: (u16, u16), place: &Place) -> Option<RgbaImage> {
        let cut = self.tiles.get(&at)?;
        let (cols, rows) = Self::tile_cells(at, place);
        let [tile_w, tile_h] = tile_px(place);
        let window = Window {
            scale: [place.scale; 2],
            origin: [f32::from(at.0) * tile_w + place.pan, f32::from(at.1) * tile_h],
            size: (
                u32::from(cols) * u32::from(place.cell.0),
                u32::from(rows) * u32::from(place.cell.1),
            ),
        };
        let near: Vec<Figure> = cut
            .figures
            .iter()
            .map(|&i| near_window(&self.figures[i], &window))
            .collect();
        paint(&near, window)
    }

    /// Paints the part of the sheet in a window of the page, whole: for a picture without layers.
    #[must_use]
    pub fn paint_window(&self, window: Window) -> Option<RgbaImage> {
        paint(&self.figures, window)
    }
}

fn tile_px(place: &Place) -> [f32; 2] {
    [
        f32::from(TILE.0) * f32::from(place.cell.0),
        f32::from(TILE.1) * f32::from(place.cell.1),
    ]
}

/// The figure's points that matter in `window`: a long stroke's far ends are left out, so painting a tile does not cost the
/// whole stroke. The points kept are one run, from the first segment that comes near to the last.
fn near_window(figure: &Figure, window: &Window) -> Figure {
    if figure.closed || figure.points.len() < 3 {
        return figure.clone();
    }
    let reach = figure.margin() * window.scale[0] + 2.0;
    let px = |p: &[f32; 2]| {
        [
            p[0] * window.scale[0] - window.origin[0],
            p[1] * window.scale[1] - window.origin[1],
        ]
    };
    #[expect(clippy::cast_precision_loss, reason = "a tile's size in pixels is small")]
    let size = [window.size.0 as f32, window.size.1 as f32];
    let near = |pair: &[[f32; 2]]| {
        let (a, b) = (px(&pair[0]), px(&pair[1]));
        (0..2).all(|i| a[i].max(b[i]) >= -reach && a[i].min(b[i]) <= size[i] + reach)
    };
    let first = figure.points.windows(2).position(near).unwrap_or(0);
    let last = figure.points.windows(2).rposition(near).unwrap_or(0);
    Figure {
        points: figure.points[first..=last + 1].to_vec(),
        ..figure.clone()
    }
}

/// Adds `figure` (number `index`) to every tile it touches: a filled one to the tiles of its box, a line to the tiles each of
/// its segments passes.
fn cut(tiles: &mut BTreeMap<(u16, u16), Cut>, index: usize, figure: &Figure, place: &Place) {
    let look = figure_hash(figure);
    let reach = figure.margin() * place.scale + 2.0;
    let px = |p: [f32; 2]| [p[0] * place.scale - place.pan, p[1] * place.scale];
    let mut touch = |at: (u16, u16), hash: u64| {
        let tile = tiles.entry(at).or_insert(Cut {
            rev: SEED,
            figures: Vec::new(),
        });
        tile.rev = mix(tile.rev, hash);
        if tile.figures.last() != Some(&index) {
            tile.rev = mix(tile.rev, look);
            tile.figures.push(index);
        }
    };
    if figure.fill.is_some() || figure.stamp.is_some() || figure.points.len() == 1 {
        let whole = figure.points.iter().fold(SEED, |h, p| mix(h, point_hash(*p)));
        let (lo, hi) = bounds(&figure.points);
        for at in tiles_between(px(lo), px(hi), reach, place) {
            touch(at, whole);
        }
        return;
    }
    let closing = figure.closed.then(|| [figure.points.last(), figure.points.first()]);
    let closing = closing.and_then(|[a, b]| Some([*a?, *b?]));
    let segments = figure.points.windows(2).map(|pair| [pair[0], pair[1]]).chain(closing);
    for [a, b] in segments {
        let (a, b) = (px(a), px(b));
        for at in tiles_between(a, b, reach, place) {
            // Only the part inside the tile counts: the far end of a long side can move without changing it.
            if let Some([from, to]) = inside(a, b, at, reach, place) {
                touch(at, mix(point_hash(from), point_hash(to)));
            }
        }
    }
}

/// The part of the segment from `a` to `b` (pixels of the window) in the tile `at` and `reach` around it, to a sixteenth of a
/// pixel. `None` when it passes beside the tile.
fn inside(a: [f32; 2], b: [f32; 2], at: (u16, u16), reach: f32, place: &Place) -> Option<[[f32; 2]; 2]> {
    let size = tile_px(place);
    let corner = [f32::from(at.0) * size[0], f32::from(at.1) * size[1]];
    let (mut enter, mut leave) = (0.0_f32, 1.0_f32);
    for i in 0..2 {
        let (lo, hi) = (corner[i] - reach, corner[i] + size[i] + reach);
        let along = b[i] - a[i];
        if along.abs() < f32::EPSILON {
            if a[i] < lo || a[i] > hi {
                return None;
            }
            continue;
        }
        let (first, last) = ((lo - a[i]) / along, (hi - a[i]) / along);
        enter = enter.max(first.min(last));
        leave = leave.min(first.max(last));
    }
    let point = |t: f32| std::array::from_fn(|i| ((a[i] + (b[i] - a[i]) * t) * 16.0).round() / 16.0);
    (enter <= leave).then(|| [point(enter), point(leave)])
}

/// The corners of the box around `points`.
#[must_use]
pub fn bounds(points: &[[f32; 2]]) -> ([f32; 2], [f32; 2]) {
    points.iter().fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), p| {
        ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
    })
}

/// The tiles the box from `a` to `b` (pixels of the window), `reach` wider on each side, meets.
fn tiles_between(a: [f32; 2], b: [f32; 2], reach: f32, place: &Place) -> impl Iterator<Item = (u16, u16)> + use<> {
    let size = tile_px(place);
    let last = [
        place.cols.saturating_sub(1) / TILE.0,
        u16::try_from(place.rows.saturating_sub(1) / u32::from(TILE.1)).unwrap_or(u16::MAX),
    ];
    // An end before the start (a box outside the page's window) is an empty range.
    let span = |i: usize| {
        let lo = (a[i].min(b[i]) - reach) / size[i];
        let hi = (a[i].max(b[i]) + reach) / size[i];
        let end = if hi < 0.0 { 0 } else { tile_index(hi).min(last[i]) + 1 };
        tile_index(lo)..end
    };
    let (cols, rows) = (span(0), span(1));
    rows.flat_map(move |row| cols.clone().map(move |col| (col, row)))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a tile number: clamped to 0 and to the page's last tile"
)]
fn tile_index(at: f32) -> u16 {
    at.clamp(0.0, f32::from(u16::MAX)) as u16
}

const SEED: u64 = 0xcbf2_9ce4_8422_2325;

fn mix(hash: u64, value: u64) -> u64 {
    (hash.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn point_hash(p: [f32; 2]) -> u64 {
    (u64::from(p[0].to_bits()) << 32) | u64::from(p[1].to_bits())
}

/// What a figure looks like apart from where its points are.
fn figure_hash(figure: &Figure) -> u64 {
    let rgba = |c: [u8; 4]| u64::from(u32::from_be_bytes(c)) + 1;
    let line = figure
        .line
        .map_or(0, |(c, width)| mix(rgba(c), u64::from(width.to_bits()) + 1));
    // A sharper picture of a text box stands in the same place: only its number changes.
    let stamp = figure.stamp.as_ref().map_or(0, |stamp| stamp.rev);
    mix(
        mix(
            mix(mix(SEED, line), figure.fill.map_or(0, rgba)),
            u64::from(figure.closed),
        ),
        stamp,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 100 cells of 10 x 20 pixels, a pixel a point: tiles of 160 x 160 points.
    const PLACE: Place = Place {
        scale: 1.0,
        pan: 0.0,
        cols: 100,
        rows: 70,
        cell: (10, 20),
    };

    fn stroke(points: &[[f32; 2]]) -> Figure {
        Figure {
            points: points.to_vec(),
            closed: false,
            line: Some(([221, 51, 51, 255], 3.0)),
            fill: None,
            stamp: None,
        }
    }

    #[test]
    fn a_stroke_that_grows_changes_only_the_tile_its_end_is_in() {
        let long = [[20.0, 20.0], [100.0, 20.0], [300.0, 20.0], [340.0, 40.0]];
        let before = Sheet::new(vec![stroke(&long[..3])], &PLACE);
        let after = Sheet::new(vec![stroke(&long)], &PLACE);
        assert_eq!(before.tiles.keys().copied().collect::<Vec<_>>(), [(0, 0), (1, 0)]);
        assert_eq!(before.tiles[&(0, 0)], after.tiles[&(0, 0)], "the tile it left");
        assert_ne!(before.tiles[&(1, 0)].rev, after.tiles[&(1, 0)].rev);
        assert!(after.tiles.contains_key(&(2, 0)), "and it reaches a new one");
    }

    #[test]
    fn pulling_the_corner_of_a_box_leaves_the_tiles_of_its_far_sides() {
        let outline = |right: f32, bottom: f32| Figure {
            points: vec![[20.0, 20.0], [right, 20.0], [right, bottom], [20.0, bottom]],
            closed: true,
            ..stroke(&[])
        };
        let before = Sheet::new(vec![outline(700.0, 700.0)], &PLACE);
        let after = Sheet::new(vec![outline(720.0, 710.0)], &PLACE);
        let changed: Vec<_> = after
            .tiles
            .iter()
            .filter(|(at, cut)| before.tiles.get(at) != Some(cut))
            .map(|(at, _)| *at)
            .collect();
        assert!(!changed.contains(&(0, 0)) && !changed.contains(&(2, 0)), "{changed:?}");
        assert!(changed.contains(&(4, 4)), "the corner: {changed:?}");
        assert!(!after.tiles.contains_key(&(2, 2)), "nothing in the middle");
    }

    #[test]
    fn a_colour_or_a_width_changes_the_tiles_and_a_figure_off_the_window_has_none() {
        let line = stroke(&[[20.0, 20.0], [30.0, 20.0]]);
        let rev = |f: &Figure| Sheet::new(vec![f.clone()], &PLACE).tiles[&(0, 0)].rev;
        let blue = Figure {
            line: Some(([0, 0, 255, 255], 3.0)),
            ..line.clone()
        };
        let wide = Figure {
            line: Some(([221, 51, 51, 255], 5.0)),
            ..line.clone()
        };
        assert_ne!(rev(&line), rev(&blue));
        assert_ne!(rev(&line), rev(&wide));
        let panned = Place { pan: 500.0, ..PLACE };
        assert!(Sheet::new(vec![line], &panned).tiles.is_empty());
    }

    #[test]
    fn another_picture_of_a_text_box_changes_its_tiles() {
        let box_with = |rev| Figure {
            points: vec![[10.0, 10.0], [90.0, 10.0], [90.0, 40.0], [10.0, 40.0]],
            closed: true,
            line: None,
            fill: None,
            stamp: Some(spidair_pdf::paint::Stamp {
                picture: std::sync::Arc::new(RgbaImage::new(2, 2)),
                rev,
            }),
        };
        let rev = |n| Sheet::new(vec![box_with(n)], &PLACE).tiles[&(0, 0)].rev;
        assert_eq!(rev(1), rev(1));
        assert_ne!(rev(1), rev(2));
    }

    #[test]
    fn a_line_over_two_tiles_meets_at_their_edge_with_no_gap() {
        let sheet = Sheet::new(vec![stroke(&[[100.0, 80.0], [150.0, 80.0], [220.0, 80.0]])], &PLACE);
        let left = sheet.paint_tile((0, 0), &PLACE).expect("painted");
        let right = sheet.paint_tile((1, 0), &PLACE).expect("painted");
        assert_eq!(left.dimensions(), (160, 160));
        assert_eq!(left.get_pixel(159, 80).0, [221, 51, 51, 255]);
        assert_eq!(right.get_pixel(0, 80).0, [221, 51, 51, 255]);
        assert_eq!(right.get_pixel(100, 80).0[3], 0, "past its end");
    }

    #[test]
    fn a_filled_figure_is_in_every_tile_of_its_box() {
        let filled = Figure {
            points: vec![[10.0, 10.0], [470.0, 10.0], [470.0, 470.0], [10.0, 470.0]],
            closed: true,
            line: None,
            fill: Some([255, 214, 0, 102]),
            stamp: None,
        };
        let sheet = Sheet::new(vec![filled], &PLACE);
        assert_eq!(sheet.tiles.len(), 9);
        assert_eq!(
            sheet.paint_tile((1, 1), &PLACE).expect("painted").get_pixel(5, 5).0[3],
            102
        );
    }
}
