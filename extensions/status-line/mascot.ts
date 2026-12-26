// The spidair mascot above the prompt. The art and the renderer are owned by assets/mascot (read only here).
// The data is loaded at runtime from assets/mascot/spidair-mascot.json through render.ts. No frames are copied.
// Clip order per the README: enter plays once, loop repeats, exit ends on the rest pose. So the player always goes
// exit -> enter of the next clip, and every transition passes through the rest pose.
// The size is a tier id from the data (nano, nano-tall, nano-quad, micro, compact, medium, large, ...). The glyph mode
// is how its pixels are packed into cells (half, quadrant, sextant). cellSize(tier, mode) gives the reserved rows.
import { visibleWidth } from "@earendil-works/pi-tui";
import {
  cellSize,
  frameAt,
  frameRemainingMs,
  getClip,
  loadMascot,
  renderRows,
  type CellSize,
  type ClipData,
  type Frame,
  type MascotData,
  type RenderMode,
  type RenderOptions,
} from "../../assets/mascot/render.ts";

// A tier is named by its id in the data. Nothing here lists them: tierIds(data) reads the file.
export type MascotTier = string;
export type MascotState = "idle" | "typing" | "juggling" | "reading" | "thinking" | "blocked" | "success" | "error" | "sleeping" | "swarm";

// The default tier, used when no tier is chosen or the chosen one is not in the data.
export const DEFAULT_TIER: MascotTier = "nano-tall";

// Below these the mascot is hidden: the prompt would be too cramped.
export const MIN_TERM_COLS = 90;
export const MIN_TERM_ROWS = 30;
export const PERCH_MARGIN = 2;

const STATE_CLIP: Record<MascotState, string> = {
  idle: "idle",
  typing: "typing",
  juggling: "juggling",
  reading: "reading",
  thinking: "thinking",
  blocked: "blocked",
  success: "success",
  error: "error",
  sleeping: "sleeping",
  swarm: "swarm",
};

// The tier ids in the data, in the file's order.
export function tierIds(data: MascotData): string[] {
  return Object.keys(data.tiers);
}

// The tier to draw for a requested id. An id that is not in the data falls back to the default tier, then to the
// first tier in the file. Returns undefined only when the data has no tiers at all.
export function resolveTier(data: MascotData, requested: MascotTier): string | undefined {
  const ids = tierIds(data);
  if (ids.includes(requested)) return requested;
  if (ids.includes(DEFAULT_TIER)) return DEFAULT_TIER;
  return ids[0];
}

let cached: MascotData | undefined;
export function mascotData(): MascotData {
  cached ??= loadMascot();
  return cached;
}

export interface StateFlags {
  blocked: boolean;
  error: boolean;
  swarm: boolean;
  thinking: boolean;
  reading: boolean;
  working: boolean;
  juggling: boolean;
  success: boolean;
  sleeping: boolean;
}

// The state to show. Priority: blocked, error, swarm, thinking, reading, typing (the agent works), juggling (the user
// types), success, sleeping, idle. While the agent works the laptop stays, so typing in the prompt does not flip it.
export function pickState(f: StateFlags): MascotState {
  if (f.blocked) return "blocked";
  if (f.error) return "error";
  if (f.swarm) return "swarm";
  if (f.thinking) return "thinking";
  if (f.reading) return "reading";
  if (f.working) return "typing";
  if (f.juggling) return "juggling";
  if (f.success) return "success";
  if (f.sleeping) return "sleeping";
  return "idle";
}

// Visible only with a colour terminal (ascii and NO_COLOR hide it), enabled in config, and a big enough terminal.
export function mascotVisible(enabled: boolean, render: RenderOptions, cols: number, rows: number): boolean {
  return enabled && render.mode !== "ascii" && cols >= MIN_TERM_COLS && rows >= MIN_TERM_ROWS;
}

// Columns and rows a tier takes in a glyph mode. This is what the widget reserves above the prompt.
export function tierCells(data: MascotData, tier: string, mode: RenderMode): CellSize {
  return cellSize(data.tiers[tier], mode);
}

function spanMs(frames: Frame[], span: [number, number]): number {
  let total = 0;
  for (let i = span[0]; i < span[1]; i++) total += frames[i].duration;
  return total;
}

// Plays one clip at a time. setState chooses the target. A change first plays the current clip's exit to the rest
// pose, then the target's enter. The caller owns the clock: pass the current time to lines().
export class MascotPlayer {
  readonly data: MascotData;
  readonly tier: string;
  readonly render: RenderOptions;
  private current: { clip: ClipData; start: number } | undefined;
  private exiting: { clip: ClipData; start: number; exitMs: number } | undefined;
  private pending: ClipData;

  constructor(data: MascotData, tier: string, render: RenderOptions) {
    this.data = data;
    this.tier = tier;
    this.render = render;
    this.pending = getClip(data, tier, STATE_CLIP.idle);
  }

  setState(state: MascotState): void {
    this.pending = getClip(this.data, this.tier, STATE_CLIP[state]);
  }

  /**
   * Milliseconds until the frame drawn for `now` can become another one, capped by `cap`; `cap` when the player has
   * drawn nothing yet. Call it after lines(now) so the player's state is the one that drew: the caller sleeps the
   * result instead of ticking at the frame rate through a pose the clip holds for seconds.
   */
  nextChangeMs(now: number, cap: number): number {
    const active = this.exiting ?? this.current;
    if (active === undefined) return cap;
    const ms = frameRemainingMs(active.clip, Math.max(0, now - active.start), this.exiting ? { exit: true } : {});
    return ms === undefined ? cap : Math.min(cap, Math.max(1, ms));
  }

  // Lines for the frame at `now`. Each line is the tier's width in cells for the chosen mode.
  lines(now: number): string[] {
    if (this.exiting !== undefined) {
      const t = now - this.exiting.start;
      if (t < this.exiting.exitMs) return this.draw(frameAt(this.exiting.clip, t, { exit: true }));
      this.exiting = undefined;
      this.current = { clip: this.pending, start: now };
    }
    if (this.current === undefined) {
      this.current = { clip: this.pending, start: now };
    }
    if (this.current.clip !== this.pending) {
      const exitMs = spanMs(this.current.clip.frames, this.current.clip.exit);
      this.exiting = { clip: this.current.clip, start: now, exitMs };
      this.current = undefined;
      return this.lines(now);
    }
    return this.draw(frameAt(this.current.clip, now - this.current.start));
  }

  private draw(frame: Frame): string[] {
    return renderRows(frame.rows, this.data.palette, this.render);
  }
}

// Right aligns the art so it ends PERCH_MARGIN cells before the right edge. The art width is measured from the lines
// themselves, not taken from the tier table, so a line wider than the table says still ends inside the frame.
export function perchedLines(art: string[], width: number): string[] {
  const artCols = Math.max(0, ...art.map((line) => visibleWidth(line)));
  const margin = " ".repeat(PERCH_MARGIN);
  return art.map((line) => {
    const pad = " ".repeat(Math.max(0, width - artCols - PERCH_MARGIN));
    const fill = " ".repeat(artCols - visibleWidth(line));
    return `${pad}${line}${fill}${margin}`;
  });
}
