// Boot animation (design: .cache/mockups/boot.html). While Pi loads, the launcher draws the spider dropping head-down
// on its silk from above the screen to the bottom, where its front legs reach for and close on the edge of the session
// "sheet" (the grab loops until Pi is ready). Then, inside Pi, the boot extension plays the climb: the spider goes back
// up at the same rhythm and the real session screen rises behind it, held by the legs.
// Units: x in cells, y in half-rows (a cell is 1 wide and 2 tall). Pure: no I/O, so the launcher and Pi share it.
import { type ColorDepth, type GlyphMode } from "../../assets/mascot/render.ts";
import { colorDepth, glyphMode } from "../../lib/terminal.mjs";
import { clamp01, renderScene, smooth, spiderPixel, withEdge, type Key, type SpiderState } from "./spider.ts";

export const BOOT = {
  holdMs: 0, // the spider starts dropping as soon as "Starting spidair…" appears
  dropMs: 1400,
  reachMs: 600,
  pinchMs: 400,
  tugMs: 200,
  // While Pi is still loading after the first grab, the spider keeps tugging gently, one tug per loopMs.
  loopMs: 900,
  climbMs: 1700,
};
// The grab is complete (first tug done) this long after the start; the climb may begin any time after.
export const GRAB_DONE_MS = BOOT.holdMs + BOOT.dropMs + BOOT.reachMs + BOOT.pinchMs + BOOT.tugMs;

const SCALE = 1.3;
const TIP = 10.6 * SCALE; // closed front-leg tips, below the centre (half-rows), head-down
const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
const inout = (u: number) => {
  const x = clamp01(u);
  return x < 0.5 ? 4 * x * x * x : 1 - (-2 * x + 2) ** 3 / 2;
};

export interface Pose extends SpiderState {
  sy: number; // spider centre, half-rows from the top
  sheet: number | null; // sheet edge, half-rows; null when the sheet is not on screen
}

const top = () => -16;
const bottom = (rows: number) => rows * 2 - 3 - 11.2 * SCALE;
const sheetRest = (rows: number) => rows * 2 - 2.6;

// Launcher phase: hold, drop, reach, close, tug, then a gentle tug loop until Pi is ready.
export function loadPose(t: number, rows: number): Pose {
  const B = bottom(rows);
  const T0 = BOOT.holdMs;
  const T1 = T0 + BOOT.dropMs;
  const T2 = T1 + BOOT.reachMs;
  const T3 = T2 + BOOT.pinchMs;
  const peek = (tt: number) => sheetRest(rows) + 2.6 * (1 - smooth((tt - T1 + 300) / 600));
  if (t < T0) return { sy: top() - 20, sheet: null };
  if (t < T1) {
    const u = (t - T0) / BOOT.dropMs;
    return { sy: lerp(top(), B, inout(u) * 1.03 - 0.03 * smooth((u - 0.82) / 0.18)), tuck: 0.5 * (1 - smooth(u)), sheet: t > T1 - 300 ? peek(t) : null };
  }
  if (t < T2) return { sy: B, reach: smooth((t - T1) / BOOT.reachMs), sheet: peek(t) };
  if (t < T3) return { sy: B, reach: 1, pinch: smooth((t - T2) / BOOT.pinchMs), sheet: sheetRest(rows) };
  // While Pi is still loading the spider holds the edge and strains: a smooth heave that never stops (no tug and
  // rest beats). The sheet stays where it is: there is nothing on it to show until Pi has the session, so the pull
  // itself only starts with the climb, when the real session rises with the sheet.
  const sy = B - strain(t - T3);
  return { sy, reach: 1, pinch: 1, sheet: sheetRest(rows) };
}

// Half-rows the body heaves while it holds the edge: eased in from 0, then a slow continuous sine.
const STRAIN_HALF_ROWS = 0.9;
const STRAIN_PERIOD_MS = 1400;
function strain(dt: number): number {
  if (dt <= 0) return 0;
  const inEase = smooth(Math.min(1, dt / 500));
  return inEase * STRAIN_HALF_ROWS * 0.5 * (1 - Math.cos((2 * Math.PI * dt) / STRAIN_PERIOD_MS));
}


// Pi phase: the climb. The sheet edge follows the leg tips up; at t >= climbMs the session is fully up.
// It starts from where the launcher left the spider (fromSy, half-rows), so there is no jump at the hand-over, and
// the climb is shorter when the spider has already pulled part of the way.
export function climbMsFrom(fromSy: number, rows: number): number {
  const share = (fromSy - (top() - 10)) / (bottom(rows) - (top() - 10));
  return Math.max(700, BOOT.climbMs * Math.max(0, Math.min(1, share)));
}
export function climbPose(t: number, rows: number, fromSy = bottom(rows)): Pose {
  const u = t / climbMsFrom(fromSy, rows);
  // Ease in, then leave at full speed: the session moves in whole rows, so a slow tail shows as visible steps.
  const eased = 1 - Math.cos((Math.max(0, Math.min(1, u)) * Math.PI) / 2);
  const sy = lerp(fromSy, top() - 10, eased);
  const sheet = u >= 1 ? 0 : Math.max(0, Math.min(sheetRest(rows), sy + TIP));
  return { sy, reach: 1, pinch: 1, sheet };
}

// The scene above the sheet: thread from the top edge to the abdomen, the spider head-down, the sheet edge strip.
export function bootScene(pose: Pose, cols: number): (x: number, y: number) => Key | null {
  const cx = cols / 2;
  const st: SpiderState = { ...pose, flip: true };
  const spider = withEdge((x, y) => spiderPixel((x - cx) / SCALE, -(y - pose.sy) / SCALE, st));
  const abdomenTop = pose.sy - 7.2 * SCALE;
  return (x, y) => {
    if (pose.sheet !== null && y >= pose.sheet) return y < pose.sheet + 0.7 ? "paper" : null;
    const v = spider(x, y);
    if (v) return v;
    if (Math.abs(x - cx) < 0.3 && y < abdomenTop && y >= 0) return "thread";
    return null;
  };
}

// Columns worth sampling on row r: the spider's box, the thread column, and the whole row at the sheet edge.
function activeSpan(pose: Pose, cols: number): (r: number) => [number, number] | null {
  const cx = Math.floor(cols / 2);
  return (r) => {
    const y0 = r * 2;
    if (pose.sheet !== null && y0 + 2 > pose.sheet && y0 <= pose.sheet + 0.7) return [0, cols];
    if (pose.sheet !== null && y0 > pose.sheet) return null;
    if (Math.abs(y0 + 1 - pose.sy) < 17) return [cx - 13, cx + 14];
    return y0 < pose.sy ? [cx - 1, cx + 2] : null;
  };
}

// Full-screen launcher frame: the scene, with "Starting spidair…" kept on the first row.
export function loadFrame(t: number, cols: number, rows: number, mode: Exclude<GlyphMode, "ascii">, depth: ColorDepth): string[] {
  const pose = loadPose(t, rows);
  const lines = renderScene(bootScene(pose, cols), cols, rows, mode, depth, activeSpan(pose, cols));
  lines[0] = `\x1b[0m\x1b[2mStarting spidair…\x1b[0m${lines[0].replace(/^(?:\x1b\[0m ){17}/, "")}`;
  return lines;
}

// Overlay frame inside Pi: rows above the sheet edge show the scene; rows below show the real screen shifted down,
// so the session rises with the sheet. `base` is the screen Pi would draw, one string per terminal row.
export function climbFrame(t: number, base: readonly string[], cols: number, rows: number, mode: Exclude<GlyphMode, "ascii">, depth: ColorDepth, fromSy?: number): string[] {
  const pose = climbPose(t, rows, fromSy);
  const edgeRow = Math.max(0, Math.min(rows, Math.floor((pose.sheet ?? 0) / 2)));
  const scene = renderScene(bootScene(pose, cols), cols, Math.min(rows, edgeRow + 1), mode, depth, activeSpan(pose, cols));
  const out: string[] = [];
  for (let r = 0; r < rows; r++) out.push(r <= edgeRow && r < scene.length ? scene[r] : `\x1b[0m${base[r - edgeRow - 1] ?? ""}`);
  return out;
}

// Terminals that draw block and sextant characters themselves, independent of the font: WezTerm (custom_block_glyphs,
// on by default), Kitty, Ghostty, foot. Inside herdr or tmux TERM_PROGRAM is the multiplexer, so WezTerm is also
// recognised by its own variables. Everything else gets quadrants, which common fonts have (drawn area-sampled, with
// braille silk: see renderScene). SPIDAIR_GLYPHS=sextant|quadrant forces a mode (visual checks, odd terminals).
export const WELCOME_HOLD_MS = 300;

// Colour depth for the boot animation: truecolor where the terminal has it (Windows Terminal too), else 256 colours.
export function bootDepth(env: Record<string, string | undefined>): ColorDepth {
  return colorDepth(env) === "truecolor" ? "truecolor" : "ansi256";
}

// lib/terminal.mjs glyphMode; the boot scene has no ascii form, so a console without unicode fonts gets quadrants.
export function autoGlyphs(env: Record<string, string | undefined>): "sextant" | "quadrant" {
  return glyphMode(env) === "sextant" ? "sextant" : "quadrant";
}

// The launcher hands over to Pi only when the spider is at rest between tugs, so the climb starts from that pose.
// The launcher may hand over once the first grab and tug are done; after that, at any frame.
export function atRest(t: number): boolean {
  return t >= GRAB_DONE_MS;
}
export function loadSy(t: number, rows: number): number {
  return loadPose(t, rows).sy;
}
