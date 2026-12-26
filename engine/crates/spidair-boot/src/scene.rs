//! Paints one [`Pose`] of the boot animation into a ratatui buffer: the spider, its thread and the sheet edge, through the
//! Node-faithful glyph renderer ([`glyph::render_scene`], the port of `renderScene` in `extensions/status-line/spider.ts`).
//!
//! The rows, the glyph set and the colour depth follow `extensions/status-line/boot.ts`: [`active_span`] is its
//! `activeSpan`, [`glyph::boot_glyph`] and [`glyph::boot_depth`] read the terminal the way `bootDepth` and `autoGlyphs`
//! do. The colours are the spider palette, not the theme (Node draws the animation in its own palette too).

use ratatui::buffer::Buffer;
use ratatui::style::Color;

use super::glyph::{self, CellOut, Depth, GlyphTier, Rgb};
use super::model::{self, Key, colour_rgb};
use super::pose::Pose;
use spidair_theme::{Theme, Token};

/// The share of a half-pixel the sheet strip must cover for the half-pixel to be the strip.
const PAPER_MIN: f64 = 0.35;

/// The span of the scene on each row, as boot.ts `activeSpan`: the whole row on the sheet edge, nothing below the sheet,
/// a wide band around the spider while it is near the row, a narrow thread above it, and nothing else. The columns are
/// clipped to `cols`.
pub fn active_span(pose: &Pose, cols: u16) -> impl Fn(u16) -> Option<(u16, u16)> {
    let pose = *pose;
    let cols_i = i32::from(cols);
    let cx = cols_i / 2;
    let clip = move |a: i32, b: i32| {
        let c = |v: i32| u16::try_from(v.clamp(0, cols_i)).unwrap_or(cols);
        (c(a), c(b))
    };
    move |row| {
        let y0 = f64::from(row) * 2.0;
        if let Some(sheet) = pose.sheet {
            if y0 + 2.0 > sheet && y0 <= sheet + 0.7 {
                return Some((0, cols));
            }
            if y0 > sheet {
                return None;
            }
        }
        if (y0 + 1.0 - pose.sy).abs() < 17.0 {
            return Some(clip(cx - 13, cx + 14));
        }
        (y0 < pose.sy).then(|| clip(cx - 1, cx + 2))
    }
}

/// The number of painted rows: rows 0..=edge, where the edge is the last row that holds any sheet half-pixel (see
/// `is_paper`). The strip is always painted in full, and the base starts on the row below it. `None` (no sheet) paints
/// the whole screen; a sheet at or above the top paints nothing.
pub fn painted_rows(sheet: Option<f64>, height: u16) -> u16 {
    match sheet {
        None => height,
        Some(s) if s <= 0.0 => 0,
        Some(s) => {
            // The strip's last half-row is the last one with at least PAPER_MIN of the strip in it.
            let last = s + 0.7 - PAPER_MIN;
            let mut n = 0;
            while n < height && f64::from(n) * 2.0 <= last {
                n += 1;
            }
            n
        }
    }
}

/// Renders a scene of `cols` by `rows` cells with `sample` and `span` and writes it into `buf` at `(x0, y0)`. The glyph
/// set comes from `tier` ([`glyph::tier_glyph`]), the colour depth from `env`. A tier with no glyph set draws nothing.
/// Cells outside `buf` are skipped.
#[expect(
    clippy::too_many_arguments,
    reason = "a painter's frame: the buffer and its origin and size, the sampler and span, the glyph tier and the environment"
)]
pub fn paint_cells(
    buf: &mut Buffer,
    (x0, y0): (u16, u16),
    (cols, rows): (u16, u16),
    sample: &dyn Fn(f64, f64) -> Option<Rgb>,
    span: &dyn Fn(u16) -> Option<(u16, u16)>,
    tier: GlyphTier,
    env: &dyn Fn(&str) -> Option<String>,
) {
    let Some(mode) = glyph::tier_glyph(tier, env) else {
        return;
    };
    let depth = glyph::boot_depth(env);
    let cells = glyph::render_scene(sample, cols, rows, mode, depth, span);
    for (r, line) in cells.iter().enumerate() {
        for (c, out) in line.iter().enumerate() {
            let at = (
                x0.saturating_add(u16::try_from(c).unwrap_or(u16::MAX)),
                y0.saturating_add(u16::try_from(r).unwrap_or(u16::MAX)),
            );
            if let Some(cell) = buf.cell_mut(at) {
                set_cell(cell, out, depth);
            }
        }
    }
}

// One rendered cell into a buffer cell: the glyph, then the colours (`None` is the terminal default).
fn set_cell(cell: &mut ratatui::buffer::Cell, out: &CellOut, depth: Depth) {
    let mut utf8 = [0_u8; 4];
    cell.set_symbol(out.ch.encode_utf8(&mut utf8))
        .set_fg(colour(out.fg, depth))
        .set_bg(colour(out.bg, depth));
}

fn colour(c: Option<Rgb>, depth: Depth) -> Color {
    match (c, depth) {
        (None, _) => Color::Reset,
        (Some([r, g, b]), Depth::TrueColor) => Color::Rgb(r, g, b),
        (Some([r, g, b]), Depth::Ansi256) => Color::Indexed(16 + 36 * cube(r) + 6 * cube(g) + cube(b)),
    }
}

// The index of a 6-level cube channel: the glyph renderer hands out exact cube levels (0, 95, 135, 175, 215, 255).
fn cube(v: u8) -> u8 {
    match v {
        0..=47 => 0,
        48..=114 => 1,
        115..=154 => 2,
        155..=194 => 3,
        195..=234 => 4,
        _ => 5,
    }
}

/// The launcher's label, drawn on the first row while the launcher holds the spider (boot.ts `loadFrame`).
pub const LABEL: &str = "Starting spidair…";

/// Writes `text` ([`LABEL`], or what is loading) dim over the first cells of the first row, where the launcher's padding is (boot.ts takes 17 padding
/// cells off row 0 for it, so the label sits in the cells it leaves and the scene keeps its columns). Cells past the
/// buffer's width are skipped.
pub fn label(buf: &mut Buffer, theme: &Theme, text: &str) {
    let area = buf.area;
    if area.height == 0 {
        return;
    }
    let style = theme.fg(Token::Dim);
    for (i, ch) in text.chars().enumerate() {
        let Ok(dx) = u16::try_from(i) else { break };
        if dx >= area.width {
            break;
        }
        if let Some(cell) = buf.cell_mut((area.x + dx, area.y)) {
            let mut utf8 = [0_u8; 4];
            cell.set_symbol(ch.encode_utf8(&mut utf8)).set_style(style);
        }
    }
}

/// Paints only the sheet strip of `pose` into `buf` (the rows [`active_span`] gives the whole width): the kitty path's
/// text, with the spider drawn as an image, in the glyph tier `tier`. Returns the rows painted, as [`paint`].
pub fn paint_paper(buf: &mut Buffer, pose: &Pose, tier: GlyphTier) -> u16 {
    let area = buf.area;
    let rows = painted_rows(pose.sheet, area.height);
    let span = active_span(pose, area.width);
    let sheet_rows = move |row: u16| span(row).filter(|s| *s == (0, area.width));
    let edge = pose.sheet;
    let strip = move |_x: f64, y: f64| {
        let top = edge?;
        (top <= y && y < top + 0.7).then(|| colour_rgb(Key::Paper))
    };
    let env = |key: &str| std::env::var(key).ok();
    paint_cells(
        buf,
        (area.x, area.y),
        (area.width, rows),
        &strip,
        &sheet_rows,
        tier,
        &env,
    );
    rows
}

/// Paints `pose` into `buf`, in the buffer's own area, with the environment of this process and the glyph tier `tier`. Returns the number of rows painted, from the top: the rows above and including the sheet edge (all the
/// rows when there is no sheet, none once the sheet has left the top of the screen). Rows below the returned count belong
/// to the caller; this never touches them.
pub fn paint(buf: &mut Buffer, pose: &Pose, theme: &Theme, tier: GlyphTier) -> u16 {
    paint_with(buf, pose, theme, &|key| std::env::var(key).ok(), tier)
}

/// [`paint`] with the environment given: the glyph set and depth come from `env`, so a test is independent of the
/// terminal it runs in.
pub fn paint_with(
    buf: &mut Buffer,
    pose: &Pose,
    _theme: &Theme,
    env: &dyn Fn(&str) -> Option<String>,
    tier: GlyphTier,
) -> u16 {
    let area = buf.area;
    let rows = painted_rows(pose.sheet, area.height);
    let sample = model::boot_sampler(pose, area.width);
    paint_cells(
        buf,
        (area.x, area.y),
        (area.width, rows),
        &sample,
        &active_span(pose, area.width),
        tier,
        env,
    );
    rows
}
