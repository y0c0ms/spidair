//! Area-sampled glyph renderer for the boot spider: the port of `renderScene` in `extensions/status-line/spider.ts`
//! with the glyph and colour helpers of `assets/mascot/render.ts` and the terminal rules of `lib/terminal.mjs` (the
//! removed Node version: git tag `legacy-node`).
//!
//! A cell is one column by two half-rows. Sextant cells (2 by 3 sub-pixels) take a point sample per sub-pixel. Quadrant
//! cells take an 8 by 8 grid, so a quadrant pixel is the area under it: thin strokes beat empty space, and cells holding
//! only silk (web, thread) become braille dots. Each cell keeps its two most common colours as foreground and
//! background; the π and the eyes always win one of them.
//!
//! The sampler returns the colour of the scene at a point (`None` for empty). Classes of the spider palette (π, eyes,
//! body, silk) are matched by colour value, which is what the TS code does with its keys.

/// An sRGB colour.
pub type Rgb = [u8; 3];

/// Glyph set of the spider: sextants (2 by 3 sub-pixels) or quadrants (2 by 2). The spider is drawn in the nerd tier only
/// (see [`GlyphTier`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphMode {
    /// Unicode 13 sextants.
    Sextant,
    /// Quadrant blocks and braille silk.
    Quadrant,
}

/// Colour depth of the output: exact RGB, or the nearest entry of the 256-colour cube.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    /// 24-bit colour: the sampled RGB as is.
    TrueColor,
    /// 256 colours: each channel rounded to the cube levels (render.ts `ansi256Index`).
    Ansi256,
}

/// One rendered cell. `fg` or `bg` of `None` is the terminal default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellOut {
    /// The glyph; a space for an empty cell.
    pub ch: char,
    /// Foreground colour, or `None` for the terminal default.
    pub fg: Option<Rgb>,
    /// Background colour, or `None` for the terminal default.
    pub bg: Option<Rgb>,
}

const BLANK: CellOut = CellOut {
    ch: ' ',
    fg: None,
    bg: None,
};

// Palette classes (spider.ts COLOURS, by value).
const BODY: Rgb = [0x17, 0x18, 0x1f];
const EDGE: Rgb = [0x34, 0x37, 0x46];
const SPEC: Rgb = [0x6e, 0x72, 0x84];
const EYE: Rgb = [0x5a, 0x60, 0x80];
const RED: Rgb = [0xe5, 0x48, 0x4d];
const GLINT: Rgb = [0xff, 0x9d, 0xa0];
const EYE_IRIS: Rgb = [0xaa, 0xb2, 0xe6];
const EYE_HI: Rgb = [0xff, 0xff, 0xff];
const THREAD: Rgb = [0x5a, 0x5a, 0x5a];
const WEB: Rgb = [0x2c, 0x33, 0x66];
const WEB_NEW: Rgb = [0x6c, 0x8c, 0xff];

// The π and the eyes win one of a cell's two colours, in this order.
// The sheet strip's paper (the boot scene only) shares like those colours: a strip that touches four samples of a
// quadrant pixel shows there (a deliberate difference from the Node renderer, where empty space could win it with
// 12 * 0.4 = 4.8 > 4).
const PAPER: Rgb = [0x5b, 0x6e, 0xe1];
const MUST: [Rgb; 5] = [RED, GLINT, EYE_HI, EYE_IRIS, PAPER];
const DARK: [Rgb; 4] = [BODY, EDGE, SPEC, EYE];
const SILK: [Rgb; 3] = [THREAD, WEB, WEB_NEW];

// Quadrant pass: an 8 by 8 sample grid per cell; a quadrant pixel is a 4 by 4 block of it.
const GRID: usize = 8;
const MUST_SHARE: u32 = 4;
const NULL_WEIGHT: f64 = 0.4;
// Braille dot bits by (row, column) of the 2 by 4 dot block.
const BRAILLE: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
const OFFSETS_8: [f64; 8] = [0.0625, 0.1875, 0.3125, 0.4375, 0.5625, 0.6875, 0.8125, 0.9375];
const OFFSETS_4: [f64; 8] = [0.125, 0.375, 0.625, 0.875, 1.125, 1.375, 1.625, 1.875];
const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

// Codepoints of the glyph tables, by bit pattern, generated from Unicode 16 character names.
const SEXTANT_CODEPOINTS: [u32; 64] = [
    0x20, 0x1FB00, 0x1FB01, 0x1FB02, 0x1FB03, 0x1FB04, 0x1FB05, 0x1FB06, 0x1FB07, 0x1FB08, 0x1FB09, 0x1FB0A, 0x1FB0B,
    0x1FB0C, 0x1FB0D, 0x1FB0E, 0x1FB0F, 0x1FB10, 0x1FB11, 0x1FB12, 0x1FB13, 0x258C, 0x1FB14, 0x1FB15, 0x1FB16, 0x1FB17,
    0x1FB18, 0x1FB19, 0x1FB1A, 0x1FB1B, 0x1FB1C, 0x1FB1D, 0x1FB1E, 0x1FB1F, 0x1FB20, 0x1FB21, 0x1FB22, 0x1FB23,
    0x1FB24, 0x1FB25, 0x1FB26, 0x1FB27, 0x2590, 0x1FB28, 0x1FB29, 0x1FB2A, 0x1FB2B, 0x1FB2C, 0x1FB2D, 0x1FB2E, 0x1FB2F,
    0x1FB30, 0x1FB31, 0x1FB32, 0x1FB33, 0x1FB34, 0x1FB35, 0x1FB36, 0x1FB37, 0x1FB38, 0x1FB39, 0x1FB3A, 0x1FB3B, 0x2588,
];
const QUADRANT_CODEPOINTS: [u32; 16] = [
    0x20, 0x2598, 0x259D, 0x2580, 0x2596, 0x258C, 0x259E, 0x259B, 0x2597, 0x259A, 0x2590, 0x259C, 0x2584, 0x2599,
    0x259F, 0x2588,
];

// ------------------------------------------------------------------ terminal rules (lib/terminal.mjs)

fn lower(env: &dyn Fn(&str) -> Option<String>, name: &str) -> String {
    env(name).unwrap_or_default().to_lowercase()
}

// JS truthiness of an env var: set and not empty.
fn truthy(env: &dyn Fn(&str) -> Option<String>, name: &str) -> bool {
    env(name).is_some_and(|v| !v.is_empty())
}

// The first four terminals of terminalName, the ones that draw sextants: any of them makes the glyph set sextant.
fn draws_sextants(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let prog = lower(env, "TERM_PROGRAM");
    truthy(env, "WEZTERM_PANE")
        || truthy(env, "WEZTERM_EXECUTABLE")
        || prog == "wezterm"
        || truthy(env, "KITTY_WINDOW_ID")
        || prog == "kitty"
        || prog == "ghostty"
        || truthy(env, "GHOSTTY_RESOURCES_DIR")
        || lower(env, "TERM").starts_with("foot")
}

/// Glyph set of lib/terminal.mjs `glyphMode`: `SPIDAIR_GLYPHS=sextant|quadrant` forces it (any case), sextant
/// terminals (`WezTerm`, Kitty, Ghostty, foot) get sextants, everything else quadrants.
///
/// `None` is `ascii` in Node (a Windows console without unicode fonts). The env closure cannot tell that case, so
/// this assumes a unicode-capable platform and never returns `None`; the boot path has no ascii form anyway.
#[must_use]
pub fn glyph_mode(env: &dyn Fn(&str) -> Option<String>) -> Option<GlyphMode> {
    match lower(env, "SPIDAIR_GLYPHS").as_str() {
        "sextant" => Some(GlyphMode::Sextant),
        "quadrant" => Some(GlyphMode::Quadrant),
        _ if draws_sextants(env) => Some(GlyphMode::Sextant),
        _ => Some(GlyphMode::Quadrant),
    }
}

/// Colour depth of lib/terminal.mjs `colorDepth`: `None` for no colour (`NO_COLOR` set and not empty, or a terminal that
/// is not known to have colour), truecolor from COLORTERM or a truecolor terminal, ansi256 from a 256color TERM.
#[must_use]
pub fn colour_depth(env: &dyn Fn(&str) -> Option<String>) -> Option<Depth> {
    if truthy(env, "NO_COLOR") {
        return None;
    }
    let colorterm = lower(env, "COLORTERM");
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        return Some(Depth::TrueColor);
    }
    let prog = lower(env, "TERM_PROGRAM");
    if truthy(env, "WT_SESSION")
        || truthy(env, "WEZTERM_PANE")
        || matches!(prog.as_str(), "wezterm" | "vscode" | "iterm.app")
        || env("ConEmuANSI").as_deref() == Some("ON")
    {
        return Some(Depth::TrueColor);
    }
    if lower(env, "TERM").contains("256color") {
        return Some(Depth::Ansi256);
    }
    None
}

/// The glyph set of the boot animation (boot.ts `autoGlyphs`): sextant only where it is sextant, else quadrant.
#[must_use]
pub fn boot_glyph(env: &dyn Fn(&str) -> Option<String>) -> GlyphMode {
    if glyph_mode(env) == Some(GlyphMode::Sextant) {
        GlyphMode::Sextant
    } else {
        GlyphMode::Quadrant
    }
}

/// The colour depth of the boot animation (boot.ts `bootDepth`): truecolor only where it is truecolor, else ansi256.
#[must_use]
pub fn boot_depth(env: &dyn Fn(&str) -> Option<String>) -> Depth {
    if colour_depth(env) == Some(Depth::TrueColor) {
        Depth::TrueColor
    } else {
        Depth::Ansi256
    }
}

// ------------------------------------------------------------------ glyph tier (the welcome and the boot animation)

/// The glyph set the welcome and the boot animation draw with, from the TUI's icon mode (`status-line.icons`,
/// `SPIDAIR_GLYPHS`, `auto`; see `spidair_tui::prompt_frame::icons`). `Nerd` draws the mascot, the sextant or quadrant
/// art of [`glyph_mode`], and the boot animation. `Unicode` and `Ascii` draw no mascot at all: the welcome has no art
/// column and the boot animation does not play. They set the welcome's marks and its ASCII form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphTier {
    /// The mascot, in the terminal's sextant or quadrant glyph set ([`glyph_mode`]).
    Nerd,
    /// Characters every default Windows console font has; no mascot.
    Unicode,
    /// ASCII only; no mascot.
    Ascii,
}

/// The glyph set of the spider in `tier`: [`boot_glyph`] in the nerd tier (the terminal's sextant or quadrant set, which
/// `SPIDAIR_GLYPHS=sextant|quadrant` may force), `None` in the others, which draw no spider.
#[must_use]
pub fn tier_glyph(tier: GlyphTier, env: &dyn Fn(&str) -> Option<String>) -> Option<GlyphMode> {
    match tier {
        GlyphTier::Nerd => Some(boot_glyph(env)),
        GlyphTier::Unicode | GlyphTier::Ascii => None,
    }
}

// ------------------------------------------------------------------ colour (render.ts)

fn lum(c: Rgb) -> f64 {
    0.3 * f64::from(c[0]) + 0.59 * f64::from(c[1]) + 0.11 * f64::from(c[2])
}

// Nearest cube level; a tie goes to the lower level, as render.ts `cubeIndex` does.
fn cube_level(v: u8) -> u8 {
    let mut best = 0;
    for (i, &level) in CUBE_LEVELS.iter().enumerate().skip(1) {
        if i32::from(level).abs_diff(i32::from(v)) < i32::from(CUBE_LEVELS[best]).abs_diff(i32::from(v)) {
            best = i;
        }
    }
    CUBE_LEVELS[best]
}

fn shown(c: Rgb, depth: Depth) -> Rgb {
    match depth {
        Depth::TrueColor => c,
        Depth::Ansi256 => [cube_level(c[0]), cube_level(c[1]), cube_level(c[2])],
    }
}

fn is_silk(k: Option<Rgb>) -> bool {
    k.is_none_or(|c| SILK.contains(&c))
}

// ------------------------------------------------------------------ tallies

// Colours of a cell in first-seen order with their counts (a JS Map), at most one entry per distinct colour.
#[derive(Default)]
struct Tally {
    keys: [Option<Rgb>; GRID * 2],
    counts: [u32; GRID * 2],
    len: usize,
}

impl Tally {
    fn add(&mut self, k: Option<Rgb>) {
        if let Some(i) = self.keys[..self.len].iter().position(|&x| x == k) {
            self.counts[i] += 1;
        } else {
            self.keys[self.len] = k;
            self.counts[self.len] = 1;
            self.len += 1;
        }
    }

    fn count(&self, k: Option<Rgb>) -> u32 {
        self.keys[..self.len]
            .iter()
            .position(|&x| x == k)
            .map_or(0, |i| self.counts[i])
    }

    fn entries(&self) -> impl Iterator<Item = (Option<Rgb>, u32)> + '_ {
        (0..self.len).map(|i| (self.keys[i], self.counts[i]))
    }

    // Stable sort by count, most common first: equal counts keep first-seen order (JS Array sort is stable).
    fn rank(&mut self) {
        for i in 1..self.len {
            let mut j = i;
            while j > 0 && self.counts[j - 1] < self.counts[j] {
                self.counts.swap(j - 1, j);
                self.keys.swap(j - 1, j);
                j -= 1;
            }
        }
    }
}

// ------------------------------------------------------------------ cells

// One cell from its sub-pixel colours (row-major, `sw` wide): the two most common colours become fg and bg, and the
// sub-pixels nearest the foreground set the bits of the glyph (cellFrom in spider.ts).
fn cell_from(subs: &[Option<Rgb>], sw: usize, codepoints: &[u32], depth: Depth) -> CellOut {
    let mut t = Tally::default();
    for &s in subs {
        t.add(s);
    }
    t.rank();
    let (mut first, mut second) = (t.keys[0], if t.len > 1 { t.keys[1] } else { None });
    if first.is_none() {
        (first, second) = (second, None);
    }
    let Some(mut a) = first else {
        return BLANK;
    };
    let mut b = second;
    if let Some(must) = MUST.iter().copied().find(|&m| t.count(Some(m)) > 0)
        && a != must
        && b != Some(must)
    {
        if DARK.contains(&a) {
            b = Some(must);
        } else {
            b = Some(a);
            a = must;
        }
    }
    let near = |k: Option<Rgb>| -> Option<Rgb> {
        if k == Some(a) || k == b {
            return k;
        }
        match (k, b) {
            (None, _) => b,
            (Some(_), None) => Some(a),
            (Some(kc), Some(bc)) => {
                if (lum(kc) - lum(a)).abs() <= (lum(kc) - lum(bc)).abs() {
                    Some(a)
                } else {
                    Some(bc)
                }
            }
        }
    };
    let mut bits = 0_usize;
    for (idx, &s) in subs.iter().enumerate() {
        if near(s) == Some(a) {
            let (col, row) = (idx % sw, idx / sw);
            bits |= 1 << (row * 2 + col);
        }
    }
    let ch = glyph(codepoints, bits);
    CellOut {
        ch,
        fg: Some(shown(a, depth)),
        bg: b.map(|c| shown(c, depth)),
    }
}

fn glyph(codepoints: &[u32], bits: usize) -> char {
    if bits == 0 {
        return ' ';
    }
    char::from_u32(codepoints[bits]).unwrap_or('\u{FFFD}')
}

// Quadrant cell: the grid pass. A cell with only silk becomes braille dots; otherwise each quadrant pixel takes the
// colour of its area (the π and the eyes need a quarter of it, empty space counts a little less than a stroke).
fn quadrant_cell(
    sample: &dyn Fn(f64, f64) -> Option<Rgb>,
    c: u16,
    r: u16,
    depth: Depth,
    grid: &mut [Option<Rgb>; 64],
) -> CellOut {
    // Sample offsets (i + 0.5) / 8 and (j + 0.5) / 4 are exact in binary, so the table gives the same points as the TS.
    let mut solid = false;
    let mut any = false;
    for (j, &dy) in OFFSETS_4.iter().enumerate() {
        let y = f64::from(r) * 2.0 + dy;
        for (i, &dx) in OFFSETS_8.iter().enumerate() {
            let k = sample(f64::from(c) + dx, y);
            grid[j * GRID + i] = k;
            any |= k.is_some();
            solid |= k.is_some() && !is_silk(k);
        }
    }
    if !any {
        return BLANK;
    }
    if !solid {
        return braille_cell(grid, depth);
    }
    let mut subs = [None; 4];
    for (p, sub) in subs.iter_mut().enumerate() {
        let (pj, pi) = (p / 2, p % 2);
        let mut t = Tally::default();
        for j in 0..4 {
            for i in 0..4 {
                t.add(grid[(pj * 4 + j) * GRID + pi * 4 + i]);
            }
        }
        *sub = MUST
            .iter()
            .copied()
            .find(|&m| t.count(Some(m)) >= MUST_SHARE)
            .map_or_else(|| most_common(&t), Some);
    }
    cell_from(&subs, 2, &QUADRANT_CODEPOINTS, depth)
}

// The colour of a quadrant pixel: the first colour with the most weight, empty space weighing NULL_WEIGHT.
fn most_common(t: &Tally) -> Option<Rgb> {
    let mut best = None;
    let mut score = -1.0;
    for (k, n) in t.entries() {
        let s = if k.is_none() {
            f64::from(n) * NULL_WEIGHT
        } else {
            f64::from(n)
        };
        if s > score {
            best = k;
            score = s;
        }
    }
    best
}

// Silk only: a braille dot is on when its 4 by 2 block touches a stroke; the cell takes the most common silk colour.
fn braille_cell(grid: &[Option<Rgb>; 64], depth: Depth) -> CellOut {
    let mut bits = 0_u32;
    let mut t = Tally::default();
    for (dj, row) in BRAILLE.iter().enumerate() {
        for (di, &dot) in row.iter().enumerate() {
            let hit = (0_usize..8).find_map(|q| grid[(dj * 2 + (q >> 2)) * GRID + di * 4 + (q & 3)]);
            if let Some(h) = hit {
                bits |= dot;
                t.add(Some(h));
            }
        }
    }
    let mut k = WEB;
    let mut best = 0;
    for (key, n) in t.entries() {
        if n > best {
            if let Some(c) = key {
                k = c;
            }
            best = n;
        }
    }
    let ch = char::from_u32(0x2800 + bits).unwrap_or('\u{FFFD}');
    CellOut {
        ch,
        fg: Some(shown(k, depth)),
        bg: None,
    }
}

/// Renders the scene into `rows` rows of `cols` cells. `sample(x, y)` takes columns (x) and half-rows (y) and returns
/// the colour there, or `None` for empty. `span(row)` gives the column range `[start, end)` sampled on that row; `None`
/// skips the row (its cells are blank). Port of `renderScene` in spider.ts.
///
/// The sextant and quadrant sets assume the platform draws those glyphs (see [`glyph_mode`]).
#[must_use]
pub fn render_scene(
    sample: &dyn Fn(f64, f64) -> Option<Rgb>,
    cols: u16,
    rows: u16,
    mode: GlyphMode,
    depth: Depth,
    span: &dyn Fn(u16) -> Option<(u16, u16)>,
) -> Vec<Vec<CellOut>> {
    let mut grid = [None; 64];
    let mut out = Vec::with_capacity(usize::from(rows));
    for r in 0..rows {
        let active = span(r);
        let mut line = Vec::with_capacity(usize::from(cols));
        for c in 0..cols {
            let inside = active.is_some_and(|(a, b)| c >= a && c < b);
            line.push(if inside {
                match mode {
                    GlyphMode::Quadrant => quadrant_cell(sample, c, r, depth, &mut grid),
                    GlyphMode::Sextant => sextant_cell(sample, c, r, depth),
                }
            } else {
                BLANK
            });
        }
        out.push(line);
    }
    out
}

fn sextant_cell(sample: &dyn Fn(f64, f64) -> Option<Rgb>, c: u16, r: u16, depth: Depth) -> CellOut {
    let mut subs = [None; 6];
    for j in 0_u8..3 {
        for i in 0_u8..2 {
            let x = f64::from(c) + f64::midpoint(f64::from(i), 0.5);
            let y = f64::from(r) * 2.0 + ((f64::from(j) + 0.5) * 2.0) / 3.0;
            subs[usize::from(j) * 2 + usize::from(i)] = sample(x, y);
        }
    }
    cell_from(&subs, 2, &SEXTANT_CODEPOINTS, depth)
}
