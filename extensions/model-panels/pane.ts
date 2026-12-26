// Two-pane selector state: groups on the left, the rows of the highlighted group on the right.
// Pure: no Pi imports. Keys come from pi-tui's matchesKey, so tests can feed raw terminal sequences.
// Used by panels.ts (the overlay) for /model and /login. The overlay is boxed: an outer box with the title and hint,
// and a box around the right pane's list, so the list does not blend into the text behind the panel.
import { matchesKey, truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";

export interface Row<T = unknown> {
  label: string;
  // Text after the label, for example context size and price. Used when `columns` is not set.
  detail: string;
  // Aligned cells after the label (for example context, thinking, price). When set, the right pane draws them in
  // columns of their own widths, so each field reads apart instead of running into the next.
  columns?: readonly string[];
  // Shown under the list while this row is highlighted, for example a model's output limit and capabilities.
  footer?: string;
  // Starred: drawn with a ★ before the label. The model picker sorts starred rows first within their provider.
  favorite?: boolean;
  // One cell before the label. "●" marks the current or signed-in item, " " otherwise.
  mark: string;
  // Lower-cased text the filter matches against.
  search: string;
  value: T;
}

export interface Group<T = unknown> {
  label: string;
  mark: string;
  rows: readonly Row<T>[];
  // Lines shown in the right pane under the rows. Used alone when a group has no rows.
  help?: readonly string[];
}

export interface PaneState<T = unknown> {
  readonly groups: readonly Group<T>[];
  readonly filter: string;
  readonly pane: "left" | "right";
  readonly group: number;
  readonly row: number;
}

export type PaneAction<T = unknown> =
  | { kind: "select"; group: Group<T>; row: Row<T> }
  // Alt+S: toggles the row's favorite. The panel stays open, so the caller rebuilds the groups.
  | { kind: "favorite"; group: Group<T>; row: Row<T> }
  // Ctrl+D: sets/clears the row as the default subagent model. The panel stays open.
  | { kind: "subagentDefault"; group: Group<T>; row: Row<T> }
  // Ctrl+R: the caller refreshes the list. The panel stays open.
  | { kind: "reload" }
  | { kind: "cancel" };

export interface PaneStep<T = unknown> {
  state: PaneState<T>;
  action?: PaneAction<T>;
}

export interface VisibleGroup<T = unknown> {
  group: Group<T>;
  rows: readonly Row<T>[];
}

export function newPaneState<T>(groups: readonly Group<T>[], filter = ""): PaneState<T> {
  return { groups, filter, pane: "left", group: 0, row: 0 };
}

// A group shows when its label matches the filter or one of its rows does. When the label matches, every row shows.
export function visibleGroups<T>(state: PaneState<T>): VisibleGroup<T>[] {
  const f = state.filter.trim().toLowerCase();
  const out: VisibleGroup<T>[] = [];
  for (const group of state.groups) {
    const labelMatch = f === "" || group.label.toLowerCase().includes(f);
    const rows = labelMatch ? group.rows : group.rows.filter((r) => r.search.includes(f));
    if (labelMatch || rows.length > 0) out.push({ group, rows });
  }
  return out;
}

// The highlighted group and row, or undefined when the visible list is empty.
export function highlighted<T>(state: PaneState<T>): { group: VisibleGroup<T> | undefined; row: Row<T> | undefined } {
  const groups = visibleGroups(state);
  const group = groups[clamp(state.group, groups.length)];
  const row = group?.rows[clamp(state.row, group.rows.length)];
  return { group, row };
}

function clamp(index: number, length: number): number {
  if (length <= 0) return 0;
  return Math.min(Math.max(0, index), length - 1);
}

function isPrintable(data: string): boolean {
  return data.length > 0 && !data.startsWith("\x1b") && /^[\x20-\x7e]+$/.test(data);
}

// One key press. Returns the new state, plus an action when the panel should close.
export function handlePaneKey<T>(state: PaneState<T>, data: string): PaneStep<T> {
  if (matchesKey(data, "escape")) return { state, action: { kind: "cancel" } };
  const groups = visibleGroups(state);
  const current = highlighted(state);
  const rowCount = current.group?.rows.length ?? 0;
  if (matchesKey(data, "up")) {
    if (state.pane === "left") return { state: { ...state, group: clamp(state.group - 1, groups.length), row: 0 } };
    return { state: { ...state, row: clamp(state.row - 1, rowCount) } };
  }
  if (matchesKey(data, "down")) {
    if (state.pane === "left") return { state: { ...state, group: clamp(state.group + 1, groups.length), row: 0 } };
    return { state: { ...state, row: clamp(state.row + 1, rowCount) } };
  }
  if (matchesKey(data, "left")) return { state: { ...state, pane: "left" } };
  if (matchesKey(data, "right")) return { state: rowCount > 0 ? { ...state, pane: "right" } : state };
  if (matchesKey(data, "enter")) {
    if (state.pane === "left") return { state: rowCount > 0 ? { ...state, pane: "right" } : state };
    if (current.group && current.row) {
      return { state, action: { kind: "select", group: current.group.group, row: current.row } };
    }
    return { state };
  }
  if (matchesKey(data, "alt+s")) {
    if (current.group && current.row) {
      return { state, action: { kind: "favorite", group: current.group.group, row: current.row } };
    }
    return { state };
  }
  if (matchesKey(data, "ctrl+d")) {
    if (current.group && current.row) {
      return { state, action: { kind: "subagentDefault", group: current.group.group, row: current.row } };
    }
    return { state };
  }
  if (matchesKey(data, "ctrl+r")) return { state, action: { kind: "reload" } };
  if (matchesKey(data, "backspace")) {
    return { state: { ...state, filter: [...state.filter].slice(0, -1).join(""), group: 0, row: 0 } };
  }
  if (isPrintable(data)) {
    return { state: { ...state, filter: state.filter + data, group: 0, row: 0 } };
  }
  return { state };
}

export interface RenderOptions {
  title: string;
  hint: string;
  // Rows shown per pane before the list scrolls.
  maxRows: number;
  // Wraps the highlighted cell, for example in the accent colour. Widths are measured before it is applied.
  highlight?(text: string): string;
  // Wraps the group that owns the highlighted row while the cursor is in the right pane.
  owner?(text: string): string;
  // Wraps the box characters, for example in a visible border colour.
  border?(text: string): string;
}

// The smallest width the boxed layout is drawn at. Narrower terminals get this width and are cut by the caller.
export const MIN_PANE_COLS = 40;

// Pads or cuts a cell to exactly `cols` cells.
function cell(text: string, cols: number): string {
  const cut = visibleWidth(text) > cols ? truncateToWidth(text, cols, "…") : text;
  return cut + " ".repeat(Math.max(0, cols - visibleWidth(cut)));
}

// First index of a window of `size` rows that keeps `cursor` visible.
function windowStart(cursor: number, total: number, size: number): number {
  if (total <= size) return 0;
  return Math.max(0, Math.min(cursor - Math.floor(size / 2), total - size));
}

// Every returned line is exactly `cols` cells (at least MIN_PANE_COLS).
export function renderPanes<T>(state: PaneState<T>, width: number, options: RenderOptions): string[] {
  const cols = Math.max(MIN_PANE_COLS, Math.floor(width));
  const inner = cols - 2;
  const leftCols = Math.min(30, Math.max(14, Math.floor(inner * 0.4)));
  const rightCols = inner - leftCols - 1;
  const highlight = options.highlight ?? ((t: string) => t);
  const border = options.border ?? ((t: string) => t);
  const side = border("│");
  const groups = visibleGroups(state);
  const current = highlighted(state);
  const title = state.filter === "" ? options.title : `${options.title}  filter: ${state.filter}`;
  const rows = current.group?.rows ?? [];
  const help = current.group?.group.help ?? [];

  // Right column content: the rows, then the help lines after a blank line. The box adds its own border rows.
  const rightCursor = clamp(state.row, rows.length);
  // Column widths come from the whole group, so the columns line up as the list scrolls.
  const widths: number[] = [];
  let labelWidth = 0;
  for (const row of rows) {
    labelWidth = Math.max(labelWidth, visibleWidth(row.label));
    (row.columns ?? []).forEach((c, i) => {
      widths[i] = Math.max(widths[i] ?? 0, visibleWidth(c));
    });
  }
  const rowText = (row: Row<T>, cursor: boolean): string => {
    // The star takes the space the label used to start after, so favourites do not shift the list.
    const head = `${cursor ? "›" : " "}${row.mark}${row.favorite ? "★" : " "}${row.label}`;
    if (!row.columns) return `${head}  ${row.detail}`;
    const pad = " ".repeat(Math.max(0, labelWidth - visibleWidth(row.label)));
    const cells = row.columns.map((c, i) => c + " ".repeat(Math.max(0, (widths[i] ?? 0) - visibleWidth(c))));
    return `${head}${pad}  ${cells.join("  ")}`;
  };
  const rightItems: { text: string; active: boolean }[] = rows.map((row, i) => ({
    text: rowText(row, i === rightCursor && state.pane === "right"),
    active: i === rightCursor && state.pane === "right",
  }));
  // The highlighted row's footer is a fixed line under the box, so it stays visible while the list scrolls.
  const footerLine = rows[rightCursor]?.footer;
  if (help.length > 0) {
    if (rightItems.length > 0) rightItems.push({ text: "", active: false });
    for (const line of help) rightItems.push({ text: `  ${line}`, active: false });
  }
  const boxInner = Math.max(0, rightCols - 2);
  const bodyRows = Math.max(1, Math.min(options.maxRows, Math.max(groups.length, rightItems.length)));
  const leftStart = windowStart(clamp(state.group, groups.length), groups.length, bodyRows);
  const rightStart = windowStart(rightCursor, rightItems.length, bodyRows);

  const lines: string[] = [];
  lines.push(border(`╭${"─".repeat(inner)}╮`));
  lines.push(`${side}${cell(title, inner)}${side}`);
  lines.push(`${side}${cell(options.hint, inner)}${side}`);
  // The right box: top border, then bodyRows content rows, then the bottom border.
  lines.push(`${side}${" ".repeat(leftCols)} ${border(`╭${"─".repeat(boxInner)}╮`)}${side}`);
  for (let i = 0; i < bodyRows; i++) {
    const gi = leftStart + i;
    const group = groups[gi];
    const leftActive = group !== undefined && gi === clamp(state.group, groups.length) && state.pane === "left";
    const leftOwner = group !== undefined && gi === clamp(state.group, groups.length) && state.pane === "right";
    const leftText = group ? `${leftActive ? "›" : " "}${group.group.mark} ${group.group.label}` : "";
    const left = leftActive ? highlight(cell(leftText, leftCols)) : leftOwner && options.owner ? options.owner(cell(leftText, leftCols)) : cell(leftText, leftCols);

    const item = rightItems[rightStart + i];
    const rightText = item?.text ?? "";
    const right = item?.active ? highlight(cell(rightText, boxInner)) : cell(rightText, boxInner);
    lines.push(`${side}${left} ${border("│")}${right}${border("│")}${side}`);
  }
  lines.push(`${side}${" ".repeat(leftCols)} ${border(`╰${"─".repeat(boxInner)}╯`)}${side}`);
  lines.push(border(`╰${"─".repeat(inner)}╯`));
  if (footerLine !== undefined) lines.push(cell(`  ${footerLine}`, cols));
  if (groups.length === 0) lines[4] = `${side}${cell("no matches", inner)}${side}`;
  return lines.map((l) => (visibleWidth(l) === cols ? l : cell(l, cols)));
}
