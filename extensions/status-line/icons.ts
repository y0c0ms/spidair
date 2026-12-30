// Every glyph the status line and header use. Change them here only.
// Each glyph is one code point and one terminal cell wide. No emoji and no Nerd Font glyphs.
// Selected by the config key status-line.icons: "unicode" or "ascii". Unset, it is unicode, except in a Windows console that
// is not Windows Terminal, where the glyphs do not render (see defaultIconMode).
import { unicodeCapable } from "../../lib/terminal.mjs";

export type IconMode = "unicode" | "ascii";
export type LevelGlyphs = Record<"off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max", string>;
export type StateGlyphs = Record<"loading" | "ready" | "swapping" | "busy" | "blocked", string>;

export interface Glyphs {
  spinner: readonly string[];
  folder: string;
  branch: string;
  dirtyPrefix: string;
  up: string;
  down: string;
  cacheHit: string;
  // Context-window symbol in the bottom row, before the percent.
  context: string;
  thinkTokens: string;
  speed: string;
  duration: string;
  ttft: string;
  separator: string;
  // Frame around the editor: top and bottom border corners and the side of each text row.
  frameTop: string;
  frameBottom: string;
  frameTopEnd: string;
  frameBottomEnd: string;
  frameSide: string;
  fill: string;
  // Separator between header hints.
  dot: string;
  ellipsis: string;
  // Thinking effort: one fill per level, so the glyph changes with the level.
  thinkingLevel: LevelGlyphs;
  state: StateGlyphs;
}

const UNICODE: Glyphs = {
  spinner: ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
  folder: "⌂",
  branch: "⑂",
  dirtyPrefix: "?",
  up: "↑",
  down: "↓",
  cacheHit: "⟲",
  context: "⛁",
  thinkTokens: "✦",
  speed: "↯",
  duration: "◷",
  ttft: "◷",
  separator: "›",
  frameTop: "╭─",
  frameBottom: "╰─",
  frameTopEnd: "╮",
  frameBottomEnd: "╯",
  frameSide: "│",
  fill: "─",
  ellipsis: "…",
  dot: "·",
  thinkingLevel: { off: "○", minimal: "◔", low: "◔", medium: "◑", high: "◕", xhigh: "●", max: "⦿" },
  state: { loading: "⟳", ready: "●", swapping: "⇄", busy: "◌", blocked: "⊘" },
};

const ASCII: Glyphs = {
  spinner: ["|", "/", "-", "\\"],
  folder: "/",
  branch: "^",
  dirtyPrefix: "?",
  up: "^",
  down: "v",
  cacheHit: "~",
  context: "%",
  thinkTokens: "+",
  speed: ">",
  duration: "@",
  ttft: "t",
  separator: "|",
  frameTop: "+-",
  frameBottom: "+-",
  frameTopEnd: "+",
  frameBottomEnd: "+",
  frameSide: "|",
  fill: "-",
  ellipsis: ".",
  dot: "-",
  thinkingLevel: { off: "o", minimal: ".", low: ".", medium: "-", high: "+", xhigh: "*", max: "#" },
  state: { loading: "~", ready: "+", swapping: "%", busy: "o", blocked: "!" },
};

export function glyphsFor(mode: IconMode): Glyphs {
  return mode === "ascii" ? ASCII : UNICODE;
}

// Config value to mode. Anything unknown falls back to unicode.
export function parseIconMode(value: unknown): IconMode {
  return value === "ascii" ? "ascii" : "unicode";
}

// The mode when the config does not say. A Windows console outside Windows Terminal (and outside an IDE terminal, which sets
// TERM_PROGRAM) gets ascii: its fonts lack the braille, box and symbol glyphs.
export function defaultIconMode(env: Record<string, string | undefined> = process.env, platform: string = process.platform): IconMode {
  return unicodeCapable(env, platform) ? "unicode" : "ascii";
}
