//! Scale and placement parity of the kitty raster against the sextant text (`boot::raster` vs `boot::scene`): for the
//! same pose and terminal size, the cells the kitty image covers match the cells the text fills.
//!
//! The raster is the spider's true shape (its units times the Node pixels per unit, see `boot::raster`). The text is
//! Node's sampler: two by three points per cell, so it drops the sub-cell tips of the legs (at 60x20 the far tips are
//! 2 cells short). The 1-cell rule below therefore checks the text's dropped tips, not the drawing: the reference is
//! the sampler's hit cells widened by one cell on each side, and the raster must be within one cell of it per side.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use spidair_boot::glyph::GlyphTier;
use spidair_boot::model;
use spidair_boot::pose::{Pose, pose_at};
use spidair_boot::raster::{self, Scene};
use spidair_boot::scene;
use spidair_theme::Theme;

/// Cell box `(col0, row0, col1, row1)`, exclusive ends.
type Bbox = (i64, i64, i64, i64);

/// Cell size of the test terminal in pixels (width, height).
const CELL: (u16, u16) = (10, 20);

/// The cells the sextant text fills with the spider and its thread at `pose` (the sheet strip is not the spider, so
/// the pose is drawn without its sheet), as the box of the non-blank cells.
fn text_box(pose: &Pose, cols: u16, rows: u16) -> Option<Bbox> {
    let pose = Pose { sheet: None, ..*pose };
    let mut buf = Buffer::empty(Rect::new(0, 0, cols, rows));
    let env = |k: &str| (k == "SPIDAIR_GLYPHS").then(|| "sextant".to_owned());
    scene::paint_with(&mut buf, &pose, &Theme::default(), &env, GlyphTier::Nerd);
    let mut bb: Option<Bbox> = None;
    for r in 0..rows {
        for c in 0..cols {
            let cell = &buf[(c, r)];
            if cell.symbol() == " " && cell.bg == Color::Reset {
                continue;
            }
            let (c, r) = (i64::from(c), i64::from(r));
            bb = Some(bb.map_or((c, r, c + 1, r + 1), |(a, b, d, e)| {
                (a.min(c), b.min(r), d.max(c + 1), e.max(r + 1))
            }));
        }
    }
    bb
}

/// The cells the kitty image covers at `pose`: the box of its pixels with at least half alpha, in cells (floor, ceil).
fn raster_box(pose: &Pose, cols: u16, rows: u16) -> Option<Bbox> {
    let scene = Scene::new(cols, rows, CELL);
    let bx = raster::cell_box(pose, scene)?;
    let img = raster::draw_spider(pose, &model::boot_state(pose), scene, bx);
    let (w, _) = scene.image_px(bx);
    let (cw, ch) = (i64::from(CELL.0), i64::from(CELL.1));
    let w = i64::from(w);
    let mut px: Option<(i64, i64, i64, i64)> = None;
    for (i, a) in img.as_chunks::<4>().0.iter().enumerate() {
        if a[3] < 128 {
            continue;
        }
        let i = i64::try_from(i).unwrap_or(0);
        let (x, y) = (i % w, i / w);
        px = Some(px.map_or((x, y, x + 1, y + 1), |(a0, b0, a1, b1)| {
            (a0.min(x), b0.min(y), a1.max(x + 1), b1.max(y + 1))
        }));
    }
    let (x0, y0, x1, y1) = px?;
    let (bc, br) = (i64::from(bx.col), i64::from(bx.row));
    Some((
        bc + x0 / cw,
        br + y0 / ch,
        bc + (x1 + cw - 1) / cw,
        br + (y1 + ch - 1) / ch,
    ))
}

/// The drop, the grab and the climb (sheet on screen, its clip at the leg tips), at 100x30 and 60x20.
#[test]
fn kitty_box_matches_the_text_cells_within_one_cell() {
    for (cols, rows) in [(100_u16, 30_u16), (60, 20)] {
        for t in [700.0, 2300.0, 3400.0] {
            let pose = pose_at(t, rows);
            let text = text_box(&pose, cols, rows).expect("the text draws the spider");
            let kitty = raster_box(&pose, cols, rows).expect("the image covers the spider");
            // The sampler's hit cells, widened by one cell on each side (its dropped tips).
            let reference = (text.0 - 1, text.1 - 1, text.2 + 1, text.3 + 1);
            let sides = [
                kitty.0 - reference.0,
                kitty.1 - reference.1,
                kitty.2 - reference.2,
                kitty.3 - reference.3,
            ];
            for d in sides {
                assert!(
                    d.abs() <= 1,
                    "{cols}x{rows} t={t}: kitty {kitty:?} vs text {text:?} (reference {reference:?})"
                );
            }
        }
    }
}
