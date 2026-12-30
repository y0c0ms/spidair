import { test } from "node:test";
import assert from "node:assert/strict";
import { applyTodo, EMPTY, widgetRows, type TodoState } from "./list.ts";
import todo, { CLEAR_ENTRY, stateFromBranch, TODO_TOOL } from "./index.ts";

const text = (rows: ReturnType<typeof widgetRows>) => rows.map((r) => r.map((s) => s.text).join(""));

test("set, then one item in progress at a time, then done", () => {
  let s: TodoState = applyTodo(EMPTY, { action: "set", items: [{ text: "a" }, { text: "b", status: "in_progress" }, { text: "c" }] }).state;
  s = applyTodo(s, { action: "update", id: 3, status: "in_progress" }).state;
  assert.deepEqual(s.items.map((t) => t.status), ["pending", "pending", "in_progress"]);
  s = applyTodo(s, { action: "update", id: 3, status: "done" }).state;
  s = applyTodo(s, { action: "add", text: "d" }).state;
  assert.equal(s.items.at(-1)!.id, 4);
  assert.equal(applyTodo(s, { action: "update", id: 99, status: "done" }).error, "#99 not found");
});

test("widget: progress title, glyphs, collapse with a more line, all-done collapses to one line", () => {
  const s = applyTodo(EMPTY, { action: "set", items: Array.from({ length: 9 }, (_, i) => ({ text: `step ${i + 1}`, status: i < 3 ? ("done" as const) : i === 3 ? ("in_progress" as const) : undefined })) }).state;
  const rows = text(widgetRows(s, { collapsed: true, max: 4 }));
  assert.equal(rows[0], "Todo 3/9");
  assert.deepEqual(rows.slice(1, 5), ["  ✓ step 3", "  ◐ step 4", "  ○ step 5", "  ○ step 6"]);
  assert.equal(rows[5], "  … 5 more (/todo to see all)");
  assert.equal(text(widgetRows(s, { collapsed: false })).length, 10);
  const done = applyTodo(EMPTY, { action: "set", items: [{ text: "x", status: "done" }] }).state;
  assert.deepEqual(text(widgetRows(done, { collapsed: true })), ["Todo 1/1  all done"]);
  assert.deepEqual(widgetRows(EMPTY, { collapsed: true }), []);
});

test("state comes back from the session branch (restart), and a /todo clear entry empties it", () => {
  const s = applyTodo(EMPTY, { action: "set", items: [{ text: "a" }] }).state;
  const result = { type: "message", message: { role: "toolResult", toolName: TODO_TOOL, details: { state: s } } };
  assert.deepEqual(stateFromBranch([result]).items.map((t) => t.text), ["a"]);
  assert.deepEqual(stateFromBranch([result, { type: "custom", customType: CLEAR_ENTRY }]).items, []);
});

test("the tool updates the widget and returns the list", async () => {
  const tools: Record<string, { execute: Function }> = {};
  const handlers: Record<string, Function> = {};
  let widget: unknown;
  const ui = { setWidget: (_k: string, f: unknown) => (widget = f), notify() {} };
  const ctx = { hasUI: true, ui, sessionManager: { getBranch: () => [] } };
  todo({
    on: (n: string, h: Function) => (handlers[n] = h),
    registerTool: (t: { name: string; execute: Function }) => (tools[t.name] = t),
    registerCommand() {},
    registerShortcut() {},
    appendEntry() {},
  } as never);
  handlers.session_start({}, ctx);
  assert.equal(widget, undefined);
  const r = await tools.todo.execute("1", { action: "set", items: [{ text: "ship it", status: "in_progress" }] }, undefined, undefined, ctx);
  assert.match(r.content[0].text, /\[~\] #1 ship it/);
  assert.equal(typeof widget, "function");
});

test("minimal view is the title line with the expand key", () => {
  const s = applyTodo(EMPTY, { action: "set", items: [{ text: "a", status: "done" }, { text: "b" }] }).state;
  assert.deepEqual(text(widgetRows(s, { collapsed: true, minimal: true, key: "alt+t" })), ["Todo 1/2  (alt+t to expand)"]);
});
