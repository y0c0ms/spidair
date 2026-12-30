// The edit result as a diff view, in chat style C. Side by side from SIDE_BY_SIDE_COLS columns, unified below. Changed
// lines carry a faint tint and a coloured bar; the changed words of a paired line carry a brighter tint. A line that
// does not fit is cut with a visible "…", never silently. The layout is pure: it returns segments, and index.ts
// paints them with the theme (see modes.ts Seg). Pi's own diff parsing is in diff.ts.
import { visibleWidth, type Component } from "@earendil-works/pi-tui";
import { diffStats, viewRows, type DiffRow, type DiffView, type DiffLine } from "./diff.ts";
import type { Seg } from "./modes.ts";

export const SIDE_BY_SIDE_COLS = 110;
// Between the two sides: one space, the rule, one space.
const SEP = " │ ";
const SEP_W = 3;
const TAB = "   ";

// A side of a row as the cell draws it: the kind decides the bar and the tint, the pieces are the text.
interface Side {
  kind: "removed" | "added" | "context";
  no: number;
  pieces: Seg[];
}

const chars = (text: string): string[] => Array.from(text);
// Tabs are drawn as spaces, the same as Pi's own diff view.
const prep = (text: string): string => text.replace(/\t/g, TAB);

// The changed span of a paired line: common prefix and common suffix, the middle is what changed. Works on code points.
export function wordSpans(oldText: string, newText: string): { old: [string, string, string]; new: [string, string, string] } {
  const a = chars(oldText);
  const b = chars(newText);
  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) prefix++;
  let suffix = 0;
  while (suffix < a.length - prefix && suffix < b.length - prefix && a[a.length - 1 - suffix] === b[b.length - 1 - suffix]) suffix++;
  const split = (c: string[]): [string, string, string] => [
    c.slice(0, prefix).join(""),
    c.slice(prefix, c.length - suffix).join(""),
    c.slice(c.length - suffix).join(""),
  ];
  return { old: split(a), new: split(b) };
}

// The pieces of a changed line. A paired line marks its changed span with the word tint; an unpaired line is one piece.
function piecesOf(text: string, span: [string, string, string] | undefined, tint: "toolErrorBg" | "toolSuccessBg"): Seg[] {
  if (span === undefined) return [{ text, bg: tint }];
  return [
    { text: span[0], bg: tint },
    { text: span[1], bg: "searchMatchBg" },
    { text: span[2], bg: tint },
  ].filter((piece) => piece.text !== "");
}

// Cuts pieces to `width` cells. A cut line ends with a visible "…", in the tint of the last piece shown.
export function fit(parts: readonly Seg[], width: number): { segs: Seg[]; used: number } {
  if (width <= 0) return { segs: [], used: 0 };
  const total = parts.reduce((sum, part) => sum + visibleWidth(part.text), 0);
  if (total <= width) return { segs: parts.map((part) => ({ ...part })), used: total };
  const budget = width - 1;
  const out: Seg[] = [];
  let used = 0;
  for (const part of parts) {
    let piece = "";
    let stop = false;
    for (const ch of chars(part.text)) {
      const cw = visibleWidth(ch);
      if (used + cw > budget) {
        stop = true;
        break;
      }
      piece += ch;
      used += cw;
    }
    if (piece !== "") out.push({ ...part, text: piece });
    if (stop) break;
  }
  out.push({ text: "…", tone: "muted", bg: out.at(-1)?.bg });
  return { segs: out, used: used + 1 };
}

// One side, exactly `width` cells: the bar, the number, a space, the text, and the line's tint to the edge.
function cell(side: Side | undefined, numW: number, width: number): Seg[] {
  if (width <= 0) return [];
  if (side === undefined) return [{ text: " ".repeat(width) }];
  const tint = side.kind === "removed" ? "toolErrorBg" : side.kind === "added" ? "toolSuccessBg" : undefined;
  const bar: Seg = side.kind === "context" ? { text: " " } : { text: "▌", tone: side.kind === "removed" ? "toolDiffRemoved" : "toolDiffAdded" };
  const headW = numW + 2;
  const head: Seg[] = [bar, { text: String(side.no).padStart(numW), tone: "muted", bg: tint }, { text: " ", bg: tint }];
  if (width < headW) return fit(head, width).segs;
  const textW = width - headW;
  const fitted = fit(side.pieces, textW);
  const rest = textW - fitted.used;
  return [...head, ...fitted.segs, ...(rest > 0 ? [{ text: " ".repeat(rest), bg: tint }] : [])];
}

function sideRow(left: Side | undefined, right: Side | undefined, numW: number, width: number): Seg[] {
  const leftW = Math.floor((width - SEP_W) / 2);
  const rightW = width - SEP_W - leftW;
  return [...cell(left, numW, leftW), { text: SEP, tone: "dim" }, ...cell(right, numW, rightW)];
}

function hiddenSegs(view: Extract<DiffView, { type: "hidden" }>, expandHint: string): Seg[] {
  const n = view.count;
  const noun = n === 1 ? "line" : "lines";
  if (view.where === "above") return [{ text: `... ${n} ${noun} above`, tone: "muted" }];
  if (view.where === "more") return [{ text: `... ${n} more ${noun}, `, tone: "muted" }, { text: expandHint, tone: "muted" }];
  return [{ text: `... ${n} unchanged ${noun} not in the tool's diff`, tone: "muted" }];
}

function digitsOf(rows: readonly DiffRow[]): number {
  let max = 1;
  for (const row of rows) {
    if (row.type === "context") max = Math.max(max, row.oldNo, row.newNo);
    if (row.type === "change") {
      if (row.left !== undefined) max = Math.max(max, row.left.no);
      if (row.right !== undefined) max = Math.max(max, row.right.no);
    }
  }
  return String(max).length;
}

export interface LayoutOptions {
  // Cells available for the body (the caller takes off its padding).
  width: number;
  // Work mode without ctrl+o: unchanged lines are hidden, two on each side of a change.
  collapsed: boolean;
  // The hint after a collapse, for example "ctrl+o to expand".
  expandHint: string;
}

// The body rows of a diff, each exactly `width` cells (hidden-line rows are plain text).
export function layoutRows(rows: readonly DiffRow[], opts: LayoutOptions): Seg[][] {
  const numW = digitsOf(rows);
  const side = opts.width >= SIDE_BY_SIDE_COLS;
  const out: Seg[][] = [];
  const context = (no: number, text: string): Side => ({ kind: "context", no, pieces: [{ text }] });
  for (const view of viewRows(rows, opts.collapsed)) {
    if (view.type === "hidden") {
      out.push(hiddenSegs(view, opts.expandHint));
      continue;
    }
    const row = view.row;
    if (row.type === "gap") continue;
    if (row.type === "context") {
      const text = prep(row.text);
      if (side) out.push(sideRow(context(row.oldNo, text), context(row.newNo, text), numW, opts.width));
      else out.push(cell(context(row.oldNo, text), numW, opts.width));
      continue;
    }
    const spans = row.left !== undefined && row.right !== undefined ? wordSpans(prep(row.left.text), prep(row.right.text)) : undefined;
    const left = row.left === undefined ? undefined : removedSide(row.left, spans?.old);
    const right = row.right === undefined ? undefined : addedSide(row.right, spans?.new);
    if (side) {
      out.push(sideRow(left, right, numW, opts.width));
    } else {
      if (left !== undefined) out.push(cell(left, numW, opts.width));
      if (right !== undefined) out.push(cell(right, numW, opts.width));
    }
  }
  return out;
}

function removedSide(line: DiffLine, span: [string, string, string] | undefined): Side {
  return { kind: "removed", no: line.no, pieces: piecesOf(prep(line.text), span, "toolErrorBg") };
}

function addedSide(line: DiffLine, span: [string, string, string] | undefined): Side {
  return { kind: "added", no: line.no, pieces: piecesOf(prep(line.text), span, "toolSuccessBg") };
}

export interface EditDiffOptions {
  path: string;
  rows: readonly DiffRow[];
  // Clean shows the header and the counts only.
  showBody: boolean;
  collapsed: boolean;
  expandHint: string;
  // Cells before every line (the transcript padding, outputPad).
  pad: number;
  // Turns one row of segments into a terminal line (the theme is applied there).
  paint(row: readonly Seg[]): string;
}

// The edit result: a header with the path and the counts, then the body. The call row before the next block adds the blank line.
export class EditDiffView implements Component {
  private readonly options: EditDiffOptions;
  constructor(options: EditDiffOptions) {
    this.options = options;
  }
  render(width: number): string[] {
    const o = this.options;
    const pad = " ".repeat(o.pad);
    const inner = Math.max(1, width - o.pad);
    const stats = diffStats(o.rows);
    const header: Seg[] = [
      { text: o.path, tone: "toolTitle", bold: true },
      { text: "  diff ", tone: "muted" },
      { text: `+${stats.added}`, tone: "success" },
      { text: " ", tone: "muted" },
      { text: `-${stats.removed}`, tone: "error" },
    ];
    const body = o.showBody ? layoutRows(o.rows, { width: inner, collapsed: o.collapsed, expandHint: o.expandHint }) : [];
    return [`${pad}${o.paint(header)}`, ...body.map((row) => `${pad}${o.paint(row)}`)];
  }

  invalidate(): void {}
}
