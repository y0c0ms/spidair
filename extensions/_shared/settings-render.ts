// Renders the settings page as lines: a boxed list of headings and rows, the help line under the highlighted item and
// its warning, if any. Pure: colour comes in as functions, so the tests check the plain text. Every line is exactly
// `width` cells (at least 40).
import { truncateToWidth, visibleWidth } from "@earendil-works/pi-tui";
import { valueText, warningFor, type PageItem, type PageState } from "./settings-page.ts";

export interface SettingsRenderOptions {
  title: string;
  maxRows: number;
  highlight(text: string): string;
  border(text: string): string;
  dim(text: string): string;
  warn(text: string): string;
}

export const SETTINGS_HINT = "↑↓ move · enter/space change · ←→ cycle or step · s save default · esc close";
export const MIN_SETTINGS_COLS = 40;

function cell(text: string, cols: number): string {
  const cut = visibleWidth(text) > cols ? truncateToWidth(text, cols, "…") : text;
  return cut + " ".repeat(Math.max(0, cols - visibleWidth(cut)));
}

function windowStart(cursor: number, total: number, size: number): number {
  if (total <= size) return 0;
  return Math.max(0, Math.min(cursor - Math.floor(size / 2), total - size));
}

// One line of text for an item, without the cursor mark.
function itemText(item: PageItem): string {
  if (item.kind === "heading") return `── ${item.text} `;
  if (item.kind === "action") return `  ${item.label}`;
  const value = valueText(item.row, item.row.value());
  return `  ${item.row.label.padEnd(26)} ${value}`;
}

// The help and warning lines for the highlighted item.
export function helpFor(item: PageItem | undefined): { help: string; warning?: string } {
  if (item === undefined || item.kind === "heading") return { help: "" };
  if (item.kind === "action") return { help: item.help };
  return { help: item.row.help, warning: warningFor(item.row, item.row.value()) };
}

export function renderSettingsLines(state: PageState, width: number, opts: SettingsRenderOptions): string[] {
  const cols = Math.max(MIN_SETTINGS_COLS, Math.floor(width));
  const inner = cols - 2;
  const side = opts.border("│");
  const items = state.items;
  const body = items.map((item, i) => {
    const text = itemText(item);
    if (i === state.cursor && item.kind !== "heading") return { text: `› ${text.slice(2)}`, active: true, heading: false };
    return { text: `  ${text.slice(2)}`, active: false, heading: item.kind === "heading" };
  });
  const start = windowStart(state.cursor, body.length, opts.maxRows);
  const shown = body.slice(start, start + opts.maxRows);
  const current = helpFor(items[state.cursor]);

  const lines: string[] = [];
  lines.push(opts.border(`╭${"─".repeat(inner)}╮`));
  lines.push(`${side}${cell(opts.title, inner)}${side}`);
  lines.push(`${side}${opts.dim(cell(SETTINGS_HINT, inner))}${side}`);
  for (const row of shown) {
    const padded = cell(row.text, inner);
    if (row.active) lines.push(`${side}${opts.highlight(padded)}${side}`);
    else if (row.heading) lines.push(`${side}${opts.dim(padded)}${side}`);
    else lines.push(`${side}${padded}${side}`);
  }
  lines.push(`${side}${opts.dim(cell(current.help, inner))}${side}`);
  if (current.warning !== undefined) lines.push(`${side}${opts.warn(cell(current.warning, inner))}${side}`);
  lines.push(opts.border(`╰${"─".repeat(inner)}╯`));
  return lines.map((l) => (visibleWidth(l) === cols ? l : cell(l, cols)));
}
