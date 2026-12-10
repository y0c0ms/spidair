// The status line's settings for one session, and the defaults from the config. Pure: no Pi imports.
// The session values are stored with pi.appendEntry (SESSION_ENTRY) and restored from the branch on start, resume,
// fork and tree changes. The config namespace status-line holds the defaults for new sessions. The mascot tier and
// glyph mode are not session values: they are fixed defaults, readable only from the config as advanced keys.
import type { RenderMode } from "../../assets/mascot/render.ts";
import { DEFAULT_TIER } from "./mascot.ts";

export const SESSION_ENTRY = "spidair.status-line";
export const DEFAULT_MODE: RenderMode = "sextant";
// The glyph modes a config may name. Anything else (braille, octant, ascii, unknown) reads as the default, sextant.
export const MODES: readonly RenderMode[] = ["half", "quadrant", "sextant"];

export interface StatusSettings {
  // The mascot is on or off. The only mascot control the user has.
  mascot: boolean;
  // The context percentage from which the frame shows a warning. 1 to 100.
  contextWarnPct: number;
  // Time to first token in the bottom border.
  showTtft: boolean;
  // The elapsed or duration field in the bottom border.
  elapsed: boolean;
}

export const DEFAULT_STATUS: StatusSettings = { mascot: true, contextWarnPct: 70, showTtft: false, elapsed: true };

// The fixed mascot defaults (advanced config keys only).
export interface MascotDefaults {
  tier: string;
  mode: RenderMode;
}

export function isPercent(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 1 && value <= 100;
}

// The session defaults from the config namespace. Unknown values fall back to the defaults.
export function statusFromConfig(cfg: Record<string, unknown>): StatusSettings {
  return {
    mascot: typeof cfg.mascot === "boolean" ? cfg.mascot : true,
    contextWarnPct: isPercent(cfg.contextWarnPct) ? cfg.contextWarnPct : DEFAULT_STATUS.contextWarnPct,
    showTtft: cfg.showTtft === true,
    elapsed: cfg.elapsed !== false,
  };
}

// The mascot tier and mode from the advanced config keys. A tier id not in the data is the default tier.
export function mascotDefaultsFromConfig(cfg: Record<string, unknown>, tiers: readonly string[]): MascotDefaults {
  const tier = typeof cfg.mascotSize === "string" && tiers.includes(cfg.mascotSize) ? cfg.mascotSize : DEFAULT_TIER;
  const mode = MODES.some((m) => m === cfg.mascotMode) ? (cfg.mascotMode as RenderMode) : DEFAULT_MODE;
  return { tier, mode };
}

// The session entry: the whole state, so the last entry on the branch is the state.
export function statusEntry(s: StatusSettings): StatusSettings {
  return { mascot: s.mascot, contextWarnPct: s.contextWarnPct, showTtft: s.showTtft, elapsed: s.elapsed };
}

// Reads a stored entry over a base: each field is taken only when it is valid. Returns undefined for a non-object.
export function statusFromEntry(data: unknown, base: StatusSettings): StatusSettings | undefined {
  if (typeof data !== "object" || data === null) return undefined;
  const raw = data as Record<string, unknown>;
  return {
    mascot: typeof raw.mascot === "boolean" ? raw.mascot : base.mascot,
    contextWarnPct: isPercent(raw.contextWarnPct) ? raw.contextWarnPct : base.contextWarnPct,
    showTtft: typeof raw.showTtft === "boolean" ? raw.showTtft : base.showTtft,
    elapsed: typeof raw.elapsed === "boolean" ? raw.elapsed : base.elapsed,
  };
}
