import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { strWidth, typeLayout, welcomeLayout, WIDE_COLS, type WelcomeData } from "./welcome.ts";
import { HEAD_BYTES, readRecentSessions, readSessionSummary, readWelcomeUsage } from "./welcome-data.ts";
import type { Line } from "./format.ts";

const NOW = Date.parse("2026-11-25T18:00:00Z");
const info = { version: "1.6.0", model: "claude-opus-5-5", extensions: 40, contextFiles: 1 };
const plain = (l: Line) => l.map((s) => s.text).join("");
const lines = (ls: Line[]) => ls.map(plain);

const data: WelcomeData = {
  sessions: [
    { path: "/s/a.jsonl", title: "waveterm configuration options", named: true, model: "claude-opus-5-5", mtimeMs: NOW - 60_000 },
    { path: "/s/b.jsonl", title: "hi", named: false, model: "inkling-2-mini", mtimeMs: NOW - 86_400_000 },
  ],
  todo: {
    done: 11,
    total: 18,
    open: [
      { text: "Welcome B: recent sessions", status: "in_progress" },
      ...Array.from({ length: 6 }, (_, i) => ({ text: `item ${i + 2}`, status: "pending" as const })),
    ],
  },
  usage: {
    fetchedAt: NOW - 23 * 60_000,
    providers: [
      {
        label: "Anthropic",
        slots: [{ pct: 59, resetsAt: new Date(NOW + 5 * 60_000).toISOString() }, { pct: 8, resetsAt: new Date(NOW + 6 * 86_400_000 + 3_600_000).toISOString() }, undefined],
      },
      {
        label: "OpenCode Go",
        slots: [{ pct: 0 }, { pct: 0 }, { pct: 100, resetsAt: new Date(NOW + 6 * 86_400_000).toISOString(), limited: true }],
      },
    ],
  },
};

const SIDE_COL = { 120: 39, 80: 38 } as const;

test("120 cols: header next to the spider, then Resume | Todo | Usage in three columns", () => {
  const lay = welcomeLayout(120, info, data, NOW);
  assert.equal(lay.gap, 4);
  assert.equal(lay.below.length, 0);
  const side = lines(lay.side);
  assert.equal(side[0], "");
  assert.equal(side[1], "s p i d a i r");
  assert.ok(side[3].includes("claude-opus-5-5"));
  assert.ok(side[4].includes("40 extensions"));
  assert.ok(side[6].includes("/hotkeys"));
  const rule = side[8];
  assert.ok(/─ Resume ─+ {2}─ Todo {2}11\/18 done ─+ {2}─ Usage {2}cached 23m ─+/.test(rule), rule);
  assert.ok(side[9].startsWith("alt+1 waveterm configura"));
  assert.ok(side[9].includes("◐ Welcome B"));
  assert.ok(side[9].includes("Anthropic"));
  assert.ok(side[10].includes("1m · claude-opus"));
  assert.ok(side[10].includes(" 59% 5m"));
  assert.ok(side[11].startsWith("alt+2 hi"));
  // 7 open items in 6 rows: 5 shown, then the count of the rest.
  assert.ok(side[14].includes("… 2 more · /todo"), side[14]);
  assert.ok(side.some((l) => l.includes("mo") && l.includes("100% 6d")));
  for (const l of lay.side) assert.ok(SIDE_COL[120] + strWidth(plain(l)) <= 120, plain(l));
  // The rate-limited window is red.
  const mo = lay.side.find((l) => plain(l).includes("100%"))!;
  assert.ok(mo.some((s) => s.text.includes("█") && s.color === "error"));
});

test("80 cols: header and usage next to the spider, Resume | Todo below it", () => {
  const lay = welcomeLayout(80, info, data, NOW);
  assert.equal(lay.gap, 3);
  const side = lines(lay.side);
  assert.equal(side[0], "s p i d a i r");
  assert.ok(side[7].startsWith("─ Usage  cached 23m"));
  assert.ok(side.some((l) => l.includes("100% rate-limited")));
  assert.ok(side.some((l) => l.includes("59% 5m")));
  assert.ok(side.some((l) => l.includes("8% 6d 1h")), side.join("\n"));
  for (const l of lay.side) assert.ok(SIDE_COL[80] + strWidth(plain(l)) <= 80, plain(l));
  const below = lines(lay.below);
  assert.ok(/^ ─ Resume ─+ {3}─ Todo {2}11\/18 done ─+$/.test(below[0]), below[0]);
  assert.ok(below[1].startsWith(" alt+1 waveterm configuration options"));
  assert.ok(below[1].includes("◐ Welcome B: recent sessions"));
  for (const l of below) assert.ok(strWidth(l) <= 80, l);
});

test("a window that reset since the cache was written says so, in full at both widths", () => {
  const past: WelcomeData = { usage: { fetchedAt: NOW - 3_600_000, providers: [{ label: "A", slots: [{ pct: 59, resetsAt: new Date(NOW - 60_000).toISOString() }, undefined, undefined] }] } };
  for (const w of [110, 120, 80]) {
    const lay = welcomeLayout(w, info, past, NOW);
    assert.ok(lines(lay.side).some((l) => l.endsWith("59% reset")), `${w}: ${lines(lay.side).join("\n")}`);
  }
});

test("the wide layout starts at WIDE_COLS", () => {
  assert.equal(welcomeLayout(WIDE_COLS, info, data, NOW).below.length, 0);
  assert.ok(welcomeLayout(WIDE_COLS - 1, info, data, NOW).below.length > 0);
});

test("loading data: header only; empty data: placeholders", () => {
  const loading = welcomeLayout(120, info, {}, NOW);
  assert.equal(lines(loading.side).join("\n"), lines(welcomeLayout(120, info, {}, NOW).side).join("\n"));
  assert.equal(loading.side.length, 7, "blank row + 6 header rows");
  assert.equal(welcomeLayout(80, info, {}, NOW).below.length, 0);

  const empty: WelcomeData = { sessions: [], todo: null, usage: { providers: [] } };
  for (const w of [120, 80]) {
    const all = [...lines(welcomeLayout(w, info, empty, NOW).side), ...lines(welcomeLayout(w, info, empty, NOW).below)].join("\n");
    // At 120 the Usage header is cut with an ellipsis after "no cache".
    for (const s of ["no earlier sessions", "none open", "no provider connected", "no cache"]) assert.ok(all.includes(s), `${w}: ${s}`);
    assert.ok(!all.includes("alt+1"));
  }
});

test("long and multi-line titles are cut to one row with an ellipsis", () => {
  const long: WelcomeData = {
    ...data,
    sessions: [{ path: "/x", title: "a very long first message\nthat goes on and on ".repeat(5), named: false, model: "some-really-long-model-name-v2", mtimeMs: NOW }],
    todo: { done: 0, total: 1, open: [{ text: "x".repeat(200), status: "pending" }] },
  };
  for (const w of [120, 80, 60]) {
    const lay = welcomeLayout(w, info, long, NOW);
    const col = lay.below.length > 0 ? 0 : SIDE_COL[120];
    for (const l of lay.below) assert.ok(strWidth(plain(l)) <= w, `${w}: ${plain(l)}`);
    for (const l of lay.side) assert.ok(col + strWidth(plain(l)) <= w + 40, plain(l));
    const all = [...lines(lay.side), ...lines(lay.below)];
    const row = all.find((l) => l.includes("alt+1"))!;
    assert.ok(row.includes("…") && !row.includes("\n"), row);
  }
  // Wide characters count two cells.
  const cjk = welcomeLayout(120, info, { ...long, sessions: [{ ...long.sessions![0], title: "世界".repeat(30) }] }, NOW);
  for (const l of cjk.side) assert.ok(SIDE_COL[120] + strWidth(plain(l)) <= 120, plain(l));
});

// A column header is its own bold segment; the text after it must start with a space, never with the text of the
// next field ("─ Usageno cache · /us…" was the bug at 110 columns).
test("no column header runs into the text after it, at 56 to 160 columns", () => {
  const headers = ["Resume", "Todo", "Usage"];
  // With a usage cache, and without one ("no cache · /usage" is the longest header text).
  const noCache: WelcomeData = { ...data, usage: { providers: data.usage!.providers } };
  for (const d of [data, noCache]) {
    for (const w of [56, 80, 110, 120, 160]) {
      const lay = welcomeLayout(w, info, d, NOW);
      let found = 0;
      for (const row of [...lay.side, ...lay.below]) {
        row.forEach((seg, i) => {
          if (!seg.bold || !headers.includes(seg.text)) return;
          found++;
          const after = row
            .slice(i + 1)
            .map((s) => s.text)
            .join("");
          assert.ok(after === "" || after.startsWith(" "), `${w}: ${plain(row)}`);
        });
      }
      assert.ok(found >= 2, `${w}: ${found} headers`);
    }
  }
});

test("the typing effect hides rows until their turn and leaves the layout complete afterwards", () => {
  const lay = welcomeLayout(120, info, data, NOW);
  assert.ok(typeLayout(lay, 0).side.every((l) => l.length === 0));
  assert.deepEqual(lines(typeLayout(lay, 60_000).side), lines(lay.side));
});

// ---------------------------------------------------------------- data readers

const line = (o: unknown) => JSON.stringify(o);
const header = (title?: string) => line({ type: "session", version: 3, id: "s", timestamp: "2026-11-25T00:00:00Z", cwd: "/p", ...(title ? { title } : {}) });
const user = (text: string) => line({ type: "message", id: "u", message: { role: "user", content: [{ type: "text", text }] } });
const assistant = (text: string) => line({ type: "message", id: "a", message: { role: "assistant", content: [{ type: "text", text }] } });
const model = (modelId: string) => line({ type: "model_change", id: "m", provider: "p", modelId });
const named = (name: string) => line({ type: "session_info", id: "i", name });
const todoResult = (items: Array<{ text: string; status: string }>) =>
  line({ type: "message", id: "t", message: { role: "toolResult", toolName: "todo", content: [], details: { state: { items: items.map((it, i) => ({ id: i + 1, ...it })), nextId: items.length + 1 } } } });
const clear = () => line({ type: "custom", id: "c", customType: "spidair-todo-clear", data: {} });

function fixture(): { dir: string; write(name: string, rows: string[], mtimeSec: number): string; done(): void } {
  const dir = mkdtempSync(join(tmpdir(), "welcome-b-"));
  return {
    dir,
    write(name, rows, mtimeSec) {
      const path = join(dir, name);
      writeFileSync(path, rows.join("\n") + "\n");
      utimesSync(path, mtimeSec, mtimeSec);
      return path;
    },
    done: () => rmSync(dir, { recursive: true, force: true }),
  };
}

test("readRecentSessions: newest first, current session and non-sessions excluded, title/model/todo", async () => {
  const f = fixture();
  try {
    f.write("old.jsonl", [header(), model("m-old"), user("first question\nwith two lines"), assistant("ok")], 1000);
    f.write("named.jsonl", [header(), model("m-1"), user("hello"), named("Old name"), model("m-2"), named("Project setup"), assistant("x")], 2000);
    f.write("todo.jsonl", [header(), user("do things"), todoResult([{ text: "one", status: "done" }, { text: "two", status: "in_progress" }, { text: "three", status: "pending" }])], 3000);
    f.write("empty.jsonl", [header()], 3500);
    f.write("garbage.jsonl", ["not json"], 3600);
    const current = f.write("current.jsonl", [header(), user("now")], 4000);
    mkdirSync(join(f.dir, "subagent-artifacts"));
    const r = await readRecentSessions(f.dir, { exclude: current });
    assert.deepEqual(r.sessions.map((s) => s.title), ["do things", "Project setup", "first question with two lines"]);
    assert.deepEqual(r.sessions.map((s) => s.named), [false, true, false]);
    assert.deepEqual(r.sessions.map((s) => s.model), [undefined, "m-2", "m-old"]);
    assert.equal(r.sessions[0].mtimeMs, 3_000_000);
    assert.deepEqual(r.todo, { done: 1, total: 3, open: [{ text: "two", status: "in_progress" }, { text: "three", status: "pending" }] });
  } finally {
    f.done();
  }
});

test("readRecentSessions: a cleared or finished todo list gives null; a missing dir gives nothing", async () => {
  const f = fixture();
  try {
    f.write("a.jsonl", [header(), user("x"), todoResult([{ text: "one", status: "pending" }]), clear()], 1000);
    assert.equal((await readRecentSessions(f.dir)).todo, null);
    f.write("b.jsonl", [header(), user("x"), todoResult([{ text: "one", status: "done" }])], 2000);
    assert.equal((await readRecentSessions(f.dir)).todo, null);
  } finally {
    f.done();
  }
  assert.deepEqual(await readRecentSessions(join(tmpdir(), "no-such-welcome-dir")), { sessions: [], todo: null });
});

test("readSessionSummary: big files read only the head and a tail window; the header title is a fallback name", async () => {
  const f = fixture();
  try {
    const filler = assistant("y".repeat(4000));
    const rows = [header("Imported title"), model("early"), user("the first message"), todoResult([{ text: "stale", status: "pending" }])];
    for (let i = 0; i < Math.ceil((HEAD_BYTES * 3) / filler.length); i++) rows.push(filler);
    rows.push(model("late"), todoResult([{ text: "fresh", status: "in_progress" }]), filler);
    const path = f.write("big.jsonl", rows, 1000);
    const s = await readSessionSummary(path);
    assert.ok(s);
    assert.equal(s.title, "Imported title");
    assert.equal(s.named, true);
    assert.equal(s.model, "late");
    assert.deepEqual(s.todo?.items.map((i) => i.text), ["fresh"]);
  } finally {
    f.done();
  }
});

test("readWelcomeUsage: every connected provider, cache windows mapped to 5h / wk / mo", () => {
  const f = fixture();
  try {
    const cachePath = join(f.dir, "usage-cache.json");
    const authPath = join(f.dir, "auth.json");
    writeFileSync(
      cachePath,
      JSON.stringify({
        anthropic: { fetchedAt: 1000, result: { id: "anthropic", label: "Anthropic", status: "ok", windows: [{ label: "5h window", utilizationPct: 59 }, { label: "7d window", utilizationPct: 8 }, { label: "7d Opus", utilizationPct: 50 }] } },
        "opencode-go": { fetchedAt: 2000, result: { id: "opencode-go", label: "OpenCode Go", status: "ok", windows: [{ label: "5h quota", utilizationPct: 0 }, { label: "Weekly", utilizationPct: 1 }, { label: "Monthly", utilizationPct: 100, detail: "rate-limited" }] } },
      }),
    );
    writeFileSync(authPath, JSON.stringify({ anthropic: { access: "tok" }, "opencode-go": { key: "k" }, "anthropic-api": { key: "sk" } }));
    const u = readWelcomeUsage({ cachePath, authPath, env: {} });
    assert.equal(u.fetchedAt, 2000);
    assert.deepEqual(u.providers.map((p) => p.label), ["Anthropic", "Anthropic API", "OpenCode Go"]);
    assert.deepEqual(u.providers[0].slots.map((s) => s?.pct), [59, 8, undefined]);
    assert.equal(u.providers[1].note, "no data · /usage");
    assert.deepEqual(u.providers[2].slots.map((s) => s?.limited), [false, false, true]);
    // No auth: whatever the cache holds.
    assert.equal(readWelcomeUsage({ cachePath, authPath: join(f.dir, "none.json"), env: {} }).providers.length, 2);
    // No cache, no auth.
    assert.deepEqual(readWelcomeUsage({ cachePath: join(f.dir, "x.json"), authPath: join(f.dir, "y.json"), env: {} }), { fetchedAt: undefined, providers: [] });
  } finally {
    f.done();
  }
});
