// Pi's edit diff (EditToolDetails.diff, built by core/tools/edit-diff.js) as rows for the view. Pi writes "+N text",
// "-N text" and " N text" lines with absolute line numbers (N is the old number on context lines), and leaves out
// unchanged lines it does not show, with a "..." marker. The left-out lines are rebuilt as gaps from the numbers, so
// the hidden count is exact. Pure: no theme, no terminal. diff-view.ts draws the rows.

export const CONTEXT_LINES = 2;

export type DiffKind = "context" | "removed" | "added";

export interface DiffLine {
  kind: DiffKind;
  // Old number for removed lines, new number for added lines.
  no: number;
  text: string;
}

export type DiffRow =
  | { type: "context"; oldNo: number; newNo: number; text: string }
  | { type: "change"; left?: DiffLine; right?: DiffLine }
  | { type: "gap"; count: number };

export interface DiffStats {
  added: number;
  removed: number;
}

// The view of a row: a row, or a run of hidden lines. "above" leads the diff, "more" follows a shown row, and
// "unchanged" is a gap Pi itself left out (shown only when nothing is collapsed).
export type DiffView = { type: "row"; row: DiffRow } | { type: "hidden"; count: number; where: "above" | "more" | "unchanged" };

// One line of Pi's display diff. The number is the one Pi wrote. A marker line with no number is ignored.
const LINE = /^([+ -])\s*(\d+) (.*)$/;

type Flat = { type: "gap"; count: number } | { type: DiffKind; no: number; newNo: number; text: string };

// Flat lines with their gaps. The counters follow the old and new numbering, so a skipped run of unchanged lines
// becomes one gap with its exact count.
function flatten(diff: string): Flat[] {
  const out: Flat[] = [];
  let oldNext = 1;
  let newNext = 1;
  const skip = (count: number) => {
    if (count <= 0) return;
    out.push({ type: "gap", count });
    oldNext += count;
    newNext += count;
  };
  for (const raw of diff.split("\n")) {
    const m = LINE.exec(raw);
    if (m === null) continue;
    const n = Number(m[2]);
    const text = m[3] ?? "";
    if (m[1] === "-") {
      skip(n - oldNext);
      out.push({ type: "removed", no: n, newNo: newNext, text });
      oldNext = n + 1;
    } else if (m[1] === "+") {
      skip(n - newNext);
      out.push({ type: "added", no: n, newNo: n, text });
      newNext = n + 1;
    } else {
      skip(n - oldNext);
      out.push({ type: "context", no: n, newNo: newNext, text });
      oldNext = n + 1;
      newNext += 1;
    }
  }
  return out;
}

// Rows of a display diff. A removed run and the added run after it are paired line by line, so each pair is one
// row (the side-by-side view needs that, and the unified view lists the pair's two lines in turn).
export function parseDisplayDiff(diff: string): DiffRow[] {
  const flat = flatten(diff);
  const rows: DiffRow[] = [];
  let i = 0;
  while (i < flat.length) {
    const item = flat[i];
    if (item.type === "gap") {
      rows.push({ type: "gap", count: item.count });
      i++;
    } else if (item.type === "context") {
      rows.push({ type: "context", oldNo: item.no, newNo: item.newNo, text: item.text });
      i++;
    } else {
      const removed: DiffLine[] = [];
      const added: DiffLine[] = [];
      while (i < flat.length && flat[i].type === "removed") {
        const f = flat[i];
        removed.push({ kind: "removed", no: f.no, text: f.text });
        i++;
      }
      while (i < flat.length && flat[i].type === "added") {
        const f = flat[i];
        added.push({ kind: "added", no: f.no, text: f.text });
        i++;
      }
      const count = Math.max(removed.length, added.length);
      for (let k = 0; k < count; k++) rows.push({ type: "change", left: removed[k], right: added[k] });
    }
  }
  return rows;
}

// The counts for the header: changed lines on each side.
export function diffStats(rows: readonly DiffRow[]): DiffStats {
  let added = 0;
  let removed = 0;
  for (const row of rows) {
    if (row.type !== "change") continue;
    if (row.left !== undefined) removed++;
    if (row.right !== undefined) added++;
  }
  return { added, removed };
}

// The rows to show. Collapsed keeps CONTEXT_LINES unchanged rows on each side of a change and hides the rest in runs.
// Not collapsed shows every row, and Pi's own gaps as "unchanged" runs.
export function viewRows(rows: readonly DiffRow[], collapsed: boolean): DiffView[] {
  if (!collapsed) {
    return rows.map((row): DiffView => (row.type === "gap" ? { type: "hidden", count: row.count, where: "unchanged" } : { type: "row", row }));
  }
  const n = rows.length;
  // Distance in rows to the nearest change, forward and back.
  const dist = rows.map((row) => (row.type === "change" ? 0 : Number.POSITIVE_INFINITY));
  for (let i = 1; i < n; i++) dist[i] = Math.min(dist[i], dist[i - 1] + 1);
  for (let i = n - 2; i >= 0; i--) dist[i] = Math.min(dist[i], dist[i + 1] + 1);

  const out: DiffView[] = [];
  let hidden = 0;
  let shown = false;
  const flush = () => {
    if (hidden > 0) out.push({ type: "hidden", count: hidden, where: shown ? "more" : "above" });
    hidden = 0;
  };
  rows.forEach((row, i) => {
    if (row.type === "gap") {
      hidden += row.count;
      return;
    }
    const visible = row.type === "change" || dist[i] <= CONTEXT_LINES;
    if (visible) {
      flush();
      shown = true;
      out.push({ type: "row", row });
    } else {
      hidden += 1;
    }
  });
  flush();
  return out;
}
