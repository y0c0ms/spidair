//! The kitty raster of the boot spider (`boot::raster`) against the Node model it ports: the coverage mask against the
//! point model's hit mask, and the leg tips against the sheet edge, both in the text path's pixel mapping.

use spidair_boot::model::{self, Key, SpiderState, spider_pixel};
use spidair_boot::pose::{Pose, SCALE, pose_at};
use spidair_boot::raster::{self, CellBox, Scene};

/// Cell size of the test terminal in pixels (width, height), and its columns.
const CELL: (u16, u16) = (10, 20);
const COLS: u16 = 100;

fn scene() -> Scene {
    Scene::new(COLS, 30, CELL)
}

/// The raster's coverage at `pose`: `true` where alpha is at least one half, in the box `bx`.
fn coverage(pose: &Pose, st: &SpiderState, bx: CellBox) -> Vec<bool> {
    let img = raster::draw_spider(pose, st, scene(), bx);
    let (w, h) = scene().image_px(bx);
    (0..w * h)
        .map(|i| img[usize::try_from(i * 4 + 3).unwrap_or(0)] >= 128)
        .collect()
}

// Spider units at a pixel centre of the box, the inverse of the text path's mapping (`boot_sampler`): x in columns
// from the axis, y in half-rows from the spider centre, both divided by SCALE. `None` above the thread's end.
fn unit_at(pose: &Pose, bx: CellBox, x: u32, y: u32) -> Option<(f64, f64)> {
    let (cw, ch) = (f64::from(CELL.0), f64::from(CELL.1));
    let px = f64::from(bx.col) * cw + f64::from(x) + 0.5;
    let py = f64::from(bx.row) * ch + f64::from(y) + 0.5;
    let u = (px - f64::from(COLS) / 2.0 * cw) / (SCALE * cw);
    let v = -(py - pose.sy * ch / 2.0) / (SCALE * ch / 2.0);
    // Above the abdomen top the thread is drawn, not the spider: compare the spider only.
    (v <= 7.2).then_some((u, v))
}

#[test]
fn coverage_matches_the_node_hit_mask() {
    let poses = [
        Pose {
            sy: 22.0,
            ..Pose::default()
        },
        Pose {
            sy: 30.0,
            tuck: 0.3,
            reach: 0.6,
            ..Pose::default()
        },
        Pose {
            sy: 42.4,
            reach: 1.0,
            pinch: 1.0,
            ..Pose::default()
        },
    ];
    for pose in poses {
        let st = model::boot_state(&pose);
        let bx = raster::cell_box(&pose, scene()).expect("visible");
        let (w, h) = scene().image_px(bx);
        let mask = coverage(&pose, &st, bx);
        // The pixels of the spider's own box (above the thread), as (hit, covered).
        let pairs = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter_map(|(x, y)| {
            let (u, v) = unit_at(&pose, bx, x, y)?;
            let cov = mask[usize::try_from(y * w + x).unwrap_or(0)];
            Some((spider_pixel(u, v, &st).is_some(), cov))
        });
        let (inter, union) = pairs.fold((0_u32, 0_u32), |(i, u), (hit, cov)| {
            (i + u32::from(hit && cov), u + u32::from(hit || cov))
        });
        let iou = f64::from(inter) / f64::from(union);
        assert!(
            iou > 0.9,
            "IoU {iou:.4} at sy {}: the raster is not the Node shape",
            pose.sy
        );
    }
}

#[test]
fn leg_tips_meet_the_sheet_edge_at_the_climb() {
    // The climb's first pose: the sheet edge is at the leg tips (`climbPose`, boot.ts:84).
    let pose = pose_at(2600.0, 30);
    let sheet_px = pose.sheet.expect("the sheet is on screen") * f64::from(CELL.1) / 2.0;
    let bx = raster::cell_box(&pose, scene()).expect("visible");
    let (w, h) = scene().image_px(bx);
    let mask = coverage(&pose, &model::boot_state(&pose), bx);
    let lowest = (0..h)
        .rev()
        .find(|&y| (0..w).any(|x| mask[usize::try_from(y * w + x).unwrap_or(0)]))
        .expect("legs are drawn");
    // The bottom edge of the lowest covered row, in screen pixels.
    let tip_px = f64::from(bx.row) * f64::from(CELL.1) + f64::from(lowest + 1);
    assert!(
        (tip_px - sheet_px).abs() <= 1.0,
        "lowest leg pixel edge {tip_px} vs sheet edge {sheet_px}"
    );
}

/// The eye colours of the Node palette: socket, iris and highlight.
const EYE_KEYS: [Key; 3] = [Key::Eye, Key::EyeIris, Key::EyeHi];

/// Checks the eyes of one pose: returns (the Node eye pixels, the pixels that differ from the Node eye). A partly
/// transparent eye colour is a halo and fails at once.
fn eye_pixels(t: f64, eye_rgb: &[[u8; 3]]) -> (u32, u32) {
    let pose = pose_at(t, 30);
    let st = model::boot_state(&pose);
    let Some(bx) = raster::cell_box(&pose, scene()) else {
        return (0, 0);
    };
    let img = raster::draw_spider(&pose, &st, scene(), bx);
    let (w, _) = scene().image_px(bx);
    let (mut eyes, mut misses) = (0, 0);
    for (i, px) in img.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (u32::try_from(i).unwrap_or(0) % w, u32::try_from(i).unwrap_or(0) / w);
        let is_eye = eye_rgb.contains(&[px[0], px[1], px[2]]);
        assert!(
            !is_eye || px[3] == 0 || px[3] == 255,
            "t={t}: a halo at ({x}, {y}): {px:?}"
        );
        let drawn_eye = is_eye && px[3] == 255;
        let hit = unit_at(&pose, bx, x, y).and_then(|(u, v)| spider_pixel(u, v, &st));
        let node_eye = hit.is_some_and(|k| EYE_KEYS.contains(&k));
        eyes += u32::from(node_eye || drawn_eye);
        misses += u32::from(node_eye != drawn_eye);
    }
    (eyes, misses)
}

#[test]
fn eye_pixels_are_the_node_colours_with_no_halo() {
    // The kitty eyes are the Node eye colours, hard-edged: no pixel with a partial alpha takes an eye colour (a halo),
    // and the Node's eye pixels are the eye colours at full alpha, except on the rim (at most 3% of the eyes).
    let eye_rgb: Vec<[u8; 3]> = EYE_KEYS.iter().map(|k| model::colour_rgb(*k)).collect();
    let (mut eyes, mut misses) = (0, 0);
    for t in [700.0, 1300.0, 2300.0, 3400.0] {
        let (e, m) = eye_pixels(t, &eye_rgb);
        eyes += e;
        misses += m;
    }
    assert!(eyes > 200, "the eyes were checked: {eyes} pixels");
    assert!(
        misses * 100 <= eyes * 3,
        "rim pixels off the Node eye: {misses} of {eyes}"
    );
}
