import { test } from "node:test";
import assert from "node:assert/strict";
import { visibleWidth } from "@earendil-works/pi-tui";
import { handlePaneKey, highlighted, newPaneState, renderPanes, visibleGroups, type Group, type PaneAction, type PaneState } from "./pane.ts";

// Raw terminal sequences, as pi-tui receives them.
const UP = "\x1b[A";
const DOWN = "\x1b[B";
const RIGHT = "\x1b[C";
const LEFT = "\x1b[D";
const ENTER = "\r";
const ESC = "\x1b";
const BACKSPACE = "\x7f";

const row = (label: string, detail: string, mark = " ") => ({ label, detail, mark, search: `${label} ${detail}`.toLowerCase(), value: label });
const groups = (): Group<string>[] => [
  { label: "Anthropic", mark: "●", rows: [row("claude-opus", "1M ctx"), row("claude-sonnet", "200k ctx")] },
  { label: "OpenAI", mark: "○", rows: [row("gpt-5", "400k ctx"), row("o3", "200k ctx")] },
  { label: "Ollama", mark: "●", rows: [row("llama-3", "8k ctx")] },
];

// Runs a list of key presses and returns the final state, plus the first action if any.
function press(start: PaneState<string>, keys: string[]) {
  let state = start;
  let action: PaneAction<string> | undefined;
  for (const key of keys) {
    const next = handlePaneKey(state, key);
    state = next.state;
    if (next.action && action === undefined) action = next.action;
  }
  return { state, action };
}

test("the left pane starts on the first group, the right pane shows its rows", () => {
  const s = newPaneState(groups());
  const h = highlighted(s);
  assert.equal(h.group?.group.label, "Anthropic");
  assert.equal(h.row?.label, "claude-opus");
});

test("down and up move within the left pane and reset the row", () => {
  const { state } = press(newPaneState(groups()), [DOWN, DOWN]);
  assert.equal(state.group, 2);
  assert.equal(highlighted(state).group?.group.label, "Ollama");
  const back = press(state, [UP]);
  assert.equal(highlighted(back.state).group?.group.label, "OpenAI");
});

test("the cursor clamps at the ends of the list", () => {
  const top = press(newPaneState(groups()), [UP, UP]);
  assert.equal(top.state.group, 0);
  const bottom = press(newPaneState(groups()), [DOWN, DOWN, DOWN, DOWN, DOWN]);
  assert.equal(bottom.state.group, 2);
});

test("right and enter move to the right pane; left goes back", () => {
  const right = press(newPaneState(groups()), [RIGHT]);
  assert.equal(right.state.pane, "right");
  const enter = press(newPaneState(groups()), [ENTER]);
  assert.equal(enter.state.pane, "right");
  assert.equal(enter.action, undefined, "enter on the left pane does not select");
  const back = press(right.state, [LEFT]);
  assert.equal(back.state.pane, "left");
});

test("down in the right pane moves through the rows of the highlighted provider", () => {
  const { state } = press(newPaneState(groups()), [RIGHT, DOWN]);
  assert.equal(highlighted(state).row?.label, "claude-sonnet");
});

test("enter in the right pane selects the highlighted row", () => {
  const { action } = press(newPaneState(groups()), [RIGHT, DOWN, ENTER]);
  assert.equal(action?.kind, "select");
  if (action?.kind === "select") {
    assert.equal(action.row.label, "claude-sonnet");
    assert.equal(action.group.label, "Anthropic");
  }
});

test("escape cancels from either pane", () => {
  assert.deepEqual(press(newPaneState(groups()), [ESC]).action, { kind: "cancel" });
  assert.deepEqual(press(newPaneState(groups()), [RIGHT, ESC]).action, { kind: "cancel" });
});

test("typing filters both panes; a provider whose label matches keeps all its rows", () => {
  const { state } = press(newPaneState(groups()), ["g", "p", "t"]);
  assert.equal(state.filter, "gpt");
  const visible = visibleGroups(state);
  assert.deepEqual(visible.map((v) => v.group.label), ["OpenAI"]);
  assert.deepEqual(visible[0].rows.map((r) => r.label), ["gpt-5"]);

  const byLabel = visibleGroups(press(newPaneState(groups()), ["o", "p", "e", "n"]).state);
  assert.deepEqual(byLabel.map((v) => v.group.label), ["OpenAI"]);
  assert.deepEqual(byLabel[0].rows.map((r) => r.label), ["gpt-5", "o3"]);
});

test("backspace removes the last filter character and resets the cursor", () => {
  const { state } = press(newPaneState(groups()), [DOWN, "x", BACKSPACE]);
  assert.equal(state.filter, "");
  assert.equal(state.group, 0);
});

test("a filter with no match shows no groups, and enter selects nothing", () => {
  const { state, action } = press(newPaneState(groups()), ["z", "z", "z", RIGHT, ENTER]);
  assert.equal(visibleGroups(state).length, 0);
  assert.equal(highlighted(state).row, undefined);
  assert.equal(action, undefined);
});

test("right does nothing when the highlighted group has no rows", () => {
  const empty: Group<string>[] = [{ label: "Lonely", mark: "○", rows: [] }];
  assert.equal(press(newPaneState(empty), [RIGHT]).state.pane, "left");
});

test("help lines show in the right pane under the rows, and alone when there are no rows", () => {
  const withHelp: Group<string>[] = [
    { label: "Sign in", mark: "○", rows: [row("Sign in with your account", "")], help: ["Pi runs its flow.", "Stored in auth.json."] },
    { label: "+ Add another provider", mark: " ", rows: [], help: ["Edit config/login-providers.json"] },
  ];
  const first = renderPanes(newPaneState(withHelp), 90, { title: "Log in", hint: "h", maxRows: 8 });
  assert.ok(first[4].includes("Sign in with your account"), first[4]);
  assert.ok(first.some((l) => l.includes("Pi runs its flow.")), first.join("\n"));
  const add = renderPanes(press(newPaneState(withHelp), [DOWN]).state, 90, { title: "Log in", hint: "h", maxRows: 8 });
  assert.ok(add.some((l) => l.includes("Edit config/login-providers.json")), add.join("\n"));
});

test("every rendered line is exactly the width, at several widths and with many rows", () => {
  const many: Group<string>[] = [
    { label: "Provider with a rather long display name", mark: "●", rows: Array.from({ length: 30 }, (_, i) => row(`model-${i}`, "1M ctx · thinking · $3/$15 per 1M")) },
  ];
  for (const width of [40, 60, 80, 120, 200]) {
    for (const state of [newPaneState(groups()), newPaneState(many), press(newPaneState(many), [RIGHT, DOWN, DOWN]).state]) {
      const lines = renderPanes(state, width, { title: "Models", hint: "↑↓ move", maxRows: 8 });
      assert.ok(lines.length >= 3);
      for (const line of lines) assert.equal(visibleWidth(line), width, `${width}: ${JSON.stringify(line)}`);
    }
  }
});

test("render shows the highlighted cursor in the active pane and the filter in the title", () => {
  const lines = renderPanes(press(newPaneState(groups()), ["g", "p", "t"]).state, 80, { title: "Models", hint: "h", maxRows: 8 });
  assert.ok(lines[1].includes("filter: gpt"), lines[1]);
  assert.ok(lines[4].includes("›"), lines[4]);
  assert.ok(lines[4].includes("OpenAI"));
});

test("the list scrolls so the highlighted row stays visible", () => {
  const many: Group<string>[] = [{ label: "Big", mark: "●", rows: Array.from({ length: 30 }, (_, i) => row(`m${i}`, "")) }];
  const { state } = press(newPaneState(many), [RIGHT, ...Array.from({ length: 20 }, () => DOWN)]);
  const lines = renderPanes(state, 80, { title: "t", hint: "h", maxRows: 8 });
  assert.ok(lines.some((l) => l.includes("m20")), lines.join("\n"));
});

test("no matches renders a clear line, every line still exact", () => {
  const lines = renderPanes(press(newPaneState(groups()), ["q", "q", "q"]).state, 60, { title: "t", hint: "h", maxRows: 8 });
  assert.ok(lines.some((l) => l.includes("no matches")));
  for (const line of lines) assert.equal(visibleWidth(line), 60);
});

test("aligned columns: each column starts at the same position on every row of the group", () => {
  const rows = [
    { label: "claude-opus-5-5", detail: "", columns: ["1M ctx", "thinking", "$5/$25 per 1M"], mark: " ", search: "a", value: "a" },
    { label: "gpt-6", detail: "", columns: ["200k ctx", "no thinking", "price unknown"], mark: " ", search: "b", value: "b" },
  ];
  const lines = renderPanes(newPaneState([{ label: "P", mark: "●", rows }]), 110, { title: "Models", hint: "h", maxRows: 8 });
  const first = lines.find((l) => l.includes("claude-opus-5-5"))!;
  const second = lines.find((l) => l.includes("gpt-6"))!;
  assert.equal(first.indexOf("thinking"), second.indexOf("no thinking"), `${first}\n${second}`);
  assert.equal(first.indexOf("$5/$25"), second.indexOf("price unknown"), `${first}\n${second}`);
});

test("footer: the highlighted row's footer shows under the list, and a different row's footer does not", () => {
  const rows = [
    { label: "a", detail: "", columns: ["1M ctx"], footer: "FOOTER-A", mark: " ", search: "a", value: "a" },
    { label: "b", detail: "", columns: ["2M ctx"], footer: "FOOTER-B", mark: " ", search: "b", value: "b" },
  ];
  const state = newPaneState([{ label: "P", mark: "●", rows }]);
  const onA = renderPanes(press(state, [RIGHT]).state, 100, { title: "Models", hint: "h", maxRows: 8 }).join("\n");
  assert.ok(onA.includes("FOOTER-A"), onA);
  assert.ok(!onA.includes("FOOTER-B"), onA);
  const onB = renderPanes(press(state, [RIGHT, DOWN]).state, 100, { title: "Models", hint: "h", maxRows: 8 }).join("\n");
  assert.ok(onB.includes("FOOTER-B"), onB);
  assert.ok(!onB.includes("FOOTER-A"), onB);
});

test("rows without columns keep the detail text they had before", () => {
  const lines = renderPanes(newPaneState(groups()), 90, { title: "Models", hint: "h", maxRows: 8 });
  assert.ok(lines.some((l) => l.includes("claude-opus  1M ctx")), lines.join("\n"));
});

test("alt+s on a row asks for a favourite toggle and keeps the panel open", () => {
  const rows = [{ label: "a", detail: "", mark: " ", search: "a", value: "a" }];
  const step = press(newPaneState([{ label: "P", mark: "●", rows }]), ["\x1bs"]);
  assert.equal(step.action?.kind, "favorite");
  assert.equal(step.action && step.action.kind === "favorite" ? step.action.row.label : "", "a");
  assert.equal(step.state.pane, "left", "the panel did not change pane or close");
});

test("the favourite star sits before the label and does not shift it", () => {
  const plain = { label: "model-x", detail: "", columns: ["1M ctx"], mark: " ", search: "m", value: "m" };
  const starred = { ...plain, favorite: true, search: "s", value: "s" };
  const lines = renderPanes(newPaneState([{ label: "P", mark: "●", rows: [plain, starred] }]), 100, { title: "Models", hint: "h", maxRows: 8 });
  const a = lines.find((l) => l.includes("model-x") && !l.includes("★"))!;
  const b = lines.find((l) => l.includes("★"))!;
  assert.equal(a.indexOf("model-x"), b.indexOf("model-x"), `${a}\n${b}`);
});
