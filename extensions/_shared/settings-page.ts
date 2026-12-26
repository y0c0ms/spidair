// The settings page model: rows, collection, navigation, value changes and the save to defaults. Pure except saveRow,
// which writes the user settings file (never the repo config). No Pi imports, so the tests load this file directly.
//
// Rows come from any extension through a registry. Each extension calls registerSettingRows once at load time with its
// name and a function that returns its rows. The registry is keyed by that name, so a new session replaces the entry
// and never adds a second one. It lives on globalThis because extensions load through separate module graphs. Adding a
// setting therefore never means editing the page. Pi's event bus is not used: one listener per extension crossed Node's
// default cap of 10 listeners per channel.
import { saveConfigValue, userConfigPath } from "./config.ts";

const REGISTRY = Symbol.for("spidair.settings.rows");

type RowSource = () => SettingRow[];

function registry(): Map<string, RowSource> {
  const host = globalThis as Record<symbol, unknown>;
  if (!(host[REGISTRY] instanceof Map)) host[REGISTRY] = new Map<string, RowSource>();
  return host[REGISTRY] as Map<string, RowSource>;
}

export type RowKind = "toggle" | "choice" | "number";

export interface SettingRow {
  // Unique across the page. Use the extension's name as a prefix, for example "subagents.mode".
  id: string;
  // The heading the row is listed under.
  group: string;
  label: string;
  kind: RowKind;
  // choice: the values, in cycle order.
  choices?: readonly string[];
  // number: the range and the step of left and right.
  min?: number;
  max?: number;
  step?: number;
  // One line under the highlighted row.
  help: string;
  // The current value, read live.
  value(): unknown;
  // Applies a value to the current session. The extension stores it with pi.appendEntry itself.
  set(value: unknown): void;
  // An optional warning line under the row, for example for a risky value. Undefined means no warning.
  warn?(value: unknown): string | undefined;
  // The config key that "s" writes as the default: the namespace and the key of spidair config.
  save?: { namespace: string; key: string };
}

// Registers the rows of one extension. Calling it again with the same owner replaces the earlier source.
export function registerSettingRows(owner: string, rows: RowSource): void {
  registry().set(owner, rows);
}

// Collects the rows of every registered extension. First row with an id wins.
export function collectRows(): SettingRow[] {
  const out: SettingRow[] = [];
  for (const rows of registry().values()) out.push(...rows());
  const seen = new Set<string>();
  return out.filter((row) => {
    if (seen.has(row.id)) return false;
    seen.add(row.id);
    return true;
  });
}

export function registeredOwners(): string[] {
  return [...registry().keys()];
}

// The next value of a row for a direction: toggle flips, choice cycles (wrapping), number steps and clamps.
// dir is -1 (left), 1 (right) or 0 (enter on a toggle or a choice, which move forward).
export function nextValue(row: SettingRow, current: unknown, dir: -1 | 0 | 1): unknown {
  if (row.kind === "toggle") return current !== true;
  if (row.kind === "choice") {
    const list = row.choices ?? [];
    if (list.length === 0) return current;
    const at = Math.max(0, list.indexOf(String(current)));
    const step = dir === -1 ? -1 : 1;
    return list[(at + step + list.length) % list.length];
  }
  const value = typeof current === "number" ? current : (row.min ?? 0);
  const step = row.step ?? 1;
  const next = value + (dir === -1 ? -step : step);
  return clamp(next, row.min, row.max);
}

export function clamp(value: number, min?: number, max?: number): number {
  let out = value;
  if (min !== undefined) out = Math.max(min, out);
  if (max !== undefined) out = Math.min(max, out);
  return out;
}

// A number typed in the page. Returns undefined when it is not a number in the row's range.
export function parseNumber(row: SettingRow, raw: string): number | undefined {
  const value = Number(raw.trim());
  if (raw.trim() === "" || !Number.isFinite(value)) return undefined;
  if (row.min !== undefined && value < row.min) return undefined;
  if (row.max !== undefined && value > row.max) return undefined;
  return value;
}

// The items of the page: headings, rows (in the order their group first appears), and the two actions at the end.
export type PageItem =
  | { kind: "heading"; text: string }
  | { kind: "row"; row: SettingRow }
  | { kind: "action"; id: "save-all" | "pi"; label: string; help: string };

export const ACTION_LABELS = {
  saveAll: "Save these as defaults",
  pi: "Pi settings...",
} as const;

export function buildItems(rows: readonly SettingRow[]): PageItem[] {
  const groups: string[] = [];
  for (const row of rows) if (!groups.includes(row.group)) groups.push(row.group);
  const items: PageItem[] = [];
  for (const group of groups) {
    items.push({ kind: "heading", text: group });
    for (const row of rows) if (row.group === group) items.push({ kind: "row", row });
  }
  items.push({ kind: "heading", text: "Actions" });
  items.push({ kind: "action", id: "save-all", label: ACTION_LABELS.saveAll, help: "Writes every row above that has a config key as its default." });
  items.push({ kind: "action", id: "pi", label: ACTION_LABELS.pi, help: "Opens Pi's own settings, for everything this page does not show." });
  return items;
}

export interface PageState {
  readonly items: readonly PageItem[];
  readonly cursor: number;
}

// The first selectable item (a row or an action), or 0.
export function firstSelectable(items: readonly PageItem[]): number {
  const at = items.findIndex((item) => item.kind !== "heading");
  return at < 0 ? 0 : at;
}

export function newPageState(items: readonly PageItem[]): PageState {
  return { items, cursor: firstSelectable(items) };
}

// Moves the cursor by one selectable item, skipping headings. Wraps at neither end.
export function moveCursor(state: PageState, dir: -1 | 1): PageState {
  let at = state.cursor;
  for (;;) {
    const next = at + dir;
    if (next < 0 || next >= state.items.length) return state;
    at = next;
    if (state.items[at].kind !== "heading") return { ...state, cursor: at };
  }
}

export type PageAction =
  | { kind: "change"; row: SettingRow; dir: -1 | 0 | 1 }
  | { kind: "edit"; row: SettingRow }
  | { kind: "save"; row: SettingRow }
  | { kind: "save-all" }
  | { kind: "pi" }
  | { kind: "close" };

// Maps a key to the page state and the action it causes. Keys are the raw terminal sequences pi-tui passes on.
// Up and down move, enter and space act, left and right cycle or step, s saves the row, esc closes.
export function handlePageKey(
  state: PageState,
  data: string,
  keys: { up(d: string): boolean; down(d: string): boolean; left(d: string): boolean; right(d: string): boolean; enter(d: string): boolean; escape(d: string): boolean },
): { state: PageState; action?: PageAction } {
  if (keys.escape(data)) return { state, action: { kind: "close" } };
  if (keys.up(data)) return { state: moveCursor(state, -1) };
  if (keys.down(data)) return { state: moveCursor(state, 1) };
  const item = state.items[state.cursor];
  if (item === undefined) return { state };
  if (item.kind === "action") {
    if (item.id === "save-all" && keys.enter(data)) return { state, action: { kind: "save-all" } };
    if (item.id === "pi" && keys.enter(data)) return { state, action: { kind: "pi" } };
    return { state };
  }
  if (item.kind !== "row") return { state };
  const row = item.row;
  if (data === "s" || data === "S") return { state, action: { kind: "save", row } };
  if (keys.left(data)) return { state, action: { kind: "change", row, dir: -1 } };
  if (keys.right(data)) return { state, action: { kind: "change", row, dir: 1 } };
  const space = data === " ";
  if (keys.enter(data) || space) {
    if (row.kind === "number") return { state, action: { kind: "edit", row } };
    return { state, action: { kind: "change", row, dir: 0 } };
  }
  return { state };
}

// Text of a value on the page.
export function valueText(row: SettingRow, value: unknown): string {
  if (row.kind === "toggle") return value === true ? "on" : "off";
  return String(value);
}

// The warning under a row, when its warn function returns one.
export function warningFor(row: SettingRow, value: unknown): string | undefined {
  return row.warn?.(value);
}

// Writes one row's value as the default in the user settings file, atomically. Returns the notice text.
export function saveRow(row: SettingRow, value: unknown, path = userConfigPath()): string {
  if (row.save === undefined) return `${row.label} has no config key, so it is not saved as a default`;
  saveConfigValue(row.save.namespace, row.save.key, value, path);
  return `Saved ${row.label} = ${valueText(row, value)} as the default (${row.save.namespace}.${row.save.key})`;
}

// Every row with a config key, saved with its current value. Returns one notice per row.
export function saveAllRows(rows: readonly SettingRow[], path = userConfigPath()): string[] {
  return rows.filter((row) => row.save !== undefined).map((row) => saveRow(row, row.value(), path));
}
