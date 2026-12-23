// Pure formatting for the status line and the header. No Pi imports and no I/O.
// The status line is the frame of the prompt editor. Its top border carries the model and thinking level, the
// state, the folder, the branch, the cost, and a context warning only above the threshold. Its bottom border carries
// the new input and output tokens, the cache hit rate, the decode speed, the answer duration, and optionally the
// time to first token. Each border drops its least important items first and never wraps.
import { gaugeCells } from "./animate.ts";
import type { Glyphs } from "./icons.ts";

// Theme colour keys used by the status line. All exist in Pi's built-in dark and light themes.
export type ThemeKey =
  | "text"
  | "dim"
  | "muted"
  | "accent"
  | "success"
  | "warning"
  | "error"
  | "border"
  | "borderAccent"
  | "thinkingOff"
  | "thinkingMinimal"
  | "thinkingLow"
  | "thinkingMedium"
  | "thinkingHigh"
  | "thinkingXhigh"
  | "thinkingMax";

export interface Segment {
  text: string;
  color: ThemeKey;
  bold?: boolean;
}
export type Line = Segment[];

export type ModelStateName = "loading" | "ready" | "swapping" | "busy" | "blocked";
export interface ModelState {
  state: ModelStateName;
  detail?: string;
}
export interface Totals {
  input: number;
  output: number;
  cost: number;
}
export interface LatestUsage {
  input: number;
  cacheRead: number;
  cacheWrite: number;
}
export interface Timing {
  ttftMs?: number;
  decodeTps?: number;
}
export interface TimingInput {
  startMs?: number;
  firstTokenMs?: number;
  endMs: number;
  outputTokens: number;
}
export interface Git {
  branch?: string;
  dirty: number;
}
export interface Context {
  // Tokens and percent may be fractional while they animate. Display rounds them.
  tokens: number | null;
  window: number;
  percent: number | null;
}

// Providers that run on this machine or the LAN. They have no cost, so the cost item says "local" for them.
export const LOCAL_PROVIDERS: readonly string[] = ["llama-swap"];

export function isLocalProvider(provider: string | undefined): boolean {
  return provider !== undefined && LOCAL_PROVIDERS.includes(provider);
}

export interface FooterInput {
  model: string;
  // Thinking level. Undefined when the model does not reason.
  thinking?: string;
  cwdLabel: string;
  git: Git;
  // Live run. Present only while the agent works. frame indexes the spinner, elapsedMs is the run so far.
  working?: { frame: number; elapsedMs: number };
  // Duration of the last finished answer, shown frozen until the next run starts.
  lastRunMs?: number;
  state?: ModelState;
  // True during the on phase of the pulse. Bold is drawn only for loading and blocked.
  pulse: boolean;
  // Display values. The caller may pass tweened numbers.
  totals: Totals;
  // True for a local provider (LOCAL_PROVIDERS). Local models have no cost, so the cost item says "local".
  local: boolean;
  // Raw usage of the latest response, used for cache hit.
  latest?: LatestUsage;
  context: Context;
  // Context percent from which the warning shows. Config status-line.contextWarnPct.
  contextWarnPct: number;
  timing?: Timing;
  // Set only while thinking is active (spidair:thinking).
  thinkingTokens?: number;
  // The transcript is scrolled up (patch-pi scroll-hint). The top border then ends with SCROLL_HINT.
  scrolledUp?: boolean;
  // ctrl+c was pressed once (patch-pi ctrl-c): the top border ends with QUIT_HINT, which wins over SCROLL_HINT.
  quitArmed?: boolean;
  // Config status-line.showTtft. Time to first token is off by default.
  showTtft: boolean;
  // The elapsed or duration field. Off hides it. Config status-line.elapsed, a per-session setting too.
  elapsed?: boolean;
  // Live child count of this agent's swarm (spidair:swarm-count). Undefined or total 0 hides the item.
  swarm?: { total: number; blocked: number };
}

const ITEM_SEP_COLS = 3;
// The decode rate needs at least this many output tokens and this much time after the first token.
const MIN_RATE_TOKENS = 200;
const MIN_RATE_WINDOW_MS = 1000;
// Frame cells around the content: "╭─ " and " ─╮" on top, "╰─ " and " ─╯" on the bottom.
export const FRAME_COLS = 5;

const THINKING_COLOR: Record<string, ThemeKey> = {
  off: "thinkingOff",
  minimal: "thinkingMinimal",
  low: "thinkingLow",
  medium: "thinkingMedium",
  high: "thinkingHigh",
  xhigh: "thinkingXhigh",
  max: "thinkingMax",
};

const STATE_COLOR: Record<ModelStateName, ThemeKey> = {
  loading: "warning",
  ready: "success",
  swapping: "warning",
  busy: "text",
  blocked: "error",
};

const MODEL_STATES: readonly ModelStateName[] = ["loading", "ready", "swapping", "busy", "blocked"];
const DETAIL_MAX = 48;

// Non-negative finite number. Anything else counts as zero.
function num(n: unknown): number {
  return typeof n === "number" && Number.isFinite(n) && n > 0 ? n : 0;
}

function trimZero(s: string): string {
  return s.endsWith(".0") ? s.slice(0, -2) : s;
}

function cells(text: string): number {
  return [...text].length;
}

// Token counts: 999, 1.2k, 123k, 1.2M. Rounding never prints "1000k".
export function fmtTokens(value: number): string {
  const n = Math.round(num(value));
  if (n < 1000) return String(n);
  if (n < 10_000) return `${trimZero((n / 1000).toFixed(1))}k`;
  if (n < 999_500) return `${Math.round(n / 1000)}k`;
  if (n < 9_950_000) return `${trimZero((n / 1_000_000).toFixed(1))}M`;
  return `${Math.round(n / 1_000_000)}M`;
}

// Turn elapsed time: 42s, 33m, 1h05m.
export function fmtElapsed(ms: number): string {
  const s = Math.floor(num(ms) / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h${String(m % 60).padStart(2, "0")}m`;
}

// Time to first token: 80ms, 0.6s.
export function fmtTtft(ms: number): string {
  const n = num(ms);
  return n < 100 ? `${Math.round(n)}ms` : `${(n / 1000).toFixed(1)}s`;
}

// Decode rate as a bare number: 52, 38.5.
export function fmtRate(tokensPerSecond: number): string {
  const n = num(tokensPerSecond);
  return n >= 100 ? String(Math.round(n)) : trimZero(n.toFixed(1));
}

// Dollars with no icon: $0.001.
export function fmtCost(dollars: number): string {
  return `$${num(dollars).toFixed(3)}`;
}

// Integer percent of the window. Null when tokens or window are unknown.
export function contextPercent(tokens: number | null, windowTokens: number): number | null {
  if (tokens === null || !(windowTokens > 0)) return null;
  return Math.round((num(tokens) / windowTokens) * 100);
}

// Red above 90 %, amber above the warning threshold. Thresholds use the rounded percent shown on screen.
export function contextColor(percent: number | null): ThemeKey {
  if (percent === null) return "dim";
  if (percent > 90) return "error";
  return "warning";
}

// Time to first token and decode speed of one response.
// Decode speed is output tokens over the time after the first token, and only when both are large enough to mean something.
export function computeTiming(input: TimingInput): Timing {
  const timing: Timing = {};
  const { startMs, firstTokenMs, endMs, outputTokens } = input;
  if (startMs !== undefined && firstTokenMs !== undefined && firstTokenMs >= startMs) {
    timing.ttftMs = firstTokenMs - startMs;
  }
  const window = firstTokenMs === undefined ? 0 : endMs - firstTokenMs;
  if (num(outputTokens) >= MIN_RATE_TOKENS && window >= MIN_RATE_WINDOW_MS) {
    timing.decodeTps = num(outputTokens) / (window / 1000);
  }
  return timing;
}

// Validates a payload from the spidair:model-state channel.
export function parseModelState(data: unknown): ModelState | undefined {
  if (!data || typeof data !== "object") return undefined;
  const raw = data as { state?: unknown; detail?: unknown };
  if (typeof raw.state !== "string" || !MODEL_STATES.includes(raw.state as ModelStateName)) return undefined;
  const parsed: ModelState = { state: raw.state as ModelStateName };
  if (typeof raw.detail === "string" && raw.detail.trim() !== "") {
    parsed.detail = [...raw.detail.trim()].slice(0, DETAIL_MAX).join("");
  }
  return parsed;
}

// Validates a payload from the spidair:swarm-count channel: {total, running, blocked} counts from the agent tree.
export function parseSwarmCount(data: unknown): { total: number; running: number; blocked: number } | undefined {
  if (!data || typeof data !== "object") return undefined;
  const raw = data as { total?: unknown; running?: unknown; blocked?: unknown };
  if (typeof raw.total !== "number" || typeof raw.running !== "number" || typeof raw.blocked !== "number") return undefined;
  return { total: num(raw.total), running: num(raw.running), blocked: num(raw.blocked) };
}

// Validates a payload from the spidair:thinking channel. Tokens are the thinking tokens of the current turn.
export function parseThinking(data: unknown): { tokens: number; active: boolean } | undefined {
  if (!data || typeof data !== "object") return undefined;
  const raw = data as { tokens?: unknown; active?: unknown };
  if (typeof raw.tokens !== "number" || !Number.isFinite(raw.tokens)) return undefined;
  return { tokens: num(raw.tokens), active: raw.active === true };
}

export function fitText(text: string, max: number, ellipsis: string): string {
  const chars = [...text];
  if (chars.length <= max) return text;
  if (max <= 0) return "";
  if (max === 1) return ellipsis;
  return `${chars.slice(0, max - 1).join("")}${ellipsis}`;
}

// One gauge: 6 cells, eighths. Full, partial and empty cells.
export function gauge(fraction: number, g: Glyphs, color: ThemeKey, cellCount = 6): Segment[] {
  return gaugeCells(fraction, cellCount).map((u) => {
    if (u === 8) return { text: g.gaugeFull, color };
    if (u === 0) return { text: g.gaugeEmpty, color: "dim" as ThemeKey };
    return { text: g.gaugePartial[u - 1], color };
  });
}

interface Item {
  rank: number;
  segs: Segment[];
}

export function text(t: string, color: ThemeKey, bold?: boolean): Segment {
  return bold === undefined ? { text: t, color } : { text: t, color, bold };
}

// The model name, then the thinking level with a fill that matches the level.
function modelItem(input: FooterInput, g: Glyphs, nameMax?: number): Item {
  const name = input.model || "no-model";
  const shown = nameMax === undefined ? name : fitText(name, nameMax, g.ellipsis);
  const segs: Segment[] = [text(shown, input.model ? "text" : "dim")];
  if (input.thinking !== undefined) {
    const level = input.thinking;
    const glyph = g.thinkingLevel[level as keyof typeof g.thinkingLevel] ?? g.thinkingLevel.off;
    // A tier with no level glyph prints the level's name alone.
    if (glyph !== "") segs.push(text(" ", "text"), text(glyph, THINKING_COLOR[level] ?? "thinkingOff"));
    segs.push(text(` ${level}`, "dim"));
  }
  return { rank: 0, segs };
}

function stateItem(input: FooterInput, g: Glyphs): Item[] {
  if (!input.state) return [];
  const { state, detail } = input.state;
  const bold = input.pulse && (state === "loading" || state === "blocked");
  const label = detail ? `${state}: ${detail}` : state;
  return [
    {
      rank: 2,
      segs: [text(g.state[state], STATE_COLOR[state], bold), text(" ", "text", bold), text(label, STATE_COLOR[state], bold)],
    },
  ];
}

function folderItem(input: FooterInput, g: Glyphs): Item {
  return { rank: 4, segs: [text(g.folder, "muted"), text(" ", "text"), text(input.cwdLabel, "text")] };
}

function branchItem(input: FooterInput, g: Glyphs): Item[] {
  if (!input.git.branch) return [];
  const segs: Segment[] = [text(g.branch, "muted"), text(" ", "text"), text(input.git.branch, "text")];
  if (input.git.dirty > 0) segs.push(text(` ${g.dirtyPrefix}${Math.round(input.git.dirty)}`, "warning"));
  return [{ rank: 3, segs }];
}

// Dollars, no icon. "local" in dim only for a local provider, which has no cost. A cloud model shows its cost, $0.00 until it has usage.
function costItem(input: FooterInput): Item[] {
  if (input.local) return [{ rank: 5, segs: [text("local", "dim")] }];
  return [{ rank: 5, segs: [text(fmtCost(num(input.totals.cost)), "text")] }];
}
// Always shown in the bottom row: a context-window symbol and the percent. No window size, no top-row copy.
function contextBottomItem(input: FooterInput, g: Glyphs): Item[] {
  const pct = input.context.percent === null ? null : Math.round(input.context.percent);
  if (pct === null) return [];
  return [{ rank: 1, segs: [text(`${g.context} ${pct}%`, contextColor(pct))] }];
}


function topItems(input: FooterInput, g: Glyphs, modelNameMax?: number): Item[] {
  return [
    modelItem(input, g, modelNameMax),
    ...stateItem(input, g),
    folderItem(input, g),
    ...branchItem(input, g),
    ...costItem(input),
  ];
}

// The duration field. It is one field with two roles: live while the agent runs, frozen after it stops.
function durationItem(input: FooterInput, g: Glyphs): Item[] {
  if (input.elapsed === false) return [];
  if (input.working) {
    const spinner = g.spinner[input.working.frame % g.spinner.length] ?? g.spinner[0];
    return [{ rank: 1, segs: [text(spinner, "accent"), text(" ", "text"), text(fmtElapsed(input.working.elapsedMs), "text")] }];
  }
  const ms = input.lastRunMs ?? 0;
  return [{ rank: 1, segs: [text(g.duration, "muted"), text(" ", "text"), text(fmtElapsed(ms), "text")] }];
}

function bottomItems(input: FooterInput, g: Glyphs): Item[] {
  const t = input.totals;
  const items: Item[] = [];
  // Context percent always shows here, labelled "ctx", so it is not mistaken for the cache hit rate.
  items.push(...contextBottomItem(input, g));
  // The swarm count from spidair:swarm-count: the number of active children, shown in the accent colour only.
  // A child that needs attention does not colour it. Blocked is the main session's own ui prompt, and only that.
  if (input.swarm !== undefined && input.swarm.total > 0) {
    items.push({ rank: 2, segs: [text(`swarm ${Math.round(input.swarm.total)}`, "accent")] });
  }
  items.push(...durationItem(input, g));
  items.push({ rank: 3, segs: [text(g.up, "muted"), text(" ", "text"), text(fmtTokens(t.input), "text")] });
  items.push({ rank: 3, segs: [text(g.down, "muted"), text(" ", "text"), text(fmtTokens(t.output), "text")] });
  // The cache hit rate of the latest response. "-" until a response has input to count.
  const latest = input.latest;
  const denom = latest ? num(latest.input) + num(latest.cacheRead) + num(latest.cacheWrite) : 0;
  const hit = latest && denom > 0 ? `${Math.round((num(latest.cacheRead) / denom) * 100)}%` : "-";
  items.push({ rank: 4, segs: [text(g.cacheHit, "muted"), text(" ", "text"), text(hit, "text")] });
  if (input.thinkingTokens !== undefined) {
    items.push({ rank: 3, segs: [text(g.thinkTokens, "accent"), text(" ", "text"), text(fmtTokens(input.thinkingTokens), "text")] });
  }
  // The decode rate as a bare number. "-" until a reply is long enough to measure.
  const tps = input.timing?.decodeTps;
  items.push({ rank: 6, segs: [text(g.speed, "muted"), text(" ", "text"), text(tps === undefined ? "-" : fmtRate(tps), "text")] });
  if (input.showTtft && input.timing?.ttftMs !== undefined) {
    items.push({ rank: 7, segs: [text(g.ttft, "muted"), text(" ", "text"), text(fmtTtft(input.timing.ttftMs), "text")] });
  }
  return items;
}

function segWidth(segs: Segment[]): number {
  let w = 0;
  for (const s of segs) w += cells(s.text);
  return w;
}

function contentWidth(items: Item[]): number {
  let w = 0;
  for (const item of items) w += segWidth(item.segs);
  return w + Math.max(0, items.length - 1) * ITEM_SEP_COLS;
}

// Drops the least important items (highest rank) until the content fits. Rank 0 items stay.
function fitItems(items: Item[], budget: number): Item[] {
  let list = items.slice();
  while (contentWidth(list) > budget) {
    let worst = -1;
    for (let i = 0; i < list.length; i++) {
      if (list[i].rank > 0 && (worst < 0 || list[i].rank >= list[worst].rank)) worst = i;
    }
    if (worst < 0) break;
    list = list.filter((_, i) => i !== worst);
  }
  return list;
}

function joinItems(items: Item[], g: Glyphs): Segment[] {
  const out: Segment[] = [];
  items.forEach((item, i) => {
    if (i > 0) out.push(text(` ${g.separator} `, "border"));
    out.push(...item.segs);
  });
  return out;
}

// Cuts a line to width cells. Only used when the frame alone is wider than the terminal.
export function cutLine(line: Line, width: number): Line {
  const out: Line = [];
  let left = Math.max(0, width);
  for (const s of line) {
    if (left <= 0) break;
    const chars = [...s.text];
    const piece = chars.slice(0, left).join("");
    out.push({ ...s, text: piece });
    left -= chars.length;
  }
  return out;
}

export function lineWidth(line: Line): number {
  return segWidth(line);
}

// The two border lines of the prompt frame for a terminal of `width` cells.
// The top border is the frame's first line, the bottom border is its last line. Text rows sit between them.
// Shown at the right of the top border while the transcript is scrolled up, instead of Pi's pill over the text.
export const SCROLL_HINT = " ↓ new below · ctrl+end ";
// Shown for 2 s after a first ctrl+c (patch-pi ctrl-c). The prompt is kept, and saved as a draft on quit.
export const QUIT_HINT = " ctrl+c again to quit · prompt kept ";

// The columns [from, to) of SCROLL_HINT in the top border of a frame `width` wide: it ends before the last fill cell
// and the corner. Undefined when the frame is too narrow to show it.
export function scrollHintColumns(width: number): [number, number] | undefined {
  const cols = Math.max(0, Math.floor(width));
  const len = [...SCROLL_HINT].length;
  if (cols - FRAME_COLS < len + 20) return undefined;
  return [cols - 2 - len, cols - 2];
}

export function renderFooter(input: FooterInput, width: number, g: Glyphs): [Line, Line] {
  const cols = Math.max(0, Math.floor(width));
  // The hint takes its width from the top items' budget, and is left out when the frame is too narrow for it.
  const wanted = input.quitArmed ? QUIT_HINT : input.scrolledUp ? SCROLL_HINT : "";
  const hint = wanted && cols - FRAME_COLS >= [...wanted].length + 20 ? wanted : "";
  const budget = cols - FRAME_COLS - [...hint].length;

  let top = fitItems(topItems(input, g), budget);
  const over = contentWidth(top) - budget;
  if (over > 0) {
    // Only the model is left and it is still too wide. Shorten its name.
    const nameLen = [...(input.model || "no-model")].length;
    top = fitItems(topItems(input, g, Math.max(1, nameLen - over)), budget);
  }
  const topFill = Math.max(0, budget - contentWidth(top));
  const topLine: Line = [
    text(`${g.frameTop} `, "border"),
    ...joinItems(top, g),
    ...(hint
      ? [text(` ${g.fill.repeat(Math.max(0, topFill - 1))}`, "border"), text(hint, hint === QUIT_HINT ? "warning" : "accent"), text(`${g.fill}${g.frameTopEnd}`, "border")]
      : [text(` ${g.fill.repeat(topFill)}${g.frameTopEnd}`, "border")]),
  ];

  const budgetBottom = cols - FRAME_COLS;
  const bottom = fitItems(bottomItems(input, g), budgetBottom);
  const bottomFill = Math.max(0, budgetBottom - contentWidth(bottom));
  const bottomLine: Line = [
    text(`${g.frameBottom} `, "border"),
    ...joinItems(bottom, g),
    text(` ${g.fill.repeat(bottomFill)}${g.frameBottomEnd}`, "border"),
  ];

  return [cutLine(topLine, cols), cutLine(bottomLine, cols)];
}

// One line for hosts without the prompt frame (for example RPC). Same items, no frame, cut to width.
export function fallbackLine(input: FooterInput, width: number, g: Glyphs): Line {
  const cols = Math.max(0, Math.floor(width));
  const items = fitItems([...topItems(input, g), ...bottomItems(input, g)], cols);
  return cutLine(joinItems(items, g), cols);
}

// Header: one line with the wordmark, the Pi version it runs on, and three hints.
// Hints drop from the right when the width is short.
export function headerLine(version: string, width: number, dot = "·"): Line {
  const cols = Math.max(0, Math.floor(width));
  const hints = ["/hotkeys", "ctrl+p model", "esc interrupt"];
  const head: Line = [text("spidair", "accent", true), text(` v${version}`, "dim")];
  const hintSegs = (n: number): Line => {
    const out: Line = [];
    for (const h of hints.slice(0, n)) out.push(text(`  ${dot}  `, "dim"), text(h, "dim"));
    return out;
  };
  for (let n = hints.length; n >= 0; n--) {
    const line = [...head, ...hintSegs(n)];
    if (lineWidth(line) <= cols) return line;
  }
  return cutLine(head, cols);
}
