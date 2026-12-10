//! The spidair spider as shapes, and the two scenes that use it. A port of `extensions/status-line/spider.ts`
//! (`COLOURS`, `spiderPixel`, `withEdge`, `legGeometry`, the welcome `scene(t)`) and of `bootScene` in `boot.ts`.
//!
//! The spider is a black widow seen from above with a red π on its abdomen, drawn from ellipses and strokes. The
//! point model ([`spider_pixel`], [`spider_key_edged`]) is the Node function. [`spider_prims`] lists the same drawing
//! as ordered shapes for the anti-aliased rasteriser: the first shape that contains a point gives its key, and that
//! reproduces [`spider_pixel`] exactly (the tests check it on a grid). Units: spider units (the centre at 0, 0, the
//! drawing scale is 1); the scenes map them to columns and half-rows with [`SCALE`](super::pose::SCALE).

use std::f64::consts::PI;

use super::pose::{Pose, SCALE};

/// What one sample shows. The names and colours are the `COLOURS` table of `spider.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// The sheet edge strip (the boot scene only).
    Paper,
    /// The black body.
    Body,
    /// The grey rim of the body, next to empty space or a leg (from [`spider_key_edged`]).
    Edge,
    /// Legs and mandibles.
    Leg,
    /// Leg knee colour (not drawn by the spider itself; kept for the table).
    Knee,
    /// Speckle colours of the table, unused by the spider.
    Spec,
    /// Lighter speckle colour of the table, unused by the spider.
    Spec2,
    /// The red π on the abdomen.
    Red,
    /// The π while it glints.
    Glint,
    /// The eye socket.
    Eye,
    /// The eye iris.
    EyeIris,
    /// The eye highlight.
    EyeHi,
    /// The silk from the top of the screen to the spider.
    Thread,
    /// The web rings and spokes.
    Web,
    /// The web while it is spreading (the newest ring).
    WebNew,
}

/// The hex colour of a key (`COLOURS` in `spider.ts`).
pub fn colour_hex(key: Key) -> &'static str {
    match key {
        Key::Paper => "#5B6EE1",
        Key::Body => "#17181f",
        Key::Edge => "#343746",
        Key::Leg => "#4b4f5f",
        Key::Knee => "#80859a",
        Key::Spec => "#6e7284",
        Key::Spec2 => "#b4b8c8",
        Key::Red => "#e5484d",
        Key::Glint => "#ff9da0",
        Key::Eye => "#5a6080",
        Key::EyeIris => "#aab2e6",
        Key::EyeHi => "#ffffff",
        Key::Thread => "#5a5a5a",
        Key::Web => "#2c3366",
        Key::WebNew => "#6c8cff",
    }
}

/// The colour of a key as bytes, parsed from [`colour_hex`].
pub fn colour_rgb(key: Key) -> [u8; 3] {
    let hex = colour_hex(key).trim_start_matches('#');
    let byte = |i: usize| {
        let pair = hex.get(i..i + 2);
        debug_assert!(pair.is_some(), "colour {hex:?} has no byte pair at {i}");
        pair.and_then(|pair| u8::from_str_radix(pair, 16).ok()).unwrap_or(0)
    };
    [byte(0), byte(2), byte(4)]
}

/// A front leg that strikes (`tap` in `spider.ts`): which leg (0 = the first pair) and which side (-1 or 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tap {
    /// Leg pair index: 0 is the first (front) pair, 1 the second.
    pub leg: usize,
    /// -1 for the left leg, 1 for the right leg.
    pub side: i8,
}

/// How the spider is drawn: the same fields as `SpiderState` in `spider.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpiderState {
    /// How far the body is tucked up: the legs fold in by `1 - tuck * 0.28`.
    pub tuck: f64,
    /// The π shows its glint colour.
    pub glint: bool,
    /// A front leg taps.
    pub tap: Option<Tap>,
    /// How far the front legs stretch forward (0..1).
    pub reach: f64,
    /// How tightly the front legs close inward (0..1).
    pub pinch: f64,
    /// Head down: the abdomen markings are mirrored (y -> 6.8 - y), so the π reads upright.
    pub flip: bool,
}

/// One shape of the drawing. [`spider_prims`] lists them in painter order: the first that contains a point wins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Prim {
    /// An axis-aligned ellipse: `((x - cx) / rx)^2 + ((y - cy) / ry)^2 <= 1`.
    Ellipse {
        /// Centre x.
        cx: f64,
        /// Centre y.
        cy: f64,
        /// Radius along x.
        rx: f64,
        /// Radius along y.
        ry: f64,
        /// The key of the inside.
        key: Key,
    },
    /// A stroke with round ends: the points closer than `radius` to the segment a-b (a point when a = b).
    Capsule {
        /// Start x.
        ax: f64,
        /// Start y.
        ay: f64,
        /// End x.
        bx: f64,
        /// End y.
        by: f64,
        /// Half the stroke width (strictly inside: distance < radius).
        radius: f64,
        /// The key of the inside.
        key: Key,
    },
    /// A closed axis-aligned box, `x0 <= x <= x1` and `y0 <= y <= y1`. Exclusive bounds of the Node tests are stored
    /// as the next float, so the containment is exact.
    Rect {
        /// Left edge.
        x0: f64,
        /// Right edge.
        x1: f64,
        /// Top edge.
        y0: f64,
        /// Bottom edge.
        y1: f64,
        /// The key of the inside.
        key: Key,
    },
}

impl Prim {
    /// Whether the point (`x`, `y`) is inside the shape.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        match *self {
            Prim::Ellipse { cx, cy, rx, ry, .. } => {
                let a = (x - cx) / rx;
                let b = (y - cy) / ry;
                a * a + b * b <= 1.0
            }
            Prim::Capsule {
                ax, ay, bx, by, radius, ..
            } => seg_dist(x, y, ax, ay, bx, by) < radius,
            Prim::Rect { x0, x1, y0, y1, .. } => x0 <= x && x <= x1 && y0 <= y && y <= y1,
        }
    }

    /// The key of the shape.
    pub fn key(&self) -> Key {
        match *self {
            Prim::Ellipse { key, .. } | Prim::Capsule { key, .. } | Prim::Rect { key, .. } => key,
        }
    }
}

// Front legs at rest, left side, as [attach, knee, tip] (x, y); the right side mirrors them.
const LEGS: [[[f64; 2]; 3]; 4] = [
    [[-1.1, -3.1], [-4.3, -6.4], [-6.9, -9.0]],
    [[-1.5, -2.6], [-5.2, -4.2], [-8.8, -3.4]],
    [[-1.5, -1.8], [-5.0, -0.4], [-8.0, 2.0]],
    [[-1.1, -1.2], [-4.0, 2.4], [-6.2, 7.2]],
];

// The taps of the welcome scene: a fixed shuffled order (no leg twice in a row), with rests (`TAPS`).
const TAPS: [Option<(usize, i8)>; 11] = [
    Some((0, 1)),
    Some((1, -1)),
    None,
    Some((0, -1)),
    Some((1, 1)),
    Some((0, 1)),
    None,
    Some((1, -1)),
    Some((0, -1)),
    None,
    Some((1, 1)),
];

#[derive(Clone, Copy)]
struct Leg {
    attach: [f64; 2],
    knee: [f64; 2],
    tip: [f64; 2],
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

/// Smoothstep-like in-out curve (`smooth` in `spider.ts`).
fn smooth(v: f64) -> f64 {
    let x = clamp01(v);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

// The eye on side `s` (-1 or 1) at (x, y): the highlight, the iris, the socket, or the side iris; None outside them.
fn eye_key(x: f64, y: f64, s: f64) -> Option<Key> {
    if ell(x, y, s * 0.6, -3.15, 0.52, 0.5) {
        return Some(if ell(x, y, s * 0.6 - 0.16, -3.3, 0.17, 0.16) {
            Key::EyeHi
        } else if ell(x, y, s * 0.6, -3.15, 0.36, 0.35) {
            Key::EyeIris
        } else {
            Key::Eye
        });
    }
    ell(x, y, s * 1.3, -2.6, 0.24, 0.22).then_some(Key::EyeIris)
}

fn ell(x: f64, y: f64, cx: f64, cy: f64, rx: f64, ry: f64) -> bool {
    Prim::Ellipse {
        cx,
        cy,
        rx,
        ry,
        key: Key::Body,
    }
    .contains(x, y)
}

// Distance from (px, py) to the segment a-b; a point when a = b (`segDist`).
fn seg_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0)
    };
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

// How far a tapping leg of pair `leg` strikes: the front pair further than the second.
fn tap_scale(leg: usize) -> f64 {
    if leg == 0 { 1.0 } else { 0.7 }
}

// The eight legs for a pose (`legGeometry`, without its box: the strokes lie inside it, so it never cut one).
fn leg_geometry(st: &SpiderState) -> [Leg; 8] {
    let (tuck, reach, pinch) = (st.tuck, st.reach, st.pinch);
    let mut out = [Leg {
        attach: [0.0; 2],
        knee: [0.0; 2],
        tip: [0.0; 2],
    }; 8];
    let mut o = 0;
    for (i, [[ax0, ay], [kx0, ky0], [tx0, ty0]]) in LEGS.into_iter().enumerate() {
        for side in [-1_i8, 1] {
            let s = f64::from(side);
            let k = 1.0 - tuck * 0.28;
            let (mut kx, mut ky) = (kx0 * k, ky0 * k);
            let (mut tx, mut ty) = (tx0 * k * 0.92, ty0 * k * 0.92);
            if i == 0 && (reach != 0.0 || pinch != 0.0) {
                kx = lerp(lerp(kx, -3.2, reach), -2.6, pinch);
                ky = lerp(ky, -7.4, reach);
                tx = lerp(lerp(tx, -4.2, reach), -1.2, pinch);
                ty = lerp(lerp(ty, -11.2, reach), -10.6, pinch);
            }
            if i == 1 && reach != 0.0 {
                kx = lerp(kx, -4.6, reach * 0.6);
                ky = lerp(ky, -5.8, reach * 0.6);
                tx = lerp(tx, -6.6, reach * 0.6);
                ty = lerp(ty, -8.0, reach * 0.6);
            }
            if st.tap == Some(Tap { leg: i, side }) {
                let u = tap_scale(i);
                kx += 0.4 * u;
                ky -= 0.9 * u;
                tx += 1.4 * u;
                ty -= 1.4 * u;
            }
            out[o] = Leg {
                attach: [ax0 * s, ay],
                knee: [kx * s, ky],
                tip: [tx * s, ty],
            };
            o += 1;
        }
    }
    out
}

/// The spider's shapes in painter order (the order of `spiderPixel`'s tests). The first shape that contains a point
/// gives its key, and `None` when no shape does. The π is a Rect in the abdomen; with `flip` its y-bounds are mirrored
/// (`y' = 6.8 - y`), so the Rect covers the same pixels the Node test does. The abdomen ellipse is symmetric about
/// y = 3.4, so the mirrored π stays inside it. Eyes and the head sit inside the head ellipse (the Node test returns
/// inside it), and the mandible strokes inside their y-window, so the Node clips are no-ops and are not repeated.
pub fn spider_prims(st: &SpiderState) -> Vec<Prim> {
    let mut v = Vec::with_capacity(40);
    push_pi(&mut v, st);
    push_body(&mut v);
    push_head(&mut v);
    push_legs(&mut v, st);
    v
}

// The π, five strokes: π bar, bar droop, left leg, right leg, curled foot. The Node y-tests are on y' (flipped when
// `flip`); `open` marks an exclusive lower bound (`y' > y0`), kept exact with the next float.
fn push_pi(v: &mut Vec<Prim>, st: &SpiderState) {
    let red = if st.glint { Key::Glint } else { Key::Red };
    let mut mark = |x0: f64, x1: f64, y0: f64, open: bool, y1: f64| {
        let (y0, y1) = if st.flip {
            let hi = 6.8 - y0;
            (6.8 - y1, if open { hi.next_down() } else { hi })
        } else {
            (if open { y0.next_up() } else { y0 }, y1)
        };
        v.push(Prim::Rect {
            x0,
            x1,
            y0,
            y1,
            key: red,
        });
    };
    mark(-1.55, 1.6, 1.65, false, 2.3);
    mark(-1.85, -1.4, 2.0, false, 2.75);
    mark(-0.95, -0.45, 2.25, true, 5.1);
    mark(0.45, 0.95, 2.25, true, 4.6);
    mark(0.45, 1.2, 4.6, true, 5.05);
}

// The abdomen and the pedicel (the π is clipped to the abdomen by its painter order, see [`spider_prims`]).
fn push_body(v: &mut Vec<Prim>) {
    v.push(Prim::Ellipse {
        cx: 0.0,
        cy: 3.4,
        rx: 3.3,
        ry: 3.7,
        key: Key::Body,
    });
    v.push(Prim::Ellipse {
        cx: 0.0,
        cy: -0.2,
        rx: 0.6,
        ry: 0.7,
        key: Key::Body,
    });
}

// The head: the eyes inside it, then the head, the chelicerae and the mandibles (all inside their Node tests).
fn push_head(v: &mut Vec<Prim>) {
    for s in [-1.0_f64, 1.0] {
        v.push(Prim::Ellipse {
            cx: s * 0.6 - 0.16,
            cy: -3.3,
            rx: 0.17,
            ry: 0.16,
            key: Key::EyeHi,
        });
        v.push(Prim::Ellipse {
            cx: s * 0.6,
            cy: -3.15,
            rx: 0.36,
            ry: 0.35,
            key: Key::EyeIris,
        });
        v.push(Prim::Ellipse {
            cx: s * 0.6,
            cy: -3.15,
            rx: 0.52,
            ry: 0.5,
            key: Key::Eye,
        });
        v.push(Prim::Ellipse {
            cx: s * 1.3,
            cy: -2.6,
            rx: 0.24,
            ry: 0.22,
            key: Key::EyeIris,
        });
    }
    v.push(Prim::Ellipse {
        cx: 0.0,
        cy: -2.2,
        rx: 1.75,
        ry: 1.95,
        key: Key::Body,
    });
    v.push(Prim::Ellipse {
        cx: -0.5,
        cy: -4.05,
        rx: 0.42,
        ry: 0.5,
        key: Key::Body,
    });
    v.push(Prim::Ellipse {
        cx: 0.5,
        cy: -4.05,
        rx: 0.42,
        ry: 0.5,
        key: Key::Body,
    });
    for s in [-1.0_f64, 1.0] {
        v.push(Prim::Capsule {
            ax: s * 0.8,
            ay: -3.7,
            bx: s * 1.7,
            by: -5.0,
            radius: 0.22,
            key: Key::Leg,
        });
    }
}

// The eight legs: per leg, the joint disc, the attach-to-knee stroke and the knee-to-tip stroke.
fn push_legs(v: &mut Vec<Prim>, st: &SpiderState) {
    for leg in leg_geometry(st) {
        let [kx, ky] = leg.knee;
        v.push(Prim::Capsule {
            ax: kx,
            ay: ky,
            bx: kx,
            by: ky,
            radius: 0.42,
            key: Key::Leg,
        });
        let [ax, ay] = leg.attach;
        v.push(Prim::Capsule {
            ax,
            ay,
            bx: kx,
            by: ky,
            radius: 0.36,
            key: Key::Leg,
        });
        let [tx, ty] = leg.tip;
        v.push(Prim::Capsule {
            ax: kx,
            ay: ky,
            bx: tx,
            by: ty,
            radius: 0.27,
            key: Key::Leg,
        });
    }
}

/// The spider's key at (`x`, `y`) in spider units, without the edge (`spiderPixel`). `None` is empty.
pub fn spider_pixel(x: f64, y: f64, st: &SpiderState) -> Option<Key> {
    // Nothing reaches outside this box: a cheap exit (`spiderPixel`).
    if !(-11.0..=11.0).contains(&x) || !(-13.0..=8.0).contains(&y) {
        return None;
    }
    if ell(x, y, 0.0, 3.4, 3.3, 3.7) {
        let red = if st.glint { Key::Glint } else { Key::Red };
        let y = if st.flip { 6.8 - y } else { y };
        if (1.65..=2.3).contains(&y) && (-1.55..=1.6).contains(&x) {
            return Some(red);
        }
        if (-1.85..=-1.4).contains(&x) && (2.0..=2.75).contains(&y) {
            return Some(red);
        }
        if (-0.95..=-0.45).contains(&x) && y > 2.25 && y <= 5.1 {
            return Some(red);
        }
        if (0.45..=0.95).contains(&x) && y > 2.25 && y <= 4.6 {
            return Some(red);
        }
        if (0.45..=1.2).contains(&x) && y > 4.6 && y <= 5.05 {
            return Some(red);
        }
        return Some(Key::Body);
    }
    if ell(x, y, 0.0, -0.2, 0.6, 0.7) {
        return Some(Key::Body);
    }
    if ell(x, y, 0.0, -2.2, 1.75, 1.95) {
        for s in [-1.0_f64, 1.0] {
            if let Some(k) = eye_key(x, y, s) {
                return Some(k);
            }
        }
        return Some(Key::Body);
    }
    if ell(x, y, -0.5, -4.05, 0.42, 0.5) || ell(x, y, 0.5, -4.05, 0.42, 0.5) {
        return Some(Key::Body);
    }
    for s in [-1.0_f64, 1.0] {
        if seg_dist(x, y, s * 0.8, -3.7, s * 1.7, -5.0) < 0.22 {
            return Some(Key::Leg);
        }
    }
    for leg in leg_geometry(st) {
        let [kx, ky] = leg.knee;
        if (x - kx).hypot(y - ky) < 0.42 {
            return Some(Key::Leg);
        }
        let [ax, ay] = leg.attach;
        if seg_dist(x, y, ax, ay, kx, ky) < 0.36 {
            return Some(Key::Leg);
        }
        let [tx, ty] = leg.tip;
        if seg_dist(x, y, kx, ky, tx, ty) < 0.27 {
            return Some(Key::Leg);
        }
    }
    None
}

/// Body pixels next to empty space or a leg get a neutral grey edge, so the black body reads on a black terminal
/// (`withEdge`). The neighbours are taken in the same coordinates as `f`.
fn with_edge<F: Fn(f64, f64) -> Option<Key>>(f: F) -> impl Fn(f64, f64) -> Option<Key> {
    move |x, y| {
        let v = f(x, y);
        if v != Some(Key::Body) {
            return v;
        }
        for (dx, dy) in [(0.45, 0.0), (-0.45, 0.0), (0.0, 0.6), (0.0, -0.6)] {
            match f(x + dx, y + dy) {
                None | Some(Key::Leg | Key::Knee) => return Some(Key::Edge),
                Some(_) => {}
            }
        }
        v
    }
}

/// [`spider_pixel`] with the edge applied (`withEdge(spiderPixel)`).
pub fn spider_key_edged(x: f64, y: f64, st: &SpiderState) -> Option<Key> {
    with_edge(|x, y| spider_pixel(x, y, st))(x, y)
}

// ------------------------------------------------------------------ boot scene (boot.ts `bootScene`)

/// The spider's state in the boot scene at `pose`: head down (`flip`), with the pose's tuck and leg reach.
pub fn boot_state(pose: &Pose) -> SpiderState {
    SpiderState {
        tuck: pose.tuck,
        reach: pose.reach,
        pinch: pose.pinch,
        flip: true,
        ..SpiderState::default()
    }
}

/// The thread's top-to-abdomen extent in half-rows: the thread runs from the top of the screen down to this y
/// (`bootScene`'s `abdomenTop`).
pub fn boot_abdomen_top(pose: &Pose) -> f64 {
    pose.sy - 7.2 * SCALE
}

/// The boot scene's colour sampler: the sheet strip, the head-down spider and its thread, at a pose, on a terminal of
/// `cols` columns. Input x in cells, y in half-rows; output the colour of the first thing there, or `None` (empty).
pub fn boot_sampler(pose: &Pose, cols: u16) -> impl Fn(f64, f64) -> Option<[u8; 3]> {
    let cx = f64::from(cols) / 2.0;
    let sy = pose.sy;
    let sheet = pose.sheet;
    let st = boot_state(pose);
    let spider = with_edge(move |x, y| spider_pixel((x - cx) / SCALE, -(y - sy) / SCALE, &st));
    let abdomen_top = boot_abdomen_top(pose);
    move |x, y| {
        if let Some(edge) = sheet
            && y >= edge
        {
            return (y < edge + 0.7).then(|| colour_rgb(Key::Paper));
        }
        if let Some(k) = spider(x, y) {
            return Some(colour_rgb(k));
        }
        if (x - cx).abs() < 0.3 && y < abdomen_top && y >= 0.0 {
            return Some(colour_rgb(Key::Thread));
        }
        None
    }
}

// ------------------------------------------------------------------ welcome scene (spider.ts `scene`)

// Units of the welcome scene: columns and half-rows. The web is centred on (CX, CY).
const SCENE_CX: f64 = 17.0;
const SCENE_CY: f64 = 15.0;
const SPOKES: usize = 16;
const RINGS: [f64; 5] = [3.0, 5.4, 7.8, 10.2, 12.6];
/// The drop of the welcome spider, in ms (`DROP_MS` in `spider.ts`).
const SCENE_DROP_MS: f64 = 1200.0;
/// The welcome holds the drop, then idles from this time (`INTRO_MS`).
const SCENE_IDLE_MS: f64 = 2400.0;

// cos/sin of the spoke angles, a few past a full turn (`SPOKE_COS` / `SPOKE_SIN`).
fn spoke_table(f: fn(f64) -> f64) -> [f64; SPOKES + 3] {
    std::array::from_fn(|k| f(spoke_angle(k)))
}

// The angle of spoke `k` (`(k * 2 * Math.PI) / SPOKES`).
fn spoke_angle(k: usize) -> f64 {
    f64::from(u32::try_from(k).unwrap_or(u32::MAX)) * 2.0 * PI / f64::from(u32::try_from(SPOKES).unwrap_or(0))
}

// The spoke sector of the angle `ang` in 0..2π: floor(ang / (2π / SPOKES)).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "ang is in 0..2π, so the floor is a sector 0..SPOKES"
)]
fn sector(ang: f64) -> usize {
    (ang / (2.0 * PI / f64::from(u32::try_from(SPOKES).unwrap_or(0)))).floor() as usize
}

// The tap beat at idle time `idle` ms: floor(idle / 1400) through the TAPS list.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "idle >= 0, so the beat is a count 0.."
)]
fn beat_index(idle: f64) -> usize {
    (idle / 1400.0).floor() as usize % TAPS.len()
}

/// The drop curve: 4% overshoot, then settle back on the thread (`dropCurve`).
fn drop_curve(v: f64) -> f64 {
    let x = clamp01(v);
    if x < 0.82 {
        let u = x / 0.82;
        1.04 * if u < 0.5 {
            4.0 * u * u * u
        } else {
            1.0 - (-2.0 * u + 2.0).powi(3) / 2.0
        }
    } else {
        1.04 - 0.04 * smooth((x - 0.82) / 0.18)
    }
}

// The web at `radius` around the centre, at time `t` (`webPixel`).
#[expect(
    clippy::many_single_char_names,
    reason = "x, y, d, k, n, r are the names of spider.ts webPixel"
)]
fn web_pixel(x: f64, y: f64, radius: f64, t: f64, cos: &[f64; SPOKES + 3], sin: &[f64; SPOKES + 3]) -> Option<Key> {
    let dx = x - SCENE_CX;
    let dy = y - SCENE_CY;
    let d = dx.hypot(dy);
    if d > radius {
        return None;
    }
    let fresh = radius - d < 1.2 && t < SCENE_DROP_MS + 770.0;
    let key = if fresh { Key::WebNew } else { Key::Web };
    let ang = (dy.atan2(dx) + 2.0 * PI) % (2.0 * PI);
    let k = sector(ang);
    // Near the centre every spoke can be within reach; further out only the two around this sector.
    let near = d < 0.5;
    let (from, to) = if near { (0, SPOKES) } else { (k, k + 2) };
    for n in from..to {
        let a = n % SPOKES;
        let far = [SCENE_CX + cos[a] * 40.0, SCENE_CY + sin[a] * 40.0];
        if seg_dist(x, y, SCENE_CX, SCENE_CY, far[0], far[1]) < 0.12 {
            return Some(key);
        }
    }
    for r in RINGS {
        // The chord between two spokes lies between R * cos(π / 16) and R from the centre.
        if d > r + 0.13 || d < 0.98 * r - 0.13 {
            continue;
        }
        let (ax, ay) = (SCENE_CX + cos[k] * r, SCENE_CY + sin[k] * r);
        let (bx, by) = (SCENE_CX + cos[k + 1] * r, SCENE_CY + sin[k + 1] * r);
        if seg_dist(x, y, ax, ay, bx, by) < 0.12 {
            return Some(key);
        }
    }
    None
}

/// The welcome scene's colour sampler at `t_ms` (`scene(t)` in `spider.ts`): the spider drops on its thread, the web
/// spreads from the centre, then it idles (the π glints, front legs tap in turn). Input x in columns, y in half-rows.
pub fn intro_sampler(t_ms: f64) -> impl Fn(f64, f64) -> Option<[u8; 3]> {
    let t = t_ms;
    let sy = -12.0 + drop_curve(t / SCENE_DROP_MS) * (SCENE_CY + 12.0);
    // Legs pulled in while falling, opening smoothly as it lands.
    let tuck = if t < SCENE_DROP_MS {
        0.55 * (1.0 - smooth(t / SCENE_DROP_MS)) + 0.08 * (t / 60.0).sin() * (1.0 - t / SCENE_DROP_MS)
    } else {
        0.0
    };
    let idle = if t > SCENE_IDLE_MS { t - SCENE_IDLE_MS } else { -1.0 };
    let glint = idle >= 0.0 && idle % 2500.0 < 220.0;
    let beat = TAPS[beat_index(idle.max(0.0))];
    let tap = beat
        .filter(|_| idle >= 0.0 && idle % 1400.0 < 420.0)
        .map(|(leg, side)| Tap { leg, side });
    let st = SpiderState {
        tuck,
        glint,
        tap,
        ..SpiderState::default()
    };
    let radius = smooth((t - SCENE_DROP_MS + 150.0) / 920.0) * 16.0;
    let (cos, sin) = (spoke_table(f64::cos), spoke_table(f64::sin));
    let spider = with_edge(move |x, y| spider_pixel((x - SCENE_CX) / SCALE, (y - sy) / SCALE, &st));
    move |x, y| {
        if let Some(k) = spider(x, y) {
            return Some(colour_rgb(k));
        }
        if (x - SCENE_CX).abs() < 0.18 && y < sy - 5.6 {
            return Some(colour_rgb(Key::Thread));
        }
        web_pixel(x, y, radius, t, &cos, &sin).map(colour_rgb)
    }
}
