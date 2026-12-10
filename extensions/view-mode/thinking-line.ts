// The collapsed thinking block (patch-pi thinking-label draws it on every frame while ctrl+t hides thinking).
// While the model thinks: "☸ thinking 4s · <latest thought>", the wheel spinning (☸/⎈) or glowing. After:
// "thought 6s · <first sentence> · ctrl+t". Pure: index.ts passes the clock, the timing and the icon mode.
import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import { hexSgr } from "./modes.ts";

// The thinking glyph: ☸ (U+2638), a wheel whose 8 spokes and rim read as a round web at text size. A terminal
// cannot rotate a character, so "spin" swaps it with ⎈ (U+2388, the helm: the same 8 spokes, turned) every
// SPIN_MS; "glow" keeps ☸ and pulses its colour. Config view-mode.thinkingIcon picks one (default spin).
export const THINKING_GLYPHS = ["☸", "⎈"] as const;
export const SPIN_MS = 450;
export const GLOW_MS = 1400;
export type ThinkingIconMode = "spin" | "glow";
// The glow runs between the welcome web's border blue and a pale blue.
const GLOW_FROM = [0x5b, 0x6e, 0xe1];
const GLOW_TO = [0xc9, 0xd3, 0xff];
const TEXT_HEX = "#B7B0E8";
const DIM_HEX = "#7C7F88";
const italic = (s: string) => `\x1b[3m${s}\x1b[23m`;

export function glowHex(now: number): string {
  const p = 0.5 - 0.5 * Math.cos(((now % GLOW_MS) / GLOW_MS) * 2 * Math.PI);
  return "#" + GLOW_FROM.map((v, i) => Math.round(v + (GLOW_TO[i] - v) * p).toString(16).padStart(2, "0")).join("");
}

export function thinkingGlyph(now: number, mode: ThinkingIconMode): string {
  return mode === "spin" ? THINKING_GLYPHS[Math.floor(now / SPIN_MS) % THINKING_GLYPHS.length] : THINKING_GLYPHS[0];
}

export interface ThinkingInfo {
  thinking: string;
  active: boolean;
}

// Markdown and whitespace out, so a thought reads as one plain line.
export function plain(s: string): string {
  return s
    .replace(/`+|\*\*|__|^#+\s*|^[-*>]\s+/gm, "")
    .replace(/\s+/g, " ")
    .trim();
}

// Active: the last line the model wrote. Done: its first sentence, the gist.
export function gist(thinking: string, active: boolean): string {
  const lines = thinking.split("\n").map(plain).filter(Boolean);
  if (lines.length === 0) return "";
  if (active) return lines[lines.length - 1];
  const first = lines[0];
  const m = first.match(/^(.{12,}?[.!?])(\s|$)/);
  return m ? m[1] : first;
}

export function fmtSecs(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m${String(s % 60).padStart(2, "0")}s`;
}


// The line for one thinking run. Active: "☸ thinking 4s · <latest thought>", the glyph spinning or glowing.
// Done: "thought 6s · <first sentence> · ctrl+t". One row; returned as a list for the patch's multi-row hook.
// elapsedMs: time since this run started (active) or how long it took (done; undefined when unknown, e.g. resumed).
export function thinkingLines(
  info: ThinkingInfo,
  width: number,
  now: number,
  elapsedMs: number | undefined,
  hint: string,
  mode: ThinkingIconMode = "spin",
): string[] {
  // Under a second says nothing useful ("thought 0s" when the text arrived in one burst at the end).
  if (!info.active && elapsedMs !== undefined && elapsedMs < 1000) elapsedMs = undefined;
  const secs = elapsedMs !== undefined ? ` ${fmtSecs(elapsedMs)}` : "";
  const text = gist(info.thinking, info.active);
  const head = info.active ? `thinking${secs}` : `thought${secs}`;
  const lead = info.active ? 2 : 0;
  const tail = !info.active && hint ? ` · ${hint}` : "";
  const room = width - lead - visibleWidth(head) - visibleWidth(tail) - 3;
  const body = room >= 8 && text ? ` · ${truncateToWidth(text, room, "…")}` : "";
  const glyph = info.active ? hexSgr(glowHex(now), thinkingGlyph(now, mode)) + " " : "";
  return [truncateToWidth(glyph + hexSgr(TEXT_HEX, head) + hexSgr(TEXT_HEX, italic(body)) + hexSgr(DIM_HEX, tail), width, "")];
}

// Start and end times per thinking run, keyed by the patch's key (message timestamp + run index).
export class ThinkingClock {
  private runs = new Map<string, { start: number; end?: number }>();

  elapsed(key: string, active: boolean, now: number): number | undefined {
    let run = this.runs.get(key);
    if (active) {
      if (!run) this.runs.set(key, (run = { start: now }));
      return now - run.start;
    }
    if (!run) return undefined;
    run.end ??= now;
    return run.end - run.start;
  }

  clear(): void {
    this.runs.clear();
  }
}
