// Pure todo-list logic: the item shape, the update rules and the rows the widget draws. index.ts wires it into Pi.
// blocked: cannot go on without something outside the agent (a decision, access, a broken dependency). Away mode
// (extensions/away) counts a list whose only open items are blocked as finished for now.
export type TodoStatus = "pending" | "in_progress" | "done" | "blocked";
export interface TodoItem {
  id: number;
  text: string;
  status: TodoStatus;
}
export interface TodoState {
  items: TodoItem[];
  nextId: number;
}

export const EMPTY: TodoState = { items: [], nextId: 1 };
export const TODO_TOOL = "todo";
export const CLEAR_ENTRY = "spidair-todo-clear";
export const STATUSES: readonly TodoStatus[] = ["pending", "in_progress", "done", "blocked"];

export interface TodoParams {
  action: "set" | "add" | "update" | "remove" | "clear" | "list";
  items?: Array<{ text: string; status?: TodoStatus }>;
  text?: string;
  id?: number;
  status?: TodoStatus;
}

export type Applied = { state: TodoState; message: string; error?: undefined } | { state: TodoState; message: string; error: string };

const fail = (state: TodoState, error: string): Applied => ({ state, message: `Error: ${error}`, error });

// Only one item is in progress at a time: starting one moves any other in-progress item back to pending.
function single(items: TodoItem[], activeId: number): TodoItem[] {
  return items.map((t) => (t.id !== activeId && t.status === "in_progress" ? { ...t, status: "pending" } : t));
}

export function applyTodo(state: TodoState, p: TodoParams): Applied {
  switch (p.action) {
    case "set": {
      if (!p.items || p.items.length === 0) return fail(state, "items required for set");
      let nextId = 1;
      const items: TodoItem[] = p.items.map((i) => ({ id: nextId++, text: i.text.trim(), status: i.status ?? "pending" }));
      const active = items.filter((t) => t.status === "in_progress");
      const fixed = active.length > 1 ? single(items, active[0].id) : items;
      return { state: { items: fixed, nextId }, message: `Set ${items.length} todos.` };
    }
    case "add": {
      const text = p.text?.trim();
      if (!text) return fail(state, "text required for add");
      const item: TodoItem = { id: state.nextId, text, status: p.status ?? "pending" };
      const items = [...state.items, item];
      return { state: { items: item.status === "in_progress" ? single(items, item.id) : items, nextId: state.nextId + 1 }, message: `Added #${item.id}.` };
    }
    case "update": {
      const found = state.items.find((t) => t.id === p.id);
      if (!found) return fail(state, `#${p.id} not found`);
      const next: TodoItem = { ...found, status: p.status ?? found.status, text: p.text?.trim() || found.text };
      let items = state.items.map((t) => (t.id === next.id ? next : t));
      if (next.status === "in_progress") items = single(items, next.id);
      return { state: { ...state, items }, message: `#${next.id} ${next.status.replace("_", " ")}.` };
    }
    case "remove": {
      if (!state.items.some((t) => t.id === p.id)) return fail(state, `#${p.id} not found`);
      return { state: { ...state, items: state.items.filter((t) => t.id !== p.id) }, message: `Removed #${p.id}.` };
    }
    case "clear":
      return { state: { ...EMPTY }, message: "Cleared the list." };
    case "list":
      return { state, message: listText(state) };
  }
}

export function listText(state: TodoState): string {
  if (state.items.length === 0) return "No todos.";
  const mark = { pending: "[ ]", in_progress: "[~]", done: "[x]", blocked: "[!]" } as const;
  return state.items.map((t) => `${mark[t.status]} #${t.id} ${t.text}`).join("\n");
}

export function counts(state: TodoState): { done: number; total: number; active?: TodoItem } {
  return {
    done: state.items.filter((t) => t.status === "done").length,
    total: state.items.length,
    active: state.items.find((t) => t.status === "in_progress"),
  };
}

export type Tone = "accent" | "success" | "dim" | "muted" | "text" | "border";
export type Seg = { text: string; tone: Tone; strike?: boolean };
export type WidgetRow = Seg[];

export const GLYPH: Record<TodoStatus, string> = { pending: "○", in_progress: "◐", done: "✓", blocked: "⊘" };

// Widget rows: a title line with progress, then the items. Collapsed shows the active item and the next pending
// ones up to `max`, plus a "+N more" line. All done collapses to the title only.
export function widgetRows(state: TodoState, opts: { collapsed: boolean; max?: number; minimal?: boolean; key?: string }): WidgetRow[] {
  const { done, total } = counts(state);
  if (total === 0) return [];
  const allDone = done === total;
  const title: WidgetRow = [
    { text: "Todo ", tone: "accent" },
    { text: `${done}/${total}`, tone: allDone ? "success" : "muted" },
  ];
  if (allDone) return [[...title, { text: "  all done", tone: "success" }]];
  // Minimal: the title line only, with the key that brings the list back.
  if (opts.minimal) return [[...title, { text: `  (${opts.key ?? "alt+t"} to expand)`, tone: "dim" }]];
  const max = opts.max ?? 6;
  let shown = state.items;
  if (opts.collapsed && shown.length > max) {
    const firstOpen = Math.max(0, shown.findIndex((t) => t.status !== "done"));
    const start = Math.max(0, Math.min(firstOpen - 1, shown.length - max));
    shown = shown.slice(start, start + max);
  }
  const rows: WidgetRow[] = [title];
  for (const t of shown) {
    const glyphTone: Tone = t.status === "done" ? "success" : t.status === "in_progress" ? "accent" : t.status === "blocked" ? "muted" : "dim";
    const textTone: Tone = t.status === "done" ? "dim" : t.status === "in_progress" ? "text" : "muted";
    rows.push([
      { text: `  ${GLYPH[t.status]} `, tone: glyphTone },
      { text: t.text, tone: textTone, strike: t.status === "done" },
    ]);
  }
  const hidden = state.items.length - shown.length;
  if (hidden > 0) rows.push([{ text: `  … ${hidden} more (/todo to see all)`, tone: "dim" }]);
  return rows;
}

// The list as it stands at the end of `entries` (a session branch): the last todo tool result, reset by a clear entry.
// Also read by compaction-guard to carry the list into compaction notes.
export function stateFromBranch(entries: readonly unknown[]): TodoState {
  let state: TodoState = { ...EMPTY };
  for (const entry of entries as Array<{ type?: string; customType?: string; message?: { role?: string; toolName?: string; details?: unknown } }>) {
    if (entry.type === "custom" && entry.customType === CLEAR_ENTRY) {
      state = { ...EMPTY };
      continue;
    }
    if (entry.type !== "message" || entry.message?.role !== "toolResult" || entry.message.toolName !== TODO_TOOL) continue;
    const d = entry.message.details as { state?: TodoState } | undefined;
    if (d?.state && Array.isArray(d.state.items)) state = d.state;
  }
  return state;
}
