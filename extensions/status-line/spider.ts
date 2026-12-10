// The spidair spider: a black widow seen from above with a red π on its abdomen, drawn from shapes (not a bitmap),
// so the same drawing renders at any glyph density. scene(t) gives the welcome animation: the spider drops on its
// thread, the web spreads from the centre, then it idles (the π glints, front legs tap in turn).
// Units: x in terminal columns, y in half-rows (a cell is 1 wide and 2 tall). Design: .cache/mockups/spider2.html.
import { colorCode, glyphFor, hexToRgb, type ColorDepth, type GlyphMode } from "../../assets/mascot/render.ts";

export type Key = "paper" | "body" | "edge" | "leg" | "knee" | "spec" | "spec2" | "red" | "glint" | "eye" | "eyeIris" | "eyeHi" | "thread" | "web" | "webNew";
export const COLOURS: Record<Key, string> = {
  body: "#17181f",
  edge: "#343746",
  leg: "#4b4f5f",
  knee: "#80859a",
  spec: "#6e7284",
  spec2: "#b4b8c8",
  red: "#e5484d",
  glint: "#ff9da0",
  eye: "#5a6080",
  eyeIris: "#aab2e6",
  eyeHi: "#ffffff",
  thread: "#5a5a5a",
  web: "#2c3366",
  webNew: "#6c8cff",
  paper: "#5B6EE1",
};

export interface SpiderState {
  tuck?: number;
  glint?: boolean;
  tap?: { leg: number; side: -1 | 1 } | null;
  // Boot animation: the front legs stretch forward (reach 0..1), then close inward on the sheet edge (pinch 0..1).
  reach?: number;
  pinch?: number;
  // Head-down (hanging): the caller mirrors y; the abdomen markings are mirrored back so the π reads upright.
  flip?: boolean;
}
const lerp = (a: number, b: number, t: number) => a + (b - a) * t;

const ell = (x: number, y: number, cx: number, cy: number, rx: number, ry: number) => ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1;
function segDist(px: number, py: number, ax: number, ay: number, bx: number, by: number): number {
  const dx = bx - ax;
  const dy = by - ay;
  const t = Math.max(0, Math.min(1, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)));
  return Math.hypot(px - ax - t * dx, py - ay - t * dy);
}

// Left legs as [attach, knee, tip]; the right side mirrors them.
const LEGS: Array<[[number, number], [number, number], [number, number]]> = [
  [[-1.1, -3.1], [-4.3, -6.4], [-6.9, -9.0]],
  [[-1.5, -2.6], [-5.2, -4.2], [-8.8, -3.4]],
  [[-1.5, -1.8], [-5.0, -0.4], [-8.0, 2.0]],
  [[-1.1, -1.2], [-4.0, 2.4], [-6.2, 7.2]],
];

// The legs for a pose, 10 numbers each: attach, knee, tip (x, y), then a box (x0, x1, y0, y1) no stroke leaves.
// The last pose is kept: a frame samples the same pose thousands of times.
let legCache: { tuck: number; reach: number; pinch: number; leg: number; side: number; g: Float64Array } | null = null;
function legGeometry(tuck: number, reach: number, pinch: number, tap: SpiderState["tap"]): Float64Array {
  const leg = tap ? tap.leg : -1;
  const side = tap ? tap.side : 0;
  const c = legCache;
  if (c && c.tuck === tuck && c.reach === reach && c.pinch === pinch && c.leg === leg && c.side === side) return c.g;
  const g = new Float64Array(LEGS.length * 2 * 10);
  let o = 0;
  for (let i = 0; i < LEGS.length; i++) {
    for (const s of [-1, 1] as const) {
      const [[ax0, ay], [kx0, ky0], [tx0, ty0]] = LEGS[i];
      const k = 1 - tuck * 0.28;
      let kx = kx0 * k;
      let ky = ky0 * k;
      let tx = tx0 * k * 0.92;
      let ty = ty0 * k * 0.92;
      if (i === 0 && (reach || pinch)) {
        kx = lerp(lerp(kx, -3.2, reach), -2.6, pinch);
        ky = lerp(ky, -7.4, reach);
        tx = lerp(lerp(tx, -4.2, reach), -1.2, pinch);
        ty = lerp(lerp(ty, -11.2, reach), -10.6, pinch);
      }
      if (i === 1 && reach) {
        kx = lerp(kx, -4.6, reach * 0.6);
        ky = lerp(ky, -5.8, reach * 0.6);
        tx = lerp(tx, -6.6, reach * 0.6);
        ty = lerp(ty, -8.0, reach * 0.6);
      }
      if (tap && tap.leg === i && tap.side === s) {
        const u = i === 0 ? 1 : 0.7;
        kx += 0.4 * u;
        ky -= 0.9 * u;
        tx += 1.4 * u;
        ty -= 1.4 * u;
      }
      const ax = ax0 * s;
      kx *= s;
      tx *= s;
      const m = 0.5; // > every stroke radius (0.42 at most)
      g.set([ax, ay, kx, ky, tx, ty, Math.min(ax, kx, tx) - m, Math.max(ax, kx, tx) + m, Math.min(ay, ky, ty) - m, Math.max(ay, ky, ty) + m], o);
      o += 10;
    }
  }
  legCache = { tuck, reach, pinch, leg, side, g };
  return g;
}

// The spider at drawing scale 1, centred at (0, 0). Null is empty.
export function spiderPixel(x: number, y: number, st: SpiderState = {}): Key | null {
  // Nothing reaches outside this box (tips at most ~9.4 out and 11.5 up, the abdomen ends at 7.1): a cheap exit for
  // the many samples the quadrant renderer takes away from the spider.
  if (x < -11 || x > 11 || y < -13 || y > 8) return null;
  const tuck = st.tuck ?? 0;
  if (ell(x, y, 0, 3.4, 3.3, 3.7)) {
    const red: Key = st.glint ? "glint" : "red";
    if (st.flip) y = 6.8 - y;
    if (y >= 1.65 && y <= 2.3 && x >= -1.55 && x <= 1.6) return red; // π bar
    if (x >= -1.85 && x <= -1.4 && y >= 2.0 && y <= 2.75) return red; // bar droop
    if (x >= -0.95 && x <= -0.45 && y > 2.25 && y <= 5.1) return red; // left leg
    if (x >= 0.45 && x <= 0.95 && y > 2.25 && y <= 4.6) return red; // right leg
    if (x >= 0.45 && x <= 1.2 && y > 4.6 && y <= 5.05) return red; // curled foot
    return "body";
  }
  if (ell(x, y, 0, -0.2, 0.6, 0.7)) return "body";
  if (ell(x, y, 0, -2.2, 1.75, 1.95)) {
    for (const s of [-1, 1]) {
      if (ell(x, y, s * 0.6, -3.15, 0.52, 0.5)) {
        if (ell(x, y, s * 0.6 - 0.16, -3.3, 0.17, 0.16)) return "eyeHi";
        if (ell(x, y, s * 0.6, -3.15, 0.36, 0.35)) return "eyeIris";
        return "eye";
      }
      if (ell(x, y, s * 1.3, -2.6, 0.24, 0.22)) return "eyeIris";
    }
    return "body";
  }
  if (ell(x, y, -0.5, -4.05, 0.42, 0.5) || ell(x, y, 0.5, -4.05, 0.42, 0.5)) return "body";
  if (y < -3.4 && y > -5.3) for (const s of [-1, 1]) if (segDist(x, y, s * 0.8, -3.7, s * 1.7, -5.0) < 0.22) return "leg";
  const g = legGeometry(tuck, st.reach ?? 0, st.pinch ?? 0, st.tap);
  for (let o = 0; o < g.length; o += 10) {
    if (x < g[o + 6] || x > g[o + 7] || y < g[o + 8] || y > g[o + 9]) continue;
    const ax = g[o];
    const ay = g[o + 1];
    const kx = g[o + 2];
    const ky = g[o + 3];
    if (Math.hypot(x - kx, y - ky) < 0.42) return "leg"; // the joint, same colour as the leg
    if (segDist(x, y, ax, ay, kx, ky) < 0.36) return "leg";
    if (segDist(x, y, kx, ky, g[o + 4], g[o + 5]) < 0.27) return "leg";
  }
  return null;
}

// Body pixels next to empty space or a leg get a neutral grey edge, so the black body reads on a black terminal.
export function withEdge(fn: (x: number, y: number) => Key | null) {
  return (x: number, y: number): Key | null => {
    const v = fn(x, y);
    if (v !== "body") return v;
    for (const [dx, dy] of [[0.45, 0], [-0.45, 0], [0, 0.6], [0, -0.6]]) {
      const n = fn(x + dx, y + dy);
      if (n === null || n === "leg" || n === "knee") return "edge";
    }
    return v;
  };
}

export const SCENE = { cols: 34, rows: 15 };
const CX = 17;
const CY = 15;
const SCALE = 1.3;
const SPOKES = 16;
const RINGS = [3.0, 5.4, 7.8, 10.2, 12.6];
export const INTRO_MS = 2400;
// The drop: DROP_MS long, eased in-out so it starts gently, overshoots a little and settles (a spider on silk).
export const DROP_MS = 1200;
export const clamp01 = (v: number) => Math.max(0, Math.min(1, v));
// Smoothstep-like in-out curve.
export const smooth = (v: number) => {
  const x = clamp01(v);
  return x * x * x * (x * (x * 6 - 15) + 10);
};
// The drop: ease in-out (slow start, no jump on the first frames) to a 4% overshoot, then settle back on the
// thread. Peak speed is ~1.1 half-rows per 33ms frame, about 1.6 sextant pixels, so it glides instead of stepping.
function dropCurve(v: number): number {
  const x = clamp01(v);
  if (x < 0.82) {
    const u = x / 0.82;
    return 1.04 * (u < 0.5 ? 4 * u * u * u : 1 - (-2 * u + 2) ** 3 / 2);
  }
  return 1.04 - 0.04 * smooth((x - 0.82) / 0.18);
}

// cos/sin of the spoke angles (a few past a full turn, for the ring segment after the last spoke).
const SPOKE_COS = Array.from({ length: SPOKES + 3 }, (_, k) => Math.cos((k * 2 * Math.PI) / SPOKES));
const SPOKE_SIN = Array.from({ length: SPOKES + 3 }, (_, k) => Math.sin((k * 2 * Math.PI) / SPOKES));

function webPixel(x: number, y: number, radius: number, t: number): Key | null {
  const dx = x - CX;
  const dy = y - CY;
  const d = Math.hypot(dx, dy);
  if (d > radius) return null;
  const fresh = radius - d < 1.2 && t < DROP_MS + 770;
  const key: Key = fresh ? "webNew" : "web";
  const ang = (Math.atan2(dy, dx) + 2 * Math.PI) % (2 * Math.PI);
  const k = Math.floor(ang / ((2 * Math.PI) / SPOKES));
  // Spokes: away from the centre only the two around this sector can be within 0.12 (the next ones are at least
  // d * sin(22.5°) away), so test those; near the centre test them all.
  const near = d < 0.5;
  for (let n = near ? 0 : k; n < (near ? SPOKES : k + 2); n++) {
    const a = ((n % SPOKES) + SPOKES) % SPOKES;
    if (segDist(x, y, CX, CY, CX + SPOKE_COS[a] * 40, CY + SPOKE_SIN[a] * 40) < 0.12) return key;
  }
  for (const R of RINGS) {
    // The chord between two spokes lies between R * cos(π / 16) (> 0.98 R) and R from the centre.
    if (d > R + 0.13 || d < 0.98 * R - 0.13) continue;
    if (segDist(x, y, CX + SPOKE_COS[k] * R, CY + SPOKE_SIN[k] * R, CX + SPOKE_COS[k + 1] * R, CY + SPOKE_SIN[k + 1] * R) < 0.12) return key;
  }
  return null;
}

// Front legs tap in a fixed shuffled order (no leg twice in a row), with rests.
const TAPS: Array<[number, -1 | 1] | null> = [[0, 1], [1, -1], null, [0, -1], [1, 1], [0, 1], null, [1, -1], [0, -1], null, [1, 1]];

export function scene(t: number): (x: number, y: number) => Key | null {
  const sy = -12 + dropCurve(t / DROP_MS) * (CY + 12);
  // Legs pulled in while falling, opening smoothly as it lands (no on/off flicker).
  const tuck = t < DROP_MS ? 0.55 * (1 - smooth(t / DROP_MS)) + 0.08 * Math.sin(t / 60) * (1 - t / DROP_MS) : 0;
  const idle = t > INTRO_MS ? t - INTRO_MS : -1;
  const glint = idle >= 0 && idle % 2500 < 220;
  const beat = TAPS[Math.floor(Math.max(0, idle) / 1400) % TAPS.length];
  const tap = idle >= 0 && idle % 1400 < 420 && beat ? { leg: beat[0], side: beat[1] } : null;
  const st: SpiderState = { tuck, glint, tap };
  const sp = withEdge((x, y) => spiderPixel((x - CX) / SCALE, (y - sy) / SCALE, st));
  const radius = smooth((t - DROP_MS + 150) / 920) * 16;
  return (x, y) => {
    const v = sp(x, y);
    if (v) return v;
    if (Math.abs(x - CX) < 0.18 && y < sy - 5.6) return "thread";
    return webPixel(x, y, radius, t);
  };
}

// ------------------------------------------------------------------ cell renderer
const SUB: Record<Exclude<GlyphMode, "ascii">, [number, number]> = { half: [1, 2], quadrant: [2, 2], sextant: [2, 3] };
// The π and the eyes always win one of a cell's two colours, or they vanish into the body.
const MUST: Key[] = ["red", "glint", "eyeHi", "eyeIris"];
const DARK: Key[] = ["body", "edge", "spec", "eye"];

const lum = (k: Key) => {
  const [r, g, b] = hexToRgb(COLOURS[k]);
  return 0.3 * r + 0.59 * g + 0.11 * b;
};
// The mascot renderer's colour codes (truecolor, or the nearest 256-colour cube entry).
const sgr = (k: Key, depth: ColorDepth, layer: 38 | 48): string => colorCode(COLOURS[k], depth, layer === 38 ? "fg" : "bg");

// One cell from its sub-pixel samples (row-major, sw x sh): the two most common keys become fg and bg.
function cellFrom(subs: Array<Key | null>, sw: number, mode: Exclude<GlyphMode, "ascii">, depth: ColorDepth): string {
  const cnt = new Map<Key | null, number>();
  for (const s of subs) cnt.set(s, (cnt.get(s) ?? 0) + 1);
  const ranked = [...cnt.entries()].sort((p, q) => q[1] - p[1]).map(([k]) => k);
  let a = ranked[0];
  let b = ranked[1] ?? null;
  if (a === null) [a, b] = [b, null];
  if (a === null) return "[0m ";
  const must = MUST.find((k) => cnt.has(k));
  if (must && a !== must && b !== must) {
    if (DARK.includes(a)) b = must;
    else [a, b] = [must, a];
  }
  const near = (k: Key | null): Key | null => {
    if (k === a || k === b) return k;
    if (k === null) return b === null ? null : b;
    if (b === null) return a;
    return Math.abs(lum(k) - lum(a!)) <= Math.abs(lum(k) - lum(b)) ? a : b;
  };
  let bits = 0;
  subs.forEach((s, idx) => {
    if (near(s) !== a) return;
    const i = idx % sw;
    const j = Math.floor(idx / sw);
    bits |= mode === "half" ? (j === 0 ? 1 : 2) : 1 << (j * 2 + i);
  });
  const bg = b === null ? "[49m" : sgr(b, depth, 48);
  return `${sgr(a, depth, 38)}${bg}${glyphFor(mode, bits)}`;
}

// ------------------------------------------------------------------ quadrant mode (no sextant glyphs)
// Terminals without sextants get quadrants (2x2 per cell), which point sampling breaks up: legs thinner than a pixel
// turn into dashes. So in quadrant mode each pixel takes the area under it, with thin strokes beating empty space,
// and cells that hold only silk (web, thread) are drawn as braille dots (2x4, one colour) so the web stays fine.
// Design: tools/spider-lowglyph.mts, variant D'.
// Every cell is sampled once on an 8 x 8 grid (columns 1/8 apart, half-rows 1/4 apart); a quadrant pixel is a
// 4 x 4 block of it, a braille dot a 4 x 2 block.
const GX = 8;
const GY = 8;
const SILK: ReadonlySet<Key | null> = new Set<Key | null>(["thread", "web", "webNew", null]);
// Empty space counts for NULL_WEIGHT of a sample, so a stroke covering a fair part of a pixel wins it; the π and the
// eyes win a pixel when they cover at least a quarter of it.
const NULL_WEIGHT = 0.4;
const MUST_SHARE = 4;
// Braille dot bits by (row, column) in the 2x4 cell.
const BRAILLE = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

function quadrantCell(fn: (x: number, y: number) => Key | null, c: number, r: number, depth: ColorDepth, grid: Array<Key | null>): string {
  let solid = false;
  let any = false;
  for (let j = 0; j < GY; j++) {
    const y = r * 2 + (j + 0.5) / 4;
    for (let i = 0; i < GX; i++) {
      const k = fn(c + (i + 0.5) / 8, y);
      grid[j * GX + i] = k;
      if (k !== null) {
        any = true;
        if (!SILK.has(k)) solid = true;
      }
    }
  }
  if (!any) return "[0m ";
  if (!solid) {
    // Silk only: a dot is on when its area touches a stroke; the cell takes the most common silk colour.
    let bits = 0;
    const cnt = new Map<Key, number>();
    for (let dj = 0; dj < 4; dj++) {
      for (let di = 0; di < 2; di++) {
        let hit: Key | null = null;
        for (let q = 0; q < 8 && !hit; q++) hit = grid[(dj * 2 + (q >> 2)) * GX + di * 4 + (q & 3)];
        if (!hit) continue;
        bits |= BRAILLE[dj][di];
        cnt.set(hit, (cnt.get(hit) ?? 0) + 1);
      }
    }
    let k: Key = "web";
    let best = 0;
    for (const [key, n] of cnt) if (n > best) [k, best] = [key, n];
    return `${sgr(k, depth, 38)}[49m${String.fromCodePoint(0x2800 + bits)}`;
  }
  // Area-sampled quadrant pixels, then the usual two-colour cell.
  const subs: Array<Key | null> = [];
  const cnt = new Map<Key | null, number>();
  for (let pj = 0; pj < 2; pj++) {
    for (let pi = 0; pi < 2; pi++) {
      cnt.clear();
      for (let j = 0; j < 4; j++) for (let i = 0; i < 4; i++) {
        const k = grid[(pj * 4 + j) * GX + pi * 4 + i];
        cnt.set(k, (cnt.get(k) ?? 0) + 1);
      }
      let best: Key | null = null;
      const must = MUST.find((m) => (cnt.get(m) ?? 0) >= MUST_SHARE);
      if (must) best = must;
      else {
        let score = -1;
        for (const [k, n] of cnt) {
          const s = k === null ? n * NULL_WEIGHT : n;
          if (s > score) [best, score] = [k, s];
        }
      }
      subs.push(best);
    }
  }
  return cellFrom(subs, 2, "quadrant", depth);
}

// active(r) limits the work to the columns that can hold anything on row r; other cells are blank.
export function renderScene(
  fn: (x: number, y: number) => Key | null,
  cols: number,
  rows: number,
  mode: Exclude<GlyphMode, "ascii">,
  depth: ColorDepth,
  active?: (r: number) => [number, number] | null,
): string[] {
  const [sw, sh] = SUB[mode];
  const grid: Array<Key | null> = new Array(GX * GY).fill(null);
  const out: string[] = [];
  for (let r = 0; r < rows; r++) {
    let line = "";
    const span = active ? active(r) : [0, cols];
    for (let c = 0; c < cols; c++) {
      if (!span || c < span[0] || c >= span[1]) {
        line += "[0m ";
        continue;
      }
      if (mode === "quadrant") {
        line += quadrantCell(fn, c, r, depth, grid);
        continue;
      }
      const subs: Array<Key | null> = [];
      for (let j = 0; j < sh; j++) for (let i = 0; i < sw; i++) subs.push(fn(c + (i + 0.5) / sw, r * 2 + ((j + 0.5) * 2) / sh));
      line += cellFrom(subs, sw, mode, depth);
    }
    out.push(`${line}[0m`);
  }
  return out;
}

export function sceneLines(t: number, mode: Exclude<GlyphMode, "ascii">, depth: ColorDepth): string[] {
  return renderScene(scene(t), SCENE.cols, SCENE.rows, mode, depth);
}
