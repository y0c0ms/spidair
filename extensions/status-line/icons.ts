// Every glyph the status line and header use. Change them here only.
// Each glyph is one code point and one terminal cell wide. No emoji and no Nerd Font glyphs. The unicode set is the
// console repertoire (spidair-testkit::repertoire), the same set the engine's unicode tier draws.
// Selected by the config key status-line.icons, the same key the engine reads: "auto" (the default), "nerd", "unicode" or
// "ascii", and by SPIDAIR_GLYPHS, which overrides it. This status line has no Nerd Font glyphs, so "auto" and "nerd" are
// unicode here; "ascii" is ascii; so is any other value.

export type IconMode = "unicode" | "ascii";

// The values SPIDAIR_GLYPHS takes (the engine's tiers, and the sextant and quadrant art styles, which this status line
// reads as unicode).
const GLYPH_VALUES = ["auto", "nerd", "unicode", "ascii", "sextant", "quadrant"];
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
  spinner: ["-", "\\", "|", "/"],
  folder: "/",
  branch: "±",
  dirtyPrefix: "?",
  up: "↑",
  down: "↓",
  cacheHit: "~",
  context: "ctx",
  thinkTokens: "+",
  speed: "»",
  duration: "@",
  ttft: "t",
  separator: "|",
  frameTop: "╭─",
  frameBottom: "╰─",
  frameTopEnd: "╮",
  frameBottomEnd: "╯",
  frameSide: "│",
  fill: "─",
  ellipsis: "…",
  dot: "·",
  // No level glyph: the level's name is printed beside it.
  thinkingLevel: { off: "", minimal: "", low: "", medium: "", high: "", xhigh: "", max: "" },
  state: { loading: "~", ready: "•", swapping: "=", busy: "o", blocked: "!" },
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

// Config value to mode. Only "ascii" is ascii; "auto", "nerd", "unicode" and anything unknown are unicode.
export function parseIconMode(value: unknown): IconMode {
  return value === "ascii" ? "ascii" : "unicode";
}

// The mode in force: SPIDAIR_GLYPHS when it names a value (any case), else the config value. An unknown SPIDAIR_GLYPHS
// is ignored, as the engine ignores it.
export function resolveIconMode(value: unknown, env: Record<string, string | undefined> = process.env): IconMode {
  const forced = env.SPIDAIR_GLYPHS?.trim().toLowerCase() ?? "";
  return parseIconMode(GLYPH_VALUES.includes(forced) ? forced : value);
}
