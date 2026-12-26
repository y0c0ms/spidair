// Welcome header shown while a session has no messages: a spider drops on its thread, the web spreads from the
// centre, then the wordmark and startup facts type in. Pure: welcomeLines(elapsedMs, width, info) gives the frame.
// After WELCOME_MS the frame is static, so the caller stops its timer.
import { cutLine, lineWidth, text, type Line, type ThemeKey } from "./format.ts";

export interface WelcomeInfo {
  version: string;
  model?: string;
  extensions: number;
  contextFiles: number;
}

export const WELCOME_MS = 1700;
// Below this width the art does not fit next to the text; the caller shows the one-line header instead.
export const WELCOME_MIN_COLS = 56;

// The web, centre at row 4 col 12. Diagonal spokes step two columns per row (cells are about twice as tall as wide).
const WEB = [
  "    ╲       │       ╱    ",
  "      ╲─────┼─────╱      ",
  "     ╱  ╲───┼───╱  ╲     ",
  "    ╱  ╱  ╲ │ ╱  ╲  ╲    ",
  "───┼──┼─────┼─────┼──┼───",
  "    ╲  ╲  ╱ │ ╲  ╱  ╱    ",
  "     ╲  ╱───┼───╲  ╱     ",
  "      ╱─────┼─────╲      ",
  "    ╱       │       ╲    ",
];
const WEB_W = 25;
const CX = 12;
const CY = 4;
const SPIDER = "╱╲(●)╱╲"; // body at index 3
const LEGS_UP = "╲╱(●)╲╱";
const TOP = 1; // thread rows above the web
const ROWS = TOP + WEB.length;
const GAP = 4;

const clamp = (v: number) => Math.max(0, Math.min(1, v));
const ease = (v: number) => 1 - (1 - clamp(v)) ** 3;

type Cell = { ch: string; color: ThemeKey; bold?: boolean };

function plural(n: number, word: string): string {
  return `${n} ${word}${n === 1 ? "" : "s"}`;
}

function textBlock(info: WelcomeInfo, dot: string, pad = "  "): Line[] {
  const sep = `${pad}${dot}${pad}`;
  const facts = [plural(info.extensions, "extension"), plural(info.contextFiles, "context file")].join(sep);
  const head: Line = [text(`v${info.version}`, "dim")];
  if (info.model) head.push(text(sep, "dim"), text(info.model, "muted"));
  return [
    [text("s p i d a i r", "accent", true)],
    [text("─────────────", "border")],
    head,
    [text(facts, "dim")],
    [],
    [text("/hotkeys", "muted"), text(sep, "dim"), text("ctrl+p model", "muted"), text(sep, "dim"), text("esc interrupt", "muted")],
  ];
}

// Cuts a line to its first n visible cells (typing effect).
function typed(line: Line, n: number): Line {
  return cutLine(line, Math.max(0, Math.floor(n)));
}

function merge(cells: Cell[]): Line {
  const out: Line = [];
  for (const c of cells) {
    const last = out[out.length - 1];
    if (last && last.color === c.color && !!last.bold === !!c.bold) last.text += c.ch;
    else out.push(text(c.ch, c.color, c.bold));
  }
  return out;
}

export function welcomeLines(elapsedMs: number, width: number, info: WelcomeInfo, dot = "·"): Line[] {
  const t = Math.max(0, elapsedMs);
  // Spider descent 0..600ms: from row 0 to the web centre.
  const drop = ease(t / 600);
  const spiderRow = Math.round(drop * (TOP + CY));
  // Web spreads 450..1150ms by elliptical distance (cells are twice as tall as wide).
  const maxR = Math.hypot(CX / 2, CY);
  const radius = ease((t - 450) / 700) * (maxR + 0.6);
  // Legs twitch while falling, settle when landed.
  const landed = t >= 600;
  const spider = !landed && Math.floor(t / 90) % 2 === 1 ? LEGS_UP : SPIDER;

  const grid: Cell[][] = [];
  for (let r = 0; r < ROWS; r++) {
    const row: Cell[] = [];
    for (let c = 0; c < WEB_W; c++) {
      let cell: Cell = { ch: " ", color: "dim" };
      if (r >= TOP) {
        const ch = WEB[r - TOP][c] ?? " ";
        const d = Math.hypot((c - CX) / 2, r - TOP - CY);
        if (ch !== " " && d < radius) {
          // Freshly woven strands glow, settled ones fade to the border colour.
          cell = { ch, color: radius - d < 0.8 && t < 1150 ? "accent" : "border" };
        }
      }
      // The thread above the spider.
      if (c === CX && r < spiderRow && cell.ch === " ") cell = { ch: "│", color: "dim" };
      row.push(cell);
    }
    grid.push(row);
  }
  const s0 = CX - 3;
  for (let i = 0; i < spider.length; i++) {
    const ch = spider[i];
    grid[spiderRow][s0 + i] = { ch, color: ch === "●" ? "accent" : "text", bold: ch === "●" };
  }

  // Text types in from 900ms, one row after another.
  const block = textBlock(info, dot);
  const textT = t - 900;
  const textTop = TOP;
  const lines: Line[] = [];
  for (let r = 0; r < ROWS; r++) {
    const art = merge(grid[r]);
    const bi = r - textTop;
    let right: Line = [];
    if (bi >= 0 && bi < block.length && textT > bi * 60) right = typed(block[bi], (textT - bi * 60) / 6);
    const line = right.length > 0 ? [text(" ", "dim"), ...art, text(" ".repeat(GAP), "dim"), ...right] : [text(" ", "dim"), ...art];
    lines.push(lineWidth(line) > width ? cutLine(line, width) : line);
  }
  return lines;
}

// The text column next to the spider scene: blank until 900ms, then each row types in. Row 3 is the wordmark.
export const WELCOME_GAP = 4;
export const WELCOME_TEXT_TOP = 3;
export function welcomeTextRows(elapsedMs: number, info: WelcomeInfo, dot = "·"): Line[] {
  const block = textBlock(info, dot);
  const t = elapsedMs - 1550;
  const rows: Line[] = [];
  for (let r = 0; r < WELCOME_TEXT_TOP + block.length; r++) {
    const bi = r - WELCOME_TEXT_TOP;
    rows.push(bi >= 0 && t > bi * 60 ? typed(block[bi], (t - bi * 60) / 6) : []);
  }
  return rows;
}

// ---------------------------------------------------------------------------------------------------------------
// Welcome screen B (design: .cache/mockups/welcome-b.html, layout V1). Next to the spider: the header above, then
// three columns: Resume (recent sessions of this cwd, alt+1..3), Todo (open items of the newest earlier session) and
// Usage (every connected provider, from the /usage cache). Under WIDE_COLS: the header and Usage stay next to the
// spider, Resume | Todo drop below it in two columns. The data is filled in after the first paint (welcome-data.ts);
// an undefined section is still loading and is not drawn. UI only: none of this is sent to the model.

export interface WelcomeSession {
  path: string;
  // session_info name when the session has one, else the first user message.
  title: string;
  named: boolean;
  model?: string;
  mtimeMs: number;
}
export interface WelcomeTodo {
  done: number;
  total: number;
  open: Array<{ text: string; status: "pending" | "in_progress" }>;
}
export interface UsageSlot {
  pct: number;
  resetsAt?: string;
  limited?: boolean;
}
export interface WelcomeProvider {
  label: string;
  // 5h, week, month. Undefined: the provider has no such window.
  slots: [UsageSlot | undefined, UsageSlot | undefined, UsageSlot | undefined];
  // Shown instead of the rows when no slot is known (balance, "run /usage").
  note?: string;
}
export interface WelcomeUsage {
  // Newest fetch time in the cache; undefined when nothing was ever fetched.
  fetchedAt?: number;
  providers: WelcomeProvider[];
}
export interface WelcomeData {
  sessions?: WelcomeSession[];
  // null: the newest earlier session has no todo list.
  todo?: WelcomeTodo | null;
  usage?: WelcomeUsage;
}
export interface WelcomeLayout {
  // Spaces between the art and the side column.
  gap: number;
  // Rows right of the art, row 0 = first art row. May run past the art.
  side: Line[];
  // Full-width rows under the art and the side column.
  below: Line[];
}

export const WIDE_COLS = 110;
export const RESUME_SLOTS = 3;
// Leading space + the scene (spider.ts SCENE.cols, not imported so this file stays free of the renderer).
const ART_COLS = 1 + 34;
const TODO_ROWS = 6;
const USAGE_LABELS = ["5h", "wk", "mo"] as const;

// Visible width of one code point: wide (CJK, emoji) = 2, combining and control = 0.
function charWidth(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  if (cp < 0x20 || (cp >= 0x7f && cp < 0xa0)) return 0;
  if ((cp >= 0x300 && cp <= 0x36f) || cp === 0x200d || (cp >= 0xfe00 && cp <= 0xfe0f)) return 0;
  if (
    (cp >= 0x1100 && cp <= 0x115f) ||
    (cp >= 0x2e80 && cp <= 0xa4cf) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe30 && cp <= 0xfe4f) ||
    (cp >= 0xff00 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x1f300 && cp <= 0x1faff) ||
    (cp >= 0x20000 && cp <= 0x3fffd)
  )
    return 2;
  return 1;
}

export function strWidth(s: string): number {
  let w = 0;
  for (const ch of s) w += charWidth(ch);
  return w;
}

// One line of text cut to n cells with an ellipsis. Whitespace runs (newlines too) become one space.
export function trunc(s: string, n: number): string {
  const flat = s.replace(/\s+/g, " ").trim();
  if (n <= 0) return "";
  if (strWidth(flat) <= n) return flat;
  let out = "";
  let w = 0;
  for (const ch of flat) {
    const cw = charWidth(ch);
    if (w + cw > n - 1) break;
    out += ch;
    w += cw;
  }
  return `${out}…`;
}

function width(line: Line): number {
  let w = 0;
  for (const s of line) w += strWidth(s.text);
  return w;
}

// The line cut or padded to exactly n cells.
function fit(line: Line, n: number): Line {
  const out: Line = [];
  let left = n;
  for (const s of line) {
    if (left <= 0) break;
    const w = strWidth(s.text);
    if (w <= left) {
      out.push(s);
      left -= w;
    } else {
      const cut = trunc(s.text, left);
      out.push({ ...s, text: cut });
      left -= strWidth(cut);
      break;
    }
  }
  if (left > 0) out.push(text(" ".repeat(left), "dim"));
  return out;
}

function trimEnd(line: Line): Line {
  const out = [...line];
  while (out.length > 0 && out[out.length - 1].text.trim() === "") out.pop();
  return out;
}

// Columns side by side: each cut or padded to its width, joined by gap spaces.
function columns(cols: Array<{ rows: Line[]; w: number }>, gap: number): Line[] {
  const n = Math.max(0, ...cols.map((c) => c.rows.length));
  const out: Line[] = [];
  for (let r = 0; r < n; r++) {
    const line: Line = [];
    cols.forEach((c, i) => {
      if (i > 0) line.push(text(" ".repeat(gap), "dim"));
      line.push(...fit(c.rows[r] ?? [], c.w));
    });
    out.push(trimEnd(line));
  }
  return out;
}

// "─ Title  extra ───────" across w cells. The extra is cut with an ellipsis to the room after the title, so the
// two-cell gap survives (fit() would trim it along with the cut text).
function rule(title: string, w: number, extra?: string): Line {
  const line: Line = [text("─ ", "border"), text(title, "muted", true)];
  const room = w - width(line) - 3; // the two-cell gap and the space before the fill
  const shown = extra && room > 0 ? trunc(extra, room) : "";
  if (shown) line.push(text(`  ${shown}`, "dim"));
  line.push(text(" ", "dim"));
  const used = width(line);
  if (used < w) line.push(text("─".repeat(w - used), "border"));
  return fit(line, w);
}

export function age(ms: number, now: number): string {
  const m = Math.max(0, Math.floor((now - ms) / 60_000));
  if (m < 1) return "now";
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h`;
  return `${Math.floor(h / 24)}d`;
}

// Time to a reset: "6d 15h", "4h 36m", "5m". Compact keeps the first part.
export function until(iso: string | undefined, now: number, compact: boolean): string {
  if (!iso) return "";
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return "";
  // The cached window has reset since /usage last ran: its percentage is stale.
  if (at <= now) return "reset";
  const s = Math.floor((at - now) / 1000);
  const m = Math.floor(s / 60);
  const h = Math.floor(m / 60);
  const d = Math.floor(h / 24);
  const full = d > 0 ? `${d}d ${h % 24}h` : h > 0 ? `${h}h ${m % 60}m` : `${m}m`;
  return compact ? full.split(" ")[0] : full;
}

function resumeRows(sessions: WelcomeSession[], w: number, now: number): Line[] {
  if (sessions.length === 0) return [[text("no earlier sessions", "dim")], [text("(in this folder)", "dim")]];
  const rows: Line[] = [];
  sessions.slice(0, RESUME_SLOTS).forEach((s, i) => {
    rows.push([text(`alt+${i + 1} `, "accent"), text(trunc(s.title, w - 6) || "(untitled)", s.named ? "text" : "muted")]);
    const when = age(s.mtimeMs, now);
    rows.push([text(`      ${when}`, "dim"), text(` · ${trunc(s.model ?? "—", w - 9 - strWidth(when))}`, "dim")]);
  });
  return rows;
}

function todoRows(todo: WelcomeTodo | null, w: number, h: number): Line[] {
  if (!todo || todo.open.length === 0) return [[text("none open", "dim")], [text("(newest session)", "dim")]];
  const more = todo.open.length > h ? todo.open.length - (h - 1) : 0;
  const shown = more ? todo.open.slice(0, h - 1) : todo.open;
  const rows: Line[] = shown.map((it) =>
    it.status === "in_progress"
      ? [text("◐ ", "accent"), text(trunc(it.text, w - 2), "text")]
      : [text("○ ", "dim"), text(trunc(it.text, w - 2), "text")],
  );
  if (more) rows.push([text(`… ${more} more · /todo`, "dim")]);
  return rows;
}

const pctColor = (slot: UsageSlot): ThemeKey => (slot.limited || slot.pct >= 90 ? "error" : slot.pct >= 70 ? "warning" : "accent");

// Usage rows: the rule, then per provider its name and one 5h / wk / mo row each: a bar of bw cells, the percentage
// and the reset (full: "4h 36m" and "rate-limited"; compact: "4h").
function usageRows(usage: WelcomeUsage, w: number, bw: number, now: number, full: boolean): Line[] {
  const cached = usage.fetchedAt === undefined ? "no cache · /usage" : `cached ${age(usage.fetchedAt, now)}`;
  const rows: Line[] = [rule("Usage", w, cached)];
  if (usage.providers.length === 0) rows.push([text("no provider connected", "dim")]);
  for (const p of usage.providers) {
    rows.push([text(trunc(p.label, w), "muted")]);
    if (p.slots.every((s) => s === undefined)) {
      rows.push([text(trunc(p.note ?? "no data · /usage", w), "dim")]);
      continue;
    }
    p.slots.forEach((slot, i) => {
      const label = text(`${USAGE_LABELS[i]} `, "dim");
      if (!slot) {
        rows.push([label, text("·".repeat(bw), "border"), text("    —", "dim")]);
        return;
      }
      const pct = Math.max(0, Math.min(100, Math.round(slot.pct)));
      const filled = Math.round((pct / 100) * bw);
      const color = pctColor(slot);
      const when = slot.limited && full ? "rate-limited" : until(slot.resetsAt, now, !full);
      rows.push([
        label,
        text("█".repeat(filled), color),
        text("░".repeat(bw - filled), "dim"),
        text(`${String(pct).padStart(4)}%`, color),
        text(when ? ` ${when}` : "", slot.limited && full ? "error" : "dim"),
      ]);
    });
  }
  return rows;
}

// The static layout for a terminal of `width` cells (no typing effect).
export function welcomeLayout(width: number, info: WelcomeInfo, data: WelcomeData, now: number, dot = "·"): WelcomeLayout {
  const todoTitle = data.todo ? `${data.todo.done}/${data.todo.total} done` : undefined;
  // Wide: header from row 1, the three columns from row 8.
  const wideGap = 4;
  const cw = Math.min(34, Math.floor((width - ART_COLS - wideGap - 1 - 4) / 3));
  if (width >= WIDE_COLS && cw >= 22) {
    const header = textBlock(info, dot);
    const cols = [
      { w: cw, rows: data.sessions ? [rule("Resume", cw), ...resumeRows(data.sessions, cw, now)] : [] },
      { w: cw, rows: data.todo !== undefined ? [rule("Todo", cw, todoTitle), ...todoRows(data.todo, cw, TODO_ROWS)] : [] },
      { w: cw, rows: data.usage ? usageRows(data.usage, cw, Math.min(16, cw - 14), now, false) : [] },
    ];
    const body = columns(cols, 2);
    return { gap: wideGap, side: [[], ...header, ...(body.length > 0 ? [[], ...body] : [])], below: [] };
  }
  // Narrow: header from row 0 with Usage under it next to the spider; Resume | Todo under both.
  const gap = 3;
  const rw = width - ART_COLS - gap - 1;
  // A narrow side column gets the tighter " · " separators (the hints row is 43 cells with the wide ones).
  const side: Line[] = textBlock(info, dot, rw < 46 ? " " : "  ").map((l) => cutLine(l, Math.max(0, rw)));
  if (data.usage && rw >= 26) side.push([], ...usageRows(data.usage, rw, Math.max(4, Math.min(14, rw - 21)), now, true));
  const inner = width - 2 - 3;
  const half = Math.floor(inner / 2);
  const left = data.sessions ? [rule("Resume", half), ...resumeRows(data.sessions, half, now)] : [];
  const right = data.todo !== undefined ? [rule("Todo", inner - half, todoTitle), ...todoRows(data.todo, inner - half, TODO_ROWS)] : [];
  const below: Line[] = [];
  if (left.length > 0 || right.length > 0) {
    for (const row of columns([{ rows: left, w: half }, { rows: right, w: inner - half }], 3)) below.push([text(" ", "dim"), ...row]);
  }
  return { gap, side, below };
}

// The layout with the typing effect: blank until 1550ms, then each row types in, side rows first, then the rows
// below. Data that arrives after the typing is over shows at once.
export function welcomeRows(elapsedMs: number, width: number, info: WelcomeInfo, data: WelcomeData, now: number, dot = "·"): WelcomeLayout {
  return typeLayout(welcomeLayout(width, info, data, now, dot), elapsedMs);
}

export function typeLayout(layout: WelcomeLayout, elapsedMs: number): WelcomeLayout {
  const t = elapsedMs - 1550;
  let i = 0;
  const type = (row: Line): Line => {
    if (row.length === 0) return row;
    const k = i++;
    return t > k * 60 ? typed(row, (t - k * 60) / 6) : [];
  };
  return { gap: layout.gap, side: layout.side.map(type), below: layout.below.map(type) };
}
