//! The boot spider as anti-aliased RGBA, for the kitty path: the spider, its thread, for one pose, in the cells of the
//! box that holds them. The shapes are [`model::spider_prims`] in the same painter order, drawn with tiny-skia (its
//! coverage gives the anti-aliased edges); the colours are the Node `COLOURS` table ([`model::colour_rgb`]).
//!
//! The Node edge rule (`withEdge`) is applied per pixel: a body pixel whose neighbour, one Node step away, is outside
//! every non-leg shape takes the grey edge colour, weighted by its body coverage. The sheet strip and the text are not
//! drawn here: the kitty path clips the spider at the sheet edge, and the strip stays ratatui text.

use tiny_skia::{FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use super::model::{self, Key, Prim, SpiderState, colour_rgb};
use super::pose::{Pose, SCALE};

/// Cell size when the terminal reports none (ioctl winsize with zero pixels): width and height in pixels.
const FALLBACK_CELL: (u16, u16) = (10, 20);
/// Half-width of the thread in cells (`0.3` in the Node sampler).
const THREAD_HALF_COLS: f64 = 0.3;
/// The Node edge neighbours, in spider units (`withEdge`).
const EDGE_STEPS: [(f64, f64); 4] = [(0.45, 0.0), (-0.45, 0.0), (0.0, 0.6), (0.0, -0.6)];

/// The terminal's grid in pixels: columns, rows and the cell size. The spider is drawn at the cell's own scale: one
/// spider unit is [`SCALE`] columns wide and [`SCALE`] half-rows high, as in the Node scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scene {
    cols: u16,
    rows: u16,
    cell: (u16, u16),
}

impl Scene {
    /// The pixel size (width, height) of the image of `bx`: whole cells.
    pub fn image_px(self, bx: CellBox) -> (u32, u32) {
        (
            u32::from(bx.cols) * u32::from(self.cell.0),
            u32::from(bx.rows) * u32::from(self.cell.1),
        )
    }

    /// The grid of `cols` by `rows` cells of `cell` pixels (width, height). A zero cell size falls back to 10 by 20.
    pub fn new(cols: u16, rows: u16, cell: (u16, u16)) -> Self {
        let cell = if cell.0 == 0 || cell.1 == 0 {
            FALLBACK_CELL
        } else {
            cell
        };
        Self { cols, rows, cell }
    }

    fn cw(self) -> f64 {
        f64::from(self.cell.0)
    }

    fn ch(self) -> f64 {
        f64::from(self.cell.1)
    }

    /// Pixel x of the spider's axis (the centre column's left edge).
    fn axis_x(self) -> f64 {
        f64::from(self.cols) / 2.0 * self.cw()
    }

    /// Pixels per spider unit (x, y).
    fn ppu(self) -> (f64, f64) {
        (SCALE * self.cw(), SCALE * self.ch() / 2.0)
    }

    /// The sheet's pixel row, or `None` without a sheet.
    fn clip_y(self, pose: &Pose) -> Option<f64> {
        pose.sheet.map(|s| s * self.ch() / 2.0)
    }
}

/// A rectangle of whole cells: where the spider's image goes on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellBox {
    /// First column.
    pub col: u16,
    /// First row.
    pub row: u16,
    /// Columns.
    pub cols: u16,
    /// Rows.
    pub rows: u16,
}

/// The cells that hold the spider and its thread at `pose`, above the sheet edge. `None` when nothing of them is
/// visible (no spider yet, or the sheet has left the top of the screen).
pub fn cell_box(pose: &Pose, scene: Scene) -> Option<CellBox> {
    let (ppx, ppy) = scene.ppu();
    let centre_y = pose.sy * scene.ch() / 2.0;
    let st = model::boot_state(pose);
    let (mut u0, mut v0, mut u1, mut v1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for prim in model::spider_prims(&st) {
        let (a, b, c, d) = prim_bounds(&prim);
        u0 = u0.min(a);
        v0 = v0.min(b);
        u1 = u1.max(c);
        v1 = v1.max(d);
    }
    let axis = scene.axis_x();
    let mut x0 = axis + u0 * ppx;
    let mut x1 = axis + u1 * ppx;
    let mut y0 = centre_y - v1 * ppy;
    let mut y1 = centre_y - v0 * ppy;
    let abdomen_top = model::boot_abdomen_top(pose) * scene.ch() / 2.0;
    if abdomen_top > 0.0 {
        // The thread: from the top of the screen down to the abdomen.
        x0 = x0.min(axis - THREAD_HALF_COLS * scene.cw());
        x1 = x1.max(axis + THREAD_HALF_COLS * scene.cw());
        y0 = y0.min(0.0);
    }
    if let Some(clip) = scene.clip_y(pose) {
        y1 = y1.min(clip);
    }
    y0 = y0.max(0.0);
    y1 = y1.min(f64::from(scene.rows) * scene.ch());
    let (cw, ch) = (scene.cw(), scene.ch());
    let col0 = cells_floor(x0.max(0.0) / cw);
    let col1 = cells_ceil((x1 / cw).min(f64::from(scene.cols)));
    let row0 = cells_floor(y0 / ch);
    let row1 = cells_ceil(y1 / ch);
    (col1 > col0 && row1 > row0).then_some(CellBox {
        col: col0,
        row: row0,
        cols: col1 - col0,
        rows: row1 - row0,
    })
}

/// The RGBA image (straight alpha, row-major, `4 * w * h` bytes) of the spider and its thread for `pose` in `bx`.
/// Pixels below the sheet edge are transparent. Use [`cell_box`] for `bx`.
pub fn draw_spider(pose: &Pose, st: &SpiderState, scene: Scene, bx: CellBox) -> Vec<u8> {
    let (w, h) = scene.image_px(bx);
    let (ox, oy) = (f64::from(bx.col) * scene.cw(), f64::from(bx.row) * scene.ch());
    let blank = || vec![0; 4 * usize::try_from(w * h).unwrap_or(0)];
    let (Some(mut colour), Some(mut body), Some(mut top), Some(mut solid)) = (
        Pixmap::new(w, h),
        Pixmap::new(w, h),
        Pixmap::new(w, h),
        Pixmap::new(w, h),
    ) else {
        return blank();
    };
    let tf = unit_transform(pose, scene, (ox, oy));
    let shapes: Vec<(Key, Shape)> = model::spider_prims(st)
        .iter()
        .filter_map(|p| shape_of(p).map(|s| (p.key(), s)))
        .collect();
    if let Some(thread) = thread_shape(pose, scene, (ox, oy)) {
        paint(
            &mut colour,
            &thread,
            colour_rgb(Key::Thread),
            Transform::identity(),
            true,
        );
    }
    // Painter order: the first shape that contains a point wins, so the later shapes are painted first.
    for (key, shape) in shapes.iter().rev() {
        paint(&mut colour, shape, colour_rgb(*key), tf, !is_eye(*key));
    }
    for (key, shape) in &shapes {
        let aa = !is_eye(*key);
        if *key == Key::Body {
            paint(&mut body, shape, [255; 3], tf, aa);
        }
        if *key != Key::Body && *key != Key::Leg {
            paint(&mut top, shape, [255; 3], tf, aa);
        }
        if *key != Key::Leg {
            paint(&mut solid, shape, [255; 3], tf, aa);
        }
    }
    let steps = EDGE_STEPS.map(|(dx, dy)| {
        let (ppx, ppy) = scene.ppu();
        (round_px(dx * ppx), round_px(dy * ppy))
    });
    let edge = colour_rgb(Key::Edge);
    shade_edges(colour.data_mut(), (&body, &top, &solid), (w, h), steps, edge);
    if let Some(clip) = scene.clip_y(pose) {
        for y in 0..h {
            if oy + f64::from(y) + 0.5 >= clip {
                let row = usize::try_from(y * w * 4).unwrap_or(0);
                let end = row + usize::try_from(w * 4).unwrap_or(0);
                colour.data_mut()[row..end].fill(0);
            }
        }
    }
    straight(colour.data())
}

/// A drawn shape in spider units: a filled path, or a round-capped stroke of the given width.
enum Shape {
    Fill(Path),
    Stroke(Path, f32),
}

fn shape_of(prim: &Prim) -> Option<Shape> {
    match *prim {
        Prim::Ellipse { cx, cy, rx, ry, .. } => {
            let rect = Rect::from_ltrb(f(cx - rx), f(cy - ry), f(cx + rx), f(cy + ry))?;
            PathBuilder::from_oval(rect).map(Shape::Fill)
        }
        Prim::Capsule {
            ax, ay, bx, by, radius, ..
        } if (ax, ay) == (bx, by) => PathBuilder::from_circle(f(ax), f(ay), f(radius)).map(Shape::Fill),
        Prim::Capsule {
            ax, ay, bx, by, radius, ..
        } => {
            let mut pb = PathBuilder::new();
            pb.move_to(f(ax), f(ay));
            pb.line_to(f(bx), f(by));
            pb.finish().map(|p| Shape::Stroke(p, f(2.0 * radius)))
        }
        Prim::Rect { x0, x1, y0, y1, .. } => {
            Rect::from_ltrb(f(x0), f(y0), f(x1), f(y1)).map(|r| Shape::Fill(PathBuilder::from_rect(r)))
        }
    }
}

/// The thread in pixels, from the top of the box down to the abdomen, clipped to the sheet.
fn thread_shape(pose: &Pose, scene: Scene, (ox, oy): (f64, f64)) -> Option<Shape> {
    let bottom = model::boot_abdomen_top(pose) * scene.ch() / 2.0;
    let bottom = scene.clip_y(pose).map_or(bottom, |c| bottom.min(c));
    let axis = scene.axis_x();
    let half = THREAD_HALF_COLS * scene.cw();
    let rect = Rect::from_ltrb(f(axis - half - ox), f(-oy), f(axis + half - ox), f(bottom - oy))?;
    (bottom > 0.0).then(|| Shape::Fill(PathBuilder::from_rect(rect)))
}

/// Spider units to box pixels: x to the right, y up from the spider's centre.
fn unit_transform(pose: &Pose, scene: Scene, (ox, oy): (f64, f64)) -> Transform {
    let (ppx, ppy) = scene.ppu();
    Transform::from_row(
        f(ppx),
        0.0,
        0.0,
        f(-ppy),
        f(scene.axis_x() - ox),
        f(pose.sy * scene.ch() / 2.0 - oy),
    )
}

/// The bounds of a shape in spider units: (x0, y0, x1, y1).
fn prim_bounds(prim: &Prim) -> (f64, f64, f64, f64) {
    match *prim {
        Prim::Ellipse { cx, cy, rx, ry, .. } => (cx - rx, cy - ry, cx + rx, cy + ry),
        Prim::Capsule {
            ax, ay, bx, by, radius, ..
        } => (
            ax.min(bx) - radius,
            ay.min(by) - radius,
            ax.max(bx) + radius,
            ay.max(by) + radius,
        ),
        Prim::Rect { x0, x1, y0, y1, .. } => (x0, y0, x1, y1),
    }
}

/// The eye keys: drawn without anti-aliasing, so their pixels are exactly the Node eye colours (the Node sampler takes
/// each pixel's centre) and no tint of them spills onto the socket around the eye.
fn is_eye(key: Key) -> bool {
    matches!(key, Key::Eye | Key::EyeIris | Key::EyeHi)
}

fn paint(pm: &mut Pixmap, shape: &Shape, rgb: [u8; 3], tf: Transform, anti_alias: bool) {
    let mut paint = Paint {
        anti_alias,
        ..Paint::default()
    };
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    match shape {
        Shape::Fill(path) => pm.fill_path(path, &paint, FillRule::Winding, tf, None),
        Shape::Stroke(path, width) => pm.stroke_path(
            path,
            &paint,
            &Stroke {
                width: *width,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            tf,
            None,
        ),
    }
}

/// The Node edge rule per pixel. A body pixel (body coverage not covered by a top shape such as the π or an eye) takes
/// the edge colour by the largest share of its four neighbours that lies outside the non-leg shapes.
fn shade_edges(
    colour: &mut [u8],
    (body, top, solid): (&Pixmap, &Pixmap, &Pixmap),
    (width, height): (u32, u32),
    steps: [(i32, i32); 4],
    edge: [u8; 3],
) {
    let (body, top, solid) = (body.data(), top.data(), solid.data());
    // The coverage (0..=1) at a pixel of a mask; outside the box nothing is covered.
    let cover = |data: &[u8], col: i32, row: i32| -> f32 {
        let (Ok(col), Ok(row)) = (u32::try_from(col), u32::try_from(row)) else {
            return 0.0;
        };
        if col >= width || row >= height {
            return 0.0;
        }
        let at = usize::try_from((row * width + col) * 4 + 3).unwrap_or(0);
        f32::from(data[at]) / 255.0
    };
    for (index, px) in colour.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if px[3] == 0 {
            continue;
        }
        let (col, row) = (i32_of(index % width as usize), i32_of(index / width as usize));
        let weight = cover(body, col, row) * (1.0 - cover(top, col, row));
        if weight <= 0.0 {
            continue;
        }
        let outside = steps
            .iter()
            .map(|&(dx, dy)| 1.0 - cover(solid, col + dx, row + dy))
            .fold(0.0_f32, f32::max);
        let t = weight * outside;
        if t <= 0.0 {
            continue;
        }
        let a = f32::from(px[3]) / 255.0;
        for (channel, edge_c) in px[..3].iter_mut().zip(edge) {
            *channel = to_u8(f32::from(*channel) * (1.0 - t) + f32::from(edge_c) * a * t);
        }
    }
}

/// Premultiplied RGBA to straight RGBA.
fn straight(premul: &[u8]) -> Vec<u8> {
    let mut out = premul.to_vec();
    for px in out.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[..3].fill(0);
        } else if a < 255 {
            for c in &mut px[..3] {
                *c = to_u8(f32::from(*c) * 255.0 / f32::from(a));
            }
        }
    }
    out
}

// Spider units and pixels: the coordinates are far inside f32, so the rounding is the only loss.
#[expect(
    clippy::cast_possible_truncation,
    reason = "pixel coordinates are far inside f32's range"
)]
fn f(v: f64) -> f32 {
    v as f32
}

#[expect(clippy::cast_possible_truncation, reason = "pixel offsets are a few hundred at most")]
fn round_px(v: f64) -> i32 {
    v.round() as i32
}

fn i32_of(v: usize) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=255"
)]
fn to_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a cell count"
)]
fn cells_floor(v: f64) -> u16 {
    v.floor().clamp(0.0, f64::from(u16::MAX)) as u16
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a cell count"
)]
fn cells_ceil(v: f64) -> u16 {
    v.ceil().clamp(0.0, f64::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose() -> Pose {
        Pose {
            sy: 22.0,
            reach: 0.0,
            pinch: 0.0,
            tuck: 0.0,
            sheet: Some(40.0),
        }
    }

    #[test]
    fn edges_are_anti_aliased() {
        let scene = Scene::new(100, 30, (10, 20));
        let bx = cell_box(&pose(), scene).expect("visible");
        let img = draw_spider(&pose(), &model::boot_state(&pose()), scene, bx);
        let pixels = img.as_chunks::<4>().0;
        let partial = pixels.iter().filter(|p| p[3] > 0 && p[3] < 255).count();
        let opaque = pixels.iter().filter(|p| p[3] == 255).count();
        assert!(partial > 50, "AA edge pixels with intermediate alpha: {partial}");
        assert!(opaque > 1000, "solid pixels: {opaque}");
    }

    #[test]
    fn fixed_pose_matches_its_checksum() {
        let scene = Scene::new(100, 30, (10, 20));
        let bx = cell_box(&pose(), scene).expect("visible");
        let img = draw_spider(&pose(), &model::boot_state(&pose()), scene, bx);
        // FNV-1a over the RGBA bytes: the snapshot of the rasteriser at this pose and cell size.
        let sum = img.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
        assert_eq!((bx.cols, bx.rows), CHECK_BOX, "the box the spider needs");
        assert_eq!(sum, CHECK_SUM, "rasteriser output changed: {sum:#x}");
    }

    const CHECK_BOX: (u16, u16) = (22, 17);
    const CHECK_SUM: u64 = 0x7f89_41b1_f495_f708;

    #[test]
    fn thread_is_grey_at_the_top_of_the_box() {
        let scene = Scene::new(100, 30, (10, 20));
        let bx = cell_box(&pose(), scene).expect("visible");
        let img = draw_spider(&pose(), &model::boot_state(&pose()), scene, bx);
        // The axis is column 50; the thread is 6 px wide there, at the top row of the box.
        let x = (50 - usize::from(bx.col)) * 10 + 2;
        let px = &img[x * 4..x * 4 + 4];
        assert_eq!(&px[..3], &colour_rgb(Key::Thread));
        assert_eq!(px[3], 255);
    }
}
