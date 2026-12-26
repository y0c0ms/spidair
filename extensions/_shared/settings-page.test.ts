import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  buildItems,
  collectRows,
  registeredOwners,
  registerSettingRows,
  handlePageKey,
  moveCursor,
  newPageState,
  nextValue,
  parseNumber,
  saveAllRows,
  saveRow,
  valueText,
  type RowKind,
  type SettingRow,
} from "./settings-page.ts";

// A row whose value lives in a box, so the tests can read what set() stored.
function fakeRow(init: Partial<SettingRow> & { id: string; kind: RowKind }, start: unknown) {
  const box = { v: start };
  const row = {
    group: "G",
    label: init.id,
    help: "help",
    value: () => box.v,
    set: (v: unknown) => {
      box.v = v;
    },
    ...init,
  } as SettingRow;
  return { row, box };
}

const KEYS = {
  up: (d: string) => d === "\x1b[A",
  down: (d: string) => d === "\x1b[B",
  left: (d: string) => d === "\x1b[D",
  right: (d: string) => d === "\x1b[C",
  enter: (d: string) => d === "\r",
  escape: (d: string) => d === "\x1b",
};

test("nextValue flips a toggle, cycles a choice both ways, and steps and clamps a number", () => {
  const t = fakeRow({ id: "t", kind: "toggle" }, false).row;
  assert.equal(nextValue(t, false, 0), true);
  assert.equal(nextValue(t, true, 1), false);

  const c = fakeRow({ id: "c", kind: "choice", choices: ["a", "b", "c"] }, "a").row;
  assert.equal(nextValue(c, "c", 1), "a", "wraps forward");
  assert.equal(nextValue(c, "a", -1), "c", "wraps backward");
  assert.equal(nextValue(c, "a", 0), "b", "enter moves forward");

  const n = fakeRow({ id: "n", kind: "number", min: 1, max: 4, step: 1 }, 4).row;
  assert.equal(nextValue(n, 4, 1), 4, "clamped at the top");
  assert.equal(nextValue(n, 1, -1), 1, "clamped at the bottom");
  assert.equal(nextValue(n, 2, 0), 3, "enter steps forward");
});

test("parseNumber accepts only numbers inside the row's range", () => {
  const n = fakeRow({ id: "n", kind: "number", min: 0, max: 10 }, 1).row;
  assert.equal(parseNumber(n, " 2.5 "), 2.5);
  assert.equal(parseNumber(n, ""), undefined);
  assert.equal(parseNumber(n, "abc"), undefined);
  assert.equal(parseNumber(n, "11"), undefined);
  assert.equal(parseNumber(n, "-1"), undefined);
});

test("buildItems lists each group once under its heading, then the Actions group", () => {
  const a = fakeRow({ id: "a", group: "G1", kind: "toggle" }, false).row;
  const b = fakeRow({ id: "b", group: "G2", kind: "toggle" }, false).row;
  const c = fakeRow({ id: "c", group: "G1", kind: "toggle" }, false).row;
  const items = buildItems([a, b, c]).map((i) => (i.kind === "heading" ? `#${i.text}` : i.kind === "row" ? i.row.id : i.id));
  assert.deepEqual(items, ["#G1", "a", "c", "#G2", "b", "#Actions", "save-all", "pi"]);
});

test("the cursor skips headings and the keys act on the highlighted item", () => {
  const a = fakeRow({ id: "g.a", group: "G1", kind: "toggle" }, false).row;
  const b = fakeRow({ id: "g.b", group: "G2", kind: "number", min: 1, max: 4, step: 1 }, 2).row;
  let st = newPageState(buildItems([a, b]));
  assert.equal(st.cursor, 1, "the first row, not the heading");

  st = handlePageKey(st, "\x1b[B", KEYS).state;
  assert.equal(st.cursor, 3, "down skips the G2 heading");

  assert.deepEqual(handlePageKey(st, "\r", KEYS).action, { kind: "edit", row: b }, "enter on a number edits it");
  assert.deepEqual(handlePageKey(st, " ", KEYS).action, { kind: "edit", row: b }, "space on a number edits it");
  assert.deepEqual(handlePageKey(st, "\x1b[D", KEYS).action, { kind: "change", row: b, dir: -1 });
  assert.deepEqual(handlePageKey(st, "s", KEYS).action, { kind: "save", row: b });
  assert.deepEqual(handlePageKey(st, "\x1b", KEYS).action, { kind: "close" }, "esc closes from anywhere");

  st = handlePageKey(st, "\x1b[B", KEYS).state;
  assert.equal(st.cursor, 5, "down skips the Actions heading to save-all");
  assert.deepEqual(handlePageKey(st, "\r", KEYS).action, { kind: "save-all" });
  st = handlePageKey(st, "\x1b[B", KEYS).state;
  assert.equal(st.cursor, 6, "then the Pi settings action");
  assert.deepEqual(handlePageKey(st, "\r", KEYS).action, { kind: "pi" });
  assert.equal(moveCursor(st, 1).cursor, 6, "the cursor stops at the last item");
});

test("collectRows gathers every registered row and keeps the first row with an id", () => {
  const first = fakeRow({ id: "x.one", kind: "toggle", label: "first" }, false).row;
  const again = fakeRow({ id: "x.one", kind: "toggle", label: "second" }, false).row;
  const other = fakeRow({ id: "y.two", kind: "toggle" }, false).row;
  registerSettingRows("test-owner-a", () => [first, again]);
  registerSettingRows("test-owner-b", () => [other]);
  const rows = collectRows();
  assert.deepEqual(rows.map((r) => r.id), ["x.one", "y.two"]);
  assert.equal(rows[0]?.label, "first");
});

test("registering an owner again replaces its rows, so a second session start adds no row", () => {
  const before = registeredOwners().length;
  for (let session = 0; session < 2; session++) {
    registerSettingRows("test-owner-c", () => [fakeRow({ id: "z.one", kind: "toggle" }, false).row]);
  }
  assert.equal(registeredOwners().length, before + 1);
  assert.equal(collectRows().filter((r) => r.id === "z.one").length, 1);
});

test("saveRow writes the value under its namespace and keeps the other keys of the file", () => {
  const dir = mkdtempSync(join(tmpdir(), "settings-page-"));
  const file = join(dir, "config.json");
  writeFileSync(file, JSON.stringify({ other: { keep: true } }));
  const row = fakeRow({ id: "subagents.mode", label: "Mode", kind: "choice", choices: ["flat", "lead"], save: { namespace: "subagents", key: "mode" } }, "flat").row;
  const note = saveRow(row, "lead", file);
  assert.equal(note, "Saved Mode = lead as the default (subagents.mode)");
  const saved = JSON.parse(readFileSync(file, "utf8"));
  assert.equal(saved.subagents.mode, "lead");
  assert.deepEqual(saved.other, { keep: true });
});

test("saveRow refuses a row with no config key, and writes nothing", () => {
  const row = fakeRow({ id: "view.x", label: "Local", kind: "toggle" }, false).row;
  assert.equal(saveRow(row, true, join(tmpdir(), "never-written.json")), "Local has no config key, so it is not saved as a default");
});

test("saveAllRows saves only the rows with a config key, each with its current value", () => {
  const dir = mkdtempSync(join(tmpdir(), "settings-page-all-"));
  const file = join(dir, "config.json");
  writeFileSync(file, "{}");
  const saved = fakeRow({ id: "a", label: "A", kind: "toggle", save: { namespace: "ns", key: "a" } }, true).row;
  const plain = fakeRow({ id: "b", label: "B", kind: "toggle" }, false).row;
  const notes = saveAllRows([saved, plain], file);
  assert.equal(notes.length, 1);
  assert.equal(JSON.parse(readFileSync(file, "utf8")).ns.a, true);
});

test("valueText shows toggles as on or off and other values as text", () => {
  const t = fakeRow({ id: "t", kind: "toggle" }, true).row;
  assert.equal(valueText(t, true), "on");
  assert.equal(valueText(t, false), "off");
  const n = fakeRow({ id: "n", kind: "number" }, 1.5).row;
  assert.equal(valueText(n, 1.5), "1.5");
});

test("saveRow and saveAllRows default to the user settings file, never the repo config", () => {
  const dir = mkdtempSync(join(tmpdir(), "settings-page-default-"));
  const repo = join(dir, "repo.json");
  const user = join(dir, "user-settings.json");
  const repoText = JSON.stringify({ ns: { a: false } }, null, 2) + "\n";
  writeFileSync(repo, repoText);
  const prevConfig = process.env.SPIDAIR_CONFIG;
  const prevUser = process.env.SPIDAIR_USER_SETTINGS;
  process.env.SPIDAIR_CONFIG = repo;
  process.env.SPIDAIR_USER_SETTINGS = user;
  try {
    const row = fakeRow({ id: "ns.a", label: "A", kind: "toggle", save: { namespace: "ns", key: "a" } }, false).row;
    saveRow(row, true);
    assert.equal(readFileSync(repo, "utf8"), repoText, "repo config untouched by saveRow");
    assert.equal(JSON.parse(readFileSync(user, "utf8")).ns.a, true);
    saveAllRows([row], undefined);
    assert.equal(readFileSync(repo, "utf8"), repoText, "repo config untouched by saveAllRows");
  } finally {
    if (prevConfig === undefined) delete process.env.SPIDAIR_CONFIG;
    else process.env.SPIDAIR_CONFIG = prevConfig;
    if (prevUser === undefined) delete process.env.SPIDAIR_USER_SETTINGS;
    else process.env.SPIDAIR_USER_SETTINGS = prevUser;
  }
});
