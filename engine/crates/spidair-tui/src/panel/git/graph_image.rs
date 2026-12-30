//! The commit graph of the Git tab as a raster image: one row of `cell_h` pixels per commit, one lane of `lane_px` pixels
//! per column. Lines are 2 px wide and span the whole row, so the rows join without gaps; a merge's second parent and a
//! branch that forks back are quarter ellipses between the lanes; a commit is a filled disc, a merge a ring, HEAD a disc
//! with a halo. Everything is drawn on a 4x supersampled canvas and averaged down, so the edges are anti-aliased. The
//! background is transparent (the terminal shows through).

use std::hash::{DefaultHasher, Hash, Hasher};

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};

use super::graph::{Node, Ref};

/// The environment variable that chooses the Git tab's graph (`image` or `text`); it overrides `panel.gitGraph`.
pub(crate) const GRAPH_ENV: &str = "SPIDAIR_GIT_GRAPH";

/// Supersampling factor per axis.
const SS: u32 = 4;
/// Half the width of a line, in pixels (a line is 2 px wide).
const HALF_LINE: f32 = 1.0;
/// Lane colours, in column order (the lane's dot, line and curves share one).
const PALETTE: [[u8; 3]; 6] = [
    [0x4f, 0x9d, 0xf7],
    [0x5c, 0xc0, 0x7a],
    [0xe6, 0xb4, 0x3c],
    [0xd9, 0x6b, 0xc4],
    [0x3c, 0xc4, 0xc4],
    [0xe0, 0x6c, 0x5a],
];

/// What a picture shows, as a key: the rows, the lanes and the cell's pixel size (a font size change re-renders it). Two
/// pictures with the same key are the same. The selection is not in the picture: the terminal cells draw it.
pub(crate) fn picture_key(rows: &[&Node], lanes: usize, cell: (u16, u16)) -> u64 {
    let mut hasher = DefaultHasher::new();
    rows.hash(&mut hasher);
    (lanes, cell).hash(&mut hasher);
    hasher.finish()
}

/// A pixel count or index as a float. Pictures are a few thousand pixels a side, far inside `u16`.
fn px(count: u32) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

/// The pixel index a coordinate falls in: the floor, clamped at zero.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is a pixel coordinate of a picture a few thousand pixels wide"
)]
fn pixel_index(coordinate: f32) -> u32 {
    coordinate.floor().max(0.0) as u32
}

/// A colour channel from a 0..=255 float.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255 first"
)]
fn channel(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

/// The columns the picture takes: the widest row, at least one.
pub(crate) fn lane_count(rows: &[Node]) -> usize {
    rows.iter().map(Node::picture_width).max().unwrap_or(1).max(1)
}

/// Premultiplied RGBA at supersampled resolution.
struct Hi {
    w: u32,
    h: u32,
    px: Vec<[f32; 4]>,
}

/// What a shape paints where it covers a sample.
#[derive(Clone, Copy)]
enum Paint {
    /// Over-composites the colour at the given alpha.
    Over([u8; 3], f32),
    /// Erases what is there (a ring's hole).
    Clear,
}

impl Hi {
    fn fill(&mut self, bbox: (f32, f32, f32, f32), inside: impl Fn(f32, f32) -> bool, paint: Paint) {
        let scale = px(SS);
        let x0 = pixel_index(bbox.0 * scale);
        let y0 = pixel_index(bbox.1 * scale);
        let x1 = pixel_index((bbox.2 * scale).ceil()).min(self.w);
        let y1 = pixel_index((bbox.3 * scale).ceil()).min(self.h);
        let samples = (y0..y1).flat_map(|sy| (x0..x1).map(move |sx| (sx, sy)));
        for (sx, sy) in samples {
            let x = (px(sx) + 0.5) / scale;
            let y = (px(sy) + 0.5) / scale;
            if inside(x, y) {
                self.paint((sy * self.w + sx) as usize, paint);
            }
        }
    }

    fn paint(&mut self, index: usize, paint: Paint) {
        match paint {
            Paint::Clear => self.px[index] = [0.0; 4],
            Paint::Over(rgb, alpha) => {
                let dst = self.px[index];
                let keep = 1.0 - alpha;
                let src = |channel: usize| f32::from(rgb.get(channel).copied().unwrap_or(0)) / 255.0 * alpha;
                self.px[index] = [
                    src(0) + dst[0] * keep,
                    src(1) + dst[1] * keep,
                    src(2) + dst[2] * keep,
                    alpha + dst[3] * keep,
                ];
            }
        }
    }
}

/// A vertical line at `cx` from `y0` to `y1`, 2 px wide.
fn draw_vline(hi: &mut Hi, cx: f32, y0: f32, y1: f32, rgb: [u8; 3]) {
    let bbox = (cx - HALF_LINE, y0, cx + HALF_LINE, y1);
    hi.fill(
        bbox,
        |x, y| (x - cx).abs() <= HALF_LINE && y >= y0 && y <= y1,
        Paint::Over(rgb, 1.0),
    );
}

/// A disc of radius `r` at (`cx`, `cy`).
fn draw_disc(hi: &mut Hi, (cx, cy): (f32, f32), r: f32, rgb: [u8; 3], alpha: f32) {
    hi.fill(
        (cx - r, cy - r, cx + r, cy + r),
        |x, y| (x - cx).powi(2) + (y - cy).powi(2) <= r * r,
        Paint::Over(rgb, alpha),
    );
}

/// A ring: a disc of radius `outer` with a hole of radius `inner`, erasing what lies under the hole.
fn draw_ring(hi: &mut Hi, centre: (f32, f32), (outer, inner): (f32, f32), rgb: [u8; 3]) {
    draw_disc(hi, centre, outer, rgb, 1.0);
    let (cx, cy) = centre;
    hi.fill(
        (cx - inner, cy - inner, cx + inner, cy + inner),
        |x, y| (x - cx).powi(2) + (y - cy).powi(2) <= inner * inner,
        Paint::Clear,
    );
}

/// A quarter ellipse centred at `origin` = (`ox`, `oy`), with the semi-axes `(a, b)`: `a` is signed (the arc runs from
/// the centre towards the lane at `ox + a`), `b` is the vertical one. It leaves the centre's line `oy` in direction `dy`
/// (+1 down, -1 up) and reaches the lane vertically, `b` away. 2 px wide.
fn draw_arc(hi: &mut Hi, (ox, oy): (f32, f32), (a, b): (f32, f32), dy: f32, rgb: [u8; 3]) {
    if a == 0.0 || b <= 0.0 {
        return;
    }
    let slack_x = HALF_LINE / a.abs();
    let slack_y = HALF_LINE / b;
    let bbox = (
        ox.min(ox + a) - HALF_LINE,
        oy.min(oy + dy * b) - HALF_LINE,
        ox.max(ox + a) + HALF_LINE,
        oy.max(oy + dy * b) + HALF_LINE,
    );
    let inside = move |x: f32, y: f32| {
        let ax = (x - ox) / a;
        let by = (y - oy) * dy / b;
        if !(-slack_x..=1.0 + slack_x).contains(&ax) || !(-slack_y..=1.0 + slack_y).contains(&by) {
            return false;
        }
        let radius = (ax * ax + by * by).sqrt();
        (radius - 1.0).abs() * a.abs().min(b) <= HALF_LINE
    };
    hi.fill(bbox, inside, Paint::Over(rgb, 1.0));
}

/// The picture of the rows, top to bottom: `lanes` columns of `lane_px` pixels, rows of `cell_h` pixels. The caller
/// gives the column count, so a scrolled window keeps the lanes of the whole graph.
pub(crate) fn render(rows: &[&Node], lanes: usize, lane_px: u32, cell_h: u32) -> RgbaImage {
    let lanes = u32::try_from(lanes).unwrap_or(u32::MAX);
    let width = lanes * lane_px;
    let height = u32::try_from(rows.len()).unwrap_or(u32::MAX) * cell_h;
    let mut hi = Hi {
        w: width * SS,
        h: height * SS,
        px: vec![[0.0; 4]; (width * SS * height * SS) as usize],
    };
    let lp = px(lane_px);
    let row_h = px(cell_h);
    let half_h = row_h / 2.0;
    let cx = |lane: usize| px(u32::try_from(lane).unwrap_or(u32::MAX)) * lp + lp / 2.0;
    let colour = |lane: usize| PALETTE[lane % PALETTE.len()];
    for (index, node) in rows.iter().enumerate() {
        let top = px(u32::try_from(index).unwrap_or(u32::MAX)) * row_h;
        let bottom = top + row_h;
        let middle = top + half_h;
        let column = node.column;
        let dot = (cx(column), middle);
        for (lane, &on) in node.passing.iter().enumerate() {
            if on && lane != column {
                draw_vline(&mut hi, cx(lane), top, bottom, colour(lane));
            }
        }
        for &lane in &node.joins {
            draw_arc(&mut hi, (dot.0, top), (cx(lane) - dot.0, half_h), 1.0, colour(lane));
        }
        for &lane in node.splits.iter().filter(|&&lane| lane != column) {
            draw_arc(&mut hi, (dot.0, bottom), (cx(lane) - dot.0, half_h), -1.0, colour(lane));
        }
        if node.from_above {
            draw_vline(&mut hi, dot.0, top, middle, colour(column));
        }
        if node.below {
            draw_vline(&mut hi, dot.0, middle, bottom, colour(column));
        }
        let rgb = colour(column);
        if node.commit.refs.contains(&Ref::Head) {
            draw_disc(&mut hi, dot, lp * 0.7, rgb, 0.35);
        }
        if node.commit.parents.len() > 1 {
            draw_ring(&mut hi, dot, (lp * 0.42, lp * 0.22), rgb);
        } else {
            draw_disc(&mut hi, dot, lp * 0.38, rgb, 1.0);
        }
    }
    downscale(&hi, width, height)
}

/// The premultiplied sum of one `SS` x `SS` block of the supersampled canvas, which is one output pixel.
fn block_sum(hi: &Hi, x: u32, y: u32) -> [f32; 4] {
    let mut sum = [0.0f32; 4];
    for sy in 0..SS {
        for sx in 0..SS {
            let index = ((y * SS + sy) * hi.w + x * SS + sx) as usize;
            for (total, value) in sum.iter_mut().zip(hi.px[index]) {
                *total += value;
            }
        }
    }
    sum
}

/// Averages each block of the supersampled canvas into one pixel, un-premultiplied.
fn downscale(hi: &Hi, width: u32, height: u32) -> RgbaImage {
    let mut out = RgbaImage::new(width, height);
    let count = px(SS * SS);
    for y in 0..height {
        for x in 0..width {
            let sum = block_sum(hi, x, y);
            let pixel = if sum[3] > 0.0 {
                let rgb = |value: f32| channel(value / sum[3] * 255.0);
                Rgba([rgb(sum[0]), rgb(sum[1]), rgb(sum[2]), channel(sum[3] / count * 255.0)])
            } else {
                Rgba([0, 0, 0, 0])
            };
            out.put_pixel(x, y, pixel);
        }
    }
    out
}

/// The picture as PNG bytes.
///
/// # Errors
///
/// When the encoder fails (it does not for a picture of this kind).
pub(crate) fn encode_png(picture: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            picture.as_raw(),
            picture.width(),
            picture.height(),
            ColorType::Rgba8.into(),
        )
        .map_err(|err| err.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::super::graph::{Commit, layout};
    use super::*;

    fn commit(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.to_owned(),
            short: hash.to_owned(),
            parents: parents.iter().map(|p| (*p).to_owned()).collect(),
            refs: Vec::new(),
            author: "test".to_owned(),
            when: 0,
            subject: hash.to_owned(),
            lit: false,
        }
    }

    const LANE: u32 = 10;
    const ROW: u32 = 20;

    fn alpha_at(picture: &RgbaImage, x: u32, y: u32) -> u8 {
        picture.get_pixel(x, y)[3]
    }

    #[test]
    fn a_lane_line_spans_every_row_without_a_gap() {
        // A straight history of five commits: the lane at column 0 runs through all five rows.
        let commits = [
            commit("E", &["D"]),
            commit("D", &["C"]),
            commit("C", &["B"]),
            commit("B", &["A"]),
            commit("A", &[]),
        ];
        let nodes = layout(&commits);
        let refs: Vec<&Node> = nodes.iter().collect();
        let picture = render(&refs, lane_count(&nodes), LANE, ROW);
        let x = LANE / 2;
        // The first commit is a tip (nothing comes into its dot from above) and the last is a root (nothing leaves it
        // below): their outer halves stay empty, the lane between them has no gap.
        for y in ROW / 2 + 1..picture.height() - ROW / 2 {
            if y % ROW == ROW / 2 {
                continue; // the dot itself
            }
            assert_eq!(alpha_at(&picture, x, y), 255, "row y={y} has a gap in the lane line");
        }
    }

    #[test]
    fn a_merge_draws_a_quarter_arc_from_its_dot_into_the_second_lane() {
        // M (row 0) merges A (first parent, lane 0) and B (lane 1); A and B meet at R below.
        let commits = [
            commit("M", &["A", "B"]),
            commit("A", &["R"]),
            commit("B", &["R"]),
            commit("R", &[]),
        ];
        let nodes = layout(&commits);
        let refs: Vec<&Node> = nodes.iter().collect();
        let picture = render(&refs, lane_count(&nodes), LANE, ROW);
        // The arc of row 0 runs from the dot (5, 10) to the lane 1 centre (15, 20). Its midpoint is at about (12.1, 12.9).
        assert!(
            alpha_at(&picture, 12, 12) >= 200,
            "the merge arc is drawn between the lanes"
        );
        // Nothing is drawn right of the arc in that row's top corner.
        assert_eq!(alpha_at(&picture, 18, 2), 0, "no arc outside the two lanes");
    }

    #[test]
    fn the_key_changes_with_the_cell_size_and_not_with_the_selection() {
        let commits = [commit("A", &[])];
        let nodes = layout(&commits);
        let refs: Vec<&Node> = nodes.iter().collect();
        let key = picture_key(&refs, 1, (10, 20));
        assert_eq!(
            key,
            picture_key(&refs, 1, (10, 20)),
            "the same rows and cell are the same picture"
        );
        assert_ne!(
            key,
            picture_key(&refs, 1, (20, 40)),
            "a font size change is another picture"
        );
    }
}
